//! `create_new_nocow` and `nocow_of`: a file made empty with NOCOW on btrfs, and on any other file system made as
//! `create_new` makes it, with the answer "no such flag". The folder is the build's (`CARGO_TARGET_TMPDIR`: btrfs on
//! the desktop's check container, whatever the file system there is on another machine); the oracle reads the flag with
//! rustix directly, never through eitri, and says which file system it found.

use eitri::{create_new, create_new_nocow, nocow_of};

fn dir() -> tempfile::TempDir {
    tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap()
}

// what the file system says of FILE, by the system's own calls: `Some(flag)` on btrfs, `None` on any other file system
#[cfg_attr(target_os = "linux", path = "linux/cow.rs")]
#[cfg_attr(not(target_os = "linux"), path = "darwin/cow.rs")]
mod flag;
use flag::oracle;

#[test]
fn a_nocow_file_is_made_empty_with_the_flag_where_the_file_system_has_it() {
    saman::entry(|b| {
        let dir = dir();
        let file = dir.path().join("code.db");
        assert!(create_new_nocow(b, &file, 0o600).unwrap());
        assert_eq!(std::fs::metadata(&file).unwrap().len(), 0);
        // btrfs: the flag is set; any other file system: no flag, no error
        assert_eq!(oracle(&file), oracle(&file).map(|_| true), "the flag");
        assert_eq!(nocow_of(b, &file).unwrap(), oracle(&file));
    })
    .unwrap();
}

#[test]
fn a_file_made_the_plain_way_has_copy_on_write() {
    saman::entry(|b| {
        let dir = dir();
        let file = dir.path().join("work.db");
        assert!(create_new(b, &file, 0o600).unwrap());
        assert_eq!(oracle(&file), oracle(&file).map(|_| false), "no flag");
        assert_eq!(nocow_of(b, &file).unwrap(), oracle(&file));
    })
    .unwrap();
}

#[test]
fn a_name_that_is_taken_keeps_its_data_and_its_state() {
    saman::entry(|b| {
        let dir = dir();
        let file = dir.path().join("code.db");
        eitri::replace_file(b, &file, b"mine").unwrap();
        assert!(!create_new_nocow(b, &file, 0o600).unwrap());
        assert_eq!(eitri::read_string(b, &file, 64).unwrap(), "mine");
        assert_eq!(oracle(&file), oracle(&file).map(|_| false), "still no flag");
    })
    .unwrap();
}
