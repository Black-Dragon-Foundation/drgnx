//! `create_new_nocow` and `nocow_of`: a file made empty with NOCOW on btrfs, and on any other file system made as
//! `create_new` makes it, with the answer "no such flag". The folder is the build's (`CARGO_TARGET_TMPDIR`: btrfs on
//! the desktop's check container, whatever the file system there is on another machine); the oracle reads the flag with
//! rustix directly, never through eitri, and says which file system it found.

use std::os::fd::AsFd;
use std::path::Path;

use eitri::{create_new, create_new_nocow, nocow_of};
use rustix::fs::{IFlags, ioctl_getflags, statfs};

const BTRFS_SUPER_MAGIC: i128 = 0x9123_683e;

fn dir() -> tempfile::TempDir {
    tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap()
}

/// What the file system says of FILE: `Some(flag)` on btrfs, `None` on any other file system.
fn oracle(file: &Path) -> Option<bool> {
    let magic = i128::from(statfs(file.parent().unwrap()).unwrap().f_type);
    if magic != BTRFS_SUPER_MAGIC {
        return None;
    }
    let f = std::fs::File::open(file).unwrap();
    Some(ioctl_getflags(f.as_fd()).unwrap().contains(IFlags::NOCOW))
}

#[test]
fn a_nocow_file_is_made_empty_with_the_flag_where_the_file_system_has_it() {
    let dir = dir();
    let file = dir.path().join("code.db");
    assert!(create_new_nocow(&file, 0o600).unwrap());
    assert_eq!(std::fs::metadata(&file).unwrap().len(), 0);
    // btrfs: the flag is set; any other file system: no flag, no error
    assert_eq!(oracle(&file), oracle(&file).map(|_| true), "the flag");
    assert_eq!(nocow_of(&file).unwrap(), oracle(&file));
}

#[test]
fn a_file_made_the_plain_way_has_copy_on_write() {
    let dir = dir();
    let file = dir.path().join("work.db");
    assert!(create_new(&file, 0o600).unwrap());
    assert_eq!(oracle(&file), oracle(&file).map(|_| false), "no flag");
    assert_eq!(nocow_of(&file).unwrap(), oracle(&file));
}

#[test]
fn a_name_that_is_taken_keeps_its_data_and_its_state() {
    let dir = dir();
    let file = dir.path().join("code.db");
    eitri::replace_file(&file, b"mine").unwrap();
    assert!(!create_new_nocow(&file, 0o600).unwrap());
    assert_eq!(eitri::read_string(&file, 64).unwrap(), "mine");
    assert_eq!(oracle(&file), oracle(&file).map(|_| false), "still no flag");
}
