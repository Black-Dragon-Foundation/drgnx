//! drgnx's own pack: each stage that starts from the result of another (`outputs-from`) has the compile flags of that stage.
//!
//! test-pattern: pure (D): the pack text is read at build time; nothing runs.

use forseti::Canon;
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

/// The compile-affecting words of WORDS, each with its value: what a follower must share with the stage it starts from, else
/// that result holds units built for other features, and the runner stops the follower at its first compile.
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

/// For each stage with `outputs-from`, against the stage it names: the compile words that differ. Empty: the follower finds
/// every unit it needs.
fn mismatches(p: &JobPack) -> Vec<String> {
    let mut bad = vec![];
    for s in &p.stages {
        let Some(from) = &s.outputs_from else {
            continue;
        };
        let (a, b) = (
            compile_words(&words_of(p, &s.name, "run")),
            compile_words(&words_of(p, from, "run")),
        );
        if a != b {
            bad.push(format!("{}: {a:?} against {from}: {b:?}", s.name));
        }
    }
    bad
}

// [D] the rule finds a follower with other features than its build.
#[test]
fn a_follower_with_other_features_is_found() {
    let words = "\"--doc\", \"--features\", \"ratatoskr/test-hooks,ferja/test-hooks\"";
    assert_eq!(REAL.matches(words).count(), 1, "the doctest stage's flags");
    let other = REAL.replace(words, "\"--doc\", \"--features\", \"ferja/test-hooks\"");
    let bad = mismatches(&loaded(&other));
    assert!(bad.len() == 1 && bad[0].starts_with("doctest: "), "{bad:?}");
}

// [D] drgnx's own pack as it is: the test stages start from the result of the build stage of their check, none may compile, and
// their cargo flags are build's, so they find every unit they need.
#[test]
fn drgnxs_test_stages_start_from_the_build_stages_result() {
    assert_eq!(errs(REAL), "", "the pack lints clean");
    let p = loaded(REAL);
    assert_eq!(mismatches(&p), Vec::<String>::new());
    let followers: Vec<_> = p
        .stages
        .iter()
        .filter(|s| s.outputs_from.is_some())
        .collect();
    let mut names: Vec<_> = followers.iter().map(|s| s.name.as_str()).collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "conformance-1",
            "conformance-2",
            "conformance-3",
            "doctest",
            "nextest"
        ]
    );
    for s in followers {
        assert_eq!(s.outputs_from.as_deref(), Some("build"), "{}", s.name);
        assert_eq!(s.needs, ["build"], "{}", s.name);
        assert!(!s.may_build, "{} may compile", s.name);
    }
}
