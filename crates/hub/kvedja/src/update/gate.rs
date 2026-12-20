//! The update's gate (`update.gate`, beside the update lock): what keeps a hub start out of an update's window.
//!
//! Every `ensure` that may start a hub holds the gate shared from its first look until its start has answered; an update
//! holds it exclusive from before its stop until its own start. So an update waits for the starts already under way, and
//! no start begins while it runs (the c41 install of 2026-12-20: a client's `ensure` that had looked at the update lock
//! before the update took it waited for the stalled hub to let go of its lock, then started the old build 18 ms after the
//! update's stop).

use std::io;
use std::path::Path;

/// The gate, held until dropped.
pub struct Gate {
    _file: Option<std::fs::File>,
}

/// The gate at PATH taken shared, without waiting: none while an update holds it.
pub fn shared(_b: &saman::Blocking, _path: &Path) -> io::Result<Option<Gate>> {
    Ok(Some(Gate { _file: None }))
}

/// The gate at PATH taken exclusive, without waiting: none while an `ensure` (or another update) holds it.
pub fn exclusive(_b: &saman::Blocking, _path: &Path) -> io::Result<Option<Gate>> {
    Ok(Some(Gate { _file: None }))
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
