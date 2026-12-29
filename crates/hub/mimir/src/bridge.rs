//! The bridge's redial state machine (design §5.8; docs/develop/hub.md, "The MCP bridge"), generic over a
//! [`Connector`]: an agent's stdio on one side, a hub's MCP socket on the other, and the hub may go away and come back.
//! Claude Code never respawns a dead stdio server (anthropics/claude-code#82746), so the bridge outlives the hub.
//!
//! - Lines are copied both ways. One from the agent over [`Limits::max_in`] is answered `-32600` on its id (dropped
//!   when it has none) and the bridge goes on; one from the hub over [`Limits::max_out`] is read to its end and
//!   answered the same way on its id (a `tools/call` gets a tool error that says `too-large`), and the connection and
//!   the calls in flight stay.
//! - Cached: the agent's `initialize` (once the hub accepted it) and whether `notifications/initialized` went, and the
//!   last `server/discover` and `tools/list` answers.
//! - When the socket drops, the bridge redials ([`BridgeOpts::backoff`] doubling to [`BridgeOpts::backoff_max`]) and
//!   ends after [`BridgeOpts::give_up`] without a connection. On reconnect it replays the cached `initialize` with an
//!   id of its own (the hub's answer is dropped: the agent has one) and `notifications/initialized`, fetches
//!   `tools/list` once, and tells the agent `notifications/tools/list_changed` when the list differs (the `initialize`
//!   era only). The stateless era (2026-07-28) has nothing to replay.
//! - While away: `tools/list` and `server/discover` are answered from the cache, `ping` with `{}`. Any other request
//!   waits up to [`BridgeOpts::wait`] for the socket (a dial is tried at once), then a `tools/call` gets the tool error
//!   [`RESTARTING`] and anything else `-32603`. A dial that is under way when the wait ends is waited for: the hub
//!   that answers its prelude late still answers the request, and a dial that fails ends the wait with the error. The
//!   connector bounds a dial (an outside bridge's prelude: `kvedja::bridge::PRELUDE`, 5 s).
//! - A request in flight when the socket dropped is never sent again: a write has no request key before schema 7, so
//!   a resend could write twice. A `tools/call` gets the tool error [`WENT_AWAY`] (the agent decides), anything else
//!   `-32603`.
//! - The agent's stdin closing ends the bridge at once (MCP stdio: the server should exit on EOF).

use std::collections::VecDeque;
use std::io;
use std::sync::Arc;
use std::time::Duration;

use runstav::jsonrpc::{ErrorObject, INTERNAL_ERROR, INVALID_REQUEST, Id};
use saman::Task;
use serde_json::{Value, json};
use stund::Instant;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

use crate::fail::Fail;
use crate::jsonrpc_glue as glue;
use crate::server::{ERROR_META, Limits, ServerInfo, initialize_result};
use crate::tool::BoxFuture;
use crate::version;

/// The tool error of a `tools/call` that waited [`BridgeOpts::wait`] while the hub was away.
pub const RESTARTING: &str = "drgnx hub restarting; retry";

/// The `-32603` message of any other request that waited while the hub was away.
pub const RESTARTING_ERROR: &str = "drgnx hub restarting";

/// The tool error of a `tools/call` that was in flight when the socket dropped (never sent again).
pub const WENT_AWAY: &str = "the drgnx hub went away during this call; whether it took effect is unknown — check \
                             before you retry: after `change` or `tx` with `tx op=status`, after `work` with \
                             `work op=inbox`, `work op=task_status` or `work op=decisions` (if you passed req, retrying \
                             with the same req is safe)";

/// The `-32603` message of any other request in flight when the socket dropped.
pub const WENT_AWAY_ERROR: &str = "the drgnx hub went away during this request";

/// `notifications/initialized`.
const INITIALIZED: &str = "notifications/initialized";

/// Lines read and not yet handled, each way.
const QUEUE: usize = 64;

/// The most characters of one tool text that the bridge gives an agent (far below the socket's line limit: an agent
/// keeps its context, and Claude Code warns at about 10,000 tokens).  Past it the text is cut and says how to ask for
/// less; a last `more:` line (the next page's cursor) is kept.
pub const AGENT_TEXT_BUDGET: usize = 40_000;

/// RESULT, a tool result, with each text of its `content` cut to [`AGENT_TEXT_BUDGET`] characters; whether any was cut.
fn cut_texts(result: &mut Value) -> bool {
    let Some(Value::Array(items)) = result.get_mut("content") else {
        return false;
    };
    let mut cut = false;
    for item in items {
        let Some(Value::String(text)) = item.get_mut("text") else {
            continue;
        };
        let total = text.chars().count();
        if total <= AGENT_TEXT_BUDGET {
            continue;
        }
        let more = text
            .rsplit('\n')
            .find(|l| !l.is_empty())
            .filter(|l| l.starts_with("more:"))
            .map(str::to_owned);
        let head: String = text.chars().take(AGENT_TEXT_BUDGET).collect();
        let mut out = format!(
            "{head}\n[cut: {} of {total} characters shown; ask for less (a smaller limit, a page or a range)]",
            AGENT_TEXT_BUDGET
        );
        if let Some(m) = more {
            out.push('\n');
            out.push_str(&m);
        }
        *text = out;
        cut = true;
    }
    cut
}

/// The most agent lines kept while the hub is away: past it a request is answered at once as if it had waited, and a
/// notification is dropped.
const MAX_WAITING: usize = 256;

/// Why a dial failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Dial {
    /// No hub now (no socket, refused, closed in the prelude, …): dial again after the backoff.
    Again(String),
    /// The hub, or what stands where it should be, refuses this bridge (an untrusted directory, a refused attach):
    /// the bridge ends with this text.
    Fatal(String),
}

impl From<io::Error> for Dial {
    fn from(e: io::Error) -> Dial {
        Dial::Again(e.to_string())
    }
}

/// What the hub's server answers `initialize` with, when the connector knows it: the server's name and version, and
/// whether its tool list can change. The answer holds nothing else (`server::initialize_result`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Greeting {
    pub info: ServerInfo,
    pub live: bool,
}

/// How the bridge reaches the hub. `connect` and `prelude` run on each dial; their futures own what they need, so a
/// dial runs while the bridge goes on answering the agent.
pub trait Connector: Send + Sync + 'static {
    type R: AsyncRead + Unpin + Send + 'static;
    type W: AsyncWrite + Unpin + Send + 'static;

    /// A connection to the hub.
    #[allow(clippy::type_complexity)]
    fn connect(&self) -> BoxFuture<'static, Result<(Self::R, Self::W), Dial>>;

    /// What the connection says before it carries MCP (an outside bridge's `hello` and `mcp/attach`); the bytes the
    /// reader holds after it are MCP. None by default.
    #[allow(clippy::type_complexity)]
    fn prelude(
        &self,
        r: BufReader<Self::R>,
        w: Self::W,
    ) -> BoxFuture<'static, Result<(BufReader<Self::R>, Self::W), Dial>> {
        Box::pin(async move { Ok((r, w)) })
    }

    /// What the hub's server answers `initialize` with. When it is known, the bridge answers the agent's `initialize`
    /// itself, at once: the answer needs nothing from the hub, so a hub that is busy or away delays no handshake (the
    /// bridge sends `initialize` to the hub when it is connected, and drops that answer). None by default: the hub's
    /// answer is the agent's.
    fn greeting(&self) -> Option<Greeting> {
        None
    }

    /// One tool call of the agent is answered: TOOL, its `op` argument (none, or `?` when it is not a plain word) and
    /// whether the answer is an error. Nothing else of the call is given: no arguments and no text.
    fn counted(&self, _tool: &str, _op: Option<&str>, _failed: bool) {}
}

/// The bridge's timings and line limits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BridgeOpts {
    /// The wait before the first redial after a drop (doubled after each failed dial).
    pub backoff: Duration,
    /// The longest wait between dials.
    pub backoff_max: Duration,
    /// How long without a connection before the bridge ends ([`BridgeEnd::GaveUp`]).
    pub give_up: Duration,
    /// How long a request waits for the socket while the hub is away.
    pub wait: Duration,
    /// `max_in`: the longest agent line; `max_out`: the longest hub line.
    pub limits: Limits,
}

impl Default for BridgeOpts {
    /// 0.1 s doubling to 5 s, 10 min, 10 s (design §5.8); 1 MiB in, 16 MiB out.
    fn default() -> Self {
        BridgeOpts {
            backoff: Duration::from_millis(100),
            backoff_max: Duration::from_secs(5),
            give_up: Duration::from_secs(600),
            wait: Duration::from_secs(10),
            limits: Limits::default(),
        }
    }
}

/// Why the bridge ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BridgeEnd {
    /// The agent closed stdin.
    StdinClosed,
    /// Writing to the agent failed (it is gone).
    StdoutClosed,
    /// No connection for [`BridgeOpts::give_up`]; the text says so.
    GaveUp(String),
    /// A dial ended with [`Dial::Fatal`].
    Fatal(String),
}

impl BridgeEnd {
    /// The exit status: 0 when the agent went, 1 otherwise.
    pub fn code(&self) -> u8 {
        match self {
            BridgeEnd::StdinClosed | BridgeEnd::StdoutClosed => 0,
            BridgeEnd::GaveUp(_) | BridgeEnd::Fatal(_) => 1,
        }
    }
}

/// The wait after NOW's: doubled, at most MAX.
pub fn next_backoff(now: Duration, max: Duration) -> Duration {
    now.saturating_mul(2).min(max)
}

/// Tools the bridge answers itself, never through the hub: they work while the hub is away, stalled or restarting (the
/// outside bridge's `hub_status` and `hub_stacks` ask the hub's control socket, which does not depend on its runtime).
///
/// The bridge adds [`Local::tools`] to every `tools/list` answer it passes on, and answers a `tools/call` of one of
/// their names with [`Local::call`], whether the hub is there or not. A call runs as a task of its own: it never holds
/// the bridge's other traffic.
pub trait Local: Send + Sync {
    /// The tool entries (`name`, `description`, `inputSchema`, …) of the tools it answers.
    fn tools(&self) -> Vec<Value>;

    /// The tool result (`{"content": [...], "isError": bool}`) of calling NAME with ARGS; none when NAME is not its tool.
    fn call(&self, name: &str, args: &Value) -> Option<BoxFuture<'static, Value>>;
}

/// A local call's answer: the request's id, whether it was of the stateless era, and the tool result.
type Done = (Id, bool, Value);

/// Bridge STDIN and STDOUT (an agent's) to the hub CONN reaches, until stdin closes, stdout fails, a dial is refused
/// for good or no connection was made for `opts.give_up`. The first dial is at once.
pub async fn run<C, I, O>(conn: C, stdin: I, stdout: O, opts: BridgeOpts) -> BridgeEnd
where
    C: Connector,
    I: AsyncRead + Unpin + Send + 'static,
    O: AsyncWrite + Unpin,
{
    run_with(conn, stdin, stdout, opts, None).await
}

/// [`run`], with the tools LOCAL answers itself (see [`Local`]).
pub async fn run_with<C, I, O>(
    conn: C,
    stdin: I,
    stdout: O,
    opts: BridgeOpts,
    local: Option<Arc<dyn Local>>,
) -> BridgeEnd
where
    C: Connector,
    I: AsyncRead + Unpin + Send + 'static,
    O: AsyncWrite + Unpin,
{
    let (done_tx, done_rx) = mpsc::channel(QUEUE);
    let (tx, mut rx) = mpsc::channel(QUEUE);
    let agent = saman::spawn(
        "mimir-agent-reader",
        read_agent(stdin, tx, opts.limits.max_in),
    );
    let now = Instant::now();
    let mut b = Bridge {
        greeting: conn.greeting(),
        conn: Arc::new(conn),
        out: stdout,
        opts,
        live: None,
        dialing: None,
        next_dial: Some(now),
        backoff: opts.backoff,
        away_since: now,
        told: false,
        init: None,
        initialized: false,
        discover: None,
        tools: None,
        sent: Vec::new(),
        ours: Vec::new(),
        next_ours: 1,
        queue: VecDeque::new(),
        local,
        calls: Vec::new(),
        done_tx,
        done_rx,
    };
    let end = loop {
        if let Err(end) = b.step(&mut rx).await {
            break end;
        }
    };
    // dropping a task cancels it
    drop(agent);
    drop(b.live.take());
    end
}

/// What a line read in full turned out to be.
enum Got {
    Line,
    Eof,
    /// Over the limit: the line was read to its end, and the buffer holds its first bytes.
    TooLong,
}

/// One line into BUF without its newline, never more than MAX bytes of it (the rest of a longer one is read and
/// dropped). A last line without a newline counts as a line.
async fn read_bounded<R: AsyncBufRead + Unpin>(
    r: &mut R,
    buf: &mut Vec<u8>,
    max: usize,
) -> io::Result<Got> {
    let mut over = false;
    loop {
        let avail = r.fill_buf().await?;
        if avail.is_empty() {
            return Ok(if over {
                Got::TooLong
            } else if buf.is_empty() {
                Got::Eof
            } else {
                Got::Line
            });
        }
        let (take, newline) = match avail.iter().position(|b| *b == b'\n') {
            Some(i) => (i, true),
            None => (avail.len(), false),
        };
        if !over {
            let room = max.saturating_sub(buf.len());
            if take > room {
                buf.extend_from_slice(&avail[..room]);
                over = true;
            } else {
                buf.extend_from_slice(&avail[..take]);
            }
        }
        r.consume(take + usize::from(newline));
        if newline {
            return Ok(if over { Got::TooLong } else { Got::Line });
        }
    }
}

/// A `\r` before the newline dropped; whether anything but blanks is left.
fn trimmed(buf: &mut Vec<u8>) -> bool {
    if buf.last() == Some(&b'\r') {
        buf.pop();
    }
    !buf.iter().all(u8::is_ascii_whitespace)
}

enum FromAgent {
    Line(String),
    /// A line over the limit, with the id found in its first bytes.
    TooLong(Option<Id>),
}

/// The agent's lines into TX until stdin ends (TX dropped).
async fn read_agent<I: AsyncRead + Unpin>(stdin: I, tx: mpsc::Sender<FromAgent>, max: usize) {
    let mut r = BufReader::new(stdin);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        let msg = match read_bounded(&mut r, &mut buf, max).await {
            Ok(Got::Line) => {
                if !trimmed(&mut buf) {
                    continue;
                }
                FromAgent::Line(String::from_utf8_lossy(&buf).into_owned())
            }
            Ok(Got::TooLong) => FromAgent::TooLong(id_in_prefix(&buf)),
            Ok(Got::Eof) | Err(_) => return,
        };
        if tx.send(msg).await.is_err() {
            return;
        }
    }
}

/// What the hub's side sends the bridge.
enum FromHub {
    Line(String),
    /// A line over the limit (dropped to its end), with the id found in its first bytes: the connection goes on.
    TooLong(Option<Id>, usize),
}

/// The hub's lines into TX until the connection ends (TX dropped): its end, a read error or a line that is not
/// UTF-8.  A line over MAX bytes is read to its end and reported with its id ([`FromHub::TooLong`]).
async fn read_hub<R: AsyncRead + Unpin>(
    mut r: BufReader<R>,
    tx: mpsc::Sender<FromHub>,
    max: usize,
) {
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match read_bounded(&mut r, &mut buf, max).await {
            Ok(Got::Line) => {}
            Ok(Got::TooLong) => {
                tracing::warn!("the drgnx hub sent a line over {max} bytes: answering its id");
                if tx
                    .send(FromHub::TooLong(id_in_prefix(&buf), max))
                    .await
                    .is_err()
                {
                    return;
                }
                continue;
            }
            Ok(Got::Eof) | Err(_) => return,
        }
        if !trimmed(&mut buf) {
            continue;
        }
        let Ok(line) = String::from_utf8(std::mem::take(&mut buf)) else {
            tracing::warn!("the drgnx hub sent a line that is not UTF-8: dropping the connection");
            return;
        };
        if tx.send(FromHub::Line(line)).await.is_err() {
            return;
        }
    }
}

/// What a line is, as far as the bridge cares.
enum Msg {
    Request {
        id: Id,
        method: String,
        params: Option<Value>,
    },
    Notification {
        method: String,
    },
    /// A result (`Some`) or an error (`None`) answering ID.
    Answer {
        id: Id,
        result: Option<Value>,
    },
    /// Not a JSON-RPC message the bridge can place (the hub judges it).
    Other,
}

fn id_of(v: &Value) -> Option<Id> {
    match v {
        Value::Number(n) => n.as_i64().map(Id::Num),
        Value::String(s) => Some(Id::Str(s.clone())),
        _ => None,
    }
}

fn classify(line: &str) -> Msg {
    let Ok(Value::Object(mut o)) = serde_json::from_str::<Value>(line) else {
        return Msg::Other;
    };
    let id = o.get("id").and_then(id_of);
    let method = o.get("method").and_then(Value::as_str).map(str::to_owned);
    match (method, id) {
        (Some(method), Some(id)) => Msg::Request {
            id,
            method,
            params: o.remove("params"),
        },
        (Some(method), None) if !o.contains_key("id") => Msg::Notification { method },
        (None, Some(id)) => Msg::Answer {
            id,
            result: o.remove("result"),
        },
        _ => Msg::Other,
    }
}

/// The `id` of a JSON object cut short in BYTES (a line over the limit): found when its top-level `"id"` comes before
/// the cut.
fn id_in_prefix(bytes: &[u8]) -> Option<Id> {
    runstav::line::key_in_prefix(bytes, "id")
        .as_ref()
        .and_then(id_of)
}

/// Does a request carry the stateless era's version in `params._meta`?
fn meta_version(params: Option<&Value>) -> bool {
    params
        .and_then(|p| p.get("_meta"))
        .and_then(|m| m.get(version::META_PROTOCOL_VERSION))
        .is_some()
}

/// RESULT with `resultType` when it answers a stateless request.
fn finish(mut result: Value, modern: bool) -> Value {
    if modern && let Value::Object(m) = &mut result {
        m.insert("resultType".into(), "complete".into());
    }
    result
}

fn tool_error(fail: &Fail, modern: bool) -> Value {
    finish(
        json!({
            "content": [{"type": "text", "text": fail.to_string()}],
            "isError": true,
            "_meta": {(ERROR_META): fail.meta()},
        }),
        modern,
    )
}

/// The connection the bridge has.
struct Live<W> {
    w: W,
    rx: mpsc::Receiver<FromHub>,
    /// Held so the task ends with the connection (a dropped task is cancelled).
    _reader: Task<()>,
}

/// A `tools/call`'s tool and `op`: names only, for [`Connector::counted`].
struct Named {
    tool: String,
    op: Option<String>,
}

impl Named {
    /// The names in PARAMS. A word that is no plain name is `?`: nothing else of a call is kept.
    fn of(params: Option<&Value>) -> Named {
        let word = |v: Option<&Value>| {
            v.map(|v| match v.as_str() {
                Some(s)
                    if (1..=40).contains(&s.len())
                        && s.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b)) =>
                {
                    s.to_owned()
                }
                _ => "?".to_owned(),
            })
        };
        Named {
            tool: word(params.and_then(|p| p.get("name"))).unwrap_or_else(|| "?".to_owned()),
            op: word(
                params
                    .and_then(|p| p.get("arguments"))
                    .and_then(|a| a.get("op")),
            ),
        }
    }
}

/// Is a tool call's RESULT an error?
fn is_error(result: &Value) -> bool {
    result.get("isError").and_then(Value::as_bool) == Some(true)
}

/// An agent request sent on the live connection, waiting for its answer.
enum Sent {
    Call { modern: bool, named: Named },
    Initialize(Value),
    Discover,
    List,
    Other,
}

/// A request of the bridge's own on the live connection.
enum Ours {
    Initialize,
    List,
}

/// An agent line kept while the hub is away.
struct Queued {
    line: String,
    /// A request's: what it is answered when it waited too long.
    wait: Option<Waiting>,
}

struct Waiting {
    id: Id,
    call: bool,
    modern: bool,
    /// When it is given up on.
    until: stund::Deadline,
}

enum Ev<T> {
    Agent(Option<FromAgent>),
    Hub(Option<FromHub>),
    Dialed(Result<T, Dial>),
    Local(Option<Done>),
    Tick,
}

type Dialed<C> = (BufReader<<C as Connector>::R>, <C as Connector>::W);

struct Bridge<C: Connector, O> {
    conn: Arc<C>,
    /// What the hub's server answers `initialize` with, when the connector knows it: the bridge answers it itself.
    greeting: Option<Greeting>,
    out: O,
    opts: BridgeOpts,
    live: Option<Live<C::W>>,
    dialing: Option<BoxFuture<'static, Result<Dialed<C>, Dial>>>,
    /// When to dial next: only while away and not dialing.
    next_dial: Option<Instant>,
    backoff: Duration,
    away_since: Instant,
    /// This time away has been logged.
    told: bool,
    /// The agent's `initialize` params, once the hub answered them with a result.
    init: Option<Value>,
    initialized: bool,
    discover: Option<Value>,
    tools: Option<Value>,
    sent: Vec<(Id, Sent)>,
    ours: Vec<(Id, Ours)>,
    next_ours: u64,
    queue: VecDeque<Queued>,
    /// The tools the bridge answers itself.
    local: Option<Arc<dyn Local>>,
    /// The local calls running (a dropped task is cancelled, so they are held until they end).
    calls: Vec<Task<()>>,
    done_tx: mpsc::Sender<Done>,
    done_rx: mpsc::Receiver<Done>,
}

async fn recv_live<W>(live: &mut Option<Live<W>>) -> Option<FromHub> {
    match live {
        Some(l) => l.rx.recv().await,
        None => std::future::pending().await,
    }
}

async fn dialed<T>(d: &mut Option<BoxFuture<'static, Result<T, Dial>>>) -> Result<T, Dial> {
    match d {
        Some(f) => f.await,
        None => std::future::pending().await,
    }
}

async fn sleep_until(at: Option<Instant>) {
    match at {
        Some(t) => stund::sleep(t.saturating_duration_since(Instant::now())).await,
        None => std::future::pending().await,
    }
}

impl<C: Connector, O: AsyncWrite + Unpin> Bridge<C, O> {
    /// One event handled; `Err` ends the bridge.
    async fn step(&mut self, rx: &mut mpsc::Receiver<FromAgent>) -> Result<(), BridgeEnd> {
        let wake = self.wake();
        // the hub's side first: a socket that closed is seen before an agent line that came meanwhile, which then
        // waits for the redial instead of going into a dead socket (and coming back as "went away")
        let ev = tokio::select! {
            biased;
            l = recv_live(&mut self.live) => Ev::Hub(l),
            d = dialed(&mut self.dialing) => Ev::Dialed(d),
            m = rx.recv() => Ev::Agent(m),
            l = self.done_rx.recv() => Ev::Local(l),
            () = sleep_until(wake) => Ev::Tick,
        };
        match ev {
            Ev::Local(Some((id, modern, result))) => {
                self.calls.retain(|t| !t.is_finished());
                let mut result = result;
                cut_texts(&mut result);
                self.say(&glue::result(&id, finish(result, modern))).await
            }
            Ev::Local(None) => Ok(()),
            Ev::Agent(None) => Err(BridgeEnd::StdinClosed),
            Ev::Agent(Some(FromAgent::Line(line))) => self.agent_line(line).await,
            Ev::Agent(Some(FromAgent::TooLong(id))) => self.too_long(id).await,
            Ev::Hub(Some(FromHub::Line(line))) => self.hub_line(line).await,
            Ev::Hub(Some(FromHub::TooLong(id, max))) => self.hub_too_long(id, max).await,
            Ev::Hub(None) => self.dropped().await,
            Ev::Dialed(d) => {
                self.dialing = None;
                match d {
                    Ok((r, w)) => self.connected(r, w).await,
                    Err(Dial::Fatal(why)) => Err(BridgeEnd::Fatal(why)),
                    Err(Dial::Again(why)) => self.dial_failed(why),
                }
            }
            Ev::Tick => self.tick().await,
        }
    }

    /// The next instant something is due: a dial (only while away and not dialing), or a waiting request's end.
    fn wake(&self) -> Option<Instant> {
        // while a dial is under way its end is the event: a request that is past its wait is answered when the dial
        // fails, and sent when it succeeds (the connector bounds a dial: `kvedja::bridge::PRELUDE`)
        let waiting = self
            .queue
            .iter()
            .filter_map(|q| q.wait.as_ref().map(|w| w.until.moment()))
            .min()
            .filter(|_| self.dialing.is_none());
        let dial = self
            .next_dial
            .filter(|_| self.live.is_none() && self.dialing.is_none());
        match (dial, waiting) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    async fn tick(&mut self) -> Result<(), BridgeEnd> {
        let now = Instant::now();
        if self.next_dial.is_some_and(|at| at <= now) {
            self.dial();
        }
        let mut i = 0;
        while i < self.queue.len() {
            // a dial under way ends first: a hub that answers its prelude late still answers the request
            if self.dialing.is_some()
                || self.queue[i]
                    .wait
                    .as_ref()
                    .is_none_or(|w| !w.until.passed(now))
            {
                i += 1;
                continue;
            }
            if let Some(Queued { wait: Some(w), .. }) = self.queue.remove(i) {
                self.waited_too_long(w).await?;
            }
        }
        Ok(())
    }

    /// Start a dial now (unless connected or dialing).
    fn dial(&mut self) {
        if self.live.is_some() || self.dialing.is_some() {
            return;
        }
        self.next_dial = None;
        let c = self.conn.clone();
        self.dialing = Some(Box::pin(async move {
            let (r, w) = c.connect().await?;
            c.prelude(BufReader::new(r), w).await
        }));
    }

    fn dial_failed(&mut self, why: String) -> Result<(), BridgeEnd> {
        let now = Instant::now();
        let limit = self.away_since + self.opts.give_up;
        if now >= limit {
            return Err(BridgeEnd::GaveUp(format!(
                "no drgnx hub answered for {} s ({why}); giving up",
                self.opts.give_up.as_secs_f64()
            )));
        }
        if !self.told {
            tracing::warn!("cannot reach the drgnx hub ({why}); trying again");
            self.told = true;
        }
        self.next_dial = Some((now + self.backoff).min(limit));
        self.backoff = next_backoff(self.backoff, self.opts.backoff_max);
        Ok(())
    }

    /// A dial made it: replay what the agent said to the hub before, then what waited.
    async fn connected(&mut self, r: BufReader<C::R>, w: C::W) -> Result<(), BridgeEnd> {
        let (tx, rx) = mpsc::channel(QUEUE);
        let reader = saman::spawn(
            "mimir-hub-reader",
            read_hub(r, tx, self.opts.limits.max_out),
        );
        self.live = Some(Live {
            w,
            rx,
            _reader: reader,
        });
        self.next_dial = None;
        self.backoff = self.opts.backoff;
        if self.told {
            tracing::warn!("reached the drgnx hub again");
            self.told = false;
        }
        if let Some(params) = self.init.clone() {
            let id = self.our_id(Ours::Initialize);
            let line =
                json!({"jsonrpc": "2.0", "id": id, "method": "initialize", "params": params});
            self.send_to_hub(&line.to_string()).await?;
            if self.initialized {
                let line = json!({"jsonrpc": "2.0", "method": INITIALIZED});
                self.send_to_hub(&line.to_string()).await?;
            }
            let id = self.our_id(Ours::List);
            let line = json!({"jsonrpc": "2.0", "id": id, "method": "tools/list"});
            self.send_to_hub(&line.to_string()).await?;
        }
        while self.live.is_some()
            && let Some(q) = self.queue.pop_front()
        {
            self.forward(q.line).await?;
        }
        Ok(())
    }

    /// A bridge-chosen id for KIND (a string the agent's numbers never meet).
    fn our_id(&mut self, kind: Ours) -> Id {
        let id = Id::Str(format!("drgnx-bridge-{}", self.next_ours));
        self.next_ours += 1;
        self.ours.push((id.clone(), kind));
        id
    }

    /// Tells the connector of one answered tool call.
    fn counted(&self, named: &Named, failed: bool) {
        self.conn.counted(&named.tool, named.op.as_deref(), failed);
    }

    /// The socket closed (or a write to it failed): every request in flight is answered, never sent again.
    async fn dropped(&mut self) -> Result<(), BridgeEnd> {
        drop(self.live.take());
        self.ours.clear();
        let now = Instant::now();
        self.away_since = now;
        self.next_dial = Some(now + self.opts.backoff);
        self.backoff = next_backoff(self.opts.backoff, self.opts.backoff_max);
        if !self.told {
            tracing::warn!("the drgnx hub went away; redialing");
            self.told = true;
        }
        for (id, sent) in std::mem::take(&mut self.sent) {
            let answer = match sent {
                Sent::Call { modern, named } => {
                    self.counted(&named, true);
                    glue::result(&id, tool_error(&Fail::retry(WENT_AWAY), modern))
                }
                _ => glue::error(
                    Some(&id),
                    &ErrorObject::new(INTERNAL_ERROR, WENT_AWAY_ERROR),
                ),
            };
            self.say(&answer).await?;
        }
        Ok(())
    }

    /// Is a request with PARAMS of the stateless era? (After `initialize` a connection is the handshake's.)
    fn modern(&self, params: Option<&Value>) -> bool {
        self.init.is_none() && meta_version(params)
    }

    /// `tools/list`'s RESULT with the local tools added (each once, by name).
    fn with_local(&self, mut result: Value) -> Value {
        if let Some(local) = &self.local
            && let Some(Value::Array(tools)) = result.get_mut("tools")
        {
            for t in local.tools() {
                if !tools.iter().any(|x| x.get("name") == t.get("name")) {
                    tools.push(t);
                }
            }
        }
        result
    }

    /// Whether LINE is a `tools/call` of a local tool: then it is answered by a task of its own, hub or no hub.
    fn local_call(&mut self, line: &str) -> bool {
        let Some(local) = self.local.clone() else {
            return false;
        };
        let Msg::Request { id, method, params } = classify(line) else {
            return false;
        };
        if method != "tools/call" {
            return false;
        }
        let name = params
            .as_ref()
            .and_then(|p| p.get("name"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        let args = params
            .as_ref()
            .and_then(|p| p.get("arguments"))
            .cloned()
            .unwrap_or_else(|| json!({}));
        let Some(fut) = local.call(name, &args) else {
            return false;
        };
        let modern = self.modern(params.as_ref());
        let tx = self.done_tx.clone();
        let named = Named::of(params.as_ref());
        let conn = Arc::clone(&self.conn);
        self.calls.retain(|t| !t.is_finished());
        self.calls
            .push(saman::spawn("mimir-local-call", async move {
                let result = fut.await;
                conn.counted(&named.tool, named.op.as_deref(), is_error(&result));
                saman::delivered(tx.send((id, modern, result)).await, "a local tool's answer");
            }));
        true
    }

    /// Whether LINE is an `initialize` the bridge answered itself: the hub's server answers it from what the connector
    /// knows ([`Connector::greeting`]), so it waits for no hub. The hub gets the agent's `initialize` when it is
    /// connected (the replay of `init`), and a request the hub would refuse (no `protocolVersion`) is left to it.
    async fn greet(&mut self, line: &str) -> Result<bool, BridgeEnd> {
        let Some(greeting) = &self.greeting else {
            return Ok(false);
        };
        let Msg::Request { id, method, params } = classify(line) else {
            return Ok(false);
        };
        if method != "initialize" {
            return Ok(false);
        }
        let Ok(result) = initialize_result(params.as_ref(), &greeting.info, greeting.live) else {
            return Ok(false);
        };
        self.init = params;
        // the hub is dialed already, or the first line would not have come; a bridge that is away dials now
        self.dial();
        self.say(&glue::result(&id, result)).await?;
        Ok(true)
    }

    async fn agent_line(&mut self, line: String) -> Result<(), BridgeEnd> {
        if self.local_call(&line) {
            return Ok(());
        }
        if self.live.is_none() && self.greet(&line).await? {
            return Ok(());
        }
        if self.live.is_some() {
            return self.forward(line).await;
        }
        match classify(&line) {
            Msg::Request { id, method, params } => {
                let modern = self.modern(params.as_ref());
                let cached = match method.as_str() {
                    "ping" => Some(finish(json!({}), modern)),
                    "tools/list" => self.tools.clone(),
                    "server/discover" => self.discover.clone(),
                    _ => None,
                };
                if let Some(result) = cached {
                    return self.say(&glue::result(&id, result)).await;
                }
                let wait = Waiting {
                    id,
                    call: method == "tools/call",
                    modern,
                    until: stund::Deadline::after(Instant::now(), self.opts.wait),
                };
                if self.queue.len() >= MAX_WAITING {
                    return self.waited_too_long(wait).await;
                }
                self.queue.push_back(Queued {
                    line,
                    wait: Some(wait),
                });
                // a request does not wait for the backoff: try now
                self.dial();
            }
            Msg::Notification { method } => {
                // the replay sends it on reconnect, after the `initialize` it follows
                if method == INITIALIZED && self.init.is_some() {
                    self.initialized = true;
                } else if self.queue.len() < MAX_WAITING {
                    self.queue.push_back(Queued { line, wait: None });
                }
            }
            // the hub asks the agent nothing, so an answer has no one to go to
            Msg::Answer { .. } | Msg::Other => {}
        }
        Ok(())
    }

    /// An agent line to the live hub, noting a request so its answer (or the drop) can be placed.
    async fn forward(&mut self, line: String) -> Result<(), BridgeEnd> {
        match classify(&line) {
            Msg::Request { id, method, params } => {
                let sent = match method.as_str() {
                    "tools/call" => Sent::Call {
                        modern: self.modern(params.as_ref()),
                        named: Named::of(params.as_ref()),
                    },
                    "initialize" => Sent::Initialize(params.unwrap_or(Value::Null)),
                    "server/discover" => Sent::Discover,
                    "tools/list" => Sent::List,
                    _ => Sent::Other,
                };
                self.sent.push((id, sent));
            }
            Msg::Notification { method } if method == INITIALIZED => self.initialized = true,
            _ => {}
        }
        self.send_to_hub(&line).await
    }

    async fn waited_too_long(&mut self, w: Waiting) -> Result<(), BridgeEnd> {
        let answer = if w.call {
            glue::result(&w.id, tool_error(&Fail::retry(RESTARTING), w.modern))
        } else {
            glue::error(
                Some(&w.id),
                &ErrorObject::new(INTERNAL_ERROR, RESTARTING_ERROR),
            )
        };
        self.say(&answer).await
    }

    async fn too_long(&mut self, id: Option<Id>) -> Result<(), BridgeEnd> {
        let max = self.opts.limits.max_in;
        match id {
            Some(id) => {
                let e =
                    ErrorObject::new(INVALID_REQUEST, format!("the message is over {max} bytes"));
                self.say(&glue::error(Some(&id), &e)).await
            }
            None => {
                tracing::warn!("dropped a message over {max} bytes from the agent (it has no id)");
                Ok(())
            }
        }
    }

    /// A hub line over the limit, dropped to its end: the request it answered gets an answer that says so (a tool
    /// error for a `tools/call`, the agent reads it; else `-32603`), and the connection and every call in flight go on.
    async fn hub_too_long(&mut self, id: Option<Id>, max: usize) -> Result<(), BridgeEnd> {
        let Some(id) = id else {
            tracing::warn!("dropped a hub line over {max} bytes (it has no id)");
            return Ok(());
        };
        let why = format!(
            "too-large: the drgnx hub's answer is over {max} bytes; ask for less (a smaller limit, a page or a range)"
        );
        if let Some(i) = self.ours.iter().position(|(o, _)| *o == id) {
            self.ours.remove(i);
            tracing::warn!("the answer to the bridge's own request was over {max} bytes");
            return Ok(());
        }
        let Some(i) = self.sent.iter().position(|(s, _)| *s == id) else {
            return Ok(());
        };
        let (_, sent) = self.sent.remove(i);
        let answer = match sent {
            Sent::Call { modern, named } => {
                self.counted(&named, true);
                glue::result(&id, tool_error(&Fail::args(why.as_str()), modern))
            }
            _ => glue::error(Some(&id), &ErrorObject::new(INTERNAL_ERROR, why)),
        };
        self.say(&answer).await
    }

    /// A hub line: an answer to the bridge's own request stays here; the rest goes to the agent as it came.
    async fn hub_line(&mut self, line: String) -> Result<(), BridgeEnd> {
        if let Msg::Answer { id, result } = classify(&line) {
            if let Some(i) = self.ours.iter().position(|(o, _)| *o == id) {
                let (_, ours) = self.ours.remove(i);
                return self.ours_answered(ours, result).await;
            }
            if let Some(i) = self.sent.iter().position(|(s, _)| *s == id) {
                let (_, sent) = self.sent.remove(i);
                if let Sent::Call { named, .. } = &sent {
                    let failed = result.as_ref().is_none_or(is_error);
                    self.counted(named, failed);
                }
                if let Some(result) = result {
                    match sent {
                        Sent::Initialize(params) => self.init = Some(params),
                        Sent::Discover => self.discover = Some(result),
                        Sent::List => {
                            // the agent's list holds the local tools too
                            let list = self.with_local(result);
                            self.tools = Some(list.clone());
                            return self.say(&glue::result(&id, list)).await;
                        }
                        Sent::Call { .. } => {
                            let mut result = result;
                            if cut_texts(&mut result) {
                                return self.say(&glue::result(&id, result)).await;
                            }
                        }
                        Sent::Other => {}
                    }
                }
            }
        }
        self.say_line(&line).await
    }

    async fn ours_answered(&mut self, ours: Ours, result: Option<Value>) -> Result<(), BridgeEnd> {
        match (ours, result) {
            (Ours::Initialize, None) => {
                tracing::warn!("the drgnx hub refused the replayed initialize");
            }
            (Ours::List, Some(list)) => {
                let list = self.with_local(list);
                let changed = self
                    .tools
                    .as_ref()
                    .is_some_and(|old| old.get("tools") != list.get("tools"));
                self.tools = Some(list);
                if changed && self.init.is_some() {
                    let note =
                        json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"});
                    return self.say(&note).await;
                }
            }
            (Ours::Initialize, Some(_)) | (Ours::List, None) => {}
        }
        Ok(())
    }

    async fn say(&mut self, v: &Value) -> Result<(), BridgeEnd> {
        self.say_line(&v.to_string()).await
    }

    /// LINE to the agent; a failed write ends the bridge.
    async fn say_line(&mut self, line: &str) -> Result<(), BridgeEnd> {
        let mut bytes = Vec::with_capacity(line.len() + 1);
        bytes.extend_from_slice(line.as_bytes());
        bytes.push(b'\n');
        let w = &mut self.out;
        let wrote: io::Result<()> = async {
            w.write_all(&bytes).await?;
            w.flush().await
        }
        .await;
        wrote.map_err(|_| BridgeEnd::StdoutClosed)
    }

    /// LINE to the hub, when connected; a write that fails or makes no progress for `opts.wait` drops the connection.
    async fn send_to_hub(&mut self, line: &str) -> Result<(), BridgeEnd> {
        let Some(live) = &mut self.live else {
            return Ok(());
        };
        let mut bytes = Vec::with_capacity(line.len() + 1);
        bytes.extend_from_slice(line.as_bytes());
        bytes.push(b'\n');
        let w = &mut live.w;
        let wrote = stund::timeout(self.opts.wait, async {
            w.write_all(&bytes).await?;
            w.flush().await?;
            io::Result::Ok(())
        })
        .await;
        if matches!(wrote, Ok(Ok(()))) {
            return Ok(());
        }
        self.dropped().await
    }
}

/// The bridge's line handling for the fuzz crate (`fuzz/fuzz_targets/bridge_line.rs`): the private functions that read
/// hostile bytes, behind plain signatures.
#[cfg(feature = "fuzzing")]
#[doc(hidden)]
pub mod fuzzing {
    use super::*;

    /// The id `classify` finds in a request or an answer; `None` for anything else.
    pub fn classify_id(line: &str) -> Option<Id> {
        match classify(line) {
            Msg::Request { id, .. } | Msg::Answer { id, .. } => Some(id),
            Msg::Notification { .. } | Msg::Other => None,
        }
    }

    /// `id_in_prefix` on BYTES.
    pub fn prefix_id(bytes: &[u8]) -> Option<Id> {
        id_in_prefix(bytes)
    }

    /// `read_bounded` over DATA (every read ready at once) until the end: each line's kept bytes and whether it was
    /// over MAX.
    pub fn read_lines(data: &[u8], max: usize) -> Vec<(Vec<u8>, bool)> {
        let mut r = data;
        let mut out = Vec::new();
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        loop {
            let mut buf = Vec::new();
            let got = {
                let mut fut = std::pin::pin!(read_bounded(&mut r, &mut buf, max));
                match fut.as_mut().poll(&mut cx) {
                    std::task::Poll::Ready(Ok(g)) => g,
                    _ => return out,
                }
            };
            match got {
                Got::Eof => return out,
                Got::Line => out.push((buf, false)),
                Got::TooLong => out.push((buf, true)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::{End, serve};
    use crate::tool::{Tool, ToolResult};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use stund::Manual;
    use tokio::io::{DuplexStream, ReadHalf, WriteHalf, duplex, split};

    /// What the fake hub's tools saw.
    #[derive(Default)]
    struct Ctx {
        echo: AtomicUsize,
        slow: AtomicUsize,
    }

    /// `echo`: counted, answers `ok`.
    struct Echo;
    /// `slow`: counted, never answers.
    struct Slow;
    /// `extra`: only in the second tool list.
    struct Extra;
    /// `big`: answers 100,000 bytes of text.
    struct Big;

    impl Tool<Ctx> for Big {
        fn name(&self) -> &'static str {
            "big"
        }
        fn description(&self) -> &'static str {
            "Answer a long text."
        }
        fn input_schema(&self) -> Value {
            json!({"type": "object"})
        }
        fn call<'a>(&'a self, _: &'a Ctx, _: Value) -> BoxFuture<'a, ToolResult> {
            Box::pin(async move {
                ToolResult::Ok {
                    text: "x".repeat(100_000),
                    structured: None,
                }
            })
        }
    }

    impl Tool<Ctx> for Echo {
        fn name(&self) -> &'static str {
            "echo"
        }
        fn description(&self) -> &'static str {
            "Answer ok."
        }
        fn input_schema(&self) -> Value {
            json!({"type": "object"})
        }
        fn call<'a>(&'a self, ctx: &'a Ctx, _: Value) -> BoxFuture<'a, ToolResult> {
            Box::pin(async move {
                ctx.echo.fetch_add(1, Ordering::SeqCst);
                ToolResult::Ok {
                    text: "ok".into(),
                    structured: None,
                }
            })
        }
    }

    impl Tool<Ctx> for Slow {
        fn name(&self) -> &'static str {
            "slow"
        }
        fn description(&self) -> &'static str {
            "Never answers."
        }
        fn input_schema(&self) -> Value {
            json!({"type": "object"})
        }
        fn call<'a>(&'a self, ctx: &'a Ctx, _: Value) -> BoxFuture<'a, ToolResult> {
            Box::pin(async move {
                ctx.slow.fetch_add(1, Ordering::SeqCst);
                std::future::pending::<ToolResult>().await
            })
        }
    }

    impl Tool<Ctx> for Extra {
        fn name(&self) -> &'static str {
            "extra"
        }
        fn description(&self) -> &'static str {
            "One more."
        }
        fn input_schema(&self) -> Value {
            json!({"type": "object"})
        }
        fn call<'a>(&'a self, _: &'a Ctx, _: Value) -> BoxFuture<'a, ToolResult> {
            Box::pin(async {
                ToolResult::Ok {
                    text: "extra".into(),
                    structured: None,
                }
            })
        }
    }

    type Tools = Arc<[Box<dyn Tool<Ctx>>]>;

    fn first_tools() -> Tools {
        let all: Vec<Box<dyn Tool<Ctx>>> = vec![Box::new(Echo), Box::new(Slow)];
        Arc::from(all)
    }

    fn other_tools() -> Tools {
        let all: Vec<Box<dyn Tool<Ctx>>> = vec![Box::new(Echo), Box::new(Slow), Box::new(Extra)];
        Arc::from(all)
    }

    struct HubState {
        up: bool,
        /// Dials get a pipe whose far end nobody reads, so a write to it stalls.
        stall: bool,
        stalled: Vec<DuplexStream>,
        tools: Tools,
        servers: Vec<Task<End>>,
        dials: Vec<Instant>,
        /// A dial does not end: the hub has not finished what it says before MCP (an outside bridge's `mcp/attach`).
        hold: bool,
        /// The fake knows what its server answers `initialize` with ([`Connector::greeting`]).
        greets: bool,
        /// The calls the bridge said to count ([`Connector::counted`]).
        counted: Vec<(String, Option<String>, bool)>,
    }

    /// A fake hub: each dial (while it is up) gets a fresh `mimir::serve` over an in-memory pipe.
    #[derive(Clone)]
    struct Fake {
        hub: Arc<Mutex<HubState>>,
        ctx: Arc<Ctx>,
    }

    impl Fake {
        fn new() -> Fake {
            Fake {
                hub: Arc::new(Mutex::new(HubState {
                    up: true,
                    stall: false,
                    stalled: Vec::new(),
                    tools: first_tools(),
                    servers: Vec::new(),
                    dials: Vec::new(),
                    hold: false,
                    greets: false,
                    counted: Vec::new(),
                })),
                ctx: Arc::new(Ctx::default()),
            }
        }

        fn set_up(&self, up: bool) {
            saman::lock(&self.hub).up = up;
        }

        fn set_stall(&self, stall: bool) {
            saman::lock(&self.hub).stall = stall;
        }

        fn set_tools(&self, tools: Tools) {
            saman::lock(&self.hub).tools = tools;
        }

        /// Dials do not end while HOLD.
        fn set_hold(&self, hold: bool) {
            saman::lock(&self.hub).hold = hold;
        }

        /// The fake says what its server answers `initialize` with, as an outside bridge does.
        fn greeting_known(&self) {
            saman::lock(&self.hub).greets = true;
        }

        /// The hub goes away: every connection's server ends, so its socket closes.
        fn drop_all(&self) {
            // a dropped task is cancelled
            saman::lock(&self.hub).servers.clear();
        }

        fn dials(&self) -> Vec<Instant> {
            saman::lock(&self.hub).dials.clone()
        }

        fn echoes(&self) -> usize {
            self.ctx.echo.load(Ordering::SeqCst)
        }

        fn slows(&self) -> usize {
            self.ctx.slow.load(Ordering::SeqCst)
        }
    }

    impl Connector for Fake {
        type R = ReadHalf<DuplexStream>;
        type W = WriteHalf<DuplexStream>;

        fn connect(&self) -> BoxFuture<'static, Result<(Self::R, Self::W), Dial>> {
            let (hub, ctx) = (self.hub.clone(), self.ctx.clone());
            Box::pin(async move {
                // the hub has not finished its prelude: the connection is not MCP yet
                while saman::lock(&hub).hold {
                    tokio::task::yield_now().await;
                }
                let mut h = saman::lock(&hub);
                h.dials.push(stund::Instant::now());
                if !h.up {
                    return Err(Dial::Again("no hub".into()));
                }
                if h.stall {
                    let (bridge_end, hub_end) = duplex(8);
                    h.stalled.push(hub_end);
                    return Ok(split(bridge_end));
                }
                let (bridge_end, hub_end) = duplex(1 << 16);
                let (r, w) = split(hub_end);
                let tools = h.tools.clone();
                h.servers.push(saman::spawn(
                    "fake-hub",
                    serve(ctx, tools, ServerInfo::default(), r, w, Limits::default()),
                ));
                Ok(split(bridge_end))
            })
        }

        fn greeting(&self) -> Option<Greeting> {
            saman::lock(&self.hub).greets.then(|| Greeting {
                info: ServerInfo::default(),
                live: false,
            })
        }

        fn counted(&self, tool: &str, op: Option<&str>, failed: bool) {
            let call = (tool.to_owned(), op.map(str::to_owned), failed);
            saman::lock(&self.hub).counted.push(call);
        }
    }

    /// The agent's side of a running bridge.
    struct Agent {
        clock: Manual,
        w: WriteHalf<DuplexStream>,
        r: BufReader<ReadHalf<DuplexStream>>,
        bridge: Task<BridgeEnd>,
    }

    fn start(clock: &Manual, fake: &Fake, opts: BridgeOpts) -> Agent {
        let (agent_end, bridge_end) = duplex(1 << 20);
        let (stdin, stdout) = split(bridge_end);
        let bridge = saman::spawn("bridge", run(fake.clone(), stdin, stdout, opts));
        let (r, w) = split(agent_end);
        Agent {
            clock: clock.clone(),
            w,
            r: BufReader::new(r),
            bridge,
        }
    }

    impl Agent {
        async fn send(&mut self, v: Value) {
            let mut line = v.to_string();
            line.push('\n');
            self.w.write_all(line.as_bytes()).await.expect("stdin");
        }

        async fn recv(&mut self) -> Value {
            let mut line = String::new();
            let n = drive(&self.clock, self.r.read_line(&mut line))
                .await
                .expect("stdout");
            assert!(n > 0, "the bridge closed stdout");
            serde_json::from_str(&line).expect("a JSON line")
        }

        /// `initialize` (2025-06-18) answered, then `notifications/initialized`.
        async fn handshake(&mut self) {
            self.send(req(
                0,
                "initialize",
                json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "0"}}),
            ))
            .await;
            let a = self.recv().await;
            assert_eq!(a["result"]["protocolVersion"], "2025-06-18", "{a}");
            self.send(json!({"jsonrpc": "2.0", "method": INITIALIZED}))
                .await;
        }
    }

    fn req(id: i64, method: &str, params: Value) -> Value {
        json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
    }

    fn call(id: i64, name: &str) -> Value {
        req(id, "tools/call", json!({"name": name, "arguments": {}}))
    }

    /// Rounds of `yield_now` that let every ready task run until none is: everything here is in memory on one
    /// thread, so the chain of wake-ups behind one send is far shorter.
    const IDLE_ROUNDS: usize = 100;

    async fn idle() {
        for _ in 0..IDLE_ROUNDS {
            tokio::task::yield_now().await;
        }
    }

    /// FUT to its end, the clock moved to its next timer whenever every task is idle (what tokio's paused clock does):
    /// virtual time passes exactly as far as the bridge's waits need. Nothing idle and no timer waiting is a hang in
    /// the code under test, so it fails the test.
    async fn drive<T>(clock: &Manual, fut: impl Future<Output = T>) -> T {
        let mut fut = std::pin::pin!(fut);
        loop {
            tokio::select! {
                biased;
                r = &mut fut => return r,
                () = idle() => {}
            }
            let Some(due) = clock.next_due() else {
                panic!("stuck: every task is idle and no timer waits");
            };
            clock.advance(due);
        }
    }

    /// Wait (moving the clock as `drive` does) until F holds.
    async fn until(clock: &Manual, what: &str, f: impl Fn() -> bool) {
        drive(clock, async {
            while !f() {
                idle().await;
            }
        })
        .await;
        assert!(f(), "{what}");
    }

    /// BODY on a current-thread runtime with a clock of its own that only `drive` moves.
    fn in_clock(body: impl AsyncFnOnce(Manual)) {
        saman::block_on_current(async {
            let clock = Manual::default();
            let _on = clock.on_this_thread();
            body(clock.clone()).await;
        });
    }

    fn ms(d: Duration) -> u128 {
        d.as_millis()
    }

    #[test]
    fn replays_initialize_and_drops_its_answer() {
        in_clock(async |clock| {
            let fake = Fake::new();
            let mut a = start(&clock, &fake, BridgeOpts::default());
            a.handshake().await;
            a.send(call(1, "echo")).await;
            assert_eq!(a.recv().await["result"]["content"][0]["text"], "ok");
            fake.drop_all();
            until(&clock, "the bridge redialed", || fake.dials().len() == 2).await;
            // no handshake from the agent: the replayed one serves, and its answer never reaches the agent
            a.send(call(2, "echo")).await;
            let answer = a.recv().await;
            assert_eq!(answer["id"], 2, "{answer}");
            assert_eq!(answer["result"]["content"][0]["text"], "ok", "{answer}");
            a.send(req(3, "ping", json!({}))).await;
            assert_eq!(
                a.recv().await,
                json!({"jsonrpc": "2.0", "id": 3, "result": {}})
            );
            assert_eq!(fake.echoes(), 2);
        });
    }

    /// `initialize` is answered while the hub has not finished what it says before MCP (an outside bridge's
    /// `mcp/attach`): the answer needs nothing from the hub, so a busy hub delays no handshake. A call still waits for
    /// the hub, and then goes through; the hub got the `initialize` the agent sent, replayed.
    #[test]
    fn initialize_is_answered_while_the_hub_has_not_finished_its_prelude() {
        in_clock(async |clock| {
            let fake = Fake::new();
            fake.greeting_known();
            fake.set_hold(true);
            let mut a = start(&clock, &fake, BridgeOpts::default());
            a.send(req(
                0,
                "initialize",
                json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "0"}}),
            ))
            .await;
            let answer = a.recv().await;
            assert_eq!(
                answer,
                json!({"jsonrpc": "2.0", "id": 0, "result": {
                    "protocolVersion": "2025-06-18",
                    "capabilities": {"tools": {"listChanged": false}},
                    "serverInfo": {"name": "drgnx", "version": crate::server::CRATE_VERSION},
                    "instructions": crate::server::INSTRUCTIONS,
                }}),
                "the handshake waited for the hub"
            );
            a.send(json!({"jsonrpc": "2.0", "method": INITIALIZED}))
                .await;
            a.send(call(1, "echo")).await;
            idle().await;
            assert_eq!(fake.echoes(), 0, "a call went to a hub that is not there");
            fake.set_hold(false);
            let answer = a.recv().await;
            assert_eq!(answer["id"], 1, "{answer}");
            assert_eq!(answer["result"]["content"][0]["text"], "ok", "{answer}");
            assert_eq!(fake.echoes(), 1);
            // the hub's own answer to the replayed `initialize` never reaches the agent
            a.send(req(2, "ping", json!({}))).await;
            assert_eq!(
                a.recv().await,
                json!({"jsonrpc": "2.0", "id": 2, "result": {}})
            );
        });
    }

    #[test]
    fn a_call_in_flight_at_the_drop_is_an_error_never_resent() {
        in_clock(async |clock| {
            let fake = Fake::new();
            let mut a = start(&clock, &fake, BridgeOpts::default());
            a.handshake().await;
            a.send(call(1, "slow")).await;
            until(&clock, "the hub has the call", || fake.slows() == 1).await;
            fake.drop_all();
            assert_eq!(
                a.recv().await,
                json!({"jsonrpc": "2.0", "id": 1, "result": {
                    "content": [{"type": "text", "text": WENT_AWAY}],
                    "isError": true,
                    "_meta": {(ERROR_META): {"code": "retry", "message": WENT_AWAY}},
                }})
            );
            until(&clock, "the bridge redialed", || fake.dials().len() == 2).await;
            a.send(call(2, "echo")).await;
            assert_eq!(a.recv().await["id"], 2);
            assert_eq!(fake.slows(), 1, "the call in flight was never sent again");
            // another request in flight is -32603
            a.send(req(3, "tools/call", json!({"name": "slow"}))).await;
            until(&clock, "the hub has the second call", || fake.slows() == 2).await;
            // queued behind the call, which the hub never answers
            a.send(req(4, "tools/list", json!({}))).await;
            // let the bridge forward the line to the hub
            idle().await;
            fake.drop_all();
            let mut answers = [a.recv().await, a.recv().await];
            answers.sort_by_key(|x| x["id"].as_i64());
            assert_eq!(answers[0]["result"]["isError"], true);
            assert_eq!(
                answers[1]["error"],
                json!({"code": INTERNAL_ERROR, "message": WENT_AWAY_ERROR})
            );
        });
    }

    #[test]
    fn a_call_while_away_waits_then_errors() {
        in_clock(async |clock| {
            let fake = Fake::new();
            let mut a = start(&clock, &fake, BridgeOpts::default());
            a.handshake().await;
            fake.set_up(false);
            fake.drop_all();
            until(&clock, "the bridge tried again", || fake.dials().len() >= 2).await;
            let t0 = stund::Instant::now();
            a.send(call(1, "echo")).await;
            a.send(req(2, "resources/list", json!({}))).await;
            assert_eq!(
                a.recv().await,
                json!({"jsonrpc": "2.0", "id": 1, "result": {
                    "content": [{"type": "text", "text": RESTARTING}],
                    "isError": true,
                    "_meta": {(ERROR_META): {"code": "retry", "message": RESTARTING}},
                }})
            );
            assert_eq!(
                a.recv().await,
                json!({"jsonrpc": "2.0", "id": 2, "error": {"code": INTERNAL_ERROR, "message": RESTARTING_ERROR}})
            );
            assert_eq!(t0.elapsed(), Duration::from_secs(10), "the wait is exact");
            assert_eq!(fake.echoes(), 0);
            // the hub back within the wait: the call goes through
            let back = fake.clone();
            let _up_in_3_s = saman::spawn("hub-back", async move {
                stund::sleep(Duration::from_secs(3)).await;
                back.set_up(true);
            });
            a.send(call(3, "echo")).await;
            let answer = a.recv().await;
            assert_eq!(answer["id"], 3, "{answer}");
            assert_eq!(answer["result"]["content"][0]["text"], "ok", "{answer}");
            assert_eq!(fake.echoes(), 1);
        });
    }

    /// The hub's prelude (an outside bridge's `hello` and `mcp/attach`) answers late: a dial is under way when
    /// `BridgeOpts::wait` passes. The call goes on waiting for that dial, and the hub answers it (the dial's own end is
    /// bounded by the connector: `kvedja::bridge::PRELUDE`). It is not told "restarting; retry" while the hub is
    /// about to answer.
    #[test]
    fn a_call_waits_past_the_wait_for_a_dial_that_is_under_way() {
        in_clock(async |clock| {
            let fake = Fake::new();
            fake.greeting_known();
            fake.set_hold(true);
            let opts = BridgeOpts::default();
            let mut a = start(&clock, &fake, opts);
            a.handshake().await;
            a.send(call(1, "echo")).await;
            idle().await;
            // the wait is over; the hub has not finished its prelude
            clock.advance(opts.wait + Duration::from_secs(1));
            idle().await;
            fake.set_hold(false);
            let answer = a.recv().await;
            assert_eq!(answer["id"], 1, "{answer}");
            assert_eq!(
                answer["result"]["content"][0]["text"], "ok",
                "the call was answered before the hub's prelude ended: {answer}"
            );
            assert_eq!(fake.echoes(), 1);
        });
    }

    /// The same wait, and the dial that is under way fails: the call is then told "restarting; retry" (the wait is
    /// the bound; a dial that ends is the event that lets the bridge answer).
    #[test]
    fn a_call_is_told_restarting_when_the_dial_under_way_fails_past_the_wait() {
        in_clock(async |clock| {
            let fake = Fake::new();
            fake.greeting_known();
            fake.set_hold(true);
            fake.set_up(false);
            let opts = BridgeOpts::default();
            let mut a = start(&clock, &fake, opts);
            a.handshake().await;
            a.send(call(1, "echo")).await;
            idle().await;
            clock.advance(opts.wait + Duration::from_secs(1));
            idle().await;
            fake.set_hold(false);
            assert_eq!(
                a.recv().await,
                json!({"jsonrpc": "2.0", "id": 1, "result": {
                    "content": [{"type": "text", "text": RESTARTING}],
                    "isError": true,
                    "_meta": {(ERROR_META): {"code": "retry", "message": RESTARTING}},
                }})
            );
            assert_eq!(fake.echoes(), 0);
        });
    }

    #[test]
    fn tools_list_from_the_cache_while_away() {
        in_clock(async |clock| {
            let fake = Fake::new();
            let mut a = start(&clock, &fake, BridgeOpts::default());
            a.handshake().await;
            a.send(req(1, "tools/list", json!({}))).await;
            let listed = a.recv().await;
            assert_eq!(listed["result"]["tools"].as_array().map(Vec::len), Some(2));
            fake.set_up(false);
            fake.drop_all();
            until(&clock, "the bridge tried again", || fake.dials().len() >= 2).await;
            let t0 = stund::Instant::now();
            a.send(req(2, "tools/list", json!({}))).await;
            let cached = a.recv().await;
            assert_eq!(cached["id"], 2);
            assert_eq!(cached["result"], listed["result"]);
            a.send(req(3, "ping", json!({}))).await;
            assert_eq!(
                a.recv().await,
                json!({"jsonrpc": "2.0", "id": 3, "result": {}})
            );
            assert_eq!(t0.elapsed(), Duration::ZERO, "answered at once");
        });
    }

    /// The bridge's own tool: `hub_status`, answering `live` whatever the hub does.
    struct Hubs;

    impl Local for Hubs {
        fn tools(&self) -> Vec<Value> {
            vec![
                json!({"name": "hub_status", "description": "d", "inputSchema": {"type": "object"}}),
            ]
        }

        fn call(&self, name: &str, _: &Value) -> Option<BoxFuture<'static, Value>> {
            (name == "hub_status").then(|| {
                Box::pin(async {
                    json!({"content": [{"type": "text", "text": "live"}], "isError": false})
                }) as BoxFuture<'static, Value>
            })
        }
    }

    // a local tool is in the list the agent gets, is never sent to the hub, and answers while the bridge dials and redials
    #[test]
    fn hub_tools_answer_while_the_bridge_redials() {
        in_clock(async |clock| {
            let fake = Fake::new();
            let (agent_end, bridge_end) = duplex(1 << 20);
            let (stdin, stdout) = split(bridge_end);
            let bridge = saman::spawn(
                "bridge",
                run_with(
                    fake.clone(),
                    stdin,
                    stdout,
                    BridgeOpts::default(),
                    Some(Arc::new(Hubs)),
                ),
            );
            let (r, w) = split(agent_end);
            let mut a = Agent {
                clock: clock.clone(),
                w,
                r: BufReader::new(r),
                bridge,
            };
            a.handshake().await;
            a.send(req(1, "tools/list", json!({}))).await;
            let listed = a.recv().await;
            let names: Vec<&str> = listed["result"]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|t| t["name"].as_str())
                .collect();
            assert!(
                names.contains(&"hub_status") && names.contains(&"echo"),
                "{names:?}"
            );
            // with the hub up, the call is the bridge's own
            a.send(call(2, "hub_status")).await;
            let answer = a.recv().await;
            assert_eq!(answer["result"]["content"][0]["text"], "live", "{answer}");
            // the hub gone and the bridge dialing: still answered at once, and the list from the cache holds it
            fake.set_up(false);
            fake.drop_all();
            until(&clock, "the bridge tried again", || fake.dials().len() >= 2).await;
            let t0 = stund::Instant::now();
            a.send(call(3, "hub_status")).await;
            let answer = a.recv().await;
            assert_eq!(answer["id"], 3, "{answer}");
            assert_eq!(answer["result"]["content"][0]["text"], "live", "{answer}");
            assert_eq!(t0.elapsed(), Duration::ZERO, "answered at once");
            a.send(req(4, "tools/list", json!({}))).await;
            let cached = a.recv().await;
            assert!(
                cached["result"]["tools"].to_string().contains("hub_status"),
                "{cached}"
            );
            assert_eq!(fake.echoes(), 0);
        });
    }

    #[test]
    fn list_changed_after_a_reconnect_with_other_tools() {
        in_clock(async |clock| {
            let fake = Fake::new();
            let mut a = start(&clock, &fake, BridgeOpts::default());
            a.handshake().await;
            a.send(req(1, "tools/list", json!({}))).await;
            a.recv().await;
            fake.set_tools(other_tools());
            fake.drop_all();
            assert_eq!(
                a.recv().await,
                json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"})
            );
            a.send(req(2, "tools/list", json!({}))).await;
            let listed = a.recv().await;
            assert_eq!(listed["result"]["tools"][1]["name"], "extra", "{listed}");
            // the same list after the next reconnect: nothing said
            fake.drop_all();
            until(&clock, "the bridge redialed", || fake.dials().len() == 3).await;
            a.send(req(3, "ping", json!({}))).await;
            assert_eq!(
                a.recv().await,
                json!({"jsonrpc": "2.0", "id": 3, "result": {}})
            );
        });
    }

    #[test]
    fn backoff_doubles_to_5s_and_gives_up() {
        in_clock(async |clock| {
            assert_eq!(
                next_backoff(Duration::from_secs(4), Duration::from_secs(5)),
                Duration::from_secs(5)
            );
            let fake = Fake::new();
            fake.set_up(false);
            let t0 = stund::Instant::now();
            let mut a = start(&clock, &fake, BridgeOpts::default());
            let end = drive(&clock, &mut a.bridge).await.expect("the bridge ends");
            assert!(matches!(end, BridgeEnd::GaveUp(_)), "{end:?}");
            assert_eq!(end.code(), 1);
            // the clock jumps to each timer: the schedule is exact
            assert_eq!(t0.elapsed(), Duration::from_secs(600));
            let dials = fake.dials();
            assert_eq!(dials[0] - t0, Duration::ZERO, "the first dial is at once");
            let gaps: Vec<u128> = dials.windows(2).map(|w| ms(w[1] - w[0])).collect();
            let want = [100, 200, 400, 800, 1600, 3200, 5000, 5000];
            assert!(gaps.len() > want.len(), "{gaps:?}");
            assert_eq!(gaps[..want.len()], want, "{gaps:?}");
            assert!(gaps.iter().all(|g| *g <= 5000), "{gaps:?}");
            let last = dials.last().expect("dials");
            assert_eq!(
                *last - t0,
                Duration::from_secs(600),
                "the last dial is at the limit"
            );
            drop(a.w);
        });
    }

    #[test]
    fn a_write_that_makes_no_progress_for_the_wait_drops_the_connection() {
        in_clock(async |clock| {
            let fake = Fake::new();
            fake.set_stall(true);
            let mut a = start(&clock, &fake, BridgeOpts::default());
            until(&clock, "the first dial", || fake.dials().len() == 1).await;
            // a line longer than the pipe's room: the write waits for a reader that never comes
            a.send(req(1, "ping", json!({"pad": "x".repeat(100)})))
                .await;
            until(&clock, "the bridge dialed again", || {
                fake.dials().len() == 2
            })
            .await;
            // the wait (10 s), then the redial's backoff (100 ms)
            assert_eq!(clock.elapsed(), Duration::from_millis(10_100));
        });
    }

    #[test]
    fn stdin_eof_ends_it() {
        in_clock(async |clock| {
            // a call in flight that the hub never answers
            let fake = Fake::new();
            let mut a = start(&clock, &fake, BridgeOpts::default());
            a.handshake().await;
            a.send(call(1, "slow")).await;
            until(&clock, "the hub has the call", || fake.slows() == 1).await;
            a.w.shutdown().await.expect("close stdin");
            let before = clock.elapsed();
            let end = drive(&clock, &mut a.bridge).await.expect("the bridge ends");
            assert_eq!(clock.elapsed(), before, "ends at once");
            assert_eq!(end, BridgeEnd::StdinClosed);
            assert_eq!(end.code(), 0);
            // away, with a request waiting
            let fake = Fake::new();
            fake.set_up(false);
            let mut a = start(&clock, &fake, BridgeOpts::default());
            a.send(call(1, "echo")).await;
            a.w.shutdown().await.expect("close stdin");
            let before = clock.elapsed();
            let end = drive(&clock, &mut a.bridge).await.expect("the bridge ends");
            assert_eq!(clock.elapsed(), before, "ends at once");
            assert_eq!(end, BridgeEnd::StdinClosed);
        });
    }

    #[test]
    fn a_line_over_the_limit_is_32600_on_its_id_and_the_bridge_goes_on() {
        in_clock(async |clock| {
            let fake = Fake::new();
            let opts = BridgeOpts {
                limits: Limits {
                    max_in: 200,
                    max_out: 1 << 20,
                },
                ..BridgeOpts::default()
            };
            let mut a = start(&clock, &fake, opts);
            a.handshake().await;
            let pad = "x".repeat(300);
            a.send(json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": {"name": "echo", "arguments": {"pad": pad}}}))
            .await;
            let answer = a.recv().await;
            assert_eq!(answer["id"], 7, "{answer}");
            assert_eq!(answer["error"]["code"], INVALID_REQUEST);
            // a long notification has no id: dropped, and the next request is answered
            a.send(json!({"jsonrpc": "2.0", "method": "notifications/x", "params": {"pad": pad}}))
                .await;
            a.send(req(8, "ping", json!({}))).await;
            assert_eq!(
                a.recv().await,
                json!({"jsonrpc": "2.0", "id": 8, "result": {}})
            );
            assert_eq!(fake.echoes(), 0);
        });
    }

    /// [14a] a hub line over the limit is answered on its id (a tool error the agent reads), and the connection stays:
    /// the next call is answered on the same socket, with no redial (it dropped the connection, and every call in
    /// flight with it, before)
    #[test]
    fn a_hub_line_over_the_limit_is_an_answer_on_its_id_and_the_connection_stays() {
        in_clock(async |clock| {
            let fake = Fake::new();
            let all: Vec<Box<dyn Tool<Ctx>>> = vec![Box::new(Echo), Box::new(Big)];
            fake.set_tools(Arc::from(all));
            let opts = BridgeOpts {
                limits: Limits {
                    max_in: 1 << 20,
                    max_out: 20_000,
                },
                ..BridgeOpts::default()
            };
            let mut a = start(&clock, &fake, opts);
            a.handshake().await;
            a.send(call(7, "big")).await;
            let answer = a.recv().await;
            assert_eq!(answer["id"], 7, "{answer}");
            let text = answer.to_string();
            assert!(
                text.len() < 2_000
                    && (answer.get("error").is_some() || answer["result"]["isError"] == true),
                "an error on the id, not the long text: {text}"
            );
            assert!(
                text.contains("too-large") || text.contains("bytes"),
                "it says what was too large: {text}"
            );
            a.send(call(8, "echo")).await;
            let next = a.recv().await;
            assert_eq!(next["id"], 8, "{next}");
            assert_eq!(fake.echoes(), 1);
            assert_eq!(fake.dials().len(), 1, "the connection was not dropped");
        });
    }

    #[test]
    fn a_tool_text_over_the_budget_is_cut_and_keeps_its_more_line() {
        let long = format!(
            "{}\nmore: cursor ab12\n",
            "x".repeat(AGENT_TEXT_BUDGET + 500)
        );
        let mut result = json!({"content": [{"type": "text", "text": long}], "isError": false});
        assert!(cut_texts(&mut result));
        let text = result["content"][0]["text"].as_str().unwrap();
        assert!(
            text.chars().count() < AGENT_TEXT_BUDGET + 300,
            "{}",
            text.len()
        );
        assert!(text.contains("[cut: 40000 of "), "{text}");
        assert!(text.ends_with("\nmore: cursor ab12"), "{text}");
        // a text inside the budget stays as it is
        let mut small = json!({"content": [{"type": "text", "text": "short"}]});
        assert!(!cut_texts(&mut small));
        assert_eq!(small["content"][0]["text"], "short");
    }

    #[test]
    fn the_id_of_a_line_cut_short() {
        let cases: [(&str, Option<Id>); 9] = [
            (
                r#"{"jsonrpc":"2.0","id":7,"method":"x","params":{"a":"#,
                Some(Id::Num(7)),
            ),
            (r#" { "id" : "a\"b" , "#, Some(Id::Str("a\"b".into()))),
            (
                r#"{"method":"x","params":{"id":3,"b":[1,{"c":"}"}]},"id":-2,"#,
                Some(Id::Num(-2)),
            ),
            (r#"{"params":{"id":3},"method":"x","pad":"xxxx"#, None),
            (r#"{"jsonrpc":"2.0","method":"x","params":{"a":"#, None),
            (r#"{"id":7"#, None),
            (r#"{"id":1.5,"#, None),
            (r#"{"id":null,"#, None),
            (r#"[{"id":1}"#, None),
        ];
        for (line, want) in cases {
            assert_eq!(id_in_prefix(line.as_bytes()), want, "{line}");
        }
    }

    #[test]
    fn each_tool_call_is_counted_with_its_op_and_whether_it_failed() {
        in_clock(async |clock| {
            let fake = Fake::new();
            let mut a = start(&clock, &fake, BridgeOpts::default());
            a.handshake().await;
            let calls = [
                ("echo", json!({"op": "read"})),
                ("nope", json!({})),
                ("echo", json!({"op": "rm -rf /"})),
            ];
            for (id, (name, args)) in calls.into_iter().enumerate() {
                let params = json!({"name": name, "arguments": args});
                a.send(req(id as i64 + 1, "tools/call", params)).await;
                a.recv().await;
            }
            let counted = saman::lock(&fake.hub).counted.clone();
            let want = [
                ("echo".to_owned(), Some("read".to_owned()), false),
                ("nope".to_owned(), None, true),
                ("echo".to_owned(), Some("?".to_owned()), false),
            ];
            assert_eq!(counted, want);
        });
    }
}
