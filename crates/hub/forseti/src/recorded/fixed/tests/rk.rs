//! Recorded keys, phase 1: the fixed part of a key.

use std::collections::BTreeMap;

use super::super::*;

struct Own {
    artifacts: Vec<(String, String)>,
    env: Vec<(String, String)>,
    locks: Vec<(String, String)>,
    deps: Vec<(String, Option<String>)>,
    facts: BTreeMap<String, String>,
}

fn own() -> Own {
    Own {
        artifacts: vec![("a1".into(), "k1".into()), ("a2".into(), "k2".into())],
        env: vec![("X".into(), "1".into()), ("Y".into(), "2".into())],
        locks: vec![("Cargo.lock".into(), "b1".into())],
        deps: vec![("N".into(), Some("v".into()))],
        facts: BTreeMap::from([("kernel".to_string(), "6.1".to_string())]),
    }
}

fn hash(o: &Own, tweak: impl Fn(&mut FixedPart<'_>)) -> String {
    let mut f = FixedPart {
        entry_hash: "e",
        platform: "linux-x64",
        arch: "x86_64",
        toolchain_key: "t",
        artifact_keys: &o.artifacts,
        env: &o.env,
        locks: &o.locks,
        env_deps: &o.deps,
        facts: &o.facts,
    };
    tweak(&mut f);
    fixed_part(&f)
}

// [D] pure: each input, changed alone, gives another hash
#[test]
fn the_fixed_part_changes_with_each_input() {
    let o = own();
    let base = hash(&o, |_| {});
    let mut seen = vec![base.clone()];
    let mut check = |h: String, what: &str| {
        assert!(!seen.contains(&h), "{what} did not move the hash");
        seen.push(h);
    };
    check(hash(&o, |f| f.entry_hash = "e2"), "entry_hash");
    check(hash(&o, |f| f.platform = "linux-arm64"), "platform");
    check(hash(&o, |f| f.arch = "aarch64"), "arch");
    check(hash(&o, |f| f.toolchain_key = "t2"), "toolchain_key");
    let vary = |edit: &dyn Fn(&mut Own)| {
        let mut v = own();
        edit(&mut v);
        hash(&v, |_| {})
    };
    check(vary(&|v| v.artifacts[0].1 = "k9".into()), "artifact key");
    check(vary(&|v| v.env[0].1 = "9".into()), "env");
    check(vary(&|v| v.locks[0].1 = "b2".into()), "lock");
    check(vary(&|v| v.deps[0].1 = Some("w".into())), "env dep");
    check(
        vary(&|v| {
            v.facts.insert("kernel".into(), "6.2".into());
        }),
        "fact",
    );
}

// [D] pure: the same lists in another order give the same hash
#[test]
fn the_fixed_part_is_order_free() {
    let o = own();
    let mut r = own();
    r.artifacts.reverse();
    r.env.reverse();
    r.locks.push(("a.lock".into(), "b0".into()));
    let mut o2 = own();
    o2.locks.push(("a.lock".into(), "b0".into()));
    r.locks.reverse();
    assert_eq!(hash(&o, |_| {}), hash(&own(), |_| {}));
    assert_eq!(hash(&o2, |_| {}), hash(&r, |_| {}));
    let mut d = own();
    d.deps = vec![("B".into(), None), ("A".into(), Some("1".into()))];
    let mut d2 = own();
    d2.deps.reverse();
    d2.deps = vec![("A".into(), Some("1".into())), ("B".into(), None)];
    assert_eq!(hash(&d, |_| {}), hash(&d2, |_| {}));
}

// [D] pure: a variable that is not set differs from one that is empty
#[test]
fn an_unset_env_dep_differs_from_an_empty_one() {
    let mut unset = own();
    unset.deps = vec![("N".into(), None)];
    let mut empty = own();
    empty.deps = vec![("N".into(), Some(String::new()))];
    assert_ne!(hash(&unset, |_| {}), hash(&empty, |_| {}));
}

// [D] pure: the pack's words name the facts, and only those
#[test]
fn the_fact_words_round_trip() {
    for w in Fact::WORDS {
        assert_eq!(Fact::from_word(w).unwrap().word(), w);
    }
    assert!(Fact::from_word("clock").is_none());
}
