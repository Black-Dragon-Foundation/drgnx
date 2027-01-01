//! The step stream: closed steps written to the step table in order, their anchors and claims.

use super::*;

/// How many of a session's closed steps went to its writer task and how many rows that task has written.  A reader
/// of the `step` table that must see every step the session closed so far waits on it ([`Session::steps_written`]):
/// the row is written after the session already says it is idle.
pub struct StepFlow {
    pub sent: AtomicU64,
    pub written: tokio::sync::watch::Sender<u64>,
    /// The hub's word that a session moved: a written row ends `steps_pending`, which restart-when-idle waits on, so
    /// it is told (none: a test with no hub).
    pub hub: Option<Arc<crate::host::HubCell>>,
    /// The session's tool call running and its steps claimed, for the hold over its tree's watcher events.
    pub(super) flight: Arc<crate::history::Flight>,
    /// The trees taken before the session's calls.
    pub(super) starts: Arc<crate::history::Starts>,
    /// The calls whose operation was begun and not yet ended.
    pub(super) begun: Mutex<std::collections::HashSet<String>>,
}

impl Default for StepFlow {
    fn default() -> Self {
        StepFlow {
            sent: AtomicU64::new(0),
            written: tokio::sync::watch::channel(0).0,
            hub: None,
            flight: Arc::default(),
            starts: Arc::default(),
            begun: Mutex::default(),
        }
    }
}

impl StepFlow {
    /// Ends each operation that the session began and did not end: its process or its claim task is gone, and an
    /// operation left open stops the record of its checkout.
    pub(super) async fn end_begun(
        &self,
        history: Option<&Arc<dyn crate::history::EditHistory>>,
        session: &str,
    ) {
        let Some(operations) = history.and_then(|h| h.operations()) else {
            return;
        };
        let begun: Vec<String> = lock(&self.begun).drain().collect();
        for call in begun {
            operations
                .end(crate::history::CallEnd {
                    session: session.to_owned(),
                    call,
                    reports: Vec::new(),
                    named: Vec::new(),
                })
                .await;
        }
    }
}

/// What a session's step rows say of it.
#[derive(Clone)]
pub struct StepCtx {
    /// Counts the rows written, for [`StepFlow`].
    pub flow: Arc<StepFlow>,
    pub session: String,
    pub task: Option<String>,
    pub agent: String,
    pub provider: Option<String>,
    /// The worktree its edits are snapshotted from.
    pub cwd: PathBuf,
    /// The agent conversation its steps run in.
    pub acp: Option<String>,
    /// The machine its process runs on (the hub's own, `work::machines::LOCAL`, until [`Session::set_machine`]).
    pub machine: Arc<Mutex<String>>,
    /// The projects' edit histories, to name the record a step anchors (none: a test).
    pub history: Option<Arc<dyn crate::history::EditHistory>>,
}

/// The most closed steps one transaction of [`write_steps`] takes.
pub(super) const STEP_BATCH: usize = 256;

/// A closed step's row: what `step` gets at its open and at its close, and its detail.
pub(super) type StepRow = (
    norn::write::steps::StepNew,
    norn::write::steps::StepEnd,
    Option<norn::write::work::StepDetail>,
);

pub(super) fn step_row(c: &ClosedStep, sink: &StepSink, ctx: &StepCtx) -> StepRow {
    use norn::write::steps as table;
    let class_name = serde_json::to_value(c.open.class)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default();
    let (plan, project) = sink
        .scopes
        .as_ref()
        .and_then(|s| s.get(&ctx.session))
        .map_or((None, None), |(p, j)| (Some(p), j));
    let new = table::StepNew {
        session: format!("session:{}", ctx.session),
        task: ctx.task.clone(),
        plan,
        project,
        agent: Some(format!("agent:{}", ctx.agent)),
        provider: ctx.provider.clone(),
        class: table::StepClass::parse(&class_name).unwrap_or(table::StepClass::Think),
        start: c.open.start,
        tool: c.open.tool.clone(),
        tool_kind: c.open.tool_kind.clone(),
        message_id: c.open.message_id.clone(),
        turn_id: c.turn_id.clone(),
        snapshot: None,
        log_version: None,
        acp: ctx.acp.clone(),
        machine: Some(lock(&ctx.machine).clone()),
        // no slots: nothing queues a session for a machine any more (`exec::JobEvent`: Queued and Admitted are not
        // sent), so no step waits on one
        slots: None,
    };
    let end = table::StepEnd {
        end: c.end,
        tokens_in: c.tokens_in,
        tokens_out: c.tokens_out,
        cache_read: c.cache_read,
        cache_write: c.cache_write,
        cost: c.cost,
        cost_unit: c.cost.map(|_| "usd-est".to_string()),
        snapshot: None,
        log_version: None,
        context: c.context,
    };
    (new, end, c.detail.clone())
}

/// A written step's id, seq and log version.
pub(super) type StepIds = (i64, i64, Option<i64>);

/// ROWS in one transaction, in order: each one's ids.
pub(super) async fn write_rows(
    sink: &StepSink,
    caller: &Caller,
    rows: Vec<StepRow>,
) -> Result<Vec<StepIds>, norn::store::CoordError> {
    use norn::write::steps as table;
    sink.writer
        .write(caller, "agents/step", move |tx| {
            let mut out = Vec::with_capacity(rows.len());
            for (new, mut end, detail) in rows {
                let id = table::open(tx, new)?;
                end.log_version = Some(norn::write::meta::version(tx.sql())? as i64);
                let log_version = end.log_version;
                table::close(tx, id, end)?;
                if let Some(mut d) = detail {
                    d.step = id;
                    norn::write::work::put_step_detail(tx, d)?;
                }
                let seq: i64 =
                    tx.sql()
                        .query_row("select seq from step where id = ?1", [id], |r| r.get(0))?;
                out.push((id, seq, log_version));
            }
            Ok(out)
        })
        .await
}

/// An edit step's lines: where its diff content is in the file now (off the async threads), set on its detail before
/// its row is made.  Answers the edit's column.
pub(super) async fn edit_lines(c: &mut ClosedStep, cwd: &std::path::Path) -> Option<u32> {
    if c.diffs.is_empty() {
        return None;
    }
    let d = c.detail.clone()?;
    let (dir, diffs) = (cwd.to_path_buf(), std::mem::take(&mut c.diffs));
    let (d, r) = crate::clock::blocking(move |b| {
        let mut d = d;
        let r = crate::work::detail::edit_lines_now(b, &mut d, &dir, diffs);
        (d, r)
    })
    .await
    .ok()?;
    c.detail = Some(d);
    r.map(|r| r.col)
}

/// Write a session's closed steps to the `step` table in order, and announce each as an `agent-step` event (editors)
/// and on the hub's step channel.  The steps that closed while the last were written go in one transaction (the
/// graph writer holds each transaction open a moment for more requests: one per step made a long turn's steps wait
/// that long each).  Best effort: a store that is not ready loses the rows, not the announcements; a batch that fails
/// is written again one step at a time, so a bad row loses only itself.
pub async fn write_steps(
    mut rx: tokio::sync::mpsc::UnboundedReceiver<ClosedStep>,
    sink: StepSink,
    ctx: StepCtx,
    git: Option<Arc<dyn crate::runner::RunGit>>,
) {
    let caller = Caller {
        class: Class::Service,
        sid: None,
        job: None,
        conn_id: 0,
    };
    let mut local = 0u64;
    let mut turn_start = true;
    // the history's place from before the turn's tree: never after a tree of the turn, however late its step is written
    let mut turn_mark = None;
    while let Some(first) = rx.recv().await {
        let mut batch = vec![first];
        while batch.len() < STEP_BATCH {
            match rx.try_recv() {
                Ok(c) => batch.push(c),
                Err(_) => break,
            }
        }
        let mut cols = Vec::with_capacity(batch.len());
        for c in &mut batch {
            cols.push(edit_lines(c, &ctx.cwd).await);
        }
        let rows = batch.iter().map(|c| step_row(c, &sink, &ctx)).collect();
        let written: Vec<Result<StepIds, norn::store::CoordError>> =
            match write_rows(&sink, &caller, rows).await {
                Ok(ids) => ids.into_iter().map(Ok).collect(),
                Err(e) if batch.len() == 1 => vec![Err(e)],
                Err(_) => {
                    let mut each = Vec::with_capacity(batch.len());
                    for c in &batch {
                        each.push(
                            write_rows(&sink, &caller, vec![step_row(c, &sink, &ctx)])
                                .await
                                .map(|mut v| v.remove(0)),
                        );
                    }
                    each
                }
            };
        // an edit step closed on a file: the conflict predictor checks it against the other worktrees' changes there.
        // Told before any step's anchor is awaited, so the check's task exists once its row does: a reader (or a test's
        // barrier) that sees the row never runs between the row and the check.
        if let Some(predict) = &sink.predict {
            let files = batch
                .iter()
                .zip(&written)
                .filter_map(|(c, row)| {
                    let (Ok((id, _, _)), Some(d)) = (row, &c.detail) else {
                        return None;
                    };
                    (*id != 0 && d.kind.as_deref() == Some("edit"))
                        .then_some(d.path.as_deref())
                        .flatten()
                        .filter(|p| !p.is_empty())
                        .map(|p| ctx.cwd.join(p))
                })
                .collect();
            predict.edited(&ctx.session, files);
        }
        for ((c, row), edit_col) in batch.into_iter().zip(written).zip(cols) {
            local += 1;
            let (id, seq, log_version) = match row {
                Ok(x) => x,
                Err(e) => {
                    tracing::warn!(sid = ctx.session, "step not recorded: {e}");
                    (0, local as i64, None)
                }
            };
            ctx.flow.written.send_modify(|w| *w += 1);
            if let Some(hub) = &ctx.flow.hub {
                hub.moved();
            }
            let (snapshot, head, history_op) = anchor(
                &sink,
                &ctx,
                &caller,
                id,
                seq,
                c.turn_id.as_deref(),
                &c.open,
                (turn_start, c.before.as_deref(), c.cell.as_ref()),
                c.end,
            )
            .await;
            turn_start = c.turn_id.is_some();
            turn_mark = c.mark.or(turn_mark);
            // the tree after this step: what a later call that told the hub too late is measured from
            if let (Some(snap), Some(tree), Some(mark)) = (&sink.snap, &snapshot, turn_mark) {
                ctx.flow.starts.after(crate::history::Start {
                    checkpoints: snap.root().to_path_buf(),
                    tree: tree.to_owned(),
                    mark,
                    before_run: false,
                });
            }
            let step = Step {
                id,
                session: ctx.session.clone(),
                task: ctx.task.clone(),
                plan: None,
                project: None,
                agent: Some(ctx.agent.clone()),
                provider: ctx.provider.clone(),
                seq: seq as u64,
                class: c.open.class,
                start: c.open.start,
                end: Some(c.end),
                tool: c.open.tool,
                tool_kind: c.open.tool_kind,
                message_id: c.open.message_id,
                turn_id: c.turn_id,
                snapshot,
                log_version: log_version.map(|v| v as u64),
                tokens_in: Some(c.tokens_in as u64),
                tokens_out: Some(c.tokens_out as u64),
                cache_read: Some(c.cache_read as u64),
                cache_write: Some(c.cache_write as u64),
                cost: c.cost,
                cost_unit: c.cost.map(|_| Unit::UsdEst),
                detail: c.detail.as_ref().map(crate::work::detail::wire),
                acp: ctx.acp.clone(),
                head,
                history_op: history_op.map(|op| op as u64),
                undone_by: None,
                machine: None,
                slots: None,
                revertible: history_op.is_some(),
                call: c.open.tool_id.clone(),
                hooks: Vec::new(),
            };
            // the files the step was in: the presence model (a shell step's command looked up off the async threads).  A
            // tool call's own file is its live entry while it runs: the call's end replaces that with the step's entry
            // (none when it failed), and a step cut while its call runs on leaves it standing.
            if let Some(live) = &sink.presence
                && (c.detail.is_some() || c.command.is_some() || c.open.tool_id.is_some())
            {
                use crate::work::presence::{self as presence, CallStatus};
                let (d, cmd, dir) = (c.detail.clone(), c.command.clone(), ctx.cwd.clone());
                let (mine, mut files) = crate::clock::blocking(move |b| {
                    (
                        d.as_ref()
                            .map(|d| presence::touches_of_detail(b, d, &dir))
                            .unwrap_or_default(),
                        presence::touches_of_step(b, None, cmd.as_deref(), &dir),
                    )
                })
                .await
                .unwrap_or_default();
                match (&c.open.tool_id, c.call_end) {
                    (Some(call), Some(end)) => {
                        let closed = mine
                            .into_iter()
                            .next()
                            .filter(|_| end == CallStatus::Completed && id != 0)
                            .map(|t| presence::Entry {
                                session: ctx.session.clone(),
                                file: t.file,
                                mode: t.mode,
                                line: t.line,
                                line_end: c
                                    .detail
                                    .as_ref()
                                    .and_then(|d| d.line_end)
                                    .and_then(|l| u32::try_from(l).ok()),
                                col: edit_col,
                                source: t.source,
                                step: id,
                                at: step.start,
                                live: false,
                                tool_call: None,
                            });
                        live.close_live(&ctx.session, call, closed);
                    }
                    (Some(_), None) => {}
                    (None, _) => files.extend(mine),
                }
                if id != 0 && !files.is_empty() {
                    live.apply(presence::PresenceEv::Step {
                        session: ctx.session.clone(),
                        step: id,
                        at: step.start,
                        files,
                    });
                }
            }
            // a shell step closed: what its traced command opened goes out once its listener ended too
            if let (Some(traces), Some(cmd)) = (&sink.traces, &c.command)
                && id != 0
            {
                traces
                    .step_closed(&ctx.session, id, cmd.clone(), step.start)
                    .await;
            }
            // a conclusion's tool step is written, or the turn ended: the stamps that are due
            if let Some(stamps) = &sink.stamps {
                use crate::work::conclusions::StampEv;
                let mut due = Vec::new();
                if c.open.mcp && id != 0 {
                    due.extend(stamps.step(StampEv::StepClosed {
                        session: ctx.session.clone(),
                        step: c.open.key,
                        id,
                    }));
                }
                if step.turn_id.is_some() {
                    due.extend(stamps.step(StampEv::TurnEnd {
                        session: ctx.session.clone(),
                    }));
                }
                crate::work::conclusions::put(&sink.writer, due).await;
            }
            // a spec an agent just wrote is stored at once, not at the next scan
            if let (Some(tools), Some(d)) = (&sink.tools, &c.detail)
                && d.kind.as_deref() == Some("edit")
                && let Some(p) = &d.path
            {
                crate::work::specs::on_written(
                    &sink.writer,
                    tools,
                    sink.asks.as_ref(),
                    &ctx.session,
                    &ctx.cwd.join(p),
                )
                .await;
            }
            // a shell step may have committed: link the new commits to the decisions this session recorded
            if step.class == StepClass::Tool
                && matches!(step.tool_kind.as_deref(), None | Some("execute"))
            {
                // plain git never runs in a tree a sandboxed agent touched
                let plain_git = match &git {
                    Some(g) => !g.is_touched(&ctx.cwd).await.unwrap_or(true),
                    None => false,
                };
                crate::runner::effects::link_new_commits(
                    &sink.writer,
                    &ctx.session,
                    ctx.task.as_deref(),
                    &ctx.cwd,
                    plain_git,
                )
                .await;
            }
            let ev = AgentStep {
                session: ctx.session.clone(),
                step,
            };
            // a step says what was searched, fetched and read
            sink.editors
                .broadcast_of(&ctx.session, "agent-step", json!(ev));
            annall::done(sink.bus.send(ev), "bus send");
        }
    }
    // no more rows will come: whoever waits for one stops waiting
    ctx.flow.written.send_replace(u64::MAX);
}

/// The anchors a step gets once it is written: the turn id on the turn's earlier steps (it arrives with the turn's
/// last), and a snapshot of the worktree after a completed edit and at the turn's first step (BEFORE: the tree taken
/// before the turn's prompt went, else the worktree now; CELL: an edit's, the tree taken before the agent's next write
/// when the session served one first), with the worktree's commit then (from its ref files).  Best effort; answers the
/// snapshot and the commit.
#[allow(clippy::too_many_arguments)]
pub(super) async fn anchor(
    sink: &StepSink,
    ctx: &StepCtx,
    caller: &Caller,
    id: i64,
    seq: i64,
    turn: Option<&str>,
    open: &OpenStep,
    (turn_start, before, cell): (bool, Option<&str>, Option<&crate::timeline::EditCell>),
    end: f64,
) -> (Option<String>, Option<String>, Option<i64>) {
    if id == 0 {
        // the row is lost: an edit's checkpoint would be a tree no step keeps, so the agent's next write takes none
        if let Some(c) = cell {
            c.close().await;
        }
        return (None, None, None);
    }
    let edit = open.is_edit();
    let turn_start = turn_start || before.is_some();
    let history_op = if edit || turn_start {
        newest_record(ctx, end, None).await
    } else if open.may_write() {
        // a shell (or other) call anchors only a record it made itself
        newest_record(ctx, end, Some(open.key)).await
    } else {
        None
    };
    let snapshot = match (&sink.snap, edit || turn_start) {
        (Some(s), true) => {
            let before = before.filter(|_| !edit);
            s.after_edit(
                &ctx.session,
                &ctx.cwd,
                seq as u64,
                (before, cell),
                &sink.editors,
            )
            .await
        }
        _ => None,
    };
    if snapshot.is_none() && turn.is_none() && history_op.is_none() {
        return (None, None, None);
    }
    let head = match &snapshot {
        Some(_) => {
            let wt = ctx.cwd.clone();
            crate::clock::blocking(move |b| eykt::snapshot::head_of(b, &wt))
                .await
                .ok()
                .flatten()
        }
        None => None,
    };
    let (turn, tree, sid, head_) = (
        turn.map(str::to_string),
        snapshot.clone(),
        format!("session:{}", ctx.session),
        head.clone(),
    );
    let r = sink
        .writer
        .write(caller, "agents/step", move |tx| {
            if let Some(t) = &tree {
                norn::write::steps::set_snapshot(tx, id, t)?;
            }
            if let Some(h) = &head_ {
                norn::write::steps::set_head(tx, id, h)?;
            }
            if let Some(op) = history_op {
                norn::write::steps::set_history_op(tx, id, op)?;
            }
            if let Some(t) = &turn {
                norn::write::steps::set_turn(tx, &sid, t, id)?;
            }
            Ok(())
        })
        .await;
    if let Err(e) = r {
        tracing::warn!(sid = ctx.session, "step anchors not recorded: {e}");
    }
    (snapshot, head, history_op)
}

/// The most a call waits for the tree before it: a shell step must not get slow.
const CALL_TREE_WITHIN: std::time::Duration = std::time::Duration::from_secs(2);

impl super::Session {
    /// Takes the tree before the call TOOL runs, so that its claim tells its changes from ones made outside it. A call
    /// that only reads needs none; without one in time, its claim says that the changes are possibly not only the agent's.
    pub(super) async fn note_start(&self, tool: Option<&Value>) {
        let Some(tool) = tool else {
            return;
        };
        let kind = tool.get("kind").and_then(Value::as_str);
        if matches!(
            kind,
            Some("read" | "search" | "fetch" | "think" | "switch_mode")
        ) {
            return;
        }
        let (Some(call), Some(snap), Some(hubs)) = (
            tool.get("toolCallId").and_then(Value::as_str),
            self.snap.as_ref(),
            self.history.clone(),
        ) else {
            return;
        };
        self.flow.starts.forget(call);
        let operations = hubs.operations();
        // timer: deadline: a git that waits (a slow or lost file system) tells nobody, so only the clock can end this wait
        let got = crate::clock::timeout(CALL_TREE_WITHIN, self.tree_of_call(snap, hubs)).await;
        let mut tree = None;
        match got {
            Ok(Some(start)) => {
                tree = Some(start.tree.clone());
                self.flow.starts.before(call, start);
            }
            Ok(None) => {}
            Err(late) => tracing::warn!(sid = %self.id, "no tree before a call in time ({late})"),
        }
        if let Some(operations) = operations {
            let (turn, entry) = {
                let st = lock(&self.state);
                let entry = st.tools.get(call).copied().unwrap_or(st.entries.len());
                (st.core().turn(), entry as u64)
            };
            operations
                .begin(crate::history::CallStart {
                    checkout: self.cwd.clone(),
                    session: self.id.clone(),
                    name: self.name.clone(),
                    call: call.to_owned(),
                    turn,
                    entry,
                    tree,
                    command: kind == Some("execute"),
                })
                .await;
            lock(&self.flow.begun).insert(call.to_owned());
        }
    }

    async fn tree_of_call(
        &self,
        snap: &crate::timeline::Snap,
        hubs: Arc<dyn crate::history::EditHistory>,
    ) -> Option<crate::history::Start> {
        // `RATATOSKR_TEST_CALL_TREE_DELAY_MS` (test-hooks): the tree before a call comes that late, as from a slow git,
        // for a scenario that stops the turn meanwhile
        #[cfg(feature = "test-hooks")]
        if let Some(ms) =
            stig::var("RATATOSKR_TEST_CALL_TREE_DELAY_MS").and_then(|v| v.parse::<u64>().ok())
        {
            crate::clock::sleep(std::time::Duration::from_millis(ms)).await;
        }
        // the history's place first: what comes after it is newer than the tree
        let mark = self.mark_of(hubs).await?;
        let (checkpoints, tree) = snap.call_tree(&self.id, &self.cwd).await?;
        Some(crate::history::Start {
            checkpoints,
            tree,
            mark,
            before_run: true,
        })
    }

    /// The history's place now ([`crate::history::TreeHistory::mark`]); none without a history, or when it does not
    /// answer in time.
    pub(super) async fn history_mark(&self) -> Option<i64> {
        let hubs = self.history.clone()?;
        // timer: deadline: a store that waits on a slow or lost disk tells nobody, so only the clock can end this wait
        match crate::clock::timeout(CALL_TREE_WITHIN, self.mark_of(hubs)).await {
            Ok(mark) => mark,
            Err(late) => {
                tracing::warn!(sid = %self.id, "no place of the history before a turn in time ({late})");
                None
            }
        }
    }

    async fn mark_of(&self, hubs: Arc<dyn crate::history::EditHistory>) -> Option<i64> {
        let (cwd, cause) = (self.cwd.clone(), self.call_cause());
        crate::clock::blocking(move |b| hubs.of_tree(b, &cwd)?.mark(b, &cause).ok())
            .await
            .ok()
            .flatten()
    }

    /// What names the stream of this session's claims.
    fn call_cause(&self) -> spor::Cause {
        spor::Cause {
            session: Some(self.id.clone()),
            task: self.task.clone(),
            ..Default::default()
        }
    }
}

/// The steps a session closes, claimed in order as they close, then on to the writer task (TX): a tool step that may
/// have written files (any kind but read, search, fetch, think) claims its edits in the project's edit history
/// ([`crate::history::TreeHistory::claim`]): the files it named, the watcher's events held while its call ran, and, when GIT
/// says no sandboxed agent touched the tree, every path that differs from the head (a shell step names none).  The record is the session's,
/// caused by the step, so the step's `history_op` ([`anchor`]) is its own.  While the session runs, its flight holds
/// the watcher's events in its tree ([`crate::history::Flight`]).
pub async fn claim_steps(
    mut rx: tokio::sync::mpsc::UnboundedReceiver<ClosedStep>,
    tx: tokio::sync::mpsc::UnboundedSender<ClosedStep>,
    ctx: StepCtx,
    git: Option<Arc<dyn crate::runner::RunGit>>,
) {
    let flight = ctx.flow.flight.clone();
    // plain git (the look at what differs from the head) never runs in a tree a sandboxed agent touched
    let plain_git = match git {
        Some(g) => !g.is_touched(&ctx.cwd).await.unwrap_or(true),
        None => false,
    };
    let found = match ctx.history.clone() {
        Some(hubs) => {
            let cwd = ctx.cwd.clone();
            crate::clock::blocking(move |b| hubs.of_tree(b, &cwd))
                .await
                .ok()
                .flatten()
        }
        None => None,
    };
    let _attached = found.as_ref().map(|hub| hub.attach_agent(flight.clone()));
    while let Some(c) = rx.recv().await {
        let claim = found.as_ref().filter(|_| c.open.may_write());
        // the operation is ended by the id that began it, whatever kind the step has at its end
        let ended = c
            .open
            .tool_id
            .clone()
            .filter(|id| lock(&ctx.flow.begun).remove(id));
        if claim.is_some() || ended.is_some() {
            let named = named_rels(&ctx.cwd, &c).await;
            let reports = reports(&ctx.cwd, &c).await;
            let operations = ctx.history.as_ref().and_then(|h| h.operations());
            if let (Some(operations), Some(call)) = (operations, ended) {
                operations
                    .end(crate::history::CallEnd {
                        session: ctx.session.clone(),
                        call,
                        reports: reports.clone(),
                        named: named.clone(),
                    })
                    .await;
            }
            if let Some(hub) = claim {
                let cause = spor::Cause {
                    session: Some(ctx.session.clone()),
                    step: Some(c.open.key.to_string()),
                    task: ctx.task.clone(),
                    ..Default::default()
                };
                let (hub, sid, end) = (hub.clone(), ctx.session.clone(), c.end);
                let start = ctx.flow.starts.take(c.open.tool_id.as_deref());
                let r = crate::clock::blocking(move |b| {
                    hub.claim(
                        b,
                        crate::history::StepClaim {
                            named: &named,
                            reports: &reports,
                            plain_git,
                            sid: &sid,
                            cause,
                            end,
                            start: start.as_ref(),
                        },
                    )
                    .err()
                })
                .await;
                if let Ok(Some(e)) = r {
                    tracing::info!(sid = ctx.session, "the step's files are not claimed: {e}");
                }
            }
        }
        flight
            .claimed
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if tx.send(c).is_err() {
            break;
        }
    }
    ctx.flow.end_begun(ctx.history.as_ref(), &ctx.session).await;
}

/// The files step C named (its detail's path, its diffs' paths), relative to CWD; paths outside it are left out.
pub(super) async fn named_rels(cwd: &Path, c: &ClosedStep) -> Vec<String> {
    let named = c
        .detail
        .as_ref()
        .and_then(|d| d.path.as_deref())
        .into_iter()
        .chain(c.diffs.iter().map(|d| d.0.as_str()));
    let mut rels: Vec<String> = Vec::new();
    let root = resolve_async(cwd).await;
    for p in named {
        if let Some(r) = rel_of(&root, p).await
            && !rels.contains(&r)
        {
            rels.push(r);
        }
    }
    rels
}

/// PATH relative to ROOT (resolved); none when it is outside.
async fn rel_of(root: &Path, p: &str) -> Option<String> {
    let p = Path::new(p);
    let rel = if p.is_absolute() {
        resolve_async(p)
            .await
            .strip_prefix(root)
            .ok()?
            .to_path_buf()
    } else {
        p.to_path_buf()
    };
    let inside = rel
        .components()
        .all(|k| matches!(k, std::path::Component::Normal(_)));
    let r = rel.to_str()?;
    (inside && !r.is_empty()).then(|| r.to_owned())
}

/// What the diffs of step C said, a file and a version at a time.
async fn reports(cwd: &Path, c: &ClosedStep) -> Vec<crate::history::Report> {
    let root = resolve_async(cwd).await;
    let mut out = Vec::new();
    let versions = c
        .earlier
        .iter()
        .map(|d| (d, false))
        .chain([(&c.diffs, true)]);
    for (diffs, last) in versions {
        let mut files: std::collections::BTreeMap<String, Vec<(Option<String>, String)>> =
            Default::default();
        for (path, old, new) in diffs {
            if let Some(rel) = rel_of(&root, path).await {
                files
                    .entry(rel)
                    .or_default()
                    .push((old.clone(), new.clone()));
            }
        }
        out.extend(
            files
                .into_iter()
                .map(|(path, edits)| crate::history::Report { path, edits, last }),
        );
    }
    out
}

/// The newest record of the edit history this session caused at or before END: what a revert to the step restores the
/// text to; with STEP, only a record that step caused.  None when the session has no history (a folder that is no git
/// worktree, a test, a history that fails).
/// The cost TOTAL a `usage_update` carries (a number, or `{"amount", "currency"}`): what the budget books; none for any
/// other update.
pub(super) fn usage_cost_total(update: &Value) -> Option<f64> {
    update
        .get("cost")
        .and_then(crate::budget::cost_amount)
        .filter(|_| update.get("sessionUpdate") == Some(&json!("usage_update")))
}

pub(super) async fn newest_record(ctx: &StepCtx, end: f64, step: Option<i64>) -> Option<i64> {
    let hubs = ctx.history.clone()?;
    let (cwd, sid) = (ctx.cwd.clone(), ctx.session.clone());
    crate::clock::blocking(move |b| hubs.of_tree(b, &cwd)?.newest_caused(b, &sid, end, step))
        .await
        .ok()
        .flatten()
}
