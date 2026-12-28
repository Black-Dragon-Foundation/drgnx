//! What an update looks at before it writes a store: a program that still writes one.

use std::fmt;
use std::path::PathBuf;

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
    let stores = runstav::stores::Stores::of(b, env)?;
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
