//! `ratatoskr store reset NAME [--yes]` and `ratatoskr store restore NAME FILE [--yes]`: the user's two ways to change a
//! store file the schema manager refused or that a copy should replace (docs/guide/stores.md). Both back the file up first,
//! both refuse while a hub runs (the hub is the file's one writer), and both ask only on a terminal (`spurn`).
//! No hub, no runtime.

use std::ffi::OsString;
use std::path::PathBuf;

use runstav::paths::{self, Env};
use runstav::stores::Kind;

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
    /// `plan [--json]`: what each store file would do at this binary's numbers; writes nothing.
    Plan { json: bool },
    /// `apply [--accept-loss] [--json]`: open every store file as the update does (the update's step; no hub may run).
    /// HELD_LOCK_FD (`--held-lock-fd N`, the update's own): the update holds the hub's lock and passed it as descriptor
    /// N, so this command takes none and lets none go. COPIES (`--copies work=3,…`, the update's own): the kept stores
    /// that the update copied into new folders, each with its folder number; only these kept stores are opened.
    Apply {
        accept_loss: bool,
        json: bool,
        held_lock_fd: Option<i32>,
        copies: Option<Vec<(Kind, u32)>>,
    },
}

/// The `--copies` list: `name=number` words with commas, none for an empty text.
fn parse_copies(said: &str) -> villa::Result<Vec<(Kind, u32)>> {
    said.split(',')
        .filter(|word| !word.is_empty())
        .map(|word| {
            word.split_once('=')
                .and_then(|(name, n)| {
                    let kind = Kind::ALL.into_iter().find(|k| k.name() == name)?;
                    Some((kind, n.parse().ok()?))
                })
                .ok_or_else(|| {
                    villa::Error::invalid(format!(
                        "store: --copies takes name=number, not {word:?}"
                    ))
                })
        })
        .collect()
}

/// `reset NAME [--yes]`, `restore NAME FILE [--yes]`, `plan [--json]` or `apply [--accept-loss] [--json]`.
pub fn parse(args: impl Iterator<Item = OsString>) -> villa::Result<StoreCommand> {
    let mut words = Vec::new();
    let mut yes = false;
    let mut json = false;
    let mut accept_loss = false;
    let mut held_lock_fd = None;
    let mut copies = None;
    let mut args = args;
    while let Some(a) = args.next() {
        let a = a
            .into_string()
            .map_err(|_| villa::Error::invalid("store: an argument is not text"))?;
        match a.as_str() {
            "--yes" => yes = true,
            "--json" => json = true,
            "--accept-loss" => accept_loss = true,
            "--held-lock-fd" => {
                held_lock_fd = Some(
                    args.next()
                        .and_then(|n| n.into_string().ok())
                        .and_then(|n| n.parse::<i32>().ok())
                        .filter(|n| *n >= 3)
                        .ok_or_else(|| {
                            villa::Error::invalid("store: --held-lock-fd takes a descriptor number")
                        })?,
                );
            }
            "--copies" => {
                let said = args
                    .next()
                    .and_then(|n| n.into_string().ok())
                    .ok_or_else(|| {
                        villa::Error::invalid("store: --copies takes a list of stores")
                    })?;
                copies = Some(parse_copies(&said)?);
            }
            w if w.starts_with("--") => {
                return Err(villa::Error::invalid(format!("store: unknown option {w}")));
            }
            _ => words.push(a),
        }
    }
    let mut words = words.into_iter();
    match (
        words.next().as_deref(),
        words.next(),
        words.next(),
        words.next(),
    ) {
        (Some("plan"), None, None, None) => Ok(StoreCommand::Plan { json }),
        (Some("apply"), None, None, None) => Ok(StoreCommand::Apply {
            accept_loss,
            json,
            held_lock_fd,
            copies,
        }),
        (Some("reset"), Some(name), None, None) => Ok(StoreCommand::Reset { name, yes }),
        (Some("restore"), Some(name), Some(file), None) => Ok(StoreCommand::Restore {
            name,
            file: PathBuf::from(file),
            yes,
        }),
        _ => Err(villa::Error::invalid(
            "store takes `reset NAME [--yes]`, `restore NAME FILE [--yes]`, `plan [--json]` or `apply [--accept-loss] [--json]`",
        )),
    }
}

/// The file kind NAME names, and where its one file is under ENV.
fn locate(
    b: &saman::Blocking,
    env: &Env,
    name: &str,
) -> Result<(&'static urdr::Schema, PathBuf), String> {
    let Some(s) = urdr::schema::all().find(|s| s.file == name) else {
        let known: Vec<&str> = urdr::schema::all().map(|s| s.file).collect();
        return Err(format!(
            "store {name}: no such store file kind; the kinds are {}",
            known.join(", ")
        ));
    };
    let stores = runstav::stores::Stores::of(b, env).map_err(|e| e.to_string())?;
    crate::update::plan::one_file(env, &stores, s)
        .map_err(|e| e.to_string())?
        .map(|file| (s, file))
        .ok_or_else(|| {
            format!(
                "store {name}: one file for each project; this command takes a store with one file"
            )
        })
}

/// An error line on stderr and exit 1.
fn failed(text: &str) -> i32 {
    annall::err_line(&format!("drgnx: {text}"));
    1
}

/// Whether the user said yes: `--yes`, or the answer on a terminal; never a prompt off a terminal.
fn agreed(yes: bool, terminal: bool, question: &str) -> bool {
    use spurn::terminal::{Confirm, ask, confirm};
    match confirm(yes, terminal) {
        Confirm::Go => true,
        Confirm::Refuse => {
            annall::err_line("drgnx: not a terminal to ask; run it with --yes");
            false
        }
        Confirm::Ask => ask(
            question,
            &mut std::io::stdin().lock(),
            &mut annall::raw_out(),
        ),
    }
}

/// The hub's lock, taken for the whole of a change to store files: the hub is the files' one writer, so a hub that runs
/// refuses the change (`ratatoskr stop` first), and no hub starts while the change runs. The lock lets go when the
/// returned value drops.
fn hold_hub_lock(b: &saman::Blocking, env: &Env, what: &str) -> Result<crate::lock::Lock, String> {
    crate::lock::hold(b, env).map_err(|e| match e {
        crate::lock::HoldError::Held => format!("a hub runs: `drgnx stop` first, then {what}"),
        e => format!("cannot tell whether a hub runs: {e}"),
    })
}

/// Run COMMAND for ENV. TERMINAL is whether the user can be asked. Exit codes: 0 done, 1 refused or failed.
pub fn run_with(b: &saman::Blocking, env: &Env, command: &StoreCommand, terminal: bool) -> i32 {
    let (name, yes) = match command {
        StoreCommand::Reset { name, yes } | StoreCommand::Restore { name, yes, .. } => (name, *yes),
        StoreCommand::Plan { json } => return crate::update::plan::run_plan(b, env, *json),
        StoreCommand::Apply {
            accept_loss,
            json,
            held_lock_fd,
            copies,
        } => {
            // the update's own: its lock, held across stop, copy, apply and swap, is passed in; ours is a copy of the
            // descriptor, dropped without an unlock
            let (_taken, _passed) = match held_lock_fd {
                Some(fd) => {
                    let lock = paths::lock_path(&paths::socket_path(b, env));
                    match crate::lock::inherited(b, &lock, *fd) {
                        Ok(f) => (None, Some(f)),
                        Err(why) => return failed(&format!("the passed lock: {why}")),
                    }
                }
                None => match hold_hub_lock(b, env, "apply the stores") {
                    Ok(l) => (Some(l), None),
                    Err(why) => return failed(&why),
                },
            };
            return crate::update::plan::run_apply(b, env, *accept_loss, *json, copies.as_deref());
        }
    };
    let (schema, path) = match locate(b, env, name) {
        Ok(found) => found,
        Err(why) => return failed(&why),
    };
    let _hub = match hold_hub_lock(b, env, &format!("change {name}")) {
        Ok(l) => l,
        Err(why) => return failed(&why),
    };
    let install = urdr::schema::Install {
        commit: crate::version::commit(),
        backup_root: paths::data_dir(env).join("backup"),
        by: urdr::schema::By::StoreReset,
        log: urdr::schema::Log::default(),
    };
    let cfg = urdr::schema::Cfg::default();
    match command {
        StoreCommand::Reset { .. } => {
            let question = format!(
                "Make {name} again at schema {}? It is backed up first.",
                schema.target()
            );
            if !agreed(yes, terminal, &question) {
                return 1;
            }
            match urdr::schema::reset(b, schema, &path, &install, cfg) {
                Ok((conn, opened)) => {
                    drop(conn);
                    annall::out_line(&format!("{name}: {opened:?}"));
                    0
                }
                Err(e) => failed(&format!("{name}: {e}")),
            }
        }
        StoreCommand::Restore { file, .. } => {
            let question = format!(
                "Replace {name} with {}? The file is backed up first.",
                file.display()
            );
            if !agreed(yes, terminal, &question) {
                return 1;
            }
            if eitri::fs::present(b, &path) {
                let kept = match urdr::schema::keep(b, &path, &install) {
                    Ok(kept) => kept,
                    Err(e) => {
                        return failed(&format!("{name}: the backup failed, nothing changed: {e}"));
                    }
                };
                let not_checked = kept.unchecked.map_or_else(String::new, |why| {
                    format!(" (not checked: it cannot be read whole: {why})")
                });
                annall::out_line(&format!(
                    "{name}: the file that was there is backed up as it was: {}{not_checked}",
                    kept.backup.path.display()
                ));
            }
            match urdr::schema::restore(b, file, &path) {
                Ok(()) => {
                    annall::out_line(&format!("{name}: replaced with {}", file.display()));
                    0
                }
                Err(e) => failed(&format!("{name}: {e}")),
            }
        }
        // answered before the file kind is looked up
        StoreCommand::Plan { .. } | StoreCommand::Apply { .. } => {
            failed("plan and apply name no file")
        }
    }
}

/// [`run_with`] on the process's own terminal.
pub fn run(b: &saman::Blocking, env: &Env, command: StoreCommand) -> i32 {
    run_with(
        b,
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
                // the state and the home are the temp folder's: with no HOME a folder falls to "/", and with the
                // job's own HOME it falls to the user's (`DRGNX_STATE_DIR` names nothing)
                (stig::Xdg::State.var(), &path(&dir.join("state"))),
                (stig::HOME_VAR, &path(&dir.join("home"))),
                ("DRGNX_CONFIG_DIR", &path(&dir.join("config"))),
                (stig::Xdg::Runtime.var(), &path(&dir.join("run"))),
            ],
            // the uid the test runs as: a job runs as its own user, and the store checks the file's owner
            Env::process().uid,
        )
    }

    fn work_db_at_19(b: &saman::Blocking, env: &Env) -> PathBuf {
        let data = runstav::paths::data_dir(env);
        eitri::fs::create_dir_all(b, &data).unwrap();
        let file = data.join("work.db");
        norn::schema::make_file(b, &file).unwrap();
        let c = urdr::open_fixture(&file).unwrap();
        c.execute_batch(
            "update meta set value = '19' where key = 'schema'; insert into event (at, kind) values (1.0, 'old');",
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
    fn plan_and_apply_parse_with_their_flags() {
        assert_eq!(
            words(&["plan", "--json"]).unwrap(),
            StoreCommand::Plan { json: true }
        );
        assert_eq!(
            words(&["apply", "--accept-loss"]).unwrap(),
            StoreCommand::Apply {
                accept_loss: true,
                json: false,
                held_lock_fd: None,
                copies: None,
            }
        );
        assert_eq!(
            words(&[
                "apply",
                "--held-lock-fd",
                "7",
                "--copies",
                "work=3,streams=1"
            ])
            .unwrap(),
            StoreCommand::Apply {
                accept_loss: false,
                json: false,
                held_lock_fd: Some(7),
                copies: Some(vec![(Kind::Work, 3), (Kind::Streams, 1)]),
            }
        );
        assert!(matches!(
            words(&["apply", "--copies", ""]).unwrap(),
            StoreCommand::Apply { copies: Some(c), .. } if c.is_empty()
        ));
        assert!(words(&["apply", "--copies", "cache=1"]).is_err());
        for bad in [
            &["apply", "--held-lock-fd"][..],
            &["apply", "--held-lock-fd", "x"],
            &["apply", "--held-lock-fd", "1"],
        ] {
            assert!(words(bad).is_err(), "{bad:?}");
        }
        assert!(words(&["plan", "work.db"]).is_err());
    }

    /// A test's folders are all in its temp folder, whatever HOME the job has (none: a folder fell to "/", read-only in a
    /// container; the user's: a test wrote there).
    #[test]
    fn the_test_env_keeps_every_folder_in_the_temp_folder() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let env = data_env(d.path());
            for p in [
                runstav::paths::data_dir(&env),
                runstav::paths::state_dir(&env),
                runstav::paths::config_dir(&env),
                runstav::paths::socket_path(b, &env),
            ] {
                assert!(
                    p.starts_with(d.path()),
                    "{} is outside the temp folder",
                    p.display()
                );
            }
        })
        .unwrap();
    }

    #[test]
    fn store_reset_backs_up_then_makes_the_store() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let env = data_env(d.path());
            let file = work_db_at_19(b, &env);
            let code = run_with(
                b,
                &env,
                &StoreCommand::Reset {
                    name: "work.db".into(),
                    yes: true,
                },
                false,
            );
            assert_eq!(code, 0);
            let copy = runstav::paths::data_dir(&env).join("backup/replaced/work.db.1");
            assert!(eitri::fs::present(b, &copy), "the old file is kept");
            let old = urdr::open_readonly(&copy).unwrap();
            let n: i64 = old
                .query_row("select count(*) from event", [], |r| r.get(0))
                .unwrap();
            assert_eq!(n, 1, "the backup holds the old rows");
            let c = urdr::open_readonly(&file).unwrap();
            let (n, schema, rebuilt): (i64, String, String) = c
            .query_row(
                "select (select count(*) from event), (select value from meta where key = 'schema'), \
                 (select value from meta where key = 'rebuilt')",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
            assert_eq!(n, 0);
            assert_eq!(schema, norn::schema::SCHEMA.to_string());
            assert!(rebuilt.contains("\"from\":19"), "{rebuilt}");
        })
        .unwrap();
    }

    #[test]
    fn a_reset_without_yes_off_a_terminal_changes_nothing() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let env = data_env(d.path());
            let file = work_db_at_19(b, &env);
            let before = eitri::fs::read(b, &file).unwrap();
            let code = run_with(
                b,
                &env,
                &StoreCommand::Reset {
                    name: "work.db".into(),
                    yes: false,
                },
                false,
            );
            assert_eq!(code, 1);
            assert_eq!(eitri::fs::read(b, &file).unwrap(), before);
            assert!(!eitri::fs::present(
                b,
                runstav::paths::data_dir(&env).join("backup")
            ));
        })
        .unwrap();
    }

    #[test]
    fn store_restore_refuses_while_a_hub_runs() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let env = data_env(d.path());
            let file = work_db_at_19(b, &env);
            let copy = d.path().join("copy.db");
            eitri::fs::copy(b, &file, &copy).unwrap();
            let socket = runstav::paths::socket_path(b, &env);
            eitri::fs::create_dir_all(b, socket.parent().unwrap()).unwrap();
            eitri::fs::set_permissions(
                b,
                socket.parent().unwrap(),
                std::os::unix::fs::PermissionsExt::from_mode(0o700),
            )
            .unwrap();
            let _hub = crate::lock::acquire(b, &runstav::paths::lock_path(&socket))
                .expect("the lock of a running hub");
            let before = eitri::fs::read(b, &file).unwrap();
            let code = run_with(
                b,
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
                eitri::fs::read(b, &file).unwrap(),
                before,
                "the file is untouched"
            );
            assert!(!eitri::fs::present(
                b,
                runstav::paths::data_dir(&env).join("backup")
            ));
        })
        .unwrap();
    }

    #[test]
    fn store_apply_refuses_while_a_hub_runs_and_holds_the_lock_while_it_runs() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let env = data_env(d.path());
            let file = work_db_at_19(b, &env);
            let socket = runstav::paths::socket_path(b, &env);
            eitri::fs::create_dir_all(b, socket.parent().unwrap()).unwrap();
            eitri::fs::set_permissions(
                b,
                socket.parent().unwrap(),
                std::os::unix::fs::PermissionsExt::from_mode(0o700),
            )
            .unwrap();
            let hub = crate::lock::acquire(b, &runstav::paths::lock_path(&socket))
                .expect("the lock of a running hub");
            let before = eitri::fs::read(b, &file).unwrap();
            let code = run_with(
                b,
                &env,
                &StoreCommand::Apply {
                    accept_loss: true,
                    json: false,
                    held_lock_fd: None,
                    copies: None,
                },
                false,
            );
            assert_eq!(code, 1, "a hub runs");
            assert_eq!(
                eitri::fs::read(b, &file).unwrap(),
                before,
                "the file is untouched"
            );
            drop(hub);
            // no hub: it runs, and lets the lock go at its end
            assert_eq!(
                run_with(
                    b,
                    &env,
                    &StoreCommand::Apply {
                        accept_loss: true,
                        json: false,
                        held_lock_fd: None,
                        copies: None,
                    },
                    false
                ),
                0
            );
            crate::lock::acquire(b, &runstav::paths::lock_path(&socket))
                .expect("the lock is free after the command");
        })
        .unwrap();
    }

    fn lock_dir(b: &saman::Blocking, env: &Env) -> PathBuf {
        let socket = runstav::paths::socket_path(b, env);
        eitri::fs::create_dir_all(b, socket.parent().unwrap()).unwrap();
        eitri::fs::set_permissions(
            b,
            socket.parent().unwrap(),
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )
        .unwrap();
        runstav::paths::lock_path(&socket)
    }

    fn apply_with_fd(b: &saman::Blocking, env: &Env, fd: i32) -> i32 {
        run_with(
            b,
            env,
            &StoreCommand::Apply {
                accept_loss: true,
                json: false,
                held_lock_fd: Some(fd),
                copies: None,
            },
            false,
        )
    }

    #[test]
    fn an_apply_with_the_updates_lock_takes_none_and_lets_none_go() {
        saman::entry(|b| {
            use std::os::fd::IntoRawFd;
            let d = tempfile::tempdir().unwrap();
            let env = data_env(d.path());
            let file = work_db_at_19(b, &env);
            let path = lock_dir(b, &env);
            // the update's lock, held by the parent; the child gets a copy of the descriptor
            let update = crate::lock::acquire(b, &path).expect("the update's lock");
            let fd = update.share().unwrap().into_raw_fd();
            assert_eq!(
                apply_with_fd(b, &env, fd),
                0,
                "the passed lock is the hub's"
            );
            let schema: String = urdr::open_readonly(&file)
                .unwrap()
                .query_row("select value from meta where key = 'schema'", [], |r| {
                    r.get(0)
                })
                .unwrap();
            assert_ne!(schema, "19", "the file went forward");
            assert!(
                matches!(
                    crate::lock::holder(b, &path).unwrap(),
                    crate::lock::Holder::Ratatoskr { .. }
                ),
                "the command let the update's lock stay"
            );
            drop(update);
            assert_eq!(
                crate::lock::holder(b, &path).unwrap(),
                crate::lock::Holder::Nobody
            );
        })
        .unwrap();
    }

    #[test]
    fn an_apply_refuses_a_passed_descriptor_that_is_not_the_held_hub_lock() {
        saman::entry(|b| {
            use std::os::fd::IntoRawFd;
            let d = tempfile::tempdir().unwrap();
            let env = data_env(d.path());
            let file = work_db_at_19(b, &env);
            let path = lock_dir(b, &env);
            let before = eitri::fs::read(b, &file).unwrap();
            // a hub holds the lock; the descriptor is another file (nobody holds that one's lock: only the file check refuses)
            let hub = crate::lock::acquire(b, &path).unwrap();
            let other = eitri::fs::open(b, &file).unwrap().into_raw_fd();
            assert_eq!(apply_with_fd(b, &env, other), 1, "not the lock file");
            // the lock file, open, while a hub holds it through another open file
            let not_held = eitri::fs::open(b, &path).unwrap().into_raw_fd();
            assert_eq!(apply_with_fd(b, &env, not_held), 1, "another file holds it");
            // no such descriptor
            assert_eq!(apply_with_fd(b, &env, 999), 1, "not open");
            drop(hub);
            // the lock file, open, but held by nobody
            let unheld = eitri::fs::open(b, &path).unwrap().into_raw_fd();
            assert_eq!(apply_with_fd(b, &env, unheld), 1, "nothing holds the lock");
            assert_eq!(
                eitri::fs::read(b, &file).unwrap(),
                before,
                "nothing changed"
            );
        })
        .unwrap();
    }

    #[test]
    fn store_restore_backs_up_then_puts_the_copy_in_place() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let env = data_env(d.path());
            let file = work_db_at_19(b, &env);
            let copy = d.path().join("copy.db");
            eitri::fs::copy(b, &file, &copy).unwrap();
            {
                let c = urdr::open_fixture(&copy).unwrap();
                c.execute("insert into event (at, kind) values (2.0, 'copy')", [])
                    .unwrap();
            }
            let code = run_with(
                b,
                &env,
                &StoreCommand::Restore {
                    name: "work.db".into(),
                    file: copy,
                    yes: true,
                },
                false,
            );
            assert_eq!(code, 0);
            let c = urdr::open_readonly(&file).unwrap();
            let n: i64 = c
                .query_row("select count(*) from event", [], |r| r.get(0))
                .unwrap();
            assert_eq!(n, 2, "the copy is in place");
            assert!(eitri::fs::present(
                b,
                runstav::paths::data_dir(&env).join("backup")
            ));
        })
        .unwrap();
    }

    /// The way back for a lost jobs.db: no file at the path, and the `-wal` of the lost one beside it. A hub that started
    /// again before the command refuses it, with the command that helps, and nothing changes.
    #[test]
    fn a_lost_jobs_db_is_restored_and_its_old_wal_does_not_reach_the_copy() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let env = data_env(d.path());
            let (_, live) = locate(b, &env, "jobs.db").unwrap();
            eitri::fs::create_dir_all(b, live.parent().unwrap()).unwrap();
            let make = |name: &str, value: &str| {
                let file = d.path().join(name);
                let c = urdr::open_fixture(&file).unwrap();
                c.execute_batch(&format!(
                    "pragma journal_mode = wal; create table t (v text); insert into t values ('{value}');"
                ))
                .unwrap();
                (file, c)
            };
            let (copy, closed) = make("copy.db", "copy");
            drop(closed);
            // the lost file's connection stays open, so its log is whole
            let (lost, _open) = make("lost.db", "lost");
            let beside = |p: &std::path::Path| PathBuf::from(format!("{}-wal", p.display()));
            eitri::fs::copy(b, beside(&lost), beside(&live)).unwrap();
            let restore = StoreCommand::Restore {
                name: "jobs.db".into(),
                file: copy,
                yes: true,
            };

            let hub = crate::lock::acquire(b, &lock_dir(b, &env)).expect("the lock of a hub");
            let why = hold_hub_lock(b, &env, "change jobs.db").map(|_| ()).unwrap_err();
            assert!(why.contains("`drgnx stop` first"), "{why}");
            assert_eq!(run_with(b, &env, &restore, false), 1, "a hub runs");
            assert!(!eitri::fs::present(b, &live), "nothing is written");
            assert!(eitri::fs::present(b, beside(&live)), "nothing is removed");
            drop(hub);

            assert_eq!(run_with(b, &env, &restore, false), 0);
            let v: String = urdr::open_readonly(&live)
                .unwrap()
                .query_row("select v from t", [], |r| r.get(0))
                .unwrap();
            assert_eq!(v, "copy");
        })
        .unwrap();
    }

    /// A restore or a reset of the store file NAME, agreed to.
    fn change(b: &saman::Blocking, env: &Env, name: &str, from: Option<&std::path::Path>) -> i32 {
        let (name, yes) = (name.to_string(), true);
        let command = match from {
            Some(file) => StoreCommand::Restore {
                name,
                file: file.into(),
                yes,
            },
            None => StoreCommand::Reset { name, yes },
        };
        run_with(b, env, &command, false)
    }

    /// Every restore and every reset keeps the file it replaces, also the second one of a version: each in a file of its
    /// own, and none in the place of the update's snapshot, which `update --back` puts back.
    #[test]
    fn each_restore_and_reset_keeps_the_file_it_replaces() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let env = data_env(d.path());
            let file = work_db_at_19(b, &env);
            let copy = d.path().join("copy.db");
            eitri::fs::copy(b, &file, &copy).unwrap();
            let root = runstav::paths::data_dir(&env).join("backup");
            let update = urdr::schema::snapshot_path(&file, &root, crate::version::commit());
            eitri::fs::create_dir_all(b, update.parent().unwrap()).unwrap();
            eitri::fs::copy(b, &copy, &update).unwrap();
            let snapshot = eitri::fs::read(b, &update).unwrap();
            for (kind, from) in [("one", Some(&copy)), ("two", Some(&copy)), ("three", None)] {
                let c = urdr::open_fixture(&file).unwrap();
                c.execute("insert into event (at, kind) values (2.0, ?1)", [kind])
                    .unwrap();
                drop(c);
                assert_eq!(change(b, &env, "work.db", from.map(|f| &**f)), 0, "{kind}");
            }
            for (n, kind) in [(1, "one"), (2, "two"), (3, "three")] {
                let kept = root.join(format!("replaced/work.db.{n}"));
                assert!(eitri::fs::present(b, &kept), "the backup of {kind:?}");
                let last: String = urdr::open_readonly(&kept)
                    .unwrap()
                    .query_row("select kind from event where at = 2.0", [], |r| r.get(0))
                    .unwrap();
                assert_eq!(last, kind);
            }
            assert!(
                eitri::fs::read(b, &update).unwrap() == snapshot,
                "the update's snapshot is untouched"
            );
        })
        .unwrap();
    }

    /// A file that cannot be read is what a user wants to replace: a restore keeps it as it was, with its `-wal`, and goes
    /// on. So does one over another file that stands beside the `-wal` of a lost one. The copy that comes in is checked.
    #[test]
    fn a_restore_keeps_a_file_that_fails_its_check_and_goes_on() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let env = data_env(d.path());
            let (_, live) = locate(b, &env, "jobs.db").unwrap();
            eitri::fs::create_dir_all(b, live.parent().unwrap()).unwrap();
            let beside = |p: &std::path::Path| PathBuf::from(format!("{}-wal", p.display()));
            let make = |name: &str| {
                let file = d.path().join(name);
                let c = urdr::open_fixture(&file).unwrap();
                // the log holds the row's page and not the first one
                c.execute_batch(&format!(
                    "pragma journal_mode = wal; create table {name} (v text); pragma wal_checkpoint(truncate); \
                     insert into {name} values ('{name}');"
                ))
                .unwrap();
                (file, c)
            };
            let (copy, closed) = make("copy");
            drop(closed);
            let (lost, _open) = make("lost");
            let (other, closed) = make("other");
            drop(closed);
            let bad = d.path().join("bad");
            eitri::fs::write(b, &bad, "this is no database, and it is longer than a header is").unwrap();
            let holds = || {
                urdr::open_readonly(&live)
                    .unwrap()
                    .query_row("select v from copy", [], |r| r.get::<_, String>(0))
                    .unwrap()
            };
            let same = |a: &std::path::Path, z: &std::path::Path| {
                eitri::fs::read(b, a).unwrap() == eitri::fs::read(b, z).unwrap()
            };
            for (n, at_path) in [(1, &bad), (2, &other)] {
                eitri::fs::copy(b, at_path, &live).unwrap();
                eitri::fs::copy(b, beside(&lost), beside(&live)).unwrap();
                assert_eq!(change(b, &env, "jobs.db", Some(&copy)), 0, "{at_path:?}");
                assert_eq!(holds(), "copy", "{at_path:?}");
                let kept = runstav::paths::data_dir(&env)
                    .join(format!("backup/replaced/drgnx/hub/jobs.db.{n}"));
                assert!(eitri::fs::present(b, &kept), "{at_path:?} is kept");
                assert!(same(&kept, at_path), "{at_path:?} as it was");
                assert!(same(&beside(&kept), &beside(&lost)), "with the log");
            }

            assert_eq!(change(b, &env, "jobs.db", Some(&bad)), 1, "a bad copy");
            assert_eq!(holds(), "copy", "a bad copy replaces nothing");
        })
        .unwrap();
    }
}
