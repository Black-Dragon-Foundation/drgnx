//! Symbols per commit (27c): for each file a commit changed, the definitions of its text before and after (the file
//! chunker's, so tree-sitter's where the file has a grammar), each name `added`, `changed` (an added line of the hunk in
//! its new range, or a removed one in its old) or `removed`. A rename compares the old path's text with the new one's,
//! so a move alone adds and removes nothing.

use super::read::{self, RawCommit, RawFile};
use std::collections::HashMap;
use std::path::Path;

/// The definitions of TEXT (PATH's): name to the line ranges it is defined at.
fn definitions(
    b: &saman::Blocking,
    set: &hrafn::chunk::ParserSet,
    path: &str,
    text: &str,
) -> HashMap<String, Vec<(u32, u32)>> {
    let (lang, _) = set.kinds().classify(path, text.as_bytes());
    let mut out: HashMap<String, Vec<(u32, u32)>> = HashMap::new();
    if lang == hrafn::Lang::TEXT || text.is_empty() {
        return out;
    }
    let (_, symbols) =
        hrafn::chunk::chunk_file(b, set, path, lang, false, text, hrafn::chunk::BUDGET);
    for s in symbols {
        out.entry(s.name)
            .or_default()
            .push((s.line_start, s.line_end));
    }
    out
}

/// What commit C did to the definitions of its file F: `(path, name, change)` (blocking: reads the before and after
/// texts). A file of no language with definitions has none.
pub(super) fn of_file(
    b2: &saman::Blocking,
    set: &hrafn::chunk::ParserSet,
    repo: &Path,
    c: &RawCommit,
    f: &RawFile,
) -> Vec<(String, String, &'static str)> {
    if set.kinds().classify(&f.path, &[]).0 == hrafn::Lang::TEXT {
        return Vec::new();
    }
    let before_path = f.old_path.as_deref().unwrap_or(&f.path);
    let before = match (f.status.as_str(), c.parents.first()) {
        ("A", _) | (_, None) => Some(String::new()),
        (_, Some(p)) => read::show(b2, repo, p, before_path),
    };
    let after = if f.status == "D" {
        Some(String::new())
    } else {
        read::show(b2, repo, &c.sha, &f.path)
    };
    let (Some(before), Some(after)) = (before, after) else {
        return Vec::new();
    };
    let (b, a) = (
        definitions(b2, set, before_path, &before),
        definitions(b2, set, &f.path, &after),
    );
    let hit = |ranges: &[(u32, u32)], lines: &[u32]| {
        ranges
            .iter()
            .any(|&(s, e)| lines.iter().any(|l| s <= *l && *l <= e))
    };
    let mut out = Vec::new();
    let mut names: Vec<&String> = a.keys().chain(b.keys()).collect();
    names.sort();
    names.dedup();
    for name in names {
        let change = match (b.get(name), a.get(name)) {
            (None, Some(_)) => "added",
            (Some(_), None) => "removed",
            (Some(rb), Some(ra)) if hit(ra, &f.added) || hit(rb, &f.removed) => "changed",
            _ => continue,
        };
        out.push((f.path.clone(), name.clone(), change));
    }
    out
}
