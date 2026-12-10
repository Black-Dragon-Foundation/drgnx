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
            "update kv set value = '19' where key = 'schema'",
            "insert into event (at, kind) values (1.0, 'old')",
        ],
    );
}

fn kv(file: &Path, key: &str) -> Option<String> {
    let c = urdr::Connection::open(file).unwrap();
    c.query_row("select value from kv where key = ?1", [key], |r| r.get(0))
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
        let old = urdr::Connection::open(&b.path).unwrap();
        let n: i64 = old
            .query_row("select count(*) from event", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1, "the backup holds the old rows");
        assert_eq!(
            kv(&file, "schema").as_deref(),
            Some(norn::schema::CHAIN.base.to_string().as_str())
        );
        assert!(kv(&file, "rebuilt").is_some_and(|r| r.contains("\"from\":19")));
        assert!(kv(&file, "instance").is_some_and(|i| i != "fixture"));
        let c = urdr::Connection::open(&file).unwrap();
        let events: i64 = c
            .query_row("select count(*) from event", [], |r| r.get(0))
            .unwrap();
        assert_eq!(events, 0, "empty: the records come again from the docs");
    })
    .unwrap();
}
