//! The clean open (design §4.1 to §4.3): fresh, current, forward in one transaction, and the checks before the commit.

use super::common::*;
use rusqlite::Connection;
use urdr::schema::{
    APPLICATION_ID, By, Class, Opened, Place, RebuildWhy, Refill, RefuseWhy, Root, Schema, Step,
    Up, normalized, open,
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
            base: 1,
            create: orphan_create,
            steps: ORPHAN,
            refill: Refill::OwnerPass,
            commit: None,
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

fn offline(path: std::path::PathBuf, s: &'static Schema) -> urdr::StoreSpec {
    urdr::StoreSpec {
        path,
        mode: urdr::Mode::Offline,
        must_exist: false,
        schema: Some(s),
    }
}

/// The update's CLI writes into a file of the number it has, which may be an older build's (put back by `update --back`):
/// a number up to the chain's target opens read-write and is never migrated (one below the chain's base too); a file of
/// a newer build, a file with no number and a missing file are typed refusals with nothing created or written.
#[test]
fn offline_keeps_a_file_of_an_older_number_and_refuses_the_rest() {
    static TWO: std::sync::OnceLock<Schema> = std::sync::OnceLock::new();
    // a chain with one known number: 2 (its base and its target)
    let two = TWO.get_or_init(|| with(Class::Live, &[], 2, create_two));
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("t.db");
        assert!(matches!(
            urdr::open_store(b, &offline(file.clone(), two)),
            Err(urdr::Error::Missing)
        ));
        assert!(!eitri::fs::present(b, &file), "never created");
        file_at(&file, 3);
        let before = eitri::fs::read(b, &file).unwrap();
        assert!(matches!(
            urdr::open_store(b, &offline(file.clone(), two)),
            Err(urdr::Error::Schema { found: 3 })
        ));
        assert_eq!(eitri::fs::read(b, &file).unwrap(), before, "never written");
        Connection::open(&file)
            .unwrap()
            .execute("delete from meta where key = 'schema'", [])
            .unwrap();
        assert!(matches!(
            urdr::open_store(b, &offline(file.clone(), two)),
            Err(urdr::Error::Schema { found: 0 })
        ));
        // below the chain's base (2): kept as it is, and writable
        Connection::open(&file)
            .unwrap()
            .execute("insert into meta values ('schema', '1')", [])
            .unwrap();
        let conn = urdr::open_store(b, &offline(file.clone(), two)).unwrap();
        conn.execute("insert into meta values ('x', 'y')", [])
            .unwrap();
        let schema: String = conn
            .query_row("select value from meta where key = 'schema'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(schema, "1", "never migrated");
    })
    .unwrap();
}

/// A file that must be there: a missing one and an empty one are refused at each class, nothing is made, and the install's
/// record says it until the file is back.
#[test]
fn a_missing_or_empty_file_that_must_exist_is_refused_and_told() {
    saman::entry(|b| {
        for class in [Class::Source, Class::Live, Class::Derived] {
            let dir = tempfile::tempdir().unwrap();
            let path = path_in(dir.path());
            let (s, install) = (t(class), plain(&dir));
            let cfg = urdr::schema::Cfg {
                must_exist: true,
                ..urdr::schema::Cfg::default()
            };
            let look = || urdr::schema::open_with(b, &s, &path, &install, cfg).unwrap();
            let refused = Opened::Refused {
                found: 0,
                why: RefuseWhy::Missing(path.clone()),
            };
            let (conn, opened) = look();
            assert!(conn.is_none());
            assert_eq!(opened, refused);
            assert!(!eitri::fs::present(b, &path), "{class:?}: nothing is made");
            eitri::fs::write(b, &path, "").unwrap();
            assert_eq!(look().1, refused);
            assert_eq!(eitri::fs::read(b, &path).unwrap(), b"");
            let told = install.log.outcomes();
            assert_eq!(told.len(), 1, "{told:?}");
            assert_eq!(told[0].opened, refused);
            eitri::fs::remove_file(b, &path).unwrap();
            drop(open(b, &s, &path, &install).unwrap());
            assert_eq!(look().1, Opened::Current);
            assert!(install.log.outcomes().is_empty(), "it is there again");
        }
    })
    .unwrap();
}
