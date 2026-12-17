//! Recorded keys, phase 1: the listing with modes. The declared keys ignore the mode and keep their old values, and
//! `declared_paths` names exactly the files a key feeds.

use super::*;
use proptest::prelude::*;

fn stage<'a>(inputs: &'a [String], ignore: &'a [String]) -> StageKey<'a> {
    StageKey {
        stage: "nextest",
        options: "",
        platform: "linux-x64:sha256:aa",
        entry_hash: "e1",
        inputs,
        key_ignore: ignore,
    }
}

fn unit(name: &str, deps: &[&str]) -> UnitDef {
    UnitDef {
        name: name.into(),
        dir: format!("crates/{name}"),
        deps: deps.iter().map(|d| d.to_string()).collect(),
    }
}

// [D] pure: a file's mode is in no declared key (phase 1 keeps every pass record), and the key of a fixed listing is
// the value that the key function gave before the listing had modes
#[test]
fn declared_keys_ignore_the_mode() {
    let plain = vec![
        TreeFile::new("a.rs", 0o100644, "b1"),
        TreeFile::new("b/c.rs", 0o100644, "b2"),
    ];
    let other = vec![
        TreeFile::new("a.rs", 0o100755, "b1"),
        TreeFile {
            mode: None,
            ..TreeFile::new("b/c.rs", 0o120000, "b2")
        },
    ];
    let k = unit_keys(&stage(&[], &[]), &[], &plain, &Extras::default());
    assert_eq!(
        k,
        unit_keys(&stage(&[], &[]), &[], &other, &Extras::default())
    );
    assert_eq!(
        k[PROJECT], "79bcfa225a06b0a81ce861c873f963338726994fc57027a92c2dd67ff24a845a",
        "the key of this listing changed: every pass record would miss"
    );
}

// [D] pure: the listing digest covers path, mode and blob, and not the order of the files
#[test]
fn the_listing_digest_covers_the_mode_and_not_the_order() {
    let a = vec![
        TreeFile::new("a", 0o100644, "1"),
        TreeFile::new("b", 0o100755, "2"),
    ];
    let rev: Vec<TreeFile> = a.iter().rev().cloned().collect();
    assert_eq!(listing_digest(&a), listing_digest(&rev));
    let mut mode = a.clone();
    mode[1].mode = Some(0o100644);
    assert_ne!(listing_digest(&a), listing_digest(&mode));
    let mut blob = a.clone();
    blob[0].blob = "3".into();
    assert_ne!(listing_digest(&a), listing_digest(&blob));
    assert_eq!(git_mode(0o100664), 0o100644);
    assert_eq!(git_mode(0o100775), 0o100755);
    assert_eq!(git_mode(0o120777), 0o120000);
}

// [D] pure: an old row `[path, blob]` decodes with no mode
#[test]
fn an_old_row_decodes_with_no_mode() {
    let old: Vec<TreeFile> = serde_json::from_str(r#"[["a.rs","b1"]]"#).unwrap();
    assert_eq!(
        old,
        vec![TreeFile {
            path: "a.rs".into(),
            mode: None,
            blob: "b1".into()
        }]
    );
    let new: Vec<TreeFile> = serde_json::from_str(
        &serde_json::to_string(&vec![TreeFile::new("a.rs", 0o100755, "b1")]).unwrap(),
    )
    .unwrap();
    assert_eq!(new[0].mode, Some(0o100755));
}

fn listing() -> impl Strategy<Value = Vec<TreeFile>> {
    let names = prop::sample::select(vec![
        "Cargo.lock",
        "README.md",
        "crates/a/src/lib.rs",
        "crates/a/notes.md",
        "crates/b/src/lib.rs",
        "crates/c/src/lib.rs",
        "docs/guide.md",
        "scripts/ci.sh",
    ]);
    prop::collection::btree_map(names, "[a-f0-9]{1,6}", 1..8).prop_map(|m| {
        m.into_iter()
            .map(|(p, b)| TreeFile::new(p, 0o100644, b))
            .collect()
    })
}

proptest! {
    // [D] pure (property): removing a path of `declared_paths` changes the key; removing any other path does not
    #[test]
    fn declared_paths_equal_the_files_that_unit_keys_feeds(files in listing(), u in 0usize..3) {
        let units = vec![unit("a", &[]), unit("b", &["a"]), unit("c", &[])];
        let extras = Extras::default();
        let name = units[u].name.clone();
        let st = stage(&[], &[]);
        let key = unit_keys(&st, &units, &files, &extras)[&name].clone();
        let declared = declared_paths(&st, &units, &files, &extras, &name);
        for f in &files {
            let rest: Vec<TreeFile> = files.iter().filter(|x| x.path != f.path).cloned().collect();
            let moved = unit_keys(&st, &units, &rest, &extras)[&name] != key;
            prop_assert_eq!(moved, declared.contains(&f.path), "{}", f.path);
        }
    }
}
