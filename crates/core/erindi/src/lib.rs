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
//! - **The bus**: [`Hub::heads`] (the newest head of each followed store, one wake for a burst) and [`Hub::follow`] (each
//!   delivery) subscribe with the kept cursors on every connection, before any queued call.
//! - **The editor channel**: on every connection `subscribe` follows `bus/subscribe`; the hub's requests to the editor
//!   (pair writes, the agents' settings tools) arrive typed at [`Hub::take_directed`].
//! - **The build check**: a hub of another build than [`Opts::commit`] is [`State::Mismatch`].
//! - **No hub**: `ratatoskr ensure` runs once, off the UI thread; the first frame never waits for it.

mod appears;
mod bus;
mod conn;
mod directed;
mod ensure;
mod io;
mod queue;
mod redial;
mod route;
mod state;
#[cfg(feature = "test-hooks")]
pub mod stub;

pub use bus::{Head, Heads};
pub use directed::{Arrived, Directed};
pub use redial::Redial;

/// The `data` of the hub's error E: what a refusal says beside its words. None: E is not the hub's, or has none.
pub fn data(e: &villa::Error) -> Option<&Value> {
    let of = std::error::Error::source(e)?.downcast_ref::<HubData>()?;
    Some(&of.0)
}

/// Whether the call that failed with E reached the service that could not answer it: the `sent` of the hub's
/// `unavailable` data. None: the error says nothing about it. True: the outcome of a write is not known.
pub fn sent(e: &villa::Error) -> Option<bool> {
    data(e)?.get("sent")?.as_bool()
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
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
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
    /// The editor session that `hello` carries: the hub's terminals draw on the connection that names it.
    pub session: Option<String>,
    /// The build commit of this editor. A hub of another commit is [`State::Mismatch`]; None (a dev build, a test) skips
    /// the check.
    pub commit: Option<String>,
    /// The requests of the editor channel that wait for the receiver at most; one more is dropped and counted
    /// ([`Hub::directed_dropped`]).
    pub directed_cap: usize,
}

impl Default for Opts {
    fn default() -> Opts {
        Opts {
            queue_cap: 16 << 20,
            redial: Redial::default(),
            stuck: Duration::from_secs(10),
            ensure: None,
            session: None,
            commit: None,
            directed_cap: 1024,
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
    /// The stores' heads are read from now on ([`Hub::heads`]).
    Heads {
        stores: Vec<StoreId>,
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
    /// The number of the last proven connection (0: none yet).
    pub connection: AtomicU64,
    /// The requests of the editor channel that the receiver did not take: the queue was full or the receiver was gone.
    pub directed_dropped: AtomicU64,
}

/// The link to the hub.
pub struct Hub {
    tx: mpsc::UnboundedSender<Cmd>,
    shared: Arc<Shared>,
    task: Option<saman::Task<()>>,
    /// The editor channel's receiver, until [`Hub::take_directed`] hands it out.
    directed: Mutex<Option<mpsc::Receiver<Arrived>>>,
    /// The heads of the followed stores (written only by the I/O task).
    heads: watch::Receiver<bus::HeadMap>,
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
            connection: AtomicU64::new(0),
            directed_dropped: AtomicU64::new(0),
        });
        let (tx, rx) = mpsc::unbounded_channel();
        let (directed_tx, directed_rx) = mpsc::channel(opts.directed_cap.max(1));
        let (heads_tx, heads) = watch::channel(bus::HeadMap::new());
        let io = io::Io::new(
            socket,
            opts,
            io::Ends {
                rx,
                directed: directed_tx,
                heads: heads_tx,
            },
            Arc::clone(&shared),
            machine,
        );
        let task = pool.spawn("erindi:io", io.run());
        Hub {
            tx,
            shared,
            task: Some(task),
            directed: Mutex::new(Some(directed_rx)),
            heads,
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
    ) -> impl Future<Output = villa::Result<R>> + Send + 'static + use<P, R>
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
        // the hub closes a connection that sends a longer line: the one call is refused here
        if bytes > runstav::line::MAX_CLIENT_LINE {
            return Err(villa::Error::refused(format!(
                "{method} is too large to send: {bytes} bytes, and the hub takes {}",
                runstav::line::MAX_CLIENT_LINE
            )));
        }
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

    /// The heads of STORES, from now on: each store's newest cursor and resync count, as one reader that wakes once for
    /// a burst of changes ([`Heads::changed`]). The link subscribes with the kept cursors on every connection.
    pub fn heads(&self, stores: &[&str]) -> Heads {
        let stores: Vec<StoreId> = stores.iter().map(|s| StoreId::from(*s)).collect();
        if self
            .tx
            .send(Cmd::Heads {
                stores: stores.clone(),
            })
            .is_err()
        {
            tracing::debug!("heads of a closed hub link");
        }
        Heads::new(self.heads.clone(), stores)
    }

    /// The hub's requests to the editor (pair writes, the agents' settings tools, the rest of the editor feed), in the
    /// order the hub sent them. Once: a second call is [`villa::Kind::Invalid`].
    pub fn take_directed(&self) -> villa::Result<mpsc::Receiver<Arrived>> {
        saman::lock(&self.directed)
            .take()
            .ok_or_else(|| villa::Error::invalid("the editor channel's receiver was taken already"))
    }

    /// How many requests of the editor channel were dropped because the receiver's queue was full or gone.
    pub fn directed_dropped(&self) -> u64 {
        self.shared.directed_dropped.load(Ordering::Relaxed)
    }

    /// How many times the link dialled since it opened. An idle link with no hub dials only when the OS says the socket
    /// came or the backoff's timer ends.
    pub fn dials(&self) -> u64 {
        self.shared.dials.load(Ordering::Relaxed)
    }

    /// The number of the last proven connection (0: none yet): it goes up with each new one, and it is set before the
    /// state says that the connection is ready. A question and its answer belong to one connection. A reader that keeps
    /// either compares this number, not the state: the link may be lost and ready again before the reader looks.
    pub fn connection(&self) -> u64 {
        self.shared.connection.load(Ordering::Acquire)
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
