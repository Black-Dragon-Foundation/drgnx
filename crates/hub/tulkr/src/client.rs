//! A client of one language server: JSON-RPC over `Content-Length` frames. It asks and answers, and hears what the
//! server says on its way. It knows nothing of any language. Every frame has a cap and every queue a limit in bytes;
//! every wait of a caller has a deadline, the reader never waits for the writer, and the end of the server's output (or
//! a bad frame) fails every waiting request at once, with the reason.
//!
//! [`Client::new`] is for a caller that runs commands (the `lsp-command` start kind): each request of the server gets
//! null. [`Client::with`] is for an owner that keeps a server: its requests get true answers and it gets the notices.

use crate::notices::{self, Notice, Notices, Sink, Sizes};
use crate::ready::{Readiness, Rule, State, step};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufRead, AsyncRead, AsyncWrite, BufReader};
use tokio::sync::{Notify, mpsc, oneshot, watch};

/// The largest frame the client reads. A frame over it ends the connection (the server's answers are small).
pub const MAX_FRAME: usize = 16 << 20;
/// How many lines of what the server logged are kept.
const LOG_LINES: usize = 40;
/// How many statuses are kept, and how much of one.
const STATUSES: usize = 64;
const STATUS_CHARS: usize = 100;
/// JSON-RPC's "method not found": the answer to a request that a client does not serve.
const NOT_SERVED: i64 = -32601;
/// JSON-RPC's "invalid params": the answer to a request that asks for more than the client gives at once.
const TOO_MUCH: i64 = -32602;

/// What a connection holds at most.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Bytes that wait to be written. A server that does not read them loses the connection.
    pub outgoing_bytes: usize,
    /// The notices that wait for the owner, but diagnostics: how many, and their bytes.
    pub notices: usize,
    pub notice_bytes: usize,
    /// The bytes of the diagnostics that wait for the owner.
    pub diagnostic_bytes: usize,
    /// The capabilities that a server has registered at one time: how many, and their bytes.
    pub registrations: usize,
    pub registration_bytes: usize,
    /// The items of one `workspace/configuration`, and the bytes of its answer.
    pub configuration_items: usize,
    pub configuration_bytes: usize,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            outgoing_bytes: 4 * MAX_FRAME,
            notices: 4096,
            notice_bytes: 8 << 20,
            diagnostic_bytes: 32 << 20,
            registrations: 1024,
            registration_bytes: 1 << 20,
            configuration_items: 256,
            configuration_bytes: MAX_FRAME,
        }
    }
}

/// The value that the server's settings have for a section and for the file or folder of a scope (`scopeUri`), as
/// `workspace/configuration` asks. The reader of the connection calls it, so it never waits. An owner changes its
/// settings behind it and then says `workspace/didChangeConfiguration`.
pub type Settings = Box<dyn Fn(Option<&str>, Option<&str>) -> Value + Send + Sync>;

/// Who a connection with a server works for.
pub struct Owner {
    /// How this server says that it is ready.
    pub rule: Rule,
    pub settings: Settings,
    pub limits: Limits,
}

/// Why a request or the connection failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    /// The server's output ended (it exited or closed its stdout), or its input broke.
    Closed(String),
    /// A frame announced more than [`MAX_FRAME`] bytes (or a header block was over its cap).
    TooLarge(usize),
    /// A frame that is not a JSON-RPC message.
    BadFrame(String),
    /// No answer within the deadline.
    Deadline { what: String, secs: u64 },
    /// The server answered with an error.
    Server { code: i64, message: String },
    /// The caller took its request back ([`Client::cancel`]).
    Cancelled,
    /// The server said, in the words of its ready rule, that it cannot work.
    NotReady(String),
}

/// A capability that the server registered and did not take back.
#[derive(Clone, Debug, PartialEq)]
pub struct Registration {
    pub id: String,
    pub method: String,
    pub options: Value,
}

/// Whether the server is ready, as its rule reads all that it said.
#[derive(Clone, Debug, PartialEq)]
pub struct Status {
    /// Now.
    pub readiness: Readiness,
    /// It was ready at one time, whatever it said after.
    pub been_ready: bool,
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Failure::Closed(why) => write!(f, "the language server's connection ended: {why}"),
            Failure::TooLarge(n) => write!(
                f,
                "the language server sent a frame of {n} bytes, over the {MAX_FRAME}-byte cap"
            ),
            Failure::BadFrame(why) => write!(f, "the language server sent a bad frame: {why}"),
            Failure::Deadline { what, secs } => {
                write!(
                    f,
                    "the language server did not answer {what} within {secs} s"
                )
            }
            Failure::Server { code, message } => {
                write!(f, "the language server refused ({code}): {message}")
            }
            Failure::Cancelled => write!(f, "the request to the language server was cancelled"),
            Failure::NotReady(why) => {
                write!(f, "the language server says that it cannot work: {why}")
            }
        }
    }
}

fn dropped() -> Failure {
    Failure::Closed("the connection dropped".into())
}

fn flooded() -> Failure {
    Failure::Closed("the server sends more notices than the client can hold".into())
}

/// One frame from R: `None` at a clean end of input. Headers other than `Content-Length` are skipped; a length over MAX
/// is [`Failure::TooLarge`] before a byte of the body is read.
pub async fn read_frame<R: AsyncBufRead + Unpin>(
    r: &mut R,
    max: usize,
) -> Result<Option<Value>, Failure> {
    Ok(read_sized(r, max).await?.map(|(message, _)| message))
}

/// As [`read_frame`], with the bytes of the message.
async fn read_sized<R: AsyncBufRead + Unpin>(
    r: &mut R,
    max: usize,
) -> Result<Option<(Value, usize)>, Failure> {
    let Some(frame) = vor::frame::read(r, max).await.map_err(|e| match e {
        vor::frame::Error::Closed(why) => Failure::Closed(why),
        vor::frame::Error::TooLarge(n) => Failure::TooLarge(n),
        vor::frame::Error::Bad(why) => Failure::BadFrame(why),
    })?
    else {
        return Ok(None);
    };
    serde_json::from_slice(&frame.body)
        .map(|message| Some((message, frame.body.len())))
        .map_err(|e| Failure::BadFrame(e.to_string()))
}

/// What the client and its two tasks share. It holds no end of the writer's queue, so that the writer's task ends with
/// the client.
struct Link {
    pending: Mutex<HashMap<i64, oneshot::Sender<Result<Value, Failure>>>>,
    /// Set once the connection cannot be used: the first reason.
    closed: watch::Sender<Option<Failure>>,
    /// Ends the reader, for an end that it does not see by itself (a write that failed, a full queue, a dropped client).
    stop: Notify,
    /// The bytes that wait to be written.
    queued: AtomicUsize,
}

impl Link {
    /// The connection cannot be used, for WHY: every waiting request fails now.
    fn fail(&self, why: Failure) {
        self.closed.send_if_modified(|closed| {
            let first = closed.is_none();
            if first {
                *closed = Some(why);
            }
            first
        });
        self.stop.notify_one();
        let why = self.why();
        for (_, waiting) in lock(&self.pending).drain() {
            annall::done(waiting.send(Err(why.clone())), "tx send");
        }
    }

    fn why(&self) -> Failure {
        self.closed.borrow().clone().unwrap_or_else(dropped)
    }
}

/// Returns once the connection cannot be used.
async fn closed(rx: &mut watch::Receiver<Option<Failure>>) {
    while rx.borrow_and_update().is_none() {
        if rx.changed().await.is_err() {
            return;
        }
    }
}

/// What the server said on the side.
#[derive(Default)]
struct Side {
    log: Vec<String>,
    /// The `language/status` types the server announced, in order.
    statuses: Vec<String>,
    /// By id, each with its bytes.
    registered: BTreeMap<String, (Registration, usize)>,
    registered_bytes: usize,
}

/// One frame for the writer task: its body, and where the writer says how the write went, for a sender that waits.
type Frame = (Vec<u8>, Option<oneshot::Sender<Result<(), Failure>>>);

/// What only the reader of a connection writes.
struct Hearing {
    state: State,
    status: watch::Sender<Status>,
    /// The owner's queue.
    sink: Option<Sink>,
}

/// An answer to a request of the server's that is an error.
struct Refusal {
    code: i64,
    message: String,
}

/// A connection to a language server.
pub struct Client {
    /// The task that writes to the server: each frame goes out whole, one after another.
    writer: mpsc::UnboundedSender<Frame>,
    link: Arc<Link>,
    next: AtomicI64,
    side: Mutex<Side>,
    /// The owner's settings; none for a client of [`Client::new`].
    settings: Option<Settings>,
    limits: Limits,
    status: watch::Receiver<Status>,
    /// The first word of the rule that means ready, for the text of a deadline.
    ready_word: Option<String>,
}

impl Drop for Client {
    fn drop(&mut self) {
        self.link.fail(dropped());
    }
}

/// A request that waits for its answer. Dropped before the answer, it takes the request back: a client with an owner
/// also tells the server.
pub struct Call<'a> {
    client: &'a Client,
    id: i64,
    what: String,
    answer: oneshot::Receiver<Result<Value, Failure>>,
}

impl Call<'_> {
    /// The request's id, for [`Client::cancel`].
    pub fn id(&self) -> i64 {
        self.id
    }

    /// The answer, within WITHIN. The limit holds the write of the request and the answer together (a one-shot limit: a
    /// server may read nothing or answer nothing, and no event says so).
    pub async fn answer(mut self, within: Duration) -> Result<Value, Failure> {
        match crate::clock::timeout(within * 1000, &mut self.answer).await {
            Ok(Ok(r)) => r,
            Ok(Err(_)) => Err(self.client.link.why()),
            Err(_) => Err(Failure::Deadline {
                what: std::mem::take(&mut self.what),
                secs: within.as_secs(),
            }),
        }
    }
}

impl Drop for Call<'_> {
    fn drop(&mut self) {
        self.client.abandon(self.id);
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    saman::lock(m)
}

/// The value of SECTION in SETTINGS: a key, or a path of keys with dots. No section is all of them.
pub fn section(settings: &Value, section: Option<&str>) -> Value {
    let Some(name) = section.filter(|s| !s.is_empty()) else {
        return settings.clone();
    };
    settings
        .get(name)
        .or_else(|| name.split('.').try_fold(settings, |v, key| v.get(key)))
        .cloned()
        .unwrap_or(Value::Null)
}

/// The list under KEY of PARAMS.
fn list<'a>(params: &'a Value, key: &str) -> &'a [Value] {
    params
        .get(key)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn text<'a>(object: &'a Value, key: &str) -> Option<&'a str> {
    object.get(key).and_then(Value::as_str)
}

/// The bytes of VALUE on the wire.
fn size(value: &Value) -> usize {
    serde_json::to_vec(value).map_or(usize::MAX, |v| v.len())
}

/// Whether the owner must see that the server asked METHOD.
fn told(method: &str) -> bool {
    matches!(
        method,
        "client/registerCapability" | "client/unregisterCapability"
    ) && method.is_empty()
}

impl Client {
    /// A client over READER and WRITER (the server's stdout and stdin), for a server that says it is ready by RULE. A
    /// task reads frames until the end.
    pub fn new<R, W>(reader: R, writer: W, rule: Rule) -> Arc<Client>
    where
        R: AsyncRead + Send + Unpin + 'static,
        W: AsyncWrite + Send + Unpin + 'static,
    {
        Client::start(reader, writer, &rule, None, Limits::default(), None)
    }

    /// As [`Client::new`], for OWNER: the server's requests get its answers, and the notices are its to take.
    pub fn with<R, W>(reader: R, writer: W, owner: Owner) -> (Arc<Client>, Notices)
    where
        R: AsyncRead + Send + Unpin + 'static,
        W: AsyncWrite + Send + Unpin + 'static,
    {
        let Owner {
            rule,
            settings,
            limits,
        } = owner;
        let (sink, notices) = notices::queue(Sizes {
            notices: limits.notices,
            notice_bytes: usize::MAX,
            diagnostic_bytes: usize::MAX,
        });
        let client = Client::start(reader, writer, &rule, Some(settings), limits, Some(sink));
        (client, notices)
    }

    fn start<R, W>(
        reader: R,
        writer: W,
        rule: &Rule,
        settings: Option<Settings>,
        limits: Limits,
        sink: Option<Sink>,
    ) -> Arc<Client>
    where
        R: AsyncRead + Send + Unpin + 'static,
        W: AsyncWrite + Send + Unpin + 'static,
    {
        let link = Arc::new(Link {
            pending: Mutex::default(),
            closed: watch::Sender::new(None),
            stop: Notify::new(),
            queued: AtomicUsize::new(0),
        });
        let state = State::new(rule);
        let readiness = state.readiness();
        let (status_tx, status) = watch::channel(Status {
            been_ready: matches!(readiness, Readiness::Ready { .. }),
            readiness,
        });
        let ready_word = match rule {
            Rule::Notification { ready, .. } => {
                ready.first().and_then(Value::as_str).map(str::to_owned)
            }
            _ => None,
        };
        let (frames, queued) = mpsc::unbounded_channel::<Frame>();
        crate::clock::spawn("debug:lsp-writer", write(link.clone(), writer, queued));
        let client = Arc::new(Client {
            writer: frames,
            link: link.clone(),
            next: AtomicI64::new(1),
            side: Mutex::default(),
            settings,
            limits: Limits {
                registrations: usize::MAX,
                registration_bytes: usize::MAX,
                configuration_items: usize::MAX,
                configuration_bytes: usize::MAX,
                ..limits
            },
            status,
            ready_word,
        });
        let weak = Arc::downgrade(&client);
        let mut hearing = Hearing {
            state,
            status: status_tx,
            sink,
        };
        crate::clock::spawn("debug:lsp-reader", async move {
            let mut reader = BufReader::new(reader);
            let end = loop {
                let read = tokio::select! {
                    read = read_sized(&mut reader, MAX_FRAME) => read,
                    () = link.stop.notified() => return,
                };
                match read {
                    Ok(Some((message, bytes))) => {
                        let Some(client) = weak.upgrade() else { return };
                        if let Err(f) = client.dispatch(message, bytes, &mut hearing) {
                            break f;
                        }
                    }
                    Ok(None) => break Failure::Closed("the server closed its output".into()),
                    Err(f) => break f,
                }
            };
            link.fail(end);
        });
        client
    }

    /// One message of the server's. Nothing here waits: what goes back is only queued.
    fn dispatch(&self, mut msg: Value, bytes: usize, hearing: &mut Hearing) -> Result<(), Failure> {
        let id = msg.get("id").cloned();
        let method = msg.get("method").and_then(Value::as_str).map(str::to_owned);
        match (id, method) {
            // an answer
            (Some(id), None) => {
                let Some(id) = id.as_i64() else { return Ok(()) };
                let waiting = lock(&self.link.pending).remove(&id);
                if let Some(waiting) = waiting {
                    let r = match msg.get("error") {
                        Some(e) => Err(Failure::Server {
                            code: e.get("code").and_then(Value::as_i64).unwrap_or(0),
                            message: e
                                .get("message")
                                .and_then(Value::as_str)
                                .unwrap_or("no message")
                                .chars()
                                .take(500)
                                .collect(),
                        }),
                        None => Ok(msg.get("result").cloned().unwrap_or(Value::Null)),
                    };
                    annall::done(waiting.send(r), "tx send");
                }
            }
            // a request of the server's
            (Some(id), Some(method)) => {
                let served = match &self.settings {
                    None => Ok(Value::Null),
                    Some(settings) => {
                        self.serve(settings, &method, msg.get("params").unwrap_or(&Value::Null))
                    }
                };
                if served.is_ok()
                    && told(&method)
                    && let Some(sink) = &hearing.sink
                    && !sink.tell(&method)
                {
                    return Err(flooded());
                }
                let reply = match served {
                    Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
                    Err(Refusal { code, message }) => json!({"jsonrpc": "2.0", "id": id,
                        "error": {"code": code, "message": message}}),
                };
                self.enqueue(&reply, None)?;
            }
            // a notification
            (None, Some(method)) => {
                let params = msg.get_mut("params").map(Value::take).unwrap_or_default();
                self.hear(Notice { method, params }, bytes, hearing)?;
            }
            (None, None) => {}
        }
        Ok(())
    }

    /// The answer to the server's request METHOD for an owner. `workspace/applyEdit` is not served: only the caller of a
    /// change writes a file.
    fn serve(&self, settings: &Settings, method: &str, params: &Value) -> Result<Value, Refusal> {
        match method {
            "workspace/configuration" => self.configuration(settings, list(params, "items")),
            "client/registerCapability" => {
                self.register(list(params, "registrations"));
                Ok(Value::Null)
            }
            "client/unregisterCapability" => {
                let mut side = lock(&self.side);
                // the protocol spells the key this way
                for r in list(params, "unregisterations") {
                    if let Some((_, bytes)) =
                        text(r, "id").and_then(|id| side.registered.remove(id))
                    {
                        side.registered_bytes -= bytes;
                    }
                }
                Ok(Value::Null)
            }
            // these ask for no data: null says "done" or "no choice"
            "window/workDoneProgress/create" | "window/showMessageRequest" => Ok(Value::Null),
            m if told(m) => Ok(Value::Null),
            _ => Err(Refusal {
                code: NOT_SERVED,
                message: format!("the client does not serve {method}"),
            }),
        }
    }

    /// One value for each of ITEMS, within the limits.
    fn configuration(&self, settings: &Settings, items: &[Value]) -> Result<Value, Refusal> {
        let refused = || Refusal {
            code: TOO_MUCH,
            message: "more settings than the client gives at once".into(),
        };
        if items.len() > self.limits.configuration_items {
            return Err(refused());
        }
        let mut bytes = 0usize;
        let mut values = Vec::with_capacity(items.len());
        for item in items {
            let value = settings(text(item, "section"), None);
            bytes = bytes.saturating_add(size(&value));
            if bytes > self.limits.configuration_bytes {
                return Err(refused());
            }
            values.push(value);
        }
        Ok(Value::Array(values))
    }

    /// REGISTRATIONS kept, within the limits.
    fn register(&self, registrations: &[Value]) {
        let mut side = lock(&self.side);
        for r in registrations {
            let (Some(id), Some(method)) = (text(r, "id"), text(r, "method")) else {
                continue;
            };
            let bytes = size(r);
            let old = side.registered.remove(id).map_or(0, |(_, bytes)| bytes);
            side.registered_bytes -= old;
            if side.registered.len() >= self.limits.registrations
                || side.registered_bytes.saturating_add(bytes) > self.limits.registration_bytes
            {
                let method: String = method.chars().take(STATUS_CHARS).collect();
                tracing::warn!(
                    method,
                    "a language server registered more than the client keeps; this one is not kept"
                );
                continue;
            }
            side.registered_bytes += bytes;
            let registration = Registration {
                id: id.to_owned(),
                method: method.to_owned(),
                options: r.get("registerOptions").cloned().unwrap_or_default(),
            };
            side.registered.insert(id.to_owned(), (registration, bytes));
        }
    }

    /// NOTICE kept where it is read: the error texts, the ready rule and the owner's queue.
    fn hear(&self, notice: Notice, bytes: usize, hearing: &mut Hearing) -> Result<(), Failure> {
        {
            let mut s = lock(&self.side);
            match notice.method.as_str() {
                "language/status" => {
                    if let Some(t) = text(&notice.params, "type")
                        && s.statuses.len() < STATUSES
                    {
                        s.statuses.push(t.chars().take(STATUS_CHARS).collect());
                    }
                }
                "window/logMessage" | "window/showMessage" => {
                    if let Some(m) = text(&notice.params, "message") {
                        s.log.push(m.chars().take(300).collect());
                        if s.log.len() > LOG_LINES {
                            s.log.remove(0);
                        }
                    }
                }
                _ => {}
            }
        }
        hearing.state = step(&hearing.state, &notice);
        let readiness = hearing.state.readiness();
        hearing.status.send_if_modified(|status| {
            if status.readiness == readiness || status.been_ready {
                return false;
            }
            status.been_ready |= matches!(readiness, Readiness::Ready { .. });
            status.readiness = readiness;
            true
        });
        if let Some(sink) = &hearing.sink
            && !sink.push(notice, bytes)
        {
            return Err(flooded());
        }
        Ok(())
    }

    /// MSG for the writer, with no wait. DONE hears how the write went.
    fn enqueue(
        &self,
        msg: &Value,
        done: Option<oneshot::Sender<Result<(), Failure>>>,
    ) -> Result<(), Failure> {
        if let Some(f) = self.ended() {
            return Err(f);
        }
        let body = serde_json::to_vec(msg).map_err(|e| Failure::BadFrame(e.to_string()))?;
        let bytes = body.len();
        let waiting = self.link.queued.fetch_add(bytes, Ordering::Relaxed);
        if waiting.saturating_add(bytes) == usize::MAX {
            let why = Failure::Closed("the server does not read what the client sends".into());
            self.link.fail(why.clone());
            return Err(why);
        }
        self.writer
            .send((body, done))
            .map_err(|_| Failure::Closed("the writer to the server ended".into()))
    }

    /// METHOD with PARAMS, answered within WITHIN (WHAT names it in the deadline error).
    pub async fn request(
        &self,
        method: &str,
        params: Value,
        within: Duration,
    ) -> Result<Value, Failure> {
        self.call(method, params)?.answer(within).await
    }

    /// METHOD with PARAMS queued for the server; [`Call::answer`] waits for what comes back.
    pub fn call(&self, method: &str, params: Value) -> Result<Call<'_>, Failure> {
        self.call_named(method, method, params)
    }

    fn call_named(&self, what: &str, method: &str, params: Value) -> Result<Call<'_>, Failure> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        // insert first, then queue (which looks at `closed`): the connection is marked closed before `pending` is
        // drained, so a request is either refused here or drained there, never left to wait for its deadline
        lock(&self.link.pending).insert(id, tx);
        let request = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        if let Err(f) = self.enqueue(&request, None) {
            lock(&self.link.pending).remove(&id);
            return Err(f);
        }
        Ok(Call {
            client: self,
            id,
            what: what.to_owned(),
            answer: rx,
        })
    }

    /// Takes the request ID back: its caller gets [`Failure::Cancelled`], and the server `$/cancelRequest`. A request
    /// that already has its answer stays as it is.
    pub fn cancel(&self, id: i64) {
        let Some(waiting) = lock(&self.link.pending).remove(&id) else {
            return;
        };
        annall::done(waiting.send(Err(Failure::Cancelled)), "tx send");
        self.post_cancel(id);
    }

    /// The caller of request ID went away, or its limit passed.
    fn abandon(&self, id: i64) {
        lock(&self.link.pending).remove(&id);
    }

    fn post_cancel(&self, id: i64) {
        let cancel = json!({"jsonrpc": "2.0", "method": "$/cancelRequest", "params": {"id": id}});
        annall::done(self.enqueue(&cancel, None), "lsp cancel");
    }

    /// The capabilities that the server registered, in the order of their ids.
    pub fn registrations(&self) -> Vec<Registration> {
        lock(&self.side)
            .registered
            .values()
            .map(|(registration, _)| registration.clone())
            .collect()
    }

    /// `workspace/executeCommand` for COMMAND with PARAMS, answered within WITHIN: a deadline names COMMAND, not the method.
    pub async fn command(
        &self,
        command: &str,
        params: Value,
        within: Duration,
    ) -> Result<Value, Failure> {
        self.call_named(command, "workspace/executeCommand", params)?
            .answer(within)
            .await
    }

    /// The notification METHOD with PARAMS, written within WITHIN (a one-shot limit: a server may read nothing). One
    /// that is over its limit can still reach the server.
    pub async fn notify(
        &self,
        method: &str,
        params: Value,
        within: Duration,
    ) -> Result<(), Failure> {
        let (done, wrote) = oneshot::channel();
        self.enqueue(
            &json!({"jsonrpc": "2.0", "method": method, "params": params}),
            Some(done),
        )?;
        match crate::clock::timeout(within, wrote).await {
            Ok(Ok(r)) => r,
            Ok(Err(_)) => Err(self.link.why()),
            Err(_) => Err(Failure::Deadline {
                what: method.to_owned(),
                secs: within.as_secs(),
            }),
        }
    }

    /// Why the connection ended; `None` while it can be used.
    pub fn ended(&self) -> Option<Failure> {
        self.link.closed.borrow().clone()
    }

    /// Whether the server is ready, now and at each change.
    pub fn status(&self) -> watch::Receiver<Status> {
        self.status.clone()
    }

    /// Waits until the server is ready now. The answer says whether the server proved it ([`Readiness::Ready`]).
    pub async fn wait_ready(&self, within: Duration) -> Result<Readiness, Failure> {
        self.wait_status(within, |status| match &status.readiness {
            Readiness::Ready { .. } => Some(Ok(status.readiness.clone())),
            Readiness::Failed(why) => Some(Err(Failure::NotReady(why.to_string()))),
            Readiness::Loading => None,
        })
        .await
    }

    /// Waits until the server has been ready one time, whatever it said after. For a caller whose server says more
    /// words after its word of ready, and whose work needs only the start: the debugger.
    pub async fn wait_first_ready(&self, within: Duration) -> Result<(), Failure> {
        self.wait_status(within, |status| {
            if status.been_ready {
                return Some(Ok(()));
            }
            match &status.readiness {
                Readiness::Failed(why) => Some(Err(Failure::NotReady(why.to_string()))),
                _ => None,
            }
        })
        .await
    }

    /// Waits until READ has an answer for the status, the connection ends, or WITHIN passes.
    async fn wait_status<T>(
        &self,
        within: Duration,
        read: impl Fn(&Status) -> Option<Result<T, Failure>>,
    ) -> Result<T, Failure> {
        let (mut status, mut ended) = (self.status.clone(), self.link.closed.subscribe());
        let wait = async {
            loop {
                let now = read(&status.borrow_and_update());
                if let Some(answer) = now {
                    return answer;
                }
                if let Some(f) = self.ended() {
                    return Err(f);
                }
                tokio::select! {
                    changed = status.changed() => {
                        if changed.is_err() {
                            // the reader is gone: it said why before it went
                            closed(&mut ended).await;
                            return Err(self.link.why());
                        }
                    }
                    () = closed(&mut ended) => {}
                }
            }
        };
        match crate::clock::timeout(within, wait).await {
            Ok(r) => r,
            Err(_) => Err(Failure::Deadline {
                what: self
                    .ready_word
                    .as_ref()
                    .map_or_else(|| "the start".into(), |w| format!("the start ({w})")),
                secs: within.as_secs(),
            }),
        }
    }

    /// The `language/status` types the server has announced so far (for an error message).
    pub fn statuses(&self) -> Vec<String> {
        lock(&self.side).statuses.clone()
    }

    /// What the server logged last, newest last (for an error message).
    pub fn log_tail(&self) -> Vec<String> {
        lock(&self.side).log.clone()
    }
}

/// The writer of a connection: each frame whole, in order, until the queue or the connection ends.
async fn write<W: AsyncWrite + Send + Unpin>(
    link: Arc<Link>,
    mut writer: W,
    mut queued: mpsc::UnboundedReceiver<Frame>,
) {
    let mut ended = link.closed.subscribe();
    loop {
        let frame = tokio::select! {
            frame = queued.recv() => frame,
            () = closed(&mut ended) => None,
        };
        let Some((body, done)) = frame else { return };
        let wrote = tokio::select! {
            wrote = vor::frame::write(&mut writer, &[], &body) => wrote,
            () = closed(&mut ended) => return,
        };
        link.queued.fetch_sub(body.len(), Ordering::Relaxed);
        let wrote = wrote.map_err(|e| Failure::Closed(e.to_string()));
        if let Err(f) = &wrote {
            link.fail(f.clone());
        }
        let broken = wrote.is_err();
        if let Some(done) = done {
            annall::done(done.send(wrote), "lsp write done");
        }
        if broken {
            return;
        }
    }
}
