//! The timeline (Task 19; `docs/develop/hub.md`, "The timeline"): every step of every session classified from the
//! hub's stamps (`think`, `tool`, `user-wait`, `job-wait`, `machine-queue`, `paused`, `stalled`), written to the
//! `step` table with its anchors (message id, turn id, decision log version, step snapshot: a tree in the worktree's
//! shadow repository, `refs/drgnx/s/<sid>/<seq>`), the `agent-step` event, and `timeline/get`.
//!
//! The classifier itself is in `einherjar::session` (it sees the updates as they arrive: text between tool
//! calls is `think`, a tool call runs from `in_progress` to `completed`, a permission request is `user-wait` because
//! the hub answers it, a paused session is `paused`); this module reads the table back and takes the snapshots.

pub mod effects;

use crate::dispatch::Caller;
use crate::host::Host;
use eykt::snapshot;
use norn::read::steps as table;
use runstav::methods::matrix::{Limit, Unit};
use runstav::methods::timeline::{
    ClassSecs, Rollup, Scope, Slots, Step, StepClass, Timeline as TimelineAnswer, TimelineParams,
    Tokens,
};
use runstav::wire::{Error, ErrorCode};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// The most steps one `timeline/get` answers.
const PAGE: i64 = 500;

/// The step a rewind or a fork goes back to: step SEQ of hub session SID.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub sid: String,
    pub seq: i64,
}

/// The snapshots' shared state: what the cap last left no room for, the sessions that finished (oldest first), and the
/// sessions whose snapshots the cap removed (kept as a marker file per session in the checkpoints' folder, so a restart
/// of the hub still knows).
#[derive(Default)]
pub struct SnapState {
    /// The size at the last prune that found no room, and how many sessions had finished then. No kept "stopped": each
    /// take compares them with the cap and the sessions of now ([`SnapState::full`]).
    over: Mutex<Option<(u64, usize)>>,
    sizes: Mutex<snapshot::Sizes>,
    finished: Mutex<Vec<String>>,
    pruned: Mutex<BTreeSet<String>>,
    root: std::sync::OnceLock<PathBuf>,
    editors: std::sync::OnceLock<Arc<crate::settings::agents::Editors>>,
}

impl SnapState {
    /// WHAT of SID was not taken. A take that a cleanup kept out too long is told to the user too: that state has no
    /// copy.
    fn not_taken(&self, sid: &str, what: &str, e: &villa::Error) {
        tracing::warn!(sid, "{what} not taken: {e}");
        if e.kind() != villa::Kind::Timeout {
            return;
        }
        if let Some(editors) = self.editors.get() {
            editors.broadcast(
                "notice",
                serde_json::json!({
                    "source": "agents", "level": "warning", "key": "agents-snapshot-missed",
                    "life": "session",
                    "text": "A state of an agent's files has no copy: the cleanup of the checkpoints took too long. \
                             The files are as the agent left them, but the timeline cannot bring this state back.",
                }),
            );
        }
    }

    /// Whether there is no room under CAP for a copy now: the size of the last prune is over it, and no session has
    /// finished since, whose copies could go.
    fn full(&self, cap: u64) -> bool {
        let over = *saman::lock(&self.over);
        over.is_some_and(|(size, finished)| {
            size > cap && saman::lock(&self.finished).len() == finished
        })
    }

    /// The checkpoints' folder, where the markers are (the first one told stays).
    fn attach(&self, root: &Path) {
        annall::done(self.root.set(root.to_path_buf()), "timeline");
    }

    fn marker(&self, sid: &str) -> Option<PathBuf> {
        Some(self.root.get()?.join("pruned").join(snapshot::safe(sid)))
    }

    /// GONE's snapshots were removed at the cap.
    fn pruned(&self, b: &saman::Blocking, gone: &[String]) {
        saman::lock(&self.pruned).extend(gone.iter().cloned());
        for sid in gone {
            if let Some(m) = self.marker(sid) {
                let made = m
                    .parent()
                    .map(|p| eitri::fs::create_dir_all(b, p))
                    .transpose();
                if let Err(e) = made.and_then(|_| eitri::fs::write(b, &m, b"")) {
                    tracing::warn!(sid, "the pruned mark was not kept: {e}");
                }
            }
        }
    }

    fn is_pruned(&self, b: &saman::Blocking, sid: &str) -> bool {
        saman::lock(&self.pruned).contains(sid)
            || self.marker(sid).is_some_and(|m| eitri::fs::present(b, &m))
    }

    /// [`SnapState::is_pruned`] for an async caller.
    async fn is_pruned_async(&self, sid: &str) -> bool {
        if saman::lock(&self.pruned).contains(sid) {
            return true;
        }
        match self.marker(sid) {
            Some(m) => eitri::fs::present_async(m).await,
            None => false,
        }
    }
}

/// The timeline's state (one per hub).
#[derive(Default)]
pub struct Timeline {
    state: Arc<SnapState>,
}

impl Timeline {
    /// Step row S as the wire has it: `revertible` while it has an edit history record and its session's
    /// checkpoints are kept.
    pub fn wire(&self, b: &saman::Blocking, s: table::Step) -> Step {
        let mut w = step_of(s);
        w.revertible &= !self.state.is_pruned(b, &w.session);
        w
    }

    /// [`Timeline::wire`] for a hub whose checkpoints' folder is known: the sessions pruned before a restart are read.
    pub fn wire_for(&self, b: &saman::Blocking, front: &dyn Host, s: table::Step) -> Step {
        if let Some(d) = front.dirs().get() {
            self.state.attach(&d.hub.join("checkpoints"));
        }
        self.wire(b, s)
    }

    /// [`Timeline::wire_for`] for an async caller.
    pub async fn wire_for_async(&self, front: &dyn Host, s: table::Step) -> Step {
        if let Some(d) = front.dirs().get() {
            self.state.attach(&d.hub.join("checkpoints"));
        }
        let mut w = step_of(s);
        w.revertible &= !self.state.is_pruned_async(&w.session).await;
        w
    }

    /// SID's task is done: its snapshots may go when the cap needs room.
    pub fn session_finished(&self, sid: &str) {
        let mut f = saman::lock(&self.state.finished);
        if !f.iter().any(|s| s == sid) {
            f.push(sid.to_string());
        }
    }
}

/// An edit step's checkpoint, taken once: by the step writer when it writes the step's anchors, or by the session
/// before it serves the agent's next write, whichever comes first ([`Snap::before_write`]).  The writer takes its turn
/// of the cell while it takes its own, so no write is served meanwhile: each takes its turn on a blocking thread, for the
/// whole of its snapshot, and never across an await. The cell's mark is locked for a short look or change only.
#[derive(Clone, Debug, Default)]
pub struct EditCell(Arc<Inner>);

#[derive(Debug, Default)]
struct Inner {
    mark: std::sync::Mutex<Mark>,
    /// The turn of whoever takes a tree for the cell.
    step: saman::Serial,
}

#[derive(Debug, Default)]
enum Mark {
    /// Nobody took it yet.
    #[default]
    Open,
    /// The tree before a later write (held by its ref until the writer keeps it).
    Before(String),
    /// Its state was not taken in time: a tree taken now would hold a later write.
    Missed,
    /// The writer is done with it.
    Done,
}

impl EditCell {
    /// The writer is done with it: nothing more to take.
    pub fn is_done(&self) -> bool {
        self.0
            .mark
            .try_lock()
            .is_ok_and(|m| matches!(*m, Mark::Done))
    }

    /// The tree before a later write, for [`Snap::before_write`]: GIVEN (the tree of an earlier cell of the same call) or
    /// the one MAKE takes, kept in the cell, when nobody took it yet; GIVEN again when the cell is taken or done. The
    /// cell's mark is locked for a look and for the change, never across MAKE (a snapshot of the worktree).
    fn take_before(
        &self,
        b: &saman::Blocking,
        given: Option<String>,
        make: impl FnOnce(&saman::Blocking) -> villa::Result<String>,
    ) -> villa::Result<Option<String>> {
        let _turn = self.0.step.enter(b);
        if !matches!(*saman::lock(&self.0.mark), Mark::Open) {
            return Ok(given);
        }
        let t = match given {
            Some(t) => t,
            None => match make(b) {
                Ok(t) => t,
                Err(e) => {
                    // a take that waited too long: no later tree may stand for this state
                    if e.kind() == villa::Kind::Timeout {
                        self.miss();
                    }
                    return Err(e);
                }
            },
        };
        let mut m = saman::lock(&self.0.mark);
        if matches!(*m, Mark::Open) {
            *m = Mark::Before(t.clone());
        }
        Ok(Some(t))
    }

    /// The writer takes the cell: what it held; the cell is done from now on.
    fn finish(&self) -> Mark {
        std::mem::replace(&mut *saman::lock(&self.0.mark), Mark::Done)
    }

    /// The state of an open cell was not taken in time: its step has no copy.
    fn miss(&self) {
        let mut m = saman::lock(&self.0.mark);
        if matches!(*m, Mark::Open) {
            *m = Mark::Missed;
        }
    }

    /// Its step's row was never written, so no step keeps a tree taken for it: none is taken from now on.  A tree
    /// taken already stays held by its ref (the edit steps closed before one write share it) until the session's refs
    /// are pruned.
    pub async fn close(&self) {
        *saman::lock(&self.0.mark) = Mark::Done;
    }
}

/// What a session needs to take its snapshots: the shadow repositories' folder, the cap (read at every use, so a
/// change applies at once) and the shared state.
#[derive(Clone)]
pub struct Snap {
    root: snapshot::Checkpoints,
    state: Arc<SnapState>,
    settings: Arc<crate::settings::Settings>,
}

impl Snap {
    /// None until the store's folders are known (a front without a state folder takes no snapshots).
    pub fn of(front: &dyn Host) -> Option<Snap> {
        let dirs = front.dirs().get()?;
        let root = dirs.checkpoints.clone();
        front.timelines().state.attach(&root);
        annall::done(
            front.timelines().state.editors.set(front.editors().clone()),
            "timeline",
        );
        Some(Snap {
            root,
            state: front.timelines().state.clone(),
            settings: front.settings().clone(),
        })
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn for_test(root: PathBuf, settings: Arc<crate::settings::Settings>) -> Snap {
        Snap {
            root: snapshot::Checkpoints::unguarded(root),
            state: Arc::default(),
            settings,
        }
    }

    /// A tree of WORKTREE as it is before SID's turn reaches its agent: the checkpoint of the turn's first step, which
    /// [`Snap::after_edit`] keeps once that step is written.  Taken before the prompt goes, so nothing the agent does
    /// in the turn is in it.
    pub async fn before_turn(&self, sid: &str, worktree: &Path) -> Option<String> {
        if self.full() {
            return None;
        }
        let (root, wt, sid_) = (self.root.clone(), worktree.to_path_buf(), sid.to_string());
        crate::clock::blocking(move |b| snapshot::turn_tree(b, &root, &wt, &sid_))
            .await
            .ok()?
            .map_err(|e| self.state.not_taken(sid, "turn snapshot", &e))
            .ok()
    }

    /// Whether there is no room for a copy, with the cap of now.
    fn full(&self) -> bool {
        let cap = self.settings.current().loaded.values.agents_checkpoint_cap;
        self.state.full(cap)
    }

    /// The folder of the checkpoints.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The tree of WORKTREE as it is now, held for SID until its refs are pruned, and the folder of the checkpoints it
    /// is in: taken before a call that may write runs. None when snapshots are stopped or git does not answer.
    pub async fn call_tree(&self, sid: &str, worktree: &Path) -> Option<(PathBuf, String)> {
        if self.full() {
            return None;
        }
        let (root, wt, sid_) = (self.root.clone(), worktree.to_path_buf(), sid.to_string());
        let tree =
            crate::clock::blocking(move |b| snapshot::write_tree_before(b, &root, &wt, &sid_))
                .await
                .ok()?
                .map_err(|e| self.state.not_taken(sid, "the tree before a call", &e))
                .ok()?;
        Some((self.root.to_path_buf(), tree))
    }

    /// The tree of WORKTREE before SID's agent's next write is served, kept in CELLS (edit steps closed before the write
    /// whose checkpoints nobody took yet): one tree for all of them, taken only when one is still open.  A cell the
    /// writer holds is waited for, since the writer takes the tree then.
    pub async fn before_write(&self, sid: &str, worktree: &Path, cells: Vec<EditCell>) {
        if self.full() {
            return;
        }
        let mut tree: Option<String> = None;
        let mut cells = cells.into_iter();
        while let Some(c) = cells.next() {
            // the cell is taken on the blocking thread, for the whole of the snapshot: the writer that holds it is waited for
            let (root, wt, sid_, given) = (
                self.root.clone(),
                worktree.to_path_buf(),
                sid.to_string(),
                tree.take(),
            );
            match crate::clock::blocking(move |b| -> villa::Result<Option<String>> {
                c.take_before(b, given, |b| {
                    snapshot::write_tree_before(b, &root, &wt, &sid_)
                })
            })
            .await
            {
                Ok(Ok(t)) => tree = t,
                // the write goes on: only the copy of this state is missing
                Ok(Err(e)) => {
                    self.state.not_taken(sid, "the tree before a write", &e);
                    if e.kind() == villa::Kind::Timeout {
                        cells.for_each(|c| c.miss());
                    }
                    return;
                }
                Err(_) => return,
            }
        }
    }

    /// A tree of WORKTREE after a completed edit (step SEQ of SID), or TURN (the [`Snap::before_turn`] tree of the
    /// turn's first step) kept as that step's; its id.  An edit step's CELL gives the tree taken before the agent's next
    /// write when there is one ([`Snap::before_write`]), else the tree is taken now, with the cell held so no write is
    /// served meanwhile.  Over the cap, the oldest finished sessions' refs go first; with none left, snapshots stop and
    /// the editors get one notice.
    pub async fn after_edit(
        &self,
        sid: &str,
        worktree: &Path,
        seq: u64,
        (turn, cell): (Option<&str>, Option<&EditCell>),
        editors: &crate::settings::agents::Editors,
    ) -> Option<String> {
        let stopped = self.full();
        let (root, wt, sid_, turn, cell) = (
            self.root.clone(),
            worktree.to_path_buf(),
            sid.to_string(),
            turn.map(str::to_string),
            cell.cloned(),
        );
        // the cell is taken on the blocking thread, for the whole of the snapshot: no write is served meanwhile (the
        // writer's own tree is the one the step keeps, so the cell is done whatever comes of it)
        let tree = crate::clock::blocking(move |b| {
            // the cell's turn for the whole of the snapshot: no write is served meanwhile
            let _turn = cell.as_ref().map(|c| c.0.step.enter(b));
            let before = match cell.as_ref().map(EditCell::finish) {
                Some(Mark::Missed) => return None,
                Some(Mark::Before(t)) => Some(t),
                _ => None,
            };
            if stopped {
                return None;
            }
            Some(match (before, turn) {
                (Some(t), _) => snapshot::put_write_tree(b, &root, &wt, &sid_, seq, &t).map(|()| t),
                (None, Some(t)) => {
                    snapshot::put_turn_tree(b, &root, &wt, &sid_, seq, &t).map(|()| t)
                }
                (None, None) => snapshot::take(b, &root, &wt, &sid_, seq, &[]),
            })
        })
        .await
        .ok()??
        .map_err(|e| self.state.not_taken(sid, "snapshot", &e))
        .ok()?;
        let cap = self.settings.current().loaded.values.agents_checkpoint_cap;
        let (root, finished) = (self.root.clone(), saman::lock(&self.state.finished).clone());
        let state = Arc::clone(&self.state);
        let pruned = crate::clock::blocking(move |b| {
            let repos: Vec<PathBuf> = eitri::fs::read_dir(b, &root)
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x == "git"))
                .collect();
            // taken out for the measure and the collection, which wait for the disk and for git: no one waits on the lock
            let mut sizes = std::mem::take(&mut *saman::lock(&state.sizes));
            let pruned = snapshot::prune(b, &mut sizes, &repos, cap, &finished);
            if let snapshot::Pruned::Freed(gone) = &pruned {
                state.pruned(b, gone);
            }
            let over =
                (pruned == snapshot::Pruned::Stop).then(|| (sizes.of(b, &repos), finished.len()));
            *saman::lock(&state.sizes) = sizes;
            // told once, when the room goes
            let was = std::mem::replace(&mut *saman::lock(&state.over), over);
            over.is_some() && was.is_none()
        })
        .await
        .ok()?;
        if pruned {
            editors.broadcast(
                "notice",
                serde_json::json!({
                    "source": "agents", "level": "warning", "key": "agents-checkpoint-cap",
                    "life": "session",
                    "text": "Agents' steps get no copy to go back to: the copies reached agents.checkpoint-cap and \
                             no session has ended whose copies could go. Raise the setting, or end a session.",
                }),
            );
        }
        Some(tree)
    }

    /// The step snapshot of WORKTREE when the user's hold on SID's wheel began: the base the give measures from.
    pub async fn wheel_held(&self, sid: &str, worktree: &Path) -> Option<String> {
        let (root, wt, sid_) = (self.root.clone(), worktree.to_path_buf(), sid.to_string());
        crate::clock::blocking(move |b| snapshot::take_held(b, &root, &wt, &sid_))
            .await
            .ok()?
            .map_err(|e| self.state.not_taken(sid, "wheel snapshot", &e))
            .ok()
    }

    /// What changed in WORKTREE since BASE (the snapshot at the hold), as a unified diff.
    pub async fn changes_since(&self, sid: &str, worktree: &Path, base: &str) -> Option<String> {
        let (root, wt, sid_, base) = (
            self.root.clone(),
            worktree.to_path_buf(),
            sid.to_string(),
            base.to_string(),
        );
        crate::clock::blocking(move |b| snapshot::diff_now(b, &root, &wt, &sid_, &base))
            .await
            .ok()?
            .map_err(|e| tracing::warn!(sid, "the changes since the hold not read: {e}"))
            .ok()
    }
}

fn internal(e: impl std::fmt::Display) -> Error {
    Error::new(ErrorCode::Internal, format!("timeline/get: {e}"))
}

fn unit_of(name: &str) -> Option<Unit> {
    serde_json::from_value(serde_json::json!(name)).ok()
}

fn class_of(c: norn::write::steps::StepClass) -> StepClass {
    serde_json::from_value(serde_json::json!(c.as_str())).unwrap_or(StepClass::Think)
}

/// Step row S as the wire has it, without the checkpoints' state: [`Timeline::wire`] adds it.
fn step_of(s: table::Step) -> Step {
    let plain = |v: String, p: &str| v.strip_prefix(p).map(str::to_string).unwrap_or(v);
    Step {
        id: s.id,
        session: plain(s.session, "session:"),
        task: s.task,
        plan: s.plan,
        project: s.project,
        agent: s.agent.map(|a| plain(a, "agent:")),
        provider: s.provider,
        seq: s.seq as u64,
        class: class_of(s.class),
        start: s.start,
        end: s.end,
        tool: s.tool,
        tool_kind: s.tool_kind,
        message_id: s.message_id,
        turn_id: s.turn_id,
        snapshot: s.snapshot,
        log_version: s.log_version.map(|v| v as u64),
        tokens_in: Some(s.tokens_in as u64),
        tokens_out: Some(s.tokens_out as u64),
        cache_read: Some(s.cache_read as u64),
        cache_write: Some(s.cache_write as u64),
        cost: s.cost,
        cost_unit: s.cost_unit.as_deref().and_then(unit_of),
        detail: None,
        machine: s.machine,
        slots: s.slots_used.zip(s.slots_total).map(|(used, total)| Slots {
            used: used as u32,
            total: total as u32,
        }),
        acp: s.acp,
        head: s.head,
        revertible: s.history_op.is_some(),
        call: None,
        history_op: s.history_op.map(|v| v as u64),
        undone_by: s.undone_by.map(|v| v as u64),
        hooks: Vec::new(),
    }
}

fn rollup_of(r: table::Rollup) -> Rollup {
    Rollup {
        secs: r
            .secs_by_class
            .into_iter()
            .filter_map(|(c, secs)| {
                let class = serde_json::from_value(serde_json::json!(c)).ok()?;
                Some(ClassSecs { class, secs })
            })
            .collect(),
        cost: r
            .cost_by_unit
            .into_iter()
            .filter_map(|(u, amount)| {
                Some(Limit {
                    amount,
                    unit: unit_of(&u)?,
                })
            })
            .collect(),
        tokens: Tokens {
            tokens_in: r.tokens.input as u64,
            out: r.tokens.output as u64,
            cache_read: r.tokens.cache_read as u64,
            cache_write: r.tokens.cache_write as u64,
        },
        first: r.first,
        last: r.last,
    }
}

/// `timeline/get`: the steps of a scope after `since` (500 a page; `next` continues), and their rollup.
pub async fn get(front: &dyn Host, _: &Caller, p: TimelineParams) -> Result<TimelineAnswer, Error> {
    let scope = match p.scope {
        Scope::Session => table::Scope::Session,
        Scope::Task => table::Scope::Task,
        Scope::Plan => table::Scope::Plan,
        Scope::Project => table::Scope::Project,
    };
    let id = p.id.as_str().to_string();
    let id = match scope {
        table::Scope::Session if !id.starts_with("session:") => format!("session:{id}"),
        _ => id,
    };
    // a session says it is idle before the row of the step that ended its turn is written: the steps it closed are
    // rows before they are read (a scope wider than a session waits for every session the hub holds)
    let sessions = match (scope, id.strip_prefix("session:")) {
        (table::Scope::Session, Some(sid)) => front.agents().find(sid).into_iter().collect(),
        _ => front.agents().live_sessions(),
    };
    for s in sessions {
        s.steps_written().await;
    }
    let since = p.since.unwrap_or(0) as i64;
    let rollup_only = p.rollup == Some(true);
    // backwards paging: `limit` and/or `before` (the newest `limit` steps before it, newest last)
    let back = if p.limit.is_some() || p.before.is_some() {
        let limit = i64::from(p.limit.unwrap_or(PAGE as u32));
        if !(1..=PAGE).contains(&limit) {
            return Err(crate::runner::invalid(format!(
                "limit is 1 to {PAGE}, not {limit}"
            )));
        }
        Some((
            p.before.map_or(i64::MAX, |b| b.min(i64::MAX as u64) as i64),
            limit,
        ))
    } else {
        None
    };
    let (steps, details, roll) = front
        .writer()
        .db
        .read(move |c| {
            let steps = if rollup_only {
                Vec::new()
            } else if let Some((before, limit)) = back {
                table::before_scope(c, scope, &id, before, limit)?
            } else {
                table::for_scope(c, scope, &id, since, PAGE + 1)?
            };
            let mut details = Vec::with_capacity(steps.len());
            for s in &steps {
                let sid = s.session.strip_prefix("session:").unwrap_or(&s.session);
                details.push((
                    norn::read::work::step_detail(c, s.id)?,
                    crate::hook_points::provenance(c, sid, s.seq)?,
                ));
            }
            Ok((steps, details, table::rollup(c, scope, &id)?))
        })
        .await
        .map_err(internal)?;
    let mut wired: Vec<Step> = Vec::with_capacity(steps.len());
    for (s, (d, hooks)) in steps.into_iter().zip(details) {
        wired.push(Step {
            detail: d.as_ref().map(crate::work::detail::wire),
            hooks,
            ..front.timelines().wire_for_async(front, s).await
        });
    }
    let mut steps = wired;
    let next = if back.is_some() {
        None
    } else if steps.len() as i64 > PAGE {
        steps.truncate(PAGE as usize);
        steps.last().map(|s| match p.scope {
            Scope::Session => s.seq,
            _ => s.id as u64,
        })
    } else {
        None
    };
    Ok(TimelineAnswer {
        steps,
        rollup: Some(rollup_of(roll)),
        next,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";

    fn row(history_op: Option<i64>) -> table::Step {
        table::Step {
            id: 7,
            session: "session:a1".into(),
            task: None,
            plan: None,
            project: None,
            agent: Some("agent:mock".into()),
            provider: None,
            seq: 3,
            class: norn::write::steps::StepClass::Tool,
            start: 1.0,
            end: Some(2.0),
            tool: None,
            tool_kind: Some("edit".into()),
            message_id: Some("m1".into()),
            turn_id: None,
            snapshot: Some("tree".into()),
            log_version: Some(4),
            tokens_in: 0,
            tokens_out: 0,
            cache_read: 0,
            cache_write: 0,
            cost: None,
            cost_unit: None,
            acp: Some("acp-2".into()),
            head: Some(HEAD.into()),
            history_op,
            undone_by: Some(9),
            machine: None,
            slots_used: None,
            slots_total: None,
        }
    }

    /// Pattern D: a row's conversation, head, history record and revert mark reach the wire; a step with a history
    /// record is revertible until its session's checkpoints are pruned, and one without never is.
    #[test]
    fn step_carries_acp_head_and_revertible() {
        saman::entry(|b| {
            let t = Timeline::default();
            let w = t.wire(b, row(Some(5)));
            assert_eq!(
                (
                    w.acp.as_deref(),
                    w.head.as_deref(),
                    w.history_op,
                    w.undone_by,
                    w.revertible
                ),
                (Some("acp-2"), Some(HEAD), Some(5), Some(9), true)
            );
            let j = serde_json::to_value(&w).unwrap();
            assert_eq!(
                (&j["acp"], &j["head"], &j["revertible"]),
                (
                    &serde_json::json!("acp-2"),
                    &serde_json::json!(HEAD),
                    &serde_json::json!(true)
                )
            );
            // a step from before the history began
            let old = t.wire(b, row(None));
            assert!(!old.revertible);
            assert!(
                serde_json::to_value(&old)
                    .unwrap()
                    .get("history_op")
                    .is_none()
            );
            // the session's checkpoints were pruned at the cap
            t.state.pruned(b, &["a1".to_string()]);
            assert!(!t.wire(b, row(Some(5))).revertible);
        })
        .unwrap();
    }

    /// Pattern D: the sessions whose snapshots the cap removed are still unrevertible after the hub restarted.
    /// Over the cap there is no copy, and only as long as it lasts: a higher cap or an ended session ends it.
    #[test]
    fn no_room_lasts_only_while_the_cap_is_passed_and_no_session_has_ended() {
        let t = Timeline::default();
        assert!(!t.state.full(0), "nothing was measured");
        *saman::lock(&t.state.over) = Some((2_000, 0));
        assert!(t.state.full(1_000));
        assert!(!t.state.full(4_000), "the user raised the cap");
        assert!(t.state.full(1_000), "and lowered it again");
        t.session_finished("s1");
        assert!(!t.state.full(1_000), "its copies can go");
    }

    #[test]
    fn pruned_sessions_stay_pruned_across_a_restart() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let root = d.path().join("checkpoints");
            let before = Timeline::default();
            before.state.attach(&root);
            before.state.pruned(b, &["a1".to_string()]);
            let after = Timeline::default();
            after.state.attach(&root);
            assert!(!after.wire(b, row(Some(5))).revertible);
            let other = Timeline::default();
            other.state.attach(&d.path().join("elsewhere"));
            assert!(other.wire(b, row(Some(5))).revertible);
        })
        .unwrap();
    }

    /// The tree before a later write is taken once: two callers at once make one tree, and the cell keeps it. The first
    /// call's `make` is held until the second call has begun (or a bound of spins passes: a call that must wait for the
    /// first ends the hold).
    #[test]
    fn two_callers_at_once_take_the_tree_before_a_write_once() {
        use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
        saman::entry(|b| {
            let cell = EditCell::default();
            let (begun, made) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicU32::new(0)));
            let callers: Vec<_> = (0..2)
                .map(|_| {
                    let (cell, begun, made) = (cell.clone(), begun.clone(), made.clone());
                    saman::spawn_thread("cell-take", move |b| {
                        begun.fetch_add(1, SeqCst);
                        cell.take_before(b, None, |_| {
                            made.fetch_add(1, SeqCst);
                            for _ in 0..5_000_000 {
                                if begun.load(SeqCst) == 2 {
                                    break;
                                }
                                std::hint::spin_loop();
                            }
                            Ok("tree".to_string())
                        })
                    })
                    .unwrap()
                })
                .collect();
            let got: Vec<_> = callers
                .into_iter()
                .map(|c| saman::join(b, c).expect("a caller ends").unwrap())
                .collect();
            assert_eq!(made.load(SeqCst), 1, "the tree was made once");
            assert_eq!(
                got.iter().flatten().count(),
                1,
                "one caller got the tree: {got:?}"
            );
            assert!(
                matches!(cell.finish(), Mark::Before(t) if t == "tree"),
                "the cell kept it"
            );
        })
        .unwrap();
    }

    /// Pattern D: a tree before a write that waited too long leaves no cell for a later tree, and the user is told.
    #[test]
    fn a_take_that_waited_too_long_is_told_and_takes_no_later_tree() {
        saman::entry(|b| {
            let (state, editors) = (SnapState::default(), Arc::default());
            let out = Arc::new(kall::outbox::Outbox::new(1));
            crate::settings::agents::Editors::subscribe(&editors, 1, out.clone());
            annall::done(state.editors.set(editors), "timeline");
            let cell = EditCell::default();
            let late = cell
                .take_before(b, None, |_| Err(villa::Error::timeout("busy")))
                .unwrap_err();
            state.not_taken("s1", "the tree before a write", &late);
            assert!(matches!(cell.finish(), Mark::Missed));
            // only the take that waited too long is told: after its line the queue is empty
            state.not_taken("s1", "snapshot", &villa::Error::io("no git"));
            out.finish();
            saman::block_on_current(async {
                let told = out.next().await.expect("the notice");
                assert!(told.contains("agents-snapshot-missed"), "{told}");
                out.written(told.len());
                assert_eq!(out.next().await, None);
            });
        })
        .unwrap();
    }
}
