//! The plan agrees with the open, and a property test over random events: every open ends in one typed state (design
//! §4.8 point 3).

use crate::common::*;
use proptest::prelude::*;
use std::path::Path;
use urdr::schema::{
    Action, By, Class, Opened, RebuildWhy, RefuseWhy, Schema, Step, Up, backup, normalized, open,
    plan,
};

const FAIL_AT_TWO: &[Step] = &[
    Step {
        to: 2,
        up: Up::Sql("alter table no_such_table add column q text"),
        foreign_keys_off: false,
    },
    GOOD[1],
];

fn read(b: &saman::Blocking, path: &Path) -> Option<Vec<u8>> {
    eitri::fs::read(b, path).ok()
}

#[test]
fn plan_matches_what_open_does() {
    saman::entry(|b| {
        struct Case {
            name: &'static str,
            schema: Schema,
            found: Option<u32>,
            action: Action,
            backup: bool,
        }
        let cases = [
            Case {
                name: "no file",
                schema: t(Class::Derived),
                found: None,
                action: Action::Make,
                backup: false,
            },
            Case {
                name: "at the target",
                schema: t(Class::Source),
                found: Some(3),
                action: Action::Keep,
                backup: false,
            },
            Case {
                name: "between base and target",
                schema: t(Class::Source),
                found: Some(1),
                action: Action::Migrate(1),
                backup: true,
            },
            Case {
                name: "a derived store of another number",
                schema: t(Class::Derived),
                found: Some(9),
                action: Action::RebuildDerived,
                backup: false,
            },
            Case {
                name: "a newer live store",
                schema: t(Class::Live),
                found: Some(9),
                action: Action::RebuildLosesData,
                backup: true,
            },
            Case {
                name: "a newer source store",
                schema: t(Class::Source),
                found: Some(9),
                action: Action::RefusedNewer,
                backup: false,
            },
            Case {
                name: "a source store below base",
                schema: with(Class::Source, &GOOD[1..], 2, create),
                found: Some(1),
                action: Action::RebuildLosesData,
                backup: true,
            },
        ];
        for c in cases {
            let dir = tempfile::tempdir().unwrap();
            let path = path_in(dir.path());
            let inst = install(dir.path(), By::Update { accept_loss: true });
            match c.found {
                None => {}
                Some(3) => drop(open(b, &c.schema, &path, &inst).unwrap()),
                Some(n) => file_at(&path, n),
            }
            let before = read(b, &path);
            let row = plan(b, &c.schema, &path).unwrap();
            assert_eq!(
                read(b, &path),
                before,
                "{}: the plan writes nothing",
                c.name
            );
            assert_eq!(row.action, c.action, "{}", c.name);
            assert_eq!(row.found, c.found, "{}", c.name);
            assert_eq!(row.target, c.schema.target(), "{}", c.name);
            assert_eq!(row.backup, c.backup, "{}", c.name);
            assert_eq!(row.bytes > 0, c.found.is_some(), "{}: bytes", c.name);
            let (conn, opened) = open(b, &c.schema, &path, &inst).unwrap();
            match (c.action, &opened) {
                (Action::Make, Opened::Fresh) | (Action::Keep, Opened::Current) => {}
                (Action::Migrate(n), Opened::Migrated { from, .. }) => assert_eq!(n, *from),
                (Action::RebuildDerived, Opened::Rebuilt { backup: None, .. }) => {}
                (
                    Action::RebuildLosesData,
                    Opened::Rebuilt {
                        backup: Some(_), ..
                    },
                ) => {}
                (
                    Action::RefusedNewer,
                    Opened::Refused {
                        why: RefuseWhy::NewerSource,
                        ..
                    },
                ) => {}
                (action, opened) => panic!("{}: plan {action:?}, open {opened:?}", c.name),
            }
            assert_eq!(
                conn.is_none(),
                c.action == Action::RefusedNewer,
                "{}",
                c.name
            );
        }
    })
    .unwrap();
}

#[derive(Clone, Debug)]
enum Event {
    Write,
    OpenWith(u8),
    FailStepAt(u8),
    CrashAfterBackup,
    PlaceNewerFile,
    FillDisk,
    Reopen,
}

fn event() -> impl Strategy<Value = Event> {
    prop_oneof![
        Just(Event::Write),
        (0u8..2).prop_map(Event::OpenWith),
        (2u8..4).prop_map(Event::FailStepAt),
        Just(Event::CrashAfterBackup),
        Just(Event::PlaceNewerFile),
        Just(Event::FillDisk),
        Just(Event::Reopen),
    ]
}

/// The binary: 0 is the newest (target 3), 1 an older one (target 2), 2 and 3 fail at that step.
fn binary(class: Class, k: u8) -> Schema {
    match k {
        0 => t(class),
        1 => with(class, OLD, 1, create_two),
        2 => with(class, FAIL_AT_TWO, 1, create),
        _ => with(class, BAD, 1, create),
    }
}

fn class_of(k: u8) -> Class {
    [Class::Source, Class::Live, Class::Derived][usize::from(k % 3)]
}

fn block_backups(b: &saman::Blocking, dir: &Path) {
    let root = dir.join("backup");
    eitri::fs::create_dir_all(b, &root).unwrap();
    let pre = root.join("pre-test");
    if !eitri::fs::present(b, &pre) {
        eitri::replace_file(b, &pre, b"in the way").unwrap();
    }
}

fn unblock_backups(b: &saman::Blocking, dir: &Path) {
    let pre = dir.join("backup").join("pre-test");
    if eitri::fs::is_file(b, &pre) {
        eitri::fs::remove_file(b, &pre).unwrap();
    }
}

fn no_temp_files(b: &saman::Blocking, dir: &Path) {
    let Ok(rd) = eitri::fs::read_dir(b, dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        if eitri::fs::is_dir(b, &p) {
            no_temp_files(b, &p);
        } else {
            assert!(!p.to_string_lossy().ends_with(".tmp"), "{}", p.display());
        }
    }
}

fn run(b2: &saman::Blocking, class_k: u8, events: &[Event]) {
    let class = class_of(class_k);
    let dir = tempfile::tempdir().unwrap();
    let path = path_in(dir.path());
    let mut last = 0u8;
    let mut block = false;
    for ev in events {
        let k = match ev {
            Event::Write => {
                if eitri::fs::present(b2, &path) {
                    let c = rusqlite::Connection::open(&path).unwrap();
                    let has: i64 = c
                        .query_row(
                            "select count(*) from sqlite_schema where name = 'a'",
                            [],
                            |r| r.get(0),
                        )
                        .unwrap();
                    if has == 1 {
                        c.execute("insert into a(x) values (1)", []).unwrap();
                    }
                }
                continue;
            }
            Event::CrashAfterBackup => {
                if eitri::fs::present(b2, &path) {
                    let s = binary(class, last);
                    let c = urdr::open_readonly(&path).unwrap();
                    backup(b2, &c, &s, &path, &install(dir.path(), By::HubStart)).unwrap();
                }
                continue;
            }
            Event::PlaceNewerFile => {
                for ext in ["", "-wal", "-shm"] {
                    let mut p = path.clone().into_os_string();
                    p.push(ext);
                    let p = std::path::PathBuf::from(p);
                    if eitri::fs::present(b2, &p) {
                        eitri::fs::remove_file(b2, &p).unwrap();
                    }
                }
                file_at(&path, 9);
                continue;
            }
            Event::FillDisk => {
                block = true;
                continue;
            }
            Event::OpenWith(k) | Event::FailStepAt(k) => *k,
            Event::Reopen => last,
        };
        last = k;
        let s = binary(class, k);
        let inst = install(dir.path(), By::HubStart);
        if block {
            block_backups(b2, dir.path());
        }
        let before = read(b2, &path);
        let found = if eitri::fs::present(b2, &path) {
            urdr::open_readonly(&path)
                .ok()
                .and_then(|c| urdr::meta(&c, "schema").ok().flatten())
                .and_then(|v| v.parse::<u32>().ok())
        } else {
            None
        };
        let (conn, opened) = open(b2, &s, &path, &inst).unwrap();
        match &opened {
            Opened::Refused { why, .. } => {
                assert!(conn.is_none(), "{opened:?}");
                assert_eq!(read(b2, &path), before, "a refused store is not written");
                if let RefuseWhy::WouldLoseData(w) = why {
                    assert_eq!(class, Class::Source);
                    assert!(matches!(w, RebuildWhy::StepFailed { .. }), "{w:?}");
                }
            }
            Opened::Migrated { backup: b, .. } | Opened::Rebuilt { backup: b, .. } => {
                assert!(conn.is_some());
                if class != Class::Derived {
                    let b = b.as_ref().expect("a backup is made before a change");
                    assert!(eitri::fs::present(b2, &b.path));
                } else {
                    assert!(b.is_none());
                }
            }
            Opened::Fresh | Opened::Current => assert!(conn.is_some()),
        }
        if let Some(c) = &conn {
            let fresh_dir = tempfile::tempdir().unwrap();
            let (fresh, _) = open(
                b2,
                &s,
                &path_in(fresh_dir.path()),
                &install(fresh_dir.path(), By::HubStart),
            )
            .unwrap();
            assert_eq!(
                normalized(c).unwrap(),
                normalized(&fresh.unwrap()).unwrap(),
                "no file is between two numbers"
            );
        }
        if class == Class::Source && found.is_some_and(|n| n > s.target()) {
            assert!(
                matches!(
                    opened,
                    Opened::Refused {
                        why: RefuseWhy::NewerSource,
                        ..
                    }
                ),
                "a newer source is never deleted or written: {opened:?}"
            );
        }
        // restart is idempotent: the same open again ends in the same place and writes nothing more
        let had = conn.is_some();
        drop(conn);
        let (again, second) = open(b2, &s, &path, &inst).unwrap();
        if had {
            assert_eq!(second, Opened::Current, "after {opened:?}");
            assert!(again.is_some());
        } else {
            assert!(matches!(second, Opened::Refused { .. }), "{second:?}");
        }
        drop(again);
        if block {
            unblock_backups(b2, dir.path());
            block = false;
        }
        no_temp_files(b2, dir.path());
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    #[test]
    fn property_every_open_ends_in_one_typed_state(
        class in 0u8..3,
        events in prop::collection::vec(event(), 1..10),
    ) {
        saman::entry(|b| run(b, class, &events)).expect("the test thread takes the token");
    }
}
