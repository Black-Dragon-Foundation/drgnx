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

mod anchor;
pub mod branches;
mod disk;
pub(crate) mod door;
pub(crate) mod edit;
pub mod forget;
mod intake;
mod journals;
pub mod merged;
pub mod methods;
pub mod paths;
pub mod returned;
pub mod revert;
pub mod sessions;
pub mod tap;
pub mod views;
mod watch;
pub mod work;
mod worktrees;

pub use disk::StreamsSource;
pub use edit::Agent;
pub use methods::Hub;
pub use sessions::Sessions;
pub use worktrees::{Need, Violation};

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use hulda::Secret;
use runstav::methods::files::Privacy;
use runstav::stores::{Kind, SEAL_KEY, Stores};
use saman::owner::{Mailbox, ThreadEnd};
use skra::{StreamId, TaskId};
use spor::{Cause, RepoBranch, Store};
use straumr::{Bus, Cursor, StoreId};

/// The streams service of the front, once the hub has started it.
pub fn service_of(f: &dyn crate::host::Host) -> Option<Arc<Service>> {
    methods::service(f).ok().cloned()
}

/// A closure the owner thread runs on the store, with the owner thread's [`saman::Blocking`] token (the store's calls
/// block; the token is the owner's, never the caller's).
type Job = Box<dyn FnOnce(&saman::Blocking, &mut Store) + Send>;

/// The store's one thread and its mailbox.
struct Owner {
    mailbox: Arc<Mutex<Option<Mailbox<Job>>>>,
    thread: Mutex<Option<ThreadEnd>>,
}

impl Owner {
    fn start(mut store: Store) -> villa::Result<Owner> {
        let (mailbox, mut inbox) = Mailbox::<Job>::new("streams", 64);
        let mailbox = Arc::new(Mutex::new(Some(mailbox)));
        let asked = Arc::clone(&mailbox);
        // the ask: the mailbox goes, and the thread ends when its inbox is empty
        let thread = ThreadEnd::start(
            "streams",
            move || drop(saman::lock(&asked).take()),
            move |b| {
                while let Some(batch) = inbox.batch(16) {
                    for job in batch.msgs {
                        // a job that panics fails its own caller (its reply is dropped with it) and is told; the owner goes on
                        // with the next job, so one bad job never stops the machine's streams
                        // `run_job` is the one way a job runs: what it committed goes to the file's pressure, and a WAL
                        // past its limit asks urdr's sync thread for a checkpoint (the owner never waits for the flush),
                        // after a job that panicked too
                        let ran = store.run_job(|s| {
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job(b, s)))
                        });
                        if let Err(panic) = ran {
                            let what = panic
                                .downcast_ref::<&str>()
                                .map(|s| (*s).to_owned())
                                .or_else(|| panic.downcast_ref::<String>().cloned())
                                .unwrap_or_else(|| "a panic with no text".to_owned());
                            tracing::error!(
                                "streams: a job of the owner panicked and failed: {what}"
                            );
                        }
                    }
                    drop(batch.holds);
                }
                // the sync and reader threads end with the store: its file is free when the thread's end is signalled
                store.end(b);
            },
        )?;
        Ok(Owner {
            mailbox,
            thread: Mutex::new(Some(thread)),
        })
    }

    /// The mailbox, for a call; none once the owner has ended.
    fn mailbox(&self) -> Option<Mailbox<Job>> {
        saman::lock(&self.mailbox).clone()
    }

    /// The owner ends: its mailbox goes first, the thread ends when its inbox is empty (every job already sent runs), and
    /// its store closes. Returns once the thread has ended; a second call finds it gone.
    fn end(&self) {
        drop(saman::lock(&self.mailbox).take());
        if let Some(mut t) = saman::lock(&self.thread).take() {
            // every job already sent runs first: no bound (the service's stop is the one caller)
            let end = t.end_unbounded();
            if !end.is_clean() {
                tracing::warn!(%end, "the streams owner thread did not end cleanly");
            }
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
    /// Called once for each record of an editor journal that intake skipped (it is whole but is no record).
    pub quarantined: Arc<dyn Fn(&Quarantined) + Send + Sync>,
    /// Why the user keeps each of these paths out ([`crate::host::Host::refusals`]): asked before intake reads a file.
    /// An error: nobody knows, so it reads none of them.
    pub refusals: Arc<RefusalsFn>,
    /// What each of these paths is ([`crate::host::Host::private`]): asked before intake takes anything of a journal.
    /// A file that is not [`Privacy::Normal`] leaves no text in the hub. An error: there is nobody to ask, so the
    /// journal stays as it is.
    pub private: Arc<PrivateFn>,
    /// [`Hooks::private`] as the change tool asks it, with the worktree that it works in (the hub's
    /// [`crate::host::Shown::privacy_below`]). None: [`Hooks::private`] answers it too.
    pub private_below: Option<Arc<PrivateBelowFn>>,
}

/// How the change tool asks what a file is ([`Hooks::private_below`]).
pub type PrivateBelowFn =
    dyn Fn(PathBuf, Vec<PathBuf>) -> villa::Result<Vec<Privacy>> + Send + Sync;

/// How intake asks what the deny list keeps out ([`Hooks::refusals`]).
pub type RefusalsFn = dyn Fn(Vec<PathBuf>) -> villa::Result<crate::host::Refusals> + Send + Sync;

/// How intake asks what a file is ([`Hooks::private`]).
pub type PrivateFn = dyn Fn(Vec<PathBuf>) -> villa::Result<Vec<Privacy>> + Send + Sync;

impl Default for Hooks {
    fn default() -> Hooks {
        Hooks {
            declared: Arc::new(|_| None),
            note: Arc::new(|_| {}),
            quarantined: Arc::new(|_| {}),
            refusals: Arc::new(|paths: Vec<PathBuf>| Ok(vec![None; paths.len()])),
            private: Arc::new(|paths: Vec<PathBuf>| Ok(vec![Privacy::Normal; paths.len()])),
            private_below: None,
        }
    }
}

/// A record of an editor's journal that intake skipped, so that the others go on: where it is and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Quarantined {
    pub root: PathBuf,
    pub doc: skra::DocId,
    pub record: skra::BadRecord,
}

/// The machine's streams.
pub struct Service {
    owner: Owner,
    /// What is not of the store: the editors' journals and the worktrees ([`Places::home`]).
    dir: PathBuf,
    /// The projects an editor opened since the hub started, and each one's branch: where intake looks.
    opened: Mutex<BTreeMap<PathBuf, String>>,
    /// The cause that the next batch of a checkout's editor journals carries (by a folder of it): set by a session that is
    /// about to write through an open buffer, dropped when a batch of that checkout is taken.
    noted: Arc<Mutex<BTreeMap<PathBuf, Cause>>>,
    /// The events of the editor journals that wait for a parent the stream lacks (see `intake`).
    waits: Arc<intake::Waits>,
    hooks: Mutex<Hooks>,
    /// What the content rule said of the documents that agents' calls asked about.
    secrets: Arc<door::Secrets>,
    /// The OS watch on the journal folders and the agents' worktrees; made by [`Service::follow`].
    watcher: Mutex<Option<watch::Watches>>,
    /// The thread that takes the watch's words (made with the watcher), joined by [`Service::stop`].
    watch_thread: Mutex<Option<JoinHandle<()>>>,
    /// The overlays whose commit runs now ([`Service::overlay_settle`]).
    pub(crate) running: crate::overlay::Commits,
    /// The files of a worktree as a commit writes and reads them; a test puts one that fails.
    pub(crate) disk: Arc<dyn crate::overlay::commit::Files + Send + Sync>,
    /// What to tell the next open of a project of the texts that a write at the hub's start set aside: the project's
    /// folder, the file, the words. The start has no caller; [`Service::open_project`] takes a project's entries.
    untold: Mutex<Vec<(PathBuf, PathBuf, String)>>,
}

/// The two folders of the service.
#[derive(Clone, Debug)]
pub struct Places {
    /// The store: `streams.db`, the segments of each stream and the key of the seals.
    pub store: PathBuf,
    /// The editors' journals and the worktrees: this folder stays when the store has another one.
    pub home: PathBuf,
    /// The store must be there with its key: nothing of it is made ([`Stores::must_exist`]).
    must_exist: bool,
}

impl Places {
    /// Where STORES has them. With a state file the store must be there, with the key of its seals.
    pub fn of(b: &saman::Blocking, stores: &Stores) -> villa::Result<Places> {
        if let Some(needed) = stores.missing(b, Kind::Streams) {
            // no open comes after it, so the reason goes here into what `status` and the doctor tell of the store files
            urdr::schema::missing(&spor::SCHEMA_CHAIN, &stores.file(Kind::Streams), &needed);
        }
        stores.to_open(b, Kind::Streams)?;
        Ok(Places {
            must_exist: stores.must_exist(Kind::Streams),
            store: stores.folder(Kind::Streams),
            home: stores.streams_home(),
        })
    }

    /// Both in DIR: a test's.
    #[cfg(any(test, feature = "test-support"))]
    pub fn one(dir: &Path) -> Places {
        Places {
            store: dir.to_path_buf(),
            home: dir.to_path_buf(),
            must_exist: false,
        }
    }
}

impl Service {
    /// The service over the store in `dir` (made when missing), publishing on `bus`.
    #[cfg(any(test, feature = "test-support"))]
    pub fn open(b: &saman::Blocking, dir: &Path, bus: Bus) -> villa::Result<Service> {
        Service::open_on(b, dir, bus, &urdr::disk::Disks::default())
    }

    /// [`Service::open`] with the store's file on DISKS (the hub's): its pressure is the disk's one state.
    #[cfg(any(test, feature = "test-support"))]
    pub fn open_on(
        b: &saman::Blocking,
        dir: &Path,
        bus: Bus,
        disks: &urdr::disk::Disks,
    ) -> villa::Result<Service> {
        Service::open_at(b, Places::one(dir), bus, disks)
    }

    /// The service with the store and the other files where PLACES has them, publishing on `bus`. The store's file is on
    /// DISKS (the hub's): its pressure is the disk's one state.
    pub fn open_at(
        b: &saman::Blocking,
        places: Places,
        bus: Bus,
        disks: &urdr::disk::Disks,
    ) -> villa::Result<Service> {
        let Places {
            store: at,
            home,
            must_exist,
        } = places;
        eitri::fs::create_dir_all(b, &home)?;
        let mut store = if must_exist {
            Store::open_existing(b, &at, kept_key(b, &at)?, bus, disks)?
        } else {
            eitri::fs::create_dir_all(b, &at)?;
            Store::open_on(b, &at, seal_key(b, &at)?, bus, disks)?
        };
        // a commit that the last hub did not finish: the overlay is open again, and a new check reads the disk
        for (_, _, s) in store.overlays_live()? {
            if matches!(
                store.overlay_state(s)?,
                spor::overlay::OverlayState::Committing { .. }
            ) {
                store.overlay_event(s, &spor::overlay::OverlayEvent::Restart)?;
            }
        }
        Ok(Service {
            owner: Owner::start(store)?,
            dir: home,
            opened: Mutex::new(BTreeMap::new()),
            noted: Arc::default(),
            waits: Arc::default(),
            hooks: Mutex::new(Hooks::default()),
            secrets: Arc::default(),
            watcher: Mutex::new(None),
            watch_thread: Mutex::new(None),
            running: Default::default(),
            disk: Arc::new(crate::overlay::commit::Disk),
            untold: Mutex::default(),
        })
    }

    /// The service ends: the OS watch goes (its thread ends with the channel and is joined, after the pass it was in),
    /// then the store's owner thread (after every job sent to it). Blocks until both have ended; calls after it are
    /// answered as cancelled, and a second stop finds nothing to do.
    pub fn stop(&self, b: &saman::Blocking) {
        drop(saman::lock(&self.watcher).take());
        if let Some(t) = saman::lock(&self.watch_thread).take()
            && saman::join(b, t).is_err()
        {
            tracing::warn!("the streams watch thread ended with a panic");
        }
        self.owner.end();
    }

    /// Whether the service has ended ([`Service::stop`]).
    pub(crate) fn is_stopped(&self) -> bool {
        self.owner.mailbox().is_none()
    }

    /// The folder of the editors' journals and the worktrees ([`Places::home`]).
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// How long, and for how many events of a document, intake holds an event whose parent the stream lacks before it
    /// quarantines it.
    pub fn set_hold(&self, max: usize, limit: std::time::Duration) {
        self.waits.set(max, limit);
    }

    /// The intake reads no file above `max` bytes for the version that typing stands on.
    pub fn set_anchor_limit(&self, max: u64) {
        self.waits.set_limit(max);
    }

    pub fn set_hooks(&self, hooks: Hooks) {
        *saman::lock(&self.hooks) = hooks;
    }

    pub(crate) fn hooks(&self) -> Hooks {
        saman::lock(&self.hooks).clone()
    }

    /// `f` on the store's thread (with that thread's token), and its answer.
    pub async fn call<R: Send + 'static>(
        &self,
        f: impl FnOnce(&saman::Blocking, &mut Store) -> R + Send + 'static,
    ) -> villa::Result<R> {
        let Some(mailbox) = self.owner.mailbox() else {
            return Err(villa::Error::cancelled("the streams service has ended"));
        };
        mailbox
            .ask(move |reply| {
                Box::new(move |b: &saman::Blocking, st: &mut Store| {
                    if reply.send(f(b, st)).is_err() {
                        tracing::debug!("a streams call was dropped before its answer");
                    }
                }) as Job
            })
            .await
    }

    /// [`Service::call`] for sync code (the disk register's source, the watch's thread): `f` on the store's thread (with
    /// that thread's token), and the caller waits for its answer, so it shows its own [`saman::Blocking`] token. Never
    /// call it from the store's own thread.
    pub fn call_sync<R: Send + 'static>(
        &self,
        b: &saman::Blocking,
        f: impl FnOnce(&saman::Blocking, &mut Store) -> R + Send + 'static,
    ) -> villa::Result<R> {
        let Some(mailbox) = self.owner.mailbox() else {
            return Err(villa::Error::cancelled("the streams service has ended"));
        };
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        mailbox.tell(Box::new(move |b: &saman::Blocking, st: &mut Store| {
            if tx.send(f(b, st)).is_err() {
                tracing::debug!("a streams call was dropped before its answer");
            }
        }) as Job);
        saman::recv(b, &rx)
            .map_err(|_| villa::Error::cancelled("the streams service ended before it answered"))
    }

    /// NOTES of texts that a write set aside in ROOT, told at the next open of it.
    pub(crate) fn tell_at_open(&self, root: &Path, notes: Vec<(PathBuf, String)>) {
        let mut untold = saman::lock(&self.untold);
        untold.extend(notes.into_iter().map(|(p, n)| (root.to_path_buf(), p, n)));
    }

    /// The writes that a crash cut short below ROOT, where their records are beside their files, ended, and what they
    /// set aside told on TRUNK. The search walks every folder, so no answer waits for it.
    pub(crate) async fn end_cut_writes(&self, root: &Path, trunk: StreamId) -> villa::Result<()> {
        let at = root.to_path_buf();
        if crate::clock::blocking(move |_| eitri::safe::lists_records(&at)).await? {
            return Ok(());
        }
        let kept = crate::undo::revert::recover_writes(root).await;
        self.call(move |_, st| notice_kept(st, trunk, kept)).await?
    }

    /// The project's folder opened by an editor: its branch's trunk (made once), and the cursor to follow the store from.
    pub async fn open_project(
        &self,
        root: &Path,
        branch: &str,
    ) -> villa::Result<(StreamId, Cursor)> {
        saman::lock(&self.opened).insert(root.to_path_buf(), branch.to_owned());
        // a write that a crash cut short is ended before the editor reads the files; where there is no git folder to
        // hold the records, the folders are searched for them after the answer ([`Service::end_cut_writes`])
        let at = root.to_path_buf();
        let listed = crate::clock::blocking(move |_| eitri::safe::lists_records(&at)).await?;
        let mut kept = if listed {
            crate::undo::revert::recover_writes(root).await
        } else {
            Vec::new()
        };
        saman::lock(&self.untold).retain(|(of, path, note)| {
            let theirs = of == root;
            if theirs {
                kept.push((path.clone(), note.clone()));
            }
            !theirs
        });
        let journals = self.journals();
        let (branch, at) = (branch.to_owned(), root.to_path_buf());
        let (trunk, version, instance) = self
            .call(move |b, st| -> villa::Result<_> {
                // on the store's own thread: the one place that may block
                eitri::fs::create_dir_all(b, &journals)?;
                let key = sessions::repo_branch(b, &at, &branch);
                let trunk = st.trunk(&key)?;
                notice_kept(st, trunk, kept)?;
                Ok((trunk, st.version()?, st.instance().to_owned()))
            })
            .await??;
        Ok((
            trunk,
            Cursor {
                store: StoreId::from(STORE),
                instance_id: instance,
                version,
            },
        ))
    }

    /// The stream an edit goes to: the task's open fork (made from the branch's trunk when it has none), or with no task the
    /// branch's trunk.
    pub async fn stream_for(
        &self,
        task: Option<TaskId>,
        branch: &RepoBranch,
    ) -> villa::Result<StreamId> {
        let branch = branch.clone();
        self.call(move |b, st| st.stream_for(b, task, &branch))
            .await?
    }

    /// The folder of the editor's journals, of all files: the editor finds it with no hub
    /// ([`runstav::paths::file_journals_in`]). Each journal names its file, which says the project that it is of.
    pub fn journals(&self) -> PathBuf {
        runstav::paths::file_journals_in(&self.dir)
    }

    /// Whether ROOT is in a worktree that the hub made from a stream's text ([`Service::worktree_path`]).
    fn is_stream_worktree(&self, root: &Path) -> bool {
        root.starts_with(self.dir.join("worktrees"))
    }

    /// The branch the editor opened the project at `root` on.
    pub fn opened_branch(&self, root: &Path) -> Option<String> {
        saman::lock(&self.opened).get(root).cloned()
    }

    /// The projects that an editor opened on `branch`.
    pub(crate) fn opened_on(&self, branch: &str) -> Vec<PathBuf> {
        let opened = saman::lock(&self.opened);
        let on = opened.iter().filter(|(_, b)| b.as_str() == branch);
        on.map(|(root, _)| root.clone()).collect()
    }

    /// Takes the typing that waits in the editors' journals, on this thread: before a change that is measured from what
    /// the files hold.
    pub fn read_journals(&self, b: &saman::Blocking) -> villa::Result<()> {
        self.intake_here(b, self.projects()).map(|_| ())
    }

    /// The branch the checkout at `root` follows now: the one its `HEAD` names (read on a blocking thread), else (a
    /// detached head, no git) the one the editor opened it on.
    pub async fn branch_at(&self, root: &Path) -> Option<String> {
        let at = root.to_path_buf();
        let head =
            crate::clock::blocking(move |b| sessions::head_branch(b, bru::Top::of(b, &at).dir()))
                .await
                .ok()
                .flatten();
        head.or_else(|| self.opened_branch(root))
    }

    /// [`Service::branch_at`] with the repository of the checkout: the key of its trunk.
    pub async fn repo_branch_at(&self, root: &Path) -> Option<RepoBranch> {
        let name = self.branch_at(root).await?;
        let at = root.to_path_buf();
        crate::clock::blocking(move |b| sessions::repo_branch(b, &at, &name))
            .await
            .ok()
    }

    /// The next batch of the editor's journals for the checkout of `root` carries `cause` (a session's write through an open
    /// buffer: the editor applies it and names only the session and step). Dropped when a batch of them is taken.
    pub(crate) fn note_cause(&self, root: &Path, cause: Cause) {
        saman::lock(&self.noted).insert(root.to_path_buf(), cause);
    }

    /// The folders that an editor opened, each after the branch it was opened on.
    pub(crate) fn projects(&self) -> Vec<(String, PathBuf)> {
        saman::lock(&self.opened)
            .iter()
            .map(|(root, branch)| (branch.clone(), root.clone()))
            .collect()
    }
}

/// The id of the store on the bus.
const STORE: &str = "streams";

/// The files that task `t`'s plan names (the `files` of its record), read from the graph; none when the task is not there.
async fn declared_files(db: &norn::store::CoordDb, t: TaskId) -> Option<Vec<String>> {
    let n = i64::try_from(t.0).ok()?;
    db.read(move |conn| {
        Ok(urdr::graph::entity::by_n(conn, n)?.map(|e| {
            e.data
                .get("files")
                .and_then(serde_json::Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect::<Vec<String>>()
                })
                .unwrap_or_default()
        }))
    })
    .await
    .ok()
    .flatten()
}

/// The note on a task's record that says what an agent's write outside the declared files was, written by the hub.
async fn note_violation(writer: vitni::coord::Writer, v: Violation) {
    let hub = stofn::caller::Caller {
        class: runstav::registry::Class::Service,
        sid: None,
        job: None,
        conn_id: 0,
    };
    let text = format!(
        "{} wrote {} outside the files its task declares; the file was put back from the stream.",
        v.agent,
        v.path.display()
    );
    let id = format!("stream:{}", v.stream.0);
    let r = writer
        .write(&hub, "streams/note", move |tx| {
            let Some(stream) = urdr::graph::entity::by_id(tx.sql(), &id)? else {
                return Ok(());
            };
            let Some(task) = stream.data.get("task").and_then(serde_json::Value::as_str) else {
                return Ok(());
            };
            let Some(task) = urdr::graph::entity::by_id(tx.sql(), task)? else {
                return Ok(());
            };
            norn::tracker::ops::add_note(tx, &task, "progress", &text)?;
            Ok(())
        })
        .await;
    if let Err(e) = r {
        tracing::warn!("streams: the note of a write outside the declared files was not kept: {e}");
    }
}

/// The hub's start: the service over the streams of STORES, its hooks on the graph, and its bytes in the disk register.
pub fn start<H: crate::host::Host + 'static>(
    b: &saman::Blocking,
    front: &Arc<H>,
    stores: &Stores,
    tree: &saman::tree::Tree,
) {
    let started = Places::of(b, stores).and_then(|places| {
        let (bus, disks) = (front.bus().clone(), front.disks());
        front.streams().start_at(b, places, bus, &disks, tree)
    });
    let svc = match started {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!("the streams did not start: {}", e.message());
            return;
        }
    };
    wire(front, &svc, tree);
    if let Err(e) = front.add_disk_source(Arc::new(StreamsSource::new(svc))) {
        tracing::warn!("the streams are not in the disk register: {}", e.message);
    }
}

/// What the running service SVC asks of the hub ([`Hooks`]), and the intake again at each change of the deny list. In a
/// runtime's context.
pub fn wire<H: crate::host::Host + 'static>(
    front: &Arc<H>,
    svc: &Arc<Service>,
    tree: &saman::tree::Tree,
) {
    let (rt, db, writer) = (
        tokio::runtime::Handle::current(),
        front.writer().db.clone(),
        front.writer().clone(),
    );
    let (lists, asks) = (rt.clone(), Arc::downgrade(front));
    let (words, whose) = (rt.clone(), Arc::downgrade(front));
    let (below, of) = (rt.clone(), Arc::downgrade(front));
    // one owner for every note written, so none is queued behind the work.db writer's stop
    let notes = crate::clock::Shots::new(tree, "streams:note");
    svc.set_hooks(Hooks {
        // asked on the thread that reads the files, never on the runtime's or the store's
        refusals: Arc::new(move |paths: Vec<PathBuf>| match asks.upgrade() {
            Some(front) => lists.block_on(front.refusals(paths)),
            None => Err(villa::Error::cancelled("the hub is ending")),
        }),
        // on the same thread
        private: Arc::new(move |paths: Vec<PathBuf>| match whose.upgrade() {
            Some(front) => words.block_on(front.private(paths)),
            None => Err(villa::Error::cancelled("the hub is ending")),
        }),
        private_below: Some(Arc::new(
            move |root: PathBuf, paths: Vec<PathBuf>| match of.upgrade() {
                Some(front) => below.block_on(front.privacy_below(root, paths)),
                None => Err(villa::Error::cancelled("the hub is ending")),
            },
        )),
        declared: Arc::new(move |t| rt.block_on(declared_files(&db, t))),
        note: Arc::new(move |v| {
            notes.spawn("streams:note", note_violation(writer.clone(), v.clone()));
        }),
        quarantined: Arc::new(|q| {
            tracing::warn!(
                root = %q.root.display(),
                doc = q.doc.0,
                segment = q.record.segment,
                offset = q.record.offset,
                "streams: a journal record is quarantined: {}",
                q.record.why.without_text()
            );
        }),
    });
    // the event that ends a list with a problem, or one that keeps another file out: the journals are looked at again
    let Some(mut moved) = front.deny_changes() else {
        return;
    };
    let weak = Arc::downgrade(svc);
    crate::clock::Shots::new(tree, "streams:deny").spawn("streams:deny", async move {
        while moved.changed().await.is_ok() {
            let Some(svc) = weak.upgrade() else { break };
            if let Err(e) = svc.intake_once().await {
                tracing::warn!("streams: a pass over the journals failed: {}", e.message());
            }
        }
    });
}

/// The key of branch `name` in a test's store: of the repository whose trunk has that name, else of the one repository
/// that has a trunk. Not for a test with two projects.
#[cfg(test)]
pub(crate) fn repo_branch_in(st: &spor::Store, name: &str) -> RepoBranch {
    let all = st.streams().unwrap();
    let repo = all
        .iter()
        .filter(|s| s.branch.as_deref() == Some(name))
        .chain(all.iter())
        .find_map(|s| s.repo.clone())
        .expect("a trunk");
    RepoBranch {
        repo,
        name: name.to_owned(),
    }
}

#[cfg(test)]
mod tests;

/// The key in DIR; none when the file is not there.
fn key_in(b: &saman::Blocking, dir: &Path) -> villa::Result<Option<Secret<[u8; 32]>>> {
    match eitri::fs::read(b, dir.join(SEAL_KEY)) {
        Ok(bytes) => <[u8; 32]>::try_from(bytes.as_slice())
            .map(|key| Some(Secret::new(key)))
            .map_err(|_| {
                villa::Error::invalid("the seal key file is not 32 bytes; it is left as it is")
            }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(villa::Error::io("the seal key could not be read").with_source(e)),
    }
}

/// The key of a store that must be there: one that is missing is an error, and none is made.
fn kept_key(b: &saman::Blocking, dir: &Path) -> villa::Result<Secret<[u8; 32]>> {
    key_in(b, dir)?.ok_or_else(|| {
        villa::Error::not_found(format!("{} is missing", dir.join(SEAL_KEY).display()))
    })
}

/// Each of KEPT, a file and what a write set aside of it, as a notice of TRUNK's project.
fn notice_kept(st: &mut Store, trunk: StreamId, kept: Vec<(PathBuf, String)>) -> villa::Result<()> {
    for (path, note) in kept {
        let told = format!("{}: {note}.", path.display());
        st.notice(trunk, &format!("safe-write-kept:{}", path.display()), &told)?;
    }
    Ok(())
}

/// The key that seals the batches of this store: 32 random bytes made once, kept in a file only its owner reads. A key is
/// made only when the file is not there: a file that cannot be read, or is not 32 bytes, is an error and is never replaced
/// (a new key would make every seal made with the old one fail).
fn seal_key(b: &saman::Blocking, dir: &Path) -> villa::Result<Secret<[u8; 32]>> {
    if let Some(key) = key_in(b, dir)? {
        return Ok(key);
    }
    let mut key = [0u8; 32];
    getrandom::fill(&mut key)
        .map_err(|e| villa::Error::internal("no random bytes for the seal key").with_source(e))?;
    eitri::replace_file_mode(b, &dir.join(SEAL_KEY), &key, 0o600)
        .map_err(|e| villa::Error::io("the seal key was not written").with_source(e))?;
    Ok(Secret::new(key))
}
