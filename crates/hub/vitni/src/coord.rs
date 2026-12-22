//! The hub's writer of work.db (docs/develop/coordination.md, "Who writes what"): norn's store and what its writes
//! wake ([`Writer`], [`Signals`]), and the `tx` row a write gets from its caller ([`tx_meta`]).  The `coord/*` methods
//! that write through it stay in `ratatoskr`'s `coord`; the jobs (`leidangr`) write through it too.
//!
//! - **Errors:** a writer's error as a method answers it ([`fail`]): a file that is not ready is `internal` with its
//!   text; a newer one is `schema`; a busy one `internal` "work.db is busy; retry"; a writer's refusal
//!   `invalid-params` with its text.
//! - **One writer:** the hub. A `tx` row's actor comes from the connection ([`tx_meta`]); no param names a writer.

use mimir::BoxFuture;
use norn::store::{CoordDb, CoordError, WTx};
use runstav::registry::Class;
use runstav::wire::{Error, ErrorCode};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use stofn::caller::Caller;
use tokio::sync::Notify;
use urdr::graph::{Class as TxClass, TxMeta};

/// How often work.db's schema is read (read-only while it is newer); the hub's tick that steps the entity embedder
/// too (`ratatoskr::server`).
pub const SCHEMA_TICK: Duration = Duration::from_secs(2);

/// The `events` broadcast's pace.
pub const PACE: Duration = Duration::from_millis(250);
/// The most event rows one `events` event carries.
pub const EVENTS_BATCH: u64 = 200;

/// The commit counter of [`Signals`] (a `watch` sender made with a default).
struct Commits(tokio::sync::watch::Sender<u64>);

impl Default for Commits {
    fn default() -> Commits {
        Commits(tokio::sync::watch::channel(0).0)
    }
}

/// What a write wakes, and the writes counted for `status`.
#[derive(Default)]
pub struct Signals {
    events: Notify,
    /// Counts the commits that may change what a reader of the graph sees: [`Signals::wrote`] and
    /// [`Signals::events_soon`] (another process's write) bump it. Many readers wake on it ([`Signals::watch_commits`]);
    /// the `Notify`s above wake one reader each.
    commits: Commits,
    /// A message may be waiting for a hub session (delivery, Task 24).
    pub deliver: Notify,
    writes: AtomicU64,
    /// A write the record views may follow (`ratatoskr::records::follow`).
    pub records: Notify,
    /// A write the Work map may follow: asks, specs, plans, tasks, worktree bases, cards (`ratatoskr::work::map::run`).
    pub map: Notify,
    /// A write or a closed step the trails may follow (`ratatoskr::work::trail::run`).
    pub trail: Notify,
    /// What the proposal tools ask of the records (set once the hub's front is built).
    pub records_tool: std::sync::OnceLock<RecordsTool>,
    /// The hub's change bus (set once the front is built): what may change an answer is a change of the stores `records`
    /// (a card settled, a grant, a matrix override), `settings` (what is in effect) or `presence` (the away flag), which
    /// [`Signals::follow_answers`] follows.
    pub bus: std::sync::OnceLock<straumr::Bus>,
}

/// The conflict tools' door into the records: the conflicted record's ID, `None` to read it or `Some(keep_file)` to
/// resolve it, and the session asking (always an agent: the user resolves through `records/resolve`); the answer is the
/// tool's text.
pub type RecordsTool = Arc<
    dyn Fn(String, Option<bool>, Option<String>) -> BoxFuture<'static, Result<String, String>>
        + Send
        + Sync,
>;

impl Signals {
    /// A transaction of the front's methods committed: counted, and its events go out.
    pub fn wrote(&self) {
        self.writes.fetch_add(1, Ordering::Relaxed);
        self.outside();
    }

    /// The graph has a new version: this hub's own commit ([`Signals::wrote`], which also counts it), or a commit of any
    /// process that the folder watch found (`urdr::graph::WriterHandle::moved`). Every reader that looks at the graph
    /// looks again; none is counted as a write of this hub.
    pub fn outside(&self) {
        self.records.notify_one();
        self.map.notify_one();
        self.trail.notify_one();
        self.deliver.notify_one();
        self.events_soon();
    }

    /// New `event` rows may be there: the broadcaster looks (once, however often it is woken meanwhile).
    pub fn events_soon(&self) {
        self.commits.0.send_modify(|n| *n += 1);
        self.events.notify_one();
    }

    /// A receiver that wakes at each commit of the graph that a reader may look at ([`Signals::wrote`], and another
    /// process's write that [`Signals::events_soon`] was told of).
    pub fn watch_commits(&self) -> tokio::sync::watch::Receiver<u64> {
        self.commits.0.subscribe()
    }

    /// Until [`Signals::events_soon`] was called (at once when it was since the last wait): the broadcaster's wait.
    pub async fn events_wanted(&self) {
        self.events.notified().await;
    }

    /// A message may be waiting for a hub session: the delivery looks (coalesced).
    pub fn notify_soon(&self) {
        self.deliver.notify_one();
    }

    /// A subscription, from now on, to every change that may change what the user answered: a write to the records (a card
    /// settled, a grant made or revoked, a plan's or a project's matrix override), the settings in effect, or the away
    /// flag.  Every web proxy and grant asker reads again on each (`einherjar::web`).  Without a bus (a test's signals) it
    /// follows nothing.
    pub fn follow_answers(&self) -> straumr::Subscription {
        let Some(bus) = self.bus.get() else {
            // no bus: a bus of its own that nothing publishes on, so the subscription waits for ever
            return straumr::Bus::new(straumr::Limits::default()).subscribe([]);
        };
        // from the heads as they are: no resync to read an answer that was read already.  A store whose owner has not
        // registered yet (work.db's writer opens on its own thread; presence publishes at its first change) is followed
        // from its start: its first delivery is a resync, which reads again, and no later change is missed.
        let cursors = ANSWERS.map(|name| {
            let store = straumr::StoreId::from(name);
            bus.head(&store)
                .unwrap_or_else(|| straumr::Cursor::start(store))
        });
        bus.subscribe(cursors)
    }

    /// How far the stores [`Signals::follow_answers`] follows have come: the sum of their versions now.  A reader that
    /// reports [`answers_seen`] of its subscription has read the stores at this point or later once it is at least this.
    pub fn answers_head(&self) -> u64 {
        let Some(bus) = self.bus.get() else {
            return 0;
        };
        answers_seen(
            ANSWERS
                .iter()
                .filter_map(|n| bus.head(&straumr::StoreId::from(*n)))
                .collect::<Vec<_>>()
                .iter(),
        )
    }

    /// The transactions the front's methods committed since the hub started.
    pub fn writes(&self) -> u64 {
        self.writes.load(Ordering::Relaxed)
    }
}

/// The stores whose changes may change an answer ([`Signals::follow_answers`]).
const ANSWERS: [&str; 3] = ["records", "settings", "presence"];

/// How far a subscription has applied its stores: the sum of its cursors' versions (`Subscription::cursors`), which
/// only grows.  Compared with [`Signals::answers_head`] it tells a reader has read what was committed before.
pub fn answers_seen<'a>(cursors: impl Iterator<Item = &'a straumr::Cursor>) -> u64 {
    cursors.map(|c| c.version).sum()
}

/// The front's writer: norn's store and what its writes wake.
#[derive(Clone)]
pub struct Writer {
    pub db: CoordDb,
    pub signals: Arc<Signals>,
}

impl Writer {
    /// F in one transaction of the graph writer, its `tx` row from CALLER and METHOD (see [`tx_meta`]).  A store that
    /// was not ready is looked at again first (norn's store does, for the tools too): a work.db the migration just
    /// finished is written at once, not at the next tick.
    pub async fn write<R, F>(
        &self,
        caller: &Caller,
        method: &'static str,
        f: F,
    ) -> Result<R, CoordError>
    where
        R: Send + 'static,
        F: FnOnce(&mut WTx<'_>) -> Result<R, CoordError> + Send + 'static,
    {
        let r = self.db.write(tx_meta(caller, method), f).await;
        if r.is_ok() {
            self.signals.wrote();
        }
        r
    }
}

impl Writer {
    /// F queued in the graph writer's bounded queue, for a record nobody waits for (an event of the hub's own): it
    /// returns at once, so the caller's own budget never pays for a commit. A full queue refuses the post (`Busy`; it is
    /// counted, [`CoordDb::dropped_posts`]), a store that is not open refuses it (`NotReady`): never a wait. The front's
    /// signal is not raised: nothing says yet that the row is written.
    pub fn post(
        &self,
        caller: &Caller,
        method: &'static str,
        f: impl FnOnce(&mut WTx<'_>) -> Result<(), CoordError> + Send + 'static,
    ) -> Result<(), CoordError> {
        self.db.post(tx_meta(caller, method), f)
    }
}

/// The method name of the hub's hook records (`hook_points`): not a wire method.
pub const HOOKS_METHOD: &str = "hub/hooks";
/// The `tx` actor of those records, and only of those.
pub const HOOKS_ACTOR: &str = "hub:hooks";

/// Whether SID names an outside agent (`ext:KIND:PID-HASH`): only ever honoured through `ratatoskr::outside::Bound`.
pub fn is_ext(sid: &str) -> bool {
    sid.starts_with("ext:")
}

/// The `tx` row of a front method's write (Urdr Task 12): who it is comes from the connection, never from a param.
/// The hub is the one writer; the actor is
/// - for the hub's own housekeeping writes (`coord/*` tool names, no wire method): `hub`, class `system`;
/// - for the editor's own methods (`cards/settle`, `messages/*`, `events/add`, `review/mark`) from the user's
///   connection: `user`, class `user`;
/// - for an agent socket's session: `agent:SID`, class `agent`;
/// - for an outside agent (`ext:KIND:PID-HASH`, through the tools' `exec` only): that id, class `ext`;
/// - for anyone else (a service connection, the front's own timers): `hub`, class `system`;
/// - for the hub's hook records ([`HOOKS_METHOD`], whoever the caller): `hub:hooks`, class `system`. No wire method
///   has that name, so no connection writes as `hub:hooks`, and a step's provenance reads only its rows.
///
/// `tool` is `proto:<method>`.
pub fn tx_meta(caller: &Caller, method: &str) -> TxMeta {
    let tool = format!("proto:{method}");
    let mut meta = if method == HOOKS_METHOD {
        TxMeta::new(HOOKS_ACTOR, TxClass::System, tool)
    } else if method.starts_with("coord/") {
        TxMeta::new("hub", TxClass::System, tool)
    } else {
        match (caller.class, &caller.sid) {
            (Class::User, _) => TxMeta::new("user", TxClass::User, tool),
            // an outside agent (only ever through the tools' `exec`, after `ratatoskr::outside` found it bound): its
            // own id, class `ext`
            (Class::Agent, Some(sid)) if is_ext(sid) => {
                let mut m = TxMeta::new(sid.clone(), TxClass::Ext, tool);
                m.session = Some(sid.clone());
                m
            }
            (Class::Agent, Some(sid)) => {
                let mut m = TxMeta::new(format!("agent:{sid}"), TxClass::Agent, tool);
                m.session = Some(sid.clone());
                m
            }
            _ => TxMeta::new("hub", TxClass::System, tool),
        }
    };
    meta.job = caller.job.clone();
    meta
}

/// A writer's error as the method answers it.
pub fn fail(e: CoordError) -> Error {
    let (code, message) = match &e {
        CoordError::Busy => (ErrorCode::Internal, "work.db is busy; retry".into()),
        CoordError::Refused(text) => (ErrorCode::InvalidParams, text.clone()),
        CoordError::NotReady(_) => (ErrorCode::Internal, e.to_string()),
        CoordError::Sql(_) => {
            tracing::warn!("a coordination write failed: {e}");
            (ErrorCode::Internal, e.to_string())
        }
    };
    Error::new(code, message)
}
