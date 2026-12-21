//! The control plane's threads (prevention B, docs/develop/standards/concurrency.md "The control plane"): a thread that
//! answers the runners and the user (the hub's queue owner, `serve`'s loop) marks itself with [`enter`], and the owner
//! crates' blocking primitives ask [`check`] before they wait (eitri's tree walk and removal, draugr's process waits). A
//! wait on a marked thread is a fault: the work goes to a blocking class (`Blocking::off`, `serve`'s calls), which runs
//! on a thread of its own, unmarked.
//!
//! In a test that runs under raun's sandbox ([`strict`] on) the check panics with the call's name, so the test that walks
//! the path fails; elsewhere it says one warning per call site and goes on.

use std::cell::Cell;
use std::collections::BTreeSet;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

thread_local! {
    /// The control-plane thread this is, if it is one.
    static PLANE: Cell<Option<&'static str>> = const { Cell::new(None) };
}

/// A check on a marked thread panics (raun's sandbox sets it).
static STRICT: AtomicBool = AtomicBool::new(false);

/// The call sites already said, once each.
static SAID: Mutex<BTreeSet<(&'static str, &'static str)>> = Mutex::new(BTreeSet::new());

/// This thread is control-plane thread NAME until the guard drops.
#[must_use = "the thread is marked only while the guard lives"]
pub struct Plane {
    before: Option<&'static str>,
}

impl Drop for Plane {
    fn drop(&mut self) {
        PLANE.with(|p| p.set(self.before));
    }
}

/// Marks this thread as the control-plane thread NAME.
pub fn enter(name: &'static str) -> Plane {
    Plane {
        before: PLANE.with(|p| p.replace(Some(name))),
    }
}

/// The control-plane thread this is; none: no such thread.
pub fn on() -> Option<&'static str> {
    PLANE.with(Cell::get)
}

/// Whether a check on a marked thread panics from now on (ON).
pub fn strict(on: bool) {
    STRICT.store(on, Ordering::SeqCst);
}

/// WHAT (a blocking call: `eitri::remove_dir_all`, `draugr::run`) is about to wait: a fault on a control-plane thread.
#[track_caller]
pub fn check(what: &'static str) {
    let Some(plane) = on() else {
        return;
    };
    if STRICT.load(Ordering::SeqCst) {
        panic!("{what} waits on the control-plane thread `{plane}`: send it to a blocking class");
    }
    if crate::lock(&SAID).insert((plane, what)) {
        tracing::warn!(
            plane,
            what,
            at = %std::panic::Location::caller(),
            "a blocking call on a control-plane thread: it holds every answer of the thread while it waits"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // [D] a marked thread is marked only while its guard lives, and a check there panics in strict mode; an unmarked
    // thread passes
    #[test]
    fn a_check_on_a_marked_thread_fails_in_strict_mode() {
        strict(true);
        check("unmarked");
        let guard = enter("owner");
        assert_eq!(on(), Some("owner"));
        let caught = std::panic::catch_unwind(|| check("eitri::remove_dir_all"));
        let why = caught.expect_err("the check panics");
        let text = why.downcast_ref::<String>().cloned().unwrap_or_default();
        assert!(
            text.contains("eitri::remove_dir_all") && text.contains("`owner`"),
            "{text}"
        );
        drop(guard);
        assert_eq!(on(), None);
        check("after the guard");
        strict(false);
    }
}
