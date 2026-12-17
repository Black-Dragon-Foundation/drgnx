//! Recorded keys, phase 1: a tree file that a stage's `run` names is in the key of every unit of the stage.

use super::*;

const UNITS: &str = "a crates/a\nb crates/b a\n";

fn canon_with_run(words: &[&str]) -> Canon {
    Canon::Plist(vec![(
        "run".into(),
        Canon::List(words.iter().map(|w| Canon::Str((*w).into())).collect()),
    )])
}

fn keys(canon: &Canon, script_blob: &str) -> BTreeMap<String, String> {
    let id = StageId {
        stage: "nextest".into(),
        key: key_cfg(canon, &["crates/**".to_string()], &[], true),
        ..StageId::default()
    };
    let files = vec![
        TreeFile::new("crates/a/src/lib.rs", 0o100644, "a1"),
        TreeFile::new("crates/b/src/lib.rs", 0o100644, "b1"),
        TreeFile::new("test/jobs/x.sh", 0o100644, script_blob),
    ];
    id.unit_keys(&read_units("lines", UNITS).unwrap(), &files)
}

// [D] pure: an edit of the script that `run` names moves the key of every unit, though `inputs` do not match it
#[test]
fn a_script_named_in_run_is_in_every_units_key() {
    let canon = canon_with_run(&["bash", "test/jobs/x.sh", "--", "{rows}"]);
    let (one, two) = (keys(&canon, "s1"), keys(&canon, "s2"));
    assert_eq!(one.len(), 2);
    for unit in ["a", "b"] {
        assert_ne!(one[unit], two[unit], "{unit}");
    }
}

// [D] pure: a word that names no tree file adds nothing: the keys equal those of a stage that never names the word
#[test]
fn a_run_word_that_is_no_tree_file_adds_nothing() {
    let named = canon_with_run(&["bash", "--", "{rows}"]);
    let bare = canon_with_run(&["bash"]);
    let ids = |c: &Canon| key_cfg(c, &[], &[], true).extras.files;
    assert_eq!(ids(&named), ["bash", "--", "{rows}"]);
    // the tree has no file by those names: an edit of the script (not named) moves no key
    assert_eq!(keys(&named, "s1")["a"], keys(&named, "s2")["a"]);
    assert_eq!(ids(&bare), ["bash"]);
}

// ---- a traced stage: one key for every unit, the fixed part ------------------------------------------------------------

use forseti::recorded::Fact;

fn traced() -> StageId {
    StageId {
        stage: "nextest".into(),
        key: key_cfg(&Canon::Plist(vec![]), &[], &[], true),
        recorded: Some(vec![Fact::Kernel]),
        ..StageId::default()
    }
}

fn uc() -> UnitCache {
    UnitCache {
        list: vec!["units".into()],
        reader: "lines".into(),
        dialect: Some("args:--package={name}".into()),
        template: vec!["run".into(), ROWS.into()],
        files: Some(Arc::new(vec![TreeFile::new(
            "crates/a/lib.rs",
            0o100644,
            "a1",
        )])),
        ..UnitCache::default()
    }
}

fn kernel(k: &str) -> BTreeMap<String, String> {
    BTreeMap::from([("kernel".to_string(), k.to_string())])
}

// [D] pure: with the key facts of the runner, every unit's key is the stage's fixed part, and a manifest under it is a
// record: when each unit has one, the job is a no-op; the run remembers the fixed part for the end
#[test]
fn a_traced_stage_keys_every_unit_by_its_fixed_part() {
    let id = traced();
    let fixed = id.fixed_part(&kernel("k1")).unwrap();
    let have = |_: &str, k: &str| (k == fixed).then_some(5);
    let a = answer_at(&uc(), &id, UNITS, false, 10, &have, Some(&kernel("k1")));
    assert!(a.skip && a.argv.is_none(), "{a:?}");
    let run = a.run.unwrap();
    assert_eq!(run.fixed.as_deref(), Some(fixed.as_str()));
    assert!(run.keys.values().all(|k| *k == fixed));
    // another kernel: the same manifests are under another fixed part, so every unit runs
    let b = answer_at(&uc(), &id, UNITS, false, 10, &have, Some(&kernel("k2")));
    assert!(!b.skip && b.argv.is_some(), "{b:?}");
}

// [D] pure: with no key facts no lookup is made, whatever records exist: every unit runs and the run has no lookup
#[test]
fn a_traced_stage_without_key_facts_makes_no_lookup() {
    let id = traced();
    let all = |_: &str, _: &str| Some(5);
    let a = answer_at(&uc(), &id, UNITS, false, 10, &all, None);
    assert!(!a.skip, "{a:?}");
    assert_eq!(
        a.argv.as_deref(),
        Some(
            &[
                "run".to_string(),
                "--package=a".into(),
                "--package=b".into()
            ][..]
        )
    );
    let run = a.run.unwrap();
    assert_eq!(run.fixed, None);
    assert_eq!(run.record, ["a", "b"]);
}
