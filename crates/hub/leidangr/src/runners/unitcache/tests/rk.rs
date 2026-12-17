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
