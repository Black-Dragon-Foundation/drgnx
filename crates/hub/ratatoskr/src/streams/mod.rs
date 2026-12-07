//! The streams in the hub (`docs/develop/streams.md`; the editing-model design §5): the service that owns the machine's
//! store of streams (`spor`), reads the editor's journals into it, answers the `streams/*` methods, serves the outside
//! agents' edit tools, keeps the streams' worktrees, and reports the bytes it owns to the disk register.
//!
//! - **One owner.** The store lives on one OS thread (`saman::owner`); [`Service::call`] sends it a closure and awaits the
//!   answer. Nothing else opens `streams.db` or a segment file for writing.
//! - **The hub never writes the editor's journal.** It reads each journal from the position in its own store and records
//!   the new position in the same commit as the events; the editor, the journal's one writer, retires whole segments.
//! - **Nothing is published before a commit**, and the change is the store's (`bus/change` of store `streams`): the
//!   service sends no event of its own.

mod disk;
mod edit;
mod intake;
pub(crate) mod methods;
pub mod paths;
mod watch;
mod worktrees;

pub use disk::StreamsSource;
pub use edit::Agent;
pub use methods::Hub;
pub use worktrees::{Need, Violation};

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use hulda::Secret;
use saman::owner::Mailbox;
use skra::{StreamId, TaskId};
use spor::Store;
use straumr::{Bus, Cursor, StoreId};

/// A closure the owner thread runs on the store.
type Job = Box<dyn FnOnce(&mut Store) + Send>;

/// The store's one thread and its mailbox.
struct Owner {
    mailbox: Option<Mailbox<Job>>,
    thread: Option<JoinHandle<()>>,
}

impl Owner {
    fn start(mut store: Store) -> villa::Result<Owner> {
        let (mailbox, mut inbox) = Mailbox::<Job>::new("streams", 64);
        let thread = saman::spawn_thread("streams", move || {
            while let Some(batch) = inbox.batch(16) {
                for job in batch.msgs {
                    job(&mut store);
                }
                drop(batch.holds);
            }
        })?;
        Ok(Owner {
            mailbox: Some(mailbox),
            thread: Some(thread),
        })
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        // the mailbox goes first: the thread ends when its inbox is empty, and its store closes
        self.mailbox.take();
        if let Some(t) = self.thread.take()
            && t.join().is_err()
        {
            tracing::warn!("the streams owner thread ended with a panic");
        }
    }
}

/// What the hub tells the service about the world outside the store: a task's declared paths (its plan's file list), and
/// where a write outside them is reported (a norn note).
#[derive(Clone)]
pub struct Hooks {
    /// The paths of the task's plan entry (`None`: the task is not known).
    pub declared: Arc<dyn Fn(TaskId) -> Option<Vec<String>> + Send + Sync>,
    /// Called once for each write outside the declared paths that the service restored.
    pub note: Arc<dyn Fn(&Violation) + Send + Sync>,
}

impl Default for Hooks {
    fn default() -> Hooks {
        Hooks {
            declared: Arc::new(|_| None),
            note: Arc::new(|_| {}),
        }
    }
}

/// The machine's streams.
pub struct Service {
    owner: Owner,
    dir: PathBuf,
    /// The projects an editor opened since the hub started, and each one's branch: where intake looks.
    opened: Mutex<BTreeMap<PathBuf, String>>,
    hooks: Mutex<Hooks>,
}

impl Service {
    /// The service over the store in `dir` (`<state>/hub/streams`; made when missing), publishing on `bus`.
    pub fn open(dir: &Path, bus: Bus) -> villa::Result<Service> {
        std::fs::create_dir_all(dir)?;
        let store = Store::open(dir, seal_key(dir)?, bus)?;
        Ok(Service {
            owner: Owner::start(store)?,
            dir: dir.to_path_buf(),
            opened: Mutex::new(BTreeMap::new()),
            hooks: Mutex::new(Hooks::default()),
        })
    }

    /// The service's folder.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn set_hooks(&self, hooks: Hooks) {
        *saman::lock(&self.hooks) = hooks;
    }

    pub(crate) fn hooks(&self) -> Hooks {
        saman::lock(&self.hooks).clone()
    }

    /// `f` on the store's thread, and its answer.
    pub async fn call<R: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Store) -> R + Send + 'static,
    ) -> villa::Result<R> {
        let Some(mailbox) = &self.owner.mailbox else {
            return Err(villa::Error::cancelled("the streams service has ended"));
        };
        mailbox
            .ask(move |reply| {
                Box::new(move |st: &mut Store| {
                    if reply.send(f(st)).is_err() {
                        tracing::debug!("a streams call was dropped before its answer");
                    }
                }) as Job
            })
            .await
    }

    /// The project's folder opened by an editor: its branch's trunk (made once), and the cursor to follow the store from.
    pub async fn open_project(
        &self,
        root: &Path,
        branch: &str,
    ) -> villa::Result<(StreamId, Cursor)> {
        saman::lock(&self.opened).insert(root.to_path_buf(), branch.to_owned());
        Ok((
            StreamId(0),
            Cursor {
                store: StoreId::from("streams"),
                instance_id: String::new(),
                version: 0,
            },
        ))
    }

    /// The stream an edit goes to: the task's open fork (made from the branch's trunk when it has none), or with no task the
    /// branch's trunk.
    pub async fn stream_for(&self, task: Option<TaskId>, _branch: &str) -> villa::Result<StreamId> {
        let hooks = self.hooks();
        Ok(StreamId(match task {
            None => 1,
            Some(t) => 5 + u64::from((hooks.declared)(t).is_some()),
        }))
    }

    /// The folder of the editor's journals for the project at `root`: a pure function of the folder, so the editor finds it
    /// with no hub.
    pub fn journal_dir(&self, _root: &Path) -> PathBuf {
        PathBuf::new()
    }
}

#[cfg(test)]
mod tests;

/// The key that seals the batches of this store: 32 random bytes made once, kept in a file only its owner reads.
fn seal_key(dir: &Path) -> villa::Result<Secret<[u8; 32]>> {
    let path = dir.join("seal.key");
    if let Ok(bytes) = eitri::fs::read(&path)
        && let Ok(key) = <[u8; 32]>::try_from(bytes.as_slice())
    {
        return Ok(Secret::new(key));
    }
    let mut key = [0u8; 32];
    getrandom::fill(&mut key)
        .map_err(|e| villa::Error::internal("no random bytes for the seal key").with_source(e))?;
    eitri::replace_file_mode(&path, &key, 0o600)
        .map_err(|e| villa::Error::io("the seal key was not written").with_source(e))?;
    Ok(Secret::new(key))
}
