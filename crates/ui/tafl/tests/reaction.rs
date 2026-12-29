//! Reactions: they run after the commit, in a frame, once with the last value; never inside a formula or a pull; a
//! direct self-write is refused and an indirect loop stops after 3 runs, each with a notice; and an engine with
//! resources and reactions does nothing while idle.

use crate::common;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::task::{Wake, Waker};
use std::time::Duration;

use tafl::{Load, Origin, Stage};

const FRAME: Duration = Duration::from_millis(4);

/// The values a reaction saw, in order.
type Seen = Rc<RefCell<Vec<u32>>>;

fn seen() -> Seen {
    Rc::new(RefCell::new(Vec::new()))
}

#[test]
fn a_reaction_runs_once_after_commit_with_the_last_value() {
    let (_sb, mut e) = common::engine();
    let s = e.slab(common::key("form", &[]));
    let src = e.state(s, 0u32);
    let out = e.state(s, 0u32);
    let log = seen();
    let l = log.clone();
    e.on_change(s, src, move |w, v| {
        l.borrow_mut().push(v);
        out.set(w, v * 10);
    });
    for v in 1..=3 {
        e.write(Origin::User, |w| src.set(w, v));
    }
    assert!(log.borrow().is_empty(), "a reaction ran inside a write");
    e.frame(&[], FRAME);
    assert_eq!(*log.borrow(), vec![3], "not one run with the last value");
    assert_eq!(e.peek(out), 30, "the reaction's write was lost");
    e.frame(&[], FRAME);
    assert_eq!(*log.borrow(), vec![3], "a reaction ran with no change");
    // an equal write is no change
    e.write(Origin::User, |w| src.set(w, 3));
    e.frame(&[], FRAME);
    assert_eq!(*log.borrow(), vec![3]);
}

#[test]
fn a_reaction_never_runs_inside_a_formula_or_layout() {
    let (_sb, mut e) = common::engine();
    let s = e.slab(common::key("form", &[]));
    let src = e.state(s, 1u32);
    let twice = e.formula(s, Stage::Formula, move |r| src.get(r) * 2);
    let view = e.formula(s, Stage::Measure, move |r| twice.get(r) + 1);
    let log = seen();
    let l = log.clone();
    e.on_change(s, twice, move |_w, v| l.borrow_mut().push(v));
    e.write(Origin::User, |w| src.set(w, 5));
    // the layout pulls the watched formula: the reaction waits for the frame's write phase
    assert_eq!(e.pull(view), 11);
    assert!(log.borrow().is_empty(), "a reaction ran inside a pull");
    e.frame(&[view.id()], FRAME);
    assert_eq!(*log.borrow(), vec![10]);
}

#[test]
fn a_direct_self_write_is_refused_and_an_indirect_loop_stops_after_3_runs_with_a_notice() {
    let (_sb, mut e) = common::engine();
    let s = e.slab(common::key("form", &[]));
    // direct: the reaction writes the state it watches
    let a = e.state(s, 0u32);
    e.on_change(s, a, move |w, v| a.set(w, v + 1));
    e.write(Origin::User, |w| a.set(w, 1));
    e.frame(&[], FRAME);
    assert_eq!(e.peek(a), 1, "a self-write was applied");
    let notices = e.take_notices();
    assert_eq!(notices.len(), 1, "notices: {notices:?}");
    assert!(
        notices[0].contains("writes the cell it watches"),
        "{notices:?}"
    );
    e.write(Origin::User, |w| a.set(w, 2));
    e.frame(&[], FRAME);
    assert_eq!(e.peek(a), 2, "a refused reaction still runs");
    assert!(e.take_notices().is_empty());
    // indirect: b's reaction writes c, c's writes b
    let b = e.state(s, 0u32);
    let c = e.state(s, 0u32);
    let runs = seen();
    let r = runs.clone();
    e.on_change(s, b, move |w, v| {
        r.borrow_mut().push(v);
        c.set(w, v + 1);
    });
    e.on_change(s, c, move |w, v| b.set(w, v + 1));
    e.write(Origin::User, |w| b.set(w, 1));
    e.frame(&[], FRAME);
    assert_eq!(
        *runs.borrow(),
        vec![1, 3, 5],
        "the loop did not stop after 3 runs"
    );
    let notices = e.take_notices();
    assert_eq!(notices.len(), 1, "notices: {notices:?}");
    assert!(notices[0].contains("stopped after 3 runs"), "{notices:?}");
    e.frame(&[], FRAME);
    assert_eq!(runs.borrow().len(), 3, "a stopped reaction ran again");
}

/// Counts the engine's wakes.
struct Wakes(AtomicU32);

impl Wake for Wakes {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

#[test]
fn an_idle_engine_with_resources_and_reactions_wakes_nothing() {
    let (sb, mut e) = common::engine();
    let pool = Arc::new(saman::Executor::new(1).expect("the loads' pool"));
    let s = e.slab(common::key("search", &[]));
    let q = e.state(s, 1u32);
    let p = pool.clone();
    let res = e.resource(
        s,
        move |r| q.get(r),
        move |k: u32| p.spawn("test-load", async move { Ok(k * 7) }),
    );
    let view = e.formula(s, Stage::Items, move |r| res.get(r));
    let log = seen();
    let l = log.clone();
    let shown = e.formula(s, Stage::Formula, move |r| match res.get(r) {
        Load::Ready(v) => v,
        _ => 0,
    });
    e.on_change(s, shown, move |_w, v| l.borrow_mut().push(v));
    assert_eq!(e.pull(view), Load::Pending(None));
    e.settle_blocking();
    e.frame(&[view.id()], FRAME);
    assert_eq!(e.pull(view), Load::Ready(7));
    assert_eq!(*log.borrow(), vec![7], "the reaction did not see the load");
    // idle from here
    let wakes = Arc::new(Wakes(AtomicU32::new(0)));
    e.set_waker(Waker::from(wakes.clone()));
    sb.advance(Duration::from_secs(600));
    assert_eq!(wakes.0.load(Ordering::SeqCst), 0, "an idle engine woke");
    assert_eq!(sb.clock().sleepers(), 0, "an idle engine armed a timer");
    let st = e.stats();
    assert_eq!((st.jobs, st.timers), (0, 0));
    assert!(e.request_frame(), "a frame stayed requested while idle");
}
