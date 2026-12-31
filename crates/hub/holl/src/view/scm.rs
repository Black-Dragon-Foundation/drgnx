//! The Source Control view (`scm/subscribe`, `scm/set`; docs/develop/hub.md, "The Source Control view"). The git
//! commands (`git/stage`, `git/commit`, …) are `laekr::git_actions`.
//!
//! A view lists the repositories under the workspace's folders ([`repos::find`], on a thread), reads each one's status
//! (and, its graph unfolded, its history) on a thread, and sends its rows ([`rows::rows`]); the store diffs them, so a
//! later read patches only what changed. While the view lives, one thread per view watches every repository's git
//! dir (a commit, a stage or a checkout made anywhere) and reads the shown ones again every [`POLL`] for files changed
//! outside git; the editor asks again after a save and when its frame takes the focus. Every git command of the view
//! runs on a thread with a deadline ([`run::LOCAL`]), so the editor never waits on git.

pub mod graph;
pub mod repos;
pub mod rows;
pub mod run;
pub mod status;
#[cfg(test)]
mod tests;

use super::explorer::{INDENT, RowLook};
use super::git::{Heard, git_dirs};
use super::{Key, Views, lock};
use crate::dispatch::Caller;
use crate::front::Front;
use repos::Found;
use run::{As, GitError, LOCAL};
use runstav::methods::scm::{Set, Subscribe, ViewAs, ViewId};
use runstav::methods::view::Display;
use runstav::wire::{Error, ErrorCode};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

/// How often a view reads its shown repositories again for files changed outside git and the editor.
pub const POLL: Duration = Duration::from_secs(3);

/// A repository's history as the graph shows it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Graph {
    pub commits: Vec<graph::Commit>,
    pub lanes: Vec<String>,
    pub outgoing: BTreeSet<String>,
    pub incoming: BTreeSet<String>,
}

/// A repository of a view: where it is, its last status (or git's complaint), its graph when read.
#[derive(Clone, Debug)]
pub struct RepoState {
    pub found: Found,
    pub status: Option<Result<status::Status, Arc<GitError>>>,
    pub graph: Option<Graph>,
    /// How many commits the graph reads.
    pub graph_limit: usize,
}

impl RepoState {
    pub fn new(found: Found) -> Self {
        RepoState {
            found,
            status: None,
            graph: None,
            graph_limit: graph::PAGE,
        }
    }

    pub fn root_str(&self) -> String {
        self.found.root.to_string_lossy().into_owned()
    }

    fn changed(&self) -> bool {
        matches!(&self.status, Some(Ok(s)) if s.count() > 0)
    }
}

/// One view: the workspace's folders, the editor's file, list or tree, the repositories, the ones the user showed or
/// hid, the rows folded or unfolded against their default.
#[derive(Clone, Debug, Default)]
pub struct ViewState {
    pub roots: Vec<PathBuf>,
    pub active: Option<PathBuf>,
    pub view_as: ViewAs,
    pub repos: Vec<RepoState>,
    pub chosen: BTreeMap<PathBuf, bool>,
    pub toggled: BTreeSet<String>,
    /// The repositories were looked for.
    pub scanned: bool,
    /// Bumped by every subscribe: a scan an older one started is dropped.
    pub generation: u64,
}

impl ViewState {
    /// The repository holding the editor's file: the deepest one it is in.
    fn active_repo(&self) -> Option<&Path> {
        let a = self.active.as_ref()?;
        self.repos
            .iter()
            .map(|r| r.found.root.as_path())
            .filter(|r| a.starts_with(r))
            .max_by_key(|r| r.as_os_str().len())
    }

    /// Whether R is shown below the Repositories list: as the user chose, else when it is the only one, holds the
    /// editor's file or has changes.
    pub fn selected(&self, r: &RepoState) -> bool {
        if let Some(on) = self.chosen.get(&r.found.root) {
            return *on;
        }
        self.repos.len() == 1 || self.active_repo() == Some(r.found.root.as_path()) || r.changed()
    }

    fn repo_mut(&mut self, root: &Path) -> Option<&mut RepoState> {
        self.repos.iter_mut().find(|r| r.found.root == root)
    }
}

/// Every Source Control view, by (connection, view), and the watch of each.
#[derive(Default)]
pub struct Scms {
    views: Mutex<BTreeMap<(u64, String), ViewState>>,
    watches: Mutex<BTreeMap<(u64, String), Sender<Heard>>>,
}

impl Scms {
    pub(super) fn stop(&self, conn: u64, view: &str) {
        let key = (conn, view.to_owned());
        lock(&self.views).remove(&key);
        if let Some(tx) = lock(&self.watches).remove(&key) {
            annall::done(tx.send(Heard::Stop), "tx send");
        }
    }

    pub(super) fn gone(&self, conn: u64) {
        lock(&self.views).retain(|(c, _), _| *c != conn);
        lock(&self.watches).retain(|(c, _), tx| {
            if *c == conn {
                annall::done(tx.send(Heard::Stop), "tx send");
            }
            *c != conn
        });
    }
}

fn invalid(path: &str, message: &str) -> Error {
    Error::new(ErrorCode::InvalidParams, message).with_path(path)
}

impl Views {
    /// KEY's rows, built from its view's state; false when KEY is not a Source Control view.
    pub(super) fn scm_build(&self, f: &Front, key: &Key) -> bool {
        let Some(state) = lock(&self.scms.views).get(&(key.0, key.1.clone())).cloned() else {
            return false;
        };
        let now = crate::clock::wall_secs() as i64;
        self.publish_built(f, key, |env, fonts| {
            let width = |face: Option<&str>, text: &str| match env.display {
                Display::Gui => rodd::fit::width_in(fonts, face, text),
                Display::Tty => (text.chars().count() as u32 * env.cell.0.max(1)) as f32,
            };
            let room = rows::Room {
                width: &width,
                px: env.width_px as f32 - rodd::fit::SLACK,
            };
            rows::rows(&state, &RowLook::of(env, INDENT, 1), &room, now)
        });
        true
    }

    /// CONN's VIEW changed: its rows go to every class of it.
    fn scm_publish(&self, f: &Front, conn: u64, view: &str) {
        for class in self.classes(conn, view) {
            self.scm_build(f, &(conn, view.to_owned(), class));
        }
    }
}

/// Read the repository at ROOT: its status, and its graph when GRAPH (the newest LIMIT commits).
pub fn read_repo(
    root: &Path,
    graph: bool,
    limit: usize,
) -> (Result<status::Status, Arc<GitError>>, Option<Graph>) {
    let args = [
        "status",
        "--porcelain=v2",
        "--branch",
        "-z",
        "--untracked-files=all",
    ];
    let st = run::git(root, As::Reader, &args, None, Some(LOCAL), None)
        .map(|o| status::parse(&o))
        .map_err(Arc::new);
    let g = match (&st, graph) {
        (Ok(st), true) => Some(read_graph(root, st, limit)),
        _ => None,
    };
    (st, g)
}

fn read_graph(root: &Path, st: &status::Status, limit: usize) -> Graph {
    if st.head.oid.is_none() {
        return Graph::default();
    }
    let n = format!("-n{limit}");
    let mut args = vec!["log", "--topo-order", "-z", &n, graph::FORMAT, "HEAD"];
    let up = st.head.upstream.clone().unwrap_or_default();
    if !up.is_empty() {
        args.push("@{upstream}");
    }
    let commits = run::git(root, As::Reader, &args, None, Some(LOCAL), None)
        .map(|o| graph::parse(&o))
        .unwrap_or_default();
    let (outgoing, incoming) = if up.is_empty() {
        Default::default()
    } else {
        run::git(
            root,
            As::Reader,
            &["rev-list", "--left-right", "HEAD...@{upstream}"],
            None,
            Some(LOCAL),
            None,
        )
        .map(|o| graph::sides(&o))
        .unwrap_or_default()
    };
    let lanes = graph::lanes(&commits);
    Graph {
        commits,
        lanes,
        outgoing,
        incoming,
    }
}

/// Read again the repositories ROOTS of CONN's VIEW (none: every shown one), on this thread, and publish.
fn reread(f: &Front, conn: u64, view: &str, roots: Option<&[PathBuf]>) {
    let todo: Vec<(PathBuf, bool, usize)> = {
        let views = lock(&f.core.views.scms.views);
        let Some(v) = views.get(&(conn, view.to_owned())) else {
            return;
        };
        v.repos
            .iter()
            .filter(|r| match roots {
                Some(rs) => rs.contains(&r.found.root),
                None => v.selected(r),
            })
            .map(|r| {
                let graph_open = rows::open(v, &format!("graph\t{}", r.root_str()));
                (
                    r.found.root.clone(),
                    graph_open && v.selected(r),
                    r.graph_limit,
                )
            })
            .collect()
    };
    let mut changed = false;
    for (root, graph, limit) in todo {
        let (st, g) = read_repo(&root, graph, limit);
        let mut views = lock(&f.core.views.scms.views);
        if let Some(r) = views
            .get_mut(&(conn, view.to_owned()))
            .and_then(|v| v.repo_mut(&root))
        {
            let st = Some(st);
            if r.status != st || (graph && r.graph != g) {
                r.status = st;
                if graph {
                    r.graph = g;
                }
                changed = true;
            }
        }
    }
    if changed {
        f.core.views.scm_publish(f, conn, view);
    }
}

/// Scan CONN's VIEW's folders (generation GENERATION), read every repository, then watch them, on this thread.
fn scan(front: Weak<Front>, conn: u64, view: String, generation: u64) {
    let Some(f) = front.upgrade() else { return };
    let roots = match lock(&f.core.views.scms.views).get(&(conn, view.clone())) {
        Some(v) if v.generation == generation => v.roots.clone(),
        _ => return,
    };
    let found = repos::find(&roots);
    {
        let mut views = lock(&f.core.views.scms.views);
        let Some(v) = views.get_mut(&(conn, view.clone())) else {
            return;
        };
        if v.generation != generation {
            return;
        }
        let mut old: BTreeMap<PathBuf, RepoState> = v
            .repos
            .drain(..)
            .map(|r| (r.found.root.clone(), r))
            .collect();
        v.repos = found
            .into_iter()
            .map(|fd| match old.remove(&fd.root) {
                Some(mut r) => {
                    r.found = fd;
                    r
                }
                None => RepoState::new(fd),
            })
            .collect();
        v.scanned = true;
    }
    f.core.views.scm_publish(&f, conn, &view);
    // every repository's status (the list shows each one's branch and count), then the shown ones' graphs
    let all: Vec<PathBuf> = lock(&f.core.views.scms.views)
        .get(&(conn, view.clone()))
        .map(|v| v.repos.iter().map(|r| r.found.root.clone()).collect())
        .unwrap_or_default();
    reread(&f, conn, &view, Some(&all));
    drop(f);
    watch(front, conn, view, &all);
}

/// Watch the git dirs of ROOTS for CONN's VIEW and read again what changed, and every shown repository each
/// [`POLL`], until the view closes or the front goes.
fn watch(front: Weak<Front>, conn: u64, view: String, roots: &[PathBuf]) {
    let (tx, rx) = channel::<Heard>();
    let (htx, hrx) = channel::<PathBuf>();
    {
        let Some(f) = front.upgrade() else { return };
        if let Some(old) = lock(&f.core.views.scms.watches).insert((conn, view.clone()), tx.clone())
        {
            annall::done(old.send(Heard::Stop), "old send");
        }
    }
    // each git dir's events name the repository they belong to
    let dirs: Vec<(PathBuf, PathBuf, PathBuf)> = roots
        .iter()
        .filter_map(|r| git_dirs(r).map(|(g, c)| (r.clone(), g, c)))
        .collect();
    let owners: Vec<(PathBuf, PathBuf)> = dirs
        .iter()
        .flat_map(|(r, g, c)| [(g.clone(), r.clone()), (c.join("refs"), r.clone())])
        .collect();
    let poke = tx.clone();
    // each folder is a subscriber of the process's one OS watch (`eitri::watch`); the handles end with this function
    let heard_by = Arc::new(move |ev: eitri::watch::Event| {
        let p = &ev.path;
        if p.extension().is_some_and(|e| e == "lock") {
            return;
        }
        if let Some((_, root)) = owners.iter().find(|(d, _)| p.starts_with(d)) {
            annall::done(htx.send(root.clone()), "htx send");
            annall::done(poke.send(Heard::Changed), "poke send");
        }
    });
    let mut watches = Vec::new();
    for (_, g, c) in &dirs {
        let mut folders = vec![(g.clone(), false)];
        if c != g {
            folders.push((c.clone(), false));
        }
        folders.push((c.join("refs"), true));
        for (path, recursive) in folders {
            let heard_by = heard_by.clone();
            let spec = eitri::watch::Spec {
                path,
                kinds: eitri::watch::Kinds::CHANGES,
                recursive,
            };
            if let Ok(w) = eitri::watch::watch_with(spec, move |ev| heard_by(ev)) {
                watches.push(w);
            }
        }
    }
    loop {
        let heard = rx.recv_timeout(POLL);
        if matches!(heard, Ok(Heard::Stop) | Err(RecvTimeoutError::Disconnected)) {
            return;
        }
        // a burst settles before it is read
        stund::real::sleep_blocking(Duration::from_millis(80));
        let mut changed: BTreeSet<PathBuf> = hrx.try_iter().collect();
        for h in rx.try_iter() {
            if matches!(h, Heard::Stop) {
                return;
            }
        }
        changed.extend(hrx.try_iter());
        let Some(f) = front.upgrade() else { return };
        match heard {
            Ok(_) => {
                let roots: Vec<PathBuf> = changed.into_iter().collect();
                reread(&f, conn, &view, Some(&roots));
            }
            Err(_) => reread(&f, conn, &view, None),
        }
    }
}

/// `scm/subscribe`: the view shows P's folders' repositories; they are looked for and read on a thread.
pub fn subscribe(f: &Front, c: &Caller, p: Subscribe) -> Result<bool, Error> {
    let roots: Vec<PathBuf> = p.roots.iter().map(|r| PathBuf::from(r.as_str())).collect();
    if let Some(r) = roots.iter().find(|r| !r.is_dir()) {
        return Err(invalid("roots", &format!("not a folder: {}", r.display())));
    }
    let Some(front) = f.core.views.front_weak() else {
        return Err(invalid("view", "the hub is starting"));
    };
    let key = (c.conn_id, p.view.clone());
    let generation = {
        let mut views = lock(&f.core.views.scms.views);
        let v = views.entry(key).or_default();
        if v.roots != roots {
            v.scanned = false;
        }
        v.roots = roots;
        v.active = p.active.map(|a| PathBuf::from(a.as_str()));
        v.view_as = p.view_as;
        v.generation += 1;
        v.generation
    };
    f.core.views.scm_publish(f, c.conn_id, &p.view);
    let (conn, view) = (c.conn_id, p.view);
    saman::spawn_thread("scm-scan", move || scan(front, conn, view, generation))
        .map_err(|e| invalid("view", e.message()))?;
    Ok(true)
}

/// `scm/set`: a change to the view; what it needs read again is read on a thread.
pub fn set(f: &Front, c: &Caller, p: Set) -> Result<bool, Error> {
    let key = (c.conn_id, p.view.clone());
    let mut again: Vec<PathBuf> = Vec::new();
    let all = p.refresh;
    {
        let mut views = lock(&f.core.views.scms.views);
        let Some(v) = views.get_mut(&key) else {
            return Err(invalid(
                "view",
                "not a Source Control view (scm/subscribe first)",
            ));
        };
        if let Some(a) = p.active {
            let a = PathBuf::from(a.as_str());
            v.active = Some(a);
            if let Some(r) = v.active_repo() {
                again.push(r.to_path_buf());
            }
        }
        if let Some(s) = p.select {
            let root = PathBuf::from(s.root.as_str());
            v.chosen.insert(root.clone(), s.on);
            again.push(root);
        }
        if let Some(va) = p.view_as {
            v.view_as = va;
        }
        if let Some(t) = p.toggle {
            if !v.toggled.remove(&t) {
                v.toggled.insert(t.clone());
            }
            if let Some(root) = t.strip_prefix("graph\t") {
                again.push(PathBuf::from(root));
            }
        }
        if let Some(m) = p.more {
            let root = PathBuf::from(m.as_str());
            if let Some(r) = v.repo_mut(&root) {
                r.graph_limit += graph::PAGE;
                again.push(root);
            }
        }
    }
    f.core.views.scm_publish(f, c.conn_id, &p.view);
    if all || !again.is_empty() {
        let front = f.core.views.front_weak();
        let (conn, view) = (c.conn_id, p.view);
        saman::spawn_thread("ratatoskr:scm", move || {
            let Some(f) = front.and_then(|w| w.upgrade()) else {
                return;
            };
            reread(&f, conn, &view, (!all).then_some(again.as_slice()));
        })
        .unwrap();
    }
    Ok(true)
}

/// `scm/close`.
pub fn close(f: &Front, c: &Caller, p: ViewId) -> Result<bool, Error> {
    f.core.views.scms.stop(c.conn_id, &p.view);
    Ok(true)
}
