//! A client of one language server: JSON-RPC over `Content-Length` frames. It asks and answers, and hears what the
//! server says on its way. It knows nothing of any language. Every wait has a deadline, every frame a cap, and the end of
//! the server's output (or a bad frame) fails every waiting request at once, with the reason.
//!
//! [`Client::new`] is for a caller that runs commands (the `lsp-command` start kind): each request of the server gets
//! null. [`Client::with`] is for an owner that keeps a server: its requests get true answers and its notices a queue.

use crate::notices::{Notice, Notices};
use crate::ready::{Readiness, Rule, State, step};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fmt;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufRead, AsyncRead, AsyncWrite, BufReader};
use tokio::sync::{mpsc, oneshot, watch};

/// The largest frame the client reads. A frame over it ends the connection (the server's answers are small).
pub const MAX_FRAME: usize = 16 << 20;
/// How many lines of what the server logged are kept.
const LOG_LINES: usize = 40;
/// How many notices are kept for a ready rule that is asked about after they came.
const HEARD: usize = 1024;
/// How many capabilities a server can have registered at one time.
const REGISTRATIONS: usize = 1024;
/// JSON-RPC's "method not found": the answer to a request that a client does not serve.
const NOT_SERVED: i64 = -32601;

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

/// Who a connection with a server works for: what the server may ask of it, and where its notices go.
pub struct Owner {
    /// The server's settings, as data: `workspace/configuration` reads its sections.
    pub settings: Value,
    pub notices: Arc<Notices>,
}

/// A capability that the server registered and did not take back.
#[derive(Clone, Debug, PartialEq)]
pub struct Registration {
    pub id: String,
    pub method: String,
    pub options: Value,
}

/// A request that was sent and waits for its answer ([`Client::answer`]).
pub struct Call {
    id: i64,
    what: String,
    answer: oneshot::Receiver<Result<Value, Failure>>,
}

impl Call {
    /// The request's id, for [`Client::cancel`].
    pub fn id(&self) -> i64 {
        self.id
    }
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

type Pending = Mutex<HashMap<i64, oneshot::Sender<Result<Value, Failure>>>>;

/// One frame from R: `None` at a clean end of input. Headers other than `Content-Length` are skipped; a length over MAX
/// is [`Failure::TooLarge`] before a byte of the body is read.
pub async fn read_frame<R: AsyncBufRead + Unpin>(
    r: &mut R,
    max: usize,
) -> Result<Option<Value>, Failure> {
    let Some(frame) = vor::frame::read(r, max).await.map_err(|e| match e {
        vor::frame::Error::Closed(why) => Failure::Closed(why),
        vor::frame::Error::TooLarge(n) => Failure::TooLarge(n),
        vor::frame::Error::Bad(why) => Failure::BadFrame(why),
    })?
    else {
        return Ok(None);
    };
    serde_json::from_slice(&frame.body)
        .map(Some)
        .map_err(|e| Failure::BadFrame(e.to_string()))
}

/// What the server said on the side.
#[derive(Default)]
struct Side {
    log: Vec<String>,
    /// The `language/status` types the server announced, in order.
    statuses: Vec<String>,
    /// The notices that a ready rule may read, the newest last.
    heard: VecDeque<Notice>,
    /// How many notices ever went into `heard`.
    count: u64,
    /// By id.
    registered: BTreeMap<String, Registration>,
}

/// One frame for the writer task: its body, and where the writer says how the write went, for a sender that waits.
type Frame = (Vec<u8>, Option<oneshot::Sender<Result<(), Failure>>>);

/// The end of the owner's queue with the end of the reader, however the reader ends.
struct EndNotices(Option<Arc<Notices>>);

impl Drop for EndNotices {
    fn drop(&mut self) {
        if let Some(notices) = &self.0 {
            notices.end();
        }
    }
}

/// A connection to a language server.
pub struct Client {
    /// The task that writes to the server: each frame goes out whole, one after another.
    writer: mpsc::UnboundedSender<Frame>,
    pending: Arc<Pending>,
    next: AtomicI64,
    side: Arc<Mutex<Side>>,
    owner: Option<Owner>,
    /// Set once the server's output ended or broke: the reason.
    closed: watch::Receiver<Option<Failure>>,
    /// Changes with each notice that goes into `Side::heard`.
    news: watch::Receiver<u64>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    saman::lock(m)
}

fn dropped() -> Failure {
    Failure::Closed("the connection dropped".into())
}

/// The value of SECTION in SETTINGS: a key, or a path of keys with dots. No section is all of them.
fn section(settings: &Value, section: Option<&str>) -> Value {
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

impl Client {
    /// A client over READER and WRITER (the server's stdout and stdin). A task reads frames until the end.
    pub fn new<R, W>(reader: R, writer: W) -> Arc<Client>
    where
        R: AsyncRead + Send + Unpin + 'static,
        W: AsyncWrite + Send + Unpin + 'static,
    {
        Client::start(reader, writer, None)
    }

    /// As [`Client::new`], for OWNER: the server's requests get its answers and its notices go into its queue.
    pub fn with<R, W>(reader: R, writer: W, owner: Owner) -> Arc<Client>
    where
        R: AsyncRead + Send + Unpin + 'static,
        W: AsyncWrite + Send + Unpin + 'static,
    {
        Client::start(reader, writer, Some(owner))
    }

    fn start<R, W>(reader: R, writer: W, owner: Option<Owner>) -> Arc<Client>
    where
        R: AsyncRead + Send + Unpin + 'static,
        W: AsyncWrite + Send + Unpin + 'static,
    {
        let pending: Arc<Pending> = Arc::new(Mutex::new(HashMap::new()));
        let (closed_tx, closed) = watch::channel(None);
        let (news_tx, news) = watch::channel(0);
        let (frames, mut queued) = mpsc::unbounded_channel::<Frame>();
        crate::clock::spawn("debug:lsp-writer", async move {
            let mut writer = writer;
            while let Some((body, done)) = queued.recv().await {
                let wrote = vor::frame::write(&mut writer, &[], &body)
                    .await
                    .map_err(|e| Failure::Closed(e.to_string()));
                if let Some(done) = done {
                    annall::done(done.send(wrote), "lsp write done");
                }
            }
        });
        let ended = EndNotices(owner.as_ref().map(|o| o.notices.clone()));
        let client = Arc::new(Client {
            writer: frames,
            pending: pending.clone(),
            next: AtomicI64::new(1),
            side: Arc::default(),
            owner,
            closed,
            news,
        });
        let weak = Arc::downgrade(&client);
        crate::clock::spawn("debug:lsp-reader", async move {
            let _ended = ended;
            let mut reader = BufReader::new(reader);
            let end = loop {
                match read_frame(&mut reader, MAX_FRAME).await {
                    Ok(Some(msg)) => {
                        let Some(client) = weak.upgrade() else { return };
                        if let Err(f) = client.dispatch(msg, &news_tx).await {
                            break f;
                        }
                    }
                    Ok(None) => break Failure::Closed("the server closed its output".into()),
                    Err(f) => break f,
                }
            };
            annall::done(closed_tx.send(Some(end.clone())), "closed_tx send");
            for (_, tx) in lock(&pending).drain() {
                annall::done(tx.send(Err(end.clone())), "tx send");
            }
        });
        client
    }

    async fn dispatch(&self, mut msg: Value, news: &watch::Sender<u64>) -> Result<(), Failure> {
        let id = msg.get("id").cloned();
        let method = msg.get("method").and_then(Value::as_str).map(str::to_owned);
        match (id, method) {
            // an answer
            (Some(id), None) => {
                let Some(id) = id.as_i64() else { return Ok(()) };
                let tx = lock(&self.pending).remove(&id);
                if let Some(tx) = tx {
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
                    annall::done(tx.send(r), "tx send");
                }
            }
            // a request of the server's: answered at once, so it never waits on us
            (Some(id), Some(method)) => {
                let served = match &self.owner {
                    None => Some(Value::Null),
                    Some(owner) => {
                        self.serve(owner, &method, msg.get("params").unwrap_or(&Value::Null))
                    }
                };
                let reply = match served {
                    Some(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
                    None => json!({"jsonrpc": "2.0", "id": id, "error": {
                        "code": NOT_SERVED, "message": format!("the client does not serve {method}")}}),
                };
                annall::done(self.send(&reply).await, "self send");
            }
            // a notification
            (None, Some(method)) => {
                let params = msg.get_mut("params").map(Value::take).unwrap_or_default();
                self.hear(Notice { method, params }, news)?;
            }
            (None, None) => {}
        }
        Ok(())
    }

    /// The answer to the server's request METHOD for OWNER; `None` for one that the client does not serve
    /// (`workspace/applyEdit` is one: only the caller of a change writes a file).
    fn serve(&self, owner: &Owner, method: &str, params: &Value) -> Option<Value> {
        match method {
            "workspace/configuration" => Some(Value::Array(
                list(params, "items")
                    .iter()
                    .map(|item| section(&owner.settings, text(item, "section")))
                    .collect(),
            )),
            "client/registerCapability" => {
                let mut side = lock(&self.side);
                for r in list(params, "registrations") {
                    let (Some(id), Some(method)) = (text(r, "id"), text(r, "method")) else {
                        continue;
                    };
                    if side.registered.len() < REGISTRATIONS || side.registered.contains_key(id) {
                        side.registered.insert(
                            id.to_owned(),
                            Registration {
                                id: id.to_owned(),
                                method: method.to_owned(),
                                options: r.get("registerOptions").cloned().unwrap_or_default(),
                            },
                        );
                    }
                }
                Some(Value::Null)
            }
            "client/unregisterCapability" => {
                let mut side = lock(&self.side);
                // the protocol spells the key this way
                for r in list(params, "unregisterations") {
                    if let Some(id) = text(r, "id") {
                        side.registered.remove(id);
                    }
                }
                Some(Value::Null)
            }
            // these ask for no data: null says "done" or "no choice"
            "window/workDoneProgress/create" | "window/showMessageRequest" => Some(Value::Null),
            m if m.starts_with("workspace/") && m.ends_with("/refresh") => Some(Value::Null),
            _ => None,
        }
    }

    /// NOTICE kept where it is read: the error texts, the ready rules and the owner's queue. None of them waits.
    fn hear(&self, notice: Notice, news: &watch::Sender<u64>) -> Result<(), Failure> {
        {
            let mut s = lock(&self.side);
            match notice.method.as_str() {
                "language/status" => {
                    if let Some(t) = text(&notice.params, "type")
                        && s.statuses.len() < 64
                    {
                        s.statuses.push(t.to_owned());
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
            if !notice.droppable() && notice.diagnosed().is_none() {
                if s.heard.len() >= HEARD {
                    s.heard.pop_front();
                }
                s.heard.push_back(notice.clone());
                s.count += 1;
                annall::done(news.send(s.count), "news send");
            }
        }
        let Some(owner) = &self.owner else {
            return Ok(());
        };
        if owner.notices.push(notice) {
            return Ok(());
        }
        Err(Failure::Closed(
            "the server sends more notices than the client can hold".into(),
        ))
    }

    /// MSG for the writer, with no wait for the write.
    fn post(&self, msg: &Value) {
        match serde_json::to_vec(msg) {
            Ok(body) => {
                annall::done(self.writer.send((body, None)), "lsp post");
            }
            Err(e) => {
                annall::done(Err::<(), _>(e), "lsp post");
            }
        }
    }

    async fn send(&self, msg: &Value) -> Result<(), Failure> {
        let body = serde_json::to_vec(msg).map_err(|e| Failure::BadFrame(e.to_string()))?;
        let (done, wrote) = oneshot::channel();
        self.writer
            .send((body, Some(done)))
            .map_err(|_| Failure::Closed("the writer to the server ended".into()))?;
        wrote
            .await
            .map_err(|_| Failure::Closed("the writer to the server ended".into()))?
    }

    /// METHOD with PARAMS, answered within WITHIN (WHAT names it in the deadline error).
    pub async fn request(
        &self,
        method: &str,
        params: Value,
        within: Duration,
    ) -> Result<Value, Failure> {
        self.request_named(method, method, params, within).await
    }

    async fn request_named(
        &self,
        what: &str,
        method: &str,
        params: Value,
        within: Duration,
    ) -> Result<Value, Failure> {
        let call = self.call_named(what, method, params).await?;
        self.answer(call, within).await
    }

    /// METHOD with PARAMS sent; [`Client::answer`] waits for what comes back.
    pub async fn call(&self, method: &str, params: Value) -> Result<Call, Failure> {
        self.call_named(method, method, params).await
    }

    async fn call_named(&self, what: &str, method: &str, params: Value) -> Result<Call, Failure> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        // insert first, then look at `closed`: the reader marks the client closed before it drains `pending`, so a
        // request is either refused here or drained there, never left to wait for its deadline
        lock(&self.pending).insert(id, tx);
        if let Some(f) = self.closed.borrow().clone() {
            lock(&self.pending).remove(&id);
            return Err(f);
        }
        let sent = self
            .send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await;
        if let Err(f) = sent {
            lock(&self.pending).remove(&id);
            return Err(f);
        }
        Ok(Call {
            id,
            what: what.to_owned(),
            answer: rx,
        })
    }

    /// The answer of CALL, within WITHIN (a one-shot limit: a server may answer nothing, and no event says so). A
    /// client with an owner also takes a request over its limit back from the server.
    pub async fn answer(&self, call: Call, within: Duration) -> Result<Value, Failure> {
        let Call { id, what, answer } = call;
        match crate::clock::timeout(within, answer).await {
            Ok(Ok(r)) => r,
            Ok(Err(_)) => Err(self.closed.borrow().clone().unwrap_or_else(dropped)),
            Err(_) => {
                lock(&self.pending).remove(&id);
                if self.owner.is_some() {
                    self.post_cancel(id);
                }
                Err(Failure::Deadline {
                    what,
                    secs: within.as_secs(),
                })
            }
        }
    }

    /// Takes the request ID back: its caller gets [`Failure::Cancelled`], and the server `$/cancelRequest`. A request
    /// that already has its answer stays as it is.
    pub fn cancel(&self, id: i64) {
        let Some(waiting) = lock(&self.pending).remove(&id) else {
            return;
        };
        annall::done(waiting.send(Err(Failure::Cancelled)), "tx send");
        self.post_cancel(id);
    }

    fn post_cancel(&self, id: i64) {
        self.post(&json!({"jsonrpc": "2.0", "method": "$/cancelRequest", "params": {"id": id}}));
    }

    /// The capabilities that the server registered, in the order of their ids.
    pub fn registrations(&self) -> Vec<Registration> {
        lock(&self.side).registered.values().cloned().collect()
    }

    /// `workspace/executeCommand` for COMMAND with PARAMS, answered within WITHIN: a deadline names COMMAND, not the method.
    pub async fn command(
        &self,
        command: &str,
        params: Value,
        within: Duration,
    ) -> Result<Value, Failure> {
        self.request_named(command, "workspace/executeCommand", params, within)
            .await
    }

    pub async fn notify(&self, method: &str, params: Value) -> Result<(), Failure> {
        self.send(&json!({"jsonrpc": "2.0", "method": method, "params": params}))
            .await
    }

    /// Waits until the server is ready by RULE, from all that it said since its start. Fails when the rule reads that
    /// the server cannot work, when its output ends first, or when WITHIN passes.
    pub async fn wait_ready(&self, rule: &Rule, within: Duration) -> Result<(), Failure> {
        let (mut news, mut closed) = (self.news.clone(), self.closed.clone());
        let wait = async {
            let (mut state, mut seen) = (State::new(rule), 0u64);
            loop {
                {
                    let side = lock(&self.side);
                    let first = side.count - side.heard.len() as u64;
                    let skip = seen.saturating_sub(first) as usize;
                    for notice in side.heard.iter().skip(skip) {
                        state = step(&state, notice);
                        if state.said_ready() {
                            return Ok(());
                        }
                    }
                    seen = side.count;
                }
                match state.readiness() {
                    Readiness::Ready => return Ok(()),
                    Readiness::Failed(why) => return Err(Failure::NotReady(why.to_string())),
                    Readiness::Loading => {}
                }
                if let Some(f) = closed.borrow().clone() {
                    return Err(f);
                }
                // a sender that is gone has said why in `closed`, which the next look reads
                let gone = tokio::select! {
                    r = news.changed() => r.is_err(),
                    c = closed.changed() => c.is_err(),
                };
                if gone {
                    return Err(closed.borrow().clone().unwrap_or_else(dropped));
                }
            }
        };
        match crate::clock::timeout(within, wait).await {
            Ok(r) => r,
            Err(_) => {
                let word = match rule {
                    Rule::Notification { ready, .. } => ready.first().and_then(Value::as_str),
                    _ => None,
                };
                Err(Failure::Deadline {
                    what: word.map_or_else(|| "the start".into(), |w| format!("the start ({w})")),
                    secs: within.as_secs(),
                })
            }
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
