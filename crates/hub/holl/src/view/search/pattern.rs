//! The Search view's Pattern toggle: a code pattern (`hrafn::structural`) over the files a search names. The files to
//! read come from the searcher: those holding the pattern's longest name (its first match each), else every file it
//! lists; each is parsed with its language's grammar and searched. A match is its first line's row; how many lines it
//! runs past that and its metavariables ride on the row as its mark ([`Mark::Span`]).

use super::run::Mark;
use hrafn::grep::{self, Match, Query};
use hrafn::structural::{self, Pattern};
use hrafn::{Lang, classify};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};

/// A Pattern search: what was typed, and the one language it is for (none: each file's own).
#[derive(Clone, Debug)]
pub(super) struct Find {
    pub pattern: String,
    pub lang: Option<Lang>,
}

/// LANG, a name of Hrafn's (`rust`, `elisp`, …) as a language with a grammar; `Err` says why not.
pub(super) fn lang_of(set: &hrafn::chunk::ParserSet, name: &str) -> Result<Lang, String> {
    let l = set.kinds().lang(name);
    if l.as_str() != name || structural::Grammar::of(set, l).is_none() {
        return Err(format!("no grammar for {name}"));
    }
    Ok(l)
}

/// One file's matches, each with its mark.
pub(super) type Batch = Vec<(Match, Mark)>;

/// The patterns a search made, one per language (`Err`: the language's refusal, said once).
struct Patterns<'a> {
    set: &'a hrafn::chunk::ParserSet,
    find: &'a Find,
    by_lang: HashMap<Lang, Result<Pattern, String>>,
    /// The refusals of fetched packs' grammars (their workers parse the pattern), once each.
    fetched: Vec<String>,
}

impl Patterns<'_> {
    fn get(&mut self, lang: Lang) -> &Result<Pattern, String> {
        let (set, pattern) = (self.set, &self.find.pattern);
        self.by_lang
            .entry(lang)
            .or_insert_with(|| Pattern::new(set, lang, pattern, None).map_err(|e| e.to_string()))
    }
}

/// Search Q's files for FIND, handing each file's matches to ON_FILE. Stops when CANCEL is set. `Err` is why the
/// search could not run, or each language the pattern is not valid in (those files are skipped).
pub(super) fn run(
    set: &hrafn::chunk::ParserSet,
    q: &Query,
    find: &Find,
    cancel: &AtomicBool,
    mut on_file: impl FnMut(Batch),
) -> Result<(), String> {
    // one stop of a fetched pack's worker at the search's end, not one for each file
    let _at_work = set.at_work();
    let mut patterns = Patterns {
        set,
        find,
        by_lang: HashMap::new(),
        fetched: Vec::new(),
    };
    // the one language's pattern refused: nothing to search
    let literal = match find.lang {
        Some(l) => {
            let p = patterns.get(l).as_ref().map_err(Clone::clone)?;
            p.literals().iter().max_by_key(|s| s.len()).cloned()
        }
        None => None,
    };
    let candidates = Query {
        text: literal.clone().unwrap_or_else(|| ".".into()),
        regexp: literal.is_none(),
        case: true,
        word: false,
        first: true,
        ..q.clone()
    };
    let result = grep::run(&candidates, cancel, |ms| {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        let file = &ms[0].file;
        let Ok(bytes) = std::fs::read(file) else {
            return;
        };
        let (lang, _) = classify(file, &bytes[..bytes.len().min(64 * 1024)]);
        // a file of a fetched pack: its worker searches it (a search for one language of Hrafn's skips it)
        if lang == Lang::TEXT
            && find.lang.is_none()
            && let Some(pack) = set.claims(file)
        {
            let Ok(text) = std::str::from_utf8(&bytes) else {
                return;
            };
            match pack.find(&find.pattern, text) {
                Ok(found) => {
                    let batch = matches_of(file, &bytes, &found);
                    if !batch.is_empty() {
                        on_file(batch);
                    }
                }
                Err(hrafn::chunk::worker::WorkerError::Pattern(e)) => {
                    if !patterns.fetched.contains(&e) {
                        patterns.fetched.push(e);
                    }
                }
                Err(_) => {}
            }
            return;
        }
        if find.lang.is_some_and(|l| l != lang) || structural::Grammar::of(set, lang).is_none() {
            return;
        }
        let Ok(p) = patterns.get(lang) else { return };
        let Ok(found) = p.find(&bytes) else { return };
        let batch = matches_of(file, &bytes, &found);
        if !batch.is_empty() {
            on_file(batch);
        }
    });
    result.map_err(|e| e.to_string())?;
    let refused: Vec<&String> = patterns
        .by_lang
        .values()
        .filter_map(|r| r.as_ref().err())
        .chain(&patterns.fetched)
        .collect();
    match refused.as_slice() {
        [] => Ok(()),
        rs => Err(rs.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("; ")),
    }
}

/// FOUND, the structural matches in FILE (whose bytes are BYTES, UTF-8), as rows' matches: each its first line's, lit
/// to the line's end when it runs on, with how many lines more and its metavariables.
fn matches_of(file: &str, bytes: &[u8], found: &[structural::Match]) -> Batch {
    let text = std::str::from_utf8(bytes).unwrap_or_default();
    found
        .iter()
        .map(|m| {
            let line_start = text[..m.start].rfind('\n').map_or(0, |i| i + 1);
            let line_end = text[m.start..]
                .find('\n')
                .map_or(text.len(), |i| m.start + i);
            let line = text[line_start..line_end]
                .strip_suffix('\r')
                .unwrap_or(&text[line_start..line_end]);
            let from = m.start - line_start;
            let to = (m.end.min(line_end) - line_start).min(line.len());
            let mark = Mark::Span {
                more: m.end_line - m.line,
                captures: m
                    .captures
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect(),
            };
            (grep::match_at(file, m.line, line, from, to), mark)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(dir: &std::path::Path, name: &str, text: &str) -> String {
        let f = dir.join(name);
        eitri::fs::write(&f, text).unwrap();
        f.to_string_lossy().into_owned()
    }

    fn set() -> hrafn::chunk::ParserSet {
        crate::parse_worker::test_set()
    }

    fn search(
        dir: &std::path::Path,
        pattern: &str,
        lang: Option<Lang>,
    ) -> (Vec<Batch>, Result<(), String>) {
        search_in(&set(), dir, pattern, lang)
    }

    fn search_in(
        set: &hrafn::chunk::ParserSet,
        dir: &std::path::Path,
        pattern: &str,
        lang: Option<Lang>,
    ) -> (Vec<Batch>, Result<(), String>) {
        let q = Query {
            root: dir.to_path_buf(),
            ..Query::default()
        };
        let find = Find {
            pattern: pattern.into(),
            lang,
        };
        let mut out = Vec::new();
        let r = run(set, &q, &find, &AtomicBool::new(false), |b| out.push(b));
        out.sort_by(|a, b| a[0].0.file.cmp(&b[0].0.file));
        (out, r)
    }

    /// A fetched pack's files are searched by its worker, and its refusal of a pattern is said.
    #[cfg(feature = "test-hooks")]
    #[test]
    fn a_fetched_packs_files_are_searched_through_its_worker() {
        let set = crate::parse_worker::fixture::install_csharp("csharpx", "xcs");
        let d = tempfile::tempdir().unwrap();
        let f = put(
            d.path(),
            "a.xcs",
            "class G { void M() {\n  Foo(2);\n  Bar(3);\n  Foo(4);\n} }\n",
        );
        put(d.path(), "b.xcs", "class H { }\n");
        let (batches, r) = search_in(&set, d.path(), "Foo($A)", None);
        assert!(r.is_ok(), "{r:?}");
        assert_eq!(batches.len(), 1);
        let rows: Vec<(u32, String)> = batches[0]
            .iter()
            .map(|(m, mark)| match mark {
                Mark::Span { captures, .. } => (m.line, captures[0].1.clone()),
                _ => panic!("not a span"),
            })
            .collect();
        assert_eq!(rows, [(2, "2".to_owned()), (4, "4".to_owned())]);
        assert_eq!(batches[0][0].0.file, f);
        // a pattern the pack's grammar refuses is the search's error
        let (none, r) = search_in(&set, d.path(), "Foo(", None);
        assert!(none.is_empty());
        assert!(r.unwrap_err().contains("pattern is not valid"), "said");
    }

    #[test]
    fn a_pattern_finds_its_matches_in_the_files_of_its_language() {
        let d = tempfile::tempdir().unwrap();
        let a = put(
            d.path(),
            "a.el",
            "(setq x (gethash k tbl))\n(gethash j\n  tbl)\n",
        );
        put(d.path(), "b.el", "(setq y 1)\n");
        put(d.path(), "c.rs", "fn f() { gethash(k, tbl); }\n");
        let (found, r) = search(d.path(), "(gethash $K tbl)", Some(Lang::parse("elisp")));
        assert_eq!(r, Ok(()));
        assert_eq!(found.len(), 1);
        let rows: Vec<_> = found[0]
            .iter()
            .map(|(m, mark)| (m.file.clone(), m.line, m.col, m.text.clone(), mark.clone()))
            .collect();
        let span = |more, k: &str| Mark::Span {
            more,
            captures: vec![("K".into(), k.into())],
        };
        assert_eq!(
            rows,
            [
                (a.clone(), 1, 8, "(gethash k tbl)".into(), span(0, "k")),
                (a, 2, 0, "(gethash j".into(), span(1, "j")),
            ]
        );
    }

    #[test]
    fn without_a_language_each_file_is_its_own() {
        let d = tempfile::tempdir().unwrap();
        put(d.path(), "a.el", "(f 1)\n");
        put(d.path(), "b.py", "f(1)\n");
        put(d.path(), "notes.txt", "f(1)\n");
        let (found, r) = search(d.path(), "f($A)", None);
        // Lisp has no f($A) form: the pattern is not valid there, said once; Python's file matches
        assert!(r.is_err(), "{r:?}");
        assert_eq!(found.len(), 1);
        assert!(found[0][0].0.file.ends_with("b.py"));
    }

    #[test]
    fn a_pattern_not_valid_in_its_language_is_refused() {
        let d = tempfile::tempdir().unwrap();
        put(d.path(), "a.rs", "fn f() {}\n");
        let (found, r) = search(d.path(), "fn $F() { let = 1; }", Some(Lang::RUST));
        assert!(found.is_empty());
        assert_eq!(r, Err("pattern is not valid Rust at col 14".into()));
    }

    #[test]
    fn a_language_name_needs_a_grammar() {
        let set = set();
        assert_eq!(lang_of(&set, "rust"), Ok(Lang::RUST));
        assert!(lang_of(&set, "org").is_err());
        assert!(lang_of(&set, "klingon").is_err());
    }
}
