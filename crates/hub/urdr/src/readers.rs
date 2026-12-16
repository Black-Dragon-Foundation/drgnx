//! The reads a store's read lane runs now, and the ones that hold their snapshot too long.
//!
//! A WAL checkpoint cannot copy back the frames that a reader's snapshot still needs, so one long read keeps the log
//! growing. The lane is the one owner of this record: each read is entered when it starts and leaves with its guard (so a
//! panic drops it too). A read that runs past [`READER_LIMIT`] is named (the code line that asked, and when it began):
//! in [`Handle::held_readers`](crate::Handle::held_readers), and as the fact `store-readers/<store>` on the hub's change
//! bus, from which `status` and the stack dump read.
//!
//! No poll and no timer for each read. The lane keeps ONE one-shot deadline, armed for the earliest start plus the limit
//! of the reads in flight (a limit the design sets: no event can replace it). When it fires, the reads past the limit are
//! published; it then waits for the next earliest read, and ends when none is in flight. A read that ends early leaves the
//! deadline as it is: the deadline then wakes once, finds nothing due and arms for the next read. A read that ends
//! publishes only when it is in the published list: a normal read writes nothing on the bus.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

/// A read that runs longer than this holds its snapshot too long: it is named.
pub const READER_LIMIT: Duration = Duration::from_secs(30);

/// How many reads the fact names: past it the lane names the oldest and counts the rest (`more`), so the fact and the
/// status stay bounded whatever the store's load.
pub const NAMED_MAX: usize = 64;

/// One read that holds a snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeldReader {
    /// The code line that asked for the read (`file.rs:12`).
    pub label: String,
    /// How long the read has run.
    pub held: Duration,
}

/// One read in flight: its id, the line that asked, and when it began (`stund::now`).
struct Open {
    id: u64,
    label: String,
    since: Duration,
}

#[derive(Default)]
struct State {
    /// The reads in flight, in the order they began (the first is the earliest).
    open: Vec<Open>,
    /// The ids of the reads in the published list.
    listed: BTreeSet<u64>,
    /// The deadline task runs.
    armed: bool,
    /// The store's checkpoint is behind (its pressure is `saturated` for the log): every read in flight is named, with its
    /// line, not only those past the limit, so `status` says who holds the log back.
    behind: bool,
}

/// The reads of one store's lane, and the fact they publish.
pub(crate) struct Log {
    /// The store's folder and file (`code/ab12.db`): its name in the fact.
    name: Arc<str>,
    next: AtomicU64,
    state: Mutex<State>,
    /// The owner of the fact, once the hub gives a bus.
    sink: OnceLock<straumr::Volatile>,
    /// The runtime the deadline task runs on, set with the bus.
    rt: OnceLock<tokio::runtime::Handle>,
}

/// The record of one running read: it ends with the guard.
pub(crate) struct Guard {
    log: Arc<Log>,
    id: u64,
}

impl Log {
    pub(crate) fn new(name: Arc<str>) -> Arc<Log> {
        Arc::new(Log {
            name,
            next: AtomicU64::new(0),
            state: Mutex::new(State::default()),
            sink: OnceLock::new(),
            rt: OnceLock::new(),
        })
    }

    /// The lane becomes the owner of its fact on BUS, once. A second call changes nothing. The deadline task runs on the
    /// runtime that makes this call.
    pub(crate) fn publish_to(&self, bus: &straumr::Bus) {
        if self.sink.get().is_some() {
            return;
        }
        let fact = format!("store-readers/{}", self.name);
        let owner = straumr::Volatile::new(bus, &fact, crate::migrate::new_instance());
        if self.sink.set(owner).is_err() {
            tracing::debug!(fact, "the store's readers fact has an owner already");
            return;
        }
        if let Ok(rt) = tokio::runtime::Handle::try_current()
            && self.rt.set(rt).is_err()
        {
            tracing::debug!("the readers deadline has a runtime already");
        }
    }

    /// A read labelled LABEL begins.
    pub(crate) fn begin(self: &Arc<Self>, label: String) -> Guard {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let mut state = saman::lock(&self.state);
        state.open.push(Open {
            id,
            label,
            since: stund::now(),
        });
        if !state.armed
            && let Some(rt) = self.rt.get()
        {
            state.armed = true;
            rt.spawn(deadline(Arc::clone(self)));
        }
        // while the log is behind every read is in the list: a read that begins changes it
        if state.behind {
            self.publish(&state);
        }
        Guard {
            log: Arc::clone(self),
            id,
        }
    }

    /// The reads that have run for LIMIT or more, the oldest first.
    pub(crate) fn held(&self, limit: Duration) -> Vec<HeldReader> {
        let now = stund::now();
        saman::lock(&self.state)
            .open
            .iter()
            .map(|o| HeldReader {
                label: o.label.clone(),
                held: now.saturating_sub(o.since),
            })
            .filter(|r| r.held >= limit)
            .collect()
    }

    /// The store thread says whether its checkpoint is behind (one event for each change; a repeat changes nothing). The fact
    /// is published again: every read in flight while it is behind, those past the limit after.
    pub(crate) fn behind(&self, behind: bool) {
        let mut state = saman::lock(&self.state);
        if state.behind == behind {
            return;
        }
        state.behind = behind;
        self.publish(&state);
    }

    /// The moment the earliest read not yet listed passes the limit; none, and the deadline task ends, when every read in
    /// flight is listed or none is in flight.
    fn next_due(&self) -> Option<Duration> {
        let mut state = saman::lock(&self.state);
        let due = state
            .open
            .iter()
            .find(|o| !state.listed.contains(&o.id))
            .map(|o| o.since + READER_LIMIT);
        if due.is_none() {
            state.armed = false;
        }
        due
    }

    /// The deadline fired: every read past the limit joins the published list.
    fn fire(&self) {
        let now = stund::now();
        let mut state = saman::lock(&self.state);
        let due: Vec<u64> = state
            .open
            .iter()
            .filter(|o| {
                !state.listed.contains(&o.id) && now.saturating_sub(o.since) >= READER_LIMIT
            })
            .map(|o| o.id)
            .collect();
        if due.is_empty() {
            return;
        }
        state.listed.extend(due);
        self.publish(&state);
    }

    /// The fact, whole: the listed reads, the oldest first (an empty list says the last one ended).
    fn publish(&self, state: &State) {
        let Some(owner) = self.sink.get() else {
            return;
        };
        let wall = stund::wall()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
        let now = stund::now();
        let listed = state
            .open
            .iter()
            .filter(|o| state.behind || state.listed.contains(&o.id))
            .collect::<Vec<_>>();
        // the oldest NAMED_MAX are named (the reads are in the order they began); the rest are counted
        let held = listed
            .iter()
            .take(NAMED_MAX)
            .map(|o| straumr::HeldRead {
                label: o.label.clone(),
                since_ms: wall.saturating_sub(
                    u64::try_from(now.saturating_sub(o.since).as_millis()).unwrap_or(u64::MAX),
                ),
            })
            .collect();
        owner.transition(straumr::Delta::Readers {
            store: self.name.to_string(),
            held,
            more: u64::try_from(listed.len().saturating_sub(NAMED_MAX)).unwrap_or(u64::MAX),
        });
    }
}

/// The lane's one deadline: waits for the earliest read to pass the limit, publishes, and goes on to the next; ends when
/// no read waits for it.
async fn deadline(log: Arc<Log>) {
    while let Some(due) = log.next_due() {
        let left = due.saturating_sub(stund::now());
        if !left.is_zero() {
            // timer: deadline: READER_LIMIT is the design's bound on a snapshot, and no event says a read has run too long
            stund::sleep(left).await;
        }
        log.fire();
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        let mut state = saman::lock(&self.log.state);
        state.open.retain(|o| o.id != self.id);
        // only a read of the published list changes the fact: a normal read writes nothing on the bus
        if state.listed.remove(&self.id) || state.behind {
            self.log.publish(&state);
        }
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: pure (the lane's record, a bus and a clock a test moves; no store, no disk).

    use super::*;

    fn fact(bus: &straumr::Bus) -> Option<Vec<straumr::HeldRead>> {
        match bus
            .last(&straumr::StoreId::from("store-readers/code/ab.db"))?
            .delta
        {
            straumr::Delta::Readers { held, .. } => Some(held),
            other => panic!("{other:?}"),
        }
    }

    /// F on a runtime of one thread, with a clock the test moves (so the lane's task runs where the test says).
    fn run(
        f: impl FnOnce(
            stund::Manual,
            straumr::Bus,
            Arc<Log>,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()>>>,
    ) {
        let clock = stund::Manual::default();
        let _on = clock.on_this_thread();
        let bus = straumr::Bus::new(straumr::Limits::default());
        let log = Log::new("code/ab.db".into());
        saman::block_on_current(async {
            log.publish_to(&bus);
            f(clock, bus, log).await;
        });
    }

    async fn settle() {
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
    }

    /// A read past the limit is named in the fact, once the one deadline fires; its end empties the list.
    #[test]
    fn a_reader_past_its_snapshot_limit_is_named_in_the_fact_and_leaves_it_when_it_ends() {
        run(|clock, bus, log| {
            Box::pin(async move {
                let held = log.begin("a.rs:1".into());
                settle().await;
                assert_eq!(clock.sleepers(), 1, "one deadline is armed");
                assert_eq!(fact(&bus), None, "a young read publishes nothing");
                clock.advance(READER_LIMIT + Duration::from_secs(1));
                settle().await;
                let named = fact(&bus).expect("the read is named");
                assert_eq!(named.len(), 1);
                assert_eq!(named[0].label, "a.rs:1");
                assert_eq!(log.held(READER_LIMIT).len(), 1);
                drop(held);
                assert_eq!(
                    fact(&bus),
                    Some(vec![]),
                    "the end of the read empties the list"
                );
            })
        });
    }

    /// A thousand short reads write nothing on the bus and leave at most one deadline.
    #[test]
    fn a_thousand_short_reads_publish_nothing() {
        run(|clock, bus, log| {
            Box::pin(async move {
                for i in 0..1000 {
                    drop(log.begin(format!("a.rs:{i}")));
                }
                settle().await;
                assert_eq!(fact(&bus), None);
                assert!(clock.sleepers() <= 1, "{} timers", clock.sleepers());
                // the one deadline wakes at the old limit, finds nothing, and ends
                clock.advance(READER_LIMIT + Duration::from_secs(1));
                settle().await;
                assert_eq!(fact(&bus), None);
                assert_eq!(clock.sleepers(), 0);
            })
        });
    }

    /// A read that began after the deadline was armed is named at its own limit, not at the first one's.
    #[test]
    fn a_later_read_is_named_at_its_own_limit() {
        run(|clock, bus, log| {
            Box::pin(async move {
                let first = log.begin("a.rs:1".into());
                settle().await;
                clock.advance(Duration::from_secs(20));
                let second = log.begin("b.rs:2".into());
                settle().await;
                clock.advance(Duration::from_secs(11));
                settle().await;
                let named = fact(&bus).expect("the first is past the limit");
                assert_eq!(named.len(), 1, "{named:?}");
                drop(first);
                clock.advance(Duration::from_secs(20));
                settle().await;
                let named = fact(&bus).expect("the second is past the limit now");
                assert_eq!(named.len(), 1);
                assert_eq!(named[0].label, "b.rs:2");
                drop(second);
            })
        });
    }

    /// Past the bound the fact names the oldest reads and counts the rest.
    #[test]
    fn past_the_bound_the_fact_names_the_oldest_and_counts_the_rest() {
        run(|_clock, bus, log| {
            Box::pin(async move {
                let guards: Vec<Guard> = (0..NAMED_MAX + 36)
                    .map(|i| log.begin(format!("a.rs:{i}")))
                    .collect();
                // the checkpoint is behind: every read in flight is listed
                log.behind(true);
                let straumr::Delta::Readers { held, more, .. } = bus
                    .last(&straumr::StoreId::from("store-readers/code/ab.db"))
                    .expect("the fact")
                    .delta
                else {
                    panic!("not a readers fact");
                };
                assert_eq!(held.len(), NAMED_MAX);
                assert_eq!(more, 36);
                assert_eq!(held[0].label, "a.rs:0", "the oldest first");
                drop(guards);
            })
        });
    }
}
