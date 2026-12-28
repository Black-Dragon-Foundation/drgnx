//! The table of design §4.4 (with §9 answer 3): what to do with a file, from what is read of it and from who opens it.

use super::{APPLICATION_ID, Class, RebuildWhy, RefuseWhy, Schema};
use crate::{Error, Result, open_readonly};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

/// Who opens the file. Only the user's own commands may rebuild a source store.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum By {
    /// The hub, its timers, its start and its processes: never prompts, never empties a source store, and never changes
    /// the schema of a source or live store (only the update migrates, in a copy).
    HubStart,
    /// `drgnx update`, with the user's answer (or `--accept-loss`).
    Update { accept_loss: bool },
    /// `drgnx update` on its copy of a store, in a folder that nothing reads yet: no snapshot is made, the folder that
    /// was copied is the way back.
    Copy { accept_loss: bool },
    /// `drgnx store reset`.
    StoreReset,
}

impl By {
    fn may_lose_source(self) -> bool {
        matches!(
            self,
            By::Update { accept_loss: true } | By::Copy { accept_loss: true } | By::StoreReset
        )
    }
}

/// What the install around an open is: the commit, where snapshots go and who opens.
#[derive(Clone, Debug)]
pub struct Install {
    pub commit: &'static str,
    /// Where snapshots go; empty: `backup/` beside the file that is opened.
    pub backup_root: PathBuf,
    pub by: By,
    /// What each open of this install ended in (one log per install, shared by its clones).
    pub log: Log,
}

/// The ends of the opens of one install other than `Fresh` and `Current`, newest last (a file once: its newest end).
#[derive(Clone, Debug, Default)]
pub struct Log(Arc<Mutex<Vec<Outcome>>>);

impl Log {
    pub fn outcomes(&self) -> Vec<Outcome> {
        saman::lock(&self.0).clone()
    }
}

static INSTALL: OnceLock<Install> = OnceLock::new();

/// The hub sets its install once, at start. Later calls keep the first.
pub fn set_install(install: Install) {
    // a second set keeps the first: one install per process
    if INSTALL.set(install).is_err() {
        tracing::debug!("the install of this process was set already");
    }
}

/// The install an owner's open uses for the file at PATH: the process's own, else a development one that keeps its
/// snapshots in `backup/` beside the file.
pub fn install(path: &Path) -> Install {
    let mut i = process_install().clone();
    if i.backup_root.as_os_str().is_empty() {
        i.backup_root = path
            .parent()
            .map_or_else(PathBuf::new, |d| d.join("backup"));
    }
    i
}

fn process_install() -> &'static Install {
    INSTALL.get_or_init(|| Install {
        commit: "dev",
        backup_root: PathBuf::new(),
        by: By::HubStart,
        log: Log::default(),
    })
}

/// The ends of the opens of this process's install: `doctor` and the notices read them.
pub fn outcomes() -> Vec<Outcome> {
    process_install().log.outcomes()
}

/// What one open of a store file ended in, for `doctor` and the notices.
#[derive(Clone, Debug, PartialEq)]
pub struct Outcome {
    pub file: &'static str,
    pub path: PathBuf,
    pub from: Option<u32>,
    pub to: u32,
    pub opened: super::Opened,
}

pub(super) fn record(
    log: &Log,
    s: &Schema,
    path: &Path,
    from: Option<u32>,
    opened: &super::Opened,
) {
    let mut all = saman::lock(&log.0);
    if matches!(opened, super::Opened::Fresh | super::Opened::Current) {
        // a file that was missing and is there again is no longer refused
        all.retain(|o| {
            o.path != path
                || !matches!(
                    o.opened,
                    super::Opened::Refused {
                        why: RefuseWhy::Missing(_),
                        ..
                    }
                )
        });
        return;
    }
    all.retain(|o| o.path != path);
    all.push(Outcome {
        file: s.file,
        path: path.to_path_buf(),
        from,
        to: s.target(),
        opened: opened.clone(),
    });
}

/// What is read of a file before anything is written.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Probe {
    Missing,
    /// A file with no tables (made by the caller, or by an open that stopped).
    Empty,
    Found {
        app_id: i32,
        number: u32,
    },
    Unreadable(String),
}

impl Probe {
    /// No file, or one with no tables: what an open makes, unless the file must be there.
    pub(super) fn holds_nothing(&self) -> bool {
        matches!(self, Probe::Missing | Probe::Empty)
    }
}

/// A file that is not a database, or is corrupt, is `Unreadable` (a table row). Any other failure (a lock, an I/O error,
/// a path that cannot be opened) is the caller's error: the file may be fine, so it is kept and the open fails.
fn classify(e: rusqlite::Error) -> Result<Probe> {
    match &e {
        rusqlite::Error::SqliteFailure(f, _)
            if matches!(
                f.code,
                rusqlite::ErrorCode::NotADatabase | rusqlite::ErrorCode::DatabaseCorrupt
            ) =>
        {
            Ok(Probe::Unreadable(e.to_string()))
        }
        _ => Err(e.into()),
    }
}

/// Read PATH read-only: its application id and schema number.
pub(super) fn probe(b: &saman::Blocking, path: &Path) -> Result<Probe> {
    match eitri::fs::metadata(b, path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Probe::Missing),
        Err(e) => return Err(e.into()),
        Ok(m) if m.len() == 0 => return Ok(Probe::Empty),
        Ok(_) => {}
    }
    let conn = match open_readonly(path) {
        Ok(c) => c,
        Err(Error::Sqlite(e)) => return classify(e),
        Err(e) => return Err(e),
    };
    let tables: i64 = match conn.query_row("select count(*) from sqlite_schema", [], |r| r.get(0)) {
        Ok(n) => n,
        Err(e) => return classify(e),
    };
    if tables == 0 {
        return Ok(Probe::Empty);
    }
    let app_id: i32 = match conn.pragma_query_value(None, "application_id", |r| r.get(0)) {
        Ok(v) => v,
        Err(e) => return classify(e),
    };
    let number = match conn.query_row("select value from meta where key = 'schema'", [], |r| {
        r.get::<_, String>(0)
    }) {
        Ok(v) => v.trim().parse().unwrap_or(0),
        Err(rusqlite::Error::QueryReturnedNoRows) => 0,
        Err(rusqlite::Error::SqliteFailure(_, Some(m))) if m.starts_with("no such table") => 0,
        Err(e) => return classify(e),
    };
    Ok(Probe::Found { app_id, number })
}

/// The schema number CONN's file keeps (0: none, or none that reads).
pub(super) fn number_in(conn: &crate::Connection) -> u32 {
    conn.query_row("select value from meta where key = 'schema'", [], |r| {
        r.get::<_, String>(0)
    })
    .ok()
    .and_then(|v| v.trim().parse().ok())
    .unwrap_or(0)
}

/// What to do with the file.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Decision {
    Make,
    Keep,
    Migrate {
        from: u32,
    },
    Rebuild {
        from: u32,
        why: RebuildWhy,
        /// Back up first (a source or live store).
        backup: bool,
        /// The file cannot be read, so it is moved aside, not copied.
        aside: bool,
    },
    Refuse {
        found: u32,
        why: RefuseWhy,
    },
}

/// The §4.4 table, with §9 answer 3. At a hub or process start ([`By::HubStart`]) a source or live store is made or
/// kept, and nothing else: its number must be this program's.
pub(super) fn decide(s: &Schema, p: &Probe, by: By) -> Decision {
    let kept_at_start = by == By::HubStart && s.class != Class::Derived;
    match p {
        Probe::Missing | Probe::Empty => Decision::Make,
        Probe::Unreadable(e) if kept_at_start => Decision::Refuse {
            found: 0,
            why: RefuseWhy::WouldLoseData(RebuildWhy::Unreadable(e.clone())),
        },
        Probe::Unreadable(e) => lossy(s, by, 0, RebuildWhy::Unreadable(e.clone()), true),
        Probe::Found { app_id, number } => {
            if *app_id != 0 && *app_id != APPLICATION_ID {
                return Decision::Refuse {
                    found: *number,
                    why: RefuseWhy::NotOurs(*app_id),
                };
            }
            let n = *number;
            if n == s.target() {
                Decision::Keep
            } else if n > s.target() {
                match s.class {
                    Class::Source => Decision::Refuse {
                        found: n,
                        why: RefuseWhy::NewerSource,
                    },
                    Class::Live if kept_at_start => Decision::Refuse {
                        found: n,
                        why: RefuseWhy::NewerSource,
                    },
                    Class::Live => rebuild(n, RebuildWhy::Newer, true, false),
                    Class::Derived => rebuild(n, RebuildWhy::Newer, false, false),
                }
            } else if kept_at_start {
                Decision::Refuse {
                    found: n,
                    why: RefuseWhy::NeedsUpdate,
                }
            } else if n < s.base {
                lossy(s, by, n, RebuildWhy::BelowBase, false)
            } else {
                Decision::Migrate { from: n }
            }
        }
    }
}

/// A rebuild that costs data when the store is a source: refused unless the user's own command opens it.
pub(super) fn lossy(s: &Schema, by: By, from: u32, why: RebuildWhy, aside: bool) -> Decision {
    match s.class {
        Class::Derived => rebuild(from, why, false, false),
        Class::Live => rebuild(from, why, true, aside),
        Class::Source if by.may_lose_source() => rebuild(from, why, true, aside),
        Class::Source => Decision::Refuse {
            found: from,
            why: RefuseWhy::WouldLoseData(why),
        },
    }
}

fn rebuild(from: u32, why: RebuildWhy, backup: bool, aside: bool) -> Decision {
    Decision::Rebuild {
        from,
        why,
        backup,
        aside,
    }
}
