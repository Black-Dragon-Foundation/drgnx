//! What a folder's listing shows: the names left out, and the order of the rest (folders first, natural order).

use runstav::path_text;
use std::cmp::Ordering;
use std::path::Path;

/// Names never shown by default.
const EXCLUDED: [&str; 6] = [".git", ".hg", ".svn", ".DS_Store", "__pycache__", ".#*"];

/// Names a listing leaves out: exact names, or globs with `*` (any run) and `?` (one character).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Exclude(Vec<String>);

impl Default for Exclude {
    fn default() -> Self {
        Exclude(EXCLUDED.iter().map(|s| (*s).to_owned()).collect())
    }
}

impl Exclude {
    pub(crate) fn new(names: Vec<String>) -> Self {
        Exclude(names)
    }

    /// Whether NAME is left out.
    pub(crate) fn matches(&self, name: &str) -> bool {
        self.0.iter().any(|p| glob(p.as_bytes(), name.as_bytes()))
    }
}

/// Whether NAME matches the glob PAT (`*` any run, `?` one byte, else itself).
fn glob(pat: &[u8], name: &[u8]) -> bool {
    let (mut p, mut n, mut star, mut mark) = (0, 0, None, 0);
    while n < name.len() {
        if p < pat.len() && (pat[p] == b'?' || pat[p] == name[n]) {
            (p, n) = (p + 1, n + 1);
        } else if p < pat.len() && pat[p] == b'*' {
            (star, mark, p) = (Some(p), n, p + 1);
        } else if let Some(s) = star {
            (p, mark, n) = (s + 1, mark + 1, mark + 1);
        } else {
            return false;
        }
    }
    pat[p..].iter().all(|c| *c == b'*')
}

/// One piece of a name's key: a character, or a run of digits (its first character, and its value as the digits
/// without leading zeros).
#[derive(Clone, Debug)]
enum Tok {
    Ch(char),
    Num(char, String),
}

impl Ord for Tok {
    /// Two digit runs by value (fewer digits first, then the digits); a digit run against a character by its first.
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Tok::Num(_, x), Tok::Num(_, y)) => x.len().cmp(&y.len()).then_with(|| x.cmp(y)),
            (Tok::Num(c, _), Tok::Ch(d))
            | (Tok::Ch(c), Tok::Num(d, _))
            | (Tok::Ch(c), Tok::Ch(d)) => c.cmp(d),
        }
    }
}

impl PartialOrd for Tok {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for Tok {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Tok {}

/// The downcased name as characters and digit runs, made once per name (a sort compares each name many times).
fn name_key(name: &str) -> Vec<Tok> {
    let mut key = Vec::with_capacity(name.len());
    let mut chars = name
        .to_lowercase()
        .chars()
        .collect::<Vec<_>>()
        .into_iter()
        .peekable();
    while let Some(c) = chars.next() {
        if c.is_ascii_digit() {
            let mut run = String::from(c);
            while let Some(d) = chars.next_if(char::is_ascii_digit) {
                run.push(d);
            }
            key.push(Tok::Num(c, run.trim_start_matches('0').to_owned()));
        } else {
            key.push(Tok::Ch(c));
        }
    }
    key
}

/// DIR's entries as (NAME, FOLDER), folders first, then in natural, case-insensitive order (`file2` before `file10`);
/// EXCLUDE's names left out. A link to a folder is a folder. The reason, when DIR cannot be read. NAME is the whole
/// name as the wire writes it ([`path_text`]); the order and EXCLUDE see it as it is shown.
pub(crate) fn read_folder(
    b: &saman::Blocking,
    dir: &Path,
    exclude: &Exclude,
) -> std::io::Result<Vec<(String, bool)>> {
    let mut out: Vec<(String, bool)> = eitri::fs::read_dir(b, dir)?
        .flatten()
        .filter_map(|e| {
            let name = path_text::encode(e.file_name());
            if exclude.matches(&path_text::shown(&name)) {
                return None;
            }
            let folder = match e.file_type() {
                Ok(t) if t.is_dir() => true,
                Ok(t) if t.is_symlink() => eitri::fs::is_dir(b, e.path()),
                _ => false,
            };
            Some((name, folder))
        })
        .collect();
    out.sort_by_cached_key(|(name, folder)| {
        (
            std::cmp::Reverse(*folder),
            name_key(&path_text::shown(name)),
        )
    });
    Ok(out)
}
