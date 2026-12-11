//! [`Serial`]: the order of steps, not the safety of data. A data lock ([`crate::lock`]) is short: nothing that takes the
//! token happens while its guard is alive (`concurrency/no-guard-across-token`). A step that must run one at a time (a
//! flush, an open, a write of one file) is another thing: it holds no data, and its holder blocks on purpose. That
//! holder takes a [`Turn`] of a `Serial`, and the data it reads and writes sits behind short locks of its own.

use crate::Blocking;
use std::sync::{Mutex, MutexGuard, TryLockError};

/// A serialiser: one [`Turn`] at a time. It holds no data.
#[derive(Debug, Default)]
pub struct Serial(Mutex<()>);

impl Serial {
    /// A serialiser nobody holds.
    pub const fn new() -> Serial {
        Serial(Mutex::new(()))
    }

    /// The turn, after the holder before it has ended its own. It waits, so it takes the token. A holder that panicked
    /// leaves no data behind, so its poison is cleared.
    pub fn enter(&self, _b: &Blocking) -> Turn<'_> {
        Turn {
            _guard: crate::lock(&self.0),
        }
    }

    /// The turn when nobody holds it now, else none. It never waits.
    pub fn try_enter(&self) -> Option<Turn<'_>> {
        match self.0.try_lock() {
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
