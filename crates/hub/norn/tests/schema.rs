//! work.db's schema chain: the generated tests, a file that a rebuild would empty refused at hub start, and the update's
//! accepted loss (a backup, a file made again with a `rebuilt` note).

use std::path::Path;

use urdr::schema::{By, Install, Opened, RefuseWhy};

urdr::schema_tests!(norn::schema::CHAIN);

fn install(dir: &Path, by: By) -> Install {
    Install {
        commit: "test",
        backup_root: dir.join("backup"),
        log: urdr::schema::Log::default(),
        by,
    }
}

fn older_work_db(b: &saman::Blocking, file: &Path) {
    crate::seeded_work_db(
        b,
        file,
        &[
            "update meta set value = '19' where key = 'schema'",
            "insert into event (at, kind) values (1.0, 'old')",
        ],
    );
}

fn meta(file: &Path, key: &str) -> Option<String> {
    let c = urdr::open_readonly(file).unwrap();
    c.query_row("select value from meta where key = ?1", [key], |r| r.get(0))
        .ok()
}

#[test]
fn an_older_work_db_is_refused_at_hub_start_and_left_as_it_was() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("work.db");
        older_work_db(b, &file);
        let before = eitri::fs::read(b, &file).unwrap();
        let (conn, opened) = urdr::schema::open_with(
            b,
            &norn::schema::CHAIN,
            &file,
            &install(d.path(), By::HubStart),
            urdr::schema::Cfg {
                file_mode: 0o600,
                synchronous_full: false,
                ..urdr::schema::Cfg::default()
            },
        )
        .unwrap();
        assert!(conn.is_none());
        assert!(
            matches!(
                opened,
                Opened::Refused {
                    found: 19,
                    why: RefuseWhy::WouldLoseData(_)
                }
            ),
            "{opened:?}"
        );
        assert_eq!(eitri::fs::read(b, &file).unwrap(), before, "never written");
    })
    .unwrap();
}

#[test]
fn an_accepted_loss_backs_the_work_db_up_and_makes_it_again() {
    saman::entry(|b2| {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("work.db");
        older_work_db(b2, &file);
        let (conn, opened) = urdr::schema::open_with(
            b2,
            &norn::schema::CHAIN,
            &file,
            &install(d.path(), By::Update { accept_loss: true }),
            urdr::schema::Cfg {
                file_mode: 0o600,
                synchronous_full: false,
                ..urdr::schema::Cfg::default()
            },
        )
        .unwrap();
        drop(conn);
        let Opened::Rebuilt {
            from,
            backup: Some(b),
            ..
        } = opened
        else {
            panic!("not rebuilt with a backup: {opened:?}");
        };
        assert_eq!(from, 19);
        let old = urdr::open_readonly(&b.path).unwrap();
        let n: i64 = old
            .query_row("select count(*) from event", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1, "the backup holds the old rows");
        assert_eq!(
            meta(&file, "schema").as_deref(),
            Some(norn::schema::SCHEMA.to_string().as_str())
        );
        assert!(meta(&file, "rebuilt").is_some_and(|r| r.contains("\"from\":19")));
        assert!(meta(&file, "instance").is_some_and(|i| i != "fixture"));
        let c = urdr::open_readonly(&file).unwrap();
        let events: i64 = c
            .query_row("select count(*) from event", [], |r| r.get(0))
            .unwrap();
        assert_eq!(events, 0, "empty: the records come again from the docs");
    })
    .unwrap();
}

/// The `sqlite_schema` type of NAME (`table`, `view`), or none.
fn object_type(c: &urdr::Connection, name: &str) -> Option<String> {
    c.query_row(
        "select type from sqlite_schema where name = ?1",
        [name],
        |r| r.get(0),
    )
    .ok()
}

#[test]
fn a_new_work_db_keeps_its_number_and_its_keys_in_the_meta_table_and_has_no_kv() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("work.db");
        eitri::create_new(b, &file, 0o600).unwrap();
        let mut conn = urdr::open_scratch(&file).unwrap();
        urdr::schema::make_on(&mut conn, &norn::schema::CHAIN).unwrap();
        let schema: String = conn
            .query_row("select value from meta where key = 'schema'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(schema, norn::schema::SCHEMA.to_string());
        assert_eq!(object_type(&conn, "meta").as_deref(), Some("table"));
        assert_eq!(object_type(&conn, "kv"), None, "one table of keys");
        let compat: Option<String> = conn
            .query_row(
                "select value from meta where key = 'compat-read'",
                [],
                |r| r.get(0),
            )
            .ok();
        assert!(compat.is_some(), "the read views' level is a key of meta");
    })
    .unwrap();
}

#[test]
fn a_work_db_of_schema_22_moves_its_kv_rows_into_meta_and_drops_kv() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("work.db");
        eitri::create_new(b, &file, 0o600).unwrap();
        {
            let conn = urdr::open_scratch(&file).unwrap();
            conn.execute_batch(include_str!("../schema/work.db/22.sql"))
                .unwrap();
            conn.execute_batch(
                "insert into kv (key, value) values ('schema', '22'), ('instance', 'kept'), ('log-version', '5');",
            )
            .unwrap();
        }
        let (conn, opened) = urdr::schema::open_with(
            b,
            &norn::schema::CHAIN,
            &file,
            &install(d.path(), By::HubStart),
            urdr::schema::Cfg {
                file_mode: 0o600,
                synchronous_full: false,
                ..urdr::schema::Cfg::default()
            },
        )
        .unwrap();
        assert!(
            matches!(opened, Opened::Migrated { from: 22, .. }),
            "{opened:?}"
        );
        let conn = conn.unwrap();
        assert_eq!(object_type(&conn, "meta").as_deref(), Some("table"));
        assert_eq!(object_type(&conn, "kv"), None);
        let get = |key: &str| -> Option<String> {
            conn.query_row("select value from meta where key = ?1", [key], |r| r.get(0))
                .ok()
        };
        assert_eq!(
            get("schema").as_deref(),
            Some(norn::schema::SCHEMA.to_string().as_str())
        );
        assert_eq!(get("instance").as_deref(), Some("kept"));
        assert_eq!(get("log-version").as_deref(), Some("5"));
    })
    .unwrap();
}
