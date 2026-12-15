//! The stall check of the test harness (docs/develop/testing.md, "The stall checks"): a test fails when a task of the
//! hub held a thread of its runtime for too long, with the task's name.
//!
//! [`StallCheck`] looks every [`LOOK`] of real time at `saman::stall::holders` (which names the task each runtime thread
//! polls now, and does not read a clock, so it works under the virtual clock, where the `eykt` detector is off). A test
//! fails after two looks in a row that named a holder: one late look is a thread that was not scheduled, two are a
//! poll that held the thread. [`Sandbox::new`](crate::Sandbox::new) starts one at [`HELD`]; a stall suite that must be
//! strict starts its own.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// How often the check looks, in real time.
pub const LOOK: Duration = Duration::from_millis(50);

/// How long a poll may hold a thread before the sandbox's check names it.
pub const HELD: Duration = Duration::from_millis(250);

/// What `saman::stall::holders` says of one thread: its name, its kernel id, the task it polls and for how many ms.
type Holder = (String, i64, String, u128);

/// What the check decides from its looks: pure, so every rule is tested by feeding it looks.
#[derive(Default)]
pub struct Judge {
    late_looks: u32,
}

impl Judge {
    /// The look at HELD, as `saman::stall::holders` gave it: the text that names every holder once a second look in a row
    /// found one, else none.
    pub fn look(&mut self, held: &[Holder]) -> Option<String> {
        if held.is_empty() {
            self.late_looks = 0;
            return None;
        }
        self.late_looks += 1;
        (self.late_looks >= 2).then(|| {
            held.iter()
                .map(|(thread, _, task, ms)| format!("`{task}` held {thread} for {ms} ms"))
                .collect::<Vec<_>>()
                .join("; ")
        })
    }
}

/// A running check: see the module. Dropping it ends the look and fails the test when it named a holder.
pub struct StallCheck {
    said: Arc<Mutex<Option<String>>>,
    judge: Arc<Mutex<Judge>>,
    held: Duration,
    /// The looking thread: asked to end at the drop and let go (it only reads atomics, ends within one [`LOOK`], and a
    /// stall it names after the drop is no stall of the test).
    thread: Option<saman::owner::ThreadEnd>,
}

impl StallCheck {
    /// A check that names a holder of HELD or more.
    pub fn start(held: Duration) -> StallCheck {
        let stopped = Arc::new(AtomicBool::new(false));
        let said = Arc::new(Mutex::new(None));
        let judge = Arc::new(Mutex::new(Judge::default()));
        let (stop, say, judging) = (stopped.clone(), said.clone(), judge.clone());
        let thread = match saman::owner::ThreadEnd::start(
            "raun-stall-check",
            move || stopped.store(true, Ordering::Relaxed),
            move |_b| {
                while !stop.load(Ordering::Relaxed) {
                    stund::real::sleep_blocking(LOOK);
                    look(&judging, &say, held);
                }
            },
        ) {
            Ok(t) => Some(t),
            Err(e) => {
                tracing::warn!("the stall check's thread did not start: {e}");
                None
            }
        };
        StallCheck {
            said,
            judge,
            held,
            thread,
        }
    }

    /// A check with no looking thread, for a suite that orders its looks itself: each [`StallCheck::look_now`] is one
    /// look, so a test makes its looks against the poll it holds, and no clock decides how many fall in it.
    pub fn manual(held: Duration) -> StallCheck {
        StallCheck {
            said: Arc::new(Mutex::new(None)),
            judge: Arc::new(Mutex::new(Judge::default())),
            held,
            thread: None,
        }
    }

    /// One look now, at the polls held as long as this check's limit.
    pub fn look_now(&self) {
        look(&self.judge, &self.said, self.held);
    }
}

/// One look at the polls held HELD or more: the judge decides, and the first stall it names is kept.
fn look(judge: &Mutex<Judge>, said: &Mutex<Option<String>>, held: Duration) {
    if let Some(text) = saman::lock(judge).look(&saman::stall::holders(held)) {
        // the first stall is the one the test fails with
        saman::lock(said).get_or_insert(text);
    }
}

impl Drop for StallCheck {
    fn drop(&mut self) {
        if let Some(t) = self.thread.take() {
            t.detach();
        }
        let said = saman::lock(&self.said).take();
        if let Some(text) = said
            && !std::thread::panicking()
        {
            panic!("a task held a thread of the runtime: {text}");
        }
    }
}

#[cfg(test)]
mod tests;
