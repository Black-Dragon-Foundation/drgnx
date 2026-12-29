//! A job's room on this machine, held as a value: what gives it back, and what hands it to the job's process.

use super::{Queue, jb};
use std::sync::Arc;

/// A job's room on this machine: dropping it gives the room back ([`Queue::release`]), until it passes to the job's
/// process ([`Slot::to_process`]).
pub struct Slot {
    pub(super) q: Arc<Queue>,
    pub(super) id: String,
    pub(super) armed: bool,
    /// The slot counts as a launch in flight ([`Queue::launching`]) until its process runs or it is dropped.
    pub(super) counted: bool,
    /// The queue's generation when the slot was made: the state's release after a rebuild is ignored.
    pub(super) generation: u64,
}

impl Slot {
    /// The slot gives nothing back when dropped: its start goes to the job layer, which makes its own slot.
    pub(super) fn disarm(mut self) {
        self.armed = false;
        self.end_launch();
    }

    /// The launch this slot stands for is over (once).
    fn end_launch(&mut self) {
        if std::mem::take(&mut self.counted) {
            self.q.launch_over();
        }
    }

    /// The job's process runs: its room is the store's until that process exits, which the job layer tells
    /// ([`Queue::release`] then). A hub that stops meanwhile (its tasks dropped) leaves the job running in the store,
    /// for the next hub's restart to adopt or end.
    pub fn to_process(mut self) {
        self.armed = false;
        self.end_launch();
        // the launch is carried out: its start is acknowledged in the store's outbox, by the owner (no permit: this runs
        // in a launch task, and in a `Drop`)
        let id = self.id.clone();
        self.q
            .tell_owner(move |b, q, st| q.started_in(b, st, &id, &jb::Site::Local));
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        // a slot of a state that is gone gives nothing back: the restart story took the job as it found it
        if self.armed
            && self.generation == self.q.generation.load(std::sync::atomic::Ordering::SeqCst)
        {
            let id = self.id.clone();
            self.q.tell_owner(move |b, q, st| q.release_in(b, st, &id));
        }
        self.end_launch();
    }
}

/// How many owner threads run now in this process: counted by their own closures, so it is exact once `join` returned
/// (the kernel lists a thread's task for a while after its end; a count over `/proc` is not exact).
#[cfg(test)]
pub(super) static OWNER_THREADS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Held by an owner thread's closure from before its spawn to its end.
#[cfg(test)]
pub(super) struct OwnerCount;

#[cfg(test)]
impl OwnerCount {
    pub(super) fn new() -> OwnerCount {
        OWNER_THREADS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        OwnerCount
    }
}

#[cfg(test)]
impl Drop for OwnerCount {
    fn drop(&mut self) {
        OWNER_THREADS.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}
