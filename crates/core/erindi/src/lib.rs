//! erindi: the editor's async client of the hub (docs/develop/hub-client.md).
//!
//! One I/O task owns the connection, the table of calls and the bus cursors; the UI thread only queues a call (never
//! waits: a full queue is refused at once) and reads the link's state. The hub's own blocking client
//! (`ratatoskr::client`) is for the CLI; the editor never depends on it.
//!
//! - **Proof first.** Nothing but the `hello` is sent until the hub has proved that it holds the cap.
//! - **Calls** are typed: params go as the wire's type, the answer is decoded into the wire's type, and an answer that is
//!   not what the method says is a typed error. Each call ends exactly once: answered, timed out or lost.
//! - **Redial** doubles from 1 s to 30 s and gives up after 600 s ([`State::GaveUp`]); [`Hub::retry`] starts it again.
//! - **The bus**: [`Hub::follow`] subscribes with the kept cursors on every connection, before any queued call.
//! - **No hub**: `ratatoskr ensure` runs once, off the UI thread; the first frame never waits for it.

mod appears;
mod bus;
mod conn;
mod ensure;
mod io;
mod queue;
mod redial;
mod route;
mod state;
#[cfg(feature = "test-hooks")]
pub mod stub;

pub use redial::Redial;

/// Whether the call that failed with E reached the service that could not answer it: the `sent` of the hub's
/// `unavailable` data. None: the error says nothing about it. True: the outcome of a write is not known.
pub fn sent(e: &villa::Error) -> Option<bool> {
    std::error::Error::source(e)?
        .downcast_ref::<HubData>()?
        .0
        .get("sent")?
        .as_bool()
}

/// The `data` of the hub's error, kept as the source of a call's error.
#[derive(Debug)]
pub(crate) struct HubData(pub(crate) Value);

impl std::fmt::Display for HubData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the hub's error data")
    }
}

impl std::error::Error for HubData {}
pub use state::{CloseReason, DialFailure, State};
pub use straumr::{Cursor, Delivery, Reason, Resync, StoreId};

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot, watch};

/// How the link behaves.
#[derive(Clone, Debug)]
pub struct Opts {
    /// The bytes of calls queued or in flight at most; a call over it is refused ([`villa::Kind::Refused`]).
    pub queue_cap: usize,
    /// The delays between dials.
    pub redial: Redial,
    /// How long a dial or a handshake may take before it counts as stuck.
    pub stuck: Duration,
    /// The `ratatoskr` binary that starts a hub when none runs; None never starts one.
    pub ensure: Option<PathBuf>,
}

impl Default for Opts {
    fn default() -> Opts {
        Opts {
            queue_cap: 16 << 20,
            redial: Redial::default(),
            stuck: Duration::from_secs(10),
            ensure: None,
        }
    }
}

/// A call on its way to the I/O task.
pub(crate) struct Request {
    pub method: String,
    pub params: Value,
    pub deadline: Duration,
    pub bytes: usize,
    pub reply: oneshot::Sender<villa::Result<Value>>,
}

/// What the UI side tells the I/O task.
pub(crate) enum Cmd {
    Call(Request),
    Follow {
        stores: Vec<StoreId>,
        tx: mpsc::UnboundedSender<Delivery>,
    },
    Retry,
    Stop(CloseReason),
}

/// What both sides read: the state (written only by the I/O task), the byte budget and the closed flag.
pub(crate) struct Shared {
    pub state: watch::Sender<State>,
    pub bytes: queue::Bytes,
    pub closed: AtomicBool,
    /// How many times the I/O task dialled: what a wake of the idle link costs, for the rows that count it.
    pub dials: AtomicU64,
}

/// The link to the hub.
pub struct Hub {
    tx: mpsc::UnboundedSender<Cmd>,
    shared: Arc<Shared>,
    task: Option<saman::Task<()>>,
}

impl Hub {
    /// The link to the hub of ENV's data dir, dialling at once in the background. Returns without waiting for anything.
    pub fn open(
        b: &saman::Blocking,
        env: &runstav::paths::Env,
        opts: Opts,
        pool: &saman::Handle,
    ) -> Hub {
        Hub::open_at(runstav::paths::socket_path(b, env), opts, pool)
    }

    /// The link to the hub at SOCKET.
    pub fn open_at(socket: PathBuf, opts: Opts, pool: &saman::Handle) -> Hub {
        let machine = redial::Machine::new(opts.redial);
        let (state, _) = watch::channel(machine.state().clone());
        let shared = Arc::new(Shared {
            state,
            bytes: queue::Bytes::new(opts.queue_cap),
            closed: AtomicBool::new(false),
            dials: AtomicU64::new(0),
        });
        let (tx, rx) = mpsc::unbounded_channel();
        let io = io::Io::new(socket, opts, rx, Arc::clone(&shared), machine);
        let task = pool.spawn("erindi:io", io.run());
        Hub {
            tx,
            shared,
            task: Some(task),
        }
    }

    /// METHOD with PARAMS, answered as R within DEADLINE. The call is queued now (this never waits) and goes after the
    /// calls queued before it, once the connection is proven. The future ends exactly once: with the hub's answer decoded
    /// into R, or with a typed error ([`villa::Kind::Refused`]: the queue is full; `Unavailable`: no hub answers or the
    /// connection ended first; `Timeout`; the hub's own kind; `Internal`: the answer is not an R).
    pub fn call<P, R>(
        &self,
        method: &str,
        params: &P,
        deadline: Duration,
    ) -> impl Future<Output = villa::Result<R>> + Send + 'static
    where
        P: Serialize,
        R: DeserializeOwned + Send + 'static,
    {
        let queued = self.enqueue(method, params, deadline);
        async move {
            let value = queued?
                .await
                .map_err(|_| villa::Error::unavailable("the hub link ended before the answer"))??;
            serde_json::from_value::<R>(value).map_err(|e| {
                villa::Error::internal("the hub's answer is not what the method says")
                    .with_detail(e.to_string())
            })
        }
    }

    fn enqueue<P: Serialize>(
        &self,
        method: &str,
        params: &P,
        deadline: Duration,
    ) -> villa::Result<oneshot::Receiver<villa::Result<Value>>> {
        if self.shared.closed.load(Ordering::Acquire) {
            return Err(villa::Error::unavailable("the hub link is closed"));
        }
        let params = serde_json::to_value(params).map_err(|e| {
            villa::Error::invalid("the call's params cannot be encoded").with_detail(e.to_string())
        })?;
        let bytes = method.len() + params.to_string().len() + 64;
        if !self.shared.bytes.reserve(bytes) {
            return Err(villa::Error::refused(
                "too many calls wait for the hub: the queue is full",
            ));
        }
        let (reply, rx) = oneshot::channel();
        let request = Request {
            method: method.to_owned(),
            params,
            deadline,
            bytes,
            reply,
        };
        if self.tx.send(Cmd::Call(request)).is_err() {
            self.shared.bytes.release(bytes);
            return Err(villa::Error::unavailable("the hub link is closed"));
        }
        Ok(rx)
    }

    /// The changes of STORES, from now on: first one resync to the head (or the changes after the cursor the link kept),
    /// then each change in commit order. After a redial the link subscribes again from where it was.
    pub fn follow(&self, stores: &[&str]) -> mpsc::UnboundedReceiver<Delivery> {
        let (tx, rx) = mpsc::unbounded_channel();
        let stores = stores.iter().map(|s| StoreId::from(*s)).collect();
        if self.tx.send(Cmd::Follow { stores, tx }).is_err() {
            tracing::debug!("a follow on a closed hub link");
        }
        rx
    }

    /// How many times the link dialled since it opened. An idle link with no hub dials only when the OS says the socket
    /// came or the backoff's timer ends.
    pub fn dials(&self) -> u64 {
        self.shared.dials.load(Ordering::Relaxed)
    }

    /// The link's state now.
    pub fn state(&self) -> State {
        self.shared.state.borrow().clone()
    }

    /// A receiver that wakes at each change of the state.
    pub fn watch_state(&self) -> watch::Receiver<State> {
        self.shared.state.subscribe()
    }

    /// After the link gave up (or while it waits): dial again from the first delay.
    pub fn retry(&self) {
        saman::delivered(self.tx.send(Cmd::Retry), "erindi: retry");
    }

    /// Ends the link for good: every call in flight is lost, nothing dials again.
    pub fn stop(&self) {
        self.shared.closed.store(true, Ordering::Release);
        saman::delivered(self.tx.send(Cmd::Stop(CloseReason::ByUser)), "erindi: stop");
    }
}

impl Drop for Hub {
    fn drop(&mut self) {
        self.shared.closed.store(true, Ordering::Release);
        saman::delivered(
            self.tx.send(Cmd::Stop(CloseReason::AppExit)),
            "erindi: the editor is ending",
        );
        if let Some(task) = self.task.take() {
            task.detach("the I/O task ends the calls in flight, then ends itself");
        }
    }
}
