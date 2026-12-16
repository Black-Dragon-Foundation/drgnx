//! runtime.db's and jobs.db's schema chains: the generated tests (the committed dump is what the code makes; migrated
//! equals fresh from every dump; a second open is current).

mod runtime {
    urdr::schema_tests!(vitni::runtime_db::SCHEMA);
}

mod jobs {
    urdr::schema_tests!(vitni::jobs_db::SCHEMA);
}

mod decisions {
    urdr::schema_tests!(vitni::decisions_db::SCHEMA);
}

/// runtime.db's base is 12 (the runners' tables left for `jobs.db` at step 12): a file at 11 is below it, so the manager
/// backs it up and makes it again (a live store), and says why. No step of any other code runs on it.
#[test]
fn a_runtime_db_at_11_is_below_the_base_and_is_made_again_after_a_backup() {
    use urdr::schema::{By, Install, Opened, RebuildWhy};
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("runtime.db");
        {
            let c = urdr::open_fixture(&file).unwrap();
            urdr::run_script(
                &c,
                "create table meta(key text primary key, value text not null);
                 insert into meta values ('schema', '11');",
            )
            .unwrap();
        }
        let install = Install {
            commit: "test",
            backup_root: d.path().join("backup"),
            log: urdr::schema::Log::default(),
            by: By::HubStart,
        };
        let (conn, opened) = urdr::schema::open_with(
            b,
            &vitni::runtime_db::SCHEMA,
            &file,
            &install,
            urdr::schema::Cfg {
                file_mode: 0o600,
                synchronous_full: false,
                ..urdr::schema::Cfg::default()
            },
        )
        .unwrap();
        assert!(conn.is_some());
        let Opened::Rebuilt {
            from,
            why,
            backup: Some(backup),
        } = opened
        else {
            panic!("not made again with a backup: {opened:?}");
        };
        assert_eq!((from, why), (11, RebuildWhy::BelowBase));
        assert!(eitri::fs::present(b, &backup.path), "the backup is there");
    })
    .unwrap();
}
