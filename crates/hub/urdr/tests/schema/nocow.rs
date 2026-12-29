//! NOCOW on the files of a derived store (the user, 2026-12-10: `+C` on the stores that can be made again, copy-on-write
//! and its checksums for the source and live stores). The folder is the build's (`CARGO_TARGET_TMPDIR`: btrfs on the
//! desktop's check container, whatever the file system there is on another machine). `eitri::nocow_of` says `Some(flag)`
//! on btrfs and `None` on a file system with no such flag, and the tests say what each file must say there.

use super::common::*;
use std::path::{Path, PathBuf};
use urdr::schema::{By, Class, open};

fn dir() -> tempfile::TempDir {
    tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap()
}

fn side(db: &Path, ext: &str) -> PathBuf {
    let mut name = db.as_os_str().to_owned();
    name.push(ext);
    PathBuf::from(name)
}

/// What a file must say: the flag on btrfs (WANT), nothing elsewhere. The file system is read off a plain file there.
fn must_say(b: &saman::Blocking, want: bool, probe: &Path) -> Option<bool> {
    eitri::nocow_of(b, probe).unwrap().map(|_| want)
}

/// A store of CLASS made new and written to (so that its WAL and shared-memory file are there while it is open): each
/// file of EXTS (`""` is the database) must say NOCOW when WANT.
fn made_new(class: Class, exts: &[&str], want: bool) {
    saman::entry(|b| {
        let dir = dir();
        let probe = dir.path().join("probe");
        eitri::create_new(b, &probe, 0o600).unwrap();
        let path = path_in(dir.path());
        let (conn, opened) = open(b, &t(class), &path, &install(dir.path(), By::HubStart)).unwrap();
        let conn = conn.unwrap_or_else(|| panic!("{opened:?}"));
        conn.execute("insert into a(x) values (1)", []).unwrap();
        for ext in exts {
            let file = side(&path, ext);
            assert!(eitri::fs::present(b, &file), "{}", file.display());
            assert_eq!(
                eitri::nocow_of(b, &file).unwrap(),
                must_say(b, want, &probe),
                "{class:?}: {}",
                file.display()
            );
        }
    })
    .unwrap();
}

#[test]
fn a_new_derived_store_file_is_nocow() {
    made_new(Class::Derived, &[""], true);
}

#[test]
fn a_new_derived_stores_wal_and_shm_are_nocow() {
    made_new(Class::Derived, &["-wal", "-shm"], true);
}

#[test]
fn a_new_source_or_live_store_is_copy_on_write_in_all_its_files() {
    made_new(Class::Source, &["", "-wal", "-shm"], false);
    made_new(Class::Live, &["", "-wal", "-shm"], false);
}

#[test]
fn a_migrated_derived_store_gets_its_side_files_with_the_flag_too() {
    saman::entry(|b| {
        let dir = dir();
        let probe = dir.path().join("probe");
        eitri::create_new(b, &probe, 0o600).unwrap();
        let path = path_in(dir.path());
        // number 1 of a chain that reaches 3: moved forward, not made again
        file_at(&path, 1);
        let (conn, opened) = open(
            b,
            &t(Class::Derived),
            &path,
            &install(dir.path(), By::HubStart),
        )
        .unwrap();
        let conn = conn.unwrap_or_else(|| panic!("{opened:?}"));
        assert!(
            matches!(opened, urdr::schema::Opened::Migrated { .. }),
            "{opened:?}"
        );
        conn.execute("insert into a(x) values (1)", []).unwrap();
        for ext in ["-wal", "-shm"] {
            let file = side(&path, ext);
            assert_eq!(
                eitri::nocow_of(b, &file).unwrap(),
                must_say(b, true, &probe),
                "{}",
                file.display()
            );
        }
    })
    .unwrap();
}

#[test]
fn a_kept_derived_store_keeps_its_file_and_its_side_files_get_the_flag() {
    saman::entry(|b| {
        let dir = dir();
        let probe = dir.path().join("probe");
        eitri::create_new(b, &probe, 0o600).unwrap();
        let s = t(Class::Derived);
        let path = path_in(dir.path());
        // a file made by an older binary: current, plain, copy-on-write, no side files
        file_at(&path, 3);
        let (conn, opened) = open(b, &s, &path, &install(dir.path(), By::HubStart)).unwrap();
        let conn = conn.unwrap_or_else(|| panic!("{opened:?}"));
        conn.execute("insert into a(x) values (1)", []).unwrap();
        // a file of a build before the flag is made again once, with its rows, and now has the flag
        assert_eq!(
            eitri::nocow_of(b, &path).unwrap(),
            must_say(b, true, &probe),
            "the kept file"
        );
        for ext in ["-wal", "-shm"] {
            let file = side(&path, ext);
            assert_eq!(
                eitri::nocow_of(b, &file).unwrap(),
                must_say(b, true, &probe),
                "{}",
                file.display()
            );
        }
    })
    .unwrap();
}

#[test]
fn a_derived_file_without_nocow_is_remade_once_and_keeps_every_row() {
    saman::entry(|b| {
        let dir = dir();
        let probe = dir.path().join("probe");
        eitri::create_new(b, &probe, 0o600).unwrap();
        let s = t(Class::Derived);
        let path = path_in(dir.path());
        file_at(&path, 3);
        {
            let c = rusqlite::Connection::open(&path).unwrap();
            c.execute("insert into a(x) values (7), (8)", []).unwrap();
        }
        let (conn, opened) = open(b, &s, &path, &install(dir.path(), By::HubStart)).unwrap();
        let conn = conn.unwrap_or_else(|| panic!("{opened:?}"));
        let rows: i64 = conn
            .query_row("select sum(x) from a", [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            rows, 22,
            "every row is there: the 7 of the file, and 7 and 8"
        );
        assert_eq!(
            eitri::nocow_of(b, &path).unwrap(),
            must_say(b, true, &probe)
        );
        drop(conn);
        // the second open finds the flag: nothing is made again
        let before = eitri::fs::metadata(b, &path).unwrap();
        let (again, _) = open(b, &s, &path, &install(dir.path(), By::HubStart)).unwrap();
        drop(again.unwrap());
        let after = eitri::fs::metadata(b, &path).unwrap();
        use std::os::unix::fs::MetadataExt;
        assert_eq!(before.ino(), after.ino(), "the file is the same one");
    })
    .unwrap();
}

#[test]
fn a_store_of_record_never_gets_nocow() {
    saman::entry(|b| {
        let dir = dir();
        let probe = dir.path().join("probe");
        eitri::create_new(b, &probe, 0o600).unwrap();
        for class in [Class::Source, Class::Live] {
            let path = path_in(dir.path());
            file_at(&path, 3);
            let (conn, opened) =
                open(b, &t(class), &path, &install(dir.path(), By::HubStart)).unwrap();
            drop(conn.unwrap_or_else(|| panic!("{opened:?}")));
            assert_eq!(
                eitri::nocow_of(b, &path).unwrap(),
                must_say(b, false, &probe),
                "{class:?}"
            );
            eitri::fs::remove_file(b, &path).unwrap();
        }
    })
    .unwrap();
}
