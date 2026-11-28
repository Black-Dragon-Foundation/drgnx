//! Sessions across a restart and a swap: the rows read back, a resume, a relaunch, a rotate.

use super::*;

/// The rows `asession` kept, as sessions again after a restart (`session/resume`, else `session/load`): the
/// transcript read back, the held queue restored and its first prompt delivered.  A session whose profile is gone,
/// or whose agent will not resume, stays in the table for the next start.
pub async fn resume_all(hub: &super::super::Hub, front: &dyn Host) {
    let files = front.dirs().get().map(|d| transcript::Store::new(&d.hub));
    for row in read_rows(hub, None).await {
        // the files its state was kept in before `asession` kept it are never read: gone at the first start
        if let Some(files) = files.clone() {
            let sid = row.0.clone();
            if let Ok(Err(e)) = crate::clock::blocking(move || files.remove_old_files(&sid)).await {
                tracing::warn!(sid = row.0, "old session files not removed: {e}");
            }
        }
        if hub.find(&row.0).is_ok() {
            continue;
        }
        if row.3 == "manager" && restart_manager_from_graph(hub, front, &row).await {
            continue;
        }
        resume_row(hub, front, row).await;
    }
}

/// Session SID's Always grants as its records keep them (`always:SID:KEY`, revoked ones too), oldest first: what its
/// ledger is restored from at a launch.
pub async fn load_grants(
    _db: &norn::store::CoordDb,
    _sid: &str,
) -> Vec<runstav::methods::agents::Grant> {
    Vec::new()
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

/// The recorded sessions (only ONLY when given), oldest first.
pub async fn read_rows(hub: &super::super::Hub, only: Option<&str>) -> Vec<Row> {
    let Some(db) = hub.db() else {
        return Vec::new();
    };
    let only = only.map(str::to_string);
    match db
        .read(move |c| {
            let mut q = c.prepare(
                "select sid, name, profile, role, cwd, task, job, acp, parent, at from asession order by at",
            )?;
            let it = q.query_map([], |r| {
                Ok((
                    r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?,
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

/// A manager restarted from the graph (Task 25): a new agent session in the same hub session, told its digest and open
/// decisions read back from Urdr instead of its conversation.  False (no profile, no launch): it resumes like any
/// session.
pub(super) async fn restart_manager_from_graph(
    hub: &super::super::Hub,
    front: &dyn Host,
    row: &Row,
) -> bool {
    front.mcp().mark_manager(&row.0);
    let first = crate::manager::restart_prompt(front, &row.0).await;
    // an open socket from before has the plain tool list
    crate::soft::done(front.mcp().close(&row.0).await, "session");
    resume_row_with(hub, front, row.clone(), Some(first)).await
}

/// Manager SID closed and started afresh with FIRST (its digest and open decisions): the rotation past
/// `agents-manager-context` and the restart of a manager made one.  The hub session, its row, workers and budget stay.
pub async fn rotate(hub: &super::super::Hub, front: &dyn Host, sid: &str, first: String) -> bool {
    let Ok(old) = hub.find(sid) else {
        return false;
    };
    close_for_swap(front, &old).await;
    let Some(row) = read_rows(hub, Some(sid)).await.into_iter().next() else {
        return false;
    };
    resume_row_with(hub, front, row, Some(first)).await
}

/// OLD's agent ends so another conversation can take its hub session (a rotation, a rewind): its transcript and queue
/// kept on disk, its gateway registration and MCP session closed.  Its row stays.
pub async fn close_for_swap(front: &dyn Host, old: &Session) {
    old.close_now().await;
    gateway_gone(front, &old.id).await;
    crate::soft::done(front.mcp().close(&old.id).await, "session");
}

/// Session SID's recorded role is now ROLE (the user made it a manager).
pub async fn record_role(hub: &super::super::Hub, sid: &str, role: &str) {
    let (s, r) = (sid.to_owned(), role.to_owned());
    if let Some(db) = hub.db()
        && let Err(e) = db
            .write(move |c| Ok(c.execute("update asession set role = ?2 where sid = ?1", (s, r))?))
            .await
    {
        tracing::warn!(sid, "cannot record a session's role: {e}");
    }
}

impl Session {
    pub fn role(&self) -> Role {
        self.role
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
        match (self.role, &self.document) {
            (Role::Manager, _) => "manager",
            (_, Some(_)) => "brainstorm",
            _ => "chat",
        }
    }

    /// Whether the session's folder is one the user trusted (`trusted-folders.eld`, [`super::super::trust`]): fail closed.  A
    /// problem with the file is said once per change to every editor.
    pub(super) fn cwd_trusted(&self) -> bool {
        let env = runstav::paths::Env::process();
        let Some(home) = env.vars.get(stig::HOME_VAR) else {
            return false;
        };
        let file = runstav::paths::state_dir(&env).join("trusted-folders.eld");
        let answer = super::super::trust::trusts(&file, Path::new(home), &self.cwd);
        if let (Some(problem), Some(front)) = (answer.problem, self.hub.get()) {
            tracing::warn!("{problem}");
            front.broadcast(
                "notice",
                json!({"source": "hub", "severity": "warn", "id": "trusted-folders", "life": "event",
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
}

/// ROW as a running session again: `session/resume`, else `session/load`; its transcript and held queue read back
/// and its first prompt delivered.  A session whose profile is gone or whose agent will not resume stays in the table.
pub(super) async fn resume_row(hub: &super::super::Hub, front: &dyn Host, row: Row) -> bool {
    resume_row_with(hub, front, row, None).await
}

/// [`resume_row`], or with FIRST (a manager's restart or rotation, Task 25): a new agent session in the same hub
/// session, no `session/resume`, that is told FIRST (its digest and open decisions) instead of [`RESTART_NOTICE`].
pub(super) async fn resume_row_with(
    hub: &super::super::Hub,
    front: &dyn Host,
    row: Row,
    first: Option<String>,
) -> bool {
    let again = match first {
        Some(f) => Again::Fresh(f),
        None => Again::Resume,
    };
    relaunch(hub, front, row, again).await.is_ok()
}

/// How [`relaunch`] brings a recorded session back.
pub enum Again {
    /// Its recorded conversation (`session/resume`, else `session/load`), else a fresh one told what happened.
    Resume,
    /// A fresh conversation told this first (a manager's restart or rotation).
    Fresh(String),
    /// A fork (a rewind): ATTACH, its new conversation told TOLD first when the fork lands at its own level.  When it
    /// lands at Summary instead (the agent cannot fork, or the fork failed), it is told SUMMARY and the user's
    /// MESSAGE; with no message the summary waits, held, at the queue's front, so no turn starts unasked.
    #[cfg_attr(not(test), allow(dead_code, reason = "made by the rewind"))]
    Fork {
        attach: Attach,
        told: Option<String>,
        summary: String,
        message: Option<String>,
    },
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

/// ROW's session running again as AGAIN says, under its own id, row, transcript and queue: the level a fork landed at
/// (none for any other way back), or why it is not running.  The row's conversation is written only once the launch
/// has landed, so a launch that fails leaves the row as it was, resumable.
pub async fn relaunch(
    hub: &super::super::Hub,
    front: &dyn Host,
    row: Row,
    again_how: Again,
) -> Result<Option<RestoreLevel>, Error> {
    let (sid, name, profile_name, role, cwd, task, job, acp, parent, at) = row;
    // a worker a manager started gets back what the manager delegated, before its first tool call
    if parent.is_some() {
        crate::manager::restore_delegation(front, &sid).await;
    }
    let Some(profile) = find_profile(front, &profile_name) else {
        tracing::warn!(
            sid,
            "session not resumed: no agent profile {profile_name:?}"
        );
        return Err(invalid(
            "profile",
            format!("no agent profile {profile_name:?}"),
        ));
    };
    // its notes and its row, as `asession` keeps them
    let (meta, kept_row) = match hub.db() {
        Some(db) => (
            store::read_meta(db, &sid).await.unwrap_or_else(|e| {
                tracing::warn!(sid, "the session's notes not read: {e}");
                Value::Null
            }),
            store::read(db, &sid).await.unwrap_or_else(|e| {
                tracing::warn!(sid, "the session's row not read: {e}");
                None
            }),
        ),
        None => (Value::Null, None),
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
    let again = |attach: Attach| {
        let (front, profile, sid, cwd, task, job, env) = (
            front,
            profile.clone(),
            sid.clone(),
            cwd.clone(),
            task.clone(),
            job.clone(),
            env.clone(),
        );
        async move {
            launch(
                front,
                &profile,
                role_of,
                &sid,
                Path::new(&cwd),
                &attach,
                (task.as_deref(), job.as_deref(), &env),
            )
            .await
        }
    };
    // `session/resume`, else `session/load` (both inside `launch`), else the summary handoff of Task 26, else a fresh
    // session that is told what happened (its transcript stays)
    let mut handoff: Option<String> = None;
    let tried = match &again_how {
        Again::Resume => Some(again(Attach::Resume(acp.clone())).await),
        Again::Fresh(_) | Again::Fork { .. } => None,
    };
    let (l, rx, fresh) = match tried {
        None => {
            let attach = match &again_how {
                Again::Fork { attach, .. } => attach.clone(),
                _ => Attach::New,
            };
            match again(attach).await {
                Ok((l, rx)) => (l, rx, true),
                Err(e) => {
                    tracing::warn!(sid, "session not started afresh: {}", e.message);
                    return Err(e);
                }
            }
        }
        Some(Ok((l, rx))) => (l, rx, false),
        Some(Err(e)) if e.code == ErrorCode::Internal => {
            tracing::warn!(
                sid,
                "session cannot be resumed ({}); starting it afresh",
                e.message
            );
            // the summary handoff (Task 26): a new session on the same hub id, told what the old one left
            handoff = Some(
                super::super::handoff::summary(front, &sid, Path::new(&cwd), task.as_deref(), None)
                    .await,
            );
            match again(Attach::New).await {
                Ok((l, rx)) => (l, rx, true),
                Err(e) => {
                    tracing::warn!(sid, "session not resumed: {}", e.message);
                    return Err(e);
                }
            }
        }
        Some(Err(e)) => {
            tracing::warn!(sid, "session not resumed: {}", e.message);
            return Err(e);
        }
    };
    let level = l.level;
    let (s, done) = assemble(ident, &profile, l, front, hub.step_bus());
    // a manager's restart or rotation is told FIRST; a fork what its level needs; any other fresh start the notice
    // and the summary handoff
    let (told, hold, reattach) = match again_how {
        Again::Fork {
            attach,
            told,
            summary,
            message,
        } => {
            let wanted = match attach {
                Attach::Fork { level, .. } => Some(level),
                _ => Some(RestoreLevel::Summary),
            };
            if level == wanted {
                (told, false, true)
            } else {
                match message {
                    Some(m) => (Some(format!("{summary}\n\n{m}")), false, true),
                    None => (Some(summary), true, true),
                }
            }
        }
        Again::Fresh(f) => (fresh.then_some(f), false, false),
        Again::Resume => (
            fresh.then(|| match handoff {
                Some(h) => format!("{RESTART_NOTICE}\n\n{h}"),
                None => RESTART_NOTICE.to_string(),
            }),
            false,
            false,
        ),
    };
    if fresh && let Some(db) = hub.db() {
        insert_row(db, &s).await;
    }
    // the transcript as it was, read off the hub's workers
    let kept = match s.store.clone() {
        Some(store) => {
            let id = sid.clone();
            crate::clock::blocking(move || store.load(&id)).await.ok()
        }
        None => None,
    };
    // the ask it goes on under: its last user message (a worker has none: it takes the ask that dispatched it),
    // told before the session can write (its first prompt, and what its jobs wake it with, come after this)
    s.asks.restoring(&sid);
    s.asks.restore(
        &sid,
        kept.as_ref()
            .and_then(|entries| last_user_message(entries, s.ask_channel())),
    );
    if let Some(entries) = kept {
        // its steps go on from its last in the step table: an entry's `step` is that table's seq
        let last = last_step(&front.writer().db, &sid).await;
        let mut st = lock(&s.state);
        st.flushed = entries.len();
        st.entries = entries;
        st.steps_begun = st.steps_begun.max(last);
    }
    // a fork's first words come through the core's reattach, after the queue the swap kept
    let (resume_told, reattach_told) = if reattach {
        (None, Some(told))
    } else {
        (told, None)
    };
    // the queue and the holds as the row kept them, through the restart rules (a pause on a turn that is gone drops
    // with it, a wheel being taken is held); its version goes on from the row's
    let row = kept_row.map_or_else(life::Row::new, |r| life::restart(&r, now_ms()).0);
    {
        let mut st = lock(&s.state);
        st.core = life::core_of(&row);
        st.core.resume(row.queue.clone(), hold, resume_told);
        st.row = row;
    }
    // the user held its wheel when the hub ended: still held, from the same snapshot
    if lock(&s.state).core.wheel().is_some() {
        s.pair.hold(&sid, true);
    }
    // a job it started still runs (re-attached before the sessions): it waits for it as before the restart
    let waiting = s.has_jobs();
    {
        let mut st = lock(&s.state);
        st.core.ready(waiting);
        if waiting {
            st.step_begin(StepClass::JobWait, None);
        }
    }
    // `RATATOSKR_TEST_RESUME_INSERT_DELAY_MS` (test-hooks): the session is back in the hub's table that late after its
    // agent has resumed or loaded, as when the machine is loaded (a restart serves while it brings the sessions back)
    #[cfg(feature = "test-hooks")]
    if let Some(ms) = std::env::var("RATATOSKR_TEST_RESUME_INSERT_DELAY_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
    {
        crate::clock::sleep(Duration::from_millis(ms)).await;
    }
    hub.insert(s.clone());
    crate::stall::spawn("session:run", s.clone().run(rx, done));
    s.changed();
    if waiting {
        s.close_when_idle();
    }
    match reattach_told {
        Some(told) => s.reattach(told),
        None => s.next(),
    }
    Ok(level)
}

/// The last words the user said to a session, from its transcript ENTRIES: its current ask after a restart (CHANNEL is
/// where they came from). None when there are none.
pub(super) fn last_user_message(
    entries: &[Entry],
    channel: &str,
) -> Option<crate::work::asks::LastMessage> {
    let e = entries
        .iter()
        .rev()
        .find(|e| e.kind == EntryType::User && e.rest.get("origin").is_none())?;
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

/// The session SID if it was closed while it waited on a job: resumed now (its agent started again on the same
/// ACP session) and the session in the hub is the new one.
pub async fn resume_closed(
    hub: &super::super::Hub,
    front: &dyn Host,
    sid: &str,
) -> Result<Arc<Session>, Error> {
    let old = hub.find(sid)?;
    if !old.is_closed() {
        return Ok(old);
    }
    let rows = read_rows(hub, Some(sid)).await;
    let Some(row) = rows.into_iter().next() else {
        return Err(internal(format!(
            "session {sid} is closed and not recorded"
        )));
    };
    if !resume_row(hub, front, row).await {
        return Err(internal(format!("session {sid} cannot be resumed")));
    }
    hub.find(sid)
}
