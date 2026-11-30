//! A task's wait for a blocking thread ([`crate::spawn_blocking`]), told to whoever asked: the hub's test clock marks
//! the task that waits, so a test's barrier waits for the thread's answer and what the task does with it
//! (docs/develop/hub.md, "The sequencer and the barrier"). Without a hook nothing is told.

use std::any::Any;
use std::panic::Location;
use std::sync::OnceLock;

/// Called as a wait for a blocking thread begins, on the task that will await it, with the line that started it (a
/// barrier's report names it); what it returns is dropped as the wait ends.
pub type Hook = fn(&'static Location<'static>) -> Box<dyn Any + Send>;

static HOOK: OnceLock<Hook> = OnceLock::new();

/// HOOK, for every blocking wait of this process from now on.  Once: a later call is ignored.
pub fn set(hook: Hook) {
    if HOOK.set(hook).is_err() {
        tracing::debug!("saman wait hook already set; the later one is ignored");
    }
}

/// The hook's guard for one wait (none without a hook), at the caller's line.
#[track_caller]
pub(crate) fn begin() -> Option<Box<dyn Any + Send>> {
    let at = Location::caller();
    HOOK.get().map(|h| h(at))
}
