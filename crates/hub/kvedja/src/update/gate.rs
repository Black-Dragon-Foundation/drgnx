//! The update's gate (`update.gate`, beside the update lock): what keeps a hub start out of an update's window.
//!
//! Every `ensure` that may start a hub holds the gate shared from its first look until its start has answered; an update
//! holds it exclusive from before its stop until its own start. So an update waits for the starts already under way, and
//! no start begins while it runs (the c41 install of 2026-12-20: a client's `ensure` that had looked at the update lock
//! before the update took it waited for the stalled hub to let go of its lock, then started the old build 18 ms after the
//! update's stop).

use rustix::fs::FlockOperation;
use std::io;
use std::path::Path;

/// The gate, held until dropped.
pub struct Gate {
    file: std::fs::File,
}

/// Dropping unlocks before the descriptor closes: a child forked meanwhile shares the open file until its exec (as
/// [`crate::lock::Lock`]'s drop says).
impl Drop for Gate {
    fn drop(&mut self) {
        annall::done(
            rustix::fs::flock(&self.file, FlockOperation::Unlock),
            "rustix::fs::flock",
        );
    }
}

/// The gate at PATH taken shared, without waiting: none while an update holds it.
pub fn shared(b: &saman::Blocking, path: &Path) -> io::Result<Option<Gate>> {
    take(b, path, FlockOperation::NonBlockingLockShared)
}

/// The gate at PATH taken exclusive, without waiting: none while an `ensure` (or another update) holds it.
pub fn exclusive(b: &saman::Blocking, path: &Path) -> io::Result<Option<Gate>> {
    take(b, path, FlockOperation::NonBlockingLockExclusive)
}

/// The gate at PATH taken exclusive by an update, waiting for the starts under way: the kernel wakes the wait when the
/// last of them lets go. The wait is bounded by theirs: each `ensure` holds the gate only until its own deadline.
pub fn exclusive_waiting(b: &saman::Blocking, path: &Path) -> io::Result<Gate> {
    match take(b, path, FlockOperation::LockExclusive)? {
        Some(g) => Ok(g),
        None => Err(io::Error::other("the update gate was not taken")),
    }
}

fn take(b: &saman::Blocking, path: &Path, op: FlockOperation) -> io::Result<Option<Gate>> {
    let file = eitri::open_lock(b, path, 0o600).map_err(io::Error::from)?;
    match rustix::fs::flock(&file, op) {
        Ok(()) => Ok(Some(Gate { file })),
        Err(rustix::io::Errno::WOULDBLOCK) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // [D] real `flock`s on a file of the test's: starts share the gate, an update waits for the starts under way, and no
    // start begins while an update holds it
    #[test]
    fn an_ensure_in_flight_holds_off_the_update_and_an_update_holds_off_every_ensure() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let p = d.path().join("update.gate");
            let first = shared(b, &p).unwrap().expect("a free gate is taken");
            let second = shared(b, &p).unwrap();
            assert!(second.is_some(), "two starts share the gate");
            assert!(
                exclusive(b, &p).unwrap().is_none(),
                "an update went on under a start in flight"
            );
            drop((first, second));
            let update = exclusive(b, &p).unwrap().expect("a free gate is taken");
            assert!(
                shared(b, &p).unwrap().is_none(),
                "a start began under the update"
            );
            drop(update);
            assert!(shared(b, &p).unwrap().is_some(), "the gate is free again");
        })
        .unwrap();
    }
}
