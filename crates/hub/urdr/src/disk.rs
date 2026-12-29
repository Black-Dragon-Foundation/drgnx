//! The pressure of a disk: the one state that every store on the disk shares.
//!
//! A slow commit of one store is a slow disk for every store on it, so the state producers wait on is the disk's, not the
//! store's. Each store thread still judges its own work ([`crate::pressure::Gauge`]) and says its level to its disk
//! ([`Member::report`]); the disk keeps the highest.
//!
//! - **One owner, one writer.** A [`Disk`] owns the disk's state ([`DiskState`]), its members and the one watch every
//!   waiter holds. Its one writer is [`Disk::transition`], under the disk's own lock. Its inputs are a member's report and
//!   a member's leaving; nothing else writes.
//! - **Owned, not global.** A [`Disks`] value maps a device id (`st_dev` of the store file's folder) to its [`Disk`]. The hub
//!   makes one and passes it to every store open ([`crate::Store::spawn_on`]); a store opened without one gets a private
//!   `Disks` of its own and is alone on its disks. Two hubs in one process share nothing. A device id is a mount's, so two
//!   btrfs subvolumes of one physical disk have two ids and so two states: the one limit of this rule. The value also holds
//!   the record of the reads that run on its stores (`running.rs`): a read of one store can hold the log of another.
//! - **No time holds it.** The state is the highest level that its members show, and it moves with the event that moves
//!   that level, up and down. What keeps a level from coming and going is in the store's own gauge: it ends a state at
//!   another limit than it begins one ([`crate::pressure::Limits`]).
//! - **The watch's life.** Members hold their disk, the [`Disks`] value holds it weakly: the last member's leaving drops
//!   the disk and its sender, and a waiter sees a closed watch ([`crate::pressure::calm`] returns then).
//! - **Restart.** Nothing is stored: a restart starts every disk `normal` and unseen, and the stores register again.

mod disks;
#[cfg(feature = "test-hooks")]
pub(crate) mod hold;
mod known;

pub use disks::Disks;

use crate::pressure::{Pressure, PressureWhy, Reading, Watch};
use saman::lock;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, Weak};
use stund::Instant;
use tokio::sync::watch;

/// What a member says of its own disk work: its level (1 `elevated`, 2 `saturated`) and why, or none for `normal`.
pub type Own = Option<(u8, PressureWhy)>;

/// A disk's state: pure (the instants are the caller's), with no lock and no thread.
#[derive(Debug, Default)]
pub struct DiskState {
    members: BTreeMap<u64, Own>,
    state: Pressure,
    /// The member whose level gave the state.
    held_by: Option<u64>,
    seen_at: Option<Instant>,
}

impl DiskState {
    /// What the disk says now.
    pub fn reading(&self) -> Reading {
        Reading {
            pressure: self.state,
            seen_at: self.seen_at,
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

    /// A member that has not said anything yet (it shows `normal`).
    pub fn join(&mut self, id: u64) {
        self.members.insert(id, None);
    }

    /// MEMBER says its own level at NOW (every event of its thread is a measurement, so the disk's reading is as new as
    /// the newest event). Whether the pressure moved.
    pub fn report(&mut self, now: Instant, member: u64, own: Own) -> bool {
        let before = self.state;
        if let Some(slot) = self.members.get_mut(&member) {
            *slot = own;
            self.seen_at = Some(now);
            self.recompute(now);
        }
        before != self.state
    }

    /// MEMBER ends: its level no longer holds the disk. Whether the pressure moved.
    pub fn leave(&mut self, now: Instant, member: u64) -> bool {
        let before = self.state;
        if self.members.remove(&member).is_some() {
            self.recompute(now);
        }
        before != self.state
    }

    /// The state for what the members show at NOW: the highest level, and a member's level at the state's own keeps the
    /// state.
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
        match best {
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
            Some((id, level, why)) => {
                self.state = Pressure::at(level, why, now);
                self.held_by = Some(id);
            }
            None => {
                self.state = Pressure::Normal;
                self.held_by = None;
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
    /// The disk's owner of its fact on the bus (`disk-pressure/<device>`), once the hub gives a bus.
    sink: std::sync::OnceLock<straumr::Volatile>,
}

impl Disk {
    fn new(device: u64) -> Arc<Disk> {
        Arc::new(Disk {
            device,
            sink: std::sync::OnceLock::new(),
            inner: Mutex::new(Inner {
                state: DiskState::default(),
                names: BTreeMap::new(),
                next: 0,
            }),
            tx: watch::Sender::new(Reading::UNSEEN),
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

    /// The disk's one writer: F changes the state under the lock, and the watch sends when the pressure moved (a reading
    /// that only got newer wakes nobody).
    fn transition(&self, f: impl FnOnce(&mut Inner)) {
        let mut inner = lock(&self.inner);
        f(&mut inner);
        let after = inner.state.reading();
        let moved = self.tx.send_if_modified(|shown| {
            let news = shown.pressure != after.pressure;
            *shown = after;
            news
        });
        // the fact on the change bus: one change for each move of the pressure
        if moved && let Some(owner) = self.sink.get() {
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
    //! test-pattern: pure (a disk's state and instants the test names; no store, no file, no disk speed): the rules of the
    //! disk's state, then its watch.
    use super::*;
    use crate::pressure::PressureWhy::{BackgroundFull, CheckpointBehind, CommitSlow};
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn at(s: u64) -> Instant {
        Instant::ORIGIN + std::time::Duration::from_secs(s)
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

    /// The member's own event moves the disk both ways at once: no time holds a state that its cause has left.
    #[test]
    fn a_rise_and_a_fall_come_with_the_event_that_says_them() {
        let mut d = DiskState::default();
        d.join(0);
        assert!(d.report(at(100), 0, jammed()));
        assert!(matches!(d.reading().pressure, Pressure::Saturated { .. }));
        assert!(d.report(at(100), 0, None));
        assert_eq!(d.reading().pressure, Pressure::Normal);
        assert_eq!(d.held_by(), None);
        assert!(!d.report(at(101), 0, None), "a newer reading is no news");
        assert_eq!(d.reading().seen_at, Some(at(101)));
    }

    /// The disk keeps the highest level of its members, and a store that calms does not lower a disk another still holds.
    #[test]
    fn the_disk_holds_the_highest_member_and_names_it() {
        let mut d = DiskState::default();
        d.join(0);
        d.join(1);
        d.report(at(100), 0, slow());
        d.report(at(101), 1, jammed());
        assert!(matches!(d.reading().pressure, Pressure::Saturated { .. }));
        assert_eq!(d.held_by(), Some(1));
        // member 1 calms: the disk falls to what member 0 shows
        d.report(at(105), 1, None);
        assert_eq!(
            d.reading().pressure,
            Pressure::Elevated {
                since: at(105),
                why: CommitSlow { ms: 300 },
            }
        );
        assert_eq!(d.held_by(), Some(0));
    }

    /// A member that takes the level over from the one that gave it keeps the state's age: the disk never left the level.
    #[test]
    fn a_member_at_the_same_level_takes_the_state_over() {
        let mut d = DiskState::default();
        d.join(0);
        d.join(1);
        d.report(at(100), 0, jammed());
        assert!(!d.report(at(104), 1, Some((2, BackgroundFull))));
        assert_eq!(
            d.held_by(),
            Some(0),
            "the member that gave it still shows it"
        );
        assert!(d.report(at(106), 0, None));
        assert_eq!(
            d.reading().pressure,
            Pressure::Saturated {
                since: at(100),
                why: BackgroundFull,
            }
        );
        assert_eq!(d.held_by(), Some(1));
    }

    /// A member that leaves no longer holds the disk.
    #[test]
    fn a_member_that_leaves_lets_go() {
        let mut d = DiskState::default();
        d.join(0);
        d.report(at(100), 0, jammed());
        assert!(d.leave(at(101), 0));
        assert_eq!(d.reading().pressure, Pressure::Normal);
    }

    /// One op of the property test.
    #[derive(Clone, Debug)]
    enum Op {
        Report(u64, Own),
        Leave(u64),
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
            1 => Just(Op::Restart),
        ]
    }

    /// Runs OPS and checks the rules after each; returns the final reading.
    fn run(ops: &[Op]) -> Result<Reading, proptest::test_runner::TestCaseError> {
        use proptest::prop_assert;
        let fresh = || {
            let mut d = DiskState::default();
            for m in 0..4 {
                d.join(m);
            }
            d
        };
        let mut d = fresh();
        for (i, op) in ops.iter().enumerate() {
            let now = at(1000 + i as u64);
            let before = d.reading();
            let news = match op {
                Op::Report(m, own) => d.report(now, *m, *own),
                Op::Leave(m) => d.leave(now, *m),
                Op::Restart => {
                    d = fresh();
                    prop_assert!(d.reading() == Reading::UNSEEN);
                    continue;
                }
            };
            let r = d.reading();
            prop_assert_eq!(news, before.pressure != r.pressure);
            // the disk is at the highest member, no more and no less
            prop_assert_eq!(r.pressure.level(), d.highest());
            // every state but normal has a reason, and a member that gave it
            prop_assert_eq!(r.pressure == Pressure::Normal, r.pressure.why().is_none());
            prop_assert_eq!(r.pressure == Pressure::Normal, d.held_by().is_none());
        }
        // everything reaches an end: with its members gone, the disk is normal
        for m in 0..4 {
            d.leave(at(5000), m);
        }
        prop_assert_eq!(d.reading().pressure, Pressure::Normal);
        Ok(d.reading())
    }

    use proptest::prop_assert_eq;

    proptest::proptest! {
        /// Over random reports of four members, leaves and restarts (see `run`): the rules hold after each step, every
        /// state reaches its end, a restart is normal and unseen, and the same ops give the same reading.
        #[test]
        fn random_reports_keep_the_disk_rules(ops in proptest::collection::vec(any_op(), 0..80)) {
            let a = run(&ops)?;
            let b = run(&ops)?;
            prop_assert_eq!(a, b);
        }
    }

    /// A store's calm wakes the waiters of the other stores on its disk, and the bare watch says so.
    #[test]
    fn a_fall_wakes_the_other_stores_waiters() {
        let disks = Disks::default();
        let a = disks.join_device(7, "code/a.db").unwrap();
        let b = disks.join_device(7, "history/b.db").unwrap();
        let mut w = b.watch();
        a.report(at(1), jammed());
        assert!(w.has_changed().unwrap());
        w.borrow_and_update();
        a.report(at(2), jammed());
        assert!(!w.has_changed().unwrap(), "a newer reading wakes nobody");
        a.report(at(2), None);
        assert!(w.has_changed().unwrap(), "the fall wakes the waiter");
        assert_eq!(w.borrow_and_update().pressure, Pressure::Normal);
        assert_eq!(b.view().held_by, None);
    }

    /// The last leave drops the disk and closes the watch: a waiter on `calm` returns (now, and again at once), never
    /// waits for ever.
    #[test]
    fn the_last_leave_closes_the_watch_and_calm_returns() {
        let clock = stund::Manual::default();
        // the waiter's thread gets this clock (its stale bound sleeps on it)
        let _on = clock.on_this_thread();
        let disks = Disks::default();
        let a = disks.join_device(7, "code/a.db").unwrap();
        a.report(at(0), jammed());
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
        let disks = Disks::default();
        let a = disks.join_device(7, "code/a.db").unwrap();
        let b = disks.join_device(7, "history/b.db").unwrap();
        let c = disks.join_device(9, "other/c.db").unwrap();
        a.report(at(1), jammed());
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
        b.report(at(1), slow());
        assert!(!wb.has_changed().unwrap(), "b's level is under the disk's");
        assert!(!wc.has_changed().unwrap());
    }

    /// Two `Disks` values in one process share nothing, whatever the device ids.
    #[test]
    fn two_disks_values_share_no_state() {
        let (one, two) = (Disks::default(), Disks::default());
        let a = one.join_device(7, "code/a.db").unwrap();
        let b = two.join_device(7, "code/b.db").unwrap();
        a.report(at(1), jammed());
        assert!(matches!(
            a.view().reading.pressure,
            Pressure::Saturated { .. }
        ));
        assert_eq!(b.view().reading.pressure, Pressure::Normal);
    }
}
