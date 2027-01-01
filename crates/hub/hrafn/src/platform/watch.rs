//! The file watcher behind a trait: what marks tier 1's dirty set ([`crate::state`]), and what the edit history reads.
//!
//! One watcher instance serves a project and all its trees (the main checkout and its worktrees). Events carry the
//! key of the tree they belong to ([`Router`] decides: the longest registered root wins, so a nested worktree's file
//! goes to the worktree, never to main). Both backends take their events from the process's one OS watch
//! (`eitri::watch`, the watch standard): on Linux and Android a mask of our own (`InotifyWatch`: no open, no modify), one
//! non-recursive watch per directory git does not ignore (the [`Walker`]); on macOS FSEvents (`NotifyWatch`, recursive on
//! each tree's root). The quiet period and the wait for the lock are the due query's (`state::due`), not the watcher's.

use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};

/// The key of the project's main checkout among the trees of its watcher.
pub const MAIN_TREE: &str = "main";

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum WatchEvent {
    /// A file of tree TREE, relative to that tree's root.
    File { tree: String, rel: String },
    /// The folder REL of tree TREE went away with all that was in it. A folder that moved is told of by this alone: the
    /// kernel names none of its files, and only the index knows which there were.
    FolderGone { tree: String, rel: String },
    /// `HEAD`, the index or a ref of tree TREE changed.
    Git { tree: String },
    /// Git's own rules that say which files of tree TREE count moved: the repository's `config` or `info/exclude` (each
    /// tree's), or the tree's own `config.worktree`. The rules that are files of a tree (`.gitignore`) come as its files.
    Rules { tree: String },
    /// `index.lock` of tree TREE is there (true) or gone (false).
    Lock { tree: String, held: bool },
    /// The kernel queue overflowed (or the backend lost events): every tree of the instance is stale.
    Overflow,
    /// The branch BRANCH, one the watcher was asked to watch itself ([`Watch::watch_ref`]), moved: whatever tree is
    /// on it, or none (a merge made in a worktree the hub does not watch).
    Ref { branch: String },
    /// The watcher lost the tree TREE's watches (a directory it could not watch, the budget): its events are no longer
    /// all seen, and the tree runs unwatched. The tree is not served until it joins again ([`Watch::add_tree`]).
    Lost { tree: String, why: String },
    /// The cookie ID that [`Watch::cookie`] wrote for the tree TREE came back through the watch: every event of that tree
    /// that happened before the cookie was written has been sent before this one.
    Cookie { tree: String, id: u64 },
}

/// A tree the watcher serves. The tree list is an input: the hub passes it in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TreeSpec {
    pub key: String,
    pub root: PathBuf,
    /// The tree's own gitdir: `<common>/worktrees/<n>` for a linked tree, the common dir for the main checkout.
    pub gitdir: PathBuf,
}

impl TreeSpec {
    /// The main checkout at ROOT (its gitdir is `ROOT/.git`).
    pub fn main(root: &Path) -> TreeSpec {
        TreeSpec {
            key: MAIN_TREE.into(),
            root: root.to_path_buf(),
            gitdir: root.join(".git"),
        }
    }
}

/// Why a watch could not be added.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AddError {
    /// The user's inotify watch budget (`max_user_watches`) is spent: `ENOSPC`.
    NoSpace(String),
    /// The directory is gone already (made and removed before its watch was added): nothing to watch, nothing lost.
    Gone(String),
    Other(String),
}

impl std::fmt::Display for AddError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AddError::Gone(d) => write!(f, "the directory is gone: {d}"),
            AddError::NoSpace(d) => write!(
                f,
                "the inotify watch limit is spent (ENOSPC; raise fs.inotify.max_user_watches): {d}"
            ),
            AddError::Other(d) => f.write_str(d),
        }
    }
}

/// What the watcher knows about itself, for the doctor.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct WatchState {
    /// Directories under watch now.
    pub watched: usize,
    /// Why the main checkout is not watched (none: it is).
    pub error: Option<String>,
    /// Trees that run unwatched, with the reason (a spent watch budget, per tree).
    pub unwatched: Vec<(String, String)>,
}

pub trait Watch: Send + Sync {
    /// The events, from the first call on. A second call gets a receiver that never yields.
    fn events(&self) -> Receiver<WatchEvent>;
    /// The state the doctor reads; it changes as trees fail to be watched.
    fn shared_state(&self) -> Arc<Mutex<WatchState>> {
        Arc::default()
    }
    /// Serve one more tree on this same instance (blocking: it walks directories and runs git).
    fn add_tree(&self, _b: &saman::Blocking, _spec: TreeSpec) -> Result<(), AddError> {
        Ok(())
    }
    /// Stop serving a tree.
    fn remove_tree(&self, _key: &str) {}
    /// Watch the branch BRANCH's ref itself: each move of it is a [`WatchEvent::Ref`].
    fn watch_ref(&self, _b: &saman::Blocking, _branch: &str) {}
    /// Asks for a proof that every event of tree KEY up to now has been sent (Watchman's cookie: a file made in the tree's
    /// gitdir, whose own event comes back after every earlier one). The id comes back as [`WatchEvent::Cookie`]. None:
    /// the watcher cannot give the proof now (the tree is not served, or the backend has no such file), and the reader
    /// must check the tree itself.
    fn cookie(&self, _b: &saman::Blocking, _key: &str) -> Option<u64> {
        None
    }
    /// The reader waits no longer for the cookie ID of tree KEY: its file goes, so none is left in the tree's gitdir. Its
    /// event still comes back as [`WatchEvent::Cookie`] when it was only late.
    fn forget_cookie(&self, _b: &saman::Blocking, _key: &str, _id: u64) {}
    /// The watcher ends: its watches are gone, no event is taken after this returns, and the stream of [`Watch::events`]
    /// ends (its sender is dropped), so a reader that blocks on it wakes with no clock. The holder calls it once, at the
    /// project's close.
    fn end(&self) {}
}

/// The project's one watcher: the instance is made on the first tree and every later tree joins it.
pub struct ProjectWatch {
    make: Box<dyn Fn() -> std::io::Result<Arc<dyn Watch>> + Send + Sync>,
    inst: Mutex<Option<Arc<dyn Watch>>>,
}

impl ProjectWatch {
    pub fn new(
        make: impl Fn() -> std::io::Result<Arc<dyn Watch>> + Send + Sync + 'static,
    ) -> ProjectWatch {
        ProjectWatch {
            make: Box::new(make),
            inst: Mutex::new(None),
        }
    }

    fn instance(&self) -> std::io::Result<Arc<dyn Watch>> {
        let mut g = saman::lock(&self.inst);
        if let Some(i) = g.as_ref() {
            return Ok(i.clone());
        }
        let i = (self.make)()?;
        *g = Some(i.clone());
        Ok(i)
    }

    /// Whether the one instance exists (it could be started).
    pub fn is_up(&self) -> bool {
        saman::lock(&self.inst).is_some()
    }

    pub fn add_tree(&self, b: &saman::Blocking, spec: TreeSpec) -> Result<(), AddError> {
        self.instance()
            .map_err(|e| AddError::Other(format!("the watcher could not start: {e}")))?
            .add_tree(b, spec)
    }

    /// Watch the branch BRANCH's ref itself ([`Watch::watch_ref`]).
    pub fn watch_ref(&self, b: &saman::Blocking, branch: &str) {
        if let Ok(i) = self.instance() {
            i.watch_ref(b, branch);
        }
    }

    pub fn remove_tree(&self, key: &str) {
        if let Ok(i) = self.instance() {
            i.remove_tree(key);
        }
    }

    /// The cookie of tree KEY ([`Watch::cookie`]); none while the watcher is not up.
    pub fn cookie(&self, b: &saman::Blocking, key: &str) -> Option<u64> {
        let instance = saman::lock(&self.inst).clone()?;
        instance.cookie(b, key)
    }
}

impl Watch for ProjectWatch {
    fn cookie(&self, b: &saman::Blocking, key: &str) -> Option<u64> {
        ProjectWatch::cookie(self, b, key)
    }
    fn forget_cookie(&self, b: &saman::Blocking, key: &str, id: u64) {
        let instance = saman::lock(&self.inst).clone();
        if let Some(i) = instance {
            i.forget_cookie(b, key, id);
        }
    }
    fn events(&self) -> Receiver<WatchEvent> {
        match self.instance() {
            Ok(i) => i.events(),
            Err(_) => std::sync::mpsc::channel().1,
        }
    }
    fn shared_state(&self) -> Arc<Mutex<WatchState>> {
        match self.instance() {
            Ok(i) => i.shared_state(),
            Err(_) => Arc::default(),
        }
    }
    fn add_tree(&self, b: &saman::Blocking, spec: TreeSpec) -> Result<(), AddError> {
        ProjectWatch::add_tree(self, b, spec)
    }
    fn remove_tree(&self, key: &str) {
        ProjectWatch::remove_tree(self, key);
    }
    fn watch_ref(&self, b: &saman::Blocking, branch: &str) {
        ProjectWatch::watch_ref(self, b, branch);
    }
    fn end(&self) {
        let instance = saman::lock(&self.inst).clone();
        if let Some(i) = instance {
            i.end();
        }
    }
}

/// Tags a changed path with its tree and decides which trees a git change concerns.
#[derive(Clone)]
pub struct Router {
    /// The common gitdir (the main checkout's `.git`): refs and `worktrees/` live here.
    common: PathBuf,
    /// Each tree and the HEAD commit this router last saw for it.
    trees: Vec<(TreeSpec, Option<String>)>,
    /// The branches watched by their ref ([`Router::watch_ref`]) and the commit last seen for each.
    refs: Vec<(String, Option<String>)>,
}

/// The commit the ref REF (`refs/heads/X`) of COMMON points at, loose or packed.
fn ref_commit(b: &saman::Blocking, common: &Path, r: &str) -> Option<String> {
    if let Ok(s) = eitri::read_string(b, &common.join(r), crate::proc::TEXT_CAP) {
        return Some(s.trim().to_string());
    }
    let packed =
        eitri::read_string(b, &common.join("packed-refs"), crate::proc::PACKED_REFS_CAP).ok()?;
    packed.lines().find_map(|l| {
        let (sha, name) = l.split_once(' ')?;
        (name == r).then(|| sha.to_string())
    })
}

/// The branch HEAD of GITDIR names (`refs/heads/X` gives `X`); none when detached.
fn head_branch(b: &saman::Blocking, gitdir: &Path) -> Option<String> {
    let h = eitri::read_string(b, &gitdir.join("HEAD"), crate::proc::TEXT_CAP).ok()?;
    h.trim()
        .strip_prefix("ref: refs/heads/")
        .map(str::to_string)
}

/// The commit HEAD of GITDIR points at (refs come from COMMON, loose or packed).
pub(crate) fn head_commit(b: &saman::Blocking, common: &Path, gitdir: &Path) -> Option<String> {
    let h = eitri::read_string(b, &gitdir.join("HEAD"), crate::proc::TEXT_CAP).ok()?;
    let h = h.trim();
    let Some(r) = h.strip_prefix("ref: ") else {
        return Some(h.to_string());
    };
    ref_commit(b, common, r)
}

impl Router {
    pub fn new(common: &Path) -> Router {
        Router {
            common: common.to_path_buf(),
            trees: Vec::new(),
            refs: Vec::new(),
        }
    }

    /// Watch BRANCH by its ref: each move of it is a [`WatchEvent::Ref`], whichever tree is on it (or none).
    pub fn watch_ref(&mut self, b2: &saman::Blocking, branch: &str) {
        self.refs.retain(|(b, _)| b != branch);
        let seen = ref_commit(b2, &self.common, &format!("refs/heads/{branch}"));
        self.refs.push((branch.to_owned(), seen));
    }

    pub fn add(&mut self, b: &saman::Blocking, spec: TreeSpec) {
        self.remove(&spec.key);
        let head = head_commit(b, &self.common, &spec.gitdir);
        self.trees.push((spec, head));
    }

    pub fn remove(&mut self, key: &str) {
        self.trees.retain(|(t, _)| t.key != key);
    }

    /// The events for a change at PATH (absolute).
    pub fn route(&mut self, b: &saman::Blocking, path: &Path) -> Vec<WatchEvent> {
        if let Ok(rel) = path.strip_prefix(&self.common) {
            return self.route_git(b, path, rel);
        }
        let file = |(tree, rel)| WatchEvent::File { tree, rel };
        self.place(path).map(file).into_iter().collect()
    }

    /// The event for the folder DIR (absolute) that went away; none for a folder of no tree.
    #[cfg(all(feature = "host", any(target_os = "linux", target_os = "android")))]
    fn folder_gone(&self, dir: &Path) -> Option<WatchEvent> {
        if dir.starts_with(&self.common) {
            return None;
        }
        let (tree, rel) = self.place(dir)?;
        Some(WatchEvent::FolderGone { tree, rel })
    }

    /// The tree that PATH (absolute) is in, and PATH under its root.
    fn place(&self, path: &Path) -> Option<(String, String)> {
        let (t, _) = self
            .trees
            .iter()
            .filter(|(t, _)| path.starts_with(&t.root))
            .max_by_key(|(t, _)| t.root.components().count())?;
        let rel = path.strip_prefix(&t.root).ok()?.to_str()?;
        // a gitdir inside the tree (the main checkout's `.git`) is the git router's, not a file of the tree
        if rel.is_empty() || rel == ".git" || rel.starts_with(".git/") {
            return None;
        }
        Some((t.key.clone(), rel.to_string()))
    }

    fn route_git(&mut self, b: &saman::Blocking, path: &Path, rel: &Path) -> Vec<WatchEvent> {
        let comps: Vec<&str> = rel
            .components()
            .filter_map(|c| c.as_os_str().to_str())
            .collect();
        match comps.as_slice() {
            ["worktrees", n, rest @ ..] => {
                let gitdir = self.common.join("worktrees").join(n);
                let Some(key) = self.key_of_gitdir(&gitdir) else {
                    return Vec::new();
                };
                self.own_file(b, &key, rest.first().copied(), path)
            }
            [one] if matches!(*one, "HEAD" | "index" | "index.lock") => {
                let common = self.common.clone();
                match self.key_of_gitdir(&common) {
                    Some(k) => self.own_file(b, &k, Some(one), path),
                    None => Vec::new(),
                }
            }
            // the main checkout's own part of the config is in the common dir
            ["config.worktree"] => {
                let common = self.common.clone();
                match self.key_of_gitdir(&common) {
                    Some(tree) => vec![WatchEvent::Rules { tree }],
                    None => Vec::new(),
                }
            }
            // the repository's rules are the rules of each tree
            ["config"] | ["info", "exclude" | "attributes"] => self
                .trees
                .iter()
                .map(|(t, _)| WatchEvent::Rules {
                    tree: t.key.clone(),
                })
                .collect(),
            ["packed-refs"] => self.ref_wake(b, None, true),
            ["refs", "heads", name @ ..] if !name.is_empty() => {
                let name = name.join("/");
                if name.ends_with(".lock") {
                    return Vec::new();
                }
                self.ref_wake(b, Some(&name), false)
            }
            ["refs", ..] => self.ref_wake(b, None, false),
            _ => Vec::new(),
        }
    }

    fn key_of_gitdir(&self, gitdir: &Path) -> Option<String> {
        self.trees
            .iter()
            .find(|(t, _)| t.gitdir == gitdir)
            .map(|(t, _)| t.key.clone())
    }

    /// `HEAD`, `index`, `index.lock` or `config.worktree` in the tree's own gitdir.
    fn own_file(
        &mut self,
        b: &saman::Blocking,
        key: &str,
        name: Option<&str>,
        path: &Path,
    ) -> Vec<WatchEvent> {
        match name {
            Some("index.lock") => vec![WatchEvent::Lock {
                tree: key.to_string(),
                held: eitri::fs::present(b, path),
            }],
            Some("HEAD") => {
                self.note_head(b, key);
                vec![WatchEvent::Git {
                    tree: key.to_string(),
                }]
            }
            Some("index") => vec![WatchEvent::Git {
                tree: key.to_string(),
            }],
            Some("config.worktree") => vec![WatchEvent::Rules {
                tree: key.to_string(),
            }],
            _ => Vec::new(),
        }
    }

    fn note_head(&mut self, b: &saman::Blocking, key: &str) {
        let common = self.common.clone();
        if let Some((t, seen)) = self.trees.iter_mut().find(|(t, _)| t.key == key) {
            *seen = head_commit(b, &common, &t.gitdir);
        }
    }

    /// A ref changed. BRANCH is the branch `refs/heads/<branch>` that moved (none: packed-refs, a tag or a remote
    /// ref); ALL reads every tree's HEAD, otherwise only the trees on that branch and the detached ones do. A tree is
    /// woken only when the commit its HEAD resolves to differs from the one last seen.
    fn ref_wake(
        &mut self,
        b2: &saman::Blocking,
        branch: Option<&str>,
        all: bool,
    ) -> Vec<WatchEvent> {
        let common = self.common.clone();
        let mut out = Vec::new();
        for (t, seen) in &mut self.trees {
            let on = head_branch(b2, &t.gitdir);
            let candidate = all || on.is_none() || (branch.is_some() && on.as_deref() == branch);
            if !candidate {
                continue;
            }
            let now = head_commit(b2, &common, &t.gitdir);
            if now != *seen {
                *seen = now;
                out.push(WatchEvent::Git {
                    tree: t.key.clone(),
                });
            }
        }
        // the branches watched by their ref: the one that moved, or each of them (packed-refs, any ref)
        for (b, seen) in &mut self.refs {
            if branch.is_some_and(|m| m != b.as_str()) {
                continue;
            }
            let now = ref_commit(b2, &common, &format!("refs/heads/{b}"));
            if now != *seen {
                *seen = now;
                out.push(WatchEvent::Ref { branch: b.clone() });
            }
        }
        out
    }
}

/// The HEAD and ref commits that FROM (a copy of LIVE that routed with no lock held) saw, for the trees and
/// branches LIVE still has.
#[cfg(feature = "host")]
fn seen_from(live: &mut Router, from: &Router) {
    for (t, seen) in &mut live.trees {
        if let Some((_, s)) = from.trees.iter().find(|(f, _)| f.key == t.key) {
            seen.clone_from(s);
        }
    }
    for (r, seen) in &mut live.refs {
        if let Some((_, s)) = from.refs.iter().find(|(f, _)| *f == *r) {
            seen.clone_from(s);
        }
    }
}

/// The router behind a short lock, for a backend whose steps run one at a time (each caller holds the step's
/// [`saman::Turn`]): the router is copied in a short lock, works with no lock held (it reads HEADs and refs), and what
/// it saw goes back in a second short lock. No guard is alive across a token call.
#[cfg(feature = "host")]
fn routed(live: &Mutex<Router>, b: &saman::Blocking, path: &Path) -> Vec<WatchEvent> {
    let mut router = saman::lock(live).clone();
    let events = router.route(b, path);
    seen_from(&mut saman::lock(live), &router);
    events
}

/// Tree SPEC joins the router LIVE, as in [`routed`].
#[cfg(feature = "host")]
fn joined(live: &Mutex<Router>, b: &saman::Blocking, spec: TreeSpec) {
    let key = spec.key.clone();
    let mut router = saman::lock(live).clone();
    router.add(b, spec);
    let entry = router.trees.into_iter().find(|(t, _)| t.key == key);
    let mut live = saman::lock(live);
    live.remove(&key);
    live.trees.extend(entry);
}

/// BRANCH is watched by its ref in the router LIVE, as in [`routed`].
#[cfg(feature = "host")]
fn ref_watched(live: &Mutex<Router>, b: &saman::Blocking, branch: &str) {
    let mut router = saman::lock(live).clone();
    router.watch_ref(b, branch);
    let entry = router.refs.into_iter().find(|(r, _)| r == branch);
    let mut live = saman::lock(live);
    live.refs.retain(|(r, _)| r != branch);
    live.refs.extend(entry);
}

#[cfg(feature = "host")]
pub use host::{Adder, Walker};
#[cfg(all(feature = "host", any(target_os = "linux", target_os = "android")))]
pub use inotify_backend::InotifyWatch as HostWatch;
#[cfg(all(feature = "host", target_os = "macos"))]
pub use macos::NotifyWatch as HostWatch;

/// Which directories get a watch: pure, over an [`Adder`] so a test can stand in for inotify (and its limit).
#[cfg(feature = "host")]
mod host {
    use super::AddError;
    use std::collections::HashSet;
    use std::path::{Path, PathBuf};

    /// One watch per directory, no recursion: the backend a [`Walker`] drives.
    pub trait Adder {
        fn add(&mut self, dir: &Path) -> Result<(), AddError>;
        fn remove(&mut self, dir: &Path);
    }

    /// Whether git ignores a directory that appeared (by path), run on the watcher's thread with its token.
    pub type IgnoredCheck = Box<dyn Fn(&saman::Blocking, &Path) -> bool + Send>;

    /// The directories to watch under a root and its gitdir: every directory git does not ignore, and of the gitdir
    /// only itself (`HEAD`, `index`, `index.lock`, `packed-refs`, `config`), `info/` (`exclude`) and the `refs/` tree,
    /// never `objects/`.
    pub struct Walker<A: Adder> {
        adder: A,
        root: PathBuf,
        gitdir: PathBuf,
        /// Directories git ignores (absolute), from one `ls-files --others --ignored --directory`.
        ignored: HashSet<PathBuf>,
        /// Whether git ignores a directory that appeared since (checked by path, with the watcher thread's token).
        check: IgnoredCheck,
        watched: HashSet<PathBuf>,
        /// The repository's common git dir when it is not the gitdir (a linked worktree's): its own narrow part
        /// (`packed-refs`, `config`), its `info/` and its `refs/` tree are watched too, so a branch that moves in another
        /// tree is seen, and a change of the rules that hold for every tree.
        common: Option<PathBuf>,
    }

    impl<A: Adder> Walker<A> {
        /// IGNORED are the root-relative directories git ignores (with or without a trailing `/`).
        pub fn new(
            adder: A,
            root: &Path,
            gitdir: &Path,
            ignored: &[String],
            check: IgnoredCheck,
        ) -> Walker<A> {
            Walker {
                adder,
                root: root.to_path_buf(),
                gitdir: gitdir.to_path_buf(),
                ignored: ignored
                    .iter()
                    .map(|d| root.join(d.trim_end_matches('/')))
                    .collect(),
                check,
                watched: HashSet::new(),
                common: None,
            }
        }

        /// The repository's common git dir COMMON (a linked worktree's gitdir is `COMMON/worktrees/NAME`); the same
        /// as the gitdir changes nothing.
        pub fn with_common(mut self, common: &Path) -> Walker<A> {
            if common != self.gitdir {
                self.common = Some(common.to_path_buf());
            }
            self
        }

        /// Whether DIR is the common git dir, its `info/` or under its `refs/` (watched for this tree when it is linked).
        pub fn wants(&self, dir: &Path) -> bool {
            self.common.as_ref().is_some_and(|c| {
                dir == c || dir == c.join("info") || dir.starts_with(c.join("refs"))
            })
        }

        /// Whether DIR is the `info/` of the gitdir or of the common git dir.
        fn is_info(&self, dir: &Path) -> bool {
            [Some(&self.gitdir), self.common.as_ref()]
                .into_iter()
                .flatten()
                .any(|g| dir == g.join("info"))
        }

        /// Whether DIR is in a `refs/` tree this walker watches (its gitdir's, or the common git dir's).
        fn in_refs(&self, dir: &Path) -> bool {
            dir.starts_with(self.gitdir.join("refs"))
                || self
                    .common
                    .as_ref()
                    .is_some_and(|c| dir.starts_with(c.join("refs")))
        }

        pub fn watched(&self) -> usize {
            self.watched.len()
        }

        pub fn is_watched(&self, dir: &Path) -> bool {
            self.watched.contains(dir)
        }

        /// Watch the root's tree and the gitdir's narrow part, and for a linked tree the common git dir's. A second call
        /// adds the directories that came since the first one.
        pub fn seed(&mut self, b: &saman::Blocking) -> Result<(), AddError> {
            let root = self.root.clone();
            self.tree(b, &root, &mut Vec::new())?;
            let dirs = [Some(self.gitdir.clone()), self.common.clone()];
            for g in dirs
                .into_iter()
                .flatten()
                .filter(|g| eitri::fs::is_dir(b, g))
            {
                self.watch(&g)?;
                let info = g.join("info");
                if eitri::fs::is_dir(b, &info) {
                    self.watch_info(b, &info)?;
                }
                let refs = g.join("refs");
                if eitri::fs::is_dir(b, &refs) {
                    self.tree(b, &refs, &mut Vec::new())?;
                }
            }
            Ok(())
        }

        /// A directory appeared at DIR (created or moved in): watch it and what is under it unless git ignores it.
        /// Returns the files already inside (they were written before the watch existed).
        pub fn created(
            &mut self,
            b: &saman::Blocking,
            dir: &Path,
        ) -> Result<Vec<PathBuf>, AddError> {
            let mut files = Vec::new();
            if self.watched.contains(dir) {
                return Ok(files);
            }
            if dir.starts_with(&self.gitdir) || self.wants(dir) {
                if self.in_refs(dir) {
                    self.tree(b, dir, &mut files)?;
                } else if self.is_info(dir) {
                    files = self.watch_info(b, dir)?;
                }
            } else if dir.starts_with(&self.root) && !self.skip(dir) && !(self.check)(b, dir) {
                self.tree(b, dir, &mut files)?;
            }
            Ok(files)
        }

        /// The `info/` INFO alone, with no directory below it. The rules' files that are in it already.
        fn watch_info(
            &mut self,
            b: &saman::Blocking,
            info: &Path,
        ) -> Result<Vec<PathBuf>, AddError> {
            match self.watch(info) {
                // made and removed before its watch: nothing to watch, nothing lost
                Err(AddError::Gone(_)) => return Ok(Vec::new()),
                r => r?,
            }
            Ok(["exclude", "attributes"]
                .into_iter()
                .map(|f| info.join(f))
                .filter(|f| eitri::fs::present(b, f))
                .collect())
        }

        /// DIR (and what was under it) is gone: the kernel dropped its watches, so a directory of that name made
        /// later gets new ones.
        pub fn gone(&mut self, dir: &Path) {
            let gone: Vec<PathBuf> = self
                .watched
                .iter()
                .filter(|d| d.starts_with(dir))
                .cloned()
                .collect();
            for d in gone {
                self.watched.remove(&d);
                self.adder.remove(&d);
            }
        }

        /// Drop every watch (the project runs unwatched).
        pub fn clear(&mut self) {
            for d in std::mem::take(&mut self.watched) {
                self.adder.remove(&d);
            }
        }

        fn skip(&self, dir: &Path) -> bool {
            dir == self.gitdir
                || self.ignored.contains(dir)
                || dir.file_name().is_some_and(|n| n == ".git")
        }

        fn watch(&mut self, dir: &Path) -> Result<(), AddError> {
            if self.watched.contains(dir) {
                return Ok(());
            }
            self.adder.add(dir)?;
            self.watched.insert(dir.to_path_buf());
            Ok(())
        }

        /// DIR and every directory below it that is not skipped; the files met go to FILES.
        fn tree(
            &mut self,
            b: &saman::Blocking,
            dir: &Path,
            files: &mut Vec<PathBuf>,
        ) -> Result<(), AddError> {
            let in_refs = self.in_refs(dir);
            if !in_refs && self.skip(dir) {
                return Ok(());
            }
            match self.watch(dir) {
                // made and removed before its watch: nothing to watch, nothing lost
                Err(AddError::Gone(_)) => return Ok(()),
                r => r?,
            }
            let Ok(rd) = eitri::fs::read_dir(b, dir) else {
                return Ok(());
            };
            for e in rd.flatten() {
                match e.file_type() {
                    Ok(t) if t.is_dir() => self.tree(b, &e.path(), files)?,
                    Ok(t) if !in_refs && !t.is_dir() => files.push(e.path()),
                    _ => {}
                }
            }
            Ok(())
        }
    }

    /// A failed seed or add drops every watch of the walker: a partial watch would be a lie. Returns why, if it failed.
    #[cfg(any(target_os = "linux", target_os = "android", test))]
    pub(super) fn settle<A: Adder>(w: &mut Walker<A>, r: Result<(), AddError>) -> Option<String> {
        r.err().map(|e| {
            w.clear();
            e.to_string()
        })
    }

    /// Git's view of the ignored directories under ROOT (root-relative, no trailing `/`).
    #[cfg(any(target_os = "linux", target_os = "android", target_os = "macos"))]
    pub(super) fn ignored_dirs(b: &saman::Blocking, root: &Path) -> Vec<String> {
        crate::files::ignored_dirs(b, root)
            .map(|v| {
                v.into_iter()
                    .map(|d| d.trim_end_matches('/').to_string())
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// The inotify backend (Linux, Android): one instance, one non-recursive watch per directory, a mask of our own.
#[cfg(all(feature = "host", any(target_os = "linux", target_os = "android")))]
mod inotify_backend {
    use super::host::{Adder, Walker, ignored_dirs, settle};
    use super::{AddError, Router, TreeSpec, Watch, WatchEvent, WatchState};
    use eitri::watch::{Event, Handler, Kinds, Limit, Spec, Watch as OsWatch, limit, watch_shared};
    use std::collections::{HashMap, HashSet};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{Receiver, Sender, channel};
    use std::sync::{Arc, Mutex};

    /// A saved file, a file or directory that appeared, went or moved, a watched directory that went. No open (every read
    /// would fill the queue) and no modify (a save is reported once, at its close).
    const MASK: Kinds = Kinds::CLOSE_WRITE
        .union(Kinds::CREATE)
        .union(Kinds::REMOVE)
        .union(Kinds::MOVED_OUT)
        .union(Kinds::MOVED_IN)
        .union(Kinds::REMOVE_SELF);

    /// `ENOSPC` (the user's watch budget) and `ENOENT` (the directory is gone) are their own errors; everything else is
    /// the message. For a test's door that fails an add with an error number; the owner's own error is [`map_watch_error`].
    #[cfg(test)]
    pub(super) fn map_add_error(e: &std::io::Error, dir: &Path) -> AddError {
        match e.raw_os_error() {
            Some(libc::ENOSPC) => AddError::NoSpace(format!("{}: {e}", dir.display())),
            Some(libc::ENOENT) => AddError::Gone(format!("{}: {e}", dir.display())),
            _ => AddError::Other(format!("{}: {e}", dir.display())),
        }
    }

    /// [`map_add_error`] for the error of `eitri::watch`: its limit is typed, a folder that is gone is `NotFound`.
    fn map_watch_error(e: &villa::Error, dir: &Path) -> AddError {
        let what = format!("{}: {}", dir.display(), e.message());
        match limit(e) {
            Some(Limit::Watches) => AddError::NoSpace(what),
            _ if e.kind() == villa::Kind::NotFound => AddError::Gone(what),
            _ => AddError::Other(what),
        }
    }

    /// The name of a cookie file in a tree's gitdir, then the cookie's id.
    const COOKIE: &str = "hrafn.cookie.";

    /// What one event of the owner means, before it is routed.
    #[derive(Debug, PartialEq, Eq)]
    pub(super) enum Raw {
        Overflow,
        /// A watched directory itself was deleted or moved.
        SelfGone(PathBuf),
        DirCreated(PathBuf),
        DirGone(PathBuf),
        /// A file changed, appeared or went.
        Changed(PathBuf),
    }

    /// What EV means: the path of an entry event is the entry, of an event about the watched directory itself that
    /// directory.
    pub(super) fn classify(ev: &Event) -> Option<Raw> {
        if ev.kinds.intersects(Kinds::OVERFLOW) {
            return Some(Raw::Overflow);
        }
        if ev.kinds.intersects(Kinds::REMOVE_SELF) {
            return Some(Raw::SelfGone(ev.path.clone()));
        }
        let path = ev.path.clone();
        let came = ev.kinds.intersects(Kinds::CREATE | Kinds::MOVED_IN);
        let went = ev.kinds.intersects(Kinds::REMOVE | Kinds::MOVED_OUT);
        Some(match (ev.is_dir, came, went) {
            (true, true, _) => Raw::DirCreated(path),
            (true, _, true) => Raw::DirGone(path),
            (true, _, _) => return None,
            _ => Raw::Changed(path),
        })
    }

    /// What the owner's thread does with an event of a watched directory: it takes the step's turn, which blocks, so it
    /// runs on a token of its own.
    fn on_event(s: &Shared, ev: &Event) {
        if s.stopped.load(Ordering::Acquire) {
            return;
        }
        if let Some(raw) = classify(ev)
            && let Err(e) = saman::entry(|b| handle(b, s, raw))
        {
            tracing::warn!("the project's watch could not take an event: {e}");
        }
    }

    struct Shared {
        /// The function of every watch of this project (one, so a loss of events is told to it once).
        handler: Handler,
        /// Set by [`Watch::end`]: no event is taken after it.
        stopped: AtomicBool,
        /// Each watched directory: its watch (a subscriber of the process's one inotify instance, `eitri::watch`) and the
        /// trees that hold it (one watch per directory, however many trees want it; it goes when the last of them lets go).
        by_path: Mutex<HashMap<PathBuf, (OsWatch, HashSet<String>)>>,
        trees: Mutex<Vec<Tree>>,
        router: Mutex<Router>,
        /// One turn for each step that reads a directory or routes (a created directory, a changed file, a tree's
        /// router entry, a watched ref): one Serial and not one per walker, because the router's HEAD and ref state is
        /// shared by all trees; in the turn the walker is out of `trees` and the router is a copy, so no lock spans a read.
        step: saman::Serial,
        state: Arc<Mutex<WatchState>>,
        /// The stream's sender; [`Watch::end`] drops it, so the stream's reader wakes on the disconnect.
        tx: Mutex<Option<Sender<WatchEvent>>>,
        /// The ids of the cookies written whose events have not come back: (tree, id).
        cookies: Mutex<HashSet<(String, u64)>>,
        /// The next cookie's id.
        next_cookie: std::sync::atomic::AtomicU64,
        /// The next walker's id: each walker holds its watches under its own name, so a tree that joins again while
        /// its old walker is out for a step keeps the watches the old one drops.
        next_walker: std::sync::atomic::AtomicU64,
        /// A test's door onto a failing `inotify_add_watch`: the error number every add fails with.
        #[cfg(test)]
        refuse: Mutex<Option<i32>>,
        /// A test's door into a created directory's step: run with the token when the directory DIR is about to be
        /// read, with its tree's walker out of `trees`.
        #[cfg(test)]
        gate: Mutex<Option<Gate>>,
        /// A test's door into a join: run after the first look at the tree's directories, before the tree takes events.
        #[cfg(test)]
        joins: Mutex<Option<Joins>>,
    }

    #[cfg(test)]
    type Gate = (PathBuf, Box<dyn FnOnce(&saman::Blocking) + Send>);
    #[cfg(test)]
    type Joins = Box<dyn FnOnce(&saman::Blocking, &InotifyWatch) + Send>;

    struct Tree {
        spec: TreeSpec,
        /// None while a created directory's step reads with it (in the step's turn, no lock held).
        walker: Option<Walker<Hook>>,
    }

    /// The walker's door onto the shared inotify instance: the walker's own name (its tree's key and its id).
    struct Hook(Arc<Shared>, String);

    impl Adder for Hook {
        fn add(&mut self, dir: &Path) -> Result<(), AddError> {
            let s = &self.0;
            let mut by_path = lock(&s.by_path);
            if let Some((_, users)) = by_path.get_mut(dir) {
                users.insert(self.1.clone());
                return Ok(());
            }
            #[cfg(test)]
            if let Some(code) = *lock(&s.refuse) {
                return Err(map_add_error(&std::io::Error::from_raw_os_error(code), dir));
            }
            let spec = Spec {
                path: dir.to_path_buf(),
                kinds: MASK,
                recursive: false,
            };
            let wd = watch_shared(spec, s.handler.clone()).map_err(|e| map_watch_error(&e, dir))?;
            by_path.insert(dir.to_path_buf(), (wd, HashSet::from([self.1.clone()])));
            Ok(())
        }

        fn remove(&mut self, dir: &Path) {
            let s = &self.0;
            let mut by_path = lock(&s.by_path);
            let Some((_, users)) = by_path.get_mut(dir) else {
                return;
            };
            users.remove(&self.1);
            if users.is_empty() {
                // the watch ends as it drops
                by_path.remove(dir);
            }
        }
    }

    fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
        saman::lock(m)
    }

    pub struct InotifyWatch {
        rx: Mutex<Option<Receiver<WatchEvent>>>,
        shared: Arc<Shared>,
    }

    impl InotifyWatch {
        /// The watch of the project whose common gitdir is COMMON (its directories are subscribers of the process's one
        /// inotify instance, `eitri::watch`); trees join with [`Watch::add_tree`].
        pub fn new(common: &Path) -> std::io::Result<InotifyWatch> {
            let (tx, rx) = channel();
            let shared = Arc::new_cyclic(|me: &std::sync::Weak<Shared>| Shared {
                handler: {
                    let me = me.clone();
                    Arc::new(move |ev: Event| {
                        if let Some(s) = me.upgrade() {
                            on_event(&s, &ev);
                        }
                    })
                },
                stopped: AtomicBool::new(false),
                by_path: Mutex::default(),
                trees: Mutex::default(),
                router: Mutex::new(Router::new(common)),
                step: saman::Serial::new(),
                state: Arc::default(),
                tx: Mutex::new(Some(tx)),
                cookies: Mutex::default(),
                next_cookie: 1.into(),
                next_walker: 1.into(),
                #[cfg(test)]
                refuse: Mutex::default(),
                #[cfg(test)]
                gate: Mutex::default(),
                #[cfg(test)]
                joins: Mutex::default(),
            });
            Ok(InotifyWatch {
                rx: Mutex::new(Some(rx)),
                shared,
            })
        }

        pub fn state(&self) -> WatchState {
            lock(&self.shared.state).clone()
        }

        /// No event is taken from the kernel after this: the watches end as they drop. The stream stays open (a test
        /// injects events into it); [`Watch::end`] closes it too.
        pub(super) fn quiet(&self) {
            self.shared.stopped.store(true, Ordering::Release);
            // the watches are dropped outside the lock that the owner's thread may take through a handler
            let held = std::mem::take(&mut *lock(&self.shared.by_path));
            drop(held);
        }

        /// A test's door: the kernel's event RAW handled as if the read loop had got it, and every later `inotify_add_watch`
        /// failing with the error number REFUSE (none: they work).
        #[cfg(test)]
        pub(super) fn inject(&self, b: &saman::Blocking, raw: Raw, refuse: Option<i32>) {
            *lock(&self.shared.refuse) = refuse;
            handle(b, &self.shared, raw);
        }

        /// A test's door: OPEN runs with the token when the created directory DIR is about to be read.
        #[cfg(test)]
        pub(super) fn gate(&self, dir: &Path, open: Box<dyn FnOnce(&saman::Blocking) + Send>) {
            *lock(&self.shared.gate) = Some((dir.to_path_buf(), open));
        }

        /// A test's door: OPEN runs in the next join, after the first look at the tree's directories.
        #[cfg(test)]
        pub(super) fn in_join(&self, open: Joins) {
            *lock(&self.shared.joins) = Some(open);
        }

        /// A test's door: whether the directory DIR has a watch.
        #[cfg(test)]
        pub(super) fn has(&self, dir: &Path) -> bool {
            lock(&self.shared.by_path).contains_key(dir)
        }

        /// A test's door: whether a step holds the turn now.
        #[cfg(test)]
        pub(super) fn stepping(&self) -> bool {
            self.shared.step.try_enter().is_none()
        }
    }

    impl Shared {
        /// Sends E to the stream; nothing after [`Watch::end`] dropped the sender.
        fn send(&self, e: WatchEvent) {
            if let Some(tx) = lock(&self.tx).as_ref() {
                saman::delivered(tx.send(e), "watch event");
            }
        }

        fn refresh_state(&self, trees: &[Tree]) {
            lock(&self.state).watched = trees
                .iter()
                .filter_map(|t| t.walker.as_ref())
                .map(Walker::watched)
                .sum();
        }

        /// The events for a change at PATH. The caller holds the step's TURN (see [`super::routed`]).
        fn route(
            &self,
            _turn: &saman::Turn<'_>,
            b: &saman::Blocking,
            path: &Path,
        ) -> Vec<WatchEvent> {
            super::routed(&self.router, b, path)
        }

        /// Tree SPEC joins the router. The caller holds the step's TURN.
        fn join_router(&self, _turn: &saman::Turn<'_>, b: &saman::Blocking, spec: TreeSpec) {
            super::joined(&self.router, b, spec);
        }

        /// BRANCH is watched by its ref. The caller holds the step's TURN.
        fn watch_ref(&self, _turn: &saman::Turn<'_>, b: &saman::Blocking, branch: &str) {
            super::ref_watched(&self.router, b, branch);
        }

        /// The walker of tree KEY, out of `trees` for a step (none: the tree left, or no walker is in).
        fn take_walker(&self, key: &str) -> Option<Walker<Hook>> {
            lock(&self.trees)
                .iter_mut()
                .find(|t| t.spec.key == key)?
                .walker
                .take()
        }

        /// WALKER back into tree KEY after its step. False when the tree left meanwhile: its watches go with it.
        fn put_back(&self, key: &str, mut walker: Walker<Hook>) -> bool {
            let mut trees = lock(&self.trees);
            if let Some(t) = trees
                .iter_mut()
                .find(|t| t.spec.key == key && t.walker.is_none())
            {
                t.walker = Some(walker);
                return true;
            }
            drop(trees);
            walker.clear();
            false
        }

        /// KEY could not be watched (ENOSPC or another error): its watches go, the others keep theirs.
        fn unwatch(&self, key: &str, why: String) {
            lock(&self.router).remove(key);
            let mut st = lock(&self.state);
            if key == super::MAIN_TREE {
                st.error = Some(why.clone());
            }
            st.unwatched.retain(|(k, _)| k != key);
            st.unwatched.push((key.to_string(), why));
        }

        /// KEY lost its watches while it was served (a created directory could not be watched): the tree leaves the router
        /// and the doctor's list, and the project is told in the same step, so that it never answers from a tree it
        /// believes watched.
        fn lose(&self, key: &str, why: String) {
            self.unwatch(key, why.clone());
            lock(&self.cookies).retain(|(k, _)| k != key);
            self.send(WatchEvent::Lost {
                tree: key.to_string(),
                why,
            });
        }

        /// The cookie file of tree KEY's event path PATH: its (tree, id) while the cookie is outstanding.
        fn cookie_of(&self, path: &Path) -> Option<(String, u64)> {
            let id: u64 = path
                .file_name()?
                .to_str()?
                .strip_prefix(COOKIE)?
                .parse()
                .ok()?;
            let gitdir = path.parent()?;
            let key = lock(&self.router)
                .trees
                .iter()
                .find(|(t, _)| t.gitdir == gitdir)?
                .0
                .key
                .clone();
            Some((key, id))
        }
    }

    impl Watch for InotifyWatch {
        /// Shared: it changes when a created directory finds the budget spent.
        fn shared_state(&self) -> Arc<Mutex<WatchState>> {
            self.shared.state.clone()
        }

        fn events(&self) -> Receiver<WatchEvent> {
            match lock(&self.rx).take() {
                Some(rx) => rx,
                None => channel().1,
            }
        }

        /// A tree that is served already joins again under its key: git's ignored directories are read again, and it keeps
        /// the watches that it has until the new ones run, so no event is lost between the two.
        fn add_tree(&self, b: &saman::Blocking, spec: TreeSpec) -> Result<(), AddError> {
            let ignored = ignored_dirs(b, &spec.root);
            let root = spec.root.clone();
            // runs on the watcher's thread, with its token
            let check = Box::new(move |b: &saman::Blocking, d: &Path| {
                d.strip_prefix(&root)
                    .ok()
                    .is_some_and(|rel| crate::files::is_ignored_dir(b, &root, rel))
            });
            let common = lock(&self.shared.router).common.clone();
            let id = self
                .shared
                .next_walker
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let mut walker = Walker::new(
                Hook(self.shared.clone(), format!("{}#{id}", spec.key)),
                &spec.root,
                &spec.gitdir,
                &ignored,
                check,
            )
            .with_common(&common);
            let first = walker.seed(b);
            #[cfg(test)]
            {
                let open = lock(&self.shared.joins).take();
                if let Some(open) = open {
                    open(b, self);
                }
            }
            // the router's entry and the tree join in one step: a route copies the router for its reads
            let turn = self.shared.step.enter(b);
            // a directory that came while the first look went on was told of before this tree could take the event: the
            // second look finds it, and an event from now on waits for the step
            let seeded = first.and_then(|()| walker.seed(b));
            let failed = settle(&mut walker, seeded.clone());
            if failed.is_none() {
                // the router reads HEAD with no lock held: no `trees` or `router` guard is alive here
                self.shared.join_router(&turn, b, spec.clone());
            }
            let mut trees = lock(&self.shared.trees);
            // the walker that the tree had: every walker is in, because this step has the turn
            if let Some(i) = trees.iter().position(|t| t.spec.key == spec.key)
                && let Some(mut old) = trees.remove(i).walker
            {
                old.clear();
            }
            if let Some(why) = failed {
                self.shared.unwatch(&spec.key, why);
            } else {
                lock(&self.shared.state)
                    .unwatched
                    .retain(|(k, _)| *k != spec.key);
                if spec.key == super::MAIN_TREE {
                    lock(&self.shared.state).error = None;
                }
                trees.push(Tree {
                    spec,
                    walker: Some(walker),
                });
            }
            self.shared.refresh_state(&trees);
            seeded
        }

        fn watch_ref(&self, b: &saman::Blocking, branch: &str) {
            // in the step: a route's copy of the router never writes back over the ref seen here
            let turn = self.shared.step.enter(b);
            self.shared.watch_ref(&turn, b, branch);
        }

        fn cookie(&self, b: &saman::Blocking, key: &str) -> Option<u64> {
            let gitdir = lock(&self.shared.router)
                .trees
                .iter()
                .find(|(t, _)| t.key == key)?
                .0
                .gitdir
                .clone();
            let id = self
                .shared
                .next_cookie
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            // outstanding before the file exists: its event can come back at once
            lock(&self.shared.cookies).insert((key.to_string(), id));
            if eitri::fs::write(b, gitdir.join(format!("{COOKIE}{id}")), "").is_err() {
                lock(&self.shared.cookies).remove(&(key.to_string(), id));
                return None;
            }
            Some(id)
        }

        fn forget_cookie(&self, b: &saman::Blocking, key: &str, id: u64) {
            let gitdir = lock(&self.shared.router)
                .trees
                .iter()
                .find(|(t, _)| t.key == key)
                .map(|(t, _)| t.gitdir.clone());
            // the id stays outstanding: the event of the file's making can still be on its way
            if let Some(gitdir) = gitdir
                && let Err(e) = eitri::fs::remove_file(b, gitdir.join(format!("{COOKIE}{id}")))
            {
                tracing::debug!("a cookie file that was gone already: {e}");
            }
        }

        fn remove_tree(&self, key: &str) {
            lock(&self.shared.router).remove(key);
            let mut trees = lock(&self.shared.trees);
            // a walker out for a created directory's step is cleared when it comes back (`Shared::put_back`)
            if let Some(i) = trees.iter().position(|t| t.spec.key == key)
                && let Some(mut w) = trees.remove(i).walker
            {
                w.clear();
            }
            self.shared.refresh_state(&trees);
        }

        /// No event is taken after this: the project's watches end as they drop. An event that the owner's thread is
        /// handling now finishes first on its own thread.
        fn end(&self) {
            self.quiet();
            // the stream ends: its reader wakes on the disconnect (no clock)
            drop(lock(&self.shared.tx).take());
        }
    }

    /// The watches of DIR and of what was under it are gone from each tree's walker.
    fn forget(s: &Shared, dir: &Path) {
        // the walkers are all in: created directories are stepped on this same thread
        for w in lock(&s.trees).iter_mut().filter_map(|t| t.walker.as_mut()) {
            w.gone(dir);
        }
    }

    fn handle(b: &saman::Blocking, s: &Shared, raw: Raw) {
        match raw {
            Raw::Overflow => {
                s.send(WatchEvent::Overflow);
            }
            Raw::SelfGone(dir) => forget(s, &dir),
            Raw::DirGone(dir) => {
                forget(s, &dir);
                let gone = lock(&s.router).folder_gone(&dir);
                if let Some(e) = gone {
                    s.send(e);
                }
            }
            Raw::Changed(path)
                if path
                    .file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with(COOKIE)) =>
            {
                // a cookie's event comes after every event before it: the proof is sent in order
                if let Some(c) = s.cookie_of(&path)
                    && lock(&s.cookies).remove(&c)
                {
                    if let Err(e) = eitri::fs::remove_file(b, &path) {
                        tracing::debug!("a cookie file that was gone already: {e}");
                    }
                    s.send(WatchEvent::Cookie { tree: c.0, id: c.1 });
                }
            }
            Raw::Changed(path) => {
                let turn = s.step.enter(b);
                for e in s.route(&turn, b, &path) {
                    s.send(e);
                }
            }
            Raw::DirCreated(dir) => created(b, s, &dir),
        }
    }

    /// A directory appeared: the tree that owns it (the one with the longest matching root) watches it, and the
    /// files already inside are reported as written.  A new directory under the common git dir's `refs/` is every
    /// linked tree's that watches the common refs.
    ///
    /// One step: the turn is held for the whole operation, each walker is out of `trees` while it reads, and the
    /// router is a copy while it routes, so no data lock is held across a read.
    fn created(b: &saman::Blocking, s: &Shared, dir: &Path) {
        let turn = s.step.enter(b);
        // the trees that want DIR (the common refs), then its owner; one tree may be both (its second read does nothing)
        let keys: Vec<String> = {
            let trees = lock(&s.trees);
            let mut keys: Vec<String> = trees
                .iter()
                .filter(|t| t.walker.as_ref().is_some_and(|w| w.wants(dir)))
                .map(|t| t.spec.key.clone())
                .collect();
            let best = trees
                .iter()
                .filter(|t| dir.starts_with(&t.spec.root) || dir.starts_with(&t.spec.gitdir))
                .max_by_key(|t| {
                    let r = if dir.starts_with(&t.spec.root) {
                        t.spec.root.components().count()
                    } else {
                        0
                    };
                    let g = if dir.starts_with(&t.spec.gitdir) {
                        t.spec.gitdir.components().count()
                    } else {
                        0
                    };
                    r.max(g)
                });
            keys.extend(best.map(|t| t.spec.key.clone()));
            keys
        };
        for key in keys {
            created_in(&turn, b, s, &key, dir);
        }
        s.refresh_state(&lock(&s.trees));
    }

    /// DIR appeared in tree KEY: its walker leaves `trees` for the read and comes back after it, then the files found
    /// are routed. A walker that cannot watch DIR drops every watch, and the tree is lost.
    fn created_in(turn: &saman::Turn<'_>, b: &saman::Blocking, s: &Shared, key: &str, dir: &Path) {
        let Some(mut walker) = s.take_walker(key) else {
            return;
        };
        #[cfg(test)]
        {
            let gate = {
                let mut g = lock(&s.gate);
                if g.as_ref().is_some_and(|(d, _)| d == dir) {
                    g.take()
                } else {
                    None
                }
            };
            if let Some((_, open)) = gate {
                open(b);
            }
        }
        let found = walker.created(b, dir);
        if found.is_err() {
            walker.clear();
        }
        if !s.put_back(key, walker) {
            return;
        }
        match found {
            Ok(files) => {
                for f in files {
                    for e in s.route(turn, b, &f) {
                        s.send(e);
                    }
                }
            }
            Err(e) => s.lose(key, e.to_string()),
        }
    }
}

/// FSEvents (macOS) through `eitri::watch`: recursive, so ignored directories are filtered here. Not built or run on the
/// Linux lane.
#[cfg(all(feature = "host", target_os = "macos"))]
mod macos {
    use super::host::ignored_dirs;
    use super::{AddError, Router, TreeSpec, Watch, WatchEvent, WatchState};
    use eitri::watch::{Event, Kinds, Spec, Watch as OsWatch, watch_shared};
    use std::path::{Path, PathBuf};
    use std::sync::mpsc::{Receiver, Sender, channel};
    use std::sync::{Arc, Mutex};

    pub struct NotifyWatch {
        rx: Mutex<Option<Receiver<WatchEvent>>>,
        /// The watches of the trees' roots and git dirs; they end as they drop.
        held: Mutex<Vec<OsWatch>>,
        /// The stream's sender, shared with the handler; [`Watch::end`] drops it, so the reader wakes on the disconnect.
        tx: Arc<Mutex<Option<Sender<WatchEvent>>>>,
        handler: eitri::watch::Handler,
        router: Arc<Mutex<Router>>,
        /// The steps that read the router's HEADs and refs (a change, a tree that joins, a branch watched) take turns
        /// here, as in the inotify backend; the router itself is only ever locked for a short copy.
        step: Arc<saman::Serial>,
        ignored: Arc<Mutex<Vec<PathBuf>>>,
        state: Arc<Mutex<WatchState>>,
    }

    impl NotifyWatch {
        pub fn new(common: &Path) -> std::io::Result<NotifyWatch> {
            let (tx, rx): (Sender<WatchEvent>, _) = channel();
            let tx = Arc::new(Mutex::new(Some(tx)));
            let sink = tx.clone();
            let send = move |e: WatchEvent| {
                if let Some(tx) = saman::lock(&sink).as_ref() {
                    saman::delivered(tx.send(e), "watch event");
                }
            };
            let router = Arc::new(Mutex::new(Router::new(common)));
            let ignored: Arc<Mutex<Vec<PathBuf>>> = Arc::default();
            let step: Arc<saman::Serial> = Arc::default();
            let (r, ig, st) = (router.clone(), ignored.clone(), step.clone());
            let handler: eitri::watch::Handler = Arc::new(move |ev: Event| {
                if ev.kinds.intersects(Kinds::OVERFLOW) {
                    send(WatchEvent::Overflow);
                    return;
                }
                // the owner's own thread: no runtime owns it, so it makes its token here
                let routed = saman::entry(|b| {
                    let _turn = st.enter(b);
                    if saman::lock(&ig).iter().any(|d| ev.path.starts_with(d)) {
                        return Vec::new();
                    }
                    super::routed(&r, b, &ev.path)
                });
                match routed {
                    Ok(events) => {
                        for e in events {
                            send(e);
                        }
                    }
                    Err(_) => send(WatchEvent::Overflow),
                }
            });
            Ok(NotifyWatch {
                rx: Mutex::new(Some(rx)),
                held: Mutex::new(Vec::new()),
                tx,
                handler,
                router,
                step,
                ignored,
                state: Arc::default(),
            })
        }

        pub fn state(&self) -> WatchState {
            saman::lock(&self.state).clone()
        }
    }

    impl Watch for NotifyWatch {
        fn shared_state(&self) -> Arc<Mutex<WatchState>> {
            self.state.clone()
        }

        fn events(&self) -> Receiver<WatchEvent> {
            match saman::lock(&self.rx).take() {
                Some(rx) => rx,
                None => channel().1,
            }
        }

        fn add_tree(&self, b: &saman::Blocking, spec: TreeSpec) -> Result<(), AddError> {
            let _turn = self.step.enter(b);
            let skip = ignored_dirs(b, &spec.root);
            let common = saman::lock(&self.router).common.clone();
            saman::lock(&self.ignored).extend(skip.iter().map(|d| spec.root.join(d)));
            // a linked tree's branch moves in the common git dir: its `packed-refs` (the dir itself) and `refs/`
            let linked = common != spec.gitdir
                && !common.starts_with(&spec.root)
                && !common.starts_with(&spec.gitdir);
            let mut places = vec![(spec.root.clone(), true)];
            if !spec.gitdir.starts_with(&spec.root) {
                places.push((spec.gitdir.clone(), true));
            }
            if linked {
                places.push((common.clone(), false));
                places.push((common.join("refs"), true));
            }
            // the watches' guard ends with this block: the router reads the tree's HEAD with no lock held
            {
                let mut held = saman::lock(&self.held);
                for (path, recursive) in places {
                    let at = path.clone();
                    let place = Spec {
                        path,
                        kinds: Kinds::CHANGES,
                        recursive,
                    };
                    let w = watch_shared(place, self.handler.clone()).map_err(|e| {
                        AddError::Other(format!("{}: {}", at.display(), e.message()))
                    })?;
                    held.push(w);
                }
            }
            super::joined(&self.router, b, spec);
            Ok(())
        }

        fn remove_tree(&self, key: &str) {
            saman::lock(&self.router).remove(key);
        }

        fn watch_ref(&self, b: &saman::Blocking, branch: &str) {
            let _turn = self.step.enter(b);
            super::ref_watched(&self.router, b, branch);
        }

        fn end(&self) {
            let held = std::mem::take(&mut *saman::lock(&self.held));
            drop(held);
            // the stream ends: its reader wakes on the disconnect (no clock)
            drop(saman::lock(&self.tx).take());
        }
    }
}

#[cfg(all(test, feature = "host"))]
mod tests {
    use super::host::{Adder, Walker, settle};
    use super::{AddError, WatchState};
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};

    /// An inotify stand-in with a limit of its own: no test depends on the host's `max_user_watches`.
    #[derive(Clone)]
    struct Fake {
        dirs: Arc<Mutex<BTreeSet<PathBuf>>>,
        limit: usize,
        /// Directories that are gone when their watch is added (`ENOENT`).
        gone: Arc<Mutex<BTreeSet<PathBuf>>>,
    }

    impl Fake {
        fn new(limit: usize) -> Fake {
            Fake {
                dirs: Arc::default(),
                limit,
                gone: Arc::default(),
            }
        }
        fn names(&self, root: &Path) -> Vec<String> {
            saman::lock(&self.dirs)
                .iter()
                .map(|d| d.strip_prefix(root).unwrap().display().to_string())
                .collect()
        }
    }

    impl Adder for Fake {
        fn add(&mut self, dir: &Path) -> Result<(), AddError> {
            if saman::lock(&self.gone).contains(dir) {
                return Err(AddError::Gone(dir.display().to_string()));
            }
            let mut d = saman::lock(&self.dirs);
            if d.len() >= self.limit {
                return Err(AddError::NoSpace("fake limit".into()));
            }
            d.insert(dir.to_path_buf());
            Ok(())
        }
        fn remove(&mut self, dir: &Path) {
            saman::lock(&self.dirs).remove(dir);
        }
    }

    fn mk(b: &saman::Blocking, root: &Path, dirs: &[&str]) {
        for d in dirs {
            eitri::fs::create_dir_all(b, root.join(d)).unwrap();
        }
    }

    fn walker(f: &Fake, root: &Path, ignored: &[&str]) -> Walker<Fake> {
        let ig: Vec<String> = ignored.iter().map(|s| s.to_string()).collect();
        let ig2 = ig.clone();
        let r = root.to_path_buf();
        Walker::new(
            f.clone(),
            root,
            &root.join(".git"),
            &ig,
            Box::new(move |_b, d| {
                let rel = d.strip_prefix(&r).unwrap().to_string_lossy().into_owned();
                ig2.iter().any(|i| rel.starts_with(i.trim_end_matches('/')))
            }),
        )
    }

    #[test]
    fn ignored_directories_get_no_watch() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let root = t.path();
            mk(
                b,
                root,
                &[
                    "src/a",
                    "target/debug/deps",
                    ".claude/worktrees/x/src",
                    ".claude/hooks",
                    ".git/objects/ab",
                ],
            );
            let f = Fake::new(1000);
            let mut w = walker(&f, root, &["target/", ".claude/worktrees/"]);
            w.seed(b).unwrap();
            let names = f.names(root);
            for want in ["", "src", "src/a", ".claude", ".claude/hooks"] {
                assert!(
                    names.contains(&want.to_string()),
                    "{want:?} missing in {names:?}"
                );
            }
            for no in [
                "target",
                "target/debug",
                ".claude/worktrees",
                ".claude/worktrees/x",
            ] {
                assert!(
                    !names.contains(&no.to_string()),
                    "{no:?} watched: {names:?}"
                );
            }
            // a created directory that git does not ignore gets a watch, with what is inside; an ignored one does not
            mk(b, root, &["new/deep", "target/other"]);
            eitri::replace_file(b, &root.join("new/deep/f.rs"), b"x").unwrap();
            let files = w.created(b, &root.join("new")).unwrap();
            assert!(f.names(root).contains(&"new/deep".to_string()));
            assert_eq!(files, vec![root.join("new/deep/f.rs")]);
            w.created(b, &root.join("target/other")).unwrap();
            assert!(!f.names(root).contains(&"target/other".to_string()));
        })
        .unwrap();
    }

    /// [work tracking, ref watcher] A linked worktree's walker watches the common git dir's `packed-refs` (the dir
    /// itself) and its `refs/` tree, never its objects: a branch another tree moves is seen by a hub that watches only
    /// the linked one, and a branch made later gets its watch too.
    #[test]
    fn a_linked_tree_watches_the_common_refs() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let base = t.path();
            mk(
                b,
                base,
                &[
                    "main/.git/objects/ab",
                    "main/.git/refs/heads/task",
                    "main/.git/worktrees/wt/logs",
                    "wt/src",
                ],
            );
            let common = base.join("main/.git");
            let root = base.join("wt");
            let f = Fake::new(1000);
            let mut w = Walker::new(
                f.clone(),
                &root,
                &common.join("worktrees/wt"),
                &[],
                Box::new(|_, _| false),
            )
            .with_common(&common);
            w.seed(b).unwrap();
            let names = f.names(base);
            for want in [
                "wt",
                "wt/src",
                "main/.git/worktrees/wt",
                "main/.git",
                "main/.git/refs",
                "main/.git/refs/heads",
                "main/.git/refs/heads/task",
            ] {
                assert!(
                    names.contains(&want.to_string()),
                    "{want:?} missing in {names:?}"
                );
            }
            assert!(
                !names.iter().any(|n| n.starts_with("main/.git/objects")),
                "{names:?}"
            );
            mk(b, base, &["main/.git/refs/heads/new"]);
            assert!(w.wants(&common.join("refs/heads/new")));
            w.created(b, &common.join("refs/heads/new")).unwrap();
            assert!(
                f.names(base)
                    .contains(&"main/.git/refs/heads/new".to_string())
            );
            // the rules that hold for each tree (`info/exclude`): the folder may come later, with its file in it
            mk(b, base, &["main/.git/info/deeper"]);
            let exclude = common.join("info/exclude");
            eitri::replace_file(b, &exclude, b"*.tmp\n").unwrap();
            assert!(w.wants(&common.join("info")));
            let files = w.created(b, &common.join("info")).unwrap();
            assert_eq!(files, [exclude], "the rules that are there already");
            let names = f.names(base);
            assert!(names.contains(&"main/.git/info".to_string()));
            assert!(!names.contains(&"main/.git/info/deeper".to_string()));
        })
        .unwrap();
    }

    #[test]
    fn gitdir_objects_unwatched() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let root = t.path();
            mk(
                b,
                root,
                &[
                    ".git/objects/ab",
                    ".git/refs/heads/feat",
                    ".git/refs/tags",
                    ".git/logs/refs",
                    ".git/hooks",
                    ".git/info",
                ],
            );
            let f = Fake::new(1000);
            let mut w = walker(&f, root, &[]);
            w.seed(b).unwrap();
            let mut git: Vec<String> = f
                .names(root)
                .into_iter()
                .filter(|n| n.starts_with(".git"))
                .collect();
            git.sort();
            assert_eq!(
                git,
                [
                    ".git",
                    ".git/info",
                    ".git/refs",
                    ".git/refs/heads",
                    ".git/refs/heads/feat",
                    ".git/refs/tags"
                ]
            );
            // a new branch directory is watched, a new objects directory is not
            mk(b, root, &[".git/refs/heads/new", ".git/objects/cd"]);
            w.created(b, &root.join(".git/refs/heads/new")).unwrap();
            w.created(b, &root.join(".git/objects/cd")).unwrap();
            let names = f.names(root);
            assert!(names.contains(&".git/refs/heads/new".to_string()));
            assert!(
                !names.iter().any(|n| n.starts_with(".git/objects")),
                "{names:?}"
            );
        })
        .unwrap();
    }

    #[test]
    fn watch_enospc_is_reported() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let root = t.path();
            mk(b, root, &["a", "b", "c", "d", ".git"]);
            let f = Fake::new(3);
            let mut w = walker(&f, root, &[]);
            let seeded = w.seed(b);
            let err = seeded.clone().unwrap_err();
            assert!(matches!(err, AddError::NoSpace(_)), "{err:?}");
            let why = settle(&mut w, seeded);
            let st = WatchState {
                error: why,
                ..WatchState::default()
            };
            assert!(
                st.error.as_deref().is_some_and(|e| e.contains("ENOSPC")),
                "{st:?}"
            );
            assert_eq!(w.watched(), 0);
            assert!(f.names(root).is_empty());
        })
        .unwrap();
    }

    /// Pattern D. A directory made and removed before its watch is added (`ENOENT`) is nothing to watch, not a loss: the
    /// seed and a created directory go on with every other watch (a `git stash` or a tool's temporary directory must not
    /// end the tree's watches).
    #[test]
    fn a_directory_gone_before_its_watch_keeps_the_others() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let root = t.path();
            mk(b, root, &["a/b", "c", ".git"]);
            let f = Fake::new(1000);
            saman::lock(&f.gone).insert(root.join("a/b"));
            let mut w = walker(&f, root, &[]);
            w.seed(b).expect("a vanished directory is skipped");
            let names = f.names(root);
            assert!(
                names.contains(&"a".to_string()) && names.contains(&"c".to_string()),
                "{names:?}"
            );
            assert!(!names.contains(&"a/b".to_string()), "{names:?}");
            mk(b, root, &["d/e"]);
            saman::lock(&f.gone).insert(root.join("d/e"));
            w.created(b, &root.join("d")).expect("so is a created one");
            assert!(f.names(root).contains(&"d".to_string()));
        })
        .unwrap();
    }

    #[test]
    fn a_removed_directory_can_be_watched_again() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let root = t.path();
            mk(b, root, &["a/b"]);
            let f = Fake::new(1000);
            let mut w = walker(&f, root, &[]);
            w.seed(b).unwrap();
            eitri::fs::remove_dir_all(b, root.join("a")).unwrap();
            w.gone(&root.join("a"));
            assert!(!f.names(root).contains(&"a/b".to_string()));
            mk(b, root, &["a/c"]);
            w.created(b, &root.join("a")).unwrap();
            let names = f.names(root);
            assert!(
                names.contains(&"a".to_string()) && names.contains(&"a/c".to_string()),
                "{names:?}"
            );
        })
        .unwrap();
    }
}

#[cfg(test)]
mod route_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn w(b: &saman::Blocking, p: &Path, s: &str) {
        eitri::fs::create_dir_all(b, p.parent().unwrap()).unwrap();
        eitri::replace_file(b, p, s.as_bytes()).unwrap();
    }

    fn spec(key: &str, root: &Path, gitdir: &Path) -> TreeSpec {
        TreeSpec {
            key: key.into(),
            root: root.to_path_buf(),
            gitdir: gitdir.to_path_buf(),
        }
    }

    /// A main checkout with `.claude/worktrees/x` linked to it, on branches main and feat.
    fn layout(b: &saman::Blocking, root: &Path) -> (PathBuf, Router) {
        let common = root.join(".git");
        let xroot = root.join(".claude/worktrees/x");
        let xgit = common.join("worktrees/x");
        w(b, &common.join("HEAD"), "ref: refs/heads/main\n");
        w(b, &common.join("refs/heads/main"), "aaa\n");
        w(b, &common.join("refs/heads/feat"), "bbb\n");
        w(b, &xgit.join("HEAD"), "ref: refs/heads/feat\n");
        eitri::fs::create_dir_all(b, &xroot).unwrap();
        let mut r = Router::new(&common);
        r.add(b, TreeSpec::main(root));
        r.add(b, spec("x", &xroot, &xgit));
        (common, r)
    }

    // pattern: D
    #[test]
    fn nested_tree_event_goes_to_the_tree() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let (_, mut r) = layout(b, t.path());
            let ev = r.route(b, &t.path().join(".claude/worktrees/x/a.rs"));
            assert_eq!(
                ev,
                [WatchEvent::File {
                    tree: "x".into(),
                    rel: "a.rs".into()
                }]
            );
            // main's own file is main's (its save marks main's dirty set)
            let own = r.route(b, &t.path().join("src/b.rs"));
            assert_eq!(
                own,
                [WatchEvent::File {
                    tree: MAIN_TREE.into(),
                    rel: "src/b.rs".into()
                }]
            );
            // the gitdir inside main's root is not a file of main
            assert!(r.route(b, &t.path().join(".git/objects/ab")).is_empty());
        })
        .unwrap();
    }

    // pattern: D
    #[test]
    fn linked_tree_git_event_is_tagged() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let (common, mut r) = layout(b, t.path());
            let git = |tree: &str| WatchEvent::Git { tree: tree.into() };
            assert_eq!(r.route(b, &common.join("worktrees/x/HEAD")), [git("x")]);
            assert_eq!(r.route(b, &common.join("worktrees/x/index")), [git("x")]);
            assert_eq!(
                r.route(b, &common.join("worktrees/x/index.lock")),
                [WatchEvent::Lock {
                    tree: "x".into(),
                    held: false
                }]
            );
            assert_eq!(r.route(b, &common.join("HEAD")), [git(MAIN_TREE)]);
            assert_eq!(r.route(b, &common.join("index")), [git(MAIN_TREE)]);
            // a worktree the router was not told about gives nothing
            assert!(r.route(b, &common.join("worktrees/nope/HEAD")).is_empty());
        })
        .unwrap();
    }

    // pattern: D
    /// Git's own rules of which files count: the repository's are each tree's, and a tree's own part of the config is its
    /// alone. Their lock files and git's other files are no change of a rule.
    #[test]
    fn a_change_of_gits_own_rules_is_told_for_each_tree_that_it_is_a_rule_of() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let (common, mut r) = layout(b, t.path());
            let rules = |tree: &str| WatchEvent::Rules { tree: tree.into() };
            for of_all in ["config", "info/exclude", "info/attributes"] {
                assert_eq!(
                    r.route(b, &common.join(of_all)),
                    [rules(MAIN_TREE), rules("x")],
                    "{of_all}"
                );
            }
            let own = common.join("worktrees/x/config.worktree");
            assert_eq!(r.route(b, &own), [rules("x")]);
            let own = common.join("config.worktree");
            assert_eq!(r.route(b, &own), [rules(MAIN_TREE)]);
            for no in ["config.lock", "info/sparse-checkout", "description"] {
                assert!(r.route(b, &common.join(no)).is_empty(), "{no}");
            }
        })
        .unwrap();
    }

    // pattern: D
    #[test]
    fn ref_change_wakes_only_its_trees() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let (common, mut r) = layout(b, t.path());
            let ydir = t.path().join("y");
            let ygit = common.join("worktrees/y");
            w(b, &ygit.join("HEAD"), "ccc\n"); // detached
            r.add(b, spec("y", &ydir, &ygit));
            let git = |tree: &str| WatchEvent::Git { tree: tree.into() };
            // a commit on feat: x (on feat) re-diffs; main (on main) and y (detached, same commit) do not
            w(b, &common.join("refs/heads/feat"), "ddd\n");
            assert_eq!(r.route(b, &common.join("refs/heads/feat")), [git("x")]);
            // the same ref event again changes nothing
            assert!(r.route(b, &common.join("refs/heads/feat")).is_empty());
            // a lock file of a ref is no change
            assert!(r.route(b, &common.join("refs/heads/feat.lock")).is_empty());
            // packed-refs: main's branch moved there, nobody else's HEAD did
            eitri::fs::remove_file(b, common.join("refs/heads/main")).unwrap();
            w(
                b,
                &common.join("packed-refs"),
                "# pack-refs\neee refs/heads/main\n",
            );
            assert_eq!(r.route(b, &common.join("packed-refs")), [git(MAIN_TREE)]);
        })
        .unwrap();
    }

    // pattern: D
    /// A branch watched by its ref moves with no watched tree on it (a merge made in a worktree the hub does not
    /// watch): a `Ref` event, once per move; a branch not watched so gives nothing.
    #[test]
    fn a_watched_ref_that_moves_with_no_tree_on_it_is_a_ref_event() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let (common, mut r) = layout(b, t.path());
            w(b, &common.join("refs/heads/rel/0.1.0"), "aaa\n");
            w(b, &common.join("refs/heads/other"), "aaa\n");
            r.watch_ref(b, "rel/0.1.0");
            let moved = WatchEvent::Ref {
                branch: "rel/0.1.0".into(),
            };
            w(b, &common.join("refs/heads/rel/0.1.0"), "fff\n");
            assert_eq!(
                r.route(b, &common.join("refs/heads/rel/0.1.0")),
                std::slice::from_ref(&moved)
            );
            assert!(r.route(b, &common.join("refs/heads/rel/0.1.0")).is_empty());
            w(b, &common.join("refs/heads/other"), "fff\n");
            assert!(r.route(b, &common.join("refs/heads/other")).is_empty());
            // packed: the watched branch moved there
            eitri::fs::remove_file(b, common.join("refs/heads/rel/0.1.0")).unwrap();
            w(
                b,
                &common.join("packed-refs"),
                "# pack-refs\n111 refs/heads/rel/0.1.0\n",
            );
            assert_eq!(r.route(b, &common.join("packed-refs")), [moved]);
        })
        .unwrap();
    }

    struct Counting {
        trees: Mutex<Vec<String>>,
    }

    impl Watch for Counting {
        fn events(&self) -> Receiver<WatchEvent> {
            std::sync::mpsc::channel().1
        }
        fn add_tree(&self, _b: &saman::Blocking, spec: TreeSpec) -> Result<(), AddError> {
            saman::lock(&self.trees).push(spec.key);
            Ok(())
        }
    }

    // pattern: D
    #[test]
    fn one_watcher_per_project() {
        saman::entry(|b| {
            let made = Arc::new(AtomicUsize::new(0));
            let inst = Arc::new(Counting {
                trees: Mutex::default(),
            });
            let (m, i) = (made.clone(), inst.clone());
            let pw = ProjectWatch::new(move || {
                m.fetch_add(1, Ordering::SeqCst);
                Ok(i.clone() as Arc<dyn Watch>)
            });
            for k in ["main", "x", "y"] {
                pw.add_tree(b, spec(k, Path::new("/r"), Path::new("/r/.git")))
                    .unwrap();
            }
            drop(Watch::events(&pw));
            assert_eq!(made.load(Ordering::SeqCst), 1);
            assert_eq!(*saman::lock(&inst.trees), ["main", "x", "y"]);
        })
        .unwrap();
    }
}

#[cfg(all(
    test,
    feature = "host",
    any(target_os = "linux", target_os = "android")
))]
mod inotify_tests {
    use super::inotify_backend::{InotifyWatch, Raw, classify, map_add_error};
    use super::*;
    use eitri::watch::{Event, Kinds};

    /// An event of the owner: KINDS at PATH, of a folder when IS_DIR.
    fn ev(kinds: Kinds, path: &str, is_dir: bool) -> Event {
        Event {
            path: path.into(),
            kinds,
            is_dir,
            ..Event::default()
        }
    }

    // pattern: D
    #[test]
    fn queue_overflow_marks_trees_stale() {
        // the overflow has no name; it becomes the one event every tree reads as "stale"
        assert_eq!(
            classify(&ev(Kinds::OVERFLOW, "/r", false)),
            Some(Raw::Overflow)
        );
        // entries are classified by what they are
        assert_eq!(
            classify(&ev(Kinds::CREATE, "/r/x", true)),
            Some(Raw::DirCreated("/r/x".into()))
        );
        assert_eq!(
            classify(&ev(Kinds::MOVED_OUT, "/r/x", true)),
            Some(Raw::DirGone("/r/x".into()))
        );
        assert_eq!(
            classify(&ev(Kinds::CLOSE_WRITE, "/r/x", false)),
            Some(Raw::Changed("/r/x".into()))
        );
        assert_eq!(
            classify(&ev(Kinds::REMOVE_SELF, "/r", false)),
            Some(Raw::SelfGone("/r".into()))
        );
    }

    // pattern: D
    #[test]
    fn inotify_enospc_is_the_budget_error() {
        let full = std::io::Error::from_raw_os_error(28);
        assert!(matches!(
            map_add_error(&full, Path::new("/r/a")),
            AddError::NoSpace(_)
        ));
        let other = std::io::Error::from_raw_os_error(13);
        assert!(matches!(
            map_add_error(&other, Path::new("/r/a")),
            AddError::Other(_)
        ));
    }

    // pattern: D
    #[test]
    fn ending_the_watcher_ends_its_stream() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let root = eitri::fs::canonicalize(b, t.path()).unwrap();
            let wt = InotifyWatch::new(&root.join(".git")).unwrap();
            let rx = wt.events();
            wt.add_tree(b, TreeSpec::main(&root)).unwrap();
            wt.end();
            // the reader of the stream wakes on the end (a disconnect), never on a clock
            assert_eq!(
                rx.try_recv(),
                Err(std::sync::mpsc::TryRecvError::Disconnected)
            );
        })
        .unwrap();
    }

    // pattern: D
    #[test]
    fn the_inotify_backend_tags_what_it_sees() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let root = eitri::fs::canonicalize(b, t.path()).unwrap();
            let wt = InotifyWatch::new(&root.join(".git")).unwrap();
            let rx = wt.events();
            wt.add_tree(b, TreeSpec::main(&root)).unwrap();
            eitri::replace_file(b, &root.join("a.rs"), b"x").unwrap();
            let want = WatchEvent::File {
                tree: MAIN_TREE.into(),
                rel: "a.rs".into(),
            };
            skuld::wait_until("the saved file", 10, || {
                (rx.try_recv().ok().as_ref() == Some(&want)).then_some(())
            });
            // a directory made later is watched, and a file written in it is seen
            eitri::fs::create_dir_all(b, root.join("new")).unwrap();
            skuld::wait_until("the new directory is watched", 10, || {
                (wt.state().watched >= 2).then_some(())
            });
            eitri::replace_file(b, &root.join("new/b.rs"), b"x").unwrap();
            let want = WatchEvent::File {
                tree: MAIN_TREE.into(),
                rel: "new/b.rs".into(),
            };
            skuld::wait_until("the file in it", 10, || {
                (rx.try_recv().ok().as_ref() == Some(&want)).then_some(())
            });
        })
        .unwrap();
    }

    /// A tree at a new temporary folder with its `.git`, watched by a new instance: the folder, the instance and the
    /// events.
    fn watched_main(
        b: &saman::Blocking,
    ) -> (
        tempfile::TempDir,
        PathBuf,
        InotifyWatch,
        std::sync::mpsc::Receiver<WatchEvent>,
    ) {
        let t = tempfile::tempdir().unwrap();
        let root = eitri::fs::canonicalize(b, t.path()).unwrap();
        eitri::fs::create_dir_all(b, root.join(".git")).unwrap();
        let wt = InotifyWatch::new(&root.join(".git")).unwrap();
        let rx = wt.events();
        wt.add_tree(b, TreeSpec::main(&root)).unwrap();
        (t, root, wt, rx)
    }

    // pattern: D
    /// A created directory that is gone when its watch is added (`ENOENT`) is not a lost tree: the tree stays served,
    /// the project is told nothing, and a file saved afterwards is seen.
    #[test]
    fn a_vanished_directory_does_not_drop_the_tree() {
        saman::entry(|b| {
            let (_t, root, wt, rx) = watched_main(b);
            wt.inject(b, Raw::DirCreated(root.join("ghost")), None);
            assert!(wt.state().unwatched.is_empty(), "no loss: {:?}", wt.state());
            eitri::replace_file(b, &root.join("a.rs"), b"x").unwrap();
            let want = WatchEvent::File {
                tree: MAIN_TREE.into(),
                rel: "a.rs".into(),
            };
            skuld::wait_until("the file is still seen", 10, || {
                (rx.try_recv().ok().as_ref() == Some(&want)).then_some(())
            });
        })
        .unwrap();
    }

    // pattern: D
    /// A real loss (the budget, a directory that cannot be read) is told: `Lost{tree}` through the events, the tree out of
    /// the router and the doctor's list, so the project marks it unwatched in the same step.
    #[test]
    fn a_real_loss_is_sent_as_lost() {
        saman::entry(|b| {
            let (_t, root, wt, rx) = watched_main(b);
            eitri::fs::create_dir_all(b, root.join("new")).unwrap();
            wt.inject(b, Raw::DirCreated(root.join("new")), Some(libc::ENOSPC));
            let lost = skuld::wait_until("the loss is told", 10, || {
                rx.try_recv()
                    .ok()
                    .filter(|e| matches!(e, WatchEvent::Lost { .. }))
            });
            match lost {
                WatchEvent::Lost { tree, why } => {
                    assert_eq!(tree, MAIN_TREE);
                    assert!(why.contains("ENOSPC"), "{why}");
                }
                other => panic!("{other:?}"),
            }
            assert_eq!(wt.state().unwatched.len(), 1, "{:?}", wt.state());
            assert_eq!(wt.cookie(b, MAIN_TREE), None, "a lost tree gives no proof");
        })
        .unwrap();
    }

    // pattern: D
    /// The cookie of a tree comes back through its events after every event that happened before it: Watchman's
    /// cookie, made in the tree's gitdir. A reader that has the cookie has every earlier event.
    #[test]
    fn a_cookie_comes_back_after_the_earlier_events() {
        saman::entry(|b| {
            let (_t, root, wt, rx) = watched_main(b);
            eitri::replace_file(b, &root.join("a.rs"), b"x").unwrap();
            let id = wt.cookie(b, MAIN_TREE);
            assert!(id.is_some(), "a watched tree gives a cookie");
            let id = id.unwrap_or_default();
            let mut seen = Vec::new();
            skuld::wait_until("the cookie", 10, || {
                while let Ok(e) = rx.try_recv() {
                    seen.push(e);
                }
                seen.iter()
                    .any(|e| matches!(e, WatchEvent::Cookie { id: i, .. } if *i == id))
                    .then_some(())
            });
            let file = seen
                .iter()
                .position(|e| matches!(e, WatchEvent::File { rel, .. } if rel == "a.rs"))
                .expect("the file's event");
            let cookie = seen
                .iter()
                .position(|e| matches!(e, WatchEvent::Cookie { .. }))
                .expect("the cookie's event");
            assert!(file < cookie, "{seen:?}");
            assert!(
                eitri::fs::read_dir(b, root.join(".git"))
                    .unwrap()
                    .flatten()
                    .all(|e| !e.file_name().to_string_lossy().starts_with("hrafn.cookie")),
                "the cookie file is removed"
            );
        })
        .unwrap();
    }

    // pattern: D
    #[test]
    fn a_shared_directory_keeps_its_watch_until_the_last_tree_drops_it() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let root = eitri::fs::canonicalize(b, t.path()).unwrap();
            eitri::fs::create_dir_all(b, root.join("shared")).unwrap();
            let wt = InotifyWatch::new(&root.join(".git")).unwrap();
            let rx = wt.events();
            wt.add_tree(b, TreeSpec::main(&root)).unwrap();
            // a second tree whose root is the directory main also watches
            let inner = TreeSpec {
                key: "b".into(),
                root: root.join("shared"),
                gitdir: root.join("shared/.git"),
            };
            wt.add_tree(b, inner).unwrap();
            wt.remove_tree("b");
            eitri::replace_file(b, &root.join("shared/f.rs"), b"x").unwrap();
            let want = WatchEvent::File {
                tree: MAIN_TREE.into(),
                rel: "shared/f.rs".into(),
            };
            skuld::wait_until("main still hears the shared directory", 10, || {
                (rx.try_recv().ok().as_ref() == Some(&want)).then_some(())
            });
        })
        .unwrap();
    }

    /// A watched main tree whose reading thread has ended, so only the injected events are handled (the kernel's own
    /// would watch the directories on the reading thread), with D1/x.rs and D2/y.rs made in it.
    fn injected_main(
        b: &saman::Blocking,
    ) -> (
        tempfile::TempDir,
        PathBuf,
        Arc<InotifyWatch>,
        std::sync::mpsc::Receiver<WatchEvent>,
    ) {
        let (t, root, wt, rx) = watched_main(b);
        wt.quiet();
        for (d, f) in [("d1", "x.rs"), ("d2", "y.rs")] {
            eitri::fs::create_dir_all(b, root.join(d)).unwrap();
            eitri::replace_file(b, &root.join(d).join(f), b"x").unwrap();
        }
        (t, root, Arc::new(wt), rx)
    }

    /// A thread that injects a created directory for each of DIRS, then says so on DONE.
    fn inject_created(
        wt: &Arc<InotifyWatch>,
        dirs: Vec<PathBuf>,
        done: std::sync::mpsc::Sender<()>,
    ) -> std::thread::JoinHandle<()> {
        let wt = Arc::clone(wt);
        saman::spawn_thread("inject-created", move |b| {
            for d in dirs {
                wt.inject(b, Raw::DirCreated(d), None);
            }
            done.send(()).unwrap();
        })
        .unwrap()
    }

    /// How many file events for d1/x.rs and for d2/y.rs the queue holds now.
    fn file_counts(rx: &std::sync::mpsc::Receiver<WatchEvent>) -> [usize; 2] {
        let events: Vec<WatchEvent> = rx.try_iter().collect();
        ["d1/x.rs", "d2/y.rs"].map(|r| {
            events
                .iter()
                .filter(|e| matches!(e, WatchEvent::File { rel, .. } if rel == r))
                .count()
        })
    }

    // pattern: D
    /// Two directories of one tree created at once, each event sent from two threads: the file in each reaches the
    /// router once. Mutation caught: a walker taken out of `trees` with no step turn (the other thread finds no walker
    /// and its directory's file is lost), or the watched check apart from the read (a file is sent twice).
    #[test]
    fn two_created_directories_at_once_reach_the_router_once() {
        saman::entry(|b| {
            let (_t, root, wt, rx) = injected_main(b);
            let (d1, d2) = (root.join("d1"), root.join("d2"));
            let (done, finished) = std::sync::mpsc::channel();
            let one = inject_created(&wt, vec![d1.clone(), d2.clone()], done.clone());
            let two = inject_created(&wt, vec![d2, d1], done);
            for _ in 0..2 {
                saman::recv_timeout(b, &finished, std::time::Duration::from_secs(10))
                    .expect("each thread ends its events");
            }
            saman::join(b, one).unwrap();
            saman::join(b, two).unwrap();
            assert_eq!(file_counts(&rx), [1, 1], "each file once");
        })
        .unwrap();
    }

    // pattern: D
    /// A directory made while its tree joins, after the join has read the folder that it is in, has a watch when the join
    /// ends: its event came before the tree could take one, and nothing else tells of it.
    #[test]
    fn a_directory_made_while_the_tree_joins_is_watched() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let root = eitri::fs::canonicalize(b, t.path()).unwrap();
            eitri::fs::create_dir_all(b, root.join(".git")).unwrap();
            let wt = InotifyWatch::new(&root.join(".git")).unwrap();
            // only the injected event is handled: the kernel's own could come after the join and add the watch
            wt.quiet();
            let late = root.join("late");
            let made = late.clone();
            wt.in_join(Box::new(move |b, wt| {
                eitri::fs::create_dir_all(b, &made).unwrap();
                wt.inject(b, Raw::DirCreated(made), None);
            }));
            wt.add_tree(b, TreeSpec::main(&root)).unwrap();
            assert!(wt.has(&root), "the join watches the root");
            assert!(wt.has(&late), "and the directory that came meanwhile");
        })
        .unwrap();
    }

    // pattern: D
    /// A tree that joins again under its key keeps its watches meanwhile, and only one set of them is left: a file saved
    /// while it joins is told of, and once the tree leaves, no watch stays.
    #[test]
    fn a_tree_that_joins_again_is_served_meanwhile() {
        saman::entry(|b| {
            let (_t, root, wt, rx) = watched_main(b);
            let at = root.clone();
            wt.in_join(Box::new(move |b, wt| {
                wt.inject(b, Raw::Changed(at.join("meanwhile.rs")), None);
            }));
            wt.add_tree(b, TreeSpec::main(&root)).unwrap();
            let want = WatchEvent::File {
                tree: MAIN_TREE.into(),
                rel: "meanwhile.rs".into(),
            };
            assert!(rx.try_iter().any(|e| e == want), "the save is told of");
            assert!(wt.has(&root));
            wt.remove_tree(MAIN_TREE);
            assert!(!wt.has(&root), "the watches of the first join are gone too");
        })
        .unwrap();
    }

    // pattern: D
    /// A created directory whose event comes while another directory of the same tree is being read waits for that
    /// read, and is not lost: both files are sent, once each. Mutation caught: no step turn in `created`, or a turn
    /// that ends before the read (`stepping` is false while d1 is read, and d2 finds no walker and its file is lost).
    #[test]
    fn a_created_directory_during_another_read_is_not_lost() {
        saman::entry(|b| {
            let (_t, root, wt, rx) = injected_main(b);
            let (entered_tx, entered) = std::sync::mpsc::channel();
            let (go, go_rx) = std::sync::mpsc::channel::<()>();
            wt.gate(
                &root.join("d1"),
                Box::new(move |b| {
                    entered_tx.send(()).unwrap();
                    saman::recv_timeout(b, &go_rx, std::time::Duration::from_secs(10))
                        .expect("the test opens the gate");
                }),
            );
            let (done, finished) = std::sync::mpsc::channel();
            let first = inject_created(&wt, vec![root.join("d1")], done.clone());
            saman::recv_timeout(b, &entered, std::time::Duration::from_secs(10))
                .expect("the read of d1 starts");
            assert!(wt.stepping(), "the read of d1 holds the step's turn");
            let second = inject_created(&wt, vec![root.join("d2")], done);
            go.send(()).unwrap();
            for _ in 0..2 {
                saman::recv_timeout(b, &finished, std::time::Duration::from_secs(10))
                    .expect("each thread ends its event");
            }
            saman::join(b, first).unwrap();
            saman::join(b, second).unwrap();
            assert_eq!(file_counts(&rx), [1, 1], "each file once");
        })
        .unwrap();
    }
}
