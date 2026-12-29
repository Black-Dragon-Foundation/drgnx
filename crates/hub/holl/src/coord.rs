//! The front writes work.db (docs/develop/coordination.md, "Who writes what"): the editor's five methods, each decoded
//! by the registry, written by norn's writer in one transaction and answered typed.
//!
//! - **Errors:** a file that is not ready is `internal` with its text (looked at once more first: the schema tick's
//!   open, now); a newer one is `schema`; a busy one `internal` "work.db is busy; retry" (a best-effort event
//!   answers `{}` instead); a writer's refusal `invalid-params` with its text.
//! - **`events`:** every committed write wakes [`broadcast_events`], which reads the new `event` rows on the reader's
//!   thread and sends `events` `{since, last, events}` to the subscribers: at most 200 rows a batch, every 0.25 s at
//!   most.  The 2 s schema tick wakes it too.
//! - **The tools' hub** ([`ToolHub`]): `sessions()` is the front's session table, read at once; `notify()` wakes the
//!   broadcast, the records' views and the delivery; `after_tool()` holds a session's tool answer until its writes are
//!   linked to its current ask ([`crate::work::asks`]).
//! - **One writer:** the hub. A `tx` row's actor comes from the connection ([`tx_meta`]); no param names a writer, and
//!   `messages/send` refuses `sender` from every caller.

use crate::dispatch::Caller;
use crate::front::Front;
use mimir::{BoxFuture, Fail};
use norn::read::decisions::{self as decision_log, Decision as Logged};
#[cfg(test)]
use norn::store::CoordDb;
use norn::store::CoordError;
use norn::write::{event, messages, review};
use runstav::methods::Params;
use runstav::methods::coord as api;
use runstav::registry::{self, Class};
use runstav::wire::{Error, ErrorCode};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
#[cfg(test)]
use urdr::graph::Class as TxClass;
use verk::{Hub, SessionRow};

// the writer (what a write wakes, its `tx` row, a writer's error as a method answers it) lives in `vitni`, so the
// jobs (`leidangr`) write through it too
pub use vitni::coord::*;

/// Seconds since the epoch, as `float-time` gives them.
fn now() -> f64 {
    crate::clock::wall_secs()
}

/// A wire number as the store's integer.
fn int(n: u64) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

fn decision(d: Logged) -> api::Decision {
    api::Decision {
        n: d.n,
        kind: d.kind,
        subject: d.subject,
        task: d.task,
        paths: d.paths,
        reason: d.reason,
        author: d.author,
        status: d.status,
        job: d.job,
        replaces: d.replaces,
        at: d.at,
        ver: d.ver,
    }
}

fn kind(k: api::EventKind) -> event::EventKind {
    event::EventKind::parse(k.as_str()).expect("the registry's event kinds are the writer's")
}

/// An event's `data`: a turn's `start`/`stop` says `turn: true` in it.
fn turn(data: Option<&serde_json::Map<String, Value>>) -> bool {
    data.and_then(|d| d.get("turn")) == Some(&Value::Bool(true))
}

/// CALLER's PARAMS when they are a method this module serves: the answer (a write committed, or why not).  Any other
/// method's params come back (boxed: `Params` is large).
pub async fn serve(
    w: &Writer,
    caller: &Caller,
    params: Params,
) -> Result<Result<Value, Error>, Box<Params>> {
    let now = now();
    let answer = match params {
        // a card's answer is the graph's (`crate::graph::serve`, which holds the mirrors' lane); no client reaches it here
        Params::MessagesSend(p) => {
            // the sender is the connection's, never a param: no caller names one
            if p.sender.is_some() {
                return Ok(Err(Error::new(
                    ErrorCode::InvalidParams,
                    "a message's sender is its connection's; no caller names one",
                )
                .with_path("sender")));
            }
            let s = messages::Send {
                job: p.job.map(|j| j.as_str().to_owned()),
                sender: None,
                recipient: p.recipient.as_str().to_owned(),
                text: p.text.as_str().to_owned(),
                seen: p.seen,
                answers: p.answers.map(int),
                question: p.question == Some(true),
            };
            w.write(caller, "messages/send", move |tx| {
                Ok(match messages::send(tx, s.clone(), now)? {
                    messages::SendResult::Ok { id, state } => api::SendResult {
                        ok: Some(true),
                        id: Some(id.max(0) as u64),
                        state: Some(state),
                        ..Default::default()
                    },
                    messages::SendResult::Held { version, seen } => api::SendResult {
                        held: Some(true),
                        version: Some(version),
                        changes: Some(
                            decision_log::decisions_since(tx.sql(), seen, None)?
                                .into_iter()
                                .map(decision)
                                .collect(),
                        ),
                        ..Default::default()
                    },
                })
            })
            .await
            .map(|r| json!(r))
        }
        Params::MessagesMark(p) => {
            let (id, state) = (int(p.id), p.state.as_str());
            w.write(caller, "messages/mark", move |tx| {
                messages::mark(tx, id, state, now)
            })
            .await
            .map(|changed| json!(api::Changed { changed }))
        }
        Params::EventsAdd(p) => {
            let best_effort = p.best_effort == Some(true);
            let data = p.data.map(|d| d.into_inner());
            let e = event::Event {
                at: now,
                agent: p.agent.map(|a| a.as_str().to_owned()),
                job: p.job.map(|j| j.as_str().to_owned()),
                task: p.task.map(|t| t.as_str().to_owned()),
                kind: kind(p.kind),
                summary: p.summary.map(|s| s.as_str().to_owned()).unwrap_or_default(),
                turn: turn(data.as_ref()),
                data: data.map(Value::Object),
            };
            match w
                .write(caller, "events/add", move |tx| event::event(tx, e.clone()))
                .await
            {
                Err(CoordError::Busy) if best_effort => Ok(json!({})),
                r => r.map(|id| {
                    json!(api::Added {
                        id: Some(id.max(0) as u64)
                    })
                }),
            }
        }
        Params::ReviewMark(p) => {
            let agent = p.agent.as_str().to_owned();
            let (path, hash) = (p.path.into_inner(), p.hash.into_inner());
            let state = p.state.as_str();
            let ev = p.event.map(|e| {
                let data = e.data.map(|d| d.into_inner());
                event::Event {
                    at: now,
                    agent: Some(agent.clone()),
                    job: e.job.map(|j| j.as_str().to_owned()),
                    task: None,
                    kind: kind(e.kind),
                    summary: e.summary.map(|s| s.as_str().to_owned()).unwrap_or_default(),
                    turn: turn(data.as_ref()),
                    data: data.map(Value::Object),
                }
            });
            w.write(caller, "review/mark", move |tx| {
                review::review_mark(tx, &agent, &path, state, &hash, now, ev.clone())
            })
            .await
            .map(|ok| json!(ok))
        }
        other => return Err(Box::new(other)),
    };
    Ok(answer.map_err(fail))
}

/// Send the `events` the writer added, whenever woken: from the newest row at start, at most [`EVENTS_BATCH`] rows
/// an event and one batch each [`PACE`].
pub async fn broadcast_events(front: Arc<Front>) {
    let signals = front.writer.signals.clone();
    let mut last = front.work_db.last_event_id().await.unwrap_or_else(|e| {
        tracing::warn!("cannot read work.db's newest event: {e}");
        0
    });
    // the retention keeps every event after what this feed has read
    front.work_db.set_fed(last);
    // the pace between batches: set by the batch size, not a wait for a state (the writer's signal wakes each round)
    let mut pace = stund::Schedule::every("the events feed's batch pace", PACE);
    loop {
        signals.events_wanted().await;
        loop {
            match front
                .work_db
                .events_since(Some(last), Some(EVENTS_BATCH))
                .await
            {
                Ok(page) if !page.events.is_empty() => {
                    let full = page.events.len() as u64 >= EVENTS_BATCH;
                    last = page.last;
                    front.work_db.set_fed(last);
                    front.broadcast("events", json!(page));
                    if !full {
                        break;
                    }
                    pace.next().await;
                }
                Ok(_) => break,
                Err(e) => {
                    tracing::warn!("cannot read work.db's new events: {e}");
                    break;
                }
            }
        }
        pace.next().await;
    }
}

/// The hub as the coordination tools see it (`verk::Hub`).
pub struct ToolHub {
    pub signals: Arc<Signals>,
    /// The editors the settings tools ask (unified-settings Task 32).
    pub editors: Arc<crate::settings::agents::Editors>,
    /// What the hub read of the settings files, for a `settings_get` with no editor.
    pub settings: Arc<crate::settings::Settings>,
    /// The front the job tools call (set once the front is in its `Arc`: [`ToolHub::bind`]).
    pub front: std::sync::OnceLock<std::sync::Weak<Front>>,
    /// The same front as the sessions hold it (einherjar's host), bound with it.
    pub cell: Arc<einherjar::host::HubCell>,
}

/// METHOD of SERVICE as an agent's session SID asks it: the hub runs none of it.
async fn of_service(
    front: &Front,
    service: runstav::service::Service,
    method: &str,
    params: Value,
    sid: Option<String>,
) -> Result<Value, Fail> {
    let caller = runstav::service::LinkCaller {
        class: Class::Agent,
        sid,
        job: None,
        conn_id: 0,
    };
    let asked = front.services.call(service, method, params, Some(caller));
    asked.await.map(|a| a.result).map_err(Fail::from)
}

/// The error of a call that reaches the hub before its front is bound.
fn starting() -> Fail {
    Fail::retry("the hub is starting: call again when it has started")
}

impl ToolHub {
    /// The front the job tools reach `exec/*` through, and the sessions their hub.
    pub fn bind(&self, front: &Arc<Front>) {
        annall::done(self.front.set(Arc::downgrade(front)), "coord");
        let host: Arc<dyn einherjar::host::Host> = front.clone();
        self.cell.bind(Arc::downgrade(&host));
    }

    /// The front, once bound and while it lives.
    pub fn front(&self) -> Option<Arc<Front>> {
        self.front.get().and_then(std::sync::Weak::upgrade)
    }

    /// The hub's session SID (a tool's caller), or why not.
    fn session(&self, sid: &str) -> Result<Arc<crate::agents::session::Session>, Fail> {
        let front = self.front().ok_or_else(starting)?;
        front
            .core
            .agents
            .find_process(sid)
            .map_err(|_| Fail::refused("only a chat drgnx runs edits your checkout"))
    }
}

impl Hub for ToolHub {
    /// The `before-tool` hooks of a call of the hub's own tool ([`crate::hook_points::at_hub_server`]). Before the
    /// front is bound no session socket serves, so nothing reaches this.
    fn before_tool<'a>(
        &'a self,
        sid: &'a str,
        server: &'static str,
        tool: &'a str,
        args: Value,
    ) -> BoxFuture<'a, Result<Value, Fail>> {
        let front = self.front();
        Box::pin(async move {
            match front {
                Some(f) => crate::hook_points::at_hub_server(&f, sid, server, tool, args)
                    .await
                    .map_err(Fail::from),
                None => Err(Fail::retry(
                    "drgnx refused the tool call: the hub is starting; call again when it has started",
                )),
            }
        })
    }

    /// The hub's own decoder for a runtime setting's value: an agent's `settings_change` is refused here, with the
    /// decoder's words and the place in the value, when it would not decode. A name that is not a runtime setting is
    /// the editor's to judge.
    fn check_value(&self, name: &str, value: &Value) -> Result<(), Fail> {
        if !crate::settings::RUNTIME.iter().any(|s| s.name == name) {
            return Ok(());
        }
        let mut values = crate::settings::RuntimeValues::default();
        crate::settings::overrides::from_json(name, value, &mut values).map_err(|r| {
            if r.path.is_empty() {
                Fail::args(r.message)
            } else {
                Fail::args(format!("{}: {}", r.path, r.message))
            }
        })
    }

    /// Which memories are about FILE is [`muninn::anchored`]'s rule; the records' folder is asked only when an anchor can
    /// mean the file. A line that SESSION was sent already is left out ([`hefill::seen::unshown`]), until its ledger is
    /// emptied.
    fn read_memories(&self, file: PathBuf, session: Option<String>) -> BoxFuture<'_, Vec<String>> {
        let front = self.front();
        Box::pin(async move {
            use stjorn::host::Host as _;
            let Some(front) = front else {
                return Vec::new();
            };
            let db = front.tools().db();
            let records = async {
                let live = stjorn::records::mirror::live(db).await.ok()?;
                stjorn::records::memories::memory_root(&live, None).ok()
            };
            let lines = muninn::anchored::of_read(db, file, records)
                .await
                .unwrap_or_else(|e| {
                    tracing::warn!("code: {e}");
                    Vec::new()
                });
            if lines.is_empty() {
                return lines;
            }
            let (Some(key), Some(ledger)) = (session, front.gate.runtime_db()) else {
                return lines;
            };
            let keep = front.settings.workbench_seen_max_calls();
            let all = lines.clone();
            ledger
                .write(move |c| hefill::seen::unshown(c, &key, all, keep))
                .await
                .unwrap_or_else(|e| {
                    tracing::warn!("code: the ledger did not record a memory line: {e}");
                    lines
                })
        })
    }

    /// The front's own session table, read at once; `None` only before the front is bound.
    fn sessions(&self) -> BoxFuture<'_, Option<Vec<SessionRow>>> {
        let front = self.front.get().and_then(std::sync::Weak::upgrade);
        Box::pin(async move { front.map(|f| f.core.agents.snapshots()) })
    }

    fn proposal(
        &self,
        id: String,
        accept: Option<bool>,
        session: Option<String>,
    ) -> BoxFuture<'_, Result<String, Fail>> {
        match self.signals.records_tool.get() {
            Some(f) => {
                let asked = f(id, accept, session);
                Box::pin(async move { asked.await.map_err(Fail::refused) })
            }
            None => Box::pin(async {
                Err(Fail::retry(
                    "the records are not open: call again when the hub has opened them",
                ))
            }),
        }
    }

    fn notify(&self) {
        // every tool write says so: the record views follow it too
        self.signals.records.notify_one();
        self.signals.map.notify_one();
        self.signals.events_soon();
        self.signals.notify_soon();
    }

    fn exec(
        &self,
        sid: &str,
        method: &'static str,
        params: Value,
    ) -> BoxFuture<'_, Result<Value, Fail>> {
        let sid = sid.to_string();
        Box::pin(async move {
            let front = self
                .front
                .get()
                .and_then(std::sync::Weak::upgrade)
                .ok_or_else(|| Fail::retry("jobs are not ready: the hub is starting"))?;
            // `agent_core::serve` checks no registry class: an outside actor reaches its listed methods only
            if crate::outside::is_ext(&sid) && !crate::outside::outside_methods().contains(&method)
            {
                return Err(Fail::refused(format!(
                    "{method} is not open to an outside agent"
                )));
            }
            let m = registry::find(method)
                .ok_or_else(|| Fail::failed(format!("no method {method}")))?;
            // a service's method: the service decodes the params and answers
            if let Some(service) = m.served_by {
                return of_service(&front, service, method, params, Some(sid)).await;
            }
            let (params, _) = (m.decode)(&params).map_err(Fail::from)?;
            let caller = Caller {
                class: Class::Agent,
                sid: Some(sid),
                job: None,
                conn_id: 0,
            };
            match crate::agent_core::serve(&front, &caller, params).await {
                Ok(answer) => answer.map_err(Fail::from),
                Err(_) => Err(Fail::failed(format!("{method} is not a job method"))),
            }
        })
    }

    /// The runners' resource graph now (`graph_read`'s `runners:` scope), as `runners/graph` answers it.
    fn runners_graph(&self, around: Option<String>) -> BoxFuture<'_, Result<Value, Fail>> {
        Box::pin(async move {
            let front = self
                .front
                .get()
                .and_then(std::sync::Weak::upgrade)
                .ok_or_else(starting)?;
            let p = runstav::methods::runners::GraphParams {
                at: None,
                around: around.and_then(|a| serde_json::from_value(Value::String(a)).ok()),
                depth: None,
            };
            let params = serde_json::to_value(p).map_err(|e| Fail::failed(e.to_string()))?;
            let service = runstav::service::Service::Runners;
            of_service(&front, service, "runners/graph", params, None).await
        })
    }

    /// The overlap forecast (`graph_read op=overlap`): `starf::work::overlap` between the sides A and B.
    fn overlap(
        &self,
        a: String,
        b: String,
        repo: Option<String>,
    ) -> BoxFuture<'_, Result<Value, Fail>> {
        Box::pin(async move {
            use starf::work::overlap;
            use stjorn::host::Host as _;
            let front = self.front().ok_or_else(starting)?;
            let repo = repo.map(std::path::PathBuf::from);
            let (a, b) = (
                overlap::side_of(&a, repo.as_deref()).map_err(Fail::from)?,
                overlap::side_of(&b, repo.as_deref()).map_err(Fail::from)?,
            );
            let shared = overlap::overlap(front.tools().db(), a, b)
                .await
                .map_err(Fail::from)?;
            let rows: Vec<Value> = shared.iter().map(overlap::Shared::to_json).collect();
            Ok(serde_json::json!({ "shared": rows }))
        })
    }

    /// A lane's resume brief (`lane_read`): `starf::work::brief`.
    fn lane_brief(&self, lane: String) -> BoxFuture<'_, Result<String, Fail>> {
        Box::pin(async move {
            use stjorn::host::Host as _;
            let front = self.front().ok_or_else(starting)?;
            starf::work::brief::lane_brief(front.tools().db(), &lane)
                .await
                .map_err(Fail::from)
        })
    }

    /// The memory layer's reads that need Hrafn (`crate::memory`).
    fn memory_op(
        &self,
        class: Class,
        op: &str,
        args: Value,
        home: Option<std::path::PathBuf>,
    ) -> BoxFuture<'_, Result<String, Fail>> {
        let op = op.to_owned();
        Box::pin(async move {
            let front = self.front().ok_or_else(starting)?;
            crate::memory::op(&front, class, &op, args, home)
                .await
                .map_err(Fail::from)
        })
    }

    /// The matrix for a bound outside agent (`crate::outside::who_for`: its binding read now, its caps applied), in the
    /// role the tool's guard read for this call.
    fn gate(
        &self,
        actor: &str,
        role: norn::matrix::Role,
        action: norn::matrix::Action,
        own_record: bool,
        change: norn::grants::Change,
    ) -> BoxFuture<'_, Result<(), Fail>> {
        let actor = actor.to_owned();
        Box::pin(async move {
            use crate::matrix_gate::{ActionCtx, Gate};
            let front = self.front().ok_or_else(starting)?;
            if !crate::outside::is_ext(&actor) {
                return Err(Fail::refused("the gate here is an outside agent's"));
            }
            let caller = Caller {
                class: Class::Agent,
                sid: Some(actor),
                job: None,
                conn_id: 0,
            };
            let (mut who, base) = crate::outside::who_for(&front, &caller)
                .await
                .map_err(Fail::from)?;
            // one role per call: the guard's, so the guard and the matrix never see two
            who.role = Some(role);
            let ctx = ActionCtx {
                own_record,
                change: Some(change),
                ..base
            };
            match front
                .core
                .matrix
                .decide(&front.settings, &front.writer, who, action, ctx)
                .await
            {
                Gate::Allow => Ok(()),
                Gate::Ask(card) => Err(Fail::needs_user(format!(
                    "the matrix asks the user first (card {card})"
                ))),
                Gate::Never(why) => Err(Fail::refused(why)),
            }
        })
    }

    fn manager(
        &self,
        sid: &str,
        op: &'static str,
        args: Value,
    ) -> BoxFuture<'_, Result<String, Fail>> {
        let sid = sid.to_string();
        Box::pin(async move {
            let front = self
                .front
                .get()
                .and_then(std::sync::Weak::upgrade)
                .ok_or_else(starting)?;
            crate::manager::tool(&front, &sid, op, args)
                .await
                .map_err(Fail::from)
        })
    }

    /// An outside manager's digest for its inbox (Task 32), made now: what changed since its last look.
    fn inbox_digest(&self, sid: &str) -> BoxFuture<'_, Option<String>> {
        let sid = sid.to_owned();
        Box::pin(async move {
            if !crate::outside::is_ext(&sid) {
                return None;
            }
            let front = self.front()?;
            crate::manager::outside_digest(&*front, &sid).await
        })
    }

    /// A debugger tool (D4): the hub's side checks the matrix's `debug.*` rows and acts.
    fn debug(
        &self,
        sid: &str,
        op: &'static str,
        args: Value,
    ) -> BoxFuture<'_, Result<String, Fail>> {
        let (front, sid) = (self.front(), sid.to_owned());
        Box::pin(async move {
            let f = front.ok_or_else(starting)?;
            crate::debug::agent::tool(&f, &sid, op, args)
                .await
                .map_err(Fail::from)
        })
    }

    /// A session's tool call ended: its graph writes link to its current ask before it answers (after a restart, to
    /// the ask its launch restores).
    fn after_tool(&self, sid: &str, _tool: &str) -> BoxFuture<'_, ()> {
        let front = self.front.get().and_then(std::sync::Weak::upgrade);
        let sid = sid.to_owned();
        Box::pin(async move {
            if let Some(f) = front {
                f.core.asks.handle().flush(Some(&sid)).await;
            }
        })
    }

    fn wait_refused(&self, sid: &str) {
        if let Some(front) = self.front.get().and_then(std::sync::Weak::upgrade)
            && let Ok(s) = front.core.agents.find_process(sid)
        {
            s.refuse_wait();
        }
    }

    /// A chat's `read_file`: its session's read through the pair door.
    fn pair_read(&self, sid: &str, path: String) -> BoxFuture<'_, Result<String, Fail>> {
        let found = self.session(sid);
        Box::pin(async move {
            stjorn::host::AgentSession::pair_read(&*found?.port(), path)
                .await
                .map_err(Fail::refused)
        })
    }

    /// A chat's `edit_file` or `write_file`: its session's write through the pair door.
    fn huddle_reply(
        &self,
        sid: &str,
        huddle: String,
        text: String,
        proposal: Option<String>,
    ) -> BoxFuture<'_, Result<String, Fail>> {
        let (front, sid) = (self.front(), sid.to_owned());
        Box::pin(async move {
            let f = front.ok_or_else(starting)?;
            f.core
                .huddles
                .reply(&f, &sid, &huddle, text, proposal)
                .await
                .map_err(Fail::from)
        })
    }

    /// A session's answer in a paragraph comment's thread: only the session it was steered to.
    fn comment_reply(
        &self,
        sid: &str,
        comment: String,
        text: String,
    ) -> BoxFuture<'_, Result<String, Fail>> {
        let (front, sid) = (self.front(), sid.to_owned());
        Box::pin(async move {
            let f = front.ok_or_else(starting)?;
            crate::work::comments::reply_from(&f, &sid, &comment, &text)
                .await
                .map_err(Fail::from)
        })
    }

    /// TASK's review package, built from the hub's runs (git reads the test edits, so the hub builds it, not the tool).
    fn review_package(&self, task: String) -> BoxFuture<'_, Result<Option<String>, Fail>> {
        let front = self.front();
        Box::pin(async move {
            let f = front.ok_or_else(starting)?;
            stjorn::records::process_gates::review_package(&f.writer.db, &task)
                .await
                .map_err(Fail::from)
        })
    }

    /// A session's role (its matrix column), as its `asession` row says now: the same record its socket's bind reads,
    /// so a call is judged alike before the launch has the session in the agents' table, while it resumes, and after.
    fn session_role<'a>(&'a self, sid: &'a str) -> BoxFuture<'a, Option<norn::matrix::Role>> {
        let front = self.front();
        Box::pin(async move { front?.mcp.recorded_who(sid).await?.role })
    }

    /// The `code` tool's question: the search tool of the op, run for the folder the caller works in. The tools are built
    /// at each call (the list is 14 small values), so no copy of the list can be old.
    fn code(
        &self,
        root: std::path::PathBuf,
        session: Option<String>,
        op: String,
        args: serde_json::Value,
    ) -> BoxFuture<'_, mimir::ToolResult> {
        let front = self.front();
        Box::pin(async move {
            let Some(f) = front else {
                return mimir::ToolResult::Err(mimir::Fail::retry(
                    "the hub is starting: call again when it has started",
                ));
            };
            // the index is the project's: a caller in a linked worktree asks the main worktree's root, as that worktree
            let home = root;
            let mut args = args;
            crate::workbench::tree::no_null_worktree(&mut args);
            let found = crate::search_mcp::code_root_found(home.clone()).await;
            let (root, worktree) = match &found {
                Ok(found) => found.clone(),
                Err(_) => (home.clone(), None),
            };
            // the questions take a `worktree`; the two that list the indexes do not, and give no handle. Why there is
            // no handle is said only where the answer would have had one: a `read`, or `handles: true`.
            let wants = op == "read" || args.get("handles").and_then(|h| h.as_bool()) == Some(true);
            let (mut handles, mut unknown) = (None, None);
            if !matches!(op.as_str(), "index" | "status") {
                if let (Some(w), Some(o)) = (&worktree, args.as_object_mut()) {
                    o.entry("worktree")
                        .or_insert_with(|| serde_json::Value::String(w.clone()));
                }
                // the handles of the answer are of the checkout that the question is about
                let asked = args
                    .get("worktree")
                    .and_then(|w| w.as_str())
                    .map_or_else(|| home.clone(), std::path::PathBuf::from);
                // git answered about the caller's folder and its worktree already
                let known = asked == home
                    || worktree.as_deref().map(std::path::Path::new) == Some(asked.as_path());
                let checkout = if known {
                    crate::workbench::tree::checkout_from(&asked, &found).await
                } else {
                    crate::workbench::tree::checkout_of(&asked).await
                };
                match checkout {
                    Ok(checkout) => {
                        if let Err(why) = crate::workbench::tree::code_args(
                            &f,
                            session.as_deref(),
                            &mut args,
                            &asked,
                            &checkout,
                        )
                        .await
                        {
                            return mimir::ToolResult::Err(mimir::Fail::refused(why));
                        }
                        handles = Some(checkout);
                    }
                    Err(no) => {
                        if let Err(why) = crate::workbench::tree::untag_code(
                            &f,
                            session.as_deref(),
                            &mut args,
                            &asked,
                        )
                        .await
                        {
                            return mimir::ToolResult::Err(mimir::Fail::refused(why));
                        }
                        unknown = Some(no.why);
                    }
                }
            }
            let ctx = crate::search_mcp::SearchCtx {
                root,
                home: Some(home),
                backend: std::sync::Arc::new(crate::search_mcp::Asking {
                    hub: crate::search_mcp::HubBackend(std::sync::Arc::downgrade(&f)),
                    at: handles.clone(),
                }),
                handles,
                session,
            };
            let tools = crate::search_mcp::code_tools();
            let answer = crate::search_mcp::code_op(&ctx, &tools, &op, args).await;
            match (answer, unknown) {
                (mimir::ToolResult::Ok { text, structured }, Some(why)) if wants => {
                    mimir::ToolResult::Ok {
                        text: format!("{}\n\nno handles: {why}", text.trim_end()),
                        structured,
                    }
                }
                (answer, _) => answer,
            }
        })
    }

    fn code_help(&self, op: &str) -> Option<serde_json::Value> {
        let tool = crate::search_mcp::CODE_OPS
            .iter()
            .find(|(o, _)| *o == op)?
            .1;
        let tools = crate::search_mcp::code_tools();
        let found = tools.iter().find(|t| t.name() == tool)?;
        Some(found.input_schema())
    }

    /// The workbench tools `change` and `tx`: the overlay of the caller's session in the folder it works in.
    fn workbench(
        &self,
        root: std::path::PathBuf,
        session: Option<String>,
        tool: String,
        op: String,
        args: serde_json::Value,
    ) -> BoxFuture<'_, mimir::ToolResult> {
        let front = self.front();
        Box::pin(async move {
            let Some(f) = front else {
                return mimir::ToolResult::Err(mimir::Fail::retry(
                    "the hub is starting: call again when it has started",
                ));
            };
            let done =
                crate::workbench::tree::agent_call(&f, root, session, &tool, &op, args).await;
            match done.refused {
                true => mimir::ToolResult::Err(mimir::Fail::refused(done.text)),
                false => mimir::ToolResult::Ok {
                    text: done.text,
                    structured: None,
                },
            }
        })
    }

    fn loop_records_need_manager(&self) -> bool {
        self.settings.loop_records_need_manager()
    }

    fn escalated(&self, sid: &str) {
        if let Some(f) = self.front() {
            f.core.huddles.escalated(&f.host(), sid);
        }
    }

    fn pair_write(
        &self,
        sid: &str,
        w: verk::pair::PairWrite,
    ) -> BoxFuture<'_, Result<String, Fail>> {
        let found = self.session(sid);
        Box::pin(async move {
            stjorn::host::AgentSession::pair_write(&*found?.port(), w)
                .await
                .map_err(Fail::refused)
        })
    }

    fn propose(
        &self,
        event: runstav::methods::settings::Proposed,
        wait: Duration,
    ) -> BoxFuture<'_, runstav::methods::settings::EditorAnswer> {
        Box::pin(self.editors.propose(event, wait))
    }

    /// An agent's UI call: the hub's side checks the matrix's `ui.*` rows and routes it to the session's editor.
    fn ui_call(
        &self,
        sid: &str,
        command: String,
        args: Value,
        wait: Duration,
    ) -> BoxFuture<'_, Result<Value, Fail>> {
        let (front, sid) = (self.front(), sid.to_owned());
        Box::pin(async move {
            let f = front.ok_or_else(starting)?;
            crate::ui_agent::call(&f, &sid, command, args, wait)
                .await
                .map_err(Fail::from)
        })
    }

    fn explain(
        &self,
        scope: runstav::methods::settings::SettingScope,
        names: Option<Vec<String>>,
        root: Option<String>,
    ) -> BoxFuture<'_, Option<Vec<Value>>> {
        Box::pin(
            self.editors
                .explain(scope, names, root, verk::settings::EXPLAIN_WAIT),
        )
    }

    fn extension_fact(&self, id: &str) -> BoxFuture<'_, Option<verk::extensions::ExtensionFact>> {
        let front = self.front.get().and_then(std::sync::Weak::upgrade);
        let id = id.to_string();
        Box::pin(async move { front?.extensions.fact(&id).await })
    }

    /// A tool's card goes to the editors as every card does (`card`).
    fn card_event(&self, event: Value) {
        self.editors.broadcast("card", event);
    }

    /// The runtime settings in effect globally (the project overrides are the editor's, keyed by its names).
    fn known_settings(&self, names: Option<&[String]>) -> Vec<Value> {
        crate::settings::RUNTIME_NAMES
            .iter()
            .filter(|n| names.is_none_or(|l| l.iter().any(|x| x.as_str() == **n)))
            .filter_map(|n| {
                let (value, _) = self.settings.effective(n, None)?;
                Some(json!({"name": n, "value": value, "source": "hub"}))
            })
            .collect()
    }

    fn integration_branches(
        &self,
        folder: std::path::PathBuf,
    ) -> BoxFuture<'_, Result<Vec<String>, Fail>> {
        Box::pin(async move {
            self.settings
                .integration_branches_in(&folder)
                .await
                .map_err(Fail::from)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use runstav::registry::find;

    fn caller() -> Caller {
        Caller {
            class: Class::User,
            sid: None,
            job: None,
            conn_id: 1,
        }
    }

    fn params(method: &str, v: Value) -> Params {
        (find(method).unwrap().decode)(&v).unwrap().0
    }

    /// A writer on DIR's work.db (opened on a blocking thread).
    async fn writer(dir: &std::path::Path) -> Writer {
        let file = dir.join("work.db");
        Writer {
            db: crate::clock::blocking(move |b| CoordDb::spawn(b, file))
                .await
                .unwrap(),
            signals: Arc::new(Signals::default()),
        }
    }

    async fn call(w: &Writer, method: &str, v: Value) -> Result<Value, Error> {
        match serve(w, &caller(), params(method, v)).await {
            Ok(answer) => answer,
            Err(_) => panic!("{method} is not the writer's"),
        }
    }

    #[test]
    fn tx_meta_per_caller_kind() {
        let user = tx_meta(&caller(), "cards/settle");
        assert_eq!(
            (user.actor.as_str(), user.class, user.tool.as_str()),
            ("user", TxClass::User, "proto:cards/settle")
        );
        // the hub's own housekeeping writes are the hub's, and so is a service connection's write
        let seam = tx_meta(&caller(), "coord/agent-register");
        assert_eq!(
            (seam.actor.as_str(), seam.class, seam.tool.as_str()),
            ("hub", TxClass::System, "proto:coord/agent-register")
        );
        let service = tx_meta(
            &Caller {
                class: Class::Service,
                ..caller()
            },
            "messages/send",
        );
        assert_eq!(
            (service.actor.as_str(), service.class),
            ("hub", TxClass::System)
        );
        // an agent socket's session writes as itself, with its job
        let agent = tx_meta(
            &Caller {
                class: Class::Agent,
                sid: Some("s-1".into()),
                job: Some("j".into()),
                conn_id: 2,
            },
            "events/add",
        );
        assert_eq!(
            (
                agent.actor.as_str(),
                agent.class,
                agent.session.as_deref(),
                agent.job.as_deref()
            ),
            ("agent:s-1", TxClass::Agent, Some("s-1"), Some("j"))
        );
        // an outside agent writes as its own id, class `ext`
        let ext = tx_meta(
            &Caller {
                class: Class::Agent,
                sid: Some("ext:claude:42-abcdef".into()),
                job: None,
                conn_id: 0,
            },
            "plans/write",
        );
        assert_eq!(
            (ext.actor.as_str(), ext.class, ext.session.as_deref()),
            (
                "ext:claude:42-abcdef",
                TxClass::Ext,
                Some("ext:claude:42-abcdef")
            )
        );
    }

    #[test]
    fn a_file_of_another_schema_is_refused_and_no_write_goes_through() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let dir = tempfile::tempdir().unwrap();
                // a file of another schema is there when the hub starts: work.db is a source store, so the schema manager
                // refuses it (a rebuild would empty it) and the first write says how to go on
                let file = dir.path().join("work.db");
                norn::schema::make_file(b, &file).unwrap();
                urdr::open_fixture(&file)
                    .unwrap()
                    .execute("update meta set value = '5' where key = 'schema'", [])
                    .unwrap();
                let w = writer(dir.path()).await;
                assert_eq!(w.signals.writes(), 0);
                // another method's params come back
                assert!(
                    serve(&w, &caller(), params("job/status", json!({})))
                        .await
                        .is_err()
                );
                let refused = call(
                    &w,
                    "messages/send",
                    json!({"recipient": "a1", "text": "hi"}),
                )
                .await
                .unwrap_err();
                assert!(refused.message.contains("drgnx store apply"), "{refused:?}");
                assert_eq!(w.signals.writes(), 0);
            })
        })
        .unwrap();
    }

    #[test]
    fn writes_are_typed_and_counted() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let dir = tempfile::tempdir().unwrap();
                norn::schema::make_file(b, &dir.path().join("work.db")).unwrap();
                let w = writer(dir.path()).await;
                let e = call(
                    &w,
                    "messages/send",
                    json!({"recipient": "a1", "text": "hi", "sender": "a2"}),
                )
                .await
                .unwrap_err();
                assert_eq!(
                    (e.code, e.path.as_deref()),
                    (ErrorCode::InvalidParams, Some("sender"))
                );
                let sent = call(
                    &w,
                    "messages/send",
                    json!({"recipient": "a1", "text": "hi"}),
                )
                .await
                .unwrap();
                assert_eq!(
                    (sent["ok"].clone(), sent["state"].clone()),
                    (json!(true), json!("queued"))
                );
                // every answer fits its method's result
                let added = call(&w, "events/add", json!({"kind": "comment", "summary": "s"}))
                    .await
                    .unwrap();
                for (method, v) in [("messages/send", sent), ("events/add", added)] {
                    assert_eq!(
                        (find(method).unwrap().check_result)(&v).unwrap(),
                        v,
                        "{method}"
                    );
                }
                assert_eq!(w.signals.writes(), 2);
                // the refused send wrote nothing
                let n: i64 = urdr::open_readonly(&dir.path().join("work.db"))
                    .unwrap()
                    .query_row("select count(*) from message", [], |r| r.get(0))
                    .unwrap();
                assert_eq!(n, 1);
            })
        })
        .unwrap();
    }

    /// Catches: the queue's tool judging a merge by the shipped branches, because its hub never asks the settings. (These
    /// settings have no table of projects, so they cannot answer.)
    #[test]
    fn the_tools_ask_the_settings_for_a_projects_branches() {
        saman::block_on_current(async move {
            let hub = ToolHub {
                signals: Arc::new(Signals::default()),
                editors: Arc::new(Default::default()),
                settings: Arc::new(crate::settings::Settings::new()),
                front: Default::default(),
                cell: Default::default(),
            };
            let e = hub.integration_branches("/w/p".into()).await.unwrap_err();
            assert!(e.message.contains("work.integration-branches"), "{e}");
        })
    }

    #[test]
    fn a_tool_write_reaches_the_view() {
        saman::block_on_current(async move {
            let signals = Arc::new(Signals::default());
            let hub = ToolHub {
                signals: signals.clone(),
                editors: Arc::new(Default::default()),
                settings: Arc::new(crate::settings::Settings::new()),
                front: Default::default(),
                cell: Default::default(),
            };
            // the tools call `notify` after each write: the records' follower wakes
            hub.notify();
            stund::real::timeout(Duration::from_millis(500), signals.records.notified())
                .await
                .expect("the follower was not woken");
        })
    }

    #[test]
    fn sender_is_refused_for_every_class() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let dir = tempfile::tempdir().unwrap();
                norn::schema::make_file(b, &dir.path().join("work.db")).unwrap();
                let w = writer(dir.path()).await;
                for c in [
                    caller(),
                    Caller {
                        class: Class::Service,
                        ..caller()
                    },
                    Caller {
                        class: Class::Agent,
                        sid: Some("s-1".into()),
                        ..caller()
                    },
                ] {
                    let p = params(
                        "messages/send",
                        json!({"recipient": "a1", "text": "hi", "sender": "a2"}),
                    );
                    let e = match serve(&w, &c, p).await {
                        Ok(answer) => answer.unwrap_err(),
                        Err(_) => panic!("messages/send is not the writer's"),
                    };
                    assert_eq!(
                        (e.code, e.path.as_deref()),
                        (ErrorCode::InvalidParams, Some("sender")),
                        "{:?}",
                        c.class
                    );
                }
                assert_eq!(w.signals.writes(), 0, "a refused send writes nothing");
            })
        })
        .unwrap();
    }

    #[test]
    fn tool_hub_sessions_are_the_fronts() {
        saman::entry(|b2| {
            saman::block_on_current(async move {
                use std::os::unix::fs::PermissionsExt;
                let dir = tempfile::tempdir().unwrap();
                let db = dir.path().join("work.db");
                norn::schema::make_file(b2, &db).unwrap();
                let (config, work) = (dir.path().join("config"), dir.path().join("work"));
                eitri::fs::create_dir_all_async(&config).await.unwrap();
                eitri::fs::create_dir_all_async(&work).await.unwrap();
                let mock = skuld::workspace_bin_built(b2, "domr", "ratatoskr-mock", None);
                let file = config.join("settings.toml");
                eitri::fs::write_async(
            &file,
            format!(
                "agents.profiles.mock-claude.command = [{mock:?}, \"acp\", \"--as\", \"claude\"]\n"
            ),
        ).await
        .unwrap();
                eitri::fs::set_permissions_async(&file, std::fs::Permissions::from_mode(0o600))
                    .await
                    .unwrap();
                let at = dir.path().to_path_buf();
                let db2 = db.clone();
                let (coord, opened) = crate::clock::blocking(move |b| {
                    (CoordDb::spawn(b, db2), crate::runtime_db::open(b, &at))
                })
                .await
                .unwrap();
                let front = Arc::new(Front::new(
                    runstav::proof::Cap::generate().unwrap(),
                    dir.path().join("hub-x.sock"),
                    crate::store::WorkDb::spawn(db.clone()).unwrap(),
                    coord,
                ));
                front.start_owners();
                let (_store, runtime) = opened.unwrap();
                front.settings.open(config, runtime);
                let hub: Arc<ToolHub> = front.tool_hub.clone();
                assert!(hub.sessions().await.is_none(), "no front bound yet");
                hub.bind(&front);
                assert_eq!(hub.sessions().await.map(|s| s.len()), Some(0));
                let user = caller();
                let start = params(
                    "agents/start",
                    json!({"profile": "mock-claude", "cwd": work.display().to_string()}),
                );
                let id = match crate::agent_core::serve(&front, &user, start).await {
                    Ok(Ok(v)) => v["id"].as_str().unwrap().to_owned(),
                    Ok(Err(e)) => panic!("agents/start: {}", e.message),
                    Err(_) => panic!("agents/start is not the agent core's"),
                };
                // listed at once, from the front's own table: no request, no deadline
                let rows = hub.sessions().await.expect("the front is bound");
                assert!(
                    rows.iter().any(|r| r.id == id),
                    "{id} not in {:?}",
                    rows.iter().map(|r| &r.id).collect::<Vec<_>>()
                );
                let kill = params("agents/kill", json!({"id": id}));
                annall::done(
                    crate::agent_core::serve(&front, &user, kill).await,
                    "crate::agent_core::serve",
                );
                front.end_now().await;
            })
        })
        .unwrap();
    }
}
