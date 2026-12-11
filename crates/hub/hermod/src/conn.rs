//! A connection to one ACP agent process: spawn, a writer task, a reader task and a watchdog.

use crate::incoming::{Incoming, Responder};
use crate::schema::v1 as acp;
use crate::stamp;
use crate::types::{
    AgentInfo, ClientCaps, ConnOpts, ContentBlock, Dir, Error, Event, ForkInto, LineTap, McpServer,
    PromptOutcome, Proto, SessionId, StyleFallback, StyleRoute,
};
use crate::v2;
use bytes::BytesMut;
use runstav::jsonrpc::{self, Id, Message};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc::{self, UnboundedSender, WeakUnboundedSender};
use tokio::sync::{oneshot, watch};
use tokio_util::codec::Decoder;

/// How long the watchdog lets the reader drain after the child exits (a grandchild may hold the pipe open).
const DRAIN: Duration = Duration::from_secs(2);
const EVENT_QUEUE: usize = 1024;

type Answer = Result<Value, Error>;

pub(crate) struct Shared {
    pending: Mutex<HashMap<Id, oneshot::Sender<Answer>>>,
    pub(crate) closed: watch::Sender<bool>,
    next: AtomicI64,
    cwds: Mutex<HashMap<String, PathBuf>>,
    /// The mode each session is in, as the answer that opened it reported it (`modes.currentModeId`).
    modes: Mutex<HashMap<String, String>>,
    /// The model each session uses: the one the answer that opened it reported (`models.currentModelId`), then each
    /// `session/set_model` the agent accepted.
    models: Mutex<HashMap<String, String>>,
    /// What each session's opening answer listed beside the current mode and model (`modes.availableModes`,
    /// `models.availableModels`) and its session options (`configOptions`, as the agent last sent them: the answer,
    /// a `config_option_update`, the answer to a change).  The current mode and model are `modes` and `models`'.
    setup: Mutex<HashMap<String, serde_json::Map<String, Value>>>,
    /// 1 or 2: what `initialize` settled.
    proto: AtomicU8,
    /// The id of the config option that holds each session's mode (v2 has no `modes`).
    mode_opts: Mutex<HashMap<String, String>>,
    /// The v2 translation's state (unused on v1).
    v2: Mutex<v2::V2>,
    /// The standing instruction text of this connection's sessions ([`Conn::set_style`]).
    style: Mutex<Style>,
}

/// The standing instruction text of a connection and what decides how it reaches the agent.
#[derive(Default)]
struct Style {
    text: Option<String>,
    fallback: Option<StyleFallback>,
    /// `initialize` said the agent takes `systemPrompt` on the requests that open a session.
    supported: bool,
    /// The sessions whose first prompt still carries the text ([`StyleRoute::FirstPrompt`]).
    first: HashSet<String>,
}

impl Style {
    /// The route the text takes now: none without a text (or, with no `systemPrompt` support, without a fallback).
    fn route(&self) -> Option<StyleRoute> {
        self.text.as_ref()?;
        if self.supported {
            return Some(StyleRoute::SystemPrompt);
        }
        self.fallback.map(|f| match f {
            StyleFallback::Meta => StyleRoute::Meta,
            StyleFallback::FirstPrompt => StyleRoute::FirstPrompt,
        })
    }
}

impl Shared {
    fn lock_v2(&self) -> std::sync::MutexGuard<'_, v2::V2> {
        saman::lock(&self.v2)
    }

    fn lock_pending(&self) -> std::sync::MutexGuard<'_, HashMap<Id, oneshot::Sender<Answer>>> {
        saman::lock(&self.pending)
    }

    /// What the `session/update` PARAMS says that this connection keeps: the session's current mode
    /// (`current_mode_update`) and its session options (`config_option_update`).  The update goes on to the owner too.
    fn note_update(&self, params: &Value) {
        let (Some(sid), Some(u)) = (
            params.get("sessionId").and_then(Value::as_str),
            params.get("update"),
        ) else {
            return;
        };
        match u.get("sessionUpdate").and_then(Value::as_str) {
            Some("current_mode_update") => {
                if let Some(m) = u.get("currentModeId").and_then(Value::as_str) {
                    saman::lock(&self.modes).insert(sid.to_string(), m.to_string());
                }
            }
            Some("config_option_update") => {
                if let Some(o) = u.get("configOptions") {
                    self.set_options(sid, o.clone());
                }
            }
            _ => {}
        }
    }

    /// SID's session options are OPTIONS now.
    fn set_options(&self, sid: &str, options: Value) {
        saman::lock(&self.setup)
            .entry(sid.to_string())
            .or_default()
            .insert("configOptions".into(), options);
    }
}

/// Removes a call's pending entry when the call ends or its future is dropped.
struct Forget<'a>(&'a Shared, Id);

impl Drop for Forget<'_> {
    fn drop(&mut self) {
        self.0.lock_pending().remove(&self.1);
    }
}

#[derive(Clone)]
pub struct Conn {
    tx: UnboundedSender<String>,
    shared: Arc<Shared>,
    opts: ConnOpts,
    pid: i32,
    stderr: draugr::StderrTail,
}

impl Conn {
    /// Start the agent.  Dropping every clone of the `Conn` closes the child's stdin; the watchdog reports the exit
    /// whenever it comes.  The receiver must be drained: the reader waits when its queue (1024 events) is full.
    ///
    /// The child is forked from draugr's pinned thread (`draugr::spawn_pinned`): an agent runs in a sandbox, whose
    /// `--die-with-parent` (and the helper's `PR_SET_PDEATHSIG`) fires when the forking thread exits, and a runtime's
    /// pool threads come and go.
    pub async fn spawn(
        spec: draugr::Spec,
        opts: ConnOpts,
    ) -> Result<(Conn, mpsc::Receiver<Event>), Error> {
        let program = spec.program.to_string_lossy().into_owned();
        let mut child = draugr::spawn_pinned(spec)
            .await
            .map_err(|e| Error::Spawn(program, e))?;
        let (Some(mut stdin), Some(stdout)) = (child.take_stdin(), child.take_stdout()) else {
            return Err(Error::Closed);
        };
        let pid = child.id();
        let stderr = child.stderr();
        let shared = Arc::new(Shared {
            pending: Mutex::new(HashMap::new()),
            closed: watch::channel(false).0,
            next: AtomicI64::new(1),
            cwds: Mutex::new(HashMap::new()),
            modes: Mutex::new(HashMap::new()),
            models: Mutex::new(HashMap::new()),
            setup: Mutex::new(HashMap::new()),
            proto: AtomicU8::new(1),
            mode_opts: Mutex::new(HashMap::new()),
            v2: Mutex::new(v2::V2::default()),
            style: Mutex::new(Style::default()),
        });
        let (tx, mut wrx) = mpsc::unbounded_channel::<String>();
        let (etx, erx) = mpsc::channel(EVENT_QUEUE);

        let wtap = opts.tap.clone();
        saman::spawn("hermod-writer", async move {
            while let Some(mut line) = wrx.recv().await {
                if let Some(t) = &wtap {
                    tap_line(t, Dir::In, &line, stund::real::instant()).await;
                }
                line.push('\n');
                if stdin.write_all(line.as_bytes()).await.is_err() || stdin.flush().await.is_err() {
                    break;
                }
            }
        })
        .detach("the writer ends with its queue, or when the agent's stdin closes");

        let reader = saman::spawn(
            "hermod-reader",
            read_loop(
                stdout,
                shared.clone(),
                tx.downgrade(),
                etx.clone(),
                opts.tap.clone(),
            ),
        );

        let sh = shared.clone();
        let (tail_max, xtap) = (opts.stderr_tail, opts.tap.clone());
        saman::spawn("hermod-watchdog", async move {
            let status = child.wait().await.ok().flatten();
            let mut reader = reader;
            match stund::real::timeout(DRAIN, &mut reader).await {
                Ok(_) => {}
                // we stopped waiting for the reader to drain: it is dropped
                Err(_) => drop(reader),
            }
            sh.closed.send_replace(true);
            // a turn waiting for an `idle` that will not come ends with the child
            sh.lock_v2().close_all();
            let waiting: Vec<_> = sh.lock_pending().drain().collect();
            for (_, w) in waiting {
                saman::delivered(w.send(Err(Error::Closed)), "w receiver");
            }
            let (code, signal) = status.map_or((None, None), |s| {
                use std::os::unix::process::ExitStatusExt;
                (s.code(), s.signal())
            });
            let tail = child.stderr_tail();
            let skip = tail.chars().count().saturating_sub(tail_max);
            let stderr: String = tail.chars().skip(skip).collect();
            if let Some(t) = &xtap {
                tap_exit(t, code, signal, &stderr).await;
            }
            saman::delivered(
                etx.send(Event::Exit {
                    code,
                    signal,
                    stderr,
                })
                .await,
                "etx receiver",
            );
        })
        .detach("the watchdog ends with the child");

        Ok((
            Conn {
                tx,
                shared,
                opts,
                pid,
                stderr,
            },
            erx,
        ))
    }

    /// The child's pid (also its process group).
    pub fn pid(&self) -> i32 {
        self.pid
    }

    /// The child's stderr tail as it is now (a sandbox's own complaint, before the agent ever speaks), as a handle
    /// that can be read from another thread.
    pub fn stderr(&self) -> draugr::StderrTail {
        self.stderr.clone()
    }

    async fn call(&self, method: &str, params: Value, deadline: Option<Duration>) -> Answer {
        self.send_call(method, params)?
            .answer(method, deadline)
            .await
    }

    /// The request's line, on its way to the agent when this returns (ahead of any line sent after), and its answer
    /// to wait for.
    fn send_call(&self, method: &str, params: Value) -> Result<Sent<'_>, Error> {
        self.send_call_as(method, params, None)
    }

    /// As [`Conn::send_call`]; TURN names the session of a v2 prompt, whose wait for the turn's end is registered
    /// before the line goes (the agent's `idle` may come before its answer).
    fn send_call_as(
        &self,
        method: &str,
        params: Value,
        turn: Option<&str>,
    ) -> Result<Sent<'_>, Error> {
        if *self.shared.closed.borrow() {
            return Err(Error::Closed);
        }
        let id = Id::Num(self.shared.next.fetch_add(1, Ordering::Relaxed));
        let (otx, orx) = oneshot::channel();
        self.shared.lock_pending().insert(id.clone(), otx);
        let forget = Forget(&self.shared, id.clone());
        // the watchdog may have drained the table just before our insert
        if *self.shared.closed.borrow() {
            return Err(Error::Closed);
        }
        let turn = turn.map(|sid| {
            let (token, rx) = self.shared.lock_v2().register(sid, id.clone());
            (sid.to_string(), token, rx)
        });
        let line = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        if self.tx.send(line.to_string()).is_err() {
            if let Some((sid, token, _)) = &turn {
                self.shared.lock_v2().forget(sid, *token);
            }
            return Err(Error::Closed);
        }
        Ok(Sent {
            answer: orx,
            _forget: forget,
            turn,
        })
    }
}

/// A v2 prompt's wait for its turn's end: the session, the token and the receiver of the outcome.
type Turn = (String, u64, oneshot::Receiver<Result<PromptOutcome, Error>>);

/// A request whose line has gone to the agent; its answer is still to come.
struct Sent<'a> {
    answer: oneshot::Receiver<Answer>,
    _forget: Forget<'a>,
    /// A v2 prompt's session, its token and the receiver of its turn's end.
    turn: Option<Turn>,
}

impl Sent<'_> {
    async fn answer(self, method: &str, deadline: Option<Duration>) -> Answer {
        let wait = async { self.answer.await.unwrap_or(Err(Error::Closed)) };
        match deadline {
            Some(d) => match stund::real::timeout(d, wait).await {
                Ok(answer) => answer,
                // the typed end of a wait: we stopped waiting for this method's answer
                Err(stund::Elapsed) => Err(Error::Deadline(method.to_string())),
            },
            None => wait.await,
        }
    }
}

impl Conn {
    async fn typed<T: DeserializeOwned>(&self, method: &str, params: Value) -> Result<T, Error> {
        let v = self.call(method, params, Some(self.opts.deadline)).await?;
        decode(v)
    }

    /// `initialize`.  With `ConnOpts::v2` the request asks for ACP v2 (`info`, `capabilities`, the panel's `_meta`); an
    /// agent that answers 1 gets the v1 path on this connection, silently.
    pub async fn initialize(&self, mut caps: ClientCaps) -> Result<AgentInfo, Error> {
        caps.terminal = false;
        if !self.opts.v2 {
            return self
                .initialize_v1(caps, json!(crate::schema::ProtocolVersion::V1))
                .await;
        }
        let mut capabilities = json!({});
        if let Some(m) = serde_json::to_value(&caps)
            .ok()
            .and_then(|c| c.get("_meta").cloned())
            .filter(|m| !m.is_null())
        {
            capabilities["_meta"] = m;
        }
        if self.opts.gateway_auth {
            capabilities["auth"] = json!({"_meta": {"gateway": true}});
        }
        let params = json!({
            "protocolVersion": 2,
            "info": {"name": "hermod", "version": env!("CARGO_PKG_VERSION")},
            "capabilities": capabilities,
        });
        let v: Value = match self.typed("initialize", params).await {
            Ok(v) => v,
            // an agent that refuses the v2 ask with an error is still there: asked again as v1, once, on this connection
            Err(Error::Rpc { message, .. }) => {
                let mut info = self
                    .initialize_v1(caps, json!(crate::schema::ProtocolVersion::V1))
                    .await?;
                info.v2_fallback = Some(message);
                return Ok(info);
            }
            Err(e) => return Err(e),
        };
        if v.get("protocolVersion").and_then(Value::as_u64) != Some(2) {
            // a v1 agent read a v2 request without the v1 fields: what it answered is a v1 answer
            self.note_style_support(
                v.pointer("/agentCapabilities/sessionCapabilities/systemPrompt"),
            );
            return self.settle_v1(decode(v)?);
        }
        self.shared.proto.store(2, Ordering::SeqCst);
        let caps = v.get("capabilities").cloned().unwrap_or(Value::Null);
        self.note_style_support(
            caps.pointer("/session/systemPrompt")
                .or_else(|| caps.pointer("/sessionCapabilities/systemPrompt")),
        );
        let info = v.get("info");
        let text = |k: &str| {
            info.and_then(|i| i.get(k))
                .and_then(Value::as_str)
                .map(String::from)
        };
        Ok(AgentInfo {
            name: text("name"),
            version: text("version"),
            caps: decode(v2::v1_caps(&caps))?,
            meta: caps.get("_meta").filter(|m| !m.is_null()).cloned(),
            auth: v2::v1_auth(v.get("authMethods").unwrap_or(&Value::Null)),
            proto: Proto::V2,
            v2_fallback: None,
        })
    }

    async fn initialize_v1(&self, caps: ClientCaps, version: Value) -> Result<AgentInfo, Error> {
        let mut params = json!({
            "protocolVersion": version,
            "clientCapabilities": caps,
            "clientInfo": {"name": "hermod", "version": env!("CARGO_PKG_VERSION")},
        });
        if self.opts.gateway_auth {
            params["clientCapabilities"]["auth"] = json!({"_meta": {"gateway": true}});
        }
        // read as the agent sent it first: the schema crate in use may not know `systemPrompt`
        let v: Value = self.typed("initialize", params).await?;
        self.note_style_support(v.pointer("/agentCapabilities/sessionCapabilities/systemPrompt"));
        self.settle_v1(decode(v)?)
    }

    /// `initialize` advertised SUPPORT (`sessionCapabilities.systemPrompt`: `{}` or an object, never null or false).
    fn note_style_support(&self, support: Option<&Value>) {
        saman::lock(&self.shared.style).supported =
            support.is_some_and(|v| !v.is_null() && *v != json!(false));
    }

    /// TEXT is the standing instruction of every session this connection opens from now on, written by the first
    /// prompt of each when the agent has no `systemPrompt` (FALLBACK says how).  Set it after `initialize`, before
    /// the requests that open sessions.
    pub fn set_style(&self, text: &str, fallback: StyleFallback) {
        let mut st = saman::lock(&self.shared.style);
        st.text = Some(text.to_string());
        st.fallback = Some(fallback);
    }

    /// The way the text of [`Conn::set_style`] reaches a session opened now: none when no text was set (or the agent has
    /// no `systemPrompt` and a fallback was not set either).
    pub fn style_route(&self) -> Option<StyleRoute> {
        saman::lock(&self.shared.style).route()
    }

    /// The text of the style, put in PARAMS (a request that opens a session) the way its route says.
    fn style_into(&self, params: &mut Value) -> Option<StyleRoute> {
        let st = saman::lock(&self.shared.style);
        let route = st.route()?;
        let text = st.text.as_deref()?;
        match route {
            StyleRoute::SystemPrompt => {
                params["systemPrompt"] =
                    json!({"mode": "append", "content": [{"type": "text", "text": text}]});
            }
            StyleRoute::Meta => {
                let mut meta = params.get("_meta").cloned().unwrap_or_else(|| json!({}));
                merge(&mut meta, json!({"systemPrompt": {"append": text}}));
                params["_meta"] = meta;
            }
            StyleRoute::FirstPrompt => {}
        }
        Some(route)
    }

    /// SID is open, by a request whose style route was ROUTE: with the first-prompt route, its first prompt carries the text.
    fn style_opened(&self, sid: &SessionId, route: Option<StyleRoute>) {
        if route == Some(StyleRoute::FirstPrompt) {
            saman::lock(&self.shared.style)
                .first
                .insert(sid.0.to_string());
        }
    }

    /// The block that goes before SID's first prompt, once (the text of the style; none when it went another way).
    fn style_first(&self, sid: &SessionId) -> Option<ContentBlock> {
        let mut st = saman::lock(&self.shared.style);
        if !st.first.remove(&*sid.0) {
            return None;
        }
        let text = st.text.as_deref()?;
        Some(ContentBlock::Text(acp::TextContent::new(format!(
            "Standing instruction for all your replies in this session:\n\n{text}"
        ))))
    }

    fn settle_v1(&self, r: acp::InitializeResponse) -> Result<AgentInfo, Error> {
        self.shared.proto.store(1, Ordering::SeqCst);
        let (name, version) = match r.agent_info {
            Some(i) => (Some(i.name), Some(i.version)),
            None => (None, None),
        };
        Ok(AgentInfo {
            name,
            version,
            caps: r.agent_capabilities,
            meta: r.meta.map(Value::Object),
            auth: r.auth_methods,
            proto: Proto::V1,
            v2_fallback: None,
        })
    }

    /// The version this connection speaks (V1 until `initialize` settles it).
    pub fn proto(&self) -> Proto {
        if self.shared.proto.load(Ordering::SeqCst) == 2 {
            Proto::V2
        } else {
            Proto::V1
        }
    }

    /// The refusal of a v2-only request on a v1 connection (nothing is written).
    fn v2_only(&self, what: &str) -> Result<(), Error> {
        if self.proto() == Proto::V2 {
            return Ok(());
        }
        Err(Error::Rpc {
            code: -32601,
            message: format!("{what}: ACP v1 has no such request"),
            data: None,
        })
    }

    /// ACP v2: stop one tool call that advertises `capabilities.cancel` (`tool_call/cancel`).  The answer says the
    /// agent accepted it; the tool call's final status says it stopped.
    pub async fn cancel_tool_call(&self, sid: &SessionId, id: &str) -> Result<(), Error> {
        self.v2_only("tool_call/cancel")?;
        self.typed::<Value>(
            "tool_call/cancel",
            json!({"sessionId": sid, "toolCallId": id}),
        )
        .await
        .map(drop)
    }

    /// ACP v2: stop the process of one terminal that advertises `capabilities.cancel` (`terminal/cancel`).
    pub async fn cancel_terminal(&self, sid: &SessionId, id: &str) -> Result<(), Error> {
        self.v2_only("terminal/cancel")?;
        self.typed::<Value>(
            "terminal/cancel",
            json!({"sessionId": sid, "terminalId": id}),
        )
        .await
        .map(drop)
    }

    /// ACP v2: cancel a child session's foreground work (`session/cancel` with the child's id, a notification).  Only
    /// for a child whose announcement advertised `cancel`: the caller checks.
    pub fn cancel_child(&self, child: &SessionId) -> Result<(), Error> {
        self.v2_only("session/cancel of a child")?;
        self.cancel(child)
    }

    /// `authenticate` (v1) or `auth/login` (v2) with the method METHOD_ID.
    pub async fn authenticate(&self, method_id: &str) -> Result<(), Error> {
        let method = if self.proto() == Proto::V2 {
            "auth/login"
        } else {
            "authenticate"
        };
        self.typed::<Value>(method, json!({"methodId": method_id}))
            .await
            .map(drop)
    }

    /// [`Conn::authenticate`] with `_meta` META: codex-acp's `gateway` method takes the provider's base URL and
    /// headers there (`{"gateway": {"baseUrl", "headers", "providerName"}}`).  META may hold a secret: the line tap's
    /// recorder redacts `headers`, and nothing here logs it.
    pub async fn authenticate_with(&self, method_id: &str, meta: Value) -> Result<(), Error> {
        let method = if self.proto() == Proto::V2 {
            "auth/login"
        } else {
            "authenticate"
        };
        self.typed::<Value>(method, json!({"methodId": method_id, "_meta": meta}))
            .await
            .map(drop)
    }

    pub async fn new_session(
        &self,
        cwd: &Path,
        mcp: Vec<McpServer>,
        meta: Option<Value>,
    ) -> Result<SessionId, Error> {
        let v2 = self.proto() == Proto::V2;
        let mut params =
            json!({"cwd": cwd, "mcpServers": if v2 { v2_mcp(&mcp) } else { json!(mcp) }});
        set_meta(&mut params, meta);
        let route = self.style_into(&mut params);
        let v: Value = self.typed("session/new", params).await?;
        if v2 {
            let sid = v
                .get("sessionId")
                .and_then(Value::as_str)
                .map(|s| SessionId::new(s.to_string()))
                .ok_or_else(|| Error::Decode("session/new: no sessionId".into()))?;
            self.note_opened(&sid, cwd, &v);
            self.style_opened(&sid, route);
            return Ok(sid);
        }
        let r: acp::NewSessionResponse = decode(v.clone())?;
        self.style_opened(&r.session_id, route);
        self.note_setup(&r.session_id, &v);
        self.note_model(&r.session_id, reported_model(&v));
        self.remember(&r.session_id, cwd);
        self.note_mode(
            &r.session_id,
            r.modes.map(|m| m.current_mode_id.to_string()),
        );
        Ok(r.session_id)
    }

    /// Load a stored session; the agent replays its history as updates before this returns.
    pub async fn load_session(
        &self,
        sid: &SessionId,
        cwd: &Path,
        mcp: Vec<McpServer>,
        meta: Option<Value>,
    ) -> Result<(), Error> {
        if self.proto() == Proto::V2 {
            // v2 has no session/load: resume with a replay from the start does both
            return self.resume_v2(sid, cwd, mcp, meta, true).await;
        }
        let mut params = json!({"sessionId": sid, "cwd": cwd, "mcpServers": mcp});
        set_meta(&mut params, meta);
        let route = self.style_into(&mut params);
        let r = self.typed::<Value>("session/load", params).await?;
        self.style_opened(sid, route);
        self.note_setup(sid, &r);
        self.remember(sid, cwd);
        self.note_mode(sid, reported_mode(&r));
        self.note_model(sid, reported_model(&r));
        Ok(())
    }

    /// Resume a stored session without replaying its history.
    pub async fn resume_session(
        &self,
        sid: &SessionId,
        cwd: &Path,
        mcp: Vec<McpServer>,
        meta: Option<Value>,
    ) -> Result<(), Error> {
        if self.proto() == Proto::V2 {
            return self.resume_v2(sid, cwd, mcp, meta, false).await;
        }
        let mut params = json!({"sessionId": sid, "cwd": cwd, "mcpServers": mcp});
        set_meta(&mut params, meta);
        let route = self.style_into(&mut params);
        let r = self.typed::<Value>("session/resume", params).await?;
        self.style_opened(sid, route);
        self.note_setup(sid, &r);
        self.remember(sid, cwd);
        self.note_mode(sid, reported_mode(&r));
        self.note_model(sid, reported_model(&r));
        Ok(())
    }

    /// `session/resume` on v2, REPLAY from the start or not; the agent's current-state snapshot comes before the answer.
    async fn resume_v2(
        &self,
        sid: &SessionId,
        cwd: &Path,
        mcp: Vec<McpServer>,
        meta: Option<Value>,
        replay: bool,
    ) -> Result<(), Error> {
        let mut params = json!({"sessionId": sid, "cwd": cwd, "mcpServers": v2_mcp(&mcp)});
        if replay {
            params["replayFrom"] = json!({"type": "start"});
        }
        set_meta(&mut params, meta);
        let route = self.style_into(&mut params);
        let v = self.typed::<Value>("session/resume", params).await?;
        self.style_opened(sid, route);
        self.note_opened(sid, cwd, &v);
        Ok(())
    }

    /// What a v2 answer that opened session SID reports: its directory, its mode (and the option that holds it), its model.
    fn note_opened(&self, sid: &SessionId, cwd: &Path, answer: &Value) {
        let (mode, model, opt) = v2::reported(answer);
        self.note_setup(sid, answer);
        self.remember(sid, cwd);
        self.note_mode(sid, mode);
        self.note_model(sid, model);
        let mut opts = saman::lock(&self.shared.mode_opts);
        match opt {
            Some(o) => opts.insert(sid.0.to_string(), o),
            None => opts.remove(&*sid.0),
        };
    }

    /// The model session SID uses: the one the answer that opened it on this connection reported, then each
    /// `session/set_model` (or `model` config option) the agent accepted; `None` when it reported none.
    pub fn reported_model(&self, sid: &SessionId) -> Option<String> {
        saman::lock(&self.shared.models).get(&*sid.0).cloned()
    }

    /// The mode session SID is in, as the agent's answer that opened it on this connection (`session/new`,
    /// `session/load`, `session/resume` or `session/fork`) reported it; `None` when it reported none.
    pub fn reported_mode(&self, sid: &SessionId) -> Option<String> {
        saman::lock(&self.shared.modes).get(&*sid.0).cloned()
    }

    pub async fn close_session(&self, sid: &SessionId) -> Result<(), Error> {
        self.typed::<Value>("session/close", json!({"sessionId": sid}))
            .await?;
        saman::lock(&self.shared.cwds).remove(&*sid.0);
        saman::lock(&self.shared.setup).remove(&*sid.0);
        self.note_mode(sid, None);
        Ok(())
    }

    pub async fn set_mode(&self, sid: &SessionId, mode: &str) -> Result<(), Error> {
        if self.proto() == Proto::V2 {
            // v2 has no modes: the mode is a config option, the one the agent reported
            let opt = saman::lock(&self.shared.mode_opts).get(&*sid.0).cloned();
            return match opt {
                Some(o) => self.set_config_option(sid, &o, mode).await,
                None => Err(Error::Rpc {
                    code: -32601,
                    message: "the agent reports no mode option".into(),
                    data: None,
                }),
            };
        }
        self.typed::<Value>(
            "session/set_mode",
            json!({"sessionId": sid, "modeId": mode}),
        )
        .await
        .map(drop)
    }

    /// Set the session's config option CONFIG_ID (`mode`, `model`, …) to VALUE.  An agent without the method answers
    /// `-32601` ([`Error::Rpc`]); the caller falls back to [`Conn::set_mode`] or [`Conn::set_model`].
    pub async fn set_config_option(
        &self,
        sid: &SessionId,
        config_id: &str,
        value: &str,
    ) -> Result<(), Error> {
        self.typed::<Value>(
            "session/set_config_option",
            if self.proto() == Proto::V2 {
                json!({"sessionId": sid, "configId": config_id, "type": "id", "value": value})
            } else {
                json!({"sessionId": sid, "configId": config_id, "value": value})
            },
        )
        .await
        .map(|answer| {
            if config_id == "model" {
                self.note_model(sid, Some(value.to_owned()));
            }
            // the answer lists every option as it stands now
            if let Some(options) = answer
                .get("configOptions")
                .filter(|o| o.as_array().is_some_and(|a| !a.is_empty()))
            {
                self.shared.set_options(&sid.0, options.clone());
            }
        })
    }

    /// Switch the session's model (`session/set_model`).
    pub async fn set_model(&self, sid: &SessionId, model: &str) -> Result<(), Error> {
        if self.proto() == Proto::V2 {
            return self.set_config_option(sid, "model", model).await;
        }
        self.typed::<Value>(
            "session/set_model",
            json!({"sessionId": sid, "modelId": model}),
        )
        .await
        .map(|_| self.note_model(sid, Some(model.to_owned())))
    }

    /// Run one turn.  No deadline: the turn ends by the agent's answer, [`Conn::cancel`] or the child's exit.
    pub async fn prompt(
        &self,
        sid: &SessionId,
        blocks: Vec<ContentBlock>,
        meta: Option<Value>,
    ) -> Result<PromptOutcome, Error> {
        self.send_prompt(sid, blocks, meta)?.await
    }

    /// As [`Conn::prompt`], with the prompt's line already on its way to the agent when this returns: a
    /// [`Conn::cancel`] after it reaches the agent after the prompt.  The future is the turn's answer.
    pub fn send_prompt(
        &self,
        sid: &SessionId,
        blocks: Vec<ContentBlock>,
        meta: Option<Value>,
    ) -> Result<impl Future<Output = Result<PromptOutcome, Error>> + '_, Error> {
        let mut blocks = blocks;
        if let Some(style) = self.style_first(sid) {
            blocks.insert(0, style);
        }
        let mut params = json!({"sessionId": sid, "prompt": blocks});
        set_meta(&mut params, meta);
        // v2: the answer only says the message was inserted; the turn ends at the agent's `idle`, which may come
        // first, so its wait is registered before the line goes and the reader marks the answer as it arrives
        let sent = self.send_call_as(
            "session/prompt",
            params,
            (self.proto() == Proto::V2).then_some(&*sid.0),
        )?;
        let shared = self.shared.clone();
        Ok(async move {
            let mut sent = sent;
            let turn = sent.turn.take();
            let answer = sent.answer("session/prompt", None).await;
            let Some((key, token, rx)) = turn else {
                return prompt_outcome(answer?);
            };
            let _forget = ForgetTurn(&shared, &key, token);
            match answer {
                // dropped before it was inserted (`session/cancel`, `session/close`): the work never began
                Err(Error::Rpc { code: -32800, .. }) => {
                    return Ok(PromptOutcome {
                        stop: crate::types::StopReason::Cancelled,
                        usage: None,
                        turn_id: None,
                    });
                }
                Err(e) => return Err(e),
                Ok(_) => {}
            }
            rx.await.unwrap_or(Err(Error::Closed))
        })
    }
}

/// Removes a v2 prompt's wait when its future ends or is dropped.
struct ForgetTurn<'a>(&'a Shared, &'a str, u64);

impl Drop for ForgetTurn<'_> {
    fn drop(&mut self) {
        self.0.lock_v2().forget(self.1, self.2);
    }
}

/// The turn's answer, read.
fn prompt_outcome(answer: Value) -> Result<PromptOutcome, Error> {
    let r: acp::PromptResponse = decode(answer)?;
    let turn_id = r
        .meta
        .as_ref()
        .and_then(|m| m.get("turnId"))
        .and_then(Value::as_str)
        .map(str::to_string);
    Ok(PromptOutcome {
        stop: r.stop_reason,
        usage: r.usage,
        turn_id,
    })
}

impl Conn {
    /// Ask the agent to stop the session's turn (a notification; the turn's `prompt` then answers `cancelled`).
    pub fn cancel(&self, sid: &SessionId) -> Result<(), Error> {
        let line =
            json!({"jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": sid}});
        self.tx.send(line.to_string()).map_err(|_| Error::Closed)
    }

    /// Fork F's source into a new session in F's directory, with F's tools and `_meta` (a lock's options), at a
    /// message when given (`_meta.jetbrains.air.fork {version: 1, messageId}`, merged into F's `_meta`).  The source
    /// need not be one this connection opened: the agent reads it from its own store.
    pub async fn fork_into(&self, f: ForkInto) -> Result<SessionId, Error> {
        let mut meta = f.meta;
        if let Some(p) = f.at {
            let point =
                json!({"jetbrains": {"air": {"fork": {"version": 1, "messageId": p.message_id}}}});
            merge(meta.get_or_insert_with(|| json!({})), point);
        }
        let mut params = json!({"sessionId": f.source, "cwd": f.cwd, "mcpServers": f.mcp});
        set_meta(&mut params, meta);
        let route = self.style_into(&mut params);
        let v: Value = self.typed("session/fork", params).await?;
        let r: acp::ForkSessionResponse = decode(v.clone())?;
        self.style_opened(&r.session_id, route);
        self.note_setup(&r.session_id, &v);
        self.note_model(&r.session_id, reported_model(&v));
        self.remember(&r.session_id, &f.cwd);
        self.note_mode(
            &r.session_id,
            r.modes.map(|m| m.current_mode_id.to_string()),
        );
        Ok(r.session_id)
    }

    /// An extension request METHOD (a `_`-prefixed method the agent advertised, e.g. `_drgnx/context/drop`) with
    /// PARAMS, answered within DEADLINE: the agent's result as it sent it, for the caller to check.
    pub async fn ext_request(
        &self,
        method: &str,
        params: Value,
        deadline: Duration,
    ) -> Result<Value, Error> {
        self.call(method, params, Some(deadline)).await
    }

    fn remember(&self, sid: &SessionId, cwd: &Path) {
        saman::lock(&self.shared.cwds).insert(sid.0.to_string(), cwd.to_path_buf());
    }

    /// What the answer that opened session SID listed: the modes and the models it can switch to, and its session
    /// options.  An earlier answer's lists are forgotten.
    fn note_setup(&self, sid: &SessionId, answer: &Value) {
        let mut setup = serde_json::Map::new();
        for (key, at) in [
            ("availableModes", "/modes/availableModes"),
            ("availableModels", "/models/availableModels"),
            ("configOptions", "/configOptions"),
        ] {
            if let Some(v) = answer.pointer(at).filter(|v| !v.is_null()) {
                setup.insert(key.into(), v.clone());
            }
        }
        saman::lock(&self.shared.setup).insert(sid.0.to_string(), setup);
    }

    /// Everything the agent reported of session SID's setup, as ACP's answer that opens a session shapes it: `modes`
    /// (the current mode as of its last `current_mode_update`, and the modes it lists), `models` and `configOptions`
    /// (as the agent last sent them).  None when it reported none of them.
    pub fn reported_setup(&self, sid: &SessionId) -> Option<Value> {
        let setup = saman::lock(&self.shared.setup)
            .get(&*sid.0)
            .cloned()
            .unwrap_or_default();
        let mut out = serde_json::Map::new();
        let mut part = |key: &str, current_key: &str, current: Option<String>, list_key: &str| {
            let mut o = serde_json::Map::new();
            if let Some(c) = current {
                o.insert(current_key.into(), Value::String(c));
            }
            if let Some(l) = setup.get(list_key) {
                o.insert(list_key.into(), l.clone());
            }
            if !o.is_empty() {
                out.insert(key.into(), Value::Object(o));
            }
        };
        part(
            "modes",
            "currentModeId",
            self.reported_mode(sid),
            "availableModes",
        );
        part(
            "models",
            "currentModelId",
            self.reported_model(sid),
            "availableModels",
        );
        if let Some(o) = setup.get("configOptions") {
            out.insert("configOptions".into(), o.clone());
        }
        (!out.is_empty()).then_some(Value::Object(out))
    }

    /// SID's reported MODE (none: forgotten, so an earlier answer's mode is never taken for this one's).
    fn note_mode(&self, sid: &SessionId, mode: Option<String>) {
        let mut modes = saman::lock(&self.shared.modes);
        match mode {
            Some(m) => modes.insert(sid.0.to_string(), m),
            None => modes.remove(&*sid.0),
        };
    }
}

impl Conn {
    /// SID's reported MODEL (none: forgotten, as [`Conn::note_mode`] forgets a mode).
    fn note_model(&self, sid: &SessionId, model: Option<String>) {
        let mut models = saman::lock(&self.shared.models);
        match model {
            Some(m) => models.insert(sid.0.to_string(), m),
            None => models.remove(&*sid.0),
        };
    }
}

/// `models.currentModelId` of an answer that opened a session.
fn reported_model(answer: &Value) -> Option<String> {
    answer
        .pointer("/models/currentModelId")
        .and_then(Value::as_str)
        .map(String::from)
}

/// `modes.currentModeId` of an answer that opened a session.
fn reported_mode(answer: &Value) -> Option<String> {
    answer
        .pointer("/modes/currentModeId")
        .and_then(Value::as_str)
        .map(String::from)
}

/// FROM's keys into INTO, objects merged key by key; anything else in FROM replaces what INTO has.
fn merge(into: &mut Value, from: Value) {
    match (into, from) {
        (Value::Object(a), Value::Object(b)) => {
            for (k, v) in b {
                merge(a.entry(k).or_insert(Value::Null), v);
            }
        }
        (slot, v) => *slot = v,
    }
}

/// The MCP servers as v2 wants them: every config carries its `type` (a v1 stdio server has none).
fn v2_mcp(mcp: &[McpServer]) -> Value {
    Value::Array(
        mcp.iter()
            .filter_map(|m| serde_json::to_value(m).ok())
            .map(|mut v| {
                if let Some(o) = v.as_object_mut()
                    && !o.contains_key("type")
                    && o.contains_key("command")
                {
                    o.insert("type".into(), json!("stdio"));
                }
                v
            })
            .collect(),
    )
}

fn set_meta(params: &mut Value, meta: Option<Value>) {
    if let (Some(m), Some(o)) = (meta, params.as_object_mut()) {
        o.insert("_meta".into(), m);
    }
}

fn decode<T: DeserializeOwned>(v: Value) -> Result<T, Error> {
    serde_json::from_value(v).map_err(|e| Error::Decode(e.to_string()))
}

async fn read_loop(
    mut out: tokio::process::ChildStdout,
    shared: Arc<Shared>,
    wtx: WeakUnboundedSender<String>,
    etx: mpsc::Sender<Event>,
    tap: Option<Arc<dyn LineTap>>,
) {
    let mut codec = runstav::line::codec();
    let mut buf = BytesMut::with_capacity(8192);
    let seen = async |line: &str| {
        if let Some(t) = &tap {
            tap_line(t, Dir::Out, line, stund::real::instant()).await;
        }
    };
    loop {
        loop {
            match codec.decode(&mut buf) {
                Ok(Some(line)) => {
                    seen(&line).await;
                    handle(&line, &shared, &wtx, &etx).await;
                }
                Ok(None) => break,
                Err(e) => tracing::warn!("hermod: dropped a line from the agent: {e}"),
            }
        }
        match out.read_buf(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
    }
    if let Ok(Some(line)) = codec.decode_eof(&mut buf) {
        seen(&line).await;
        handle(&line, &shared, &wtx, &etx).await;
    }
}

/// LINE to the recording TAP, on the blocking `FS` class (a tap writes the recording and may read the worktree), awaited
/// before the line goes on: the order of one direction stays the wire's, and the connection's task never blocks.
async fn tap_line(tap: &Arc<dyn LineTap>, dir: Dir, line: &str, at: stund::real::Instant) {
    let (tap, line) = (tap.clone(), line.to_owned());
    if let Err(e) = saman::blocking::FS
        .run("hermod-tap", move |b| tap.line(b, dir, &line, at))
        .await
    {
        tracing::warn!("hermod: the recording tap did not run: {e}");
    }
}

/// The child's exit to the recording TAP, on the same blocking class as its lines ([`tap_line`]): the tap may wait
/// there for a line that still runs, and the watchdog task never blocks.
async fn tap_exit(tap: &Arc<dyn LineTap>, code: Option<i32>, signal: Option<i32>, stderr: &str) {
    let (tap, stderr) = (tap.clone(), stderr.to_owned());
    if let Err(e) = saman::blocking::FS
        .run("hermod-tap", move |b| tap.exit(b, code, signal, &stderr))
        .await
    {
        tracing::warn!("hermod: the recording tap did not see the exit: {e}");
    }
}

fn reply_error(wtx: &WeakUnboundedSender<String>, id: &Id, code: i64, message: &str) {
    if let Some(tx) = wtx.upgrade() {
        let line = json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}});
        saman::delivered(tx.send(line.to_string()), "tx receiver");
    }
}

async fn handle(
    line: &str,
    shared: &Arc<Shared>,
    wtx: &WeakUnboundedSender<String>,
    etx: &mpsc::Sender<Event>,
) {
    let at = stamp::now();
    let msg = match jsonrpc::parse(line) {
        Ok(m) => m,
        Err(e) => {
            tracing::warn!("hermod: unparseable line from the agent: {}", e.message);
            return;
        }
    };
    match msg {
        Message::Result { id, result } => {
            shared.lock_v2().answered(&id, true);
            if let Some(w) = shared.lock_pending().remove(&id) {
                saman::delivered(w.send(Ok(result)), "w receiver");
            }
        }
        Message::Error {
            id: Some(id),
            error,
        } => {
            shared.lock_v2().answered(&id, false);
            if let Some(w) = shared.lock_pending().remove(&id) {
                saman::delivered(
                    w.send(Err(Error::Rpc {
                        code: error.code,
                        message: error.message,
                        data: error.data,
                    })),
                    "w receiver",
                );
            }
        }
        Message::Error { id: None, .. } => {}
        Message::Notification { method, params } => {
            if method != "session/update" {
                let params = params.unwrap_or(Value::Null);
                let ev = if method.starts_with('_') {
                    Event::Ext { method, params }
                } else {
                    Event::Unrecognised { method, params }
                };
                saman::delivered(etx.send(ev).await, "etx receiver");
                return;
            }
            if shared.proto.load(Ordering::SeqCst) == 2 {
                let Some((sid, update)) = params.as_ref().and_then(|p| {
                    Some((
                        p.get("sessionId")?.as_str()?.to_string(),
                        p.get("update")?.clone(),
                    ))
                }) else {
                    tracing::warn!("hermod: a session/update without a session or an update");
                    return;
                };
                let out = shared
                    .lock_v2()
                    .translate(at, &SessionId::new(sid.clone()), update);
                for ev in out.events {
                    saman::delivered(etx.send(ev).await, "etx receiver");
                }
                // the turn ends after every update it has had: the owner reads those first
                if let Some(result) = out.ended {
                    shared.lock_v2().finish(&sid, &result);
                }
                return;
            }
            if let Some(p) = &params {
                shared.note_update(p);
            }
            let params = params.unwrap_or(Value::Null);
            let Ok(n) = <acp::SessionNotification as serde::Deserialize>::deserialize(&params)
            else {
                // an update kind or a shape this schema does not know: the owner shows it, never drops it
                tracing::warn!("hermod: a session/update that does not fit the schema");
                saman::delivered(
                    etx.send(Event::Unrecognised {
                        method: "session/update".into(),
                        params,
                    })
                    .await,
                    "etx receiver",
                );
                return;
            };
            let message_id = match &n.update {
                acp::SessionUpdate::UserMessageChunk(c)
                | acp::SessionUpdate::AgentMessageChunk(c)
                | acp::SessionUpdate::AgentThoughtChunk(c) => {
                    c.message_id.as_ref().map(|m| m.0.to_string())
                }
                _ => None,
            };
            saman::delivered(
                etx.send(Event::Update {
                    at,
                    sid: n.session_id,
                    update: n.update,
                    message_id,
                })
                .await,
                "etx receiver",
            );
        }
        Message::Request { id, method, params } => {
            let mut params = params.unwrap_or(Value::Null);
            // v2's permission request (`title`, `subject`) is the v1 one the hub decodes (`toolCall`), after the
            // subject's tool call has been applied like an update
            if method == "session/request_permission" && shared.proto.load(Ordering::SeqCst) == 2 {
                let sid = SessionId::new(
                    params
                        .get("sessionId")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                );
                let (v1, events) = shared.lock_v2().permission(at, &sid, &id, &params);
                for ev in events {
                    saman::delivered(etx.send(ev).await, "etx receiver");
                }
                params = v1;
            }
            let incoming = match method.as_str() {
                "session/request_permission" => decode_req(params).map(|r| {
                    Incoming::Permission(r, Responder::new(id.clone(), wtx.clone(), shared))
                }),
                "fs/read_text_file" => decode_req(params).map(|r| {
                    Incoming::ReadFile(r, Responder::new(id.clone(), wtx.clone(), shared))
                }),
                "fs/write_text_file" => decode_req(params).map(|r| {
                    Incoming::WriteFile(r, Responder::new(id.clone(), wtx.clone(), shared))
                }),
                m if m.starts_with('_') => Ok(Incoming::Ext {
                    method: method.clone(),
                    params,
                    resp: Responder::new(id.clone(), wtx.clone(), shared),
                }),
                _ => {
                    reply_error(wtx, &id, jsonrpc::METHOD_NOT_FOUND, "method not found");
                    // the agent got its answer; the owner shows what it asked for
                    saman::delivered(
                        etx.send(Event::Unrecognised {
                            method: method.clone(),
                            params,
                        })
                        .await,
                        "etx receiver",
                    );
                    return;
                }
            };
            match incoming {
                Ok(i) => {
                    saman::delivered(etx.send(Event::Request(i)).await, "etx receiver");
                }
                Err(m) => reply_error(wtx, &id, jsonrpc::INVALID_PARAMS, &m),
            }
        }
    }
}

fn decode_req<T: DeserializeOwned>(params: Value) -> Result<T, String> {
    serde_json::from_value(params).map_err(|e| e.to_string())
}
