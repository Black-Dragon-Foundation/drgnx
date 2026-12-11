//! A full blocking class, for a test that must see its code go through the class: [`hold`] takes every thread of a
//! [`saman::blocking::Class`] with calls that wait for the test's word, so a call under test is queued (the class counts
//! it as waiting) instead of running. Waits are looks at a count, in real time, bounded; see [`wait_for`].

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use saman::blocking::Class;

/// How long a held thread waits for the test's word before it ends alone (the test failed or forgot).
const HELD_FOR: Duration = Duration::from_secs(30);

/// How often a held thread and a look at a count check again.
const LOOK: Duration = Duration::from_millis(2);

/// F looked at every few ms, at most WITHIN of real time (a bound on a failure, never what makes a test pass): `Ok` once
/// it held, `Elapsed` when the bound passed first (only that we stopped looking). A test asserts `is_ok`, so a failure
/// says what was awaited.
pub fn wait_for(within: Duration, mut f: impl FnMut() -> bool) -> Result<(), stund::Elapsed> {
    let begun = stund::real::instant();
    loop {
        if f() {
            return Ok(());
        }
        if begun.elapsed() > within {
            return Err(stund::Elapsed);
        }
        stund::real::sleep_blocking(LOOK);
    }
}

/// Every thread of a class, held. Dropping it (or [`Hold::release`]) lets the calls end.
pub struct Hold {
    free: Arc<AtomicBool>,
    _calls: Vec<saman::Task<villa::Result<()>>>,
}

impl Hold {
    /// The held calls end.
    pub fn release(self) {
        self.free.store(true, Ordering::Relaxed);
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        self.free.store(true, Ordering::Relaxed);
    }
}

/// Takes every thread of CLASS on the pool HANDLE, and returns once the class runs that many calls. Blocks the calling
/// thread (a test's own thread, never a worker of HANDLE's pool). `false` in the answer's place is a panic naming the
/// class: a test that cannot take the class cannot test it.
pub fn hold(handle: &saman::Handle, class: &'static Class) -> Hold {
    let free = Arc::new(AtomicBool::new(false));
    let calls: Vec<_> = (0..class.threads())
        .map(|_| {
            let free = free.clone();
            handle.spawn("raun-hold", async move {
                class
                    .run("raun-hold", move |_b| {
                        let begun = stund::real::instant();
                        while !free.load(Ordering::Relaxed) && begun.elapsed() < HELD_FOR {
                            stund::real::sleep_blocking(LOOK);
                        }
                    })
                    .await
            })
        })
        .collect();
    let all = wait_for(Duration::from_secs(10), || {
        class.now().running >= class.threads()
    });
    assert!(
        all.is_ok(),
        "the class `{}` was not taken: {:?}",
        class.name(),
        class.now()
    );
    Hold {
        free,
        _calls: calls,
    }
}
