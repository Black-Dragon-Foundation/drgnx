//! The live process groups of the children this process started (the hub's forced end reads them; docs/develop/hub.md,
//! "The forced end").
//!
//! One owner, one writer: [`register`] adds a child at its spawn ([`crate::spawn`]'s async starts, which every sandboxed
//! agent, job and worker goes through), and [`forget`] removes it when its [`crate::spawn::Child::wait`] saw it end.
//! The std children of [`crate::spawn::spawn_direct`] are not here: their callers wait
//! on them themselves, and the terminal worker, which outlives the hub by design, is one of them.
//!
//! The table is a fixed set of atomic slots (a pid and its start time each), so no lock and no collection is
//! shared. When all slots are taken a child is not recorded and the forced end will not find it. A slot whose group is
//! gone is taken over by the next [`register`]. A reused pid is never killed: [`live`] reads the start time again and
//! lists a slot only when it still has the recorded one.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicI32, AtomicU8, AtomicU64, Ordering};

use tokio::sync::watch;

use crate::reap::Record;

/// The table's change count: raised by every [`register`] and by every [`forget`] that removed a child. A reader (the
/// hub's one writer of `runtime.db`'s `proc` rows) is told by it that the table moved, and reads [`live`] itself; the
/// count never queues a change, so a slow reader loses none and a spawn never waits for it.
static CHANGES: OnceLock<watch::Sender<u64>> = OnceLock::new();

fn changes() -> &'static watch::Sender<u64> {
    CHANGES.get_or_init(|| watch::channel(0).0)
}

fn bump() {
    changes().send_modify(|n| *n = n.wrapping_add(1));
}

/// A receiver of the table's change count: `changed()` returns once a child was registered or forgotten since the
/// receiver last looked, and [`live`] then says which groups are live. Take it before the first child is spawned, or read
/// [`live`] once after taking it.
pub fn subscribe() -> watch::Receiver<u64> {
    changes().subscribe()
}

/// Whose process a group is: the one fact the `proc` rows, the start's reap and the forced end read.
///
/// - `Hub`: a child the hub started for its own work (an agent, a worker, a helper). It must not outlive the hub: the next
///   start reaps it if the hub did not end it, and the forced end ends it.
/// - `JobStore`: a job's process. It outlives the hub on purpose: the job store adopts it at the next start by pid and
///   start time. The next start reaps none of these; the job store ends each one it does not adopt, and the forced end
///   leaves them alone.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Owner {
    #[default]
    Hub,
    JobStore,
}

impl Owner {
    /// The `purpose` column of a `proc` row for this owner.
    pub fn purpose(self) -> &'static str {
        match self {
            Owner::Hub => "child",
            Owner::JobStore => "job",
        }
    }
}

/// How many groups the table holds.
const SLOTS: usize = 512;

struct Slot {
    pid: AtomicI32,
    start: AtomicU64,
    owner: AtomicU8,
}

static TABLE: [Slot; SLOTS] = [const {
    Slot {
        pid: AtomicI32::new(0),
        start: AtomicU64::new(0),
        owner: AtomicU8::new(0),
    }
}; SLOTS];

/// The child PID, which leads its own process group, is live from now on. A pid whose start time cannot be read is not
/// recorded: it could not be told from a reused one.
pub fn register(b: &saman::Blocking, pid: i32, owner: Owner) {
    let Ok(start) = crate::starttime::start_time(b, pid) else {
        return;
    };
    forget(pid);
    for slot in &TABLE {
        let old = slot.pid.load(Ordering::Acquire);
        // a slot of a group that is gone is free again
        let free = old == 0 || !group_exists(old);
        if free
            && slot
                .pid
                .compare_exchange(old, pid, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        {
            // the owner is set before the start time, which is what makes the slot visible to [`live_all`]
            slot.owner.store(owner as u8, Ordering::Release);
            slot.start.store(start, Ordering::Release);
            bump();
            return;
        }
    }
}

/// Whether PID leads the group of a child this process started and that still runs (the same start time).
pub fn is_leader(b: &saman::Blocking, pid: i32) -> bool {
    TABLE.iter().any(|slot| {
        slot.pid.load(Ordering::Acquire) == pid
            && crate::starttime::start_time(b, pid)
                .is_ok_and(|start| start == slot.start.load(Ordering::Acquire))
    })
}

/// The child PID ended and was waited for.
pub fn forget(pid: i32) {
    for slot in &TABLE {
        if slot
            .pid
            .compare_exchange(pid, 0, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            slot.start.store(0, Ordering::Release);
            bump();
        }
    }
}

/// The groups that are live now, of every owner, as records for [`crate::reap::reap_blocking`].
pub fn live(b: &saman::Blocking) -> Vec<Record> {
    live_all(b).into_iter().map(|(_, r)| r).collect()
}

/// The groups that are live now with their owners, for the `proc` rows' writer.
pub fn live_all(b: &saman::Blocking) -> Vec<(Owner, Record)> {
    let boot_id = crate::starttime::boot_id(b).ok();
    TABLE
        .iter()
        .filter_map(|slot| {
            let pid = slot.pid.load(Ordering::Acquire);
            let start = slot.start.load(Ordering::Acquire);
            if pid == 0 {
                return None;
            }
            let owner = match slot.owner.load(Ordering::Acquire) {
                1 => Owner::JobStore,
                _ => Owner::Hub,
            };
            let start_time = crate::starttime::start_time(b, pid).ok()?;
            (start_time == start).then(|| {
                (
                    owner,
                    Record {
                        pid: Some(pid),
                        start_time: Some(start_time),
                        pgid: Some(pid),
                        boot_id: boot_id.clone(),
                    },
                )
            })
        })
        .collect()
}

/// The groups of OWNER that are live now.
pub fn live_of(b: &saman::Blocking, owner: Owner) -> Vec<Record> {
    live_all(b)
        .into_iter()
        .filter(|(o, _)| *o == owner)
        .map(|(_, r)| r)
        .collect()
}

/// Whether the group PGID still has a process (`kill(-pgid, 0)`; only ESRCH says it is gone).
fn group_exists(pgid: i32) -> bool {
    // SAFETY: kill(2) with signal 0 only probes.
    let r = unsafe { libc::kill(-pgid, 0) };
    r == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

#[cfg(test)]
mod tests {
    use super::*;

    // a registered child is live until it is forgotten; a pid is never listed twice
    #[test]
    fn a_registered_group_is_live_until_forgotten() {
        saman::entry(|b| {
            let me = i32::try_from(std::process::id()).expect("a pid");
            register(b, me, Owner::Hub);
            register(b, me, Owner::Hub);
            assert_eq!(live(b).iter().filter(|r| r.pid == Some(me)).count(), 1);
            forget(me);
            assert!(live(b).iter().all(|r| r.pid != Some(me)));
        })
        .unwrap();
    }

    // a group has the owner it was registered with, and is listed under that one only; a second register of the pid
    // takes the new owner (the pid is one group)
    #[test]
    fn a_group_has_the_owner_it_was_registered_with() {
        saman::entry(|b| {
            // SAFETY: getppid(2) has no memory effects.
            let parent = unsafe { libc::getppid() };
            let me = i32::try_from(std::process::id()).expect("a pid");
            register(b, me, Owner::Hub);
            register(b, parent, Owner::JobStore);
            let pids = |o| {
                live_of(b, o)
                    .iter()
                    .filter_map(|r| r.pid)
                    .collect::<Vec<_>>()
            };
            assert_eq!(pids(Owner::Hub), vec![me]);
            assert_eq!(pids(Owner::JobStore), vec![parent]);
            assert_eq!(
                live_all(b)
                    .iter()
                    .map(|(o, r)| (*o, r.pid.unwrap_or(0)))
                    .collect::<std::collections::BTreeSet<_>>(),
                [(Owner::Hub, me), (Owner::JobStore, parent)].into()
            );
            register(b, parent, Owner::Hub);
            assert_eq!(pids(Owner::JobStore), Vec::<i32>::new());
            forget(me);
            forget(parent);
        })
        .unwrap();
    }

    // a register and a forget that removed something move the change count; a forget of a group that is not there does
    // not (one test per process under nextest, so no other test moves the table between the looks)
    #[test]
    fn a_change_of_the_table_wakes_a_subscriber_once_each() {
        saman::entry(|b| {
            // SAFETY: getppid(2) has no memory effects.
            let parent = unsafe { libc::getppid() };
            let mut rx = subscribe();
            assert!(!rx.has_changed().unwrap(), "nothing moved yet");
            register(b, parent, Owner::Hub);
            assert!(rx.has_changed().unwrap(), "a register moves the count");
            rx.borrow_and_update();
            forget(parent);
            assert!(
                rx.has_changed().unwrap(),
                "a forget that removed a group moves it"
            );
            rx.borrow_and_update();
            forget(parent);
            assert!(!rx.has_changed().unwrap(), "a forget of nothing does not");
        })
        .unwrap();
    }
}
