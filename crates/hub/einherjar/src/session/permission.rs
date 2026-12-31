//! A session's permission requests: held until the user (or the matrix) answers, the Always grants, the read
//! and wait classification of a command.

use sha2::Digest as _;

use super::hub_call::{HubCall, change_lines, unshown};
use super::ruled::Question;
use super::*;

/// How strict the matrix is with a step of KIND: the higher, the stricter. A kind that the hub does not know is a
/// command.
fn strictness(kind: &str) -> u8 {
    match kind {
        "read" | "search" | "think" | "switch_mode" => 0,
        "edit" | "delete" | "move" => 1,
        "fetch" => 2,
        _ => 3,
    }
}

/// CALL, a permission request's tool call, with what the program REPORTED of the same call: a request can name no
/// kind and carry no input (Kimi Code), or the call's id only (DeepSeek Harness). Where the two disagree the stricter
/// one counts. NAME is the tool's name as the reports gave it.
fn with_reported(call: &mut Map<String, Value>, reported: &Map<String, Value>, name: Option<&str>) {
    // the input: what the request leaves out is taken from the report; two commands are both judged
    match (call.get_mut("rawInput"), reported.get("rawInput")) {
        (Some(Value::Object(asked)), Some(Value::Object(told))) => {
            let theirs = told.get("command").and_then(Value::as_str);
            let ours = asked.get("command").and_then(Value::as_str);
            if let (Some(a), Some(b)) = (ours, theirs)
                && a != b
            {
                let both = format!("{a}\n{b}");
                asked.insert("command".into(), json!(both));
            }
            for (k, v) in told {
                asked.entry(k.clone()).or_insert_with(|| v.clone());
            }
        }
        (None | Some(Value::Null), Some(told)) => {
            call.insert("rawInput".into(), told.clone());
        }
        _ => {}
    }
    let mut paths = call
        .get("locations")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for l in reported
        .get("locations")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if !paths.iter().any(|p| p.get("path") == l.get("path")) {
            paths.push(l.clone());
        }
    }
    if !paths.is_empty() {
        call.insert("locations".into(), Value::Array(paths));
    }
    name_kind(call, Some(reported), name);
}

/// CALL's kind from what it says and what was REPORTED of it: the stricter of the kinds that name something (`other`
/// names nothing). Where none does, a call with a command keeps what it says (it is judged as a command, and a hook
/// rule on `other` still sees it); else a reported tool that NAME tells takes that name's kind (the protocol's library
/// leaves `other`, its default, out of what it reads).
fn name_kind(
    call: &mut Map<String, Value>,
    reported: Option<&Map<String, Value>>,
    name: Option<&str>,
) {
    let asked = call.get("kind").and_then(Value::as_str);
    let said = [
        asked,
        reported.and_then(|r| r.get("kind")).and_then(Value::as_str),
    ];
    let named = said
        .into_iter()
        .flatten()
        .filter(|k| !matches!(*k, "" | "other"))
        .max_by_key(|k| strictness(k));
    let kind = match named {
        Some(k) => k.to_owned(),
        None if call
            .get("rawInput")
            .is_some_and(|i| i.get("command").is_some()) =>
        {
            return;
        }
        None if reported.is_some() || said.contains(&Some("other")) => {
            norn::hooks::acp_kind(Some("other"), name).to_owned()
        }
        None => return,
    };
    call.insert("kind".into(), json!(kind));
}

/// Whether CALL, as [`Session::judged_call`] gives it, names no kind at all.
fn unnamed(call: Option<&Value>) -> bool {
    matches!(
        call.and_then(|c| c.get("kind")).and_then(Value::as_str),
        None | Some("" | "other")
    )
}

impl Session {
    /// Permission request P answered with ANSWER (none: cancelled), and its pending presence settled: refused, the call
    /// will not run and its entry goes; allowed, the call's own updates carry it on (an id the agent has not reported
    /// is the request's own: its entry goes, the call left open).
    pub(super) fn settle(self: &Arc<Self>, p: Pending, answer: Option<String>) {
        // the agent gets "allow once" whatever the user chose: "Allow in this chat" is the hub's grant, not its rule
        let answer = answer.and_then(|a| {
            let lasting = p
                .options
                .iter()
                .any(|(id, k)| *id == a && k.starts_with("allow") && k != "allow_once");
            if lasting {
                pick_allow(&p.options)
            } else {
                Some(a)
            }
        });
        let allowed = answer.as_deref().is_some_and(|a| {
            p.options
                .iter()
                .any(|(id, k)| id == a && k.starts_with("allow"))
        });
        let call = p
            .public
            .tool
            .as_ref()
            .and_then(|t| t.get("toolCallId"))
            .and_then(Value::as_str)
            .map(str::to_string);
        // refused (or cancelled), the call is finished: its step ends before the answer goes; the caller drains it
        if !allowed && let Some(id) = &call {
            lock(&self.state).call_refused(id);
        }
        // the tree is taken when the user has answered, not when the card was shown: the user can work meanwhile
        if allowed {
            let (s, tool, resp, pass) = (self.clone(), p.public.tool.clone(), p.resp, p.pass);
            let turn = lock(&self.state).core().turn();
            crate::clock::spawn("session:start-tree", async move {
                s.allow_after_tree(turn, tool.as_ref(), resp, answer, pass)
                    .await;
            });
        } else {
            reply(p.resp, answer);
        }
        let Some(call) = call else { return };
        if !allowed {
            self.presence.close_live(&self.id, &call, None);
        } else if !lock(&self.state).tools.contains_key(&call) {
            self.presence.withdraw_live(&self.id, &call);
        }
    }

    /// The agent's permission request, received during TURN.
    /// The hub refuses the request for TOOL with OPTION (its reject, or none: cancelled).  A refused call is finished:
    /// the step its `tool_call` opened ends before the answer goes, as a failed call's does, so the timeline holds it
    /// when the agent hears the refusal (not only at the agent's next update).
    pub(super) fn refuse_call(
        self: &Arc<Self>,
        resp: hermod::Responder<RequestPermissionResponse>,
        option: Option<String>,
        tool: Option<&Value>,
    ) {
        self.refused_step_ends(tool);
        reply(resp, option);
    }

    /// TOOL's call was refused by the hub (at the seam, or at the adapter's `_drgnx/before_tool`): the step its
    /// `tool_call` opened ends now.
    /// The hub's advice denied TOOL: its command counts toward no `repeat` ([`State::call_advised`]).
    pub fn call_advised(&self, tool: &Value) {
        lock(&self.state).call_advised(tool);
    }

    pub fn refused_step_ends(self: &Arc<Self>, tool: Option<&Value>) {
        let id = tool
            .and_then(|t| t.get("toolCallId"))
            .and_then(Value::as_str);
        if id.is_some_and(|id| lock(&self.state).call_refused(id)) {
            self.changed();
        }
    }

    /// The tree before the call, then the allow ANSWER of a request of TURN. A Stop while the tree was taken wins: the
    /// request is answered as cancelled, never left without an answer.  PASS, the write of the hub's own tool that was
    /// allowed, is let through the pair door once.
    async fn allow_after_tree(
        &self,
        turn: u64,
        tool: Option<&Value>,
        resp: hermod::Responder<RequestPermissionResponse>,
        answer: Option<String>,
        pass: Option<verk::pair::PairWrite>,
    ) {
        self.note_start(tool).await;
        let runs = lock(&self.state).core().asks_in(turn);
        if let Some(write) = pass.filter(|_| runs && answer.is_some()) {
            self.pair.allow_once(&self.id, write);
        }
        reply(resp, answer.filter(|_| runs));
    }

    pub(super) fn permission_request(
        self: &Arc<Self>,
        req: Value,
        resp: hermod::Responder<RequestPermissionResponse>,
        turn: u64,
    ) {
        let options: Vec<(String, String)> = req
            .get("options")
            .and_then(Value::as_array)
            .map(|o| {
                o.iter()
                    .filter_map(|o| {
                        Some((
                            o.get("optionId")?.as_str()?.to_string(),
                            o.get("kind")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string(),
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default();
        // the hub's own tools, in the standard form, before anything reads the request
        let mut req = req;
        let hub_call = req.get_mut("toolCall").and_then(|t| self.read_hub_call(t));
        // The matrix decides, after the before-tool hooks where any subscribe: allowed answers at once, never refuses
        // at once, an ask waits for the user.
        let s = self.clone();
        crate::clock::spawn("session:permission", async move {
            // an agent with only a lasting yes gets none: it would not ask the hub again
            if options.iter().any(|(_, k)| k == "allow_always") && pick_allow(&options).is_none() {
                tracing::warn!(
                    session = s.id,
                    "a permission request offers no allow once: refused"
                );
                s.refused(req.get("toolCall"), NO_ALLOW_ONCE);
                s.refuse_call(resp, pick_reject(&options), req.get("toolCall"));
                return;
            }
            // what everything below judges: the request with what was reported of the same call
            let call = s.judged_call(req.get("toolCall"));
            if s.has_jobs() && is_wait_loop(call.as_ref()) {
                let n = s.refuse_wait();
                {
                    let mut st = lock(&s.state);
                    let mut rest = Map::new();
                    rest.insert("text".into(), json!(WAIT_REFUSED));
                    rest.insert("by".into(), json!(BY_HUB));
                    st.push(EntryType::Error, rest);
                }
                s.changed();
                tracing::debug!(session = s.id, refusals = n, "a wait loop refused");
                s.refuse_call(resp, pick_reject(&options), req.get("toolCall"));
                return;
            }
            if super::super::deliver::gate(&s, call.as_ref()).await {
                s.refuse_call(resp, pick_reject(&options), req.get("toolCall"));
                return;
            }
            // Codex's read-only mode asks before an apply_patch; in a project chat an approved patch would run
            // outside its sandbox, so the edit is refused and the chat is pointed to the drgnx edit tools
            if s.project_chat()
                && s.locked_as == Some(crate::settings::profiles::Provider::Codex)
                && call
                    .as_ref()
                    .and_then(|c| c.get("kind"))
                    .and_then(Value::as_str)
                    == Some("edit")
            {
                {
                    let mut st = lock(&s.state);
                    let mut rest = Map::new();
                    rest.insert("text".into(), json!(plock::PAIR_NATIVE_EDIT_HINT));
                    rest.insert("by".into(), json!(BY_HUB));
                    st.push(EntryType::Error, rest);
                }
                s.changed();
                s.refuse_call(resp, pick_reject(&options), req.get("toolCall"));
                return;
            }
            // Claude Code's own memory of this project: it writes it with no question, so the hub answers yes
            if s.writes_own_memory(req.get("toolCall")).await && pick_allow(&options).is_some() {
                s.allow_after_tree(turn, req.get("toolCall"), resp, pick_allow(&options), None)
                    .await;
                return;
            }
            let project = s.project_chat();
            let (mut action, facts) = classify(call.as_ref(), s.cwd_trusted().await);
            // a chat's edit of the hub's own tools goes through the pair door: `chat.project-edit` decides, not
            // `code.edit`
            let pass = match &hub_call {
                Some(HubCall::Write(write)) if project => {
                    action = Action::ChatProjectEdit;
                    Some(write.clone())
                }
                // the hub's own tools that change files name no kind, and are no command
                Some(HubCall::Server) => {
                    action = Action::CodeEdit;
                    None
                }
                _ => None,
            };
            // an op that the server itself refuses to a chat goes on to it: its words tell the agent what to use
            if hub_call == Some(HubCall::Server)
                && s.role() == norn::matrix::Role::Chat
                && pick_allow(&options).is_some()
            {
                s.allow_after_tree(turn, req.get("toolCall"), resp, pick_allow(&options), None)
                    .await;
                return;
            }
            // a project chat's reads by the hub's tools are served by its own gates, with no card
            let serves = project && hub_call == Some(HubCall::Read);
            if serves {
                for row in [Action::CodeRead, Action::ChatProjectRead] {
                    if s.dry_verdict(row, &facts).await == runstav::methods::matrix::Verdict::Never
                    {
                        s.refused(req.get("toolCall"), plain_why(row));
                        s.refuse_call(resp, pick_reject(&options), req.get("toolCall"));
                        return;
                    }
                }
            }
            // in a chat the list of commands and files that always ask comes before a hook's yes and before the
            // matrix, whatever its row (a push has its own); a manager and a worker run with nobody there, so the
            // matrix decides for them
            let step = s.grant_step(req.get("toolCall"));
            let listed_file = s.changes_a_listed_file(&step).await;
            // a step of no kind cannot be read, so it asks too
            let listed = s.role() == norn::matrix::Role::Chat
                && (listed_file
                    || (action != Action::CodeRead
                        && (step.always_asks() || unnamed(call.as_ref()))));
            // the push gate: a job's push waits for one full run on each commit it sends (the matrix still decides
            // after)
            if matches!(action, Action::PushCi | Action::PushMain)
                && let Some(job) = s.job_id()
                && let Some(front) = s.hub.get()
                && let Some(why) = crate::orch::push::refusal(
                    &front,
                    job,
                    &s.cwd,
                    // the command as sent (the facts' copy is bounded); a push without one is not read as none
                    call.as_ref()
                        .and_then(|t| t.pointer("/rawInput/command").or_else(|| t.get("title")))
                        .and_then(Value::as_str)
                        .unwrap_or("git push --all"),
                )
                .await
            {
                s.refused(req.get("toolCall"), &why);
                s.refuse_call(resp, pick_reject(&options), req.get("toolCall"));
                return;
            }
            match s
                .seam_hooks(req.get("toolCall"), action, &facts, &options, turn)
                .await
            {
                SeamHooks::Answer(option) if option.is_some() && option == pick_allow(&options) => {
                    if !listed {
                        s.allow_after_tree(turn, req.get("toolCall"), resp, option, pass)
                            .await;
                        return;
                    }
                }
                // a deny (or a turn no longer asking): the call is refused
                SeamHooks::Answer(option) => {
                    s.refuse_call(resp, option, req.get("toolCall"));
                    return;
                }
                SeamHooks::Today | SeamHooks::Decide => {}
            }
            if serves && pick_allow(&options).is_some() {
                s.allow_after_tree(turn, req.get("toolCall"), resp, pick_allow(&options), None)
                    .await;
                return;
            }
            // a grant of this chat answers what the matrix would ask; a request that offers no lasting yes is one that
            // the agent wants asked each time
            if options.iter().any(|(_, k)| k == "allow_always")
                && pick_allow(&options).is_some()
                && s.granted(req.get("toolCall"), action, &facts).await
            {
                lock(&s.state).note_granted(req.get("toolCall"));
                s.changed();
                s.allow_after_tree(turn, req.get("toolCall"), resp, pick_allow(&options), pass)
                    .await;
                return;
            }
            // the rules of the project answer what the matrix would ask
            let question = Question {
                call_id: req
                    .pointer("/toolCall/toolCallId")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                step: step.clone(),
                action,
                facts: facts.clone(),
                listed_file,
                lasting_yes: options.iter().any(|(_, k)| k == "allow_always")
                    && pick_allow(&options).is_some(),
                pass: pass.clone(),
            };
            if s.ruled(&question).await.is_some() {
                s.note_start(req.get("toolCall")).await;
                // again when the answer goes: a rule taken back meanwhile asks
                if let Some(rules) = s.ruled(&question).await {
                    let named = s.rule_names(&rules).await;
                    lock(&s.state).note_ruled(req.get("toolCall"), &rules, &named);
                    s.changed();
                    s.allow_after_tree(turn, req.get("toolCall"), resp, pick_allow(&options), pass)
                        .await;
                    return;
                }
            }
            let (hidden, place) = s.kept_of(&question, call.as_ref()).await;
            let ctx = ActionCtx {
                facts,
                hidden,
                place,
                ..ActionCtx::of_session(&s.scopes, &s.id)
            };
            let gate = s
                .gate
                .decide(&s.settings, &s.writer, s.who(), action, ctx)
                .await;
            match gate {
                // a chat's change of a file its preset never allows: a card that pairs the chat, so the change can
                // be made again through the pair door (never directly); any other never is refused where the user
                // sees it, with why
                Gate::Never(_) if s.pair_offered(call.as_ref(), action).await => {
                    s.hold_permission(&req, options, resp, None, turn, Held::Pairing)
                }
                Gate::Never(why) => {
                    tracing::info!(session = s.id, %why, "a request refused");
                    let said = if s.gate.capped(&s.id) {
                        CHAT_ONLY
                    } else {
                        plain_why(action)
                    };
                    s.refused(req.get("toolCall"), said);
                    s.refuse_call(resp, pick_reject(&options), req.get("toolCall"))
                }
                // a revoked Always makes the hub ask again, whatever the matrix says
                Gate::Allow
                    if !listed
                        && pick_allow(&options).is_some()
                        && !s.grants.asks_again(&step, &s.cwd) =>
                {
                    s.allow_after_tree(turn, req.get("toolCall"), resp, pick_allow(&options), pass)
                        .await
                }
                gate => {
                    // held for the user: an edit it asks for is pending meanwhile
                    s.feed_pending(&req).await;
                    let card = match gate {
                        Gate::Ask(card) if card > 0 => Some(card),
                        _ => None,
                    };
                    let held = Held::Step(Box::new(question));
                    s.hold_permission(&req, options, resp, card, turn, held)
                }
            }
        });
    }

    /// The tool call TOOL of a permission request as everything judges it: the matrix, the gates, the grants, the
    /// hooks and the card's values. It is the request with what the session folded of the same `toolCallId`
    /// ([`with_reported`]).
    pub(super) fn judged_call(&self, tool: Option<&Value>) -> Option<Value> {
        let mut call = tool?.clone();
        let Some(o) = call.as_object_mut() else {
            return Some(call);
        };
        let id = o
            .get("toolCallId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let st = lock(&self.state);
        let folded = st.tools.get(&id).and_then(|&i| st.entries.get(i));
        let one_word = |t: Option<&Value>| {
            t.and_then(Value::as_str)
                .filter(|t| !t.is_empty() && !t.contains(char::is_whitespace))
                .map(str::to_owned)
        };
        let name = o
            .get("_meta")
            .and_then(|m| m.pointer("/claudeCode/toolName"))
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| st.tool_meta.get(&id).and_then(|m| m.name.clone()))
            .or_else(|| one_word(o.get("title").or_else(|| folded?.rest.get("title"))));
        match folded {
            Some(e) => with_reported(o, &e.rest, name.as_deref()),
            None => name_kind(o, None, name.as_deref()),
        }
        Some(call)
    }

    /// TOOL as a grant reads it: what the hooks see of the call, with its raw input.
    /// Whether TOOL writes Claude Code's own memory of this session's project ([`super::own_memory`]).
    async fn writes_own_memory(&self, tool: Option<&Value>) -> bool {
        if self.locked_as != Some(crate::settings::profiles::Provider::Claude) {
            return false;
        }
        let Some(home) = stig::var_os(stig::HOME_VAR).filter(|h| !h.is_empty()) else {
            return false;
        };
        let (login, cwd) = (
            std::path::PathBuf::from(home).join(".claude"),
            self.cwd.clone(),
        );
        let tool = tool.cloned();
        crate::clock::blocking(move |b| {
            super::own_memory::is_own_memory(b, &login, &cwd, tool.as_ref())
        })
        .await
        .unwrap_or(false)
    }

    pub(super) fn grant_step(&self, tool: Option<&Value>) -> crate::grants::Step {
        let call = self.tool_call_info(tool);
        // a command of no kind is a command to the grants and to the list of commands that always ask
        let kind = if call.kind == "other" && call.command.is_some() {
            "execute".to_owned()
        } else {
            call.kind
        };
        crate::grants::Step {
            kind,
            title: call.title,
            input: call.input,
            paths: call.paths,
        }
    }

    /// Whether a grant of this chat answers the request for TOOL: one covers it, and the matrix would ask. A "never"
    /// and a row that must always ask are not the grant's to answer.
    async fn granted(
        &self,
        tool: Option<&Value>,
        action: Action,
        facts: &runstav::methods::matrix::Facts,
    ) -> bool {
        let step = self.grant_step(tool);
        !norn::matrix::always_ask(action)
            && self.grants.allows(&step, &self.cwd)
            && !self.changes_a_listed_file(&step).await
            && self.dry_verdict(action, facts).await == runstav::methods::matrix::Verdict::Ask
    }

    /// Whether STEP changes a file that a grant never covers: one of the pair door's list
    /// ([`crate::pair::on_the_list`]).
    async fn changes_a_listed_file(&self, step: &crate::grants::Step) -> bool {
        if !step.changes_files() {
            return false;
        }
        let (root, paths) = (std::path::PathBuf::from(&self.cwd), step.paths.clone());
        crate::clock::blocking(move |b| paths.iter().any(|p| crate::pair::on_the_list(b, &root, p)))
            .await
            .unwrap_or(true)
    }

    /// The user gave this session an "Allow in this chat" on a request for STEP: the ledger and the hub's record of it.
    pub(super) async fn record_always(&self, step: crate::grants::Step, card: Option<i64>) {
        let g = self.grants.record(&self.id, &step, card, now());
        self.save_grant(&g).await;
    }

    /// Grant G as a record `always:<session>:<key>`, written as the hub.
    pub(super) async fn save_grant(&self, g: &runstav::methods::agents::Grant) {
        let Ok(data) = serde_json::to_value(g) else {
            return;
        };
        let name = g.id.strip_prefix("always:").unwrap_or(&g.id).to_owned();
        let meta = urdr::graph::TxMeta::new("hub", urdr::graph::Class::System, "agents/grants");
        annall::done(
            self.writer
                .db
                .write(meta, move |tx| {
                    norn::write::always::put(tx, &name, data).map(|_| ())
                })
                .await,
            "session",
        );
    }

    /// The Always grants of this session, revoked ones too.
    pub fn grants(&self) -> Vec<runstav::methods::agents::Grant> {
        self.grants.list()
    }

    /// Take grant ID back (`agents/grants/revoke`): the hub asks again for a matching request from now on.
    pub async fn revoke_grant(&self, id: &str) -> Result<runstav::methods::agents::Revoked, Error> {
        let (g, out) = self.grants.revoke(id).map_err(|e| invalid("grant", &e))?;
        self.save_grant(&g).await;
        Ok(out)
    }

    /// A request the user answers: it waits in the snapshot, under CARD's id when the matrix asked through one.  When
    /// [`unshown`] of the tool call CALL of a request. A request can name a call with no input of its own (Codex, for
    /// a tool of a server): then the input is the one of the call as it was reported.
    fn values_not_shown(&self, request: &Value) -> NotShown {
        let call = self.judged_call(Some(request)).unwrap_or_default();
        let raw = call.get("rawInput").cloned();
        let title = call
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let paths = call.as_object().map(super::locations).unwrap_or_default();
        let change = change_lines(call.get("content"));
        unshown(raw.as_ref(), title, &paths, &change)
    }

    /// TURN, the turn it came in, was cancelled or is over by now, nobody would answer it: it is answered cancelled.
    pub(super) fn hold_permission(
        self: &Arc<Self>,
        req: &Value,
        options: Vec<(String, String)>,
        resp: hermod::Responder<RequestPermissionResponse>,
        card: Option<i64>,
        turn: u64,
        held: Held,
    ) {
        let (pair, listed_file, pass, question) = match held {
            Held::Pairing => (true, false, None, None),
            Held::Step(q) => (false, q.listed_file, q.pass.clone(), Some(q)),
        };
        // an editor never gets a tool call's raw input (a Write carries the file), only the values that its card
        // would not show otherwise
        let asked = self.grant_step(req.get("toolCall"));
        let unshown = req.get("toolCall").map(|t| self.values_not_shown(t));
        let tool = req.get("toolCall").cloned().map(|mut t| {
            if let Some(o) = t.as_object_mut() {
                o.remove("rawInput");
            }
            t
        });
        let once = asked.always_asks() || listed_file;
        let note = if listed_file && pass.is_some() {
            Some(LISTED_NOTE)
        } else if asked.kind == "execute" && self.project_chat() {
            Some(READ_ONLY_NOTE)
        } else {
            None
        };
        let request = self.next_request.fetch_add(1, Ordering::Relaxed);
        let public = Permission {
            id: Some(match card {
                Some(c) => RpcId::Int(c),
                None => RpcId::Str(format!("r{request}")),
            }),
            title: tool
                .as_ref()
                .and_then(|t| t.get("title"))
                .and_then(Value::as_str)
                .map(|t| {
                    if pair {
                        format!("{PAIR_CARD} {t}")
                    } else {
                        t.to_string()
                    }
                }),
            tool,
            options: shown_options(req, pair, once),
        };
        let pending = Pending {
            request,
            asked,
            card,
            public,
            options,
            resp,
            pair,
            once,
            pass,
            note,
            question,
            rules: Vec::new(),
            unshown: unshown.unwrap_or_default(),
        };
        // the request is this process's doing: the row takes it only while it runs this process; held, it is in the
        // snapshot under the same lock as the core's step
        let (stepped, refused) = {
            let mut l = self.locked();
            l.policy = self.policy();
            let stepped = l.proc_step(TurnEvent::PermissionAsked {
                request,
                turn,
                card,
            });
            if stepped.fx.contains(&TurnEffect::Hold { request }) {
                l.permissions.push(pending);
                l.wait_begin();
                (stepped, None)
            } else {
                (stepped, Some(pending))
            }
        };
        if let Some(pending) = refused {
            // nobody answers its card either: the step withdrew it
            self.perform(stepped);
            self.settle(pending, None);
            return;
        }
        self.perform(stepped);
        self.life_changed();
        self.changed();
    }

    /// The user's answer to a request: OPTION (one the agent offered), or none to reject.  A request the matrix asked
    /// through a card is answered through that card: it is settled, the matrix is checked again (a cell that has
    /// become Never refuses whatever the answer), and every request waiting on it goes on.
    pub async fn answer_permission(
        self: &Arc<Self>,
        request: &RequestId,
        option: Option<&str>,
    ) -> Result<bool, Error> {
        self.answer_as(request, option, false).await
    }

    /// [`Self::answer_permission`], with BY_RULE for the answer that a rule of the project gives to a held request.
    pub(super) async fn answer_as(
        self: &Arc<Self>,
        request: &RequestId,
        option: Option<&str>,
        by_rule: bool,
    ) -> Result<bool, Error> {
        // the request is taken first: whoever answers second learns it, and leaves no rule behind
        let (mut stepped, turn, card, allow, always) = {
            let mut st = self.locked();
            let Some(at) = st.permissions.iter().position(|p| p.is(request)) else {
                return Err(st.no_such_request(request));
            };
            let p = &st.permissions[at];
            if let Some(o) = option
                && !p.options.iter().any(|(id, _)| id == o)
            {
                return Err(invalid(
                    "option",
                    "not one of the options the agent offered",
                ));
            }
            let allow = option.is_some_and(|o| {
                p.options
                    .iter()
                    .any(|(id, k)| id == o && k.starts_with("allow"))
            });
            // a pairing card's yes pairs the chat: no rule for the refused request itself
            let always = option
                .filter(|o| {
                    !p.pair
                        && !p.once
                        && p.options
                            .iter()
                            .any(|(id, k)| id == o && k == "allow_always")
                })
                .map(|_| p.asked.clone());
            let (card, taken) = (p.card, p.request);
            let turn = st.core().turn();
            let stepped = st.turn_step(TurnEvent::PermissionAnswered { request: taken });
            for p in &stepped.answered {
                let what = p.what(p.option(allow, option).as_deref());
                let by = if by_rule {
                    AnsweredBy::Rules
                } else {
                    AnsweredBy::You
                };
                st.note_answered(p, by, what);
            }
            (stepped, turn, card, allow, always)
        };
        let taken = std::mem::take(&mut stepped.answered);
        let Some(card) = card else {
            // no card to answer (the store made none): the answer goes as it is
            if let Some(step) = always {
                self.record_always(step, None).await;
            }
            let mut pair = false;
            for p in taken {
                // a pairing card: the request is refused whatever the answer; a yes pairs the chat
                pair |= p.pair && allow;
                let answer = p.option(allow, option);
                self.settle_if_asked(p, answer, turn);
            }
            self.perform(stepped);
            if pair {
                // after the lock: pairing reads the matrix
                let me = self.clone();
                crate::clock::spawn(
                    "session:pair-card",
                    async move { me.pair_from_card().await },
                );
            }
            self.changed();
            return Ok(true);
        };
        self.perform(stepped);
        let (choice, at) = (if allow { "allow" } else { "deny" }, now());
        let settled = self
            .writer
            .write(&crate::runner::user(), "cards/settle", move |tx| {
                let settled = norn::write::cards::card_settle(tx, card, choice, at)?;
                if settled && by_rule {
                    norn::write::cards::card_by_rule(tx, card)?;
                }
                Ok(settled)
            })
            .await;
        if let Err(e) = settled {
            tracing::warn!(session = %self.id, card, "matrix card not settled: {e:?}");
        }
        let allowed = self.card_gate(card).await == Gate::Allow;
        // an Always that the matrix refused leaves no grant
        if allowed && let Some(step) = always {
            self.record_always(step, Some(card)).await;
        }
        for p in taken {
            let answer = p.option(allowed, option);
            self.settle_if_asked(p, answer, turn);
        }
        self.release_card(card, option).await;
        self.changed();
        Ok(true)
    }

    /// P settled with ANSWER while TURN, the turn it was asked in, still waits for it; else cancelled.
    fn settle_if_asked(self: &Arc<Self>, p: Pending, answer: Option<String>, turn: u64) {
        let runs = lock(&self.state).core().asks_in(turn);
        self.settle(p, answer.filter(|_| runs));
    }

    /// What the matrix says of CARD now that it is settled.
    async fn card_gate(&self, card: i64) -> Gate {
        self.gate.refresh_from(&self.settings);
        let (g, at) = (self.gate.clone(), now());
        self.writer
            .db
            .read(move |c| Ok(g.recheck(c, card, at)))
            .await
            .unwrap_or_else(|e| Gate::Never(format!("the store did not answer: {e:?}")))
    }

    /// Matrix card CARD was settled (here, or in the cockpit): each request waiting on it goes on as the matrix says
    /// now ([`MatrixGate::recheck`]): the user's yes where it still holds, else refused.  CHOSEN is the option the
    /// user picked here.
    pub async fn release_card(self: &Arc<Self>, card: i64, chosen: Option<&str>) {
        let waiting: Vec<Pending> = {
            let mut st = self.locked();
            let mine: Vec<u64> = st
                .permissions
                .iter()
                .filter(|p| p.card == Some(card))
                .map(|p| p.request)
                .collect();
            if mine.is_empty() {
                return;
            }
            let mut taken = Vec::new();
            for request in mine {
                let answered = st
                    .turn_step(TurnEvent::PermissionAnswered { request })
                    .answered;
                for p in &answered {
                    let by = if chosen.is_some() {
                        AnsweredBy::You
                    } else {
                        AnsweredBy::Rules
                    };
                    let answer = chosen.map(str::to_owned);
                    let what = p.what(answer.as_deref());
                    st.note_answered(p, by, what);
                }
                taken.extend(answered);
            }
            taken
        };
        let allow = self.card_gate(card).await == Gate::Allow;
        for p in waiting {
            let answer = p.option(allow, chosen);
            self.settle(p, answer);
        }
        self.changed();
    }
}

/// What an agent is told when it waits on a job it started.
pub const WAIT_REFUSED: &str =
    "your job runs: end your turn, you are woken with its result (no waiting, polling or sleeping)";

/// A shell command that waits or polls (`sleep`, `pgrep`, `watch`, `until`, `tail -f`), as an `execute` tool call.
pub(super) fn is_wait_loop(tool: Option<&Value>) -> bool {
    let Some(t) = tool else { return false };
    if t.get("kind").and_then(Value::as_str) != Some("execute") {
        return false;
    }
    let command = t
        .pointer("/rawInput/command")
        .or_else(|| t.get("title"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let words: Vec<&str> = command
        .split(|c: char| !(c.is_alphanumeric() || c == '-' || c == '_'))
        .filter(|w| !w.is_empty())
        .collect();
    words
        .iter()
        .any(|w| matches!(*w, "sleep" | "pgrep" | "watch" | "until"))
        || words
            .windows(2)
            .any(|p| p[0] == "tail" && matches!(p[1], "-f" | "-F" | "--follow"))
}

/// What the `before-tool` hooks at the seam left to do ([`Session::seam_hooks`]).
pub(super) enum SeamHooks {
    /// Nothing subscribed: the seam as it was before hooks (`decide`).
    Today,
    /// The hooks ran and none denied, and the matrix asks: `decide` makes the card (or a grant allows).
    Decide,
    /// The answer is decided: the option, or none ("cancelled").
    Answer(Option<String>),
}

/// The start of a pairing card's title (the tool call's title follows): a yes pairs the chat, the change itself is
/// made again through the pair door.
pub(super) const PAIR_CARD: &str =
    "Pair this chat so it can make this change? It stays paired (Pair off in the panel ends it):";

/// The reject option of OPTIONS (once preferred), else none (the answer is "cancelled").
pub(super) fn pick_reject(options: &[(String, String)]) -> Option<String> {
    options
        .iter()
        .find(|(_, k)| k == "reject_once")
        .or_else(|| options.iter().find(|(_, k)| k.starts_with("reject")))
        .map(|(id, _)| id.clone())
}

/// The option that allows once: the only yes that an agent gets. None when it offers none.
pub(super) fn pick_allow(options: &[(String, String)]) -> Option<String> {
    options
        .iter()
        .find(|(_, k)| k == "allow_once")
        .map(|(id, _)| id.clone())
}

/// What a request that waits for the user is.
pub(super) enum Held {
    /// A card that pairs the chat.
    Pairing,
    /// The step itself, with what the rules of the project are asked again.
    Step(Box<Question>),
}

/// What the card of a change of a listed file says.
const LISTED_NOTE: &str = "drgnx does not write this file for a chat, also after a yes.";

/// What the card of a command of a chat in a project says.
const READ_ONLY_NOTE: &str =
    "This chat can read your project but not change it: a command that writes a file there fails.";

/// The `by` of an entry that the hub wrote about its own act: no words of the agent.
pub(super) const BY_HUB: &str = "hub";

/// Why a step that the matrix never allows as ACTION is refused, as the user reads it.
fn plain_why(action: Action) -> &'static str {
    match action {
        Action::CodeEdit | Action::ChatProjectEdit => {
            "Your rules do not let this agent change files here"
        }
        Action::CodeRead | Action::ChatProjectRead => {
            "Your rules do not let this agent read files here"
        }
        Action::Network => "Your rules do not let this agent use the network",
        Action::CommandRun => "Your rules do not let this agent run commands",
        Action::Commit => "Your rules do not let this agent commit",
        Action::PushCi | Action::PushMain => "Your rules do not let this agent push",
        _ => "Your rules do not allow this step",
    }
}

/// Why each step but reading is refused to an agent with no lock, and what the user can do.
pub(super) const CHAT_ONLY: &str = "This agent can only chat: drgnx holds no lock for it. To change files or run commands, use \
                         Claude, Codex or Kimi";

/// Why a request with a lasting yes and no "allow once" is refused, as the chat says it.
const NO_ALLOW_ONCE: &str =
    "the agent offers no allow once, and a lasting yes would stop it from asking";

/// REQ's options as the user sees them. The one lasting yes is the hub's "Allow in this chat", whatever the agent
/// calls it (a command prefix, "for this session"); its other lasting ones promise more than the hub does and are left
/// out, and a pairing card has none. ONCE, a command that always asks or a change of a listed file: "allow once" and
/// one "deny", nothing else.
fn shown_options(req: &Value, pair: bool, once: bool) -> Vec<Value> {
    if once {
        let all: Vec<&Value> = req
            .get("options")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .collect();
        let kind = |o: &&Value, k: &str| o.get("kind").and_then(Value::as_str) == Some(k);
        let deny = all
            .iter()
            .find(|o| kind(o, "reject_once"))
            .or_else(|| all.iter().find(|o| kind(o, "reject_always")));
        return all
            .iter()
            .find(|o| kind(o, "allow_once"))
            .into_iter()
            .chain(deny)
            .map(|o| (*o).clone())
            .collect();
    }
    let mut lasting = pair;
    let mut out = Vec::new();
    for option in req
        .get("options")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let mut option = option.clone();
        if option.get("kind").and_then(Value::as_str) == Some("allow_always") {
            if std::mem::replace(&mut lasting, true) {
                continue;
            }
            if let Some(o) = option.as_object_mut() {
                o.insert("name".into(), json!("Allow in this chat"));
            }
        }
        out.push(option);
    }
    out
}

/// What a tool call is in the matrix's words, and the facts a card shows (the hub's own reading of it).
pub(super) fn classify(
    tool: Option<&Value>,
    git_ok: bool,
) -> (Action, runstav::methods::matrix::Facts) {
    let kind = tool
        .and_then(|t| t.get("kind"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let command = tool
        .and_then(|t| t.pointer("/rawInput/command").or_else(|| t.get("title")))
        .and_then(Value::as_str)
        .map(str::to_string);
    let paths: Vec<&str> = tool
        .and_then(|t| t.get("locations"))
        .and_then(Value::as_array)
        .map(|l| {
            l.iter()
                .filter_map(|p| p.get("path").and_then(Value::as_str))
                .filter(|p| p.starts_with('/'))
                .collect()
        })
        .unwrap_or_default();
    let action = match kind {
        "read" | "search" | "think" | "switch_mode" => Action::CodeRead,
        "fetch" => Action::Network,
        "edit" | "delete" | "move" => Action::CodeEdit,
        // `execute`, and each kind that the hub does not know, `other` and none included
        _ => {
            // only a command's own title stands for it: another step's title is words about it
            let c = if kind == "execute" {
                command.as_deref()
            } else {
                tool.and_then(|t| t.pointer("/rawInput/command"))
                    .and_then(Value::as_str)
            }
            .unwrap_or("");
            // each spelling of a push and of a commit, also in a text that is not read
            match fylgja::rules::row(c, git_ok) {
                fylgja::rules::Row::Push { main: true } => Action::PushMain,
                fylgja::rules::Row::Push { main: false } => Action::PushCi,
                fylgja::rules::Row::Commit => Action::Commit,
                fylgja::rules::Row::Read if kind == "execute" => Action::CodeRead,
                fylgja::rules::Row::Read | fylgja::rules::Row::Run => Action::CommandRun,
            }
        }
    };
    // equal facts are one card and one yes: they hold what the user is asked about, the whole change and not only its
    // title and paths.  Facts that cannot be made are equal to no others.
    let facts = serde_json::from_value(
        json!({"command": command, "paths": paths, "diff_hash": question_hash(tool, None)}),
    )
    .or_else(|_| {
        static ASKED: AtomicU64 = AtomicU64::new(0);
        let once = format!(
            "{} {:?}",
            ASKED.fetch_add(1, Ordering::Relaxed),
            stund::wall()
        );
        serde_json::from_value(json!({"diff_hash": question_hash(tool, Some(&once))}))
    })
    .unwrap_or_default();
    (action, facts)
}

/// The SHA-256 of TOOL as the request shows it, without what is new at each try of the same call (its id and its
/// state), and of ONCE for a question that no later one may match.
fn question_hash(tool: Option<&Value>, once: Option<&str>) -> String {
    let mut shown = tool.cloned().unwrap_or(Value::Null);
    if let Some(o) = shown.as_object_mut() {
        o.remove("toolCallId");
        o.remove("status");
    }
    sha2::Sha256::digest(format!("{shown}{}", once.unwrap_or_default()).as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub(super) fn reply(resp: hermod::Responder<RequestPermissionResponse>, option: Option<String>) {
    let outcome = match option {
        Some(id) => json!({"outcome": {"outcome": "selected", "optionId": id}}),
        None => json!({"outcome": {"outcome": "cancelled"}}),
    };
    if let Ok(r) = serde_json::from_value::<RequestPermissionResponse>(outcome) {
        annall::done(resp.respond(r), "session");
    }
}

#[cfg(test)]
mod wait_tests {
    use super::*;

    fn exec(command: &str) -> Value {
        json!({"kind": "execute", "title": command, "rawInput": {"command": command}})
    }

    #[test]
    fn waits_and_polls_are_wait_loops_other_commands_are_not() {
        for c in [
            "sleep 30; pgrep -f x",
            "until test -f done; do :; done",
            "tail -f build.log",
            "watch -n1 ls",
            "cargo test && sleep 5",
        ] {
            assert!(is_wait_loop(Some(&exec(c))), "{c}");
        }
        for c in [
            "cargo test",
            "git status",
            "tail -n 5 build.log",
            "echo sleepy",
        ] {
            assert!(!is_wait_loop(Some(&exec(c))), "{c}");
        }
        let read = json!({"kind": "read", "title": "sleep.txt"});
        assert!(!is_wait_loop(Some(&read)) && !is_wait_loop(None));
    }

    /// The facts of a request are the key of its question: equal facts are one card, and one yes.
    fn facts(mut call: Value, id: &str) -> runstav::methods::matrix::Facts {
        call["toolCallId"] = json!(id);
        classify(Some(&call), false).1
    }

    fn object(v: Value) -> Map<String, Value> {
        v.as_object().cloned().unwrap_or_default()
    }

    /// What a request says joined with what was reported of the same call.
    fn joined(asked: Value, told: Value, name: Option<&str>) -> Value {
        let mut call = object(asked);
        with_reported(&mut call, &object(told), name);
        Value::Object(call)
    }

    fn action(call: &Value) -> Action {
        classify(Some(call), false).0
    }

    #[test]
    fn a_request_is_judged_with_the_reported_call_and_the_stricter_one_counts() {
        let ran = json!({"kind": "execute", "rawInput": {"command": "cargo test"}});
        // the call's id only, and a request that calls a command an edit
        for asked in [
            json!({"toolCallId": "t"}),
            json!({"kind": "edit", "title": "Edit"}),
        ] {
            let call = joined(asked, ran.clone(), None);
            assert_eq!(action(&call), Action::CommandRun, "{call}");
            assert_eq!(call["rawInput"]["command"], "cargo test");
        }
        // a command of the request that is not the reported one: both are judged
        let call = joined(
            json!({"kind": "execute", "rawInput": {"command": "ls"}}),
            json!({"kind": "execute", "rawInput": {"command": "git push origin main"}}),
            None,
        );
        assert_eq!(action(&call), Action::PushMain, "{call}");
        // a report that says less does not soften the request
        let call = joined(
            json!({"kind": "execute", "rawInput": {"command": "make"}}),
            json!({"kind": "read"}),
            None,
        );
        assert_eq!(action(&call), Action::CommandRun, "{call}");
    }

    #[test]
    fn a_step_of_no_known_kind_is_a_command_and_never_a_read() {
        for call in [
            json!({"toolCallId": "t"}),
            json!({"title": "ls"}),
            json!({"kind": "other", "title": "Additional sandbox permissions"}),
            json!({"kind": "spawn", "rawInput": {"command": "ls"}}),
        ] {
            assert_eq!(action(&call), Action::CommandRun, "{call}");
        }
        // a command without a kind is judged as one, and no name softens it
        let call = joined(
            json!({"rawInput": {"command": "git push"}}),
            json!({}),
            Some("read"),
        );
        assert!(call.get("kind").is_none(), "{call}");
        assert_eq!(action(&call), Action::PushCi, "{call}");
        // DeepSeek Harness says `other` for its own tools, which the hub reads as no kind: the name tells them
        for report in [json!({"kind": "other"}), json!({})] {
            let call = joined(json!({}), report, Some("write"));
            assert_eq!(action(&call), Action::CodeEdit, "{call}");
        }
        // with no report a title names no tool
        let mut call = object(json!({"title": "read"}));
        name_kind(&mut call, None, Some("read"));
        assert_eq!(action(&Value::Object(call)), Action::CommandRun);
    }

    #[test]
    fn two_edits_of_one_file_with_another_content_are_two_questions() {
        let edit = |new: &str| {
            json!({"kind": "edit", "title": "Edit a.rs", "locations": [{"path": "/w/a.rs"}],
                   "content": [{"type": "diff", "path": "/w/a.rs", "oldText": "a", "newText": new}]})
        };
        assert_ne!(facts(edit("b"), "1"), facts(edit("c"), "2"));
        assert_eq!(facts(edit("b"), "1"), facts(edit("b"), "2"));
        assert_eq!(facts(exec("make"), "1"), facts(exec("make"), "2"));
    }

    #[test]
    fn a_request_whose_facts_cannot_be_made_is_equal_to_no_other() {
        let long = "x".repeat(70_000);
        let other = "y".repeat(70_000);
        assert_ne!(facts(exec(&long), "1"), facts(exec(&other), "2"));
        assert_ne!(facts(exec(&long), "1"), facts(exec(&long), "1"));
    }

    #[test]
    fn only_a_plain_read_command_is_a_read() {
        for c in [
            "ls -la src",
            "cat README.md",
            "head -n 20 a.rs",
            "tail -n 5 build.log",
            "wc -l a.rs",
            "rg -n foo src",
            "grep -n foo src",
        ] {
            assert_eq!(classify(Some(&exec(c)), false).0, Action::CodeRead, "{c}");
        }
        // every way around the list stays an edit: chained, piped, substituted or redirected commands, rg's
        // preprocessor and decompression, anything not on the list; git always (a repository's core.fsmonitor runs on
        // `git status`, its diff.external on `git diff`)
        for c in [
            "git status",
            "git log --oneline -5",
            "git diff HEAD~1",
            "git show abc123",
            "git blame a.rs",
            "ls; rm x",
            "ls && rm x",
            "cat a | sh",
            "cat a > b",
            "cat < a",
            "ls $(rm x)",
            "ls `rm x`",
            "ls\nrm x",
            "git -c core.pager=sh log",
            "git log -c",
            "git --exec-path=/tmp log",
            "git diff --output=x",
            "git diff --ext-diff",
            "git log --textconv",
            "git commit -m x",
            "git push",
            "git checkout .",
            "rg --pre sh foo",
            "rg --pre=sh foo",
            "rg -z foo",
            "rg -iz foo",
            "rg --search-zip foo",
            "rg --hostname-bin=x foo",
            "grep -rn foo src",
            "find . -exec rm {} +",
            "ls --exec x",
            "rm x",
            "/bin/ls",
            "FOO=1 ls",
            "",
        ] {
            assert_ne!(classify(Some(&exec(c)), false).0, Action::CodeRead, "{c:?}");
        }
    }

    /// In a folder the user trusted a chat's git status, log, diff, show and blame are reads; every other git
    /// command, a global option and an option that writes or runs something stay edits, and so does every git
    /// command elsewhere.
    #[test]
    fn git_reads_count_only_in_a_trusted_folder() {
        for c in [
            "git status",
            "git log --oneline -5",
            "git diff HEAD^",
            "git show abc123",
            "git blame a.rs",
        ] {
            assert_eq!(classify(Some(&exec(c)), true).0, Action::CodeRead, "{c}");
            assert_ne!(classify(Some(&exec(c)), false).0, Action::CodeRead, "{c}");
        }
        for c in [
            "git -c core.pager=sh log",
            "git --exec-path=/tmp log",
            "git -C /x status",
            "git log -c",
            "git log -ic",
            "git diff --output=x",
            "git diff --ext-diff",
            "git log --textconv",
            "git show --open-files-in-pager",
            "git commit -m x",
            "git checkout .",
            "git status; rm x",
            "git log | sh",
            "git",
        ] {
            assert_ne!(classify(Some(&exec(c)), true).0, Action::CodeRead, "{c:?}");
        }
    }
}
