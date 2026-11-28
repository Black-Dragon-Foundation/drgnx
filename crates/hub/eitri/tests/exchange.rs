//! `exchange`: two regular files swapped in one step (Linux `renameat2(RENAME_EXCHANGE)`, macOS
//! `renameatx_np(RENAME_SWAP)`), never through a link, and a missing file is an error, not a rename.
//! test-pattern: D (a temp folder; the files written, swapped, read back).

use std::os::unix::fs::symlink;

use eitri::{FsError, exchange};

#[test]
fn two_files_trade_their_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (dir.path().join("a"), dir.path().join("b.drgnx-tmp"));
    eitri::replace_file(&a, b"the user's save").unwrap();
    eitri::replace_file(&b, b"the hub's render").unwrap();
    exchange(&a, &b).unwrap();
    assert_eq!(eitri::read_string(&a, 64).unwrap(), "the hub's render");
    assert_eq!(eitri::read_string(&b, 64).unwrap(), "the user's save");
}

#[test]
fn a_missing_side_is_refused_and_nothing_moves() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (dir.path().join("a"), dir.path().join("gone"));
    eitri::replace_file(&a, b"kept").unwrap();
    assert!(exchange(&a, &b).is_err());
    assert_eq!(eitri::read_string(&a, 64).unwrap(), "kept");
    assert!(!b.exists());
}

#[test]
fn a_link_is_never_swapped() {
    let dir = tempfile::tempdir().unwrap();
    let (a, real, link) = (
        dir.path().join("a"),
        dir.path().join("real"),
        dir.path().join("link"),
    );
    eitri::replace_file(&a, b"a").unwrap();
    eitri::replace_file(&real, b"real").unwrap();
    symlink(&real, &link).unwrap();
    let r = exchange(&a, &link);
    assert!(
        matches!(r, Err(FsError::Link { .. } | FsError::NotRegular)),
        "{r:?}"
    );
    assert_eq!(eitri::read_string(&a, 64).unwrap(), "a");
    assert!(std::fs::symlink_metadata(&link).unwrap().is_symlink());
}
