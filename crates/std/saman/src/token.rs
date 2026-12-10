//! The blocking token (docs/develop/standards/concurrency.md, "The `&Blocking` token"): a call that blocks the thread it
//! runs on (a file, a child process, a wait for a thread) takes a `&Blocking` as its first parameter. The token exists
//! only on a thread where blocking is allowed:
//! - [`entry`]: a `main`, a test, a thread that no runtime owns;
//! - [`crate::spawn_thread`], [`crate::spawn_blocking`], [`crate::blocking::Class::run`] and [`crate::block_in_place`]: the
//!   closure they run gets the token.
//!
//! An async function has no token, so it cannot call a blocking helper. It awaits the helper's async form, which runs
//! the helper on a [`crate::blocking`] class. The token is not `Send`, so it cannot be held across an `.await` in a
//! spawned future either, and a thread that is given the token never leaves its own thread with it.

use std::marker::PhantomData;

/// Proof that the thread this runs on may block. Never made by hand: [`entry`] and the functions of the module's text
/// give one to a closure.
pub struct Blocking {
    /// A raw pointer makes the token neither `Send` nor `Sync`: it cannot cross a thread or an `.await` of a spawned
    /// future.
    _not_send: PhantomData<*const ()>,
}

impl Blocking {
    pub(crate) fn new() -> Blocking {
        Blocking {
            _not_send: PhantomData,
        }
    }
}

/// F with a token, on this thread: for a `main` and a test, where no runtime owns the thread.
/// [`villa::Kind::Internal`] when a runtime owns it (a worker or a blocking thread of one): there, an async form or a
/// [`crate::blocking::Class`] is the way, and a token made here would hide a stall.
pub fn entry<T>(f: impl FnOnce(&Blocking) -> T) -> villa::Result<T> {
    if tokio::runtime::Handle::try_current().is_ok() {
        return Err(villa::Error::internal(
            "a blocking token was asked for on a thread that a runtime owns",
        ));
    }
    Ok(f(&Blocking::new()))
}

/// F with a token, only while this thread unwinds from a panic: the one place a `Drop` may clean up. Else (a drop that
/// runs in the normal course) `None` and F does not run: a guard that holds a resource has an explicit end that takes a
/// token, and its drop reports an unended guard (a panic unless the thread already panics).
pub fn unwinding<T>(f: impl FnOnce(&Blocking) -> T) -> Option<T> {
    std::thread::panicking().then(|| f(&Blocking::new()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A guard whose drop cleans up through `unwinding`.
    struct Guard(std::sync::Arc<std::sync::atomic::AtomicBool>);

    impl Drop for Guard {
        fn drop(&mut self) {
            let cleaned = unwinding(|_| self.0.store(true, std::sync::atomic::Ordering::SeqCst));
            if cleaned.is_none() {
                self.0.store(false, std::sync::atomic::Ordering::SeqCst);
            }
        }
    }

    #[test]
    fn unwinding_gives_none_outside_a_panic_and_a_token_inside_one() {
        use std::sync::{Arc, atomic::AtomicBool, atomic::Ordering};
        assert!(unwinding(|_| ()).is_none());
        let calm = Arc::new(AtomicBool::new(true));
        drop(Guard(calm.clone()));
        assert!(!calm.load(Ordering::SeqCst), "a normal drop ran no cleanup");
        let hit = Arc::new(AtomicBool::new(false));
        let guard_flag = hit.clone();
        let panicked = std::panic::catch_unwind(move || {
            let _guard = Guard(guard_flag);
            panic!("the unwind");
        });
        assert!(panicked.is_err());
        assert!(
            hit.load(Ordering::SeqCst),
            "the unwinding drop ran its cleanup"
        );
    }

    #[test]
    fn a_plain_thread_gets_a_token() {
        assert_eq!(entry(|_| 7).unwrap(), 7);
    }

    // a test body under `entry`, driven on the pool: what it spawns runs on the pool, and a sync step that starts a
    // runtime of its own (as `draugr::run` does) runs, which `Executor::block_on` would refuse
    #[test]
    fn a_driven_body_runs_the_pools_tasks_and_a_sync_step_with_its_own_runtime() {
        let got = entry(|_b| {
            let pool = crate::Executor::new(2).unwrap();
            pool.drive(async {
                let task = crate::spawn("driven", async { 3 });
                tokio::task::yield_now().await;
                let step = crate::Executor::new(1).unwrap().block_on(async { 4 });
                task.await.unwrap() + step
            })
        })
        .unwrap();
        assert_eq!(got, 7);
    }

    #[test]
    fn a_blocking_token_cannot_be_made_on_a_runtime_worker() {
        let e = crate::block_on_current(async { entry(|_| ()) }).unwrap_err();
        assert_eq!(e.kind(), villa::Kind::Internal);
    }
}
