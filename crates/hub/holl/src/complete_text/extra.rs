//! What a question for text holds beside the file at the cursor: the heads of the definitions of names near the cursor,
//! from the index, and the changed parts of the user's other unsaved files. Each piece goes through the rules of private
//! files: its file's privacy word, then a look for secrets.

use super::{FILE_MOST, TOKEN};
use crate::front::Front;
use runstav::methods::Params;
use runstav::methods::files::Privacy;
use runstav::methods::search::{SymbolsAnswer, SymbolsParams};
use runstav::types::AbsPath;
use std::path::{Path, PathBuf};

// fixed: the lines before the cursor whose names are looked up
const NEAR_LINES: usize = 12;
// fixed: the shortest name that is looked up, and the most names
const NAME_LEAST: usize = 4;
const NAMES_MOST: usize = 20;
// fixed: the most definitions and the most changed parts of a question
const DEFINITIONS_MOST: usize = 6;
const CHANGED_MOST: usize = 4;
// fixed: the lines around a change, and the most lines of a part
const AROUND: usize = 3;
const PART_LINES: usize = 40;
// fixed: the most tokens of one piece
const PIECE_MOST: usize = 300;

/// A piece and the file that it is from, by its path below the root.
pub(super) type Piece = (String, String);

/// The names in the last lines of BEFORE, the newest first.
fn names_near(before: &str) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for line in before.rsplit('\n').take(NEAR_LINES) {
        let words = line.rsplit(|c: char| !(c.is_alphanumeric() || c == '_'));
        for word in words {
            let digit = word.starts_with(|c: char| c.is_ascii_digit());
            if word.len() >= NAME_LEAST && !digit && !names.iter().any(|n| n == word) {
                names.push(word.to_owned());
            }
        }
    }
    names.truncate(NAMES_MOST);
    names
}

/// The lines of NEW around where it differs from OLD; none when they are the same.
fn changed_part(old: &str, new: &str) -> Option<String> {
    if old == new {
        return None;
    }
    let (old, new): (Vec<&str>, Vec<&str>) = (old.lines().collect(), new.lines().collect());
    let head = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    let tail = old[head..]
        .iter()
        .rev()
        .zip(new[head..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let from = head.saturating_sub(AROUND);
    let to = (new.len() - tail + AROUND)
        .min(new.len())
        .min(from + PART_LINES);
    Some(new[from..to].join("\n"))
}

fn cut(mut text: String) -> String {
    let mut most = (PIECE_MOST * TOKEN).min(text.len());
    while !text.is_char_boundary(most) {
        most -= 1;
    }
    text.truncate(most);
    text
}

async fn definitions(f: &Front, root: &AbsPath, path: &Path, before: &str) -> Vec<Piece> {
    let names = names_near(before);
    if names.is_empty() {
        return Vec::new();
    }
    let index = f.search.index();
    let answer = index.ask(Params::SearchSymbols(SymbolsParams {
        root: root.clone(),
        name: None,
        names: Some(names),
        mode: None,
        kind: None,
        path: None,
        scope: None,
        k: Some(2),
        base: None,
        session: None,
    }));
    let answer = answer.await.ok().and_then(Result::ok);
    let answer = answer.and_then(|v| serde_json::from_value::<SymbolsAnswer>(v).ok());
    let own = path.strip_prefix(root.as_str()).unwrap_or(path);
    let hits = answer.map(|a| a.symbols).unwrap_or_default();
    hits.into_iter()
        // what the file at the cursor holds is in the question already
        .filter(|h| Path::new(&h.path) != own)
        .take(DEFINITIONS_MOST)
        .map(|h| (h.path, h.sig))
        .collect()
}

async fn changed(f: &Front, root: &Path, path: &Path) -> Vec<Piece> {
    let Ok(editor) = crate::front::index::unsaved_texts(f, root).await else {
        return Vec::new();
    };
    let others: Vec<(PathBuf, String)> = editor
        .texts
        .into_iter()
        .filter(|(rel, _)| root.join(rel) != path)
        .filter_map(|(rel, text)| {
            Some((PathBuf::from(&rel), String::from_utf8(text.to_vec()).ok()?))
        })
        .collect();
    if others.is_empty() {
        return Vec::new();
    }
    let root = root.to_path_buf();
    crate::clock::blocking(move |b| {
        others
            .into_iter()
            .filter_map(|(rel, new)| {
                let old = eitri::read_file(b, &root.join(&rel), FILE_MOST).unwrap_or_default();
                let part = changed_part(&String::from_utf8(old).ok()?, &new)?;
                Some((rel.to_string_lossy().into_owned(), part))
            })
            .take(CHANGED_MOST)
            .collect()
    })
    .await
    .unwrap_or_default()
}

/// The pieces for a question at the end of BEFORE in the file PATH of ROOT: definitions first, which stay the longest.
pub(super) async fn pieces(f: &Front, root: &AbsPath, path: &Path, before: &str) -> Vec<Piece> {
    let folder = PathBuf::from(root.as_str());
    let mut found = definitions(f, root, path, before).await;
    found.sort();
    found.extend(changed(f, &folder, path).await);
    let paths = found.iter().map(|(rel, _)| folder.join(rel)).collect();
    let Ok(words) = crate::private::words(f, paths).await else {
        return Vec::new();
    };
    found
        .into_iter()
        .zip(words)
        .filter(|((_, text), word)| {
            *word == Privacy::Normal && !stig::secret::content(text.as_bytes())
        })
        .map(|((rel, text), _)| (rel, cut(text)))
        .collect()
}

#[cfg(test)]
mod tests {
    //! test-pattern: pure (memory).

    use super::*;

    #[test]
    fn the_names_near_the_cursor_are_the_newest_first_and_each_once() {
        let names = names_near("let total = count_all(rows);\nfor row in rows { send(tot");
        assert_eq!(names, ["send", "rows", "count_all", "total"]);
    }

    #[test]
    fn a_changed_file_gives_the_lines_around_its_change() {
        let old: String = (0..30).map(|i| format!("line {i}\n")).collect();
        let new = old.replace("line 15\n", "changed\n");
        let part = changed_part(&old, &new).unwrap();
        assert_eq!(part.lines().next(), Some("line 12"));
        assert_eq!(part.lines().last(), Some("line 18"));
        assert_eq!(changed_part(&old, &old), None);
    }
}
