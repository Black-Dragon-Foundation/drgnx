//! The opening itself (design §4.3, §4.4): probe, decide, then make, keep, migrate, rebuild or refuse. Nothing is written
//! before the backup of a source or live store exists, and a refused file is never written or deleted.

use super::backup::{self, Backup};
use super::policy::{self, Decision, Probe};
use super::{
    APPLICATION_ID, By, Cfg, Class, Commit, Install, Opened, RebuildWhy, RefuseWhy, Schema, Up,
    check, make_on,
};
use crate::{Connection, Error, Result, open_readonly};
use rusqlite::{OpenFlags, TransactionBehavior};
use std::path::Path;
use std::time::Duration;

type Done = (Option<Connection>, Opened);

/// A connection to the existing file at PATH, waiting BUSY for a file another connection holds. The journal mode is left
/// as it is: a file that is refused or rolled back is not changed by being opened ([`settle`] sets WAL once the file is
/// the right one).
pub(super) fn rw_conn(path: &Path, busy: Duration) -> Result<Connection> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(busy)?;
    Ok(conn)
}

/// WAL and the sync level, on a file that is the right one.
fn settle(conn: &Connection, s: &Schema) -> Result<()> {
    conn.pragma_update(None, "journal_mode", "wal")?;
    conn.pragma_update(
        None,
        "synchronous",
        match s.commit() {
            Commit::Durable => "FULL",
            Commit::Fast => "NORMAL",
        },
    )?;
    Ok(())
}

/// The empty file at PATH, made with MODE. A [`Class::Derived`] store's file is made NOCOW on btrfs (`eitri`'s one call
/// for it; the flag is only ever set on a file that holds nothing): it can be made again from its source, so it gives up
/// the checksums and the compression that copy-on-write brings for the extents that its in-place writes would scatter
/// (docs/develop/store.md, "Copy-on-write"). A source or live store keeps copy-on-write. The flag refused (a read-only
/// mount, a missing right) does not stop the store: the file is made, copy-on-write, and the log says it.
fn create_empty(b: &saman::Blocking, s: &Schema, path: &Path, mode: u32) -> Result<()> {
    if s.class != Class::Derived {
        eitri::create_new(b, path, mode)?;
        return Ok(());
    }
    match eitri::create_new_nocow(b, path, mode) {
        Ok(_) => Ok(()),
        Err(e) if eitri::fs::present(b, path) => {
            tracing::warn!(file = s.file, path = %path.display(), "NOCOW was refused for a derived store file: {e}");
            Ok(())
        }
        Err(e) => Err(e.into()),
    }
}

/// The `-wal` and `-shm` of a derived store at PATH, empty and NOCOW when they are not there (SQLite makes them at the
/// first write, plain, and makes them again after the last connection closed: a copy-on-write WAL is the file that
/// the in-place writes scatter most). An empty WAL or shared-memory file is what SQLite starts from. A file that is
/// there is left as it is. Nothing for a source or live store. A file that could not be made is told in the log and
/// SQLite makes it, as before.
fn nocow_side_files(b: &saman::Blocking, s: &Schema, path: &Path, mode: u32) {
    if s.class != Class::Derived {
        return;
    }
    for ext in ["-wal", "-shm"] {
        let mut name = path.as_os_str().to_owned();
        name.push(ext);
        let name = std::path::PathBuf::from(name);
        if let Err(e) = eitri::create_new_nocow(b, &name, mode)
            && !eitri::fs::present(b, &name)
        {
            tracing::warn!(file = s.file, path = %name.display(), "a derived store's side file was not made: {e}");
        }
    }
}

/// PATH removed when it is there; a failure is told, not raised (a left file is the next open's to remove).
fn gone(b: &saman::Blocking, path: &Path) {
    if eitri::fs::present(b, path)
        && let Err(e) = eitri::fs::remove_file(b, path)
    {
        tracing::warn!(path = %path.display(), "a file was not removed: {e}");
    }
}

/// A kept or migrated derived file that lacks NOCOW (made by a build before the flag) is made again once: its pages are
/// copied (`VACUUM INTO`, one consistent snapshot) into a new empty file that has the flag from its first byte, which is
/// renamed over the old one; the old log and shared-memory file go with it. A file that already has the flag, a file system
/// with no such flag, and every source or live store are left as they are. A failure leaves the old file in place and is told.
fn remake_nocow(b: &saman::Blocking, s: &Schema, path: &Path, mode: u32) {
    if s.class != Class::Derived || !matches!(eitri::nocow_of(b, path), Ok(Some(false))) {
        return;
    }
    let mut name = path.as_os_str().to_owned();
    name.push(".nocow-new");
    let tmp = std::path::PathBuf::from(name);
    gone(b, &tmp);
    let made = (|| -> Result<()> {
        eitri::create_new_nocow(b, &tmp, mode)
            .map_err(|e| Error::Io(std::io::Error::other(e.to_string())))?;
        let conn = rw_conn(path, Duration::from_secs(5))?;
        conn.execute("vacuum into ?1", [tmp.to_string_lossy().as_ref()])?;
        drop(conn);
        eitri::fs::rename(b, &tmp, path)?;
        for ext in ["-wal", "-shm"] {
            let mut side = path.as_os_str().to_owned();
            side.push(ext);
            gone(b, std::path::Path::new(&side));
        }
        Ok(())
    })();
    if let Err(e) = made {
        gone(b, &tmp);
        tracing::warn!(file = s.file, path = %path.display(), "a derived store's file was not made NOCOW: {e}");
    }
}

/// The file at PATH made whole at the target. A file another opener made first is opened as it is (`Error::Refused` from
/// the manager means "not empty").
fn make_file(b: &saman::Blocking, s: &Schema, path: &Path, cfg: Cfg) -> Result<Connection> {
    if !eitri::fs::present(b, path) {
        // a taken name is fine: another opener made it first
        create_empty(b, s, path, cfg.file_mode)?;
    }
    nocow_side_files(b, s, path, cfg.file_mode);
    let mut conn = rw_conn(path, cfg.busy)?;
    settle(&conn, s)?;
    make_on(&mut conn, s)?;
    Ok(conn)
}

/// The file at PATH of S must be there, and NEEDED (the file, or one beside it) is missing or empty: refused, and the
/// install's record says it.
pub(super) fn refuse_missing(s: &Schema, path: &Path, needed: &Path, install: &Install) -> Opened {
    let refused = Opened::Refused {
        found: 0,
        why: RefuseWhy::Missing(needed.to_path_buf()),
    };
    report(s, path, install, None, &refused);
    refused
}

pub(super) fn open_with(
    b: &saman::Blocking,
    s: &Schema,
    path: &Path,
    install: &Install,
    cfg: Cfg,
) -> Result<Done> {
    // a second pass when another opener made the file between the probe and the make
    for attempt in 0..2 {
        let probe = policy::probe(b, path)?;
        let from = match &probe {
            Probe::Found { number, .. } => Some(*number),
            _ => None,
        };
        if cfg.must_exist && probe.holds_nothing() {
            return Ok((None, refuse_missing(s, path, path, install)));
        }
        let decision = policy::decide(s, &probe, install.by);
        let c = Ctx {
            s,
            path,
            install,
            cfg,
        };
        let done = match decision {
            Decision::Make => match make_file(b, s, path, cfg) {
                Ok(conn) => (Some(conn), Opened::Fresh),
                Err(Error::Refused(_)) if attempt == 0 => continue,
                Err(e) => return Err(e),
            },
            Decision::Keep => {
                remake_nocow(b, s, path, cfg.file_mode);
                nocow_side_files(b, s, path, cfg.file_mode);
                // `synchronous` is a setting of the connection, not of the file: a kept file gets the owner's too
                let conn = rw_conn(path, cfg.busy)?;
                settle(&conn, s)?;
                (Some(conn), Opened::Current)
            }
            Decision::Refuse { found, why } => (None, Opened::Refused { found, why }),
            Decision::Migrate { from } => {
                remake_nocow(b, s, path, cfg.file_mode);
                nocow_side_files(b, s, path, cfg.file_mode);
                migrate(b, &c, from)?
            }
            Decision::Rebuild {
                from,
                why,
                backup,
                aside,
            } => rebuild(
                b,
                &c,
                Again {
                    from,
                    why,
                    backup,
                    aside,
                    existing: None,
                },
            )?,
        };
        report(s, path, install, from, &done.1);
        return Ok(done);
    }
    Err(Error::Refused(format!(
        "{}: another opener keeps changing the file",
        path.display()
    )))
}

/// `ratatoskr store reset`: back up (source and live), drop and make the store again, whatever it holds.
pub(super) fn reset(
    b: &saman::Blocking,
    s: &Schema,
    path: &Path,
    install: &Install,
    cfg: Cfg,
) -> Result<(Connection, Opened)> {
    let probe = policy::probe(b, path)?;
    let (from, aside) = match &probe {
        Probe::Missing | Probe::Empty => {
            let conn = make_file(b, s, path, cfg)?;
            return Ok((conn, Opened::Fresh));
        }
        Probe::Found { number, .. } => (*number, false),
        Probe::Unreadable(_) => (0, true),
    };
    let backup = s.class != Class::Derived;
    let (conn, opened) = rebuild(
        b,
        &Ctx {
            s,
            path,
            install,
            cfg,
        },
        Again {
            from,
            why: RebuildWhy::Requested,
            backup,
            aside,
            existing: None,
        },
    )?;
    report(s, path, install, Some(from), &opened);
    match conn {
        Some(conn) => Ok((conn, opened)),
        None => Err(Error::Refused(format!(
            "{}: not reset: {opened:?}",
            path.display()
        ))),
    }
}

fn report(s: &Schema, path: &Path, install: &Install, from: Option<u32>, opened: &Opened) {
    policy::record(&install.log, s, path, from, opened);
    match opened {
        Opened::Fresh | Opened::Current => {}
        Opened::Migrated { from, to, backup } => tracing::info!(
            file = s.file,
            path = %path.display(),
            from,
            to,
            backup = ?backup.as_ref().map(|b| &b.path),
            "a store file was migrated"
        ),
        Opened::Rebuilt { from, why, backup } => tracing::warn!(
            file = s.file,
            path = %path.display(),
            from,
            why = ?why,
            backup = ?backup.as_ref().map(|b| &b.path),
            "a store file was made again"
        ),
        Opened::Refused { found, why } => tracing::warn!(
            file = s.file,
            path = %path.display(),
            found,
            why = ?why,
            "a store file is refused and left as it is"
        ),
    }
}

/// The reason a backup did not finish, as a refusal.
fn refused(found: u32, e: &Error) -> Opened {
    let full = match e {
        Error::Io(io) => io.raw_os_error() == Some(28),
        Error::Sqlite(rusqlite::Error::SqliteFailure(f, _)) => {
            f.code == rusqlite::ErrorCode::DiskFull
        }
        _ => false,
    };
    Opened::Refused {
        found,
        why: if full {
            RefuseWhy::DiskFull
        } else {
            RefuseWhy::BackupFailed(e.to_string())
        },
    }
}

/// A snapshot of the file at PATH through a read-only connection (the file is not opened for writing before it exists).
fn snapshot(b: &saman::Blocking, path: &Path, install: &Install) -> Result<Backup> {
    let conn = open_readonly(path)?;
    backup::backup(b, &conn, path, install)
}

/// Why a migration did not commit.
enum Failed {
    Step { to: u32, error: String },
    Check(String),
}

fn migrate(b: &saman::Blocking, c: &Ctx, from: u32) -> Result<Done> {
    let Ctx {
        s,
        path,
        install,
        cfg,
    } = *c;
    // the update's own copy of a store is not copied again: the folder it was copied from is the way back
    let made = if s.class == Class::Derived || matches!(install.by, By::Copy { .. }) {
        None
    } else {
        match snapshot(b, path, install) {
            Ok(b) => Some(b),
            Err(e) => return Ok((None, refused(from, &e))),
        }
    };
    let mut conn = rw_conn(path, cfg.busy)?;
    match run_steps(b, &mut conn, s, install, from)? {
        None => {
            settle(&conn, s)?;
            Ok((
                Some(conn),
                Opened::Migrated {
                    from,
                    to: s.target(),
                    backup: made,
                },
            ))
        }
        Some(failed) => {
            drop(conn);
            let why = match failed {
                Failed::Step { to, error } => RebuildWhy::StepFailed { to, error },
                Failed::Check(m) => RebuildWhy::CheckFailed(m),
            };
            match policy::lossy(s, install.by, from, why, false) {
                Decision::Rebuild {
                    from,
                    why,
                    backup,
                    aside,
                } => rebuild(
                    b,
                    c,
                    Again {
                        from,
                        why,
                        backup,
                        aside,
                        existing: made,
                    },
                ),
                Decision::Refuse { found, why } => Ok((None, Opened::Refused { found, why })),
                // `lossy` answers a rebuild or a refusal only
                other => Err(Error::Refused(format!("unexpected decision {other:?}"))),
            }
        }
    }
}

/// The steps above FROM, in one immediate transaction, with the number, `applied` and the application id written and
/// the three checks run before the commit. None: committed. Some: rolled back, and why.
fn run_steps(
    b: &saman::Blocking,
    conn: &mut Connection,
    s: &Schema,
    install: &Install,
    from: u32,
) -> Result<Option<Failed>> {
    let steps: Vec<_> = s.steps.iter().filter(|st| st.to > from).collect();
    let fk_was: i64 = conn.query_row("pragma foreign_keys", [], |r| r.get(0))?;
    if steps.iter().any(|st| st.foreign_keys_off) && fk_was != 0 {
        conn.pragma_update(None, "foreign_keys", "OFF")?;
    }
    let outcome = (|| -> Result<Option<Failed>> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for st in &steps {
            let ran = match st.up {
                Up::Sql(sql) => tx.execute_batch(sql).map_err(Error::from),
                Up::Rust(f) => f(b, &tx),
            };
            if let Err(e) = ran {
                return Ok(Some(Failed::Step {
                    to: st.to,
                    error: e.to_string(),
                }));
            }
        }
        let applied: String = tx
            .query_row("select value from meta where key = 'applied'", [], |r| {
                r.get(0)
            })
            .unwrap_or_else(|_| "[]".into());
        let mut applied: Vec<serde_json::Value> =
            serde_json::from_str(&applied).unwrap_or_default();
        for st in &steps {
            applied.push(serde_json::json!({"to": st.to, "commit": install.commit}));
        }
        let put = |key: &str, value: &str| {
            tx.execute(
                "insert or replace into meta(key, value) values (?1, ?2)",
                (key, value),
            )
        };
        put("schema", &s.target().to_string())?;
        put("applied", &serde_json::Value::Array(applied).to_string())?;
        tx.pragma_update(None, "application_id", APPLICATION_ID)?;
        // the three checks, before the commit
        let violations: i64 = tx
            .prepare("pragma foreign_key_check")?
            .query_map([], |_| Ok(()))?
            .count() as i64;
        if violations > 0 {
            return Ok(Some(Failed::Check(format!(
                "{violations} foreign key violation(s)"
            ))));
        }
        let quick: String = tx.query_row("pragma quick_check", [], |r| r.get(0))?;
        if quick != "ok" {
            return Ok(Some(Failed::Check(format!("quick_check: {quick}"))));
        }
        if let Some(diff) = check::matches_create(&tx, s)? {
            return Ok(Some(Failed::Check(diff)));
        }
        tx.commit()?;
        Ok(None)
    })();
    if steps.iter().any(|st| st.foreign_keys_off) && fk_was != 0 {
        conn.pragma_update(None, "foreign_keys", "ON")?;
    }
    outcome
}

/// What is open: the schema, the file, the install and the file's settings.
#[derive(Clone, Copy)]
struct Ctx<'a> {
    s: &'a Schema,
    path: &'a Path,
    install: &'a Install,
    cfg: Cfg,
}

/// How a file is made again: a snapshot EXISTING from the failed migration is used; an unreadable file is moved ASIDE.
struct Again {
    from: u32,
    why: RebuildWhy,
    backup: bool,
    aside: bool,
    existing: Option<Backup>,
}

/// The file made again: backed up first when asked, then deleted with its `-wal` and `-shm`, then made whole, with the
/// reason in `rebuilt`.
fn rebuild(b: &saman::Blocking, c: &Ctx, again: Again) -> Result<Done> {
    let Ctx {
        s,
        path,
        install,
        cfg,
    } = *c;
    let Again {
        from,
        why,
        backup,
        aside,
        existing,
    } = again;
    let mut kept = existing;
    if backup && kept.is_none() && !matches!(install.by, By::Copy { .. }) {
        let made = if install.by == By::StoreReset {
            backup::keep(b, path, install).map(|k| k.backup)
        } else if aside {
            backup::move_aside(b, path, install, from)
        } else {
            snapshot(b, path, install)
        };
        match made {
            Ok(b) => kept = Some(b),
            Err(e) => return Ok((None, refused(from, &e))),
        }
    }
    for ext in ["", "-wal", "-shm"] {
        let mut name = path.as_os_str().to_owned();
        name.push(ext);
        match eitri::fs::remove_file(b, &name) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
    }
    let conn = make_file(b, s, path, cfg)?;
    let note = serde_json::json!({
        "from": from,
        "why": format!("{why:?}"),
        "backup": kept.as_ref().map(|b| b.path.display().to_string()),
    });
    conn.execute(
        "insert or replace into meta(key, value) values ('rebuilt', ?1)",
        [note.to_string()],
    )?;
    Ok((
        Some(conn),
        Opened::Rebuilt {
            from,
            why,
            backup: kept,
        },
    ))
}
