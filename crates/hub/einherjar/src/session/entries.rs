//! A session's entries and steps as its reader task keeps them (`State`): the agent's updates turned into
//! transcript entries, tool calls and open steps.

use super::*;

/// The session's turn core, locked for reading (no `DerefMut`: a process's code cannot change it).
pub(super) struct CoreRead<'a>(MutexGuard<'a, TurnCore>);

impl std::ops::Deref for CoreRead<'_> {
    type Target = TurnCore;

    fn deref(&self) -> &TurnCore {
        &self.0
    }
}

impl State {
    /// A state with a core of its own (a unit test's: no cell).
    #[cfg(test)]
    pub(super) fn new() -> State {
        State::with_core(Arc::new(Mutex::new(TurnCore::new())))
    }

    /// The process's state, on the session's CORE (the cell's: it lives across launches).  Lock order: the cell's row,
    /// then this state, then the core.
    pub(super) fn with_core(core: Arc<Mutex<TurnCore>>) -> State {
        State {
            core,
            policy: life::Policy::default(),
            epoch: 1,
            tool_ended: false,
            flushed: 0,
            unsent_at: None,
            cur: None,
            stash: None,
            given_back: false,
            last_mid: None,
            minted: 0,
            last_update: now(),
            cmd_counts: HashMap::new(),
            advised: HashSet::new(),
            max_repeat: 0,
            tokens: 0,
            turn_cost: 0.0,
            turns: 0,
            steps_begun: 0,
            mcp_begun: Vec::new(),
            live_out: Vec::new(),
            follow_tool: None,
            plan_now: None,
            concluded: Default::default(),
            bg: Default::default(),
            known: Default::default(),
            causes: Default::default(),
            closed: Vec::new(),
            before: None,
            before_mark: None,
            edits: Vec::new(),
            seq: 0,
            entries: Vec::new(),
            tools: HashMap::new(),
            tool_meta: HashMap::new(),
            own: None,
            open: None,
            dirty: BTreeSet::new(),
            revised: BTreeSet::new(),
            md: None,
            permissions: Vec::new(),
            talk: None,
            answered: Default::default(),
            usage: None,
            commands: Vec::new(),
            info: Map::new(),
        }
    }

    /// A message the agent sent that this code does not know (a method, or an update kind outside ACP v1's schema):
    /// shown as a notice with what it said, never dropped.
    pub(super) fn unrecognised(&mut self, method: &str, params: &Value) {
        /// The most bytes of what the agent said that a notice shows.
        const SHOWN_MAX: usize = 4000;
        self.seq += 1;
        self.open = None;
        let mut shown = params.to_string();
        if shown.len() > SHOWN_MAX {
            let mut end = SHOWN_MAX;
            while !shown.is_char_boundary(end) {
                end -= 1;
            }
            shown.truncate(end);
            shown.push('…');
        }
        let mut rest = Map::new();
        rest.insert(
            "text".into(),
            json!(format!(
                "the agent sent {method}, which drgnx does not show as an entry: {shown}"
            )),
        );
        rest.insert("method".into(), json!(method));
        self.push(EntryType::Notice, rest);
    }

    /// The session's turn core (the cell's), locked, to read: last in the lock order, so never held across a call that
    /// takes the cell's row or this state.  Read-only: the core changes only by [`life::transition`] ([`State::life_step`]
    /// for a process, [`SessionCell::apply`] for none), the session's one writer.
    pub(super) fn core(&self) -> CoreRead<'_> {
        CoreRead(lock(&self.core))
    }

    /// What the transcript file is given next: each entry it does not hold yet, and each one it holds that changed
    /// since (a later line for an index replaces the earlier one), as (index, entry); a turn not yet sent to the agent
    /// waits.
    pub(super) fn take_flush(&mut self) -> Vec<(u64, Entry)> {
        let to = self
            .unsent_at
            .unwrap_or(self.entries.len())
            .min(self.entries.len());
        let from = self.flushed.min(to);
        // the revisions first (each an entry the file holds that changed since), then what is new
        let revised = std::mem::take(&mut self.revised);
        self.flushed = to;
        let mut out: Vec<(u64, Entry)> = revised
            .into_iter()
            .filter_map(|i| self.entries.get(i).map(|e| (i as u64, e.clone())))
            .collect();
        out.extend(
            self.entries[from..to]
                .iter()
                .enumerate()
                .map(|(i, e)| ((from + i) as u64, e.clone())),
        );
        out
    }

    /// The tool calls still pending or running in the entries of a process that is gone (a restart, an exit): each
    /// is marked orphaned, with WHY (`hub-restarted`, `agent-exited`), and is a revision of the transcript; their
    /// indexes.
    pub(super) fn orphan_running(&mut self, why: &str) -> Vec<usize> {
        let mut gone = Vec::new();
        for (i, e) in self.entries.iter_mut().enumerate() {
            if e.kind != EntryType::Tool {
                continue;
            }
            let running = matches!(
                ToolState::of(&e.rest),
                ToolState::Pending | ToolState::Running
            );
            if running {
                e.rest.insert("status".into(), json!(ToolState::ORPHANED));
                e.rest.insert("orphaned".into(), json!(why));
                gone.push(i);
            }
        }
        for i in &gone {
            self.touch(*i);
        }
        gone
    }

    /// Entry I changed: the editors get it at the next event, and the transcript file a revision of it when it holds
    /// it already.
    pub(super) fn touch(&mut self, i: usize) -> bool {
        if i < self.flushed {
            self.revised.insert(i);
        }
        self.dirty.insert(i)
    }

    /// The budget booked DELTA of cost; the turn running owns it.
    pub(super) fn add_turn_cost(&mut self, delta: f64) {
        self.turn_cost += delta;
    }

    /// What the turn that just ended cost: what the budget booked during it.  None when nothing was booked (an agent
    /// that reports no cost, or a total that did not move), never 0.0.
    pub(super) fn take_turn_cost(&mut self) -> Option<f64> {
        let cost = std::mem::take(&mut self.turn_cost);
        (cost > 0.0).then_some(cost)
    }

    /// Close the step running (if any) at END, carrying USE.
    pub(super) fn step_close(&mut self, end: f64, turn_use: Option<TurnUse>) {
        if let Some(open) = self.cur.take() {
            // the entry says how long its step took, also in the saved conversation
            if let Some(i) = open
                .tool_id
                .as_deref()
                .and_then(|id| self.tools.get(id).copied())
                && let Some(e) = self.entries.get_mut(i)
            {
                let before = e.rest.get("secs").and_then(Value::as_f64).unwrap_or(0.0);
                let secs = before + (end - open.start).max(0.0);
                e.rest
                    .insert("secs".into(), json!((secs * 10.0).round() / 10.0));
                self.touch(i);
            }
            let context = (turn_use.is_some() || open.class == StepClass::JobWait)
                .then(|| self.usage.as_ref().and_then(|u| u.used))
                .flatten()
                .map(|used| used as i64);
            let u = turn_use.unwrap_or_default();
            let mut detail = open.tool_id.as_deref().and_then(|id| self.tool_detail(id));
            // a subagent's step keeps its parent, with a detail of its own if it has none
            if let Some(p) = &open.parent_tool {
                let name = open
                    .tool_id
                    .as_deref()
                    .and_then(|id| self.tool_meta.get(id))
                    .and_then(|m| m.name.clone());
                detail
                    .get_or_insert_with(|| norn::write::work::StepDetail {
                        tool: name,
                        origin: "acp".into(),
                        ..Default::default()
                    })
                    .parent_tool = Some(p.clone());
            }
            let command = open.tool_id.as_deref().and_then(|id| self.tool_command(id));
            let call_end = open
                .tool_id
                .as_deref()
                .and_then(|id| self.entries.get(*self.tools.get(id)?))
                .map(|e| call_status(&e.rest))
                .filter(|s| {
                    use crate::work::presence::CallStatus;
                    matches!(s, CallStatus::Completed | CallStatus::Failed)
                });
            let diffs = open
                .tool_id
                .as_deref()
                .map(|id| self.tool_diffs(id))
                .unwrap_or_default();
            let earlier = open
                .tool_id
                .as_deref()
                .and_then(|id| self.tool_meta.get(id))
                .map(|m| m.earlier.clone())
                .unwrap_or_default();
            let cell = open.is_edit().then(|| {
                let c = crate::timeline::EditCell::default();
                self.edits.retain(|e| !e.is_done());
                self.edits.push(c.clone());
                c
            });
            self.closed.push(ClosedStep {
                cell,
                detail,
                command,
                call_end,
                diffs,
                earlier,
                open,
                end,
                turn_id: u.turn_id,
                tokens_in: u.tokens_in,
                tokens_out: u.tokens_out,
                cache_read: u.cache_read,
                cache_write: u.cache_write,
                cost: u.cost,
                context,
                before: self.before.take(),
                mark: self.before_mark.take(),
            });
        }
    }

    /// The detail of tool call ID from what the entry holds now.
    pub(super) fn tool_detail(&self, id: &str) -> Option<norn::write::work::StepDetail> {
        let rest = &self.entries.get(*self.tools.get(id)?)?.rest;
        let s = |k: &str| rest.get(k).and_then(Value::as_str);
        let locations = rest
            .get("locations")
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice);
        crate::work::detail::of(
            self.tool_meta.get(id).and_then(|m| m.name.as_deref()),
            s("kind"),
            s("title"),
            locations,
            rest.get("rawInput"),
        )
    }

    /// The `diff` items of tool call ID's content as the entry holds it now.
    pub(super) fn tool_diffs(&self, id: &str) -> Diffs {
        self.tools
            .get(id)
            .and_then(|i| self.entries.get(*i))
            .map(|e| crate::work::edit_lines::diffs(e.rest.get("content")))
            .unwrap_or_default()
    }

    /// The command of tool call ID when it is a shell step (kind `execute`, or Claude's `Bash`): `rawInput.command`, a
    /// string or a list of words.
    pub(super) fn tool_command(&self, id: &str) -> Option<String> {
        let rest = &self.entries.get(*self.tools.get(id)?)?.rest;
        let shell = rest.get("kind").and_then(Value::as_str) == Some("execute")
            || self.tool_meta.get(id).and_then(|m| m.name.as_deref()) == Some("Bash");
        if !shell {
            return None;
        }
        match rest.get("rawInput")?.get("command")? {
            Value::String(s) => Some(s.clone()),
            Value::Array(words) => Some(
                words
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(" "),
            ),
            _ => None,
        }
    }

    /// The running step ends and a step of CLASS begins.
    pub(super) fn step_begin(
        &mut self,
        class: StepClass,
        tool: Option<(&str, Option<&str>, Option<&str>)>,
    ) {
        let at = now();
        self.step_close(at, None);
        self.steps_begun += 1;
        self.given_back = false;
        self.cur = Some(OpenStep {
            class,
            start: at,
            tool: tool.map(|t| t.0.to_string()),
            tool_kind: tool.and_then(|t| t.1).map(str::to_string),
            tool_id: tool.and_then(|t| t.2).map(str::to_string),
            message_id: self.last_mid.clone(),
            key: self.steps_begun,
            mcp: false,
            parent_tool: tool
                .and_then(|t| t.2)
                .and_then(|id| self.tool_meta.get(id))
                .and_then(|m| m.parent.clone()),
        });
    }

    /// A step of thinking when none runs (text arriving between tool calls).
    pub(super) fn step_think(&mut self, message_id: Option<&str>) {
        if self.cur.is_none() {
            self.step_begin(StepClass::Think, None);
        }
        if let Some(c) = self.cur.as_mut()
            && c.class == StepClass::Think
            && message_id.is_some()
        {
            c.message_id = message_id.map(str::to_string);
        }
    }

    /// A permission request makes the step wait for the user; the step it interrupted comes back after.
    pub(super) fn wait_begin(&mut self) {
        self.stash_begin(StepClass::UserWait);
    }

    /// A wait of CLASS (user, machine queue) cuts into the step running; that step comes back after.
    pub(super) fn stash_begin(&mut self, class: StepClass) {
        if self.stash.is_none() {
            self.stash = self.cur.clone();
        }
        self.step_begin(class, None);
    }

    /// Tool call ID is finished, refused by the hub or the user: its step ends now and thinking begins (true).  The
    /// step a wait just gave back has had nothing run in it, so it goes without a row: its time before the wait is the
    /// row it already has.
    pub(super) fn call_refused(&mut self, id: &str) -> bool {
        if self.cur.as_ref().and_then(|c| c.tool_id.as_deref()) != Some(id) {
            return false;
        }
        if self.given_back {
            self.cur = None;
        }
        self.step_begin(StepClass::Think, None);
        true
    }

    /// The hub's advice denied TOOL (a `toolCall`): its command counts toward no `repeat`, now or when retried.
    pub(super) fn call_advised(&mut self, tool: &Value) {
        let key = cmd_key(
            tool.get("title").and_then(Value::as_str),
            tool.get("rawInput"),
        );
        self.cmd_counts.remove(&key);
        self.max_repeat = self.cmd_counts.values().copied().max().unwrap_or(0);
        self.advised.insert(key);
    }

    pub(super) fn wait_end(&mut self) {
        if !self.permissions.is_empty() {
            return;
        }
        let at = now();
        self.step_close(at, None);
        if let Some(mut prev) = self.stash.take() {
            prev.start = at;
            self.cur = Some(prev);
            self.given_back = true;
        }
    }

    /// EV through the turn core.  The requests it answers or cancels leave the snapshot here, under the same lock,
    /// and the step the user waited in ends; the shell replies to them ([`Session::perform`]).  A turn that starts
    /// gets its entry and its first step here too.
    pub(super) fn turn_step(&mut self, row: &mut life::Row, ev: TurnEvent) -> Stepped {
        self.take_step(row, life::Event::Turn(ev))
    }

    /// EV, something this process did (its answer, a tool call's end, its prompt on its way), stamped with its epoch:
    /// the row takes it only while it runs this process ([`life::Event::Proc`]).
    pub(super) fn proc_step(&mut self, row: &mut life::Row, ev: TurnEvent) -> Stepped {
        let epoch = self.epoch;
        self.take_step(row, life::Event::Proc { epoch, ev })
    }

    /// EV applied to ROW (the cell's, locked before this `State`: [`Session::locked`]) by the session's one writer
    /// ([`life::transition`]): the row and the core changed together, the core's effects done as
    /// [`State::turn_step`]'s, the rest for the shell.  An ended session refuses as an exited one does.  The step of a
    /// process that is not the one the row runs now (an older launch's) changes nothing: its own events (its exit, its
    /// close) need the row to run it, and the others never reach a newer process through an older object.
    pub(super) fn life_step(
        &mut self,
        _: super::cell::ByCell,
        row: &mut life::Row,
        ev: life::Event,
    ) -> Stepped {
        self.take_step(row, ev)
    }

    /// The step of [`State::life_step`], for it and the turn's own.
    fn take_step(&mut self, row: &mut life::Row, ev: life::Event) -> Stepped {
        let running = life::process(&row.life);
        let own = matches!(
            ev,
            life::Event::Exited(_) | life::Event::Close(_) | life::Event::JobsRunning
        );
        if running != Some(self.epoch) && (own || running.is_some()) {
            return Stepped::default();
        }
        // the core's lock is held for the step only: what follows (`stepped`) reads it again
        let fx = life::transition(row, &mut lock(&self.core), ev, now_ms(), &self.policy);
        let (mut turn, mut rest) = (Vec::new(), Vec::new());
        for e in fx {
            match e {
                // the core's own refusals reach the door as the row's
                life::Effect::Turn(TurnEffect::NotFree) => {
                    turn.push(TurnEffect::NotFree);
                    rest.push(life::Effect::Refused(life::Refusal::NotFree));
                }
                life::Effect::Turn(TurnEffect::Exited) => {
                    turn.push(TurnEffect::Exited);
                    rest.push(life::Effect::Refused(life::Refusal::Exited));
                }
                life::Effect::Turn(t) => turn.push(t),
                life::Effect::Refused(r) => {
                    turn.push(match r {
                        life::Refusal::NotFree => TurnEffect::NotFree,
                        _ => TurnEffect::Exited,
                    });
                    rest.push(life::Effect::Refused(r));
                }
                e => rest.push(e),
            }
        }
        let mut out = self.stepped(turn);
        out.life = rest;
        out
    }

    /// Does the prompt the hub keyed KEY wait in the core's queue or stand in the transcript ([`Session::holds_key`])?
    pub(super) fn holds(&self, key: &str) -> bool {
        self.core().queue().has_key(key)
            || self.entries.iter().any(|e| {
                e.kind == EntryType::User && e.rest.get("key").and_then(Value::as_str) == Some(key)
            })
    }

    pub(super) fn stepped(&mut self, fx: Vec<TurnEffect>) -> Stepped {
        let mut out = Stepped::default();
        for e in &fx {
            let (request, answered) = match e {
                TurnEffect::Answer { request } => (*request, true),
                TurnEffect::Cancel { request } => (*request, false),
                // no model request until the wake: the step is the wait
                TurnEffect::EndTurn { waiting: true, .. } => {
                    self.step_begin(StepClass::JobWait, None);
                    continue;
                }
                TurnEffect::EndTurn { paused: true, .. } => {
                    self.step_begin(StepClass::Paused, None);
                    continue;
                }
                TurnEffect::StartTurn { item, .. } => {
                    self.unsent_at = Some(self.entries.len());
                    self.turns += 1;
                    self.begin_turn(item);
                    continue;
                }
                TurnEffect::Prompt { .. } => {
                    self.unsent_at = None;
                    continue;
                }
                TurnEffect::PutBack { .. } => {
                    self.turns = self.turns.saturating_sub(1);
                    self.undo_turn();
                    continue;
                }
                _ => continue,
            };
            if let Some(at) = self.permissions.iter().position(|p| p.request == request) {
                let p = self.permissions.remove(at);
                if answered {
                    out.answered.push(p);
                } else {
                    self.note_answered(&p, AnsweredBy::Turn, AnsweredWhat::Ended);
                    out.cancelled.push(p);
                }
                self.wait_end();
            }
        }
        out.held = fx.contains(&TurnEffect::WheelHeld);
        out.fx = fx;
        out
    }

    /// P was answered (or ended): kept for the answer that comes after. An answer of the user or of the rules leaves a
    /// line in the conversation.
    pub(super) fn note_answered(&mut self, p: &Pending, by: AnsweredBy, what: AnsweredWhat) {
        let Some(id) = p.public.id.clone() else {
            return;
        };
        self.answered.push_back((id, by, what));
        while self.answered.len() > ANSWERED_KEPT {
            self.answered.pop_front();
        }
        let by = match by {
            AnsweredBy::You => "you",
            AnsweredBy::Rules => "rules",
            AnsweredBy::Turn => return,
        };
        let answer = match what {
            AnsweredWhat::AllowedOnce => "allowed once",
            AnsweredWhat::AllowedAlways => "allowed always",
            AnsweredWhat::Denied => "denied",
            AnsweredWhat::Ended => return,
        };
        let mut rest = Map::new();
        rest.insert(
            "title".into(),
            json!(p.public.title.clone().unwrap_or_default()),
        );
        rest.insert("answer".into(), json!(answer));
        rest.insert("by".into(), json!(by));
        if !p.rules.is_empty() {
            rest.insert("rules".into(), json!(p.rules));
        }
        // the places that the question is about: what keeps a private title out of the file
        if let Some(places) = p.public.tool.as_ref().and_then(|t| t.get("locations")) {
            rest.insert("locations".into(), places.clone());
        }
        self.push(EntryType::Answered, rest);
    }

    /// A grant of this chat allowed the request for TOOL: the line under its step says so.
    pub(super) fn note_granted(&mut self, tool: Option<&Value>) {
        self.note_allowed(tool, "chat", &[], &[]);
    }

    /// The rules RULES of the project allowed the request for TOOL: the line under its step names them.
    pub(super) fn note_ruled(&mut self, tool: Option<&Value>, rules: &[String], named: &[String]) {
        // "rule": a rule of the project; "rules" is the hub's own answer of its permission rows
        self.note_allowed(tool, "rule", rules, named);
    }

    /// The entry of the call CALL, when the conversation draws it as a line of its own: reads and searches are one line
    /// together, and a subagent's steps are inside its own.
    fn step_line(&self, call: &str) -> Option<usize> {
        let i = *self.tools.get(call)?;
        let own = self.tool_meta.get(call).is_none_or(|m| m.parent.is_none());
        let kind = self.entries[i].rest.get("kind").and_then(Value::as_str);
        (own && !matches!(kind, Some("read" | "search"))).then_some(i)
    }

    fn note_allowed(&mut self, tool: Option<&Value>, by: &str, rules: &[String], named: &[String]) {
        let mut rest = Map::new();
        // the rules go on the step's own entry: its line says so, and the answer has no line of its own
        let call = tool
            .and_then(|t| t.get("toolCallId"))
            .and_then(Value::as_str);
        if !named.is_empty()
            && let Some(i) = call.and_then(|c| self.step_line(c))
        {
            self.entries[i].rest.insert("ruled".into(), json!(named));
            self.touch(i);
            rest.insert("on_step".into(), json!(true));
        }
        let title = tool.and_then(|t| t.get("title")).and_then(Value::as_str);
        rest.insert("title".into(), json!(title.unwrap_or_default()));
        rest.insert("answer".into(), json!("allowed once"));
        rest.insert("by".into(), json!(by));
        if !rules.is_empty() {
            rest.insert("rules".into(), json!(rules));
        }
        if !named.is_empty() {
            rest.insert("named".into(), json!(named));
        }
        if let Some(places) = tool.and_then(|t| t.get("locations")) {
            rest.insert("locations".into(), places.clone());
        }
        self.push(EntryType::Answered, rest);
    }

    /// The refusal of an answer to ID: who answered it and how, when the session remembers it.
    pub(super) fn no_such_request(&self, id: &RequestId) -> Error {
        let was = self
            .answered
            .iter()
            .rev()
            .find(|(public, _, _)| same_request(public, id));
        let error = invalid("request", "no such permission request (answered already?)");
        match was {
            Some(&(_, by, what)) => {
                error.with_data(json!(RefusalData::AlreadyAnswered { by, what }))
            }
            None => error,
        }
    }

    /// A turn of ITEM began: its user entry, and a step of thinking.
    pub(super) fn begin_turn(&mut self, item: &Queued) {
        self.last_update = now();
        self.cmd_counts.clear();
        self.advised.clear();
        self.max_repeat = 0;
        self.open = None;
        self.text(EntryType::User, &item.text, None);
        if let Some(e) = self.entries.last_mut() {
            if let Some(tag) = item.origin.tag() {
                e.rest.insert("origin".into(), json!(tag));
            }
            if item.steer {
                e.rest.insert("steer".into(), json!(true));
            }
            if let Some(key) = &item.key {
                e.rest.insert("key".into(), json!(key));
            }
        }
        self.open = None;
        self.step_begin(StepClass::Think, None);
    }

    /// The turn whose prompt never reached the agent is undone: its entries (none of them in the transcript file) and
    /// its open step go; the prompt is back in the queue.
    pub(super) fn undo_turn(&mut self) {
        let Some(at) = self.unsent_at.take() else {
            return;
        };
        self.entries.truncate(at);
        self.dirty.retain(|i| *i < at);
        self.tools.retain(|_, i| *i < at);
        if self.md.as_ref().is_some_and(|m| m.entry >= at) {
            self.md = None;
        }
        self.open = None;
        self.cur = None;
        self.stash = None;
    }

    /// Adds NOTE, on what was left out of a project's Claude settings, as a notice, unless the last such notice says
    /// the same (a resumed chat keeps its rows).  True when it was added.
    pub(super) fn say_left_out(&mut self, note: &str) -> bool {
        const HEAD: &str = "drgnx did not take these from this project's Claude settings";
        let last = self
            .entries
            .iter()
            .rev()
            .filter(|e| e.kind == EntryType::Notice)
            .filter_map(|e| e.rest.get("text").and_then(Value::as_str))
            .find(|t| t.starts_with(HEAD));
        if last == Some(note) {
            return false;
        }
        let mut rest = Map::new();
        rest.insert("text".into(), json!(note));
        self.push(EntryType::Notice, rest);
        true
    }

    pub(super) fn push(&mut self, kind: EntryType, rest: Map<String, Value>) -> usize {
        let user = kind == EntryType::User;
        self.entries.push(Entry { kind, rest });
        let i = self.entries.len() - 1;
        self.touch(i);
        if user {
            self.causes.user();
        } else {
            let running = self.core().status() == SessionStatus::Busy;
            self.causes.entry(i, running);
        }
        i
    }

    /// The message id of a chunk of KIND whose provider sent none: that of the entry it joins, else a key of the
    /// hub's own, so `agents/slice` can tell the message from the steps that name it.
    pub(super) fn own_mid(&mut self, kind: EntryType) -> String {
        if let Some((k, i)) = self.open
            && k == kind
            && let Some(m) = self.entries[i]
                .rest
                .get("messageId")
                .and_then(Value::as_str)
        {
            return m.to_owned();
        }
        self.minted += 1;
        format!("hub-{}", self.minted)
    }

    /// Text of KIND (a user, agent or thought message chunk): joined onto the entry still open.
    pub(super) fn text(&mut self, kind: EntryType, text: &str, message_id: Option<&str>) {
        if let Some((k, i)) = self.open
            && k == kind
        {
            let e = &mut self.entries[i];
            let old = e.rest.get("text").and_then(Value::as_str).unwrap_or("");
            let joined = format!("{old}{text}");
            e.rest
                .insert("length".into(), json!(joined.chars().count()));
            e.rest.insert("text".into(), json!(joined));
            self.touch(i);
            self.md_follow(kind, i);
            return;
        }
        let mut rest = Map::new();
        rest.insert("text".into(), json!(text));
        rest.insert("length".into(), json!(text.chars().count()));
        if let Some(m) = message_id {
            rest.insert("messageId".into(), json!(m));
        }
        let i = self.push(kind, rest);
        self.open = Some((kind, i));
        self.md_follow(kind, i);
    }

    /// Entry I, an agent message, has more text: only its last block is parsed again, and the blocks that changed wait
    /// for the next event.  The message before it is no longer followed.
    pub(super) fn md_follow(&mut self, kind: EntryType, i: usize) {
        if kind != EntryType::Agent {
            return;
        }
        if self.md.as_ref().is_none_or(|m| m.entry != i) {
            self.md = Some(MdMessage {
                entry: i,
                stream: super::super::markdown::Stream::default(),
                sent: false,
                patch: Default::default(),
            });
        }
        let text = self.entries[i]
            .rest
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or("");
        if let Some(m) = self.md.as_mut() {
            for b in m.stream.update(text) {
                m.patch.insert(b.block, b);
            }
        }
    }

    /// A v2 state update: the agent's background list (none: not reported) and what it is doing.  `requires_action`
    /// and `running` need nothing here: the permission request is the wait, and the prompt's answer ends the turn.
    pub(super) fn on_state(
        &mut self,
        state: hermod::RunState,
        background: Option<Vec<hermod::BackgroundRef>>,
    ) {
        self.seq += 1;
        let State {
            bg, known, causes, ..
        } = self;
        let before = bg.ended.back().map(|i| i.id.clone());
        bg.apply_snapshot(background, |r| known.item(r));
        if let Some(last) = bg.ended.back()
            && Some(&last.id) != before.as_ref()
        {
            causes.ended(last);
        }
        if state == hermod::RunState::Unknown {
            bg.mark_unknown();
        }
    }

    /// A child session's own state (the item that names it follows it).
    pub(super) fn on_child_state(&mut self, child: &str, state: &hermod::RunState) {
        self.seq += 1;
        self.known.child_state(child, state);
        self.refresh_background();
    }

    /// A `subagent_update`.
    pub(super) fn on_subagent(&mut self, update: &Value, now_ms: u64) {
        self.seq += 1;
        self.known.subagent(update, now_ms);
        self.refresh_background();
    }

    /// A display terminal's news.
    pub(super) fn on_terminal(&mut self, id: &str, update: hermod::TerminalEv, now_ms: u64) {
        self.seq += 1;
        self.known.terminals.update(id, update, now_ms);
        self.refresh_background();
    }

    /// The listed items, read again from what the hub knows now.
    pub(super) fn refresh_background(&mut self) {
        let State { bg, known, .. } = self;
        bg.refresh(|r| known.item(r));
    }

    /// A whole-message upsert: the entry of MESSAGE_ID has CONTENT now (`null`: none).  A message the hub has not seen
    /// is added; the echo of the turn's own prompt (v2 reports the user message back) is that turn's entry.
    pub(super) fn replace_message(
        &mut self,
        kind: hermod::MessageKind,
        message_id: &str,
        content: &Value,
    ) {
        self.seq += 1;
        let et = match kind {
            hermod::MessageKind::User => EntryType::User,
            hermod::MessageKind::Agent => EntryType::Agent,
            hermod::MessageKind::Thought => EntryType::Thought,
        };
        let text: String = content
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|b| b.get("text").and_then(Value::as_str))
            .collect();
        let known = self.entries.iter().rposition(|e| {
            e.kind == et && e.rest.get("messageId").and_then(Value::as_str) == Some(message_id)
        });
        let Some(i) = known else {
            // the prompt this hub sent is the last user entry, with nothing of the agent's after it, and has no id yet
            let own = (et == EntryType::User)
                .then(|| self.entries.iter().rposition(|e| e.kind == EntryType::User))
                .flatten()
                .filter(|&i| {
                    !self.entries[i].rest.contains_key("messageId")
                        && self.entries[i + 1..]
                            .iter()
                            .all(|e| !matches!(e.kind, EntryType::Agent | EntryType::Tool))
                });
            if let Some(i) = own {
                self.entries[i]
                    .rest
                    .insert("messageId".into(), json!(message_id));
                self.touch(i);
            } else {
                self.open = None;
                self.text(et, &text, Some(message_id));
            }
            return;
        };
        let e = &mut self.entries[i];
        e.rest.insert("length".into(), json!(text.chars().count()));
        e.rest.insert("text".into(), json!(text));
        self.touch(i);
        self.open = Some((et, i));
        // the Markdown of the replaced text is parsed anew
        self.md = None;
        self.md_follow(et, i);
    }

    /// The items to show: what the agent reports and the hub's own jobs OWN (none: neither has any).
    pub(super) fn background_view(
        &self,
        own: Vec<runstav::methods::agents::BackgroundItem>,
    ) -> Option<Vec<runstav::methods::agents::BackgroundItem>> {
        if self.bg.items.is_none() && own.is_empty() {
            return None;
        }
        let mut items = self.bg.items.clone().unwrap_or_default();
        items.extend(own);
        Some(items)
    }

    /// One `session/update` of the agent (its JSON), as entries, commands and usage.
    pub(super) fn apply(&mut self, u: &Value) {
        self.seq += 1;
        self.last_update = now();
        let kind = u.get("sessionUpdate").and_then(Value::as_str).unwrap_or("");
        let text_of = |u: &Value| {
            let c = u.get("content");
            match c.and_then(|c| c.get("text")).and_then(Value::as_str) {
                Some(t) => t.to_string(),
                None => c.map(Value::to_string).unwrap_or_default(),
            }
        };
        let own = match (u.get("messageId").and_then(Value::as_str), kind) {
            (None, "user_message_chunk") => Some(self.own_mid(EntryType::User)),
            (None, "agent_message_chunk") => Some(self.own_mid(EntryType::Agent)),
            (None, "agent_thought_chunk") => Some(self.own_mid(EntryType::Thought)),
            _ => None,
        };
        let mid = u
            .get("messageId")
            .and_then(Value::as_str)
            .or(own.as_deref());
        if mid.is_some() {
            self.last_mid = mid.map(str::to_string);
        }
        // a v2 tool call (hermod marks it): what the background list needs of it, kept beside the entries
        if matches!(kind, "tool_call" | "tool_call_update")
            && u.pointer("/_meta/_hermod~1status").is_some()
        {
            self.known.tool(u, now_ms());
            self.refresh_background();
        }
        match kind {
            "user_message_chunk" => self.text(EntryType::User, &text_of(u), mid),
            "agent_message_chunk" => {
                self.step_think(mid);
                self.text(EntryType::Agent, &text_of(u), mid);
            }
            "agent_thought_chunk" => {
                self.step_think(mid);
                self.text(EntryType::Thought, &text_of(u), mid);
            }
            "tool_call" | "tool_call_update" => {
                self.open = None;
                let id = u
                    .get("toolCallId")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let idx = match self.tools.get(&id) {
                    Some(i) => *i,
                    None => {
                        let mut rest = Map::new();
                        rest.insert("id".into(), json!(id));
                        let i = self.push(EntryType::Tool, rest);
                        self.tools.insert(id, i);
                        i
                    }
                };
                if let Some(cc) = u.pointer("/_meta/claudeCode") {
                    let m = self
                        .tool_meta
                        .entry(
                            u.get("toolCallId")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string(),
                        )
                        .or_default();
                    let s = |k: &str| cc.get(k).and_then(Value::as_str).map(str::to_string);
                    m.name = s("toolName").or(m.name.take());
                    m.parent = s("parentToolUseId").or(m.parent.take());
                }
                self.follow_tool = Some(idx);
                let e = &mut self.entries[idx];
                for k in [
                    "title",
                    "kind",
                    "status",
                    "content",
                    "locations",
                    "rawInput",
                    "rawOutput",
                ] {
                    if let Some(v) = u.get(k).filter(|v| !v.is_null()) {
                        if k == "content" && super::hub_call::keeps_change(&e.rest, u) {
                            continue;
                        }
                        let mut v = v.clone();
                        if k == "rawOutput" {
                            // as long as an editor may ask for it (`agents/tool-input`'s cap); more is cut, as its text
                            v = super::super::wire::capped_tool_input(&v).0;
                        }
                        if k == "content" {
                            let replaced = crate::work::edit_lines::diffs(e.rest.get("content"));
                            if !replaced.is_empty()
                                && replaced != crate::work::edit_lines::diffs(Some(&v))
                            {
                                let id = u.get("toolCallId").and_then(Value::as_str);
                                let m = self.tool_meta.entry(id.unwrap_or("").into()).or_default();
                                // a streamed input gives a few parts of one report; more is no report
                                if m.earlier.len() < 8 {
                                    m.earlier.push(replaced);
                                }
                            }
                            // a huge output keeps its head and tail and the whole size
                            match super::super::tool_output::fold(
                                &mut v,
                                super::super::tool_output::KEEP_HEAD,
                                super::super::tool_output::KEEP_TAIL,
                            ) {
                                Some(total) => {
                                    e.rest.insert("outputBytes".into(), json!(total));
                                }
                                None => {
                                    e.rest.remove("outputBytes");
                                }
                            }
                        }
                        e.rest.insert(k.into(), v);
                    }
                }
                // ACP leaves out the status of a new call that is pending (its default, and the typed update drops it
                // again): the entry always says it
                if kind == "tool_call" {
                    e.rest.entry("status").or_insert_with(|| json!("pending"));
                }
                // the agent's own `_meta`, beside the provider names the hub reads (Claude's, hermod's marks)
                if let Some(m) = u.get("_meta").and_then(Value::as_object) {
                    let own: Vec<(&String, &Value)> = m
                        .iter()
                        .filter(|(k, _)| k.as_str() != "claudeCode" && !k.starts_with("_hermod"))
                        .collect();
                    if !own.is_empty() {
                        let slot = e
                            .rest
                            .entry("meta".to_string())
                            .or_insert_with(|| json!({}));
                        if let Some(slot) = slot.as_object_mut() {
                            for (k, v) in own {
                                slot.insert(k.clone(), v.clone());
                            }
                        }
                    }
                }
                let call = u.get("toolCallId").and_then(Value::as_str).unwrap_or("");
                self.read_own_call(call, idx);
                self.touch(idx);
                let (title, tkind, status) = {
                    let r = &self.entries[idx].rest;
                    let s = |k: &str| r.get(k).and_then(Value::as_str).map(str::to_string);
                    (s("title"), s("kind"), s("status"))
                };
                let id = u.get("toolCallId").and_then(Value::as_str).unwrap_or("");
                // the live presence feed: a running call where it is now; one that ended gives way to its step's
                // close, or goes now when no step of its own is open to close (cut by the next call)
                {
                    use crate::work::presence::CallStatus;
                    let step_open = [self.cur.as_ref(), self.stash.as_ref()]
                        .into_iter()
                        .flatten()
                        .any(|c| c.tool_id.as_deref() == Some(id));
                    let out = match call_status(&self.entries[idx].rest) {
                        CallStatus::Failed => Some(LiveOut::Gone),
                        CallStatus::Completed => (!step_open).then_some(LiveOut::Gone),
                        status => self.tool_detail(id).map(|detail| LiveOut::At {
                            detail: Box::new(detail),
                            status,
                            diffs: self.tool_diffs(id),
                        }),
                    };
                    if let Some(out) = out {
                        self.live_out.push((id.to_string(), out));
                    }
                }
                if self.cur.as_ref().and_then(|c| c.tool_id.as_deref()) != Some(id)
                    && !matches!(status.as_deref(), Some("completed" | "failed"))
                {
                    self.step_begin(
                        StepClass::Tool,
                        Some((
                            title.as_deref().unwrap_or("tool"),
                            tkind.as_deref(),
                            Some(id),
                        )),
                    );
                    // the entry names its step (the step table's seq), so the panel shows the step's time and cost
                    if let Some(c) = &self.cur {
                        self.entries[idx].rest.insert("step".into(), json!(c.key));
                    }
                    // a call of a tool that records a conclusion: its step is that conclusion's
                    // (the tool the call resolves to: `work` with the op `decide` is `record_decision`)
                    let raw = self.entries[idx].rest.get("rawInput").cloned();
                    let name = self
                        .tool_meta
                        .get(id)
                        .and_then(|m| m.name.as_deref())
                        .and_then(|n| crate::work::conclusions::conclusion_tool(n, raw.as_ref()))
                        .or_else(|| {
                            title.as_deref().and_then(|t| {
                                crate::work::conclusions::conclusion_tool(t, raw.as_ref())
                            })
                        });
                    if let (Some(n), Some(c)) = (name, self.cur.as_mut()) {
                        c.mcp = true;
                        self.mcp_begun.push((c.key, n.to_owned()));
                    }
                    let key = cmd_key(title.as_deref(), self.entries[idx].rest.get("rawInput"));
                    if !self.advised.contains(&key) {
                        let n = self.cmd_counts.entry(key).or_insert(0);
                        *n += 1;
                        self.max_repeat = self.max_repeat.max(*n);
                    }
                }
                if matches!(status.as_deref(), Some("completed" | "failed")) {
                    if self.cur.as_ref().and_then(|c| c.tool_id.as_deref()) == Some(id) {
                        self.step_begin(StepClass::Think, None);
                    }
                    self.tool_ended = true;
                }
            }
            "plan" => {
                self.open = None;
                self.plan_now = u
                    .get("entries")
                    .and_then(Value::as_array)
                    .and_then(|a| {
                        a.iter()
                            .find(|e| e.get("status") == Some(&json!("in_progress")))
                    })
                    .and_then(|e| e.get("content"))
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let mut rest = Map::new();
                rest.insert(
                    "entries".into(),
                    u.get("entries").cloned().unwrap_or(json!([])),
                );
                let last = self.entries.iter().rposition(|e| e.kind == EntryType::Plan);
                match last {
                    Some(i) => {
                        self.entries[i].rest = rest;
                        self.touch(i);
                    }
                    None => {
                        self.push(EntryType::Plan, rest);
                    }
                }
            }
            "available_commands_update" => {
                self.commands = u
                    .get("availableCommands")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
            }
            "usage_update" => {
                self.usage = Some(Usage {
                    used: u.get("used").and_then(Value::as_f64),
                    size: u.get("size").and_then(Value::as_f64),
                    cost: u.get("cost").filter(|c| !c.is_null()).cloned(),
                });
            }
            "notice" => {
                self.open = None;
                let mut rest = Map::new();
                rest.insert("text".into(), json!(text_of(u)));
                self.push(EntryType::Notice, rest);
            }
            // the session's title and what else the agent says of it: a `null` takes the field away, an absent one
            // leaves it
            "session_info_update" => {
                for k in ["title", "updatedAt"] {
                    match u.get(k) {
                        Some(Value::Null) => {
                            self.info.remove(k);
                        }
                        Some(v) => {
                            self.info.insert(k.into(), v.clone());
                        }
                        None => {}
                    }
                }
                if let Some(m) = u.get("_meta").filter(|m| !m.is_null()) {
                    self.info.insert("_meta".into(), m.clone());
                }
            }
            // the connection keeps the mode and the options (`hermod::Conn::reported_mode`, `reported_setup`): one
            // owner, so nothing is kept here
            "current_mode_update" | "config_option_update" => {}
            _ => self.unrecognised("session/update", u),
        }
    }
}
