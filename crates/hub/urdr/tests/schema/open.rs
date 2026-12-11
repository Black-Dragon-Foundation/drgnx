//! The clean open (design §4.1 to §4.3): fresh, current, forward in one transaction, and the checks before the commit.

use crate::common::*;
use rusqlite::Connection;
use urdr::schema::{
    APPLICATION_ID, By, Class, NumberIn, Opened, Place, RebuildWhy, Refill, RefuseWhy, Root,
    Schema, Step, Up, normalized, open,
};

fn plain(dir: &tempfile::TempDir) -> urdr::schema::Install {
    install(dir.path(), By::HubStart)
}

#[test]
fn no_file_is_fresh_at_the_target() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        let (conn, opened) = open(b, &t(Class::Derived), &path, &plain(&dir)).unwrap();
        assert_eq!(opened, Opened::Fresh);
        assert!(conn.is_some());
        drop(conn);
        assert_eq!(meta(&path, "schema").as_deref(), Some("3"));
        assert_eq!(app_id(&path), APPLICATION_ID);
        assert!(meta(&path, "instance").is_some_and(|i| !i.is_empty()));
    })
    .unwrap();
}

#[test]
fn a_file_at_the_target_is_current() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        let s = t(Class::Derived);
        drop(open(b, &s, &path, &plain(&dir)).unwrap());
        let before = eitri::fs::read(b, &path).unwrap();
        let (conn, opened) = open(b, &s, &path, &plain(&dir)).unwrap();
        assert_eq!(opened, Opened::Current);
        drop(conn);
        assert_eq!(
            eitri::fs::read(b, &path).unwrap(),
            before,
            "nothing written"
        );
    })
    .unwrap();
}

#[test]
fn a_file_between_base_and_target_migrates_in_one_transaction() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        file_at(&path, 1);
        let s = t(Class::Derived);
        let (conn, opened) = open(b, &s, &path, &plain(&dir)).unwrap();
        assert!(
            matches!(opened, Opened::Migrated { from: 1, to: 3, .. }),
            "{opened:?}"
        );
        let conn = conn.expect("a connection");
        assert_eq!(rows(&path), 1, "the row survives");
        let applied = meta(&path, "applied").expect("meta.applied");
        let applied: serde_json::Value = serde_json::from_str(&applied).unwrap();
        let steps: Vec<(u64, &str)> = applied
            .as_array()
            .unwrap()
            .iter()
            .map(|a| (a["to"].as_u64().unwrap(), a["commit"].as_str().unwrap()))
            .collect();
        assert_eq!(steps, vec![(2, "test"), (3, "test")]);
        // the schema equals a fresh file's
        let other = tempfile::tempdir().unwrap();
        let fresh_path = path_in(other.path());
        let (fresh, _) = open(b, &s, &fresh_path, &plain(&other)).unwrap();
        assert_eq!(
            normalized(&conn).unwrap(),
            normalized(&fresh.unwrap()).unwrap()
        );
    })
    .unwrap();
}

#[test]
fn application_id_zero_counts_as_ours_and_is_set_at_migration() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        file_at(&path, 1);
        assert_eq!(app_id(&path), 0);
        let (_conn, opened) = open(b, &t(Class::Derived), &path, &plain(&dir)).unwrap();
        assert!(matches!(opened, Opened::Migrated { .. }), "{opened:?}");
        assert_eq!(app_id(&path), APPLICATION_ID);
    })
    .unwrap();
}

#[test]
fn a_foreign_application_id_is_refused_and_kept() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        file_at(&path, 1);
        Connection::open(&path)
            .unwrap()
            .pragma_update(None, "application_id", 7)
            .unwrap();
        let before = eitri::fs::read(b, &path).unwrap();
        for class in [Class::Source, Class::Live, Class::Derived] {
            let (conn, opened) = open(b, &t(class), &path, &plain(&dir)).unwrap();
            assert!(conn.is_none());
            assert!(
                matches!(
                    opened,
                    Opened::Refused {
                        why: RefuseWhy::NotOurs(7),
                        ..
                    }
                ),
                "{class:?}: {opened:?}"
            );
            assert_eq!(
                eitri::fs::read(b, &path).unwrap(),
                before,
                "{class:?}: kept"
            );
        }
    })
    .unwrap();
}

fn orphan_create() -> String {
    "create table a(x integer); create table p(id integer primary key); \
     create table c(pid integer references p(id));"
        .into()
}

#[test]
fn foreign_key_violations_fail_the_step() {
    saman::entry(|b| {
        const ORPHAN: &[Step] = &[Step {
            to: 2,
            up: Up::Sql(
                "create table p(id integer primary key); \
             create table c(pid integer references p(id)); insert into c values (99);",
            ),
            foreign_keys_off: true,
        }];
        let s = Schema {
            file: "t.db",
            place: Place::One(Root::State, "t.db"),
            class: Class::Derived,
            number: NumberIn::Meta,
            base: 1,
            create: orphan_create,
            steps: ORPHAN,
            refill: Refill::OwnerPass,
        };
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        file_at(&path, 1);
        let (conn, opened) = open(b, &s, &path, &plain(&dir)).unwrap();
        assert!(conn.is_some());
        assert!(
            matches!(
                opened,
                Opened::Rebuilt {
                    why: RebuildWhy::CheckFailed(_),
                    ..
                }
            ),
            "{opened:?}"
        );
    })
    .unwrap();
}
