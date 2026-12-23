//! Recorded keys: the listing with modes. The declared keys ignore the mode and keep their old values.

use super::*;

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

// [D] pure: a file's mode is in no declared key (phase 1 keeps every pass record), and the key of a fixed listing is
// the value that the key function gives since the set of listed units is in it (`passkey-v2`)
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
        k[PROJECT], "fdc09eb317db83a1cfb315bac96f47372e569ebcd5e23707fa657317b45731eb",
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
