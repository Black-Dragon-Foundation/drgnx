//! Recorded keys: the fixed part of a key.

use std::collections::BTreeMap;

use super::super::*;

struct Own {
    artifacts: Vec<(String, String)>,
    facts: BTreeMap<String, String>,
}

fn own() -> Own {
    Own {
        artifacts: vec![("a1".into(), "k1".into()), ("a2".into(), "k2".into())],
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
        facts: &o.facts,
        recorder: "r1",
        trace_tables: "p1",
    };
    tweak(&mut f);
    fixed_part(&f)
}

// [D] pure: each of the six inputs, changed alone, gives another hash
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
    // F4: a fix of the recorder (its call table, its reducer) or of the preset's patterns misses every old manifest
    check(hash(&o, |f| f.recorder = "r2"), "recorder");
    check(hash(&o, |f| f.trace_tables = "p2"), "trace_tables");
    let vary = |edit: &dyn Fn(&mut Own)| {
        let mut v = own();
        edit(&mut v);
        hash(&v, |_| {})
    };
    check(vary(&|v| v.artifacts[0].1 = "k9".into()), "artifact key");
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
    assert_eq!(hash(&o, |_| {}), hash(&r, |_| {}));
}

// [D] pure: the pack's words name the facts, and only those
#[test]
fn the_fact_words_round_trip() {
    for w in Fact::WORDS {
        assert_eq!(Fact::from_word(w).unwrap().word(), w);
    }
    assert!(Fact::from_word("clock").is_none());
}
