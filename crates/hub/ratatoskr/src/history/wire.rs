//! The `history/*` methods: the front's handlers over [`Hub`].  One hub per project (its git common folder), its
//! `history.db` under `<state>/hub/history/<project>/`.  Git and the store run in blocking tasks.

use super::watch;
use super::{BatchChange, BatchReply, Hub, Tree};
use crate::dispatch::Caller;
use crate::front::Front;
use crate::runner::{internal, invalid};
use runstav::methods::history as w;
use runstav::wire::Error;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// The open projects' histories, and which hub each tracked buffer belongs to.
#[derive(Default)]
pub struct Hubs {
    /// The hub's change bus: each project's history is the owner of `history/<project>` on it.
    bus: Option<straumr::Bus>,
    open: Mutex<HashMap<String, Arc<Hub>>>,
    buffers: Mutex<HashMap<String, Arc<Hub>>>,
    /// The trees whose watcher events reach their hub (once per tree), by tree id.
    watched: Mutex<Vec<String>>,
    /// The revert previews not applied yet, and the worktrees a revert runs in.
    pub(crate) reverts: super::revert::Reverts,
}

/// The histories under the state folder as the sessions reach them (einherjar's port).
pub struct Histories {
    pub hubs: Arc<Hubs>,
    pub state: PathBuf,
}

impl einherjar::history::EditHistory for Histories {
    fn of_tree(&self, root: &Path) -> Option<Arc<dyn einherjar::history::TreeHistory>> {
        let (hub, tree) = self.hubs.of_tree(&self.state, root).ok()?;
        Some(Arc::new(InTree { hub, tree }))
    }
}

/// One worktree's history: its hub and its tree.
struct InTree {
    hub: Arc<Hub>,
    tree: Tree,
}

impl einherjar::history::TreeHistory for InTree {
    fn attach_agent(&self, flight: Arc<super::Flight>) -> Box<dyn Send + Sync> {
        Box::new(self.hub.attach_agent(&self.tree, flight))
    }
    fn claim(
        &self,
        named: &[String],
        plain_git: bool,
        sid: &str,
        cause: spor::Cause,
        end: f64,
    ) -> villa::Result<()> {
        self.hub
            .claim(&self.tree, named, plain_git, sid, old_cause(cause), end)
            .map(drop)
            .map_err(old_error)
    }
    fn newest_caused(&self, sid: &str, end: f64, step: Option<i64>) -> Option<i64> {
        self.hub.with(|h| {
            let op = h.last_caused_by(sid, end).ok().flatten()?;
            let mine = step.is_none_or(|k| {
                h.op(op)
                    .is_ok_and(|r| r.cause.step.as_deref() == Some(k.to_string().as_str()))
            });
            mine.then_some(op.0)
        })
    }
    fn boundary(&self, now: f64) -> villa::Result<i64> {
        self.hub.boundary(now).map_err(old_error)
    }
    fn changes_since(&self, since: i64) -> villa::Result<(String, Vec<String>)> {
        self.hub.changes_since(&self.tree, since).map_err(old_error)
    }
    fn note_cause(&self, cause: spor::Cause) {
        self.hub.note_cause(old_cause(cause));
    }
    fn on_agent_write(
        &self,
        rel: &str,
        bytes: &[u8],
        sid: &str,
        cause: spor::Cause,
        now: f64,
    ) -> villa::Result<()> {
        self.hub
            .on_agent_write(&self.tree, rel, bytes, sid, old_cause(cause), now)
            .map(drop)
            .map_err(old_error)
    }
}

/// The port's cause as the old history keeps it (until the history retires).
fn old_cause(c: spor::Cause) -> verdandi::Cause {
    verdandi::Cause {
        session: c.session,
        turn: c.turn,
        step: c.step,
        decision: c.decision,
        task: c.task,
        ..verdandi::Cause::default()
    }
}

fn old_error(e: verdandi::Error) -> villa::Error {
    villa::Error::internal(e.to_string())
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    saman::lock(m)
}

pub(crate) use stofn::gitdirs::git_dirs;

fn key_of(common: &Path) -> String {
    Sha256::digest(common.as_os_str().as_encoded_bytes())
        .iter()
        .take(8)
        .map(|b| format!("{b:02x}"))
        .collect()
}

impl Hubs {
    /// Histories whose records are published on BUS.
    pub fn with_bus(bus: straumr::Bus) -> Hubs {
        Hubs {
            bus: Some(bus),
            ..Hubs::default()
        }
    }

    fn hub_for(&self, dir: &Path, key: &str) -> Result<Arc<Hub>, Error> {
        let mut open = lock(&self.open);
        if let Some(h) = open.get(key) {
            return Ok(h.clone());
        }
        let hub = Arc::new(Hub::open(&dir.join(key)).map_err(|e| internal(e.to_string()))?);
        if let Some(bus) = &self.bus {
            hub.with(|h| h.publish_to(bus.clone(), &format!("history/{key}")))
                .map_err(|e| internal(e.to_string()))?;
        }
        hub.start_timers();
        open.insert(key.to_owned(), hub.clone());
        Ok(hub)
    }

    /// The history of the project worktree ROOT belongs to, and the tree (its git directory read with no link
    /// followed; nothing here runs git in it).  Every history the state folder STATE holds, for the start-up's pending
    /// reverts: [`Hubs::all`].
    pub(crate) fn of_tree(&self, state: &Path, root: &Path) -> Result<(Arc<Hub>, Tree), Error> {
        let (git_dir, common) = git_dirs(root)
            .ok_or_else(|| invalid(format!("{} is not a git worktree", root.display())))?;
        let hub = self.hub_for(&state.join("history"), &key_of(&common))?;
        let tree = Tree::new(
            root,
            &git_dir,
            crate::timeline::snapshot::head_of(root).as_deref(),
        );
        Ok((hub, tree))
    }

    /// The history KEY under DIR for a caller on a runtime worker: one not open yet is opened in the SQLite class.
    pub(crate) async fn hub_for_async(&self, dir: &Path, key: &str) -> Result<Arc<Hub>, Error> {
        if let Some(h) = lock(&self.open).get(key) {
            return Ok(h.clone());
        }
        // the file is opened on a SQLite thread, with no lock held; two callers that opened it at once keep the first
        let at = dir.join(key);
        let opened = saman::blocking::SQLITE
            .run("history-open", move || Hub::open(&at))
            .await
            .map_err(|e| internal(e.to_string()))?
            .map_err(|e| internal(e.to_string()))?;
        let mut open = lock(&self.open);
        if let Some(h) = open.get(key) {
            return Ok(h.clone());
        }
        let hub = Arc::new(opened);
        if let Some(bus) = &self.bus {
            hub.with(|h| h.publish_to(bus.clone(), &format!("history/{key}")))
                .map_err(|e| internal(e.to_string()))?;
        }
        hub.start_timers();
        open.insert(key.to_owned(), hub.clone());
        Ok(hub)
    }

    /// [`Hubs::of_tree`] for a caller on a runtime worker: the folder's git entries are read on a file thread and a history
    /// not open yet is opened on a SQLite thread ([`Hubs::hub_for_async`]).
    pub(crate) async fn of_tree_async(
        &self,
        state: &Path,
        root: &Path,
    ) -> Result<(Arc<Hub>, Tree), Error> {
        let at = root.to_path_buf();
        let (dirs, head) = saman::blocking::FS
            .run("history-tree", move || {
                let dirs = git_dirs(&at);
                let head = crate::timeline::snapshot::head_of(&at);
                (dirs, head)
            })
            .await
            .map_err(|e| internal(e.to_string()))?;
        let (git_dir, common) =
            dirs.ok_or_else(|| invalid(format!("{} is not a git worktree", root.display())))?;
        let hub = self
            .hub_for_async(&state.join("history"), &key_of(&common))
            .await?;
        Ok((hub, Tree::new(root, &git_dir, head.as_deref())))
    }

    /// Every project history under STATE (`<state>/history/<project>/`), opened.
    pub(crate) fn all(&self, state: &Path) -> Vec<Arc<Hub>> {
        let dir = state.join("history");
        let Ok(rd) = std::fs::read_dir(&dir) else {
            return Vec::new();
        };
        let mut keys: Vec<String> = rd
            .flatten()
            .filter(|e| e.path().join("history.db").exists())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        keys.sort();
        keys.iter()
            .filter_map(|k| self.hub_for(&dir, k).ok())
            .collect()
    }

    /// The history of the project worktree ROOT belongs to, and its tree, when that history is open already (a
    /// reader that must not make one: the editor's frames).  Nothing runs git.
    pub(crate) fn open_of(&self, root: &Path) -> Option<(Arc<Hub>, Tree)> {
        let (git_dir, common) = git_dirs(root)?;
        let hub = lock(&self.open).get(&key_of(&common)).cloned()?;
        Some((hub, Tree::new(root, &git_dir, None)))
    }

    fn of_buffer(&self, id: &str) -> Result<Arc<Hub>, Error> {
        lock(&self.buffers)
            .get(id)
            .cloned()
            .ok_or_else(|| invalid(format!("buffer {id} is not registered")))
    }
}

fn failed(e: verdandi::Error) -> Error {
    match e {
        verdandi::Error::Refused(m) => invalid(m),
        verdandi::Error::NotFound(m) => invalid(format!("not found: {m}")),
        e => internal(e.to_string()),
    }
}

/// `history/register`.
pub async fn register(f: &Front, _: &Caller, p: w::RegisterParams) -> Result<w::Registered, Error> {
    let untracked = |why: &str| w::Registered {
        doc: 0,
        tracked: false,
        reason: Some(why.to_owned()),
    };
    let root = PathBuf::from(&p.worktree_root);
    let (Some((git_dir, common)), Some(dirs)) = (git_dirs(&root), f.dirs.get()) else {
        return Ok(untracked("ignored"));
    };
    // plain git never runs where a sandboxed agent worked
    if f.core.runs.git().is_touched(&root).await.unwrap_or(true) {
        return Ok(untracked("agent-tree"));
    }
    let hub = f
        .core
        .history
        .hub_for_async(&dirs.hub.join("history"), &key_of(&common))
        .await?;
    let deny = norn::deny::DenyList::load(&dirs.home, &dirs.config);
    let (h2, id, rel) = (hub.clone(), p.buffer_id.clone(), p.path.clone());
    let root2 = root.clone();
    let tree = crate::clock::blocking(move || {
        let tree = Tree::new(
            &root2,
            &git_dir,
            crate::timeline::snapshot::head_of(&root2).as_deref(),
        );
        h2.register(&tree, &rel, &id, &deny, crate::clock::wall_secs())
            .map(|r| (tree, r))
    })
    .await
    .map_err(|e| internal(e.to_string()))?
    .map_err(failed)?;
    let (tree, r) = tree;
    if r.tracked {
        lock(&f.core.history.buffers).insert(p.buffer_id, hub.clone());
        start_watch(f, hub, tree, root).await;
    }
    Ok(w::Registered {
        doc: r.doc,
        tracked: r.tracked,
        reason: r.reason,
    })
}

/// The watcher's events for the git worktree ROOT an agent session works in reach its project's history (the session's
/// start): an edit the agent's own tool or shell made is recorded.  None for a folder that is no git worktree, or one a
/// sandboxed agent touched (plain git never runs there; its steps' rescans record it).
pub(crate) async fn watch_folder(f: &Front, root: &Path) {
    let Some(dirs) = f.dirs.get() else { return };
    // the folder is looked at off the hub's workers (a look that waits on the disk holds none: `eykt::disk`)
    let r = root.to_path_buf();
    let git = crate::clock::blocking(move || git_dirs(&r).is_some())
        .await
        .unwrap_or(false);
    if !git || f.core.runs.git().is_touched(root).await.unwrap_or(true) {
        return;
    }
    let (hubs, state, r) = (f.core.history.clone(), dirs.hub.clone(), root.to_path_buf());
    let now = crate::clock::wall_secs();
    // what the folder held against its head at the start is the session's too (its work is measured from the head)
    let Ok(Ok((hub, tree))) = crate::clock::blocking(move || {
        let (hub, tree) = hubs.of_tree(&state, &r)?;
        if let Err(e) = hub.rescan_dirty(&tree, now) {
            tracing::info!("history: {} not rescanned at its start: {e}", r.display());
        }
        Ok::<_, Error>((hub, tree))
    })
    .await
    else {
        return;
    };
    start_watch(f, hub, tree, root.to_path_buf()).await;
}

/// The watcher's events for TREE reach the hub, once per tree: a second reader of the project's one watcher.
async fn start_watch(f: &Front, hub: Arc<Hub>, tree: Tree, root: PathBuf) {
    let watched = &f.core.history.watched;
    {
        let mut w = lock(watched);
        if w.contains(&tree.id.0) {
            return;
        }
        w.push(tree.id.0.clone());
    }
    let Ok(project) = f.search.project(f, &root).await else {
        lock(watched).retain(|i| *i != tree.id.0);
        return;
    };
    // the versions reach the project's worktree overlays (once per project)
    project.feed(hub.subscribe());
    // the merge queue's ref watcher reads the same watcher's git events (once per repository)
    {
        use stjorn::host::Host as _;
        f.ref_watches.watch(
            project.base_root().to_path_buf(),
            project.tap(),
            f.tools().db().clone(),
            f.settings().clone(),
        );
    }
    // the tree's key among the project's watcher: main is `MAIN_TREE`, a worktree joins the one watcher under its id
    let key = {
        let (t, p) = (tree.clone(), project.clone());
        crate::clock::blocking(move || {
            if std::fs::canonicalize(&t.root).is_ok_and(|r| r == p.base_root()) {
                return Some(hrafn::MAIN_TREE.to_string());
            }
            let key = t.id.0.clone();
            let spec = hrafn::TreeSpec {
                key: key.clone(),
                root: t.root.clone(),
                gitdir: t.git_dir.clone(),
            };
            match p.add_tree(spec) {
                Ok(()) => Some(key),
                Err(e) => {
                    tracing::warn!("history: {} runs unwatched: {e}", t.root.display());
                    None
                }
            }
        })
        .await
        .ok()
        .flatten()
    };
    let Some(key) = key else {
        lock(watched).retain(|i| *i != tree.id.0);
        return;
    };
    // the integration branches are watched by their refs: a merge made in a worktree the hub does not watch lands too
    {
        use stjorn::host::Host as _;
        for b in f.settings().values_for(None).work_integration_branches {
            project.watch_ref(&b);
        }
    }
    // The watcher's own events are the wake: one thread owns the blocking read of the tap and hands each event on.
    // Held events are released when the hold ends ([`Hub::idle`]: a session detached), never by looking again.
    let tap = project.tap();
    let (tx, mut events) = tokio::sync::mpsc::unbounded_channel();
    if let Err(e) = saman::spawn_thread("history:tap", move || {
        while let Ok(ev) = tap.recv() {
            if tx.send(ev).is_err() {
                return;
            }
        }
    }) {
        tracing::warn!("history: {} runs unwatched: {e}", tree.root.display());
        lock(watched).retain(|i| *i != tree.id.0);
        return;
    }
    let weak = Arc::downgrade(&hub);
    drop(hub);
    crate::clock::spawn("history:watch", async move {
        loop {
            let Some(idle) = weak.upgrade() else { return };
            let mut batch = Vec::new();
            // an event or the end of a hold wakes the pump; what else arrived by then is fed with it
            tokio::select! {
                first = events.recv() => match first {
                    Some(e) => batch.push(e),
                    None => return,
                },
                () = idle.idle.notified() => {}
            }
            while let Ok(e) = events.try_recv() {
                batch.push(e);
            }
            drop(idle);
            let Some(hub) = weak.upgrade() else { return };
            let (t, k) = (tree.clone(), key.clone());
            let now = crate::clock::wall_secs();
            annall::done(
                crate::clock::blocking(move || {
                    watch::pump(&hub, &t, &k, batch, now);
                })
                .await,
                "crate::clock::blocking",
            );
        }
    });
}

/// `history/batch`.
pub async fn batch(f: &Front, _: &Caller, p: w::BatchParams) -> Result<w::BatchResult, Error> {
    let hub = f.core.history.of_buffer(&p.buffer_id)?;
    let changes: Vec<BatchChange> = p
        .changes
        .into_iter()
        .map(|c| BatchChange {
            start: usize::try_from(c.start).unwrap_or(usize::MAX),
            old_len: usize::try_from(c.old_len).unwrap_or(usize::MAX),
            inserted: c.inserted,
            origin: c.origin.unwrap_or_else(|| "user".into()),
        })
        .collect();
    // an agent's change (a paired chat's write the editor applied) shows at once; the user's after the quiet
    let by_agent = changes.iter().any(|c| c.origin.starts_with("agent:"));
    let (id, hash, version) = (p.buffer_id, p.region_hash, p.version);
    let file = hub.buffer_file(&id);
    // the time is read here: a blocking thread does not carry the virtual clock
    let now = crate::clock::wall_secs();
    let reply =
        crate::clock::blocking(move || hub.batch(&id, &changes, hash.as_deref(), version, now))
            .await
            .map_err(|e| internal(e.to_string()))?
            .map_err(failed)?;
    if by_agent && let Some(file) = file {
        let file = crate::work::presence::true_name(&file.to_string_lossy());
        f.core.buffers.changed(&[file]);
    }
    Ok(match reply {
        BatchReply::Ok => w::BatchResult {
            ok: Some(true),
            resync: None,
        },
        BatchReply::Resync => w::BatchResult {
            ok: None,
            resync: Some(true),
        },
    })
}

/// `history/resync`.
pub async fn resync(f: &Front, _: &Caller, p: w::ResyncParams) -> Result<w::Done, Error> {
    let hub = f.core.history.of_buffer(&p.buffer_id)?;
    let now = crate::clock::wall_secs();
    crate::clock::blocking(move || hub.resync(&p.buffer_id, &p.text, p.version, now))
        .await
        .map_err(|e| internal(e.to_string()))?
        .map_err(failed)?;
    Ok(w::Done { ok: true })
}

/// `history/unregister`.
pub async fn unregister(f: &Front, _: &Caller, p: w::UnregisterParams) -> Result<w::Done, Error> {
    if let Some(hub) = lock(&f.core.history.buffers).remove(&p.buffer_id) {
        hub.unregister(&p.buffer_id);
    }
    Ok(w::Done { ok: true })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pure (D, a temporary repository): a linked worktree names its project's common folder as the main worktree
    /// does, so both are one project's history.
    #[test]
    fn a_linked_worktree_is_its_projects_history() {
        let d = tempfile::tempdir().unwrap();
        // git records the real path (`/private/var` on macOS), so the fixture lives there too
        let root = std::fs::canonicalize(d.path()).unwrap();
        let (main, linked) = (root.join("main"), root.join("main/.claude/wt"));
        std::fs::create_dir_all(&main).unwrap();
        let git = |args: &[&str]| {
            let ok = crate::proc::Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(args)
                .current_dir(&main)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .status()
                .unwrap()
                .success();
            assert!(ok, "git {args:?}");
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["commit", "-q", "--allow-empty", "-m", "base"]);
        git(&[
            "worktree",
            "add",
            "-q",
            "-b",
            "wt",
            linked.to_str().unwrap(),
        ]);
        let (_, a) = git_dirs(&main).unwrap();
        let (gd, b) = git_dirs(&linked).unwrap();
        assert_ne!(gd, b, "a linked worktree's own folder");
        assert_eq!(key_of(&a), key_of(&b), "{a:?} {b:?}");
    }

    /// [C] handshake (a temp state folder, the SQLite class held): opening a history that is not open yet waits for a
    /// SQLite thread as a task, so the pool's only worker runs another task meanwhile; the second ask finds it open.
    #[test]
    fn a_history_open_runs_in_the_sqlite_class() {
        use saman::blocking::SQLITE;
        use std::time::Duration;
        let state = tempfile::tempdir().unwrap();
        let dir = state.path().join("history");
        let hubs = Arc::new(Hubs::default());
        let rt = saman::Executor::new(1).unwrap();
        let held = raun::hold(&rt.handle(), &SQLITE);
        let opening = {
            let (hubs, dir) = (hubs.clone(), dir.clone());
            rt.spawn("test:history-open", async move {
                hubs.hub_for_async(&dir, "abc").await.map(|_| ())
            })
        };
        assert!(
            raun::wait_for(Duration::from_secs(10), || SQLITE.now().waiting >= 1),
            "the open waits for a SQLite thread: {:?}",
            SQLITE.now()
        );
        let probe = rt.spawn("test:probe", async { 1 });
        assert!(
            raun::wait_for(Duration::from_secs(10), || probe.is_finished()),
            "another task ran on the pool's only worker"
        );
        assert!(!opening.is_finished(), "the open went on without the class");
        held.release();
        rt.block_on(opening).unwrap().unwrap();
        assert_eq!(lock(&hubs.open).len(), 1);
        rt.block_on(hubs.hub_for_async(&dir, "abc")).unwrap();
        assert_eq!(lock(&hubs.open).len(), 1, "the second ask found it open");
    }
}
