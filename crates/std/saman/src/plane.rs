//! The control plane's threads (prevention B, docs/develop/standards/concurrency.md "The control plane"): a thread that
//! answers the runners and the user (the hub's queue owner, `serve`'s loop) marks itself with [`enter`], and the owner
//! crates' blocking primitives ask [`check`] before they wait (eitri's tree walk and removal, draugr's process waits,
//! stund's blocking sleep through the hook [`enter`] installs). An async owner (the registry's turn of a runner) is marked
//! in each poll ([`marked`]): the async dial in it waits off the thread and passes, a blocking call in it does not. A
//! wait on a marked thread is a fault: the work goes to a blocking class (`Blocking::off`, `serve`'s calls), which runs
//! on a thread of its own, unmarked.
//!
//! In a test that runs under raun's sandbox ([`strict`] on) the check panics with the call's name, so the test that walks
//! the path fails; elsewhere it says one warning per call site and goes on.

use std::cell::Cell;
use std::collections::BTreeSet;
use std::panic::Location;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

thread_local! {
    /// The control-plane thread this is, if it is one.
    static PLANE: Cell<Option<&'static str>> = const { Cell::new(None) };
    /// The units of work this thread's turns spent since the last read ([`spend`], [`turn_spent`]).
    static SPENT: Cell<u64> = const { Cell::new(0) };
}

/// A check on a marked thread panics (raun's sandbox sets it).
static STRICT: AtomicBool = AtomicBool::new(false);

/// The call sites already said, once each: the thread, the call and the line that made it.
static SAID: Mutex<BTreeSet<(&'static str, &'static str, &'static Location<'static>)>> =
    Mutex::new(BTreeSet::new());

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

/// Marks this thread as the control-plane thread NAME. The first mark gives stund the check for its blocking sleep
/// (stund can not name saman: saman depends on stund).
pub fn enter(name: &'static str) -> Plane {
    stund::on_blocking_wait(check);
    Plane {
        before: PLANE.with(|p| p.replace(Some(name))),
    }
}

/// This thread is no control-plane thread until the guard drops: the work of a blocking class that a test, driving its
/// owner by hand, runs on the owner's own thread (the work is the class's, never the plane's).
pub fn off() -> Plane {
    Plane {
        before: PLANE.with(|p| p.replace(None)),
    }
}

/// FUT, with the mark NAME on the thread only while FUT is polled: an async owner (the registry's turn of a runner)
/// is on the control plane in each of its steps, and the thread is free again between them.
pub async fn marked<F: std::future::Future>(name: &'static str, fut: F) -> F::Output {
    let mut fut = std::pin::pin!(fut);
    std::future::poll_fn(move |cx| {
        let _plane = enter(name);
        fut.as_mut().poll(cx)
    })
    .await
}

/// The control-plane thread this is; none: no such thread.
pub fn on() -> Option<&'static str> {
    PLANE.with(Cell::get)
}

/// Whether a check on a marked thread panics from now on (ON).
pub fn strict(on: bool) {
    STRICT.store(on, Ordering::SeqCst);
}

/// N units of work that grows with data (an entry of a tree walk, a row of the job store, a step of a key's walk) on
/// this thread: counted for the turn of a control-plane thread ([`turn_spent`]); off such a thread nothing is counted.
/// The model test reads the count to find a turn whose work grows with the data (prevention D, the scale check).
/// A release build counts nothing (the call costs one test of a constant); a debug build, which the tests run, counts.
pub fn spend(n: u64) {
    if cfg!(debug_assertions) && on().is_some() {
        SPENT.with(|s| s.set(s.get().saturating_add(n)));
    }
}

/// The units [`spend`] counted on this thread since the last call, and the count cleared.
pub fn turn_spent() -> u64 {
    SPENT.with(|s| s.replace(0))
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
    let at = Location::caller();
    if crate::lock(&SAID).insert((plane, what, at)) {
        tracing::warn!(
            plane,
            what,
            at = %at,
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
        // the work of a blocking class run by hand on the marked thread is no fault
        let off = off();
        check("eitri::remove_dir_all");
        drop(off);
        assert_eq!(on(), Some("owner"));
        drop(guard);
        assert_eq!(on(), None);
        check("after the guard");
        strict(false);
    }

    // [D] each site that waits on a marked thread is said, and only once: the first one does not hide the others
    #[test]
    fn each_site_of_one_call_is_said_once() {
        strict(false);
        let _guard = enter("owner");
        for _ in 0..2 {
            check("two sites");
            check("two sites");
        }
        let said = crate::lock(&SAID);
        assert_eq!(said.iter().filter(|s| s.1 == "two sites").count(), 2);
    }

    // [D] stund's blocking sleep asks the check too (through its hook: stund cannot depend on saman), so it fails on a
    // marked thread in strict mode
    #[test]
    fn a_blocking_sleep_on_a_marked_thread_fails_in_strict_mode() {
        strict(true);
        let guard = enter("owner");
        let caught = std::panic::catch_unwind(|| stund::sleep_blocking(std::time::Duration::ZERO));
        drop(guard);
        strict(false);
        let why = caught.expect_err("the blocking sleep is checked");
        let text = why.downcast_ref::<String>().cloned().unwrap_or_default();
        assert!(text.contains("stund::sleep_blocking"), "{text}");
    }

    // [D] a marked future is on the plane while it is polled, and the thread is free between its polls
    #[test]
    fn a_marked_future_is_on_the_plane_only_while_it_is_polled() {
        let seen = pollster::block_on(marked("registry", async { on() }));
        assert_eq!(seen, Some("registry"));
        assert_eq!(on(), None);
    }

    // [D] the work meter counts only on a marked thread, per turn: a read gives the units since the last read and clears
    // them
    #[test]
    fn the_meter_counts_only_on_a_marked_thread() {
        spend(3);
        assert_eq!(turn_spent(), 0, "an unmarked thread counts nothing");
        let guard = enter("owner");
        spend(5);
        spend(2);
        assert_eq!(turn_spent(), 7);
        assert_eq!(turn_spent(), 0, "the read cleared the count");
        spend(4);
        drop(guard);
        spend(9);
        assert_eq!(turn_spent(), 4, "only what the marked turn spent");
    }
}
