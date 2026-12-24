//! The pressure of a disk: the one state that every store on the disk shares (design: store standard ledger, "Batch 4: the
//! per-disk hold").
//!
//! A slow commit of one store is a slow disk for every store on it, so the state producers wait on is the disk's, not the
//! store's. Each store thread still judges its own work ([`crate::pressure::Gauge`]) and says its level to its disk
//! ([`Member::report`]); the disk keeps the highest.
//!
//! - **One owner, one writer.** A [`Disk`] owns the disk's state ([`DiskState`]), its members and the one watch every
//!   waiter holds. Its one writer is [`Disk::transition`], under the disk's own lock. Its inputs are a member's report, a
//!   member's leaving and the hold's deadline; nothing else writes.
//! - **Owned, not global.** A [`Disks`] value maps a device id (`st_dev` of the store file's folder) to its [`Disk`]. The hub
//!   makes one and passes it to every store open ([`crate::Store::spawn_on`]); a store opened without one gets a private
//!   `Disks` of its own and is alone on its disks. Two hubs in one process share nothing. A device id is a mount's, so two
//!   btrfs subvolumes of one physical disk have two ids and so two states: the one limit of this rule.
//! - **The hold.** A rise is at once, to the highest level any member shows. A fall comes only when the state has held the
//!   hold (10 s by default), to the highest level the members show then; a fall that comes sooner waits, and the reading's
//!   `settle_at` says when. The one deadline of the disks ([`Ticker`], the thread `urdr-disks`) waits for the earliest
//!   `settle_at` and applies the fall itself: no store thread, no store's runtime and no caller is in the path. Each
//!   [`Disk`] holds its ticker, and the ticker ends when the last disk has dropped, so a waiting fall is never lost; the
//!   thread starts with the first disk.
//! - **The watch's life.** Members hold their disk, the [`Disks`] value holds it weakly: the last member's leaving drops
//!   the disk and its sender, and a waiter sees a closed watch ([`crate::pressure::calm`] returns then).
//! - **Restart.** Nothing is stored: a restart starts every disk `normal` and unseen, and the stores register again.

mod disks;
#[cfg(feature = "test-hooks")]
pub(crate) mod hold;
mod known;
mod ticker;

pub use disks::Disks;

use crate::pressure::{Pressure, PressureWhy, Reading, Watch};
use saman::lock;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use stund::Instant;
use ticker::Ticker;
use tokio::sync::watch;

/// What a member says of its own disk work: its level (1 `elevated`, 2 `saturated`) and why, or none for `normal`.
pub type Own = Option<(u8, PressureWhy)>;

/// Whether the news is in AFTER: the pressure or the pending fall moved (a reading that only got newer wakes nobody).
fn moved(before: &Reading, after: &Reading) -> bool {
    before.pressure != after.pressure || before.settle_at != after.settle_at
}

/// A disk's state: pure (the instants are the caller's), with no lock and no thread.
#[derive(Debug)]
pub struct DiskState {
    hold: Duration,
    members: BTreeMap<u64, Own>,
    state: Pressure,
    /// The member whose level gave the state.
    held_by: Option<u64>,
    seen_at: Option<Instant>,
    /// A fall waits for the hold's end.
    pending: bool,
}

impl DiskState {
    pub fn new(hold: Duration) -> DiskState {
        DiskState {
            hold,
            members: BTreeMap::new(),
            state: Pressure::Normal,
            held_by: None,
            seen_at: None,
            pending: false,
        }
    }

    /// What the disk says now.
    pub fn reading(&self) -> Reading {
        Reading {
            pressure: self.state,
            seen_at: self.seen_at,
            settle_at: match (self.pending, self.state.since()) {
                (true, Some(since)) => Some(since + self.hold),
                _ => None,
            },
        }
    }

    /// The highest level any member shows now (0: none).
    pub fn highest(&self) -> u8 {
        self.members
            .values()
            .filter_map(|o| o.map(|(level, _)| level))
            .max()
            .unwrap_or(0)
    }

    /// The member that gave the state.
    pub fn held_by(&self) -> Option<u64> {
        self.held_by
    }

    /// A test's: the hold is HOLD from now on.
    #[cfg(feature = "test-hooks")]
    pub fn set_hold(&mut self, hold: Duration) {
        self.hold = hold;
    }

    /// A member that has not said anything yet (it shows `normal`).
    pub fn join(&mut self, id: u64) {
        self.members.insert(id, None);
    }

    /// MEMBER says its own level at NOW (every event of its thread is a measurement, so the disk's reading is as new as
    /// the newest event). Whether the pressure or the pending fall moved.
    pub fn report(&mut self, now: Instant, member: u64, own: Own) -> bool {
        let before = self.reading();
        if let Some(slot) = self.members.get_mut(&member) {
            *slot = own;
            self.seen_at = Some(now);
            self.recompute(now);
        }
        moved(&before, &self.reading())
    }

    /// MEMBER ends: its level no longer holds the disk.
    pub fn leave(&mut self, now: Instant, member: u64) -> bool {
        let before = self.reading();
        if self.members.remove(&member).is_some() {
            self.recompute(now);
        }
        moved(&before, &self.reading())
    }

    /// The hold's end: a fall that waited is applied with what the members show now.
    pub fn settle(&mut self, now: Instant) -> bool {
        let before = self.reading();
        self.recompute(now);
        moved(&before, &self.reading())
    }

    /// The state for what the members show at NOW. A rise is at once; a fall waits for the hold; a member's level at the
    /// state's own keeps the state (and drops a fall that waited).
    fn recompute(&mut self, now: Instant) {
        // the highest level; the lowest member id on a tie
        let mut best: Option<(u64, u8, PressureWhy)> = None;
        for (id, own) in &self.members {
            if let Some((level, why)) = own
                && best.is_none_or(|(_, l, _)| *level > l)
            {
                best = Some((*id, *level, *why));
            }
        }
        let current = self.state.level();
        self.pending = false;
        match best {
            Some((id, level, why)) if level > current => {
                self.state = Pressure::at(level, why, now);
                self.held_by = Some(id);
            }
            Some((id, level, why)) if level == current => {
                // the member that gave the state still shows its level: nothing changes; else the state stays as old as it
                // is and takes the reason of the member that holds that level now
                let kept = self
                    .held_by
                    .and_then(|h| self.members.get(&h).copied().flatten())
                    .is_some_and(|(l, _)| l == current);
                if !kept {
                    let since = self.state.since().unwrap_or(now);
                    self.state = Pressure::at(level, why, since);
                    self.held_by = Some(id);
                }
            }
            // `normal` and nothing shows a level: nothing to do
            None if current == 0 => {}
            lower => {
                let held = self
                    .state
                    .since()
                    .is_none_or(|s| now.saturating_duration_since(s) >= self.hold);
                if held {
                    match lower {
                        Some((id, level, why)) => {
                            self.state = Pressure::at(level, why, now);
                            self.held_by = Some(id);
                        }
                        None => {
                            self.state = Pressure::Normal;
                            self.held_by = None;
                        }
                    }
                } else {
                    self.pending = true;
                }
            }
        }
    }
}

/// What the status says of a disk: its reading and the store whose level holds it.
#[derive(Clone, Debug)]
pub struct DiskView {
    /// The disk's id: two stores with the same one share the disk, its reading and its watch.
    pub device: u64,
    pub reading: Reading,
    /// The name of the member that gave the state (none: `normal`).
    pub held_by: Option<String>,
}

struct Inner {
    state: DiskState,
    names: BTreeMap<u64, String>,
    next: u64,
}

/// One disk: its state, its members and the watch of every waiter.
pub struct Disk {
    device: u64,
    inner: Mutex<Inner>,
    tx: watch::Sender<Reading>,
    /// The deadline of the disks: held, so that it ends only when the last disk has dropped.
    ticker: Arc<Ticker>,
    /// The disk's owner of its fact on the bus (`disk-pressure/<device>`), once the hub gives a bus.
    sink: std::sync::OnceLock<straumr::Volatile>,
}

impl Disk {
    fn new(device: u64, hold: Duration, ticker: Arc<Ticker>) -> Arc<Disk> {
        Arc::new(Disk {
            device,
            sink: std::sync::OnceLock::new(),
            inner: Mutex::new(Inner {
                state: DiskState::new(hold),
                names: BTreeMap::new(),
                next: 0,
            }),
            tx: watch::Sender::new(Reading::UNSEEN),
            ticker,
        })
    }

    /// The disk's reading and the store that holds it, read at once.
    fn view(&self) -> DiskView {
        let inner = lock(&self.inner);
        DiskView {
            device: self.device,
            reading: inner.state.reading(),
            held_by: inner
                .state
                .held_by()
                .and_then(|id| inner.names.get(&id).cloned()),
        }
    }

    /// The disk's one writer: F changes the state under the lock, and the watch sends when the pressure or the pending
    /// fall moved. A new pending fall wakes the deadline.
    fn transition(&self, f: impl FnOnce(&mut Inner)) {
        let mut inner = lock(&self.inner);
        let level_before = inner.state.reading().pressure;
        f(&mut inner);
        let after = inner.state.reading();
        let mut wake = false;
        self.tx.send_if_modified(|shown| {
            let news = moved(shown, &after);
            wake = shown.settle_at != after.settle_at;
            *shown = after;
            news
        });
        // the fact on the change bus: one change for each move of the pressure (a pending fall is not a move)
        if level_before != after.pressure
            && let Some(owner) = self.sink.get()
        {
            let at_ms = stund::wall()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
            owner.transition(straumr::Delta::DiskPressure {
                disk: self.device.to_string(),
                state: after.pressure.name().to_owned(),
                held_by: inner
                    .state
                    .held_by()
                    .and_then(|id| inner.names.get(&id).cloned()),
                why: after.pressure.why().map(|w| w.text()),
                at_ms,
            });
        }
        drop(inner);
        if wake {
            self.ticker.wake();
        }
    }

    /// The hold's end: the deadline calls it.
    fn settle(&self, now: Instant) {
        self.transition(|i| {
            i.state.settle(now);
        });
    }

    /// When the pending fall is due (none: no fall waits).
    fn settle_at(&self) -> Option<Instant> {
        lock(&self.inner).state.reading().settle_at
    }

    fn join(self: &Arc<Self>, name: &str) -> Member {
        let mut id = 0;
        self.transition(|i| {
            id = i.next;
            i.next += 1;
            i.state.join(id);
            i.names.insert(id, name.to_owned());
        });
        Member {
            disk: Arc::clone(self),
            id,
        }
    }
}

/// A store's place on its disk: it says the store's level and, once dropped, leaves.
pub struct Member {
    disk: Arc<Disk>,
    id: u64,
}

impl Member {
    /// The store says its own level at NOW.
    pub fn report(&self, now: Instant, own: Own) {
        self.disk.transition(|i| {
            i.state.report(now, self.id, own);
        });
    }

    /// A test's: the disk holds a state for HOLD before it falls (a test that waits for a fall must not wait the default
    /// hold).
    #[cfg(feature = "test-hooks")]
    pub fn set_hold(&self, hold: Duration) {
        self.disk.transition(|i| i.state.set_hold(hold));
    }

    /// A receiver of the disk's readings: the one watch of every waiter on this disk.
    pub fn watch(&self) -> Watch {
        self.disk.tx.subscribe()
    }

    /// The disk's reading and the store that holds it, read at once (a status).
    pub fn view(&self) -> DiskView {
        self.disk.view()
    }

    /// A way to give the disk's bus without keeping the disk alive ([`Viewer::publish`]).
    pub fn viewer(&self) -> Viewer {
        Viewer(Arc::downgrade(&self.disk))
    }

    /// The deadline thread's state (a test's probe).
    #[cfg(test)]
    fn ticker_ended(&self) -> Arc<ticker::Tick> {
        Arc::clone(&self.disk.ticker.tick)
    }
}

/// What a store's handles hold of the disk: no share in its life (the disk ends with its last member).
#[derive(Clone)]
pub struct Viewer(Weak<Disk>);

impl Viewer {
    /// The disk's reading and the store that holds it, read at once; none once the disk has ended.
    pub fn view(&self) -> Option<DiskView> {
        self.0.upgrade().map(|d| d.view())
    }

    /// The disk's pressure is the fact `disk-pressure/<device>` on BUS from now on: the disk publishes one change for each
    /// move of its pressure, as the owner of that fact. Once only; a second call changes nothing. A disk that has ended
    /// publishes nothing.
    pub fn publish(&self, bus: &straumr::Bus) {
        let Some(disk) = self.0.upgrade() else {
            return;
        };
        if disk.sink.get().is_none() {
            let fact = format!("disk-pressure/{}", disk.device);
            let owner = straumr::Volatile::new(bus, &fact, crate::migrate::new_instance());
            if disk.sink.set(owner).is_err() {
                tracing::debug!(fact, "the disk's pressure fact has an owner already");
            }
        }
    }
}

impl Drop for Member {
    fn drop(&mut self) {
        let id = self.id;
        self.disk.transition(|i| {
            i.state.leave(Instant::now(), id);
            i.names.remove(&id);
        });
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: pure (a disk's state and a clock the test moves; no store, no file, no disk speed): the rules of the
    //! disk's state, then its watch and its deadline on `stund::Manual`.
    use super::*;
    use crate::pressure::PressureWhy::{BackgroundFull, CheckpointBehind, CommitSlow};
    use std::sync::atomic::{AtomicUsize, Ordering};

    const HOLD: Duration = Duration::from_secs(10);

    fn at(s: u64) -> Instant {
        Instant::ORIGIN + Duration::from_secs(s)
    }

    fn slow() -> Own {
        Some((1, CommitSlow { ms: 300 }))
    }

    fn jammed() -> Own {
        Some((
            2,
            CheckpointBehind {
                wal_bytes: 80 << 20,
            },
        ))
    }

    /// A rise is at once; a fall inside the hold waits and says when; the fall comes at the hold's end.
    #[test]
    fn a_rise_is_at_once_and_a_fall_waits_for_the_hold() {
        let mut d = DiskState::new(HOLD);
        d.join(0);
        assert!(d.report(at(100), 0, jammed()));
        assert!(matches!(d.reading().pressure, Pressure::Saturated { .. }));
        assert!(d.report(at(102), 0, None), "the pending fall is news");
        assert!(matches!(d.reading().pressure, Pressure::Saturated { .. }));
        assert_eq!(d.reading().settle_at, Some(at(110)));
        assert!(d.settle(at(110)));
        assert_eq!(d.reading().pressure, Pressure::Normal);
        assert_eq!(d.reading().settle_at, None);
    }

    /// The disk keeps the highest level of its members, and a store that calms does not lower a disk another still holds.
    #[test]
    fn the_disk_holds_the_highest_member_and_names_it() {
        let mut d = DiskState::new(HOLD);
        d.join(0);
        d.join(1);
        d.report(at(100), 0, slow());
        d.report(at(101), 1, jammed());
        assert!(matches!(d.reading().pressure, Pressure::Saturated { .. }));
        assert_eq!(d.held_by(), Some(1));
        // member 1 calms: the fall waits, and falls to what member 0 shows
        d.report(at(105), 1, None);
        assert_eq!(d.reading().settle_at, Some(at(111)));
        d.settle(at(111));
        assert!(
            matches!(
                d.reading().pressure,
                Pressure::Elevated {
                    why: CommitSlow { .. },
                    ..
                }
            ),
            "{:?}",
            d.reading()
        );
        assert_eq!(d.held_by(), Some(0));
        assert_eq!(d.reading().settle_at, None);
    }

    /// An event at the state's own level, or a rise, drops the pending fall.
    #[test]
    fn a_rise_or_an_event_at_the_level_drops_the_pending_fall() {
        let mut d = DiskState::new(HOLD);
        d.join(0);
        d.join(1);
        d.report(at(100), 0, jammed());
        d.report(at(102), 0, None);
        assert!(d.reading().settle_at.is_some());
        // another member shows the same level: the state stays, nothing falls
        assert!(d.report(at(104), 1, jammed()));
        assert_eq!(d.reading().settle_at, None);
        assert!(!d.settle(at(110)));
        assert!(matches!(d.reading().pressure, Pressure::Saturated { .. }));
        assert_eq!(d.held_by(), Some(1), "the member that holds the level now");
    }

    /// The newest reading is the one applied at the hold, not the one that made the fall wait.
    #[test]
    fn the_newest_reading_is_applied_at_the_hold() {
        let mut d = DiskState::new(HOLD);
        d.join(0);
        d.report(at(100), 0, jammed());
        d.report(at(101), 0, None);
        d.report(at(103), 0, Some((1, BackgroundFull)));
        d.settle(at(110));
        assert!(
            matches!(
                d.reading().pressure,
                Pressure::Elevated {
                    why: BackgroundFull,
                    ..
                }
            ),
            "{:?}",
            d.reading()
        );
    }

    /// A member that leaves no longer holds the disk: the state falls after the hold.
    #[test]
    fn a_member_that_leaves_lets_go_after_the_hold() {
        let mut d = DiskState::new(HOLD);
        d.join(0);
        d.report(at(100), 0, jammed());
        assert!(d.leave(at(101), 0));
        assert_eq!(d.reading().settle_at, Some(at(110)));
        d.settle(at(110));
        assert_eq!(d.reading().pressure, Pressure::Normal);
    }

    /// One op of the property test.
    #[derive(Clone, Debug)]
    enum Op {
        Report(u64, Own),
        Leave(u64),
        Advance(u64),
        Settle,
        Restart,
    }

    fn any_own() -> impl proptest::strategy::Strategy<Value = Own> {
        use proptest::prelude::*;
        prop_oneof![
            Just(None::<(u8, PressureWhy)>),
            (1u8..=2, 0u64..1000).prop_map(|(l, ms)| Some((l, CommitSlow { ms }))),
        ]
    }

    fn any_op() -> impl proptest::strategy::Strategy<Value = Op> {
        use proptest::prelude::*;
        prop_oneof![
            6 => (0u64..4, any_own()).prop_map(|(m, o)| Op::Report(m, o)),
            1 => (0u64..4).prop_map(Op::Leave),
            4 => (0u64..15).prop_map(Op::Advance),
            2 => Just(Op::Settle),
            1 => Just(Op::Restart),
        ]
    }

    /// Runs OPS and checks the rules after each; returns the final reading.
    fn run(ops: &[Op]) -> Result<Reading, proptest::test_runner::TestCaseError> {
        use proptest::prop_assert;
        let fresh = || {
            let mut d = DiskState::new(HOLD);
            for m in 0..4 {
                d.join(m);
            }
            d
        };
        let mut d = fresh();
        let mut now = 1000;
        for op in ops {
            let before = d.reading();
            match op {
                Op::Report(m, own) => {
                    d.report(at(now), *m, *own);
                }
                Op::Leave(m) => {
                    d.leave(at(now), *m);
                }
                Op::Advance(s) => now += s,
                Op::Settle => {
                    d.settle(at(now));
                }
                Op::Restart => {
                    d = fresh();
                    prop_assert!(d.reading() == Reading::UNSEEN);
                }
            }
            let r = d.reading();
            let level = r.pressure.level();
            // every state but normal has a reason
            prop_assert_eq!(r.pressure == Pressure::Normal, r.pressure.why().is_none());
            // never below the highest member
            prop_assert!(level >= d.highest(), "{r:?} below {}", d.highest());
            // a fall waits exactly when the members show less than the state
            prop_assert_eq!(r.settle_at.is_some(), level > d.highest());
            // no fall before the hold, and a fall waits for `since + hold`
            if let (Some(since), true, false) = (
                before.pressure.since(),
                level < before.pressure.level(),
                matches!(op, Op::Restart),
            ) {
                prop_assert!(
                    at(now).saturating_duration_since(since) >= HOLD,
                    "fell at {now} from {before:?}"
                );
            }
            if let (Some(due), Some(since)) = (r.settle_at, r.pressure.since()) {
                prop_assert_eq!(due, since + HOLD);
            }
        }
        // everything reaches an end: once the hold has passed, a settle ends the wait and lands on the members
        now += 10;
        d.settle(at(now));
        let r = d.reading();
        prop_assert!(r.settle_at.is_none());
        prop_assert_eq!(r.pressure.level(), d.highest());
        Ok(r)
    }

    use proptest::prop_assert_eq;

    proptest::proptest! {
        /// Over random reports of four members, leaves, advances and restarts (see `run`): the rules hold after each
        /// step, every state reaches its end, a restart is normal and unseen, and the same ops give the same reading.
        #[test]
        fn random_reports_keep_the_disk_rules(ops in proptest::collection::vec(any_op(), 0..80)) {
            let a = run(&ops)?;
            let b = run(&ops)?;
            prop_assert_eq!(a, b);
        }
    }

    fn manual() -> (stund::Manual, Disks) {
        let clock = stund::Manual::default();
        let provider: Arc<dyn stund::Provider> = Arc::new(clock.clone());
        (clock, Disks::new(Some(provider), HOLD))
    }

    fn now(clock: &stund::Manual) -> Instant {
        Instant::ORIGIN + clock.elapsed()
    }

    /// The fall at the hold's end happens by the deadline alone: no store thread, no other event, and the waiter's watch
    /// wakes on it.
    #[test]
    fn the_deadline_applies_the_fall_with_no_store_thread() {
        let (clock, disks) = manual();
        let a = disks.join_device(7, "code/a.db").unwrap();
        let mut w = a.watch();
        a.report(now(&clock), jammed());
        assert!(w.has_changed().unwrap());
        w.borrow_and_update();
        clock.advance(Duration::from_secs(2));
        a.report(now(&clock), None);
        assert!(w.has_changed().unwrap(), "the pending fall is news");
        assert_eq!(w.borrow_and_update().settle_at, Some(at(10)));
        skuld::wait_until("the deadline sleeps", 10, || {
            (clock.sleepers() == 1).then_some(())
        });
        clock.advance(Duration::from_secs(8));
        skuld::wait_until("the fall", 10, || {
            (a.view().reading.pressure == Pressure::Normal).then_some(())
        });
        assert!(w.has_changed().unwrap(), "the fall wakes the waiter");
        assert_eq!(a.view().held_by, None);
    }

    /// The fall does not depend on the runtime of the store that made it wait: that runtime ends, and the fall still
    /// reaches the other store's waiters.
    #[test]
    fn a_runtime_that_ends_does_not_lose_the_fall() {
        let (clock, disks) = manual();
        let a = disks.join_device(7, "code/a.db").unwrap();
        let b = disks.join_device(7, "history/b.db").unwrap();
        let mut w = b.watch();
        // store a's runtime reports the pressure and the calm, then ends
        saman::block_on_current(async {
            a.report(now(&clock), jammed());
            clock.advance(Duration::from_secs(2));
            a.report(now(&clock), None);
        });
        w.borrow_and_update();
        skuld::wait_until("the deadline sleeps", 10, || {
            (clock.sleepers() == 1).then_some(())
        });
        clock.advance(Duration::from_secs(8));
        skuld::wait_until("the fall", 10, || {
            (b.view().reading.pressure == Pressure::Normal).then_some(())
        });
        assert!(w.has_changed().unwrap());
        drop(a);
    }

    /// The `Disks` value is not the deadline's owner: dropped while a fall waits, the fall still happens.
    #[test]
    fn dropping_the_disks_value_does_not_lose_the_fall() {
        let (clock, disks) = manual();
        let a = disks.join_device(7, "code/a.db").unwrap();
        a.report(now(&clock), jammed());
        clock.advance(Duration::from_secs(2));
        a.report(now(&clock), None);
        skuld::wait_until("the deadline sleeps", 10, || {
            (clock.sleepers() == 1).then_some(())
        });
        drop(disks);
        clock.advance(Duration::from_secs(8));
        skuld::wait_until("the fall", 10, || {
            (a.view().reading.pressure == Pressure::Normal).then_some(())
        });
    }

    /// The thread starts with the first disk and ends with the last one: no thread for `Disks` without a disk.
    #[test]
    fn the_deadline_thread_ends_with_the_last_disk() {
        let (_clock, disks) = manual();
        assert_eq!(
            Arc::strong_count(&disks.0),
            1,
            "a Disks with no disk has started no thread"
        );
        assert!(lock(&disks.0.ticker).upgrade().is_none());
        let a = disks.join_device(7, "code/a.db").unwrap();
        let b = disks.join_device(8, "other/b.db").unwrap();
        let tick = a.ticker_ended();
        assert!(!tick.ended.load(Ordering::Acquire));
        drop(a);
        assert!(!tick.ended.load(Ordering::Acquire), "a disk is left");
        drop(b);
        skuld::wait_until("the deadline thread ends", 10, || {
            tick.ended.load(Ordering::Acquire).then_some(())
        });
    }

    /// The last leave drops the disk and closes the watch: a waiter on `calm` returns (now, and again at once), never
    /// waits for ever.
    #[test]
    fn the_last_leave_closes_the_watch_and_calm_returns() {
        let (clock, disks) = manual();
        // the waiter's thread gets this clock (its stale bound sleeps on it)
        let _on = clock.on_this_thread();
        let a = disks.join_device(7, "code/a.db").unwrap();
        a.report(now(&clock), jammed());
        let mut w = a.watch();
        let mut again = a.watch();
        let done = Arc::new(AtomicUsize::new(0));
        let flag = Arc::clone(&done);
        let waiter = saman::spawn_thread("calm-waiter", move |_b| {
            saman::block_on_current(crate::pressure::calm(&mut w));
            flag.fetch_add(1, Ordering::Release);
        })
        .unwrap();
        drop(a);
        skuld::wait_until("the waiter returned", 10, || {
            (done.load(Ordering::Acquire) == 1).then_some(())
        });
        // the flag says the thread's work is done; its handle is not joined (concurrency: through saman)
        drop(waiter);
        // a second call on the closed watch returns at once
        saman::block_on_current(crate::pressure::calm(&mut again));
    }

    /// Two stores on one device share one state; a device of its own has its own.
    #[test]
    fn one_device_one_state_two_devices_two_states() {
        let (clock, disks) = manual();
        let a = disks.join_device(7, "code/a.db").unwrap();
        let b = disks.join_device(7, "history/b.db").unwrap();
        let c = disks.join_device(9, "other/c.db").unwrap();
        a.report(now(&clock), jammed());
        assert!(matches!(
            b.view().reading.pressure,
            Pressure::Saturated { .. }
        ));
        assert_eq!(b.view().held_by.as_deref(), Some("code/a.db"));
        assert_eq!(c.view().reading.pressure, Pressure::Normal);
        let mut wc = c.watch();
        let mut wb = b.watch();
        wc.borrow_and_update();
        wb.borrow_and_update();
        b.report(now(&clock), slow());
        assert!(!wb.has_changed().unwrap(), "b's level is under the disk's");
        assert!(!wc.has_changed().unwrap());
    }

    /// Two `Disks` values in one process share nothing, whatever the device ids.
    #[test]
    fn two_disks_values_share_no_state() {
        let (clock, one) = manual();
        let two = Disks::new(None, HOLD);
        let a = one.join_device(7, "code/a.db").unwrap();
        let b = two.join_device(7, "code/b.db").unwrap();
        a.report(now(&clock), jammed());
        assert!(matches!(
            a.view().reading.pressure,
            Pressure::Saturated { .. }
        ));
        assert_eq!(b.view().reading.pressure, Pressure::Normal);
    }
}
