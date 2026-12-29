//! `exchange`: two regular files swapped in one step (Linux `renameat2(RENAME_EXCHANGE)`, macOS
//! `renameatx_np(RENAME_SWAP)`), never through a link, and a missing file is an error, not a rename.
//! test-pattern: D (a temp folder; the files written, swapped, read back).

use std::os::unix::fs::symlink;

use eitri::{FsError, exchange, rename_new};

/// A name that is taken, by a file or by a link that leads nowhere, is left as it is, and so is the file that wanted it.
#[test]
fn a_rename_to_a_new_name_takes_only_a_free_one() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let [from, taken, link, free] =
            ["from", "taken", "link", "free"].map(|n| dir.path().join(n));
        eitri::replace_file(b, &from, b"the hub's render").unwrap();
        eitri::replace_file(b, &taken, b"the user's save").unwrap();
        symlink(dir.path().join("nowhere"), &link).unwrap();
        assert!(!rename_new(b, &from, &taken).unwrap());
        assert_eq!(
            eitri::read_string(b, &taken, 64).unwrap(),
            "the user's save"
        );
        assert!(!rename_new(b, &from, &link).unwrap());
        assert!(std::fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(
            eitri::read_string(b, &from, 64).unwrap(),
            "the hub's render"
        );
        assert!(rename_new(b, &from, &free).unwrap());
        assert_eq!(
            eitri::read_string(b, &free, 64).unwrap(),
            "the hub's render"
        );
        assert!(!from.exists());
        assert!(rename_new(b, &from, &free).is_err(), "nothing to rename");
    })
    .unwrap();
}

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
