//! `ratatoskr store reset NAME [--yes]` and `ratatoskr store restore NAME FILE [--yes]`: the user's two ways to change a
//! store file the schema manager refused or that a copy should replace (docs/guide/stores.md). Both back the file up first,
//! both refuse while a hub runs (the hub is the file's one writer), and both ask only on a terminal (`spurn`).
//! No hub, no runtime.

use std::ffi::OsString;
use std::path::PathBuf;

use runstav::paths::Env;

#[derive(Debug, PartialEq, Eq)]
pub enum StoreCommand {
    /// `reset NAME`: back the file up, then make it again at this binary's number.
    Reset { name: String, yes: bool },
    /// `restore NAME FILE`: back the file up, then replace it with the copy FILE.
    Restore {
        name: String,
        file: PathBuf,
        yes: bool,
    },
}

/// `reset NAME [--yes]` or `restore NAME FILE [--yes]`.
pub fn parse(_args: impl Iterator<Item = OsString>) -> villa::Result<StoreCommand> {
    Err(villa::Error::invalid("store: not written yet"))
}

/// Run COMMAND for ENV. TERMINAL is whether the user can be asked. Exit codes: 0 done, 1 refused or failed.
pub fn run_with(_env: &Env, _command: &StoreCommand, _terminal: bool) -> i32 {
    2
}

/// [`run_with`] on the process's own terminal.
pub fn run(env: &Env, command: StoreCommand) -> i32 {
    run_with(
        env,
        &command,
        std::io::IsTerminal::is_terminal(&std::io::stdin()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data_env(dir: &std::path::Path) -> Env {
        let path = |p: &std::path::Path| p.to_string_lossy().into_owned();
        Env::new(
            &[
                ("DRGNX_DATA_DIR", &path(&dir.join("data"))),
                ("DRGNX_STATE_DIR", &path(&dir.join("state"))),
                ("DRGNX_CONFIG_DIR", &path(&dir.join("config"))),
                (stig::Xdg::Runtime.var(), &path(&dir.join("run"))),
            ],
            1000,
        )
    }

    fn work_db_at_19(env: &Env) -> PathBuf {
        let data = runstav::paths::data_dir(env);
        std::fs::create_dir_all(&data).unwrap();
        let file = data.join("work.db");
        norn::schema::make_file(&file).unwrap();
        let c = urdr::Connection::open(&file).unwrap();
        c.execute_batch(
            "update kv set value = '19' where key = 'schema'; insert into event (at, kind) values (1.0, 'old');",
        )
        .unwrap();
        file
    }

    fn words(args: &[&str]) -> villa::Result<StoreCommand> {
        parse(args.iter().map(OsString::from))
    }

    #[test]
    fn the_two_commands_parse_and_a_bad_line_is_a_usage_error() {
        assert_eq!(
            words(&["reset", "work.db", "--yes"]).unwrap(),
            StoreCommand::Reset {
                name: "work.db".into(),
                yes: true
            }
        );
        assert_eq!(
            words(&["restore", "work.db", "/b/work.db"]).unwrap(),
            StoreCommand::Restore {
                name: "work.db".into(),
                file: "/b/work.db".into(),
                yes: false
            }
        );
        for bad in [&["reset"][..], &["restore", "work.db"], &["wipe", "x"], &[]] {
            assert!(words(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn store_reset_backs_up_then_makes_the_store() {
        let d = tempfile::tempdir().unwrap();
        let env = data_env(d.path());
        let file = work_db_at_19(&env);
        let code = run_with(
            &env,
            &StoreCommand::Reset {
                name: "work.db".into(),
                yes: true,
            },
            false,
        );
        assert_eq!(code, 0);
        let backups: Vec<_> = std::fs::read_dir(runstav::paths::data_dir(&env).join("backup"))
            .unwrap()
            .flatten()
            .collect();
        assert_eq!(backups.len(), 1, "one snapshot folder");
        let copy = backups[0].path().join("work.db");
        let old = urdr::Connection::open(&copy).unwrap();
        let n: i64 = old
            .query_row("select count(*) from event", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1, "the backup holds the old rows");
        let c = urdr::Connection::open(&file).unwrap();
        let (n, schema, rebuilt): (i64, String, String) = c
            .query_row(
                "select (select count(*) from event), (select value from kv where key = 'schema'), \
                 (select value from kv where key = 'rebuilt')",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(n, 0);
        assert_eq!(schema, norn::schema::CHAIN.base.to_string());
        assert!(rebuilt.contains("\"from\":19"), "{rebuilt}");
    }

    #[test]
    fn a_reset_without_yes_off_a_terminal_changes_nothing() {
        let d = tempfile::tempdir().unwrap();
        let env = data_env(d.path());
        let file = work_db_at_19(&env);
        let before = std::fs::read(&file).unwrap();
        let code = run_with(
            &env,
            &StoreCommand::Reset {
                name: "work.db".into(),
                yes: false,
            },
            false,
        );
        assert_eq!(code, 1);
        assert_eq!(std::fs::read(&file).unwrap(), before);
        assert!(!runstav::paths::data_dir(&env).join("backup").exists());
    }

    #[test]
    fn store_restore_refuses_while_a_hub_runs() {
        let d = tempfile::tempdir().unwrap();
        let env = data_env(d.path());
        let file = work_db_at_19(&env);
        let copy = d.path().join("copy.db");
        std::fs::copy(&file, &copy).unwrap();
        let socket = runstav::paths::socket_path(&env);
        std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
        std::fs::set_permissions(
            socket.parent().unwrap(),
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )
        .unwrap();
        let _hub = crate::lock::acquire(&runstav::paths::lock_path(&socket), &crate::lock::System)
            .expect("the lock of a running hub");
        let before = std::fs::read(&file).unwrap();
        let code = run_with(
            &env,
            &StoreCommand::Restore {
                name: "work.db".into(),
                file: copy,
                yes: true,
            },
            false,
        );
        assert_eq!(code, 1);
        assert_eq!(
            std::fs::read(&file).unwrap(),
            before,
            "the file is untouched"
        );
        assert!(!runstav::paths::data_dir(&env).join("backup").exists());
    }

    #[test]
    fn store_restore_backs_up_then_puts_the_copy_in_place() {
        let d = tempfile::tempdir().unwrap();
        let env = data_env(d.path());
        let file = work_db_at_19(&env);
        let copy = d.path().join("copy.db");
        std::fs::copy(&file, &copy).unwrap();
        {
            let c = urdr::Connection::open(&copy).unwrap();
            c.execute("insert into event (at, kind) values (2.0, 'copy')", [])
                .unwrap();
        }
        let code = run_with(
            &env,
            &StoreCommand::Restore {
                name: "work.db".into(),
                file: copy,
                yes: true,
            },
            false,
        );
        assert_eq!(code, 0);
        let c = urdr::Connection::open(&file).unwrap();
        let n: i64 = c
            .query_row("select count(*) from event", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 2, "the copy is in place");
        assert!(runstav::paths::data_dir(&env).join("backup").exists());
    }
}
