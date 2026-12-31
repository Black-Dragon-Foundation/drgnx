//! What the `.editorconfig` files say of the indent of a file (<https://editorconfig.org>): `indent_style`,
//! `indent_size` and `tab_width`. A nearer file wins over a farther one, a later section over an earlier one, and
//! `root = true` ends the walk up. The other properties are not read.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

/// The indent that the project declares for a file. None: it says nothing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Declared {
    /// `indent_style`: tabs (true) or spaces.
    pub tabs: Option<bool>,
    /// The columns of one level of indent.
    pub size: Option<u32>,
    /// The columns of a tab.
    pub tab_width: Option<u32>,
}

/// The most that is read of one `.editorconfig`.
const MOST_BYTES: u64 = 64 * 1024;
/// The most columns of a level or a tab, as the setting `editor.tab-size` takes.
const MOST_COLUMNS: u32 = 16;
/// A longer section name says nothing.
const MOST_NAME: usize = 256;
/// The most patterns that the braces of one section name stand for.
const MOST_PATTERNS: usize = 256;

const KEYS: [&str; 3] = ["indent_style", "indent_size", "tab_width"];

impl Declared {
    /// What the `.editorconfig` files above FILE say of it.
    pub fn of(b: &saman::Blocking, file: &Path) -> Declared {
        let folder = file
            .parent()
            .and_then(|d| eitri::fs::canonicalize(b, d).ok());
        let (Some(folder), Some(name)) = (folder, file.file_name()) else {
            return Declared::default();
        };
        let file = folder.join(name);
        let mut found = Vec::new();
        for above in folder.ancestors() {
            let read = eitri::fs::read_capped(b, above.join(".editorconfig"), MOST_BYTES);
            let Ok(bytes) = read else {
                continue;
            };
            let text = String::from_utf8_lossy(&bytes).into_owned();
            let root = is_root(&text);
            if let Some(rel) = file.strip_prefix(above).ok().and_then(Path::to_str) {
                found.push((text, rel.to_owned()));
            }
            if root {
                break;
            }
        }
        said(found.iter().rev().map(|(t, r)| (t.as_str(), r.as_str())))
    }
}

/// The `key = value` of a line, both in lower case.
fn pair(line: &str) -> Option<(String, String)> {
    let (key, value) = line.split_once('=')?;
    Some((key.trim().to_lowercase(), value.trim().to_lowercase()))
}

fn lines(text: &str) -> impl Iterator<Item = &str> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let said = |l: &&str| !l.is_empty() && !l.starts_with(['#', ';']);
    text.lines().map(str::trim).filter(said)
}

fn is_root(text: &str) -> bool {
    lines(text)
        .take_while(|l| !l.starts_with('['))
        .filter_map(pair)
        .any(|(k, v)| k == "root" && v == "true")
}

/// What the FILES say, the farthest first, each with the path of the file from its folder.
fn said<'a>(files: impl Iterator<Item = (&'a str, &'a str)>) -> Declared {
    let mut props: BTreeMap<String, String> = BTreeMap::new();
    for (text, rel) in files {
        let mut on = false;
        for line in lines(text) {
            if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                on = matches(name, rel);
            } else if on
                && let Some((key, value)) = pair(line)
                && KEYS.contains(&key.as_str())
            {
                if value == "unset" {
                    props.remove(&key);
                } else {
                    props.insert(key, value);
                }
            }
        }
    }
    let value = |key: &str| props.get(key).map(String::as_str);
    let columns = |v: &str| {
        v.parse::<u32>()
            .ok()
            .filter(|n| (1..=MOST_COLUMNS).contains(n))
    };
    let given = value("indent_size").and_then(columns);
    let tab_width = value("tab_width").and_then(columns).or(given);
    Declared {
        tabs: match value("indent_style") {
            Some("tab") => Some(true),
            Some("space") => Some(false),
            _ => None,
        },
        size: match value("indent_size") {
            Some("tab") => tab_width,
            _ => given,
        },
        tab_width,
    }
}

/// Whether the section NAME takes the file at REL. A name with no `/` is one of a file's name, at any depth.
fn matches(name: &str, rel: &str) -> bool {
    if name.len() > MOST_NAME {
        return false;
    }
    let text = match name.contains('/') {
        true => rel,
        false => rel.rsplit('/').next().unwrap_or(rel),
    };
    let text: Vec<char> = text.chars().collect();
    let mut patterns = Vec::new();
    expand(name.strip_prefix('/').unwrap_or(name), &mut patterns);
    patterns.iter().any(|p| {
        let p: Vec<char> = p.chars().collect();
        glob(&p, &text, (0, 0), &mut HashSet::new())
    })
}

/// NAME with each `{a,b}` and `{1..3}` written out into OUT. Braces that hold neither stand for themselves.
fn expand(name: &str, out: &mut Vec<String>) {
    if out.len() >= MOST_PATTERNS {
        return;
    }
    let mut open: Vec<(usize, Vec<usize>)> = Vec::new();
    let mut escaped = false;
    for (at, c) in name.char_indices() {
        if std::mem::take(&mut escaped) {
            continue;
        }
        match c {
            '\\' => escaped = true,
            '{' => open.push((at, Vec::new())),
            ',' => {
                if let Some((_, commas)) = open.last_mut() {
                    commas.push(at);
                }
            }
            '}' => {
                let Some((from, commas)) = open.pop() else {
                    continue;
                };
                let mut alts: Vec<String> = Vec::new();
                if commas.is_empty() {
                    alts = range(&name[from + 1..at]);
                } else {
                    let mut start = from + 1;
                    for end in commas.into_iter().chain([at]) {
                        alts.push(name[start..end].to_owned());
                        start = end + 1;
                    }
                }
                if !alts.is_empty() {
                    for alt in alts {
                        expand(&format!("{}{alt}{}", &name[..from], &name[at + 1..]), out);
                    }
                    return;
                }
            }
            _ => {}
        }
    }
    out.push(name.to_owned());
}

/// The numbers of `a..b`; none when TEXT is no such range, or one of more than [`MOST_PATTERNS`].
fn range(text: &str) -> Vec<String> {
    let ends = text
        .split_once("..")
        .and_then(|(a, b)| Some((a.parse::<i32>().ok()?, b.parse::<i32>().ok()?)));
    match ends {
        Some((a, b)) if b >= a && b.abs_diff(a) < MOST_PATTERNS as u32 => {
            (a..=b).map(|n| n.to_string()).collect()
        }
        _ => Vec::new(),
    }
}

/// Whether P from AT.0 takes T from AT.1: `*` any run with no `/`, `**` any run, `?` one character, `[..]` one of a set.
fn glob(p: &[char], t: &[char], at: (usize, usize), failed: &mut HashSet<(usize, usize)>) -> bool {
    let (i, j) = at;
    let Some(&c) = p.get(i) else {
        return j == t.len();
    };
    if failed.contains(&at) {
        return false;
    }
    let one = |is: bool| is && j < t.len();
    let found = match c {
        '*' if p.get(i + 1) == Some(&'*') => {
            // `a/**/b` takes `a/b` too
            p.get(i + 2) == Some(&'/') && glob(p, t, (i + 3, j), failed)
                || (j..=t.len()).any(|k| glob(p, t, (i + 2, k), failed))
        }
        '*' => (j..=t.len())
            .take_while(|&k| k == j || t[k - 1] != '/')
            .any(|k| glob(p, t, (i + 1, k), failed)),
        '?' => one(t.get(j) != Some(&'/')) && glob(p, t, (i + 1, j + 1), failed),
        '[' if p[i + 1..].contains(&']') => {
            let end = i + 1 + p[i + 1..].iter().position(|&c| c == ']').unwrap_or(0);
            let (not, set) = match p[i + 1..end].split_first() {
                Some(('!', rest)) => (true, rest),
                _ => (false, &p[i + 1..end]),
            };
            one(t.get(j).is_some_and(|&c| in_set(set, c) != not && c != '/'))
                && glob(p, t, (end + 1, j + 1), failed)
        }
        '\\' if i + 1 < p.len() => {
            one(t.get(j) == p.get(i + 1)) && glob(p, t, (i + 2, j + 1), failed)
        }
        c => one(t.get(j) == Some(&c)) && glob(p, t, (i + 1, j + 1), failed),
    };
    if !found {
        failed.insert(at);
    }
    found
}

fn in_set(set: &[char], c: char) -> bool {
    let mut i = 0;
    while i < set.len() {
        if set.get(i + 1) == Some(&'-') && i + 2 < set.len() {
            if (set[i]..=set[i + 2]).contains(&c) {
                return true;
            }
            i += 3;
        } else {
            if set[i] == c {
                return true;
            }
            i += 1;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    //! test-pattern: pure (memory).

    use super::*;

    fn of(text: &str, rel: &str) -> (Option<bool>, Option<u32>, Option<u32>) {
        let d = said([(text, rel)].into_iter());
        (d.tabs, d.size, d.tab_width)
    }

    // Proves: a tab width stands alone, `indent_size = tab` takes it, and a size gives the tab its width.
    #[test]
    fn the_three_keys_fill_in_for_each_other() {
        let all = |body: &str| of(&format!("[*]\n{body}"), "a.rs");
        assert_eq!(
            all("indent_style = tab\ntab_width = 8"),
            (Some(true), None, Some(8))
        );
        assert_eq!(
            all("indent_style=space\nindent_size=tab\ntab_width=2"),
            (Some(false), Some(2), Some(2))
        );
        assert_eq!(all("Indent_Size = 2"), (None, Some(2), Some(2)));
        assert_eq!(all("indent_size = 0\nindent_style = x"), (None, None, None));
    }

    #[test]
    fn sections_take_the_files_that_their_names_say() {
        for (name, rel, takes) in [
            ("*", "a/b.rs", true),
            ("*.rs", "a/b.rs", true),
            ("*.rs", "a/b.py", false),
            ("*.{py,rs}", "b.rs", true),
            ("{Makefile,*.mk}", "x/Makefile", true),
            ("src/*.rs", "src/a.rs", true),
            ("src/*.rs", "src/x/a.rs", false),
            ("src/**/a.rs", "src/a.rs", true),
            ("f{1..3}", "f2", true),
            ("f[!ab]", "fa", false),
            ("{x}", "{x}", true),
        ] {
            assert_eq!(matches(name, rel), takes, "{name} {rel}");
        }
    }
}
