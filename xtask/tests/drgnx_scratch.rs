//! drgnx's own pack with the scratch keys (`outputs-mode`, `after`): the pack's rule for a scratch follower holds for it.
//! The rule's generic tests, on small packs, are `vordr/tests/scratch_keys.rs`.
//!
//! test-pattern: pure (D): the pack text is read at build time; nothing runs.

use forseti::Canon;
use toml_edit::{DocumentMut, value};
use vordr::jobs::{FILE, JobPack, lint, load};

const REAL: &str = include_str!("../../.drgnx/jobs.toml");

fn loaded(text: &str) -> JobPack {
    load(text, FILE).unwrap_or_else(|e| panic!("{e:?}"))
}

fn errs(text: &str) -> String {
    lint(text, FILE)
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n")
}

/// The words of a resolved entry's KEY (`run`, or `steps`): each string is a word, and a script's words are split.
fn words_of(p: &JobPack, name: &str, key: &str) -> Vec<String> {
    let r = p.resolve(name).unwrap();
    let mut strings = vec![];
    if let Some(c) = r.get(key) {
        strings_of(c, &mut strings);
    }
    strings
        .iter()
        .flat_map(|s| s.split_whitespace().map(str::to_string))
        .collect()
}

/// The words of the first `cargo build` line of an artifact's steps (the steps are a script).
fn first_build_words(p: &JobPack, name: &str) -> Vec<String> {
    let r = p.resolve(name).unwrap();
    let mut strings = vec![];
    if let Some(c) = r.get("steps") {
        strings_of(c, &mut strings);
    }
    strings
        .iter()
        .flat_map(|s| s.lines())
        .find(|l| l.contains("cargo build"))
        .unwrap_or_default()
        .split_whitespace()
        .map(str::to_string)
        .collect()
}

/// The compile-affecting words of WORDS, each with its value: what a follower must share with the producer of its share, else
/// its view of the producer's folder holds units built for other features, and it compiles them in a view that is dropped.
fn compile_words(words: &[String]) -> Vec<String> {
    let mut out = vec![];
    let mut it = words.iter();
    // the profile of a test runner's own configuration (`--profile ci`) is no cargo build profile
    let runner = words.iter().any(|w| w == "nextest");
    while let Some(w) = it.next() {
        match w.as_str() {
            "--features" | "-F" | "--profile" | "--target" => {
                if let Some(v) = it.next()
                    && !(runner && w == "--profile")
                {
                    out.push(format!("{w} {v}"));
                }
            }
            "--all-features" | "--no-default-features" | "--release" | "--locked" => {
                out.push(w.clone());
            }
            _ => {}
        }
    }
    out.sort();
    out
}

/// Every string of a resolved value, in order.
fn strings_of(c: &Canon, out: &mut Vec<String>) {
    match c {
        Canon::Str(s) => out.push(s.clone()),
        Canon::List(l) => l.iter().for_each(|x| strings_of(x, out)),
        Canon::Plist(kv) => kv.iter().for_each(|(_, x)| strings_of(x, out)),
        Canon::Int(_) | Canon::Bool(_) => {}
    }
}

/// For each stage and artifact with `outputs-mode = "scratch"`, against the first stage of its `outputs-share` that keeps its
/// folder (the producer): the compile words that differ. Empty: the scratch views what it needs.
fn scratch_mismatches(p: &JobPack) -> Vec<String> {
    use forseti::OutputsMode::{Keep, Scratch};
    let mut bad = vec![];
    for s in p
        .stages
        .iter()
        .chain(&p.artifacts)
        .filter(|s| s.outputs_mode == Scratch)
    {
        let Some(producer) = p
            .stages
            .iter()
            .find(|x| x.outputs_share == s.outputs_share && x.outputs_mode == Keep)
        else {
            bad.push(format!(
                "{}: no producer of the share {:?}",
                s.name, s.outputs_share
            ));
            continue;
        };
        let theirs = if s.kind.is_some() {
            first_build_words(p, &s.name)
        } else {
            words_of(p, &s.name, "run")
        };
        let (a, b) = (
            compile_words(&theirs),
            compile_words(&words_of(p, &producer.name, "run")),
        );
        if a != b {
            bad.push(format!(
                "{}: {a:?} against {}: {b:?}",
                s.name, producer.name
            ));
        }
    }
    bad
}

/// Drgnx's own pack with the scratch keys on the test stage and the doc-test stage too: they view the build stage's folder.
fn real_pack_with_scratch() -> String {
    let mut doc: DocumentMut = REAL.parse().unwrap();
    for t in doc["stage"].as_array_of_tables_mut().unwrap().iter_mut() {
        if matches!(t["name"].as_str(), Some("nextest" | "doctest")) {
            t["outputs-share"] = value("compiled");
            t["outputs-mode"] = value("scratch");
        }
    }
    doc.to_string()
}

// [D] drgnx's pack with the scratch keys passes its own rule.
#[test]
fn drgnxs_pack_with_the_scratch_keys_has_followers_that_match_their_producer() {
    let text = real_pack_with_scratch();
    assert_eq!(errs(&text), "", "the pack with the keys lints clean");
    let p = loaded(&text);
    assert_eq!(scratch_mismatches(&p), Vec::<String>::new());
}

// [D] drgnx's own pack as it is: the conformance shards are scratch followers of the build stage (held-inputs findings
// 2026-12-20, P1), each needs `build`, and their cargo flags are build's, so their view of build's folder holds every unit
// they need, fresh.
#[test]
fn drgnxs_conformance_shards_are_scratch_followers_of_the_build_stage() {
    use forseti::OutputsMode::Scratch;
    assert_eq!(errs(REAL), "", "the pack lints clean");
    let p = loaded(REAL);
    assert_eq!(scratch_mismatches(&p), Vec::<String>::new());
    let shards: Vec<_> = p
        .stages
        .iter()
        .filter(|s| s.name.starts_with("conformance-"))
        .collect();
    assert_eq!(shards.len(), 3, "the three shards");
    for s in shards {
        assert_eq!(s.outputs_mode, Scratch, "{} keeps a folder", s.name);
        assert!(
            s.needs.iter().any(|n| n == "build"),
            "{} needs {:?}",
            s.name,
            s.needs
        );
    }
}
