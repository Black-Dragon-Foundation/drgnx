//! The usage golden (`hrafn::eval::usages`, `eval/drgnx/usages.jsonl`): names of drgnx's own tree at a pinned commit,
//! each with its definitions and the files that use it. The files are read at the pin from this checkout's git (so the
//! row never drifts with the tree), indexed, and every listed definition and site must be found by `find_usages` (a
//! `text` case: by the search's exact route).
//!
//! test-pattern: pure (D): git runs to its exit in the checkout (read only), the store thread answers in order; no
//! clock, no wait.

use hrafn::eval::usages::{KINDS, TEXT, USAGES_PIN, UsageAnswer, UsageCase, read_usages, score};
use hrafn::map::usages;
use hrafn::query::{DIR_WEIGHT, PATH_WEIGHT, Query};
use hrafn::{Listed, Scope, View, classify, refresh};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;
use std::path::{Path, PathBuf};

/// The checkout this crate is built from.
fn checkout() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

fn golden(b: &saman::Blocking) -> Vec<UsageCase> {
    read_usages(
        b,
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("eval/drgnx/usages.jsonl"),
    )
    .unwrap()
}

/// PATH's text at the pin.
fn at_pin(b: &saman::Blocking, repo: &Path, path: &str) -> String {
    let o = crate::gitfx::out(
        b,
        repo,
        &["cat-file", "blob", &format!("{USAGES_PIN}:{path}")],
    );
    assert!(
        o.status.success(),
        "{path} at {USAGES_PIN}: {} (the pin must be in this checkout's history)",
        o.stderr_text().trim()
    );
    String::from_utf8(o.stdout).unwrap()
}

/// The golden's shape: about forty cases, every kind, unique ids, and each definition's line names the case's name at
/// the pin (its last segment for a path).
#[test]
fn the_usage_golden_covers_every_kind_at_its_pin() {
    saman::entry(|b| {
        let cases = golden(b);
        assert!(cases.len() >= 39, "{} cases", cases.len());
        let ids: BTreeSet<&str> = cases.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids.len(), cases.len(), "the ids are unique");
        for k in KINDS.iter().chain([&TEXT]) {
            assert!(cases.iter().any(|c| c.kind == *k), "no case of kind {k}");
        }
        let repo = checkout();
        let mut texts: HashMap<String, String> = HashMap::new();
        for c in &cases {
            assert!(
                KINDS.contains(&c.kind.as_str()) || c.kind == TEXT,
                "{}: kind {}",
                c.id,
                c.kind
            );
            assert!(!c.sites.is_empty(), "{}: no site", c.id);
            assert_eq!(c.defs.is_empty(), c.kind == TEXT, "{}: definitions", c.id);
            let last = c.name.rsplit("::").next().unwrap();
            for (path, line) in &c.defs {
                let text = texts
                    .entry(path.clone())
                    .or_insert_with(|| at_pin(b, &repo, path));
                let l = text.lines().nth(*line as usize - 1).unwrap_or("");
                assert!(l.contains(last), "{}: {path}:{line} is {l:?}", c.id);
            }
            for path in &c.sites {
                let text = texts
                    .entry(path.clone())
                    .or_insert_with(|| at_pin(b, &repo, path));
                let needle = if c.kind == TEXT {
                    c.name.as_str()
                } else {
                    last
                };
                assert!(text.contains(needle), "{}: {path} has no {needle}", c.id);
            }
        }
    })
    .unwrap();
}

fn case(id: &str, kind: &str, defs: &[(&str, u32)], sites: &[&str]) -> UsageCase {
    UsageCase {
        id: id.into(),
        kind: kind.into(),
        name: id.into(),
        defs: defs.iter().map(|(p, l)| ((*p).to_string(), *l)).collect(),
        sites: sites.iter().map(|s| (*s).to_string()).collect(),
    }
}

/// Each definition and site is one item of its kind; a case with no answer finds none; the misses name each item.
#[test]
fn usage_recall_is_per_kind_with_each_miss_named() {
    let cases = vec![
        case("a", "type", &[("x.rs", 3)], &["x.rs", "y.rs"]),
        case("b", "type", &[("z.rs", 1)], &["z.rs"]),
        case("c", "field", &[("f.rs", 9)], &["g.rs"]),
    ];
    let mut answers = BTreeMap::new();
    answers.insert(
        "a".to_string(),
        UsageAnswer {
            defs: vec![("x.rs".into(), 3), ("q.rs".into(), 1)],
            sites: vec!["y.rs".into(), "w.rs".into()],
        },
    );
    answers.insert(
        "b".to_string(),
        UsageAnswer {
            defs: vec![("z.rs".into(), 2)],
            sites: vec!["z.rs".into()],
        },
    );
    let r = score(&cases, &answers);
    assert_eq!(r.kinds["type"], (3, 5));
    assert_eq!(r.kinds["field"], (0, 2));
    assert_eq!(
        r.misses,
        vec![
            "a: site x.rs".to_string(),
            "b: def z.rs:1".to_string(),
            "c: def f.rs:9".to_string(),
            "c: site g.rs".to_string(),
        ]
    );
    assert!((r.recall() - 3.0 / 7.0).abs() < 1e-9, "{}", r.recall());
}

fn listed(path: &str, text: &str) -> Listed {
    let (lang, class) = classify(path, text.as_bytes());
    Listed {
        path: path.into(),
        blob: format!("b-{path}-{}", text.len()),
        class,
        lang,
        generated: false,
        embed: true,
        size: text.len() as u64,
        digest: None,
        parsed: true,
    }
}

/// The golden asked of an index of its files at the pin: every definition and every site found, per kind.
#[test]
fn every_listed_usage_is_found_at_the_pin() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let cases = golden(b);
            let repo = checkout();
            let paths: BTreeSet<String> = cases
                .iter()
                .flat_map(|c| c.defs.iter().map(|(p, _)| p.clone()).chain(c.sites.clone()))
                .collect();
            let files: HashMap<String, String> = paths
                .iter()
                .map(|p| (p.clone(), at_pin(b, &repo, p)))
                .collect();
            let dir = tempfile::tempdir().unwrap();
            let s = crate::open_store_on(&dir.path().join("s.db"))
                .await
                .unwrap();
            let l: Vec<Listed> = files.iter().map(|(p, t)| listed(p, t)).collect();
            refresh(
                &s,
                &l,
                &hrafn::read_with(move |_, p| {
                    files
                        .get(p)
                        .map(|t| t.as_bytes().to_vec())
                        .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
                }),
                &[],
            )
            .await
            .unwrap();
            let mut answers = BTreeMap::new();
            for c in &cases {
                let a = if c.kind == TEXT {
                    let q = Query {
                        text: c.name.clone(),
                        scope: Scope::All,
                        k: 20,
                        path_weight: PATH_WEIGHT,
                        dir_weight: DIR_WEIGHT,
                    };
                    let hits =
                        hrafn::search(&s, &q, View::Base, None, &hrafn::now_with(|_, _| None))
                            .await
                            .unwrap()
                            .hits;
                    UsageAnswer {
                        defs: Vec::new(),
                        sites: hits.into_iter().map(|h| h.path).collect(),
                    }
                } else {
                    let u = usages(&s, View::Base, &c.name, Scope::All, 500)
                        .await
                        .unwrap();
                    UsageAnswer {
                        defs: u
                            .defined
                            .iter()
                            .map(|d| (d.path.clone(), d.line_start))
                            .collect(),
                        sites: u.usages.iter().map(|p| p.path.clone()).collect(),
                    }
                };
                answers.insert(c.id.clone(), a);
            }
            let r = score(&cases, &answers);
            let per_kind: Vec<String> = r
                .kinds
                .iter()
                .map(|(k, (f, n))| format!("{k} {f}/{n}"))
                .collect();
            // every answer, so a red run shows what the queries found against what the golden lists
            let found: Vec<String> = answers
                .iter()
                .map(|(id, a)| format!("{id}: defs {:?} sites {:?}", a.defs, a.sites))
                .collect();
            assert!(
                r.misses.is_empty() && !r.kinds.is_empty(),
                "recall {:.3} ({}); misses:\n{}\nfound:\n{}",
                r.recall(),
                per_kind.join(", "),
                r.misses.join("\n"),
                found.join("\n")
            );
        });
    })
    .unwrap();
}
