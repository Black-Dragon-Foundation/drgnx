//! `exchange`: two regular files swapped in one step (Linux `renameat2(RENAME_EXCHANGE)`, macOS
//! `renameatx_np(RENAME_SWAP)`), never through a link, and a missing file is an error, not a rename.
//! test-pattern: D (a temp folder; the files written, swapped, read back).

use std::os::unix::fs::symlink;

use eitri::{FsError, exchange};

#[test]
fn two_files_trade_their_bytes() {
    saman::entry(|b2| {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a"), dir.path().join("b.drgnx-tmp"));
        eitri::replace_file(b2, &a, b"the user's save").unwrap();
        eitri::replace_file(b2, &b, b"the hub's render").unwrap();
        exchange(b2, &a, &b).unwrap();
        assert_eq!(eitri::read_string(b2, &a, 64).unwrap(), "the hub's render");
        assert_eq!(eitri::read_string(b2, &b, 64).unwrap(), "the user's save");
    })
    .unwrap();
}

#[test]
fn a_missing_side_is_refused_and_nothing_moves() {
    saman::entry(|b2| {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a"), dir.path().join("gone"));
        eitri::replace_file(b2, &a, b"kept").unwrap();
        assert!(exchange(b2, &a, &b).is_err());
        assert_eq!(eitri::read_string(b2, &a, 64).unwrap(), "kept");
        assert!(!b.exists());
    })
    .unwrap();
}

#[test]
fn a_link_is_never_swapped() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let (a, real, link) = (
            dir.path().join("a"),
            dir.path().join("real"),
            dir.path().join("link"),
        );
        eitri::replace_file(b, &a, b"a").unwrap();
        eitri::replace_file(b, &real, b"real").unwrap();
        symlink(&real, &link).unwrap();
        let r = exchange(b, &a, &link);
        assert!(
            matches!(r, Err(FsError::Link { .. } | FsError::NotRegular)),
            "{r:?}"
        );
        assert_eq!(eitri::read_string(b, &a, 64).unwrap(), "a");
        assert!(std::fs::symlink_metadata(&link).unwrap().is_symlink());
    })
    .unwrap();
}
