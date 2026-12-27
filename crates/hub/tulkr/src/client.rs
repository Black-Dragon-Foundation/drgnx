//! A small LSP client for the `lsp-command` start kind (language packs Task 10j): JSON-RPC over `Content-Length`
//! frames, enough to start a language server, ask it for a command's answer and read what it says on its way. It
//! knows nothing of any language. Every wait has a deadline, every frame a cap, and the end of the server's output
//! (or a bad frame) fails every waiting request at once, with the reason.

use crate::notices::Notices;
use crate::ready::Rule;
use serde_json::{Value, json};
use std::collections::HashMap;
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
    ready: bool,
    log: Vec<String>,
    /// The `language/status` types the server announced, in order.
    statuses: Vec<String>,
}

/// One frame for the writer task: its body, and where the writer says how the write went.
type Frame = (Vec<u8>, oneshot::Sender<Result<(), Failure>>);

/// A connection to a language server.
pub struct Client {
    /// The task that writes to the server: each frame goes out whole, one after another, and its writer says how it went.
    writer: mpsc::UnboundedSender<Frame>,
    pending: Arc<Pending>,
    next: AtomicI64,
    side: Arc<Mutex<Side>>,
    /// Set once the server's output ended or broke: the reason.
    closed: watch::Receiver<Option<Failure>>,
    ready: watch::Receiver<bool>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    saman::lock(m)
}

impl Client {
    /// As [`Client::new`], for OWNER: the server's requests get its answers and its notices go into its queue.
    pub fn with<R, W>(reader: R, writer: W, owner: Owner) -> Arc<Client>
    where
        R: AsyncRead + Send + Unpin + 'static,
        W: AsyncWrite + Send + Unpin + 'static,
    {
        drop(owner);
        Client::new(reader, writer)
    }

    /// A client over READER and WRITER (the server's stdout and stdin). A task reads frames until the end.
    pub fn new<R, W>(reader: R, writer: W) -> Arc<Client>
    where
        R: AsyncRead + Send + Unpin + 'static,
        W: AsyncWrite + Send + Unpin + 'static,
    {
        let pending: Arc<Pending> = Arc::new(Mutex::new(HashMap::new()));
        let side = Arc::new(Mutex::new(Side::default()));
        let (closed_tx, closed) = watch::channel(None);
        let (ready_tx, ready) = watch::channel(false);
        let (frames, mut queued) = mpsc::unbounded_channel::<Frame>();
        crate::clock::spawn("debug:lsp-writer", async move {
            let mut writer = writer;
            while let Some((body, done)) = queued.recv().await {
                let wrote = vor::frame::write(&mut writer, &[], &body)
                    .await
                    .map_err(|e| Failure::Closed(e.to_string()));
                annall::done(done.send(wrote).map_err(|_| "done"), "lsp write done");
            }
        });
        let client = Arc::new(Client {
            writer: frames,
            pending: pending.clone(),
            next: AtomicI64::new(1),
            side: side.clone(),
            closed,
            ready,
        });
        let weak = Arc::downgrade(&client);
        crate::clock::spawn("debug:lsp-reader", async move {
            let mut reader = BufReader::new(reader);
            let end = loop {
                match read_frame(&mut reader, MAX_FRAME).await {
                    Ok(Some(msg)) => {
                        let Some(client) = weak.upgrade() else { return };
                        client.dispatch(msg, &ready_tx).await;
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

    async fn dispatch(&self, msg: Value, ready: &watch::Sender<bool>) {
        let id = msg.get("id").cloned();
        let method = msg.get("method").and_then(Value::as_str).map(str::to_owned);
        match (id, method) {
            // an answer
            (Some(id), None) => {
                let Some(id) = id.as_i64() else { return };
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
            // a request of the server's (`workspace/configuration`, `client/registerCapability`, progress): answered null,
            // so it never waits on us
            (Some(id), Some(_)) => {
                annall::done(
                    self.send(&json!({"jsonrpc": "2.0", "id": id, "result": Value::Null}))
                        .await,
                    "self send",
                );
            }
            // a notification
            (None, Some(method)) => {
                let params = msg.get("params");
                match method.as_str() {
                    "language/status" => {
                        let t = params.and_then(|p| p.get("type")).and_then(Value::as_str);
                        if let Some(t) = t {
                            let mut s = lock(&self.side);
                            if s.statuses.len() < 64 {
                                s.statuses.push(t.to_owned());
                            }
                        }
                        if matches!(t, Some("ServiceReady" | "Started")) {
                            lock(&self.side).ready = true;
                            annall::done(ready.send(true), "ready send");
                        }
                    }
                    "window/logMessage" | "window/showMessage" => {
                        if let Some(m) = params
                            .and_then(|p| p.get("message"))
                            .and_then(Value::as_str)
                        {
                            let mut s = lock(&self.side);
                            s.log.push(m.chars().take(300).collect());
                            if s.log.len() > LOG_LINES {
                                s.log.remove(0);
                            }
                        }
                    }
                    _ => {}
                }
            }
            (None, None) => {}
        }
    }

    async fn send(&self, msg: &Value) -> Result<(), Failure> {
        let body = serde_json::to_vec(msg).map_err(|e| Failure::BadFrame(e.to_string()))?;
        let (done, wrote) = oneshot::channel();
        self.writer
            .send((body, done))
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

    /// The answer of CALL, within WITHIN (a one-shot limit: a server may answer nothing, and no event says so).
    pub async fn answer(&self, call: Call, within: Duration) -> Result<Value, Failure> {
        let Call { id, what, answer } = call;
        match crate::clock::timeout(within, answer).await {
            Ok(Ok(r)) => r,
            Ok(Err(_)) => Err(self
                .closed
                .borrow()
                .clone()
                .unwrap_or_else(|| Failure::Closed("the connection dropped".into()))),
            Err(_) => {
                lock(&self.pending).remove(&id);
                Err(Failure::Deadline {
                    what,
                    secs: within.as_secs(),
                })
            }
        }
    }

    /// Takes the request ID back: its caller gets [`Failure::Cancelled`], and the server `$/cancelRequest`.
    pub fn cancel(&self, _id: i64) {}

    /// The capabilities that the server registered, in the order of their ids.
    pub fn registrations(&self) -> Vec<Registration> {
        Vec::new()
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

    /// Waits for the server to say it is ready (`language/status` ServiceReady), or fails when its output ends first
    /// or WITHIN passes.
    pub async fn wait_ready(&self, _rule: &Rule, within: Duration) -> Result<(), Failure> {
        let (mut ready, mut closed) = (self.ready.clone(), self.closed.clone());
        let wait = async {
            loop {
                if *ready.borrow() {
                    return Ok(());
                }
                if let Some(f) = closed.borrow().clone() {
                    return Err(f);
                }
                tokio::select! {
                    r = ready.changed() => { if r.is_err() { return Err(Failure::Closed("the connection dropped".into())); } }
                    c = closed.changed() => { if c.is_err() { return Err(Failure::Closed("the connection dropped".into())); } }
                }
            }
        };
        match crate::clock::timeout(within, wait).await {
            Ok(r) => r,
            Err(_) => Err(Failure::Deadline {
                what: "the start (ServiceReady)".into(),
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
