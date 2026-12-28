//! What an update looks at before it writes a store: a program that still writes one, and a copy that would cut the
//! streams' event log.

use std::fmt;
use std::path::{Path, PathBuf};

use runstav::paths::Env;
use urdr::Schema;
use urdr::schema::Class;

/// What the user is told when `streams.db` is of a newer version than the hub: after a roll back, and by the doctor.
pub const STREAMS_OFF: &str = "the edit history, the undo and the agents' edit tools are off until an \
     update to a version that knows this store. Nothing is lost: streams.db and its event log stay as the newer version wrote them. Do not reset or replace streams.db";

/// A store that a program holds open for writing. The text says which one and how its hold ends; what to run after that is
/// the caller's to say.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InUse {
    pub file: PathBuf,
    /// The holder's PID, as the lease's file names it; empty when it names none.
    pub holder: String,
}

impl fmt::Display for InUse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let file = self.file.display();
        if self.holder.is_empty() {
            write!(f, "{file} is in use by a process that does not say its PID")?;
        } else {
            write!(
                f,
                "{file} is in use by process {pid} (`ps -fp {pid}` shows it)",
                pid = self.holder
            )?;
        }
        f.write_str(
            ", and it is not a hub that this shell can reach. It is a hub that was started with another XDG_RUNTIME_DIR, or \
             a process that a hub left. For a hub: run this command in a terminal of your desktop session, or stop that hub \
             with `drgnx stop` there. For a process that a hub left: end it",
        )?;
        if self.holder.is_empty() {
            Ok(())
        } else {
            write!(f, " (`kill {}`)", self.holder)
        }
    }
}

/// The first source or live store of SCHEMAS that a program holds open for writing. The kernel's lock says it, whatever
/// socket the program serves; a lease's file that nobody holds counts for nothing. A derived store is made again from its
/// source, so it is not asked.
pub fn in_use(b: &saman::Blocking, env: &Env, schemas: &[&Schema]) -> villa::Result<Option<InUse>> {
    let stores = runstav::stores::Stores::of(env)?;
    for s in schemas.iter().filter(|s| s.class != Class::Derived) {
        for file in super::plan::files_at(b, env, &stores, s)? {
            let held = urdr::lease_holder(b, &file).map_err(|e| {
                villa::Error::io(format!(
                    "cannot tell whether {} is in use: {e}",
                    file.display()
                ))
            })?;
            if let Some(holder) = held {
                return Ok(Some(InUse { file, holder }));
            }
        }
    }
    Ok(None)
}

/// Whether putting the copy SNAP back over the store at LIVE would cut the streams' event log. The log's segments are beside
/// that store, and beside no other. The hub removes, at its start, each event that the store does not name, and the copy
/// names only the events of its time.
pub fn cuts_the_log(b: &saman::Blocking, live: &Path, snap: &Path) -> bool {
    eitri::fs::present(b, snap) && has_segments(b, live) && !has_segments(b, snap)
}

/// Whether a folder beside the store at DB holds a segment of the log (`<stream>/events.NNNN.seg`).
fn has_segments(b: &saman::Blocking, db: &Path) -> bool {
    let names = |dir: &Path| {
        eitri::fs::read_dir(b, dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .collect::<Vec<_>>()
    };
    db.parent().is_some_and(|dir| {
        names(dir)
            .iter()
            .filter(|p| eitri::fs::is_dir(b, p))
            .flat_map(|p| names(p))
            .filter_map(|p| Some(p.file_name()?.to_string_lossy().into_owned()))
            .any(|n| n.starts_with("events.") && n.ends_with(".seg"))
    })
}
