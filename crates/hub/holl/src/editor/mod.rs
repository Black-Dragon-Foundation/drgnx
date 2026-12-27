//! Agents in the editor's buffers (agent system part 3; `docs/develop/hub.md`, "The buffer view").
//!
//! - [`buffer_view`]: which views get a frame and when (pure).
//! - [`project`]: another worktree's agent mapped three-way onto the user's text (pure).
//! - [`ranges`]: who wrote each line, kept from the edit history's operations (pure).
//! - [`follow`]: the follow feed (docs/develop/hub.md, "The follow feed").
//!
//! The shell here keeps the views of every connection ([`Buffers`]), hears the presence model's changes, and builds a
//! frame for each view the core says is due: the agents in the file (from presence, with their identities and what
//! they are doing), the agents of the repository's other worktrees projected onto it, and the gutter (an agent's own
//! worktree: the lines its latest step snapshot changed against the base, the interim before the edit history; an edit
//! about to land: its pending lines; a projected agent: its lines and its conflicts with the user's). Nothing is built
//! for a file no view shows.

pub mod anchors;
pub mod buffer_view;
pub use einherjar::follow;
use laekr::{project, ranges};
pub use skyggna::marks;
pub mod proposals;

#[cfg(test)]
mod changed_tests;

use crate::dispatch::Caller;
use crate::front::Front;
use crate::work::presence::{self, RepoPath};
use buffer_view::{ViewEv, ViewOut, Views};
use runstav::methods::editor::{
    BufferAgent, BufferFrame, BufferUnwatch, BufferWatch, FollowParams, GutterKind, GutterRange,
    Projected, UnfollowParams,
};
use runstav::methods::work::PresenceMode;
use runstav::registry::Class;
use runstav::wire::Error;
use serde_json::json;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::time::Duration;

/// A view gets at most one frame per this much of the hub's clock.
pub const FRAME_EVERY: Duration = Duration::from_millis(50);

/// After the user changes a buffer, its frame waits for this much quiet.
pub const USER_QUIET: Duration = Duration::from_millis(300);

/// The editors' buffer views (see the module).
#[derive(Default)]
pub struct Buffers {
    views: Mutex<Views>,
    front: OnceLock<Weak<Front>>,
    /// Frame bodies built since the hub started (a test's count: an unwatched file builds none).
    built: AtomicU64,
    /// The worktrees' base texts, by (base tree, path).
    bases: Mutex<project::BaseCache>,
    /// Each watched file's latest body: the answer to a watch while the user types (it is built again after the
    /// quiet). Only files some view shows.
    last: Mutex<BTreeMap<String, Body>>,
    /// The symbol names found, by (file, hash of its text and the parser set's version, line): emptied when it holds [`SYMBOL_CACHE`].
    names: Arc<Mutex<SymbolNames>>,
}

/// Symbol names by (file, hash of its text, line); none where the line names no symbol.
type SymbolNames = BTreeMap<(String, u64, u32), Option<String>>;

/// The largest text whose symbols are looked for (the cap `search/symbol-at` has).
const SYMBOL_MAX: usize = 2_000_000;

/// How many symbol names are kept.
const SYMBOL_CACHE: usize = 512;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    saman::lock(m)
}

/// What a frame shows of one file.
#[derive(Clone)]
struct Body {
    agents: Vec<BufferAgent>,
    gutter: Vec<GutterRange>,
    proposals: Vec<runstav::methods::editor::Proposal>,
    approximate: Option<bool>,
    /// The version of the edit history's tracked buffer of the file (its last batch's); none when no buffer of it is
    /// tracked, and the frame then names the version the view's watch sent.
    doc_version: Option<u64>,
}

/// The keys a change of FILE names: the file, and `REPO:REL` (the same file in every worktree of its repository).
async fn keys(front: &Front, file: &str) -> Vec<String> {
    let mut keys = vec![file.to_string()];
    if let Some((rel, repo)) = front.core.presence.rel_and_repo(file).await {
        keys.push(format!("{repo}:{rel}"));
    }
    keys
}

impl Buffers {
    /// The front, kept once at the hub's start; the presence model's changes reach the views from then on.
    pub fn bind(self: &Arc<Self>, front: &Arc<Front>) {
        if self.front.set(Arc::downgrade(front)).is_ok() {
            let me = Arc::downgrade(self);
            front
                .core
                .presence
                .on_change(Arc::new(move |files: &[RepoPath]| {
                    if let Some(b) = me.upgrade() {
                        b.changed(files);
                    }
                }));
        }
    }

    fn front(&self) -> Option<Arc<Front>> {
        self.front.get().and_then(Weak::upgrade)
    }

    /// What is in FILES changed: the views showing them are due (nothing is done while no view is open). The keys of the
    /// files wait for their projects (the table, and git for a checkout it has not seen), so they are found in a task,
    /// never on the caller's thread: the presence model calls this from a runtime worker.
    pub fn changed(self: &Arc<Self>, files: &[RepoPath]) {
        if lock(&self.views).is_empty() {
            return;
        }
        let Some(front) = self.front() else { return };
        let (me, files) = (self.clone(), files.to_vec());
        crate::clock::spawn("editor:changed", async move {
            let mut keys: Vec<String> = Vec::new();
            for f in &files {
                keys.extend(self::keys(&front, f).await);
            }
            let outs = lock(&me.views).step(ViewEv::Changed { keys });
            me.perform(outs);
        });
    }

    /// The core's effects that are timers: the flush, a user change's quiet.
    fn perform(self: &Arc<Self>, outs: Vec<ViewOut>) {
        for o in outs {
            match o {
                ViewOut::Arm => {
                    let me = self.clone();
                    crate::clock::spawn("editor:flush", async move {
                        crate::clock::sleep(FRAME_EVERY).await;
                        me.flush().await;
                    });
                }
                ViewOut::Idle {
                    conn,
                    view,
                    generation,
                } => {
                    let me = self.clone();
                    crate::clock::spawn("editor:quiet", async move {
                        crate::clock::sleep(USER_QUIET).await;
                        let outs = lock(&me.views).step(ViewEv::UserIdle {
                            conn,
                            view,
                            generation,
                        });
                        me.perform(outs);
                    });
                }
                ViewOut::Full { .. } | ViewOut::Frame { .. } | ViewOut::NoView => {}
            }
        }
    }

    /// The due views' frames, each file built once, each to its own connection.
    async fn flush(self: &Arc<Self>) {
        let outs = lock(&self.views).step(ViewEv::Flush);
        let Some(front) = self.front() else { return };
        let mut bodies: BTreeMap<String, Body> = BTreeMap::new();
        for o in outs {
            let ViewOut::Frame {
                conn,
                view,
                file,
                version,
                base,
                doc_version,
            } = o
            else {
                continue;
            };
            if !bodies.contains_key(&file) {
                let b = self.body(&front, &file).await;
                bodies.insert(file.clone(), b);
            }
            let frame = frame_of(view, version, base, doc_version, &bodies[&file]);
            if !front.send_to(conn, "agent-buffer", json!(frame)) {
                self.gone(conn);
            }
        }
    }

    /// What a view of FILE shows now.
    async fn body(&self, front: &Front, file: &str) -> Body {
        self.built.fetch_add(1, Ordering::Relaxed);
        let now = crate::clock::wall_secs();
        let ids = &front.core.agents.identities;
        let handle = |s: &str| {
            ids.get(s)
                .map_or_else(|| "an agent".to_string(), |i| i.handle)
        };
        let entries: Vec<presence::Entry> = front
            .core
            .presence
            .now_in(&[file.to_string()])
            .into_iter()
            .flat_map(|(_, e)| e)
            .collect();
        let mut agents = Vec::new();
        let mut gutter = Vec::new();
        for e in &entries {
            let id = ids.get(&e.session);
            agents.push(BufferAgent {
                session: e.session.clone(),
                ordinal: id.as_ref().map(|i| i.ordinal),
                handle: id.map(|i| i.handle),
                mode: e.mode,
                line: e.line,
                line_end: e.line_end,
                col: e.col,
                source: e.source,
                live: e.live,
                projected: None,
                step_title: front.core.agents.doing(&e.session),
                plan_entry: None,
                pos: None,
                line_pos: None,
                end_pos: None,
                symbol: None,
            });
            if e.mode == PresenceMode::Pending
                && let Some(line) = e.line
            {
                gutter.push(GutterRange {
                    session: e.session.clone(),
                    kind: GutterKind::Pending,
                    start: line,
                    end: e.line_end.unwrap_or(line).max(line),
                    projected: None,
                    help: format!("{} · about to change", handle(&e.session)),
                    start_pos: None,
                    end_pos: None,
                });
            }
        }
        // the lines each agent wrote, from the edit history's operations where it holds the file: an agent's own
        // worktree, and a paired agent's writes in the user's checkout (in its identity: the user's side of every
        // projection, never a worktree agent's)
        let (kept, mirror, doc_version) = history_of(front, file).await;
        if let Some(by) = &kept {
            for (sid, r) in ranges::agent_lines(by) {
                gutter.push(GutterRange {
                    session: sid.clone(),
                    kind: GutterKind::Changed,
                    start: r.start,
                    end: r.end,
                    projected: None,
                    help: format!("{} · changed", handle(&sid)),
                    start_pos: None,
                    end_pos: None,
                });
            }
        }
        // an agent's own worktree the history does not hold: what its latest step snapshot changed against the base
        for s in front.core.agents.live_sessions() {
            if kept.is_some() {
                break;
            }
            let wt = s.worktree();
            let Ok(rel) = Path::new(file).strip_prefix(&wt) else {
                continue;
            };
            let rel = rel.to_string_lossy().into_owned();
            if let Ok(Some(c)) = crate::work::edits::changed_lines(front, &s.id, &rel).await {
                let help =
                    buffer_view::help_text(&handle(&s.id), Some(c.seq), c.at.unwrap_or(now), now);
                gutter.extend(c.ranges.into_iter().map(|(start, end)| GutterRange {
                    session: s.id.clone(),
                    kind: GutterKind::Changed,
                    start,
                    end,
                    projected: None,
                    help: help.clone(),
                    start_pos: None,
                    end_pos: None,
                }));
            }
        }
        let text = mirror.clone();
        let projected = self
            .projected(front, file, mirror, &mut agents, &mut gutter)
            .await;
        let mut gutter = buffer_view::merge_gutter(gutter);
        self.place(front, file, text, &mut agents, &mut gutter)
            .await;
        let proposals = self.proposals(front, file).await;
        let body = Body {
            agents,
            gutter,
            proposals,
            // the user's text read from disk (no tracked buffer): approximate
            approximate: projected
                .is_some_and(project::UserSource::approximate)
                .then_some(true),
            doc_version,
        };
        lock(&self.last).insert(file.to_string(), body.clone());
        body
    }

    /// What the sessions working in their own worktrees changed in FILE, as proposals; a paired session's writes are
    /// in the buffer already.
    async fn proposals(
        &self,
        front: &Front,
        file: &str,
    ) -> Vec<runstav::methods::editor::Proposal> {
        let at = PathBuf::from(file);
        let Some(top) = crate::clock::blocking(move |b| presence::checkout_top(b, &at))
            .await
            .ok()
            .flatten()
        else {
            return Vec::new();
        };
        let Ok(rel) = Path::new(file).strip_prefix(&top) else {
            return Vec::new();
        };
        let rel = rel.to_string_lossy().into_owned();
        let mut found = Vec::new();
        for s in front.core.agents.live_sessions() {
            if s.worktree() == top {
                continue;
            }
            let paired = front.pair.paired_now(&s.id).unwrap_or(false);
            if paired {
                continue;
            }
            if let Ok(diff) = crate::work::edits::diff_of(front, &s.id, &rel).await
                && !diff.is_empty()
            {
                found.push((s.id.clone(), paired, diff));
            }
        }
        let mut out = proposals::for_sessions(&found);
        // which record wrote each hunk, and the reason it recorded
        let mut records = Vec::new();
        for (sid, _, _) in &found {
            records.extend(
                crate::work::edits::record_hunks(front, sid)
                    .await
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|r| r.path == rel)
                    .map(|r| (sid.clone(), r)),
            );
        }
        let decisions: Vec<String> = records
            .iter()
            .filter_map(|(_, r)| r.decision.clone())
            .collect();
        let reasons = crate::work::changes::reasons(front, decisions).await;
        for sid in found.iter().map(|(s, _, _)| s) {
            let mine: Vec<_> = records
                .iter()
                .filter(|(s, _)| s == sid)
                .map(|(_, r)| r.clone())
                .collect();
            let at: Vec<usize> = (0..out.len()).filter(|i| out[*i].session == *sid).collect();
            let mut slice: Vec<_> = at.iter().map(|i| out[*i].clone()).collect();
            proposals::annotate(&mut slice, &mine, &reasons);
            for (i, p) in at.into_iter().zip(slice) {
                out[i] = p;
            }
        }
        out
    }

    /// Give AGENTS and GUTTER the buffer positions of their lines and each agent its symbol, in TEXT (the edit
    /// history's mirror of the buffer, else the file on disk): the editor moves overlays to positions and counts no
    /// line.  Nothing for a text over the marks' limit (`marks::Lines::of`).  Symbols come from hrafn's outline of the
    /// text, kept per (file, text, line).
    async fn place(
        &self,
        front: &Front,
        file: &str,
        text: Option<String>,
        agents: &mut [BufferAgent],
        gutter: &mut [GutterRange],
    ) {
        if !agents.iter().any(|a| a.line.is_some()) && gutter.is_empty() {
            return;
        }
        let names = self.names.clone();
        let file = file.to_string();
        // the names are the set's: kept under its version, so a new set misses
        let set = front.search.parsers().current();
        let (mut a, mut g) = (agents.to_vec(), gutter.to_vec());
        let placed = crate::clock::blocking(move |b| {
            let text = match text {
                Some(t) => t,
                None => read_capped(b, Path::new(&file))?,
            };
            let lines = marks::Lines::of(&text)?;
            let key = {
                use std::hash::{Hash, Hasher};
                let mut h = std::collections::hash_map::DefaultHasher::new();
                set.version().hash(&mut h);
                text.hash(&mut h);
                h.finish()
            };
            marks::place(&mut a, &mut g, &lines, &mut |line| {
                if text.len() > SYMBOL_MAX {
                    return None;
                }
                let k = (file.clone(), key, line);
                if let Some(n) = lock(&names).get(&k) {
                    return n.clone();
                }
                let n = hrafn::chunk::symbol_at_line(b, &set, &file, &text, line);
                let mut cache = lock(&names);
                if cache.len() >= SYMBOL_CACHE {
                    cache.clear();
                }
                cache.insert(k, n.clone());
                n
            });
            Some((a, g))
        })
        .await;
        if let Ok(Some((a, g))) = placed {
            agents.clone_from_slice(&a);
            gutter.clone_from_slice(&g);
        }
    }

    /// The agents of FILE's repository working in its other worktrees, mapped three-way onto FILE (see
    /// [`project`]): pushed to AGENTS (those with an entry in their copy of the file) and GUTTER (their lines and
    /// their conflicts with the user's). The user's text is MIRROR (the edit history's, of a tracked buffer) or the
    /// file on disk. Where the user's text came from when any agent changed or is in the file.
    async fn projected(
        &self,
        front: &Front,
        file: &str,
        mirror: Option<String>,
        agents: &mut Vec<BufferAgent>,
        gutter: &mut Vec<GutterRange>,
    ) -> Option<project::UserSource> {
        let (rel, repo) = front.core.presence.rel_and_repo(file).await?;
        let ids = &front.core.agents.identities;
        let sessions: Vec<(String, std::path::PathBuf)> = front
            .core
            .agents
            .live_sessions()
            .iter()
            .map(|s| (s.id.clone(), s.worktree()))
            .collect();
        if sessions.is_empty() {
            return None;
        }
        // the checkouts, from their `.git` entries: the user's, and each session's when it is another of the repository
        let user_file = file.to_string();
        let Ok((user_top, tops)) = saman::blocking::FS
            .run("editor:checkouts", move |b| {
                let user_top = presence::checkout_top(b, Path::new(&user_file));
                let tops: Vec<(String, std::path::PathBuf)> = sessions
                    .into_iter()
                    .filter_map(|(sid, wt)| {
                        Some((sid, presence::checkout_top(b, &wt.join(".git"))?))
                    })
                    .collect();
                (user_top, tops)
            })
            .await
        else {
            return None;
        };
        // each checkout's project, from the table (and git for one the table has not seen): the lookups wait for them
        let mut others: Vec<(String, std::path::PathBuf)> = Vec::new();
        for (sid, top) in tops {
            if front.core.presence.repo_of(&top).await.as_deref() == Some(repo.as_str()) {
                others.push((sid, top));
            }
        }
        let mut mirror = mirror;
        let mut user: Option<(Arc<str>, project::UserSource)> = None;
        let mut any = None;
        for (sid, top) in others {
            if Some(&top) == user_top.as_ref() {
                continue;
            }
            let theirs = presence::true_name_async(&top.join(&rel).to_string_lossy()).await;
            let entry = front
                .core
                .presence
                .now_in(std::slice::from_ref(&theirs))
                .into_iter()
                .flat_map(|(_, e)| e)
                .find(|e| e.session == sid);
            let Ok((root, wt, tree)) = crate::work::edits::base_of(front, &sid).await else {
                continue;
            };
            let cached = lock(&self.bases).get_or(&tree, &rel, || None);
            let base = match cached {
                Some(b) => b,
                None => {
                    let (t, p) = (tree.clone(), rel.clone());
                    // not in the base: a new file
                    let text = crate::clock::blocking(move |b| {
                        crate::work::edits::file_blob(b, &root, &wt, &t, &p)
                            .map(|b| String::from_utf8_lossy(&b).into_owned())
                            .unwrap_or_default()
                    })
                    .await
                    .unwrap_or_default();
                    lock(&self.bases)
                        .get_or(&tree, &rel, || Some(text))
                        .unwrap_or_else(|| Arc::from(""))
                }
            };
            if user.is_none() {
                let (path, m) = (file.to_string(), mirror.take());
                user = crate::clock::blocking(move |b| {
                    project::user_text(m, || read_capped(b, Path::new(&path)))
                })
                .await
                .ok()
                .flatten()
                .map(|(t, s)| (Arc::from(t), s));
            }
            let Some((user_text, source)) = user.clone() else {
                return any;
            };
            let cursor = entry
                .as_ref()
                .and_then(|e| e.line)
                .map(|line| project::Pos { line });
            let has_entry = entry.is_some();
            let Ok(Some(p)) = crate::clock::blocking(move |b| {
                let agent = read_capped(b, Path::new(&theirs))?;
                if !has_entry && agent == *base {
                    return None;
                }
                Some(project::project(&base, &agent, &user_text, cursor))
            })
            .await
            else {
                continue;
            };
            any = Some(source);
            let label = top
                .file_name()
                .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
            let projected = Some(Projected {
                worktree_label: label.clone(),
            });
            let who = ids
                .get(&sid)
                .map_or_else(|| "an agent".to_string(), |i| i.handle);
            if let Some(e) = entry {
                let id = ids.get(&sid);
                agents.push(BufferAgent {
                    session: sid.clone(),
                    ordinal: id.as_ref().map(|i| i.ordinal),
                    handle: id.map(|i| i.handle),
                    mode: e.mode,
                    line: p.cursor_on_user,
                    line_end: None,
                    col: None,
                    source: e.source,
                    live: e.live,
                    projected: projected.clone(),
                    step_title: front.core.agents.doing(&sid),
                    plan_entry: None,
                    pos: None,
                    line_pos: None,
                    end_pos: None,
                    symbol: None,
                });
            }
            let ranges = |rs: Vec<project::LineRange>, kind: GutterKind, help: String| {
                rs.into_iter()
                    .map(|r| GutterRange {
                        session: sid.clone(),
                        kind,
                        start: r.start,
                        end: r.end,
                        projected: projected.clone(),
                        help: help.clone(),
                        start_pos: None,
                        end_pos: None,
                    })
                    .collect::<Vec<_>>()
            };
            gutter.extend(ranges(
                p.agent_ranges,
                GutterKind::Changed,
                format!("{who} · changed in {label} (projected)"),
            ));
            gutter.extend(ranges(
                p.conflicts,
                GutterKind::Conflict,
                format!("{who} · changed in {label}, where you changed it too (projected)"),
            ));
        }
        any
    }

    /// Forget the latest bodies of files no view shows.
    fn prune(&self) {
        let shown = lock(&self.views).files();
        lock(&self.last).retain(|f, _| shown.contains(f));
    }

    /// Connection CONN is gone: its views with it.
    pub fn gone(&self, conn: u64) {
        lock(&self.views).step(ViewEv::Gone { conn });
        self.prune();
    }

    /// The views open now, and the frame bodies built so far.
    pub fn counts(&self) -> (usize, u64) {
        (lock(&self.views).len(), self.built.load(Ordering::Relaxed))
    }
}

/// The streams and the trunk's branch FILE (an absolute path) is in, when its project is open there, and its path in it.
async fn stream_of(
    front: &Front,
    file: &str,
) -> Option<(Arc<laekr::streams::Service>, spor::RepoBranch, String)> {
    // the checkout is found on disk (its `.git`), on a blocking thread
    let at = PathBuf::from(file);
    let top = crate::clock::blocking(move |b| presence::checkout_top(b, &at))
        .await
        .ok()??;
    let rel = Path::new(file)
        .strip_prefix(&top)
        .ok()?
        .to_string_lossy()
        .into_owned();
    let svc = laekr::streams::service_of(front)?;
    let branch = svc
        .repo_branch_at(&top)
        .await
        .filter(|_| svc.opened_branch(&top).is_some())?;
    Some((svc, branch, rel))
}

/// What the streams hold of FILE, when its project is open there: the lines each author wrote, the text of the editor's
/// buffer of it (its journal is taken into the trunk) and the trunk's version.
async fn history_of(
    front: &Front,
    file: &str,
) -> (Option<ranges::LinesBy>, Option<String>, Option<u64>) {
    let Some((svc, branch, rel)) = stream_of(front, file).await else {
        return (None, None, None);
    };
    match svc
        .call(move |b, st| laekr::streams::work::buffer_of(b, st, &branch, &rel))
        .await
    {
        Ok(Ok(Some(b))) => (Some(b.by), Some(b.text), Some(b.version)),
        _ => (None, None, None),
    }
}

/// The lines of FILE (an absolute path) as the buffer positions of the editor's buffer of it (the trunk's text); none when
/// the streams hold no such file or its text is over the marks' limit (`marks::Lines::of`).
pub(crate) async fn mirror_lines(front: &Front, file: &str) -> Option<marks::Lines> {
    let (svc, branch, rel) = stream_of(front, file).await?;
    let buffer = svc
        .call(move |b, st| laekr::streams::work::buffer_of(b, st, &branch, &rel))
        .await
        .ok()?
        .ok()??;
    marks::Lines::of(&buffer.text)
}

/// FILE's text, CRLF and all; none past [`crate::work::detail::EDIT_TEXT_MAX`] bytes, empty when it is not there.
fn read_capped(b2: &saman::Blocking, file: &Path) -> Option<String> {
    match eitri::fs::metadata(b2, file) {
        Ok(m) if m.len() > crate::work::detail::EDIT_TEXT_MAX => None,
        Ok(_) => eitri::fs::read(b2, file)
            .ok()
            .map(|b| String::from_utf8_lossy(&b).into_owned()),
        Err(_) => Some(String::new()),
    }
}

fn frame_of(
    view: String,
    version: u64,
    base: u64,
    doc_version: Option<u64>,
    b: &Body,
) -> BufferFrame {
    BufferFrame {
        view,
        version,
        base,
        doc_version: b.doc_version.or(doc_version),
        approximate: b.approximate,
        agents: b.agents.clone(),
        gutter: b.gutter.clone(),
        proposals: b.proposals.clone(),
    }
}

/// `agents/buffer/watch`.
pub async fn watch(f: &Front, c: &Caller, p: BufferWatch) -> Result<BufferFrame, Error> {
    let b = f.core.buffers.clone();
    let file = presence::true_name_async(&p.file).await;
    // the keys wait for the file's project: found before the views' lock is taken
    let keys = keys(f, &file).await;
    let outs = lock(&b.views).step(ViewEv::Watch {
        conn: c.conn_id,
        view: p.view.clone(),
        file: file.clone(),
        keys,
        doc_version: p.doc_version,
    });
    // the user is typing: the frame already built answers, and the file is projected again after the quiet
    let typing = outs.iter().any(|o| matches!(o, ViewOut::Idle { .. }));
    let mut answer = None;
    let mut rest = Vec::new();
    for o in outs {
        match o {
            ViewOut::Full {
                view,
                version,
                doc_version,
                ..
            } => {
                let kept = if typing {
                    lock(&b.last).get(&file).cloned()
                } else {
                    None
                };
                let body = match kept {
                    Some(k) => k,
                    None => b.body(f, &file).await,
                };
                answer = Some(frame_of(view, version, 0, doc_version, &body));
            }
            other => rest.push(other),
        }
    }
    b.perform(rest);
    answer.ok_or_else(|| crate::runner::invalid("the view was not opened"))
}

/// `agents/buffer/unwatch`.
pub fn unwatch(f: &Front, c: &Caller, p: BufferUnwatch) -> Result<bool, Error> {
    let outs = lock(&f.core.buffers.views).step(ViewEv::Unwatch {
        conn: c.conn_id,
        view: p.view,
    });
    f.core.buffers.prune();
    Ok(!outs.contains(&ViewOut::NoView))
}

/// `agents/follow`: the connection's view follows a session (the user's).
pub fn follow(f: &Front, c: &Caller, p: FollowParams) -> Result<bool, Error> {
    if c.class != Class::User {
        return Err(crate::agents::session::refuse(
            "only the user follows an agent",
        ));
    }
    f.core.agents.find_process(p.session.as_str())?;
    f.follows
        .follow(c.conn_id, p.view.0, p.session.as_str().to_string());
    Ok(true)
}

/// `agents/unfollow`: the connection's view follows nothing any more.
pub fn unfollow(f: &Front, c: &Caller, p: UnfollowParams) -> Result<bool, Error> {
    Ok(f.follows.unfollow(c.conn_id, p.view.0))
}
