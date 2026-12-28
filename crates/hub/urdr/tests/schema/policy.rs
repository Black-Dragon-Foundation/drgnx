//! Backup, refuse, drop and rebuild: one test per row of the failure table (design §4.4 with §9 answer 3).

use super::common::*;
use std::path::Path;
use urdr::schema::{
    Backup, By, Class, Opened, RebuildWhy, RefuseWhy, backup, open, restore, sweep,
};

fn bad(class: Class) -> urdr::schema::Schema {
    with(class, BAD, 1, create)
}

/// Where a file that is replaced is kept (no clean-up removes it), and not in the set of an install's snapshots.
fn kept_as_replaced(b: &Backup) -> bool {
    let path = b.path.to_string_lossy();
    path.contains("backup/replaced/") && !path.contains("pre-")
}

fn assert_backup_at(b2: &saman::Blocking, b: &Backup, number: u32, rows_in: i64) {
    assert!(eitri::fs::present(b2, &b.path), "{}", b.path.display());
    assert!(
        b.path.to_string_lossy().contains("pre-test") || kept_as_replaced(b),
        "{:?}",
        b.path
    );
    assert_eq!(b.from, number);
    assert!(b.bytes > 0);
    let c = urdr::open_readonly(&b.path).unwrap();
    let ok: String = c
        .query_row("pragma integrity_check", [], |r| r.get(0))
        .unwrap();
    assert_eq!(ok, "ok");
    assert_eq!(
        urdr::meta(&c, "schema").unwrap().as_deref(),
        Some(number.to_string().as_str())
    );
    let n: i64 = c
        .query_row("select count(*) from a", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, rows_in);
}

fn no_temp_files(b: &saman::Blocking, root: &Path) {
    if !eitri::fs::present(b, root) {
        return;
    }
    for e in eitri::fs::read_dir(b, root).unwrap().flatten() {
        let p = e.path();
        if eitri::fs::is_dir(b, &p) {
            no_temp_files(b, &p);
        } else {
            assert!(
                !p.to_string_lossy().ends_with(".tmp"),
                "a temporary file is left: {}",
                p.display()
            );
        }
    }
}

#[test]
fn a_migration_backs_up_first_and_the_backup_checks() {
    saman::entry(|b2| {
        for class in [Class::Source, Class::Live] {
            let dir = tempfile::tempdir().unwrap();
            let path = path_in(dir.path());
            file_at(&path, 1);
            let update = install(dir.path(), By::Update { accept_loss: false });
            let (_c, opened) = open(b2, &t(class), &path, &update).unwrap();
            let Opened::Migrated {
                from: 1,
                to: 3,
                backup: Some(b),
            } = opened
            else {
                panic!("{class:?}: {opened:?}");
            };
            assert_backup_at(b2, &b, 1, 1);
            no_temp_files(b2, &dir.path().join("backup"));
        }
    })
    .unwrap();
}

#[test]
fn a_step_that_fails_rolls_back_to_found_for_a_live_store_then_rebuilds() {
    saman::entry(|b2| {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        file_at(&path, 1);
        let (conn, opened) = open(
            b2,
            &bad(Class::Live),
            &path,
            &install(dir.path(), By::Update { accept_loss: false }),
        )
        .unwrap();
        assert!(conn.is_some());
        let Opened::Rebuilt {
            from: 1,
            why: RebuildWhy::StepFailed { to: 3, .. },
            backup: Some(b),
        } = opened
        else {
            panic!("{opened:?}");
        };
        assert_backup_at(b2, &b, 1, 1);
        assert!(kept_as_replaced(&b), "{:?}", b.path);
        drop(conn);
        assert_eq!(meta(&path, "schema").as_deref(), Some("3"), "made again");
        assert_eq!(rows(&path), 0, "the rows are gone from the live file");
        assert!(meta(&path, "rebuilt").is_some());
    })
    .unwrap();
}

#[test]
fn at_hub_start_no_store_of_the_user_or_of_the_hub_is_changed() {
    saman::entry(|b| {
        for class in [Class::Source, Class::Live] {
            // older: only the update moves it, in a copy
            for (at, newer) in [(1, false), (9, true)] {
                let dir = tempfile::tempdir().unwrap();
                let path = path_in(dir.path());
                file_at(&path, at);
                let before = eitri::fs::read(b, &path).unwrap();
                let inst = install(dir.path(), By::HubStart);
                let (conn, opened) = open(b, &t(class), &path, &inst).unwrap();
                assert!(conn.is_none(), "{class:?} at {at}");
                let Opened::Refused { found, why } = &opened else {
                    panic!("{class:?} at {at}: {opened:?}");
                };
                assert_eq!(*found, at);
                assert_eq!(
                    matches!(why, RefuseWhy::NeedsUpdate),
                    !newer,
                    "{class:?} at {at}: {why:?}"
                );
                assert_eq!(eitri::fs::read(b, &path).unwrap(), before);
                assert!(!eitri::fs::present(b, dir.path().join("backup")));
            }
            // unreadable: left where it is, never made again as an empty store
            let dir = tempfile::tempdir().unwrap();
            let path = path_in(dir.path());
            eitri::replace_file(
                b,
                &path,
                b"a long enough text that is not a database at all",
            )
            .unwrap();
            let before = eitri::fs::read(b, &path).unwrap();
            let inst = install(dir.path(), By::HubStart);
            let (conn, _) = open(b, &t(class), &path, &inst).unwrap();
            assert!(conn.is_none(), "{class:?}");
            assert_eq!(eitri::fs::read(b, &path).unwrap(), before, "{class:?}");
        }
    })
    .unwrap();
}

#[test]
fn without_the_users_answer_a_source_store_that_would_lose_data_is_refused() {
    saman::entry(|b| {
        // a failed step
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        file_at(&path, 1);
        let before = eitri::fs::read(b, &path).unwrap();
        let (conn, opened) = open(
            b,
            &bad(Class::Source),
            &path,
            &install(dir.path(), By::Update { accept_loss: false }),
        )
        .unwrap();
        assert!(conn.is_none());
        assert!(
            matches!(
                opened,
                Opened::Refused {
                    found: 1,
                    why: RefuseWhy::WouldLoseData(RebuildWhy::StepFailed { .. })
                }
            ),
            "{opened:?}"
        );
        assert_eq!(
            eitri::fs::read(b, &path).unwrap(),
            before,
            "the live file is unchanged"
        );
        assert!(
            eitri::fs::present(b, dir.path().join("backup").join("pre-test")),
            "the backup is kept"
        );

        // below base
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        file_at(&path, 1);
        let before = eitri::fs::read(b, &path).unwrap();
        let s = with(Class::Source, GOOD_FROM_TWO, 2, create);
        let inst = install(dir.path(), By::Update { accept_loss: false });
        let (conn, opened) = open(b, &s, &path, &inst).unwrap();
        assert!(conn.is_none());
        assert!(
            matches!(
                opened,
                Opened::Refused {
                    why: RefuseWhy::WouldLoseData(RebuildWhy::BelowBase),
                    ..
                }
            ),
            "{opened:?}"
        );
        assert_eq!(eitri::fs::read(b, &path).unwrap(), before);

        // unreadable
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        eitri::replace_file(
            b,
            &path,
            b"this is not a database, it is a long enough text to be read as a header",
        )
        .unwrap();
        let before = eitri::fs::read(b, &path).unwrap();
        let (conn, opened) = open(
            b,
            &t(Class::Source),
            &path,
            &install(dir.path(), By::Update { accept_loss: false }),
        )
        .unwrap();
        assert!(conn.is_none());
        assert!(
            matches!(
                opened,
                Opened::Refused {
                    why: RefuseWhy::WouldLoseData(RebuildWhy::Unreadable(_)),
                    ..
                }
            ),
            "{opened:?}"
        );
        assert_eq!(
            eitri::fs::read(b, &path).unwrap(),
            before,
            "never moved, never deleted"
        );
    })
    .unwrap();
    // with the loss taken, the unreadable file is the only whole copy: kept where no clean-up removes it
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        eitri::replace_file(b, &path, b"not a database, the only whole copy of the rows").unwrap();
        let before = eitri::fs::read(b, &path).unwrap();
        let (conn, opened) = open(
            b,
            &t(Class::Source),
            &path,
            &install(dir.path(), By::Update { accept_loss: true }),
        )
        .unwrap();
        assert!(conn.is_some(), "{opened:?}");
        let Opened::Rebuilt {
            backup: Some(kept), ..
        } = opened
        else {
            panic!("{opened:?}");
        };
        assert!(kept_as_replaced(&kept), "{}", kept.path.display());
        assert_eq!(eitri::fs::read(b, &kept.path).unwrap(), before);
    })
    .unwrap();
}

const GOOD_FROM_TWO: &[urdr::schema::Step] = &[GOOD[1]];

#[test]
fn under_update_with_accept_loss_a_source_store_is_rebuilt_and_refilled() {
    saman::entry(|b| {
        let s = bad(Class::Source);
        assert_eq!(s.refill, urdr::schema::Refill::Records);
        // without the user's answer: refused
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        file_at(&path, 1);
        let (conn, opened) = open(
            b,
            &s,
            &path,
            &install(dir.path(), By::Update { accept_loss: false }),
        )
        .unwrap();
        assert!(
            conn.is_none() && matches!(opened, Opened::Refused { .. }),
            "{opened:?}"
        );
        // with it, and under `store reset`: rebuilt, with the backup
        for by in [By::Update { accept_loss: true }, By::StoreReset] {
            let dir = tempfile::tempdir().unwrap();
            let path = path_in(dir.path());
            file_at(&path, 1);
            let (conn, opened) = open(b, &s, &path, &install(dir.path(), by)).unwrap();
            assert!(conn.is_some(), "{by:?}");
            assert!(
                matches!(
                    opened,
                    Opened::Rebuilt {
                        backup: Some(_),
                        why: RebuildWhy::StepFailed { .. },
                        ..
                    }
                ),
                "{by:?}: {opened:?}"
            );
        }
    })
    .unwrap();
}

#[test]
fn a_newer_source_is_never_written_or_deleted() {
    saman::entry(|b| {
        for by in [
            By::HubStart,
            By::Update { accept_loss: true },
            By::Update { accept_loss: false },
            By::StoreReset,
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = path_in(dir.path());
            file_at(&path, 9);
            let before = eitri::fs::read(b, &path).unwrap();
            let (conn, opened) =
                open(b, &t(Class::Source), &path, &install(dir.path(), by)).unwrap();
            assert!(conn.is_none(), "{by:?}");
            assert!(
                matches!(
                    opened,
                    Opened::Refused {
                        found: 9,
                        why: RefuseWhy::NewerSource
                    }
                ),
                "{by:?}: {opened:?}"
            );
            assert_eq!(eitri::fs::read(b, &path).unwrap(), before, "{by:?}");
        }
    })
    .unwrap();
}

#[test]
fn a_newer_live_store_is_backed_up_and_rebuilt() {
    saman::entry(|b2| {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        file_at(&path, 9);
        let (_c, opened) = open(
            b2,
            &t(Class::Live),
            &path,
            &install(dir.path(), By::Update { accept_loss: false }),
        )
        .unwrap();
        let Opened::Rebuilt {
            from: 9,
            why: RebuildWhy::Newer,
            backup: Some(b),
        } = opened
        else {
            panic!("{opened:?}");
        };
        assert!(eitri::fs::present(b2, &b.path));
        assert!(kept_as_replaced(&b), "{:?}", b.path);
        assert_eq!(b.from, 9);
        assert_eq!(meta(&path, "schema").as_deref(), Some("3"));
    })
    .unwrap();
}

#[test]
fn a_derived_store_rebuilds_without_backup() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        file_at(&path, 9);
        let (_c, opened) = open(
            b,
            &t(Class::Derived),
            &path,
            &install(dir.path(), By::HubStart),
        )
        .unwrap();
        assert!(
            matches!(
                opened,
                Opened::Rebuilt {
                    from: 9,
                    why: RebuildWhy::Newer,
                    backup: None
                }
            ),
            "{opened:?}"
        );
        assert!(
            !eitri::fs::present(b, dir.path().join("backup")),
            "no backup folder"
        );
    })
    .unwrap();
}

#[test]
fn a_backup_that_cannot_finish_refuses_and_leaves_the_file() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        file_at(&path, 1);
        let before = eitri::fs::read(b, &path).unwrap();
        // `pre-test` is a regular file: the folder cannot be made
        let root = dir.path().join("backup");
        eitri::fs::create_dir_all(b, &root).unwrap();
        eitri::replace_file(b, &root.join("pre-test"), b"in the way").unwrap();
        let (conn, opened) = open(
            b,
            &t(Class::Source),
            &path,
            &install(dir.path(), By::Update { accept_loss: false }),
        )
        .unwrap();
        assert!(conn.is_none());
        assert!(
            matches!(
                opened,
                Opened::Refused {
                    why: RefuseWhy::BackupFailed(_) | RefuseWhy::DiskFull,
                    ..
                }
            ),
            "{opened:?}"
        );
        assert_eq!(
            eitri::fs::read(b, &path).unwrap(),
            before,
            "the file is unchanged"
        );
        no_temp_files(b, &root);
    })
    .unwrap();
}

#[test]
fn restore_deletes_wal_and_shm_before_the_rename() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let live = path_in(dir.path());
        let snap = dir.path().join("snap.db");
        file_at(&snap, 1);
        file_at(&live, 1);
        // the live file changed after the snapshot, and has a WAL and a shm that are not the snapshot's
        rusqlite::Connection::open(&live)
            .unwrap()
            .execute("insert into a(x) values (8)", [])
            .unwrap();
        let wal = dir.path().join("t.db-wal");
        let shm = dir.path().join("t.db-shm");
        eitri::replace_file(b, &wal, b"old wal").unwrap();
        eitri::replace_file(b, &shm, b"old shm").unwrap();
        restore(b, &snap, &live).unwrap();
        assert!(!eitri::fs::present(b, &wal) && !eitri::fs::present(b, &shm));
        assert_eq!(rows(&live), 1, "the snapshot's rows");
        assert_eq!(meta(&live, "schema").as_deref(), Some("1"));
        no_temp_files(b, dir.path());
    })
    .unwrap();
}

#[test]
fn an_install_snapshot_is_not_made_twice() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        file_at(&path, 1);
        let inst = install(dir.path(), By::HubStart);
        let conn = urdr::open_readonly(&path).unwrap();
        let first = backup(b, &conn, &path, &inst).unwrap();
        let bytes = eitri::fs::read(b, &first.path).unwrap();
        drop(conn);
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute("insert into a(x) values (8)", [])
            .unwrap();
        let conn = urdr::open_readonly(&path).unwrap();
        let second = backup(b, &conn, &path, &inst).unwrap();
        assert_eq!(second.path, first.path);
        assert_eq!(
            eitri::fs::read(b, &second.path).unwrap(),
            bytes,
            "not made again"
        );
        assert_eq!(second.from, 1);
    })
    .unwrap();
}

#[test]
fn remove_derived_deletes_a_derived_store_with_its_side_files_and_refuses_the_rest() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        let side = |suffix: &str| {
            let mut name = path.as_os_str().to_owned();
            name.push(suffix);
            std::path::PathBuf::from(name)
        };
        for p in [path.clone(), side("-wal"), side("-shm"), side("-journal")] {
            eitri::replace_file(b, &p, b"x").unwrap();
        }
        for class in [Class::Source, Class::Live] {
            let refused = urdr::schema::remove_derived(b, &t(class), &path);
            assert!(refused.is_err(), "{class:?} is never deleted");
            assert!(eitri::fs::present(b, &path), "{class:?}: the file is kept");
        }
        urdr::schema::remove_derived(b, &t(Class::Derived), &path).unwrap();
        for p in [path.clone(), side("-wal"), side("-shm"), side("-journal")] {
            assert!(!eitri::fs::present(b, &p), "{} is gone", p.display());
        }
        // no file: nothing to do
        urdr::schema::remove_derived(b, &t(Class::Derived), &path).unwrap();
    })
    .unwrap();
}

#[test]
fn sweep_deletes_the_temporary_files_of_an_earlier_run() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let pre = dir.path().join("backup").join("pre-old");
        eitri::fs::create_dir_all(b, &pre).unwrap();
        eitri::replace_file(b, &pre.join("t.db.tmp"), b"half").unwrap();
        eitri::replace_file(b, &pre.join("t.db"), b"whole").unwrap();
        assert_eq!(sweep(b, &dir.path().join("backup")).unwrap(), 1);
        assert!(!eitri::fs::present(b, pre.join("t.db.tmp")));
        assert!(eitri::fs::present(b, pre.join("t.db")));
    })
    .unwrap();
}
