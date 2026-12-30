//! A session's turns: the reader task (`run`, `handle`), a prompt queued or steered, a turn sent and finished,
//! the shutdown.

use super::*;
use runstav::methods::matrix::Role;
use stjorn::cleared::Out;

impl Session {
    /// The reader task: the agent's updates, requests and exit.
    pub(super) async fn run(
        self: Arc<Self>,
        mut rx: tokio::sync::mpsc::Receiver<Event>,
        mut done: tokio::sync::mpsc::UnboundedReceiver<TurnEnd>,
    ) {
        loop {
            let ev = tokio::select! {
                biased;
                Some(end) = done.recv() => {
                    // the agent queued every update of that turn before it answered: handle them first
                    while let Ok(ev) = rx.try_recv() {
                        self.handle(ev).await;
                    }
                    self.finish_turn(end);
                    continue;
                }
                ev = rx.recv() => ev,
            };
            let Some(ev) = ev else { break };
            self.handle(ev).await;
        }
        // the agent is gone: a follow view keeps where it was, a new follow starts from nothing
        self.follows.session_gone(&self.id);
    }

    pub(super) async fn handle(self: &Arc<Self>, ev: Event) {
        {
            match ev {
                Event::Ext { method, params } if method.starts_with("_drgnx/") => {
                    panel::notification(self, &method, params);
                }
                Event::Request(Incoming::Ext {
                    method,
                    params,
                    resp,
                }) => panel::request(self.clone(), method, params, resp),
                // what the agent sent that nothing here knows: a notice, never nothing
                Event::Unrecognised { method, params } => {
                    lock(&self.state).unrecognised(&method, &params);
                    self.schedule();
                }
                Event::Ext { method, params } => {
                    let mut metered = false;
                    for (provider, window, share, resets) in
                        crate::budget::meter_of(&method, &params)
                    {
                        metered = true;
                        let hits = self.budgets.reading(
                            &self.scope(),
                            provider,
                            &window,
                            share,
                            resets,
                            now(),
                        );
                        self.budgets.notify(hits);
                    }
                    // an own extension of Antigravity CLI is no meter: it shows as a notice (the other providers'
                    // extensions are meters, or nothing a transcript shows)
                    if !metered && self.locked_as == Some(crate::settings::profiles::Provider::Agy)
                    {
                        lock(&self.state).unrecognised(&method, &params);
                        self.schedule();
                    }
                }
                Event::Update { sid, update, .. } => {
                    // a child session's transcript is not this session's (its own view is a later plan)
                    if sid != self.acp && lock(&self.state).known.is_child(&sid.0) {
                        return;
                    }
                    if let Ok(v) = serde_json::to_value(&update) {
                        // the turn's stages at debug (a flaky row's log names where it stopped): the kind only
                        let kind = v.get("sessionUpdate").and_then(Value::as_str).unwrap_or("");
                        tracing::debug!(sid = %self.id, kind, "turn: an update read");
                        // a switch to a mode the lock refuses ends the session, as one reported at its start does
                        if let Some(plock::LockBroken(why)) =
                            plock::refused_mode_switch(self.locked_as, self.lock_held, &v)
                        {
                            tracing::warn!(sid = %self.id, "session ended, its lock broken: {why}");
                            let s = self.clone();
                            crate::clock::spawn("session:lock-broken", async move {
                                s.end_by(life::Event::LockBroken(why.to_string()), Going::Killed)
                                    .await
                            });
                            return;
                        }
                        if let Some(total) = usage_cost_total(&v) {
                            let booked = self.budgets.spend_total_in(
                                &self.scope(),
                                "usd-est",
                                &self.acp.0,
                                Unit::UsdEst,
                                total,
                            );
                            lock(&self.state).add_turn_cost(booked.delta);
                            self.budgets.notify(booked.hits);
                        }
                        let (stepped, begun, live_out, moved) = {
                            let mut st = self.locked();
                            st.apply(&v);
                            let begun = std::mem::take(&mut st.mcp_begun);
                            let live_out = std::mem::take(&mut st.live_out);
                            let moved = st.follow_tool.take().and_then(|i| {
                                crate::follow::of_tool(
                                    &self.id,
                                    &self.cwd,
                                    &st.entries[i].rest,
                                    st.plan_now.as_deref(),
                                )
                            });
                            (
                                std::mem::take(&mut st.tool_ended)
                                    .then(|| st.proc_step(TurnEvent::ToolCompleted)),
                                begun,
                                live_out,
                                moved,
                            )
                        };
                        self.hook_own_edits(&v);
                        // the cursor moves as the call runs, before its step closes
                        self.feed_live(live_out).await;
                        if let Some(m) = moved {
                            self.follows.moved(m);
                        }
                        // a conclusion's tool step began: the stamp core pairs it with its MCP call
                        for (key, tool_name) in begun {
                            let s = self
                                .stamps
                                .step(crate::work::conclusions::StampEv::ToolStep {
                                    session: self.id.clone(),
                                    step: key,
                                    tool_name,
                                    at: now(),
                                });
                            if !s.is_empty() {
                                let w = self.writer.clone();
                                crate::clock::spawn("session:conclusions", async move {
                                    crate::work::conclusions::put(&w, s).await
                                });
                            }
                        }
                        self.drain_steps();
                        let tool_ended = stepped.is_some();
                        if let Some(s) = stepped {
                            // the pause after a tool call: the turn ends here, the queue waits
                            self.perform(s);
                        }
                        self.schedule();
                        tracing::debug!(sid = %self.id, kind, tool_ended, "turn: the update applied");
                    }
                }
                // ACP v2.  A child session's news is not this session's: only its state and its announcement are kept
                Event::Replace {
                    sid,
                    message_id,
                    kind,
                    content,
                    ..
                } => {
                    if sid == self.acp {
                        lock(&self.state).replace_message(kind, &message_id, &content);
                        self.schedule();
                    }
                }
                Event::State {
                    sid,
                    state,
                    background,
                    ..
                } => {
                    {
                        let mut st = lock(&self.state);
                        if sid == self.acp {
                            st.on_state(state, background);
                        } else if st.known.is_child(&sid.0) {
                            st.on_child_state(&sid.0, &state);
                        }
                    }
                    self.schedule();
                }
                Event::Terminal {
                    sid, id, update, ..
                } => {
                    if sid == self.acp {
                        lock(&self.state).on_terminal(&id, update, now_ms());
                        self.schedule();
                    }
                }
                Event::Subagent { update, .. } => {
                    lock(&self.state).on_subagent(&update, now_ms());
                    self.schedule();
                }
                Event::Request(Incoming::Permission(req, resp)) => {
                    let turn = lock(&self.state).core().turn();
                    self.permission_request(
                        serde_json::to_value(&req).unwrap_or_default(),
                        resp,
                        turn,
                    );
                }
                Event::Request(Incoming::ReadFile(req, resp)) => {
                    let v = serde_json::to_value(&req).unwrap_or_default();
                    let path = v.get("path").and_then(Value::as_str).unwrap_or("");
                    if self.project_chat() && self.in_project(path).await {
                        // the pair door asks the editor: on a task of its own, so this loop never waits on one
                        let me = self.clone();
                        crate::clock::spawn("session:pair-read", async move {
                            let got = match me.pair_read(path_of(&v)).await {
                                Ok(text) => Ok(slice_lines(text, &v)),
                                Err(m) => Err(m),
                            };
                            answer_read(resp, got);
                        });
                        return;
                    }
                    match self.read_file(&v).await {
                        Ok(content) => {
                            if let Ok(r) = serde_json::from_value::<ReadTextFileResponse>(
                                json!({"content": content}),
                            ) {
                                annall::done(resp.respond(r), "session");
                            }
                        }
                        Err(m) => {
                            annall::done(resp.fail(-32602, &m), "session");
                        }
                    }
                }
                Event::Request(Incoming::WriteFile(req, resp)) => {
                    let v = serde_json::to_value(&req).unwrap_or_default();
                    let path = v.get("path").and_then(Value::as_str).unwrap_or("");
                    if self.project_chat() && self.in_project(path).await {
                        // a chat's write of its project goes through the pair door, on a task of its own
                        let me = self.clone();
                        crate::clock::spawn("session:pair-write", async move {
                            let w = verk::pair::PairWrite::Whole {
                                path: path_of(&v),
                                content: v
                                    .get("content")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string(),
                            };
                            let r = me.pair_write(w).await;
                            match r {
                                Ok(_) => {
                                    if let Ok(ok) =
                                        serde_json::from_value::<WriteTextFileResponse>(json!({}))
                                    {
                                        annall::done(resp.respond(ok), "session");
                                    }
                                }
                                Err(m) => {
                                    annall::done(resp.fail(-32602, &m), "session");
                                }
                            }
                        });
                        return;
                    }
                    // in a task of its own: the after-edit hooks may take their whole budget, and this loop
                    // must keep serving the agent's other events meanwhile
                    let me = self.clone();
                    crate::clock::spawn("session:write", async move {
                        match me.write_file(&v).await {
                            Ok(()) => {
                                if let Ok(r) =
                                    serde_json::from_value::<WriteTextFileResponse>(json!({}))
                                {
                                    annall::done(resp.respond(r), "session");
                                }
                            }
                            Err((code, m)) => {
                                annall::done(resp.fail(code, &m), "session");
                            }
                        }
                    });
                }
                Event::Exit {
                    code,
                    signal,
                    stderr,
                } => {
                    let (ending, stop_due) = {
                        let st = lock(&self.state);
                        let core = st.core();
                        (core.ending(), core.stop_killed())
                    };
                    if ending {
                        // the hub ends: the row stays as it is for the next start; its network is the hub's end's
                        // ([`Session::shutdown`] ends it)
                        self.remove_stubs().await;
                        self.changed();
                        return;
                    }
                    tracing::info!(
                        sid = self.id,
                        ?code,
                        ?signal,
                        stop_due,
                        "a session's agent exited"
                    );
                    // its exit, as the row has it: `Exited`, ended or relaunched as `agents.after-exit` says.  A
                    // process the row no longer runs (closed on purpose, swapped, replaced) is dropped there: what was
                    // bound to it went with its `ProcessGone`.
                    let exit = life::AgentExit {
                        code,
                        signal,
                        stderr_tail: stderr,
                        stop_due,
                    };
                    let done = self
                        .cell
                        .step(life::Event::Exited(exit), super::cell::By::Process(self));
                    let (fx, leaving) = self.cell.performed(done);
                    if !fx.contains(&life::Effect::ProcessGone) {
                        self.changed();
                        return;
                    }
                    {
                        let mut st = lock(&self.state);
                        st.stash = None;
                        st.step_close(now(), None);
                        // its tool calls still running ran in a process that is gone
                        st.orphan_running("agent-exited");
                    }
                    self.drain_steps();
                    self.cell.clean_up(&fx, leaving, Going::Exited).await;
                    self.launch_again(&fx);
                }
            }
        }
    }

    /// What the updates said of the running tool calls, into the presence model's live feed (and the map's presence).
    pub(super) async fn feed_live(&self, outs: Vec<(String, LiveOut)>) {
        use crate::work::presence::CallStatus;
        use runstav::methods::work::PresenceMode as Mode;
        for (call, out) in outs {
            match out {
                LiveOut::At {
                    detail,
                    status,
                    diffs,
                } => {
                    // an edit with diff content that has not landed is pending, on the lines it will change
                    let pending = !diffs.is_empty()
                        && matches!(status, CallStatus::Pending | CallStatus::InProgress);
                    let Some(mut update) = self.live_update(*detail, diffs, status).await else {
                        continue;
                    };
                    if pending && update.mode == Mode::Edit {
                        update.mode = Mode::Pending;
                    }
                    self.presence.apply_live(&self.id, &call, update);
                }
                LiveOut::Gone => {
                    self.presence.close_live(&self.id, &call, None);
                }
            }
        }
    }

    /// A running call's presence from its DETAIL: its file and line, and for an edit with DIFFS the lines they change
    /// in the file now (found off the async threads); none when it names no file.
    pub(super) async fn live_update(
        &self,
        detail: norn::write::work::StepDetail,
        diffs: Diffs,
        status: crate::work::presence::CallStatus,
    ) -> Option<crate::work::presence::LiveUpdate> {
        let dir = self.cwd.clone();
        let (detail, range) = if diffs.is_empty() {
            (detail, None)
        } else {
            let (dir, fallback) = (dir.clone(), detail.clone());
            crate::clock::blocking(move |b| {
                let mut d = detail;
                let r = crate::work::detail::edit_lines_now(b, &mut d, &dir, diffs);
                (d, r)
            })
            .await
            .unwrap_or((fallback, None))
        };
        let line_end = detail.line_end;
        let t = crate::clock::blocking(move |b| {
            crate::work::presence::touches_of_detail(b, &detail, &dir)
                .into_iter()
                .next()
        })
        .await
        .ok()??;
        Some(crate::work::presence::LiveUpdate {
            path: t.file,
            mode: t.mode,
            line: t.line,
            line_end: line_end.and_then(|l| u32::try_from(l).ok()),
            col: range.map(|r| r.col),
            status,
            source: t.source,
            at: crate::clock::wall_secs(),
        })
    }

    /// A permission request whose tool call carries `diff` content: the edit it asks for shows as pending on its lines
    /// from now until the request is answered ([`Session::settle`]).
    pub(super) async fn feed_pending(&self, req: &Value) {
        use crate::work::presence::CallStatus;
        use runstav::methods::work::PresenceMode as Mode;
        let Some(tool) = req.get("toolCall") else {
            return;
        };
        let Some(call) = tool.get("toolCallId").and_then(Value::as_str) else {
            return;
        };
        let diffs = crate::work::edit_lines::diffs(tool.get("content"));
        let Some(path) = tool
            .pointer("/locations/0/path")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| diffs.first().map(|d| d.0.clone()))
        else {
            return;
        };
        let detail = norn::write::work::StepDetail {
            kind: Some("edit".into()),
            path: Some(path),
            origin: "acp".into(),
            ..Default::default()
        };
        let Some(mut update) = self.live_update(detail, diffs, CallStatus::Pending).await else {
            return;
        };
        update.mode = Mode::Pending;
        self.presence.apply_live(&self.id, call, update);
    }
}

impl Session {
    /// Whether the deny list keeps one of FACTS of turn TURN's prompt from agents. While it cannot be asked, the turn
    /// waits for its word: nothing is sent, no card is made, no session ends, and the conversation says why. None: the
    /// prompt is no longer this turn's to send.
    async fn kept_at_turn(
        self: &Arc<Self>,
        front: &dyn stjorn::host::Host,
        turn: u64,
        facts: &serde_json::Value,
    ) -> Option<bool> {
        // before the first question, so that no word is missed
        let mut words = stjorn::cleared::deny_words(front);
        // one more question at once: a look that failed once has its answer at the next one
        let (mut again, mut said) = (true, false);
        loop {
            if let Some(words) = &mut words {
                words.mark_unchanged();
            }
            let why = match stjorn::cleared::asked_kept(front, facts).await {
                stjorn::brief::Asked::Yes(()) => return Some(false),
                stjorn::brief::Asked::No(_) => return Some(true),
                stjorn::brief::Asked::NotNow(why) => why,
            };
            if !self.locked().core().is_unsent(turn) {
                return None;
            }
            if std::mem::take(&mut again) {
                continue;
            }
            if !std::mem::replace(&mut said, true) {
                tracing::warn!(sid = %self.id, turn, "a prompt waits for the deny list: {why}");
                let mut rest = serde_json::Map::new();
                rest.insert(
                    "text".into(),
                    json!(format!(
                        "The prompt waits: nobody can say now whether the agent may have it ({why}). It is sent only \
                         when there is an answer. Stop takes it back."
                    )),
                );
                self.locked().push(EntryType::Notice, rest);
                self.flush_transcript();
                self.changed();
            }
            let word = match words.as_mut() {
                Some(words) => words.changed().await.is_ok(),
                None => false,
            };
            // nothing can bring an answer: nothing is sent
            if !word {
                std::future::pending::<()>().await;
            }
        }
    }
}

impl Session {
    /// A prompt from ORIGIN, through the session's one door ([`SessionCell::prompt`]).  Idle, it goes behind whatever a
    /// Stop held back and the queue is delivered; during a turn it waits in the queue (ahead of the ordinary ones when
    /// the profile's mode is `steer`).  It never cancels: `interrupt` mode queues too, and only Stop cancels.
    pub fn prompt(self: &Arc<Self>, text: Out, origin: Origin) -> Result<(), Error> {
        self.prompt_keyed(text, origin, None)
    }

    /// [`Session::prompt`] for a prompt the hub knows by KEY ([`Session::holds_key`]).
    pub fn prompt_keyed(
        self: &Arc<Self>,
        text: Out,
        origin: Origin,
        key: Option<String>,
    ) -> Result<(), Error> {
        self.prompt_with(text, origin, key, false).map(|_| ())
    }

    /// [`Session::prompt`] only when the session is free ([`TurnCore::is_free`]): `false`, and nothing queued, steered or
    /// sent, when it is not.  Checked and taken under one lock, so a turn cannot start in between.
    pub fn prompt_if_free(self: &Arc<Self>, text: Out, origin: Origin) -> Result<bool, Error> {
        self.prompt_with(text, origin, None, true)
    }

    pub(super) fn prompt_with(
        self: &Arc<Self>,
        text: Out,
        origin: Origin,
        key: Option<String>,
        only_free: bool,
    ) -> Result<bool, Error> {
        let item = Queued::new(text, origin).keyed(key);
        self.cell.prompt(item, only_free)
    }

    /// Turn TURN of ITEM began (its entry and step are in the state): its prompt goes to the agent.
    pub(super) fn start_turn(self: &Arc<Self>, turn: u64, item: Queued) {
        self.wait_refusals.store(0, Ordering::Relaxed);
        self.persist();
        self.flush_transcript();
        self.changed();
        crate::stall::spawn("session:turn", self.clone().turn(turn, item));
    }

    /// One turn of ITEM, and what follows it: the stop entry, the steps closed, the transcript written, the next
    /// queued prompt unless a Stop or a pause holds it.  The prompt goes only if the turn is still to send (the core's
    /// `Sending` step, then [`TurnCore::writes`], both under the state's lock): a Stop, an exit or the hub's end may have
    /// put it back in the queue since it began.  Each wait before the send has a limit, and at the limit the turn goes on
    /// or ends: a disk that gives no answer is no turn that runs for ever. Only the deny list is waited for without a
    /// limit ([`Session::kept_at_turn`]): the text stays closed until there is an answer.
    pub(super) async fn turn(self: Arc<Self>, turn: u64, item: Queued) {
        // each step before the send is logged: a turn that never sends shows how far it came
        tracing::debug!(sid = %self.id, turn, "turn: taken");
        // the history's place before that tree: what comes after it is newer than every tree of the turn
        let mark = self.history_mark().await;
        tracing::debug!(sid = %self.id, turn, "turn: the history mark done");
        // the turn's first step holds the tree as it is before the agent hears of the turn: taken by the step writer
        // once that step is written, it could already hold the turn's first write.  The prompt is still the queue's
        // while git runs: a Stop, an exit or the hub's end takes the turn back at once
        let before = self.tree_before().await;
        tracing::debug!(sid = %self.id, turn, "turn: the tree done");
        // the list is asked again now that the prompt leaves the queue: it may have waited for long, over a restart too
        if let Some(facts) = item.facts() {
            let front = self.front();
            let held = match &front {
                Some(f) => match self.kept_at_turn(f.as_ref(), turn, facts).await {
                    Some(held) => held,
                    // the turn was taken back while it waited
                    None => return,
                },
                None => true,
            };
            if held {
                let stepped = self.locked().proc_step(TurnEvent::Withheld { turn });
                let withheld = stepped.fx.contains(&TurnEffect::PutBack { turn });
                self.after_turn_event(stepped);
                if withheld {
                    self.flush_transcript();
                    if let Some(f) = front {
                        stjorn::cleared::held_card(f.as_ref(), &self.id).await;
                        // a message goes back to the queue of its sender: a list that only could not be asked loses
                        // no text
                        crate::deliver::put_back(f.writer(), std::slice::from_ref(&item)).await;
                        // a runner's session that was given nothing would wait for ever: it ends, and the runner
                        // goes on
                        let message = item
                            .key
                            .as_deref()
                            .is_some_and(|k| k.starts_with("message:"));
                        // a session that has a conversation keeps it: the text is dropped, and the card says so
                        let told = self.locked().core().was_ever_told();
                        if !told
                            && !message
                            && item.origin == Origin::Hub
                            && self.job_id().is_some()
                            && self.cell().role() != Role::Manager
                            && let Err(e) = f.agent_hub().kill(&self.id).await
                        {
                            tracing::warn!(sid = self.id, "not ended: {}", e.message);
                        }
                    }
                }
                return;
            }
        }
        let send = {
            let mut st = self.locked();
            let stepped = st.proc_step(TurnEvent::Sending { turn });
            let send = stepped.fx.contains(&TurnEffect::Prompt { turn });
            if send {
                // an older turn's tree is not this one's
                st.before.take();
                st.before_mark = mark;
                match before {
                    Ok(tree) => st.before = tree,
                    Err(late) => tracing::warn!(
                        sid = %self.id,
                        turn,
                        "the snapshot before the turn is not waited for any longer ({late}): the turn has no checkpoint"
                    ),
                }
            }
            send
        };
        tracing::debug!(sid = %self.id, turn, send, "turn: sending");
        if !send {
            return;
        }
        // its entry is the agent's now: in the transcript file first, then off the queue in the row (a hub that dies
        // between the two runs the prompt again at the next start; it never loses it), both landed before it goes
        self.flush_transcript();
        tracing::debug!(sid = %self.id, turn, "turn: the transcript handed to its writer");
        // the test's delay below counts from here: a scenario moves its clock once it sees the row, and a delay that began
        // after the row could miss that move and never end
        #[cfg(feature = "test-hooks")]
        let row_from = crate::clock::now();
        let mut kept = Ok(());
        let landed = async {
            self.disk.written().await;
            tracing::debug!(sid = %self.id, turn, "turn: the transcript on disk");
            kept = self.keep_row(None).await;
            tracing::debug!(sid = %self.id, turn, "turn: the row kept");
        };
        // timer: deadline: a disk (or a store) that does not answer tells nobody, so only the clock can end this wait
        if let Err(late) = crate::clock::timeout(DISK_WITHIN, landed).await {
            annall::done(self.done.send(TurnEnd(turn, Sent::Late(late))), "done send");
            return;
        }
        if let Err(refused) = kept {
            annall::done(
                self.done.send(TurnEnd(turn, Sent::NotKept(refused))),
                "done send",
            );
            return;
        }
        // `RATATOSKR_TEST_ASK_DELAY_MS` (test-hooks): the turn's step is out but its ask not yet told, for a scenario
        // that must wait for the ask rather than the step
        #[cfg(feature = "test-hooks")]
        {
            static DELAY: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
            let ms = *DELAY.get_or_init(|| {
                stig::var("RATATOSKR_TEST_ASK_DELAY_MS")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0)
            });
            if ms > 0 {
                crate::clock::sleep_until(row_from + std::time::Duration::from_millis(ms)).await;
            }
        }
        let ask = (item.origin == Origin::User).then(|| {
            let (session, text, at) = (self.id.clone(), item.text.clone(), now());
            if item.steer {
                crate::work::asks::AskEv::SteerDelivered { session, text, at }
            } else {
                crate::work::asks::AskEv::UserMessage {
                    session,
                    text,
                    channel: self.ask_channel().into(),
                    message_id: item.key.clone(),
                    at,
                }
            }
        });
        let block = json!({"type": "text", "text": item.origin.frame(&item.text)});
        let blocks = serde_json::from_value(json!([block])).unwrap_or_default();
        let policy = self.policy();
        // the line and its `Written` are one step under the lock: what ends the turn finds a prompt that went or one that
        // it can put back, never one in between
        let (sent, stepped) = {
            let mut st = self.locked();
            if !st.core().writes(turn) {
                tracing::debug!(sid = %self.id, turn, "turn: over before its prompt went");
                return;
            }
            // the user's words reach the agent: its current ask from here on (told before the agent can write)
            if let Some(ask) = ask {
                self.asks.send(ask);
            }
            let sent = self.conn.send_prompt(&self.acp, blocks, None);
            st.policy = policy;
            // a Stop since `Sending` waited for the prompt's line: its cancel goes after it (`Written`)
            let stepped = sent
                .is_ok()
                .then(|| st.proc_step(TurnEvent::Written { turn }));
            (sent, stepped)
        };
        tracing::debug!(sid = %self.id, turn, ok = sent.is_ok(), "turn: the prompt written");
        if let Some(stepped) = stepped {
            self.after_turn_event(stepped);
        }
        let out = match sent {
            Ok(answer) => Sent::Answered(answer.await),
            Err(e) => Sent::Refused(e),
        };
        // the reader task ends the turn, after the updates the agent sent before its answer
        annall::done(self.done.send(TurnEnd(turn, out)), "done send");
    }

    /// The tree as it is before a turn reaches the agent (none: the session takes no snapshots, or this one failed).
    async fn tree_before(&self) -> Result<Option<String>, crate::clock::Elapsed> {
        let Some(snap) = &self.snap else {
            return Ok(None);
        };
        // timer: deadline: a git that waits (a slow or lost file system) tells nobody, so only the clock can end this wait
        crate::clock::timeout(SNAPSHOT_WITHIN, snap.before_turn(&self.id, &self.cwd)).await
    }

    pub(super) fn finish_turn(self: &Arc<Self>, end: TurnEnd) {
        let TurnEnd(turn, out) = end;
        let mut message: Option<String> = None;
        let jobs = self.has_jobs();
        // ENDING as the step saw it, under its lock: a hub that begins ending after the step ends what it started
        let (stepped, ending) = {
            let mut st = self.locked();
            let not_sent = out.why_not();
            if not_sent.is_some() && !st.core().writes(turn) {
                // an exit or a kill took the prompt back first, and it has said why
                return;
            }
            st.open = None;
            let mut rest = Map::new();
            let mut used = TurnUse::default();
            // the turn's last message: an agent without drgnx's tools ends with a `drgnx-report` block in it
            for e in st.entries.iter().rev() {
                match e.kind {
                    EntryType::User => break,
                    EntryType::Agent => {
                        message = e
                            .rest
                            .get("text")
                            .and_then(Value::as_str)
                            .map(str::to_owned);
                        break;
                    }
                    _ => {}
                }
            }
            // a write that was allowed in this turn and not made is not allowed in the next
            self.pair.forget_once(&self.id);
            let ev = match &out {
                Sent::Late(_) | Sent::NotKept(_) | Sent::Refused(_) => {
                    tracing::warn!(sid = %self.id, turn, why = not_sent, "turn: not sent");
                    rest.insert("text".into(), json!(not_sent));
                    rest.insert("stop".into(), json!("Error"));
                    st.push(EntryType::Error, rest);
                    TurnEvent::NotSent { turn, jobs }
                }
                Sent::Answered(Ok(o)) => {
                    rest.insert("stop".into(), json!(format!("{:?}", o.stop)));
                    st.push(EntryType::Stop, rest);
                    used = turn_use(o);
                    used.cost = st.take_turn_cost();
                    let tokens = (used.tokens_in + used.tokens_out) as f64;
                    st.tokens += tokens as u64;
                    self.spend(vec![(Unit::Tokens, tokens)]);
                    TurnEvent::PromptDone {
                        turn,
                        cancelled: serde_json::to_value(o.stop).ok() == Some(json!("cancelled")),
                        jobs,
                    }
                }
                Sent::Answered(Err(hermod::Error::Closed)) => TurnEvent::PromptFailed {
                    turn,
                    closed: true,
                    jobs,
                },
                Sent::Answered(Err(e)) => {
                    rest.insert("text".into(), json!(e.to_string()));
                    // the editor tells this error, which ends the turn, from one inside a turn (a refused wait)
                    rest.insert("stop".into(), json!("Error"));
                    st.push(EntryType::Error, rest);
                    TurnEvent::PromptFailed {
                        turn,
                        closed: false,
                        jobs,
                    }
                }
            };
            st.stash = None;
            st.step_close(now(), Some(used));
            let stepped = st.proc_step(ev);
            let ending = st.core().ending();
            (stepped, ending)
        };
        // a planning session's answer (empty when the turn failed) goes to Say it; any other chat pays one lookup
        self.say
            .turn_ended(&self.id, message.as_deref().unwrap_or(""));
        if let Some(m) = message.filter(|m| {
            (m.contains("drgnx-report") || m.contains("drgnx-conclusion")) && self.task.is_some()
        }) {
            let (w, sid, task, job) = (
                self.writer.clone(),
                self.id.clone(),
                self.task.clone(),
                self.job.clone(),
            );
            crate::clock::spawn("session:submit-fallback", async move {
                if let Some(Err(e)) = crate::runner::effects::submit_fallback(
                    &w,
                    &sid,
                    task.as_deref(),
                    job.as_deref(),
                    &m,
                )
                .await
                {
                    tracing::warn!(sid, "fallback report not submitted: {e}");
                }
                if let Some(Err(e)) = crate::runner::effects::record_conclusion_fallback(
                    &w,
                    &sid,
                    task.as_deref(),
                    job.as_deref(),
                    &m,
                )
                .await
                {
                    tracing::warn!(sid, "fallback conclusion not recorded: {e}");
                }
            });
        }
        if ending {
            self.perform(stepped);
            self.drain_steps();
            self.flush_transcript();
            return;
        }
        // the transcript, then the queue kept, the event pair, and the next prompt
        self.flush_transcript();
        self.perform(stepped);
    }

    /// A kill's step: the requests it took answered cancelled, and their cards gone from the snapshot at once (not at
    /// the exit).
    pub(super) fn reply_cancelled(self: &Arc<Self>, stepped: Stepped) {
        if stepped.cancelled.is_empty() {
            return;
        }
        for p in stepped.cancelled {
            self.settle(p, None);
        }
        self.changed();
    }

    /// The hub ends: the transcript written, the agent's process group ended, the queue left as it is in the row for
    /// the next start, with a turn whose prompt has not reached the agent back at its front.
    pub async fn shutdown(self: &Arc<Self>) {
        let stepped = self.locked().turn_step(TurnEvent::Kill {
            why: KillWhy::HubEnding,
        });
        let put_back = stepped.fx.contains(&TurnEffect::Persist);
        let cards = Self::withdrawn(&stepped.fx);
        self.reply_cancelled(stepped);
        // before the store ends: the agent that asked is going, and its requests with it
        self.withdraw_cards(cards).await;
        if put_back {
            self.commit().await;
        }
        self.flush_transcript();
        // landed before the hub exits
        self.disk.written().await;
        draugr::kill_group(
            self.conn.pid(),
            Duration::from_secs(1),
            &draugr::RealSignaller,
        )
        .await;
        // its network ends here, the one end of it while the hub ends (the exit, when it is seen, leaves it to this)
        self.end_net().await;
    }
}

/// What a finished turn used, from ACP's `usage` and `_meta.turnId`.
pub(super) fn turn_use(o: &hermod::PromptOutcome) -> TurnUse {
    let u = serde_json::to_value(&o.usage).unwrap_or(Value::Null);
    let n = |k: &str| u.get(k).and_then(Value::as_i64).unwrap_or(0);
    TurnUse {
        turn_id: o.turn_id.clone(),
        tokens_in: n("inputTokens"),
        tokens_out: n("outputTokens"),
        cache_read: n("cachedReadTokens"),
        cache_write: n("cachedWriteTokens"),
        cost: None,
    }
}
