//! Sessions across a restart and a swap: the rows read back, a resume, a relaunch, a rotate.

use super::*;

/// The rows `asession` kept, as sessions again after a restart (`session/resume`, else `session/load`): the
/// transcript read back, the held queue restored and its first prompt delivered.  A session whose profile is gone,
/// or whose agent will not resume, stays in the table for the next start.
pub async fn resume_all(hub: &super::super::Hub, front: &dyn Host) {
    // the tombstones older than `agents.ended-days` go first
    if let Some(db) = hub.db() {
        let days = front
            .settings()
            .effective("agents.ended-days", None)
            .and_then(|(v, _)| v.as_u64())
            .unwrap_or(7);
        let before = now_ms().saturating_sub(days.saturating_mul(86_400_000));
        match store::prune_ended(db, before).await {
            Ok(0) => {}
            Ok(n) => tracing::info!(n, "ended sessions' rows pruned"),
            Err(e) => tracing::warn!("ended sessions' rows not pruned: {e}"),
        }
    }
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
    resume_row_with(hub, front, row.clone(), Some(first), None).await
}

/// Manager SID closed and started afresh with FIRST (its digest and open decisions): the rotation past
/// `agents-manager-context` and the restart of a manager made one.  The hub session, its row, workers and budget stay.
pub async fn rotate(hub: &super::super::Hub, front: &dyn Host, sid: &str, first: String) -> bool {
    let Ok(old) = hub.find(sid) else {
        return false;
    };
    close_for_swap(&old, life::SwapKind::Rotate).await;
    let Some(row) = read_rows(hub, Some(sid)).await.into_iter().next() else {
        return false;
    };
    let from = old.reattach_row().await.map(|_| old);
    resume_row_with(hub, front, row, Some(first), from).await
}

/// OLD's agent ends so another conversation can take its hub session (SWAP: a rotation, a rewind): `Detached` in its
/// row, its transcript and queue kept, what is bound to its process (the gateway registration, the MCP session) gone.
pub async fn close_for_swap(old: &Arc<Session>, swap: life::SwapKind) {
    old.detach_for_swap(swap).await;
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
    resume_row_with(hub, front, row, None, None).await
}

/// [`resume_row`], or with FIRST (a manager's restart or rotation, Task 25): a new agent session in the same hub
/// session, no `session/resume`, that is told FIRST (its digest and open decisions) instead of [`RESTART_NOTICE`].
/// FROM: the session in the hub's table whose row resumes (none: the row as a restart reads it back).
pub(super) async fn resume_row_with(
    hub: &super::super::Hub,
    front: &dyn Host,
    row: Row,
    first: Option<String>,
    from: Option<Arc<Session>>,
) -> bool {
    let again = match first {
        Some(f) => Again::Fresh(f),
        None => Again::Resume,
    };
    relaunch(hub, front, row, again, from).await.is_ok()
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

/// The row cell a launch lands on, and its epoch: FROM's own cell (no copy: what reaches FROM while the launch runs is
/// in it), when it is resuming (a resume in the hub, a swap); else a cell of KEPT, the row a restart reads back,
/// through the restart rules at NOW (none kept: a new session's).  None when it is not to launch.
fn launch_row(
    from: Option<&Arc<Session>>,
    kept: Option<life::Row>,
    now: u64,
) -> Option<(Arc<Mutex<life::Row>>, u64)> {
    let epoch_of = |r: &life::Row| match r.life {
        life::Life::Starting { epoch } | life::Life::Resuming { epoch, .. } => Some(epoch),
        _ => None,
    };
    if let Some(s) = from {
        let cell = s.row_cell();
        let epoch = matches!(lock(&cell).life, life::Life::Resuming { .. })
            .then(|| epoch_of(&lock(&cell)))
            .flatten()?;
        return Some((cell, epoch));
    }
    let r = launch_kept(kept, now)?;
    let epoch = epoch_of(&r)?;
    Some((Arc::new(Mutex::new(r)), epoch))
}

/// KEPT through the restart rules at NOW (none kept: a new session's row); none when it is not to launch.
fn launch_kept(kept: Option<life::Row>, now: u64) -> Option<life::Row> {
    let Some(kept) = kept else {
        return Some(life::Row::new());
    };
    let (mut r, fx) = life::restart(&kept, now);
    if !fx.iter().any(|e| matches!(e, life::Effect::Launch { .. })) {
        // a closed or exited session comes back with the hub, as before its row kept its life
        let mut core = life::core_of(&r);
        let policy = life::Policy::default();
        let fx = life::transition(&mut r, &mut core, life::Event::Resume, now, &policy);
        if !fx.iter().any(|e| matches!(e, life::Effect::Launch { .. })) {
            return None;
        }
    }
    Some(r)
}

/// The launch of EPOCH for FROM's row failed (WHY): a retry at its backoff, or its end ([`life::transition`]).
async fn launch_failed(from: Option<&Arc<Session>>, epoch: u64, why: life::LaunchFail) {
    if let Some(s) = from {
        let fx = s.apply(life::Event::LaunchFailed { epoch, why });
        s.commit().await;
        // a launch that will not be tried again ends the session (no process ran: its own list only)
        s.clean_up(&fx, Going::Exited).await;
    }
}

/// ROW's session running again as AGAIN says, under its own id, row, transcript and queue: the level a fork landed at
/// (none for any other way back), or why it is not running.  FROM is the session in the hub's table whose row is
/// resuming (its launch failing is a step of that row); none: the row a restart reads back.  The row's conversation is
/// written only once the launch has landed, so a launch that fails leaves the row as it was, resumable.
pub async fn relaunch(
    hub: &super::super::Hub,
    front: &dyn Host,
    row: Row,
    again_how: Again,
    from: Option<Arc<Session>>,
) -> Result<Option<RestoreLevel>, Error> {
    let (sid, name, profile_name, role, cwd, task, job, acp, parent, at) = row;
    // its notes and its row, as `asession` keeps them (a session in the hub's table has its row in hand)
    let (meta, kept_row) = match hub.db() {
        Some(db) => (
            store::read_meta(db, &sid).await.unwrap_or_else(|e| {
                tracing::warn!(sid, "the session's notes not read: {e}");
                Value::Null
            }),
            match &from {
                Some(_) => None,
                None => store::read(db, &sid).await.unwrap_or_else(|e| {
                    tracing::warn!(sid, "the session's row not read: {e}");
                    None
                }),
            },
        ),
        None => (Value::Null, None),
    };
    let Some((cell, epoch)) = launch_row(from.as_ref(), kept_row, now_ms()) else {
        return Err(invalid(
            "sid",
            format!("session {sid} is not waiting to launch"),
        ));
    };
    // a worker a manager started gets back what the manager delegated, before its first tool call
    if parent.is_some() {
        crate::manager::restore_delegation(front, &sid).await;
    }
    let Some(profile) = find_profile(front, &profile_name) else {
        tracing::warn!(
            sid,
            "session not resumed: no agent profile {profile_name:?}"
        );
        launch_failed(
            from.as_ref(),
            epoch,
            life::LaunchFail::ProfileGone {
                name: profile_name.clone(),
            },
        )
        .await;
        return Err(invalid(
            "profile",
            format!("no agent profile {profile_name:?}"),
        ));
    };
    let refused = |e: &Error| life::LaunchFail::Refused {
        why: e.message.clone(),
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
                    launch_failed(from.as_ref(), epoch, refused(&e)).await;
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
                    launch_failed(from.as_ref(), epoch, refused(&e)).await;
                    return Err(e);
                }
            }
        }
        Some(Err(e)) => {
            tracing::warn!(sid, "session not resumed: {}", e.message);
            launch_failed(from.as_ref(), epoch, refused(&e)).await;
            return Err(e);
        }
    };
    let level = l.level;
    let (s, done) = assemble(ident, &profile, l, front, hub.step_bus());
    // a manager's restart or rotation is told FIRST; a fork what its level needs; any other fresh start the notice
    // and the summary handoff
    let (told, hold) = match again_how {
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
                (told, false)
            } else {
                match message {
                    Some(m) => (Some(format!("{summary}\n\n{m}")), false),
                    None => (Some(summary), true),
                }
            }
        }
        Again::Fresh(f) => (fresh.then_some(f), false),
        Again::Resume => (
            fresh.then(|| match handoff {
                Some(h) => format!("{RESTART_NOTICE}\n\n{h}"),
                None => RESTART_NOTICE.to_string(),
            }),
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
    // the queue and the holds as the row keeps them (a restart's through its rules: a pause on a turn that is gone
    // drops with it, a wheel being taken is held), what it is told first at the queue's front (a fork's, a fresh
    // start's), held when a fork's summary waits for the user's message; the core is made from it as the launch lands
    let told = told.map(|text| Queued {
        text,
        origin: Origin::Hub,
        steer: false,
        key: None,
    });
    let Some(first) = s.landed(cell, epoch, told, hold) else {
        // a stop or a kill reached the session while its agent launched: the session has ended, and the process
        // that came up goes with no session to serve
        tracing::info!(
            sid,
            epoch,
            "the session ended while it launched; its new process goes"
        );
        s.end_launched().await;
        return Err(invalid(
            "sid",
            format!("session {sid} ended while it launched"),
        ));
    };
    // the user held its wheel when the hub ended: still held, from the same snapshot
    if lock(&s.state).core.wheel().is_some() {
        s.pair.hold(&sid, true);
    }
    // a job it started still runs (re-attached before the sessions): it waits for it as before the restart
    let waiting = s.has_jobs();
    if waiting && s.status() != SessionStatus::Busy {
        lock(&s.state).step_begin(StepClass::JobWait, None);
    }
    s.commit().await;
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
    // what the launch decided (its first turn), now that the session serves its sid; then the wait on its jobs
    s.perform(first);
    if waiting {
        s.apply(life::Event::JobsRunning);
        s.persist();
    }
    s.changed();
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

/// The session SID running: as it is when its process runs; resumed when it has none (closed on a job, its agent
/// exited: started again on the same ACP session), the session in the hub's table then the new one.  The resume is
/// single-flight: its row goes `Resuming` (written first) in one step, and a second caller meanwhile launches nothing,
/// it waits for that launch ([`life::Effect::Join`]).
pub async fn resume_closed(
    hub: &super::super::Hub,
    front: &dyn Host,
    sid: &str,
) -> Result<Arc<Session>, Error> {
    let old = hub.find(sid)?;
    // watched before the step, so the install it may wait for is never missed
    let watch = old.watch();
    let fx = old.apply(life::Event::Resume);
    for e in fx {
        match e {
            life::Effect::Launch { .. } => {
                old.commit().await;
                let Some(row) = read_rows(hub, Some(sid)).await.into_iter().next() else {
                    return Err(internal(format!("session {sid} is not recorded")));
                };
                if let Err(e) = relaunch(hub, front, row, Again::Resume, Some(old.clone())).await {
                    return Err(internal(format!(
                        "session {sid} cannot be resumed: {}",
                        e.message
                    )));
                }
                return hub.find(sid);
            }
            life::Effect::Join { epoch } => return join(hub, &old, epoch, watch).await,
            _ => {}
        }
    }
    Ok(old)
}

/// The session the launch of EPOCH for OLD's row installs, once it has (WATCH: OLD's changes); an error when the row
/// stops waiting on a launch (its end).
async fn join(
    hub: &super::super::Hub,
    old: &Arc<Session>,
    epoch: u64,
    mut watch: tokio::sync::watch::Receiver<u64>,
) -> Result<Arc<Session>, Error> {
    loop {
        if let Ok(s) = hub.find(&old.id)
            && s.epoch() >= epoch
        {
            return Ok(s);
        }
        // the row is shared: the launch has landed on it before the hub's table has its object
        let life = old.row().life;
        let pending = matches!(
            life,
            life::Life::Starting { .. } | life::Life::Resuming { .. }
        ) || life::process(&life).is_some_and(|e| e >= epoch);
        if !pending {
            return Err(internal(format!("session {} cannot be resumed", old.id)));
        }
        if watch.changed().await.is_err() {
            return Err(internal(format!("session {} is gone", old.id)));
        }
    }
}
