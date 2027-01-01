//! Sessions across a restart and a swap: the rows read back, a resume, a relaunch, a rotate.

use super::*;
use stjorn::cleared::{Draft, Facts, Out};

/// The rows `asession` kept, as cells again after a restart, every one not ended: each row through the restart rules
/// ([`life::restart`]) and written, then launched when they say so (`session/resume`, else `session/load`: the
/// transcript read back, the held queue restored and its first prompt delivered).  A closed or exited session stays
/// down, its cell in the table, until a door brings it back; a launch that fails is retried on its cell at its
/// backoff, and one that fails for good (its profile gone, past the last try) is `LaunchFailed`, its cell kept.  Each
/// row is loaded by [`load_cell`], the one function that makes a cell from its row.
pub async fn resume_all(hub: &super::super::Hub, front: &dyn Host) {
    crate::agents_list::finish_deletes(front).await;
    drop_cut_copies(front).await;
    list_rowless(hub, front).await;
    // side by side: a launch copies its own session's files before it starts, and waits for no other
    tokio::join!(keep_scratches(hub), restore_rows(hub, front));
}

/// The conversation files that every recorded session has in the temporary folder are kept ([`dromi::keep_scratch`]),
/// before anything can clean that folder. A failure is logged there and stops nothing.
async fn keep_scratches(hub: &super::super::Hub) {
    let Some(db) = hub.db() else {
        return;
    };
    let ids = db
        .read(|c| {
            let mut q = c.prepare("select sid from asession")?;
            let ids = q.query_map([], |r| r.get::<_, String>(0))?;
            Ok(ids.collect::<Result<Vec<_>, _>>()?)
        })
        .await;
    let ids = match ids {
        Ok(ids) => ids,
        Err(e) => {
            tracing::warn!("the sessions whose files are kept not read: {e}");
            return;
        }
    };
    let done = crate::clock::blocking(move |b| {
        let env = runstav::paths::Env::process();
        let running = dromi::running_commands(b);
        for sid in ids {
            // the failure is said by `keep_scratch`, and the next one goes on
            let _said_there = dromi::keep_scratch(b, &env, &sid, &running);
        }
    })
    .await;
    if let Err(e) = done {
        tracing::warn!("the sessions' files not kept: {e}");
    }
}

async fn restore_rows(hub: &super::super::Hub, front: &dyn Host) {
    crate::agents_list::label_unlabelled(front).await;
    // the sessions that ended `agents.ended-days` ago leave the list first
    if let Some(db) = hub.db() {
        let days = front
            .settings()
            .effective("agents.ended-days", None)
            .and_then(|(v, _)| v.as_u64())
            .unwrap_or(7);
        let before = now_ms().saturating_sub(days.saturating_mul(86_400_000));
        match store::unlist_ended(db, before).await {
            Ok(ids) => hub.list.changed(ids),
            Err(e) => tracing::warn!("ended sessions not taken from the list: {e}"),
        }
    }
    for row in read_rows(hub, None).await {
        if hub.find_cell(&row.0).is_ok() {
            continue;
        }
        load_cell(hub, front, row).await;
    }
}

/// A copy of a past conversation that a stop of the hub cut off (`agent-files/SID.part`) is removed. A whole folder
/// stays, also one with no row: after an update that was undone, or a new store, it holds the only copy of what the
/// user wrote.
async fn drop_cut_copies(front: &dyn Host) {
    let Some(dirs) = front.dirs().get() else {
        return;
    };
    let all = dirs.hub.join("agent-files");
    let done = crate::clock::blocking(move |b| {
        let Ok(rd) = eitri::fs::read_dir(b, &all) else {
            return;
        };
        for e in rd.flatten() {
            if e.path().extension().is_some_and(|x| x == "part")
                && let Err(e) = eitri::fs::remove_dir_all(b, e.path())
            {
                tracing::warn!("a cut-off copy not removed: {e}");
            }
        }
    })
    .await;
    if let Err(e) = done {
        tracing::warn!("the cut-off copies not looked at: {e}");
    }
}

/// A whole kept folder that no row names is listed again, as an ended conversation: an update that was undone, or a
/// new store, took its row. A deleted conversation has no folder ([`crate::agents_list`]), so none comes back.
async fn list_rowless(hub: &super::super::Hub, front: &dyn Host) {
    let (Some(db), Some(dirs)) = (hub.db(), front.dirs().get()) else {
        return;
    };
    let all = dirs.hub.join("agent-files");
    let named = db
        .read(|c| {
            let mut q = c.prepare("select sid from asession")?;
            let ids = q.query_map([], |r| r.get::<_, String>(0))?;
            Ok(ids.collect::<Result<std::collections::HashSet<_>, _>>()?)
        })
        .await;
    let named = match named {
        Ok(named) => named,
        Err(e) => {
            tracing::warn!("the kept folders with no session not looked for: {e}");
            return;
        }
    };
    let found = crate::clock::blocking(move |b| {
        let Ok(rd) = eitri::fs::read_dir(b, &all) else {
            return Vec::new();
        };
        rd.flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()) && e.path().extension().is_none())
            .filter_map(|e| {
                let sid = e.file_name().into_string().ok()?;
                let talk = (!named.contains(&sid))
                    .then(|| fylgja::past::kept_talk(b, &e.path()))
                    .flatten()?;
                Some((sid, talk))
            })
            .collect::<Vec<_>>()
    })
    .await;
    let found = match found {
        Ok(found) => found,
        Err(e) => {
            tracing::warn!("the kept folders with no session not looked for: {e}");
            return;
        }
    };
    for (sid, talk) in found {
        if let Err(e) = list_kept(db, front, &sid, talk).await {
            tracing::warn!(sid, "a kept conversation not listed again: {e}");
        }
    }
}

/// The row of the kept conversation TALK in the folder SID, ended. Its mark is 0, which no file has, so the terminal's
/// own conversation stays listed beside it.
async fn list_kept(
    db: &urdr::Handle,
    front: &dyn Host,
    sid: &str,
    talk: fylgja::past::KeptTalk,
) -> Result<(), urdr::Error> {
    let program = talk.provider.name();
    let at = now_ms();
    let record = store::Record {
        sid: sid.to_owned(),
        name: talk.title,
        profile: crate::past::profile_for(front, talk.provider).unwrap_or_else(|| program.into()),
        role: "chat".into(),
        cwd: talk.cwd.unwrap_or_default(),
        task: None,
        job: None,
        acp: talk.id.clone(),
        locked: false,
        parent: None,
        at: at as f64 / 1000.0,
    };
    front.editors().keep_for_user(sid);
    store::record(db, record).await?;
    let row = life::Row {
        life: life::Life::Ended {
            reason: life::EndReason::UserStop,
            at,
        },
        since: at,
        rev: 1,
        ..life::Row::new()
    };
    store::write(db, sid, &row, None).await?;
    let meta = serde_json::json!({
        "copy": talk.file.to_string_lossy(),
        "from": {"program": program, "id": talk.id, "mark": 0},
    });
    store::write_meta(db, sid, &meta).await
}

/// REC's cell made from its row in `asession`, the one place a cell is made from a row (the hub's start, and a door
/// that finds no cell in the table, [`super::super::Hub::cell`]): no process of the session runs in this hub, so the
/// row goes through the restart rules ([`life::restart`]) and is written, and is launched when they say so.  A cell
/// another door put in the table first is the session's (returned, nothing launched twice).  None: no row to read.
pub async fn load_cell(
    hub: &super::super::Hub,
    front: &dyn Host,
    rec: Row,
) -> Option<Arc<SessionCell>> {
    let kept = store::read(hub.db()?, &rec.0).await.unwrap_or_else(|e| {
        tracing::warn!(sid = rec.0, "the session's row not read: {e}");
        None
    })?;
    let (r, fx) = life::restart(&kept, now_ms());
    // a session its launch resumes is being restored from now on, before its cell is listed: its socket already
    // serves, and what it writes before the launch restores its ask (`attempt`) is held for that ask, not dropped
    if life::launch_epoch(&fx).is_some() {
        front.asks().handle().restoring(&rec.0);
    }
    // a worker a manager started gets back what the manager delegated once, before its cell is in the table (a list
    // that shows it shows it with its grants) and before any launch of it
    if let Ok(cell) = hub.find_cell(&rec.0) {
        return Some(cell);
    }
    if rec.8.is_some() {
        crate::manager::restore_delegation(front, &rec.0).await;
    }
    // whose the session's events are, before the cell says its first; notes that cannot be read keep them the user's
    let users = match store::read_meta(hub.db()?, &rec.0).await {
        Ok(meta) => !meta["copy"].is_null() || !meta["saved"].is_null(),
        Err(e) => {
            tracing::warn!(sid = rec.0, "the session's notes not read: {e}");
            true
        }
    };
    if users {
        front.editors().keep_for_user(&rec.0);
    }
    let made = SessionCell::new(&rec.0, r, front.hub_cell().clone());
    made.record(rec.clone());
    let cell = hub.insert_cell_first(made.clone());
    if !Arc::ptr_eq(&cell, &made) {
        return Some(cell);
    }
    cell.commit(None).await;
    if let Some(epoch) = life::launch_epoch(&fx) {
        if rec.3 == "manager" {
            restart_manager_from_graph(front, &rec, &cell).await;
        }
        // a launch that fails tells NoRestore itself (run_launch): what it wrote meanwhile stays unlinked
        if let Err(e) = cell.run_launch(front, epoch).await {
            tracing::warn!("session not resumed from its row: {}", e.message);
        }
    }
    Some(cell)
}

/// Session SID's Always grants as its records keep them (`always:SID:KEY`, revoked ones too), oldest first: what its
/// ledger is restored from at a launch.
pub async fn load_grants(
    db: &norn::store::CoordDb,
    sid: &str,
) -> Vec<runstav::methods::agents::Grant> {
    let prefix = format!("always:{sid}:");
    let read = db
        .read(move |c| {
            let mut q = c.prepare(
                "select data from entity where kind = 'always' and retired_tx is null \
                 and substr(id, 1, length(?1)) = ?1 order by n",
            )?;
            let rows = q
                .query_map([&prefix], |r| r.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await;
    match read {
        Ok(rows) => rows
            .iter()
            .filter_map(|d| serde_json::from_str(d).ok())
            .collect(),
        Err(e) => {
            tracing::warn!(sid, "the session's Always grants not read: {e}");
            Vec::new()
        }
    }
}

/// Session SID ended, or its conversation is deleted: its grants go. A session that goes on later has none.
pub async fn retire_grants(db: &norn::store::CoordDb, sid: &str) {
    let s = sid.to_owned();
    let meta = urdr::graph::TxMeta::new("hub", urdr::graph::Class::System, "agents/grants");
    let done = db
        .write(meta, move |tx| norn::write::always::retire_session(tx, &s))
        .await;
    if let Err(e) = done {
        tracing::warn!(sid, "the session's grants not removed: {e:?}");
    }
}

/// A recorded session: sid, name, profile, role, cwd, task, job, acp id, parent, started.
pub type Row = (
    String,
    String,
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    String,
    Option<String>,
    f64,
);

/// The recorded sessions that have not ended (only ONLY when given), oldest first: a tombstone is no session.
pub async fn read_rows(hub: &super::super::Hub, only: Option<&str>) -> Vec<Row> {
    let Some(db) = hub.db() else {
        return Vec::new();
    };
    let only = only.map(str::to_string);
    match db
        .read(move |c| {
            let mut q = c.prepare(
                "select sid, name, profile, role, cwd, task, job, acp, parent, at from asession \
                 where ended_at is null order by at",
            )?;
            let it = q.query_map([], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                    r.get(9)?,
                ))
            })?;
            let all = it.collect::<Result<Vec<Row>, _>>()?;
            Ok(all
                .into_iter()
                .filter(|r| only.as_deref().is_none_or(|o| r.0 == o))
                .collect::<Vec<_>>())
        })
        .await
    {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!("cannot read the recorded sessions: {e}");
            Vec::new()
        }
    }
}

/// What a session that could be neither resumed nor loaded is told (it is a new session on the same transcript).
pub(super) const RESTART_NOTICE: &str = "[the hub restarted and your earlier conversation could not be restored: you are a new session in the same directory; the earlier transcript is kept. Check the task and the repository before you go on.]";

/// A manager restarted from the graph (Task 25) on CELL: its launch is a new agent session in the same hub session, told
/// its digest and open decisions read back from Urdr instead of its conversation ([`life::How::Fresh`]).  A launch
/// that fails is retried on the cell as that.
pub(super) async fn restart_manager_from_graph(
    front: &dyn Host,
    row: &Row,
    cell: &Arc<SessionCell>,
) {
    let first = crate::manager::restart_prompt(front, &row.0).await;
    // its row says manager: each bind of its socket serves the manager tools
    cell.apply(life::Event::Launching {
        how: life::How::Fresh(Box::new(first)),
    });
}

/// Manager SID closed and started afresh with FIRST (its digest and open decisions): the rotation past
/// `agents-manager-context` and the restart of a manager made one.  The hub session, its row, workers and budget stay.
pub async fn rotate(hub: &super::super::Hub, front: &dyn Host, sid: &str, first: Draft) -> bool {
    let Ok(old) = hub.find_process(sid) else {
        return false;
    };
    close_for_swap(&old, life::SwapKind::Rotate).await;
    if read_rows(hub, Some(sid)).await.is_empty() {
        return false;
    }
    let cell = old.cell().clone();
    let Some(epoch) = old.reattach_row().await else {
        return false;
    };
    cell.apply(life::Event::Launching {
        how: life::How::Fresh(Box::new(first)),
    });
    cell.run_launch(front, epoch).await.is_ok()
}

/// OLD's agent ends so another conversation can take its hub session (SWAP: a rotation, a rewind): `Detached` in its
/// row, its transcript and queue kept, what is bound to its process (the gateway registration, the MCP session) gone.
pub async fn close_for_swap(old: &Arc<Session>, swap: life::SwapKind) {
    old.detach_for_swap(swap).await;
}

/// Session SID's recorded role is now ROLE (the user made it a manager): the one writer of a role change. The row first;
/// once it has the role, the cell's view of the row in the same call, so every reader of the session's role (its
/// matrix columns, its socket, its tools' checks) reads the new role at once, with no rotation to carry it (F6b). A row
/// that is not written leaves the view as it was.
pub async fn record_role(hub: &super::super::Hub, sid: &str, role: &str) {
    let Some(db) = hub.db() else {
        return;
    };
    if let Err(e) = store::set_role(db, sid, role).await {
        tracing::warn!(sid, "cannot record a session's role: {e}");
        return;
    }
    if let Ok(cell) = hub.find_cell(sid) {
        cell.recorded_role(role);
    }
}

impl Session {
    /// Its role, as its row says now (its cell's view of the row; F6b): never a copy of its own.
    pub fn role(&self) -> Role {
        self.cell().role()
    }
    pub fn parent(&self) -> Option<&str> {
        self.parent.as_deref()
    }
    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    /// The subagents this session ran (Claude Code's `Task` tool), from its tool calls so far.
    pub fn subagents(&self) -> Vec<crate::work::subagents::Child> {
        let st = lock(&self.state);
        let calls: Vec<crate::work::subagents::ToolCall> = st
            .entries
            .iter()
            .filter(|e| e.kind == EntryType::Tool)
            .filter_map(|e| {
                let id = e.rest.get("id").and_then(Value::as_str)?.to_string();
                let meta = st.tool_meta.get(&id);
                Some(crate::work::subagents::ToolCall {
                    name: meta.and_then(|m| m.name.clone()),
                    parent: meta.and_then(|m| m.parent.clone()),
                    raw_input: e.rest.get("rawInput").cloned(),
                    id,
                })
            })
            .collect();
        crate::work::subagents::group(&self.id, &calls)
    }

    /// The command of the shell step running now (one a permission wait cut into counts), if one is: the trace
    /// supervisor traces a wrapper's offer only when it is this command ([`crate::work::trace`]).
    pub fn open_shell_command(&self) -> Option<String> {
        let st = lock(&self.state);
        [st.cur.as_ref(), st.stash.as_ref()]
            .into_iter()
            .flatten()
            .find_map(|s| s.tool_id.as_deref().and_then(|id| st.tool_command(id)))
    }

    /// Where the user's messages to this session come from, as an ask records it.
    pub(super) fn ask_channel(&self) -> &'static str {
        match (self.role(), &self.document) {
            (Role::Manager, _) => "manager",
            (_, Some(_)) => "brainstorm",
            _ => "chat",
        }
    }

    /// Whether the session's folder is one the user trusted (`trusted-folders.toml`, [`fylgja::trust`]): fail closed.  A
    /// problem with the file is said once per change to every editor.
    pub(super) async fn cwd_trusted(&self) -> bool {
        let env = runstav::paths::Env::process();
        let Some(home) = env.vars.get(stig::HOME_VAR).cloned() else {
            return false;
        };
        let file = runstav::paths::state_dir(&env).join("trusted-folders.toml");
        let (hub, cwd) = (self.hub.clone(), self.cwd.clone());
        let Ok(answer) = saman::blocking::FS
            .run("einherjar-trust", move |b| {
                hub.trust.trusts(b, &file, Path::new(&home), &cwd)
            })
            .await
        else {
            return false;
        };
        if let (Some(problem), Some(front)) = (answer.problem, self.hub.get()) {
            tracing::warn!("{problem}");
            front.broadcast(
                "notice",
                json!({"source": "hub", "level": "warning", "key": "trusted-folders", "life": "event",
                       "text": format!("no folder you trusted counts for git reads: {problem}")}),
            );
        }
        answer.trusted
    }

    /// The transcript entries that carry one of MIDS as their `messageId`, at most CAP.
    pub fn entries_for(
        &self,
        mids: &std::collections::HashSet<String>,
        cap: usize,
    ) -> Vec<(u64, runstav::methods::agents::Entry)> {
        lock(&self.state)
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| {
                e.rest
                    .get("messageId")
                    .and_then(Value::as_str)
                    .is_some_and(|m| mids.contains(m))
            })
            .take(cap)
            .map(|(i, e)| (i as u64, super::super::wire::with_blocks(e.clone())))
            .collect()
    }

    /// SLICE of this session as a manager agent is told it ([`crate::private_entry::told`]).
    pub async fn for_an_agent(
        &self,
        slice: runstav::methods::agents::Slice,
    ) -> runstav::methods::agents::Slice {
        crate::private_entry::told(self.hub.get().as_deref(), self.cwd.clone(), slice).await
    }
}

/// What a session says when the copy that it went on in is gone.
const COPY_GONE: &str = "The copy of this conversation is gone from drgnx's state folder. The original is in \
    Earlier conversations again: press Go on there.";

/// Why one attempt of a launch did not give a running session.
enum Failed {
    /// The attempt failed (WHY, as the row's step takes it): the row steps, and the next attempt, if any, follows.
    Attempt(life::LaunchFail, Error),
    /// The row waits on no such launch, or the session ended while it ran: nothing to step.
    Gone(Error),
}

/// The seq of session SID's last step in the step table, 0 when it has none (or the table cannot be read).
pub(super) async fn last_step(db: &norn::store::CoordDb, sid: &str) -> i64 {
    let key = format!("session:{sid}");
    db.read(move |c| {
        Ok(c.query_row(
            "select coalesce(max(seq), 0) from step where session = ?1",
            [&key],
            |r| r.get(0),
        )?)
    })
    .await
    .unwrap_or(0)
}

impl SessionCell {
    /// The launch of EPOCH, which the row waits on (`Starting`, or `Resuming` with no retry pending), run: the one
    /// path every [`life::Effect::Launch`] takes, a door's, a restart's, a retry's, a swap's.  It is done as the row's
    /// [`life::How`] says, under the session's own id, row, transcript and queue; the level a fork landed at (none for
    /// any other way back), or why it is not running.  An attempt that fails is a [`life::Event::LaunchFailed`] step of
    /// the row: its next attempt (a resume that could not restore its conversation starts a new one at once) follows
    /// here, its retry at the backoff on the cell's timer, or `LaunchFailed`/the session's end.  Each attempt touches
    /// only the resources it made; the session's MCP socket is not one.
    pub async fn run_launch(
        self: &Arc<Self>,
        front: &dyn Host,
        epoch: u64,
    ) -> Result<Option<RestoreLevel>, Error> {
        let mut epoch = epoch;
        // the process that left is gone first: its transcript written, its asks ended by the session's id (which would
        // end the restore begun below too)
        self.left().await;
        // the session is being restored from here, whatever door launched it (a restart's row, a send, a wake, a retry):
        // its socket serves while the launch runs, and what it writes before the attempt restores its ask is held for
        // that ask, not dropped. Every attempt that succeeds restores it; when none does, nothing will (NoRestore)
        let asks = front.asks().handle();
        asks.restoring(&self.id);
        let failed = |e: Error| {
            asks.send(crate::work::asks::AskEv::NoRestore {
                session: self.id.clone(),
            });
            Err(e)
        };
        loop {
            let (why, err) = match self.attempt(front, epoch).await {
                Ok(level) => return Ok(level),
                Err(Failed::Gone(e)) => return failed(e),
                Err(Failed::Attempt(why, e)) => (why, e),
            };
            let fx = self.apply(life::Event::LaunchFailed { epoch, why });
            self.commit(None).await;
            // a first start that failed ends the session (no process ran: its own list only)
            self.clean_up(&fx, None, Going::Exited).await;
            match life::launch_epoch(&fx) {
                Some(next) => epoch = next,
                None => return failed(err),
            }
        }
    }

    /// One attempt of the launch of EPOCH ([`SessionCell::run_launch`]).
    async fn attempt(
        self: &Arc<Self>,
        front: &dyn Host,
        epoch: u64,
    ) -> Result<Option<RestoreLevel>, Failed> {
        let hub = front.agent_hub();
        let cell = self.clone();
        let Some(rec) = read_rows(hub, Some(&self.id)).await.into_iter().next() else {
            return Err(Failed::Gone(internal(format!(
                "session {} is not recorded",
                self.id
            ))));
        };
        let (sid, name, profile_name, role, cwd, task, job, acp, parent, at) = rec;
        // its notes, as `asession` keeps them
        let meta = match hub.db() {
            Some(db) => store::read_meta(db, &sid).await.unwrap_or_else(|e| {
                tracing::warn!(sid, "the session's notes not read: {e}");
                Value::Null
            }),
            None => Value::Null,
        };
        let how = match self.life() {
            life::Life::Starting { epoch: e } if e == epoch => life::How::Resume,
            life::Life::Resuming {
                epoch: e,
                how,
                retry_at: None,
                ..
            } if e == epoch => how,
            _ => {
                return Err(Failed::Gone(invalid(
                    "sid",
                    format!("session {sid} is not waiting to launch"),
                )));
            }
        };
        // a conversation that went on in a copy is nowhere else: without it nothing starts in its place
        if how == life::How::Resume
            && let Some(copy) = meta.get("copy").and_then(Value::as_str)
        {
            let copy = PathBuf::from(copy);
            let there = crate::clock::blocking(move |b| eitri::fs::present(b, copy)).await;
            if matches!(there, Ok(false)) {
                return Err(Failed::Attempt(
                    life::LaunchFail::CopyGone {
                        why: COPY_GONE.to_owned(),
                    },
                    invalid("sid", COPY_GONE),
                ));
            }
        }
        // a restart cut its sent turn off: the transcript says so before the queue goes on
        let interrupted = cell.row().turn == life::TurnMark::Interrupted;
        let Some(profile) = find_profile(front, &profile_name) else {
            tracing::warn!(
                sid,
                "session not resumed: no agent profile {profile_name:?}"
            );
            return Err(Failed::Attempt(
                life::LaunchFail::ProfileGone {
                    name: profile_name.clone(),
                },
                invalid("profile", format!("no agent profile {profile_name:?}")),
            ));
        };
        let ident = Ident {
            id: sid.clone(),
            name,
            started: at,
            role: serde_json::from_value(json!(role)).unwrap_or(Role::Chat),
            cwd: PathBuf::from(&cwd),
            task: task.clone(),
            job: job.clone(),
            parent,
            about: meta
                .get("about")
                .and_then(Value::as_str)
                .map(str::to_string),
            document: meta
                .get("document")
                .and_then(Value::as_str)
                .map(PathBuf::from),
        };
        let role_of = serde_json::from_value(json!(role)).unwrap_or(Role::Chat);
        // what the editor's modules added at its start goes again
        let env = kept_env(front, &sid, &meta);
        // and the session's own choice of writing style (none: the setting in effect now)
        let style = super::spawn::style_of_meta(&meta);
        let again = |attach: Attach| {
            let (front, profile, sid, cwd, task, job, env, style) = (
                front,
                profile.clone(),
                sid.clone(),
                cwd.clone(),
                task.clone(),
                job.clone(),
                env.clone(),
                style.clone(),
            );
            async move {
                launch(
                    front,
                    &profile,
                    role_of,
                    &sid,
                    Path::new(&cwd),
                    &attach,
                    (task.as_deref(), job.as_deref(), &env, style.as_deref()),
                )
                .await
            }
        };
        // `session/resume`, else `session/load` (both inside `launch`); a conversation that cannot be restored is the
        // row's step (`Unrestorable`): the next attempt is a fresh one told what happened (its transcript stays)
        let attach = match &how {
            life::How::Resume => Attach::Resume(acp.clone()),
            life::How::Fresh(_) => Attach::New,
            life::How::Fork(f) => f.attach.clone(),
        };
        let (l, rx) = match again(attach).await {
            Ok(launched) => launched,
            Err(e) if how == life::How::Resume && e.code == ErrorCode::Internal => {
                tracing::warn!(
                    sid,
                    "session cannot be resumed ({}); starting it afresh",
                    e.message
                );
                // the summary handoff (Task 26): a new session on the same hub id, told what the old one left
                let (handoff, records) = super::super::handoff::summary(
                    front,
                    &sid,
                    Path::new(&cwd),
                    task.as_deref(),
                    None,
                )
                .await;
                let why = life::LaunchFail::Unrestorable {
                    why: e.message.clone(),
                    notice: Some(Box::new(Draft::new(
                        Facts {
                            records,
                            ..Default::default()
                        },
                        format!("{RESTART_NOTICE}\n\n{handoff}"),
                        Some(Out::fixed(RESTART_NOTICE, &[])),
                    ))),
                };
                return Err(Failed::Attempt(why, e));
            }
            Err(e) => {
                tracing::warn!(sid, "session not started: {}", e.message);
                let why = life::LaunchFail::Refused {
                    why: e.message.clone(),
                };
                return Err(Failed::Attempt(why, e));
            }
        };
        let fresh = how != life::How::Resume;
        let level = l.level;
        let workspace = norn::project::folder::workspace_of(front.tools().db(), &ident.cwd).await;
        let project_note = l.project_note.clone();
        let (s, done) = assemble(ident, workspace, cell, &profile, l, front, hub.step_bus());
        // a manager's restart or rotation, and a resume that could not restore, are told FIRST; a fork what its level
        // needs
        let (told, hold) = match how {
            life::How::Fork(f) => {
                let life::ForkHow {
                    attach,
                    told,
                    summary,
                    message,
                } = *f;
                let wanted = match attach {
                    Attach::Fork { level, .. } => Some(level),
                    _ => Some(RestoreLevel::Summary),
                };
                if level == wanted {
                    (told, false)
                } else {
                    match message {
                        Some(m) => (Some(summary.followed_by(m)), false),
                        None => (Some(summary), true),
                    }
                }
            }
            life::How::Fresh(first) => (Some(*first), false),
            life::How::Resume => (None, false),
        };
        // judged as the new conversation takes it, and again when it leaves the queue
        let told = match told {
            Some(draft) => draft.judge(front, &sid).await,
            None => None,
        };
        if fresh && let Some(db) = hub.db() {
            insert_row(db, &s).await;
        }
        // the transcript as it was, read off the hub's workers
        let kept = match s.store.clone() {
            Some(store) => {
                let id = sid.clone();
                crate::clock::blocking(move |b| store.load(b, &id))
                    .await
                    .ok()
            }
            None => None,
        };
        // `RATATOSKR_TEST_RESTORE_DELAY_MS` (test-hooks): the restore comes that late, as on a loaded machine, while the
        // session's socket already serves
        #[cfg(feature = "test-hooks")]
        if let Some(ms) =
            stig::var("RATATOSKR_TEST_RESTORE_DELAY_MS").and_then(|v| v.parse::<u64>().ok())
        {
            crate::clock::sleep(std::time::Duration::from_millis(ms)).await;
        }
        // the ask it goes on under: its last user message (a worker has none: it takes the ask that dispatched it),
        // told before the session can write (its first prompt, and what its jobs wake it with, come after this)
        s.asks.restoring(&sid);
        s.asks.restore(
            &sid,
            kept.as_ref()
                .and_then(|entries| last_user_message(entries, s.ask_channel())),
        );
        // its Always grants as its records keep them, revoked ones too: a revoked one is asked again (F4)
        s.grants
            .restore(load_grants(&front.writer().db, &sid).await);
        if let Some(entries) = kept {
            // its steps go on from its last in the step table: an entry's `step` is that table's seq
            let last = last_step(&front.writer().db, &sid).await;
            let mut st = lock(&s.state);
            st.flushed = entries.len();
            st.entries = entries;
            st.steps_begun = st.steps_begun.max(last);
            // a tool call that still runs in it ran in a process that is gone (an exit marks its own: this is a restart's);
            // each is a revision of the file at the next flush
            st.orphan_running("hub-restarted");
            if interrupted {
                let mut rest = Map::new();
                rest.insert("stop".into(), json!("Interrupted"));
                rest.insert("why".into(), json!("hub-restarted"));
                st.push(EntryType::Stop, rest);
            }
            drop(st);
            s.flush_transcript();
        }
        // after the transcript as it was: said again only when the names changed
        s.say_left_out(project_note);
        // the queue and the holds as the row keeps them (a restart's through its rules: a pause on a turn that is gone
        // drops with it, a wheel being taken is held), what it is told first at the queue's front (a fork's, a fresh
        // start's), held when a fork's summary waits for the user's message; the core is made from it as the launch lands
        let told = told.map(|out| Queued::new(out, Origin::Hub));
        let Some(first) = s.landed(epoch, told, hold) else {
            // a stop or a kill reached the session while its agent launched: the session has ended, and the process
            // that came up goes with no session to serve
            tracing::info!(
                sid,
                epoch,
                "the session ended while it launched; its new process goes"
            );
            s.end_launched().await;
            return Err(Failed::Gone(invalid(
                "sid",
                format!("session {sid} ended while it launched"),
            )));
        };
        // the row is `Live` from `landed`, and the process is in the cell's slot from the same step: a wake or a send
        // that comes while the row is written reaches it
        // the user held its wheel when the hub ended: still held, from the same snapshot
        if lock(&s.state).core().wheel().is_some() {
            s.pair.hold(&sid, true);
        }
        // a job it started still runs (re-attached before the sessions): it waits for it as before the restart
        let waiting = s.has_jobs();
        if waiting && s.status() != SessionStatus::Busy {
            lock(&s.state).step_begin(StepClass::JobWait, None);
        }
        s.commit().await;
        // `RATATOSKR_TEST_RESUME_INSERT_DELAY_MS` (test-hooks): the launch ends that late after its row has landed
        // (before the agent is read and its first turn sent), as when the machine is loaded
        #[cfg(feature = "test-hooks")]
        if let Some(ms) =
            stig::var("RATATOSKR_TEST_RESUME_INSERT_DELAY_MS").and_then(|v| v.parse::<u64>().ok())
        {
            crate::clock::sleep(Duration::from_millis(ms)).await;
            // the event a row waits for: no await from here to the launch's look at the cell
            tracing::info!(sid = s.id, "the launch goes on after its test delay");
        }
        // after the row has landed: a kill, a stop or a swap meanwhile took the process, and cleans it up
        if !s.cell().serves(&s) {
            return Err(Failed::Gone(internal(format!(
                "session {} ended while it launched",
                s.id
            ))));
        }
        super::spawn::follow_folder(front, &s);
        crate::stall::spawn("session:run", s.clone().run(rx, done));
        // what the launch decided (its first turn), now that the session serves its sid; then the wait on its jobs
        s.perform(first);
        if waiting {
            s.apply(life::Event::JobsRunning);
            s.persist();
        }
        s.changed();
        Ok(level)
    }
}

/// The last words the user said to a session, from its transcript ENTRIES: its current ask after a restart (CHANNEL is
/// where they came from). None when there are none.
pub(super) fn last_user_message(
    entries: &[Entry],
    channel: &str,
) -> Option<crate::work::asks::LastMessage> {
    let e = entries.iter().rev().find(|e| {
        e.kind == EntryType::User
            && e.rest.get("origin").is_none()
            && e.rest.get("before").is_none()
    })?;
    Some(crate::work::asks::LastMessage {
        text: e.rest.get("text").and_then(Value::as_str)?.to_string(),
        channel: channel.to_string(),
        message_id: e
            .rest
            .get("key")
            .and_then(Value::as_str)
            .map(str::to_string),
    })
}

/// The session SID running: as it is when its process runs; resumed when it has none (closed on a job, its agent
/// exited, down since the hub's start: started again on the same ACP session), through its cell
/// ([`SessionCell::door`]).  The resume is single-flight: its row goes `Resuming` (written first) in one step, and a
/// second caller meanwhile launches nothing, it waits for that launch ([`life::Effect::Join`]).
pub async fn resume_closed(
    hub: &super::super::Hub,
    front: &dyn Host,
    sid: &str,
) -> Result<Arc<Session>, Error> {
    hub.cell(front, sid)
        .await?
        .door(front, life::Event::Resume, None)
        .await?
        .ok_or_else(|| no_session(sid))
}

/// The process the launch of EPOCH installs on CELL, once it has (WATCH: the cell's changes); an error when the row
/// stops waiting on a launch (its end).
pub(super) async fn join(
    cell: &Arc<SessionCell>,
    epoch: u64,
    mut watch: tokio::sync::watch::Receiver<u64>,
) -> Result<Arc<Session>, Error> {
    loop {
        if let Some(s) = cell.process()
            && s.epoch() >= epoch
        {
            return Ok(s);
        }
        // the launch lands on the row before the cell has its process
        let life = cell.life();
        let pending = matches!(
            life,
            life::Life::Starting { .. } | life::Life::Resuming { .. }
        ) || life::process(&life).is_some_and(|e| e >= epoch);
        if !pending {
            return Err(internal(format!("session {} cannot be resumed", cell.id)));
        }
        if watch.changed().await.is_err() {
            return Err(internal(format!("session {} is gone", cell.id)));
        }
    }
}
