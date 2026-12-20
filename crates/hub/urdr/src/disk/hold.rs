//! The fault drill's hold of the sync threads (test-hooks): while the hold is on, every sync thread of the stores on a
//! [`super::Disks`] waits before its next checkpoint, as a disk that does not finish a flush makes it wait. The drill then
//! shows that no request, read, commit or control answer waits for a flush (hub isolation, "R1's fault drill").
//!
//! The hold belongs to the `Disks` value, never to the process: two hubs (or two test hubs) in one process hold apart.
//! Its one writer is [`SyncHold::set`]; the sync threads only wait on it. Each sync thread gives the hold a way to ask it
//! for a checkpoint now (weakly held, so the hold keeps no thread alive), so a drill can put every sync thread in the hold
//! at once instead of writing until a checkpoint is due.

use saman::lock;
use std::sync::{Arc, Condvar, Mutex, PoisonError, Weak};

/// A way to ask one sync thread for a checkpoint now.
pub(crate) type Asker = Arc<dyn Fn() + Send + Sync>;

/// The hold of one `Disks` value.
#[derive(Default)]
pub(crate) struct SyncHold {
    state: Mutex<HoldState>,
    changed: Condvar,
}

#[derive(Default)]
struct HoldState {
    on: bool,
    /// The sync threads that wait in the hold now.
    waiting: usize,
    askers: Vec<Weak<dyn Fn() + Send + Sync>>,
}

impl SyncHold {
    /// The hold on (ON) or off; with ASK, every sync thread that is still open is asked for a checkpoint after the hold
    /// changed (with the hold on, each of them then waits in it). Returns how many were asked.
    pub(crate) fn set(&self, on: bool, ask: bool) -> usize {
        // RED STUB: the hold changes nothing and asks no thread
        if !on || ask || on {
            return 0;
        }
        let asked: Vec<Asker> = {
            let mut s = lock(&self.state);
            s.on = on;
            s.askers.retain(|a| a.strong_count() > 0);
            if ask {
                s.askers.iter().filter_map(Weak::upgrade).collect()
            } else {
                Vec::new()
            }
        };
        self.changed.notify_all();
        for ask in &asked {
            ask();
        }
        asked.len()
    }

    /// How many sync threads wait in the hold now.
    pub(crate) fn waiting(&self) -> usize {
        lock(&self.state).waiting
    }

    /// A sync thread's way to ask it for a checkpoint (held weakly: the sync thread keeps the strong one).
    pub(crate) fn register(&self, asker: &Asker) {
        lock(&self.state).askers.push(Arc::downgrade(asker));
    }

    /// On a sync thread, before a checkpoint: waits while the hold is on (an event ends the wait: [`SyncHold::set`]).
    pub(crate) fn wait_while_held(&self) {
        let mut s = lock(&self.state);
        if !s.on {
            return;
        }
        s.waiting += 1;
        while s.on {
            s = self.changed.wait(s).unwrap_or_else(PoisonError::into_inner);
        }
        s.waiting -= 1;
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: handshake (C): a thread waits in the hold until the test lets it go; each wait is a bounded receive.

    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    #[test]
    fn a_thread_waits_in_the_hold_until_it_is_off() {
        saman::entry(|b| {
            let hold = Arc::new(SyncHold::default());
            assert_eq!(hold.set(true, false), 0);
            let (tx, rx) = std::sync::mpsc::channel();
            let waiter = Arc::clone(&hold);
            let t = saman::spawn_thread("hold-test", move |_b| {
                waiter.wait_while_held();
                saman::delivered(tx.send(()), "hold test");
            })
            .unwrap();
            skuld::wait_until("the thread waits in the hold", 10, || {
                (hold.waiting() == 1).then_some(())
            });
            assert!(
                rx.try_recv().is_err(),
                "the thread went on while the hold was on"
            );
            hold.set(false, false);
            saman::recv_timeout(b, &rx, Duration::from_secs(10)).expect("the thread goes on");
            assert_eq!(hold.waiting(), 0);
            saman::join(b, t).unwrap();
        })
        .unwrap();
    }

    #[test]
    fn ask_reaches_every_open_sync_thread_and_none_that_closed() {
        let hold = SyncHold::default();
        let count = Arc::new(AtomicUsize::new(0));
        let c = Arc::clone(&count);
        let open: Asker = Arc::new(move || {
            c.fetch_add(1, Ordering::SeqCst);
        });
        hold.register(&open);
        {
            let gone: Asker = Arc::new(|| panic!("a closed sync thread was asked"));
            hold.register(&gone);
        }
        assert_eq!(hold.set(true, true), 1);
        assert_eq!(count.load(Ordering::SeqCst), 1);
        assert_eq!(hold.set(false, false), 0, "no ask without ASK");
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }
}
