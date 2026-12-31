//! The waits of `std` that block the calling thread, each with the token: a thread's end ([`join`]) and a channel's next
//! message ([`recv`], [`recv_timeout`]). The generated `clippy.toml` of every crate but saman bans the `std` methods
//! (`JoinHandle::join`, `Receiver::recv`, `Receiver::recv_timeout`), so a wait that has no token does not compile
//! (docs/develop/standards/concurrency.md, "The `&Blocking` token"). An async caller awaits a task or a tokio channel,
//! never these.

use std::sync::mpsc::{Receiver, RecvError, RecvTimeoutError};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::Blocking;

/// The end of H's thread, and what it returned (`Err`: it panicked, with the payload).
pub fn join<T>(_b: &Blocking, h: JoinHandle<T>) -> std::thread::Result<T> {
    h.join()
}

/// The next message of RX; `Err` once every sender is gone and the queue is empty.
pub fn recv<T>(_b: &Blocking, rx: &Receiver<T>) -> Result<T, RecvError> {
    rx.recv()
}

/// The next message of RX, waited for on this thread with no token: for a test of the stall watchdog, which holds a
/// runtime worker in sync work on purpose, the one thing the token forbids. Only with `test-util`; never in a product.
#[cfg(feature = "test-util")]
pub fn recv_held<T>(rx: &Receiver<T>) -> Result<T, RecvError> {
    rx.recv()
}

/// The next message of RX, waiting at most WITHIN.
pub fn recv_timeout<T>(
    _b: &Blocking,
    rx: &Receiver<T>,
    within: Duration,
) -> Result<T, RecvTimeoutError> {
    rx.recv_timeout(within)
}

/// The next message of RX, waiting until WITHIN has passed on the installed clock (`stund`), which a test moves; `Err`
/// with [`RecvTimeoutError::Timeout`] then. The wait itself looks at the clock every 50 ms of real time.
pub fn recv_within<T>(
    b: &Blocking,
    rx: &Receiver<T>,
    within: Duration,
) -> Result<T, RecvTimeoutError> {
    let until = stund::Deadline::after(stund::Instant::now(), within);
    loop {
        match recv_timeout(b, rx, Duration::from_millis(50)) {
            Err(RecvTimeoutError::Timeout) if !until.passed(stund::Instant::now()) => {}
            done => return done,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;

    #[test]
    fn a_wait_gives_what_the_thread_or_the_channel_holds() {
        crate::entry(|b| {
            let (tx, rx) = mpsc::channel();
            let h = crate::spawn_thread("block-test", move |_| {
                tx.send(7).unwrap();
                9
            })
            .unwrap();
            assert_eq!(recv(b, &rx), Ok(7));
            assert_eq!(join(b, h).unwrap(), 9);
            assert_eq!(recv(b, &rx), Err(RecvError));
        })
        .unwrap();
    }

    #[test]
    fn a_wait_with_a_bound_ends_at_the_bound_and_a_panic_is_the_joins_error() {
        crate::entry(|b| {
            let (tx, rx) = mpsc::channel::<u8>();
            assert_eq!(
                recv_timeout(b, &rx, Duration::ZERO),
                Err(RecvTimeoutError::Timeout)
            );
            drop(tx);
            assert_eq!(
                recv_timeout(b, &rx, Duration::ZERO),
                Err(RecvTimeoutError::Disconnected)
            );
            let h = crate::spawn_thread("block-panic", |_| -> u8 { panic!("the test's panic") })
                .unwrap();
            assert!(join(b, h).is_err());
        })
        .unwrap();
    }
}
