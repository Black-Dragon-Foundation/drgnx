//! The bus (data-flow design §3, §8.4 to §8.6): one ring per store, subscribers with cursors.
//!
//! - **An owner never waits.** [`Bus::publish`] takes a short lock, keeps the change and wakes the subscribers; it
//!   never waits for one, and a slow subscriber costs a ring only its bounds (a resync for that subscriber).
//! - **A subscriber resumes or resyncs.** [`Subscription`] yields the changes after each cursor in commit order per store.
//!   A cursor the ring can no longer serve (behind the floor, or of another instance, or new) gets one
//!   [`Resync`] whose `head` is the snapshot handle to pull; the subscriber then continues from `head`.
//! - **The cause rule.** A change with a cause is held back until the subscriber has applied the cause, and a subscriber
//!   that has more than `max_held` changes piled up behind it gets a resync. The subscriber that does not follow the
//!   cause's store applies nothing of it, so does not wait.
//! - **A restart.** Rings are memory. An owner [`Bus::register`]s its store at start with the instance and the version it
//!   read from its file, so a cursor of the same instance at that version resumes, and any other gets one resync.

use crate::ring::{Limits, Pushed, Ring};
use crate::types::{Cause, Change, Cursor, Delivery, Reason, Resync, StoreId};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::watch;

#[derive(Default)]
struct Counters {
    published: AtomicU64,
    duplicates: AtomicU64,
    restarts: AtomicU64,
    coalesced: AtomicU64,
    dropped: AtomicU64,
    resync_behind: AtomicU64,
    resync_instance: AtomicU64,
}

/// What the bus counts (lag and resyncs are the numbers an operator watches).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Metrics {
    pub published: u64,
    pub duplicates: u64,
    /// Changes that started a ring over (another instance, or a skipped version).
    pub restarts: u64,
    /// Ring entries joined to stay in bounds.
    pub coalesced: u64,
    /// Ring entries dropped to stay in bounds.
    pub dropped: u64,
    pub resync_behind: u64,
    pub resync_instance: u64,
}

struct Inner {
    rings: Mutex<BTreeMap<StoreId, Ring>>,
    limits: Limits,
    wake: watch::Sender<u64>,
    counters: Counters,
}

impl Inner {
    fn wake(&self) {
        self.wake.send_modify(|n| *n += 1);
    }

    fn count(&self, c: &AtomicU64, n: u64) {
        c.fetch_add(n, Ordering::Relaxed);
    }
}

/// The hub's bus. Cloning shares it.
#[derive(Clone)]
pub struct Bus {
    inner: Arc<Inner>,
}

impl Bus {
    pub fn new(limits: Limits) -> Bus {
        let (wake, _) = watch::channel(0);
        Bus {
            inner: Arc::new(Inner {
                rings: Mutex::new(BTreeMap::new()),
                limits,
                wake,
                counters: Counters::default(),
            }),
        }
    }

    /// The bytes of the changes that the rings hold now; none while a ring is being written.
    #[must_use]
    pub fn held_bytes(&self) -> Option<u64> {
        let rings = self.inner.rings.try_lock().ok()?;
        Some(rings.values().map(|r| r.bytes as u64).sum())
    }

    /// STORE's owner has started, at VERSION of INSTANCE (read from its file). A ring of that instance that is already
    /// at or past VERSION is kept; any other is started over, so a cursor that is not at VERSION of INSTANCE gets one
    /// resync.
    pub fn register(&self, store: StoreId, instance_id: &str, version: u64) {
        {
            let mut rings = saman::lock(&self.inner.rings);
            let keep = rings
                .get(&store)
                .is_some_and(|r| r.instance == instance_id && r.head >= version);
            if !keep {
                rings.insert(store, Ring::new(instance_id.to_string(), version));
            }
        }
        self.inner.wake();
    }

    /// The owner's change C, after its commit. Never waits. A replay of a version the ring has is [`Pushed::Duplicate`]
    /// and changes nothing. Versions start at 1.
    pub fn publish(&self, c: Change) -> Pushed {
        let (pushed, cost) = {
            let mut rings = saman::lock(&self.inner.rings);
            let limits = self.inner.limits;
            let ring = rings
                .entry(c.store.clone())
                .or_insert_with(|| Ring::new(c.instance_id.clone(), c.version.saturating_sub(1)));
            ring.push(c, &limits)
        };
        let k = &self.inner.counters;
        self.inner.count(&k.coalesced, cost.coalesced);
        self.inner.count(&k.dropped, cost.dropped);
        match pushed {
            Pushed::Duplicate => self.inner.count(&k.duplicates, 1),
            Pushed::Restarted => {
                self.inner.count(&k.published, 1);
                self.inner.count(&k.restarts, 1);
            }
            Pushed::Kept => self.inner.count(&k.published, 1),
        }
        if pushed != Pushed::Duplicate {
            self.inner.wake();
        }
        pushed
    }

    /// STORE's newest cursor: the snapshot handle a resync names. None before its owner registered or published.
    pub fn head(&self, store: &StoreId) -> Option<Cursor> {
        saman::lock(&self.inner.rings)
            .get(store)
            .map(|r| r.cursor(store))
    }

    /// Every registered store's newest cursor, in store order: where a subscriber that has seen nothing starts.
    pub fn heads(&self) -> Vec<Cursor> {
        saman::lock(&self.inner.rings)
            .iter()
            .map(|(s, r)| r.cursor(s))
            .collect()
    }

    /// STORE's newest change, as the owner published it (none: it published none since it registered, or its ring is empty).
    /// For a store whose change is the whole fact (a [`crate::Delta::Pressure`]): the reader asks the bus, never the owner.
    pub fn last(&self, store: &StoreId) -> Option<Change> {
        saman::lock(&self.inner.rings)
            .get(store)
            .and_then(|r| r.newest().cloned())
    }

    /// The newest change of every store whose name starts with PREFIX, in store order.
    pub fn lasts_of(&self, prefix: &str) -> Vec<Change> {
        saman::lock(&self.inner.rings)
            .iter()
            .filter(|(s, _)| s.0.starts_with(prefix))
            .filter_map(|(_, r)| r.newest().cloned())
            .collect()
    }

    /// A subscription from CURSORS (one per store it follows; a [`Cursor::start`] for a store it has seen nothing of).
    pub fn subscribe(&self, cursors: impl IntoIterator<Item = Cursor>) -> Subscription {
        Subscription {
            inner: self.inner.clone(),
            cursors: cursors.into_iter().map(|c| (c.store.clone(), c)).collect(),
            all_but: None,
            wake: self.inner.wake.subscribe(),
            turn: 0,
        }
    }

    /// A subscription to each store but those of OTHERS, also to one that registers later. It has seen nothing, so each store
    /// begins with a resync. For a bus whose stores go to another bus.
    pub fn subscribe_all_but(&self, others: impl IntoIterator<Item = StoreId>) -> Subscription {
        Subscription {
            inner: self.inner.clone(),
            cursors: BTreeMap::new(),
            all_but: Some(others.into_iter().collect()),
            wake: self.inner.wake.subscribe(),
            turn: 0,
        }
    }

    pub fn metrics(&self) -> Metrics {
        let k = &self.inner.counters;
        let get = |c: &AtomicU64| c.load(Ordering::Relaxed);
        Metrics {
            published: get(&k.published),
            duplicates: get(&k.duplicates),
            restarts: get(&k.restarts),
            coalesced: get(&k.coalesced),
            dropped: get(&k.dropped),
            resync_behind: get(&k.resync_behind),
            resync_instance: get(&k.resync_instance),
        }
    }

    /// The entries and bytes STORE's ring holds (for the bounds' tests and the operator).
    pub fn held(&self, store: &StoreId) -> Option<(usize, usize)> {
        saman::lock(&self.inner.rings)
            .get(store)
            .map(|r| (r.len(), r.bytes()))
    }
}

/// What one store's cursor needs next.
enum Step {
    Deliver(Change),
    Resync(Resync),
    /// Its next change waits for a cause the subscriber has not applied.
    Waiting(Cause),
    /// Nothing after the cursor, or the store has no ring yet.
    Idle,
}

/// One subscriber's cursors over the bus. Dropping it is stopping it: it holds nothing the owners wait on.
pub struct Subscription {
    inner: Arc<Inner>,
    cursors: BTreeMap<StoreId, Cursor>,
    /// It follows each store but these ([`Bus::subscribe_all_but`]); none: only those of its cursors.
    all_but: Option<BTreeSet<StoreId>>,
    wake: watch::Receiver<u64>,
    turn: usize,
}

impl Subscription {
    /// Follows each store that registered since the last look.
    fn take_new_stores(&mut self) {
        let Some(others) = &self.all_but else {
            return;
        };
        for store in saman::lock(&self.inner.rings).keys() {
            if !others.contains(store) && !self.cursors.contains_key(store) {
                self.cursors
                    .insert(store.clone(), Cursor::start(store.clone()));
            }
        }
    }

    /// The next delivery, when there is one now. Stores take turns, so a busy store does not starve another.
    pub fn try_next(&mut self) -> Option<Delivery> {
        self.take_new_stores();
        let stores: Vec<StoreId> = self.cursors.keys().cloned().collect();
        let n = stores.len();
        for i in 0..n {
            let store = &stores[(self.turn + i) % n];
            let step = self.step(store);
            match step {
                Step::Deliver(c) => {
                    self.turn = (self.turn + i + 1) % n;
                    if let Some(cur) = self.cursors.get_mut(store) {
                        cur.version = c.version;
                    }
                    return Some(Delivery::Change(c));
                }
                Step::Resync(r) => {
                    self.turn = (self.turn + i + 1) % n;
                    let k = &self.inner.counters;
                    match r.reason {
                        Reason::Behind => self.inner.count(&k.resync_behind, 1),
                        Reason::InstanceChanged => self.inner.count(&k.resync_instance, 1),
                    }
                    self.cursors.insert(store.clone(), r.head.clone());
                    return Some(Delivery::Resync(r));
                }
                Step::Waiting(_) | Step::Idle => {}
            }
        }
        None
    }

    /// The next delivery, waiting for the bus to change when there is none now (a wake-up, never a timer).
    pub async fn next(&mut self) -> Delivery {
        loop {
            if let Some(d) = self.try_next() {
                return d;
            }
            if self.wake.changed().await.is_err() {
                // the bus is gone with its last owner: nothing more comes
                std::future::pending::<()>().await;
            }
        }
    }

    /// The cursors as they stand: what the subscriber has applied.
    pub fn cursors(&self) -> impl Iterator<Item = &Cursor> {
        self.cursors.values()
    }

    /// The stores whose next change waits for a cause, with that cause: why nothing arrives from them.
    pub fn waiting(&self) -> Vec<(StoreId, Cause)> {
        self.cursors
            .keys()
            .filter_map(|s| match self.step(s) {
                Step::Waiting(c) => Some((s.clone(), c)),
                _ => None,
            })
            .collect()
    }

    /// How many versions each followed store is ahead of its cursor (0 when it is caught up or has no ring).
    pub fn lag(&self) -> Vec<(StoreId, u64)> {
        let rings = saman::lock(&self.inner.rings);
        self.cursors
            .iter()
            .map(|(s, c)| {
                let ahead = rings.get(s).map_or(0, |r| r.head.saturating_sub(c.version));
                (s.clone(), ahead)
            })
            .collect()
    }

    fn step(&self, store: &StoreId) -> Step {
        let Some(cursor) = self.cursors.get(store) else {
            return Step::Idle;
        };
        let rings = saman::lock(&self.inner.rings);
        let Some(ring) = rings.get(store) else {
            return Step::Idle;
        };
        let resync = |reason| {
            Step::Resync(Resync {
                store: store.clone(),
                reason,
                head: ring.cursor(store),
            })
        };
        if cursor.instance_id != ring.instance {
            return resync(Reason::InstanceChanged);
        }
        if cursor.version < ring.floor || cursor.version > ring.head {
            return resync(Reason::Behind);
        }
        let Some(next) = ring.after(cursor.version) else {
            return Step::Idle;
        };
        if let Some(cause) = &next.cause {
            let unapplied = self
                .cursors
                .get(&cause.store)
                .is_some_and(|c| c.version < cause.version);
            if unapplied {
                if ring.behind(cursor.version) > self.inner.limits.max_held {
                    return resync(Reason::Behind);
                }
                return Step::Waiting(cause.clone());
            }
        }
        Step::Deliver(next.clone())
    }
}
