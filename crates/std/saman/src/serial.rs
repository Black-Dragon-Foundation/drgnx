//! [`Serial`]: the order of steps, not the safety of data. A data lock ([`crate::lock`]) is short: nothing that takes the
//! token happens while its guard is alive (`concurrency/no-guard-across-token`). A step that must run one at a time (a
//! flush, an open, a write of one file) is another thing: it holds no data, and its holder blocks on purpose. That
//! holder takes a [`Turn`] of a `Serial`, and the data it reads and writes sits behind short locks of its own.

use crate::Blocking;
use std::sync::{Condvar, Mutex, MutexGuard, TryLockError};
use std::time::Duration;

/// A serialiser: one [`Turn`] at a time. It holds no data. It counts the takers that wait for the turn, so a test (or a
/// stall report) can say that a taker waits, with no judgement of time.
#[derive(Debug, Default)]
pub struct Serial {
    turn: Mutex<()>,
    /// How many takers wait for the turn now, and the signal that the count changed.
    waiting: Mutex<usize>,
    changed: Condvar,
}

impl Serial {
    /// A serialiser nobody holds.
    pub const fn new() -> Serial {
        Serial {
            turn: Mutex::new(()),
            waiting: Mutex::new(0),
            changed: Condvar::new(),
        }
    }

    /// The turn, after the holder before it has ended its own. It waits, so it takes the token. A holder that panicked
    /// leaves no data behind, so its poison is cleared.
    pub fn enter(&self, _b: &Blocking) -> Turn<'_> {
        if let Some(turn) = self.try_enter() {
            return turn;
        }
        self.count(1);
        let turn = Turn {
            _guard: crate::lock(&self.turn),
        };
        self.count(-1);
        turn
    }

    /// Whether, within BOUND, a taker waits for the turn: it returns as soon as one does (a condition, never a sleep),
    /// and false when none did by BOUND. For a test that proves a step waits for the turn: BOUND only ends a failure.
    pub fn wait_for_taker(&self, bound: Duration) -> bool {
        let waiting = crate::lock(&self.waiting);
        let (count, end) = self
            .changed
            .wait_timeout_while(waiting, bound, |n| *n == 0)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        drop(count);
        !end.timed_out()
    }

    /// The count of waiting takers moves by DELTA, and the waiters of the count are told.
    fn count(&self, delta: isize) {
        let mut n = crate::lock(&self.waiting);
        *n = n.saturating_add_signed(delta);
        self.changed.notify_all();
    }

    /// The turn when nobody holds it now, else none. It never waits.
    pub fn try_enter(&self) -> Option<Turn<'_>> {
        match self.turn.try_lock() {
            Ok(guard) => Some(Turn { _guard: guard }),
            Err(TryLockError::Poisoned(poisoned)) => Some(Turn {
                _guard: poisoned.into_inner(),
            }),
            Err(TryLockError::WouldBlock) => None,
        }
    }
}

/// The holder's turn of a [`Serial`]; it ends when the value drops.
#[must_use = "the turn ends when this value drops"]
#[derive(Debug)]
pub struct Turn<'a> {
    _guard: MutexGuard<'a, ()>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_turn_at_a_time() {
        crate::entry(|b| {
            let s = Serial::new();
            let first = s.enter(b);
            assert!(
                s.try_enter().is_none(),
                "a second turn while the first is held"
            );
            drop(first);
            assert!(
                s.try_enter().is_some(),
                "the turn is free after the first ended"
            );
        })
        .unwrap();
    }

    #[test]
    fn a_taker_that_waits_is_seen_and_gets_the_turn_when_it_ends() {
        crate::entry(|b| {
            let s = std::sync::Arc::new(Serial::new());
            let first = s.enter(b);
            let second = s.clone();
            let taker = crate::spawn_thread("serial-taker", move |b| {
                let _turn = second.enter(b);
            })
            .unwrap();
            assert!(
                s.wait_for_taker(Duration::from_secs(30)),
                "no taker waited for the held turn"
            );
            assert!(
                !taker.is_finished(),
                "the taker got the turn while it was held"
            );
            drop(first);
            taker.join().unwrap();
            assert!(s.try_enter().is_some(), "the turn is free at the end");
        })
        .unwrap();
    }

    #[test]
    fn a_holder_that_panicked_leaves_the_turn_free() {
        crate::entry(|b| {
            let s = std::sync::Arc::new(Serial::new());
            let held = s.clone();
            let end = crate::spawn_thread("serial-panics", move |b| {
                let _turn = held.enter(b);
                panic!("a holder dies with the turn");
            })
            .unwrap()
            .join();
            assert!(end.is_err());
            drop(s.enter(b));
        })
        .unwrap();
    }
}
