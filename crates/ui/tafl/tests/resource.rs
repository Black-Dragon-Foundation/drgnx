//! Resources: a load starts when a reader pulls a new key, the old load is cancelled, a result for an old key is never
//! shown, `Pending` keeps the last ready value, and a failed load retries on command.
//! test-pattern: the loader's tasks wait on a gate per key (`saman::Cancel`), so the test decides when each load ends;
//! a guard in each task's future reports when the pool dropped it (a cancelled load).

use crate::common;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tafl::{Load, Origin, Stage};

const FRAME: Duration = Duration::from_millis(4);

/// The loads a test runs: a pool, a release gate per key, the keys asked for, a token per key cancelled when that load's
/// future is dropped, and the keys whose load fails.
struct Loads {
    pool: Arc<saman::Executor>,
    gates: Mutex<HashMap<u32, saman::Cancel>>,
    gone: Mutex<HashMap<u32, saman::Cancel>>,
    asked: Mutex<Vec<u32>>,
    failing: Mutex<HashSet<u32>>,
}

/// Cancels its token when the load's future is dropped (ended or cancelled).
struct Guard(saman::Cancel);

impl Drop for Guard {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

impl Loads {
    fn new() -> Arc<Loads> {
        Arc::new(Loads {
            pool: Arc::new(saman::Executor::new(2).expect("the loads' pool")),
            gates: Mutex::new(HashMap::new()),
            gone: Mutex::new(HashMap::new()),
            asked: Mutex::new(Vec::new()),
            failing: Mutex::new(HashSet::new()),
        })
    }

    fn gate(&self, k: u32) -> saman::Cancel {
        saman::lock(&self.gates).entry(k).or_default().clone()
    }

    fn gone(&self, k: u32) -> saman::Cancel {
        saman::lock(&self.gone).entry(k).or_default().clone()
    }

    /// Let key K's load end.
    fn release(&self, k: u32) {
        self.gate(k).cancel();
    }

    fn asked(&self) -> Vec<u32> {
        saman::lock(&self.asked).clone()
    }

    fn fail(&self, k: u32, on: bool) {
        let mut f = saman::lock(&self.failing);
        if on {
            f.insert(k);
        } else {
            f.remove(&k);
        }
    }

    /// The loader: "v<key>" once key's gate is released, or an error while the key fails.
    fn loader(self: &Arc<Self>) -> impl Fn(u32) -> saman::Task<villa::Result<String>> + 'static {
        let l = self.clone();
        move |k| {
            saman::lock(&l.asked).push(k);
            let gate = l.gate(k);
            let guard = Guard(l.gone(k));
            let fails = saman::lock(&l.failing).contains(&k);
            l.pool.spawn("test-load", async move {
                let _guard = guard;
                gate.cancelled().await;
                if fails {
                    Err(villa::Error::unavailable("The source is down."))
                } else {
                    Ok(format!("v{k}"))
                }
            })
        }
    }
}

#[test]
fn a_resource_loads_when_its_key_changes_and_cancels_the_old_load() {
    let (_sb, mut e) = common::engine();
    let l = Loads::new();
    let s = e.slab(common::key("search", &[]));
    let q = e.state(s, 1u32);
    let res = e.resource(s, move |r| q.get(r), l.loader());
    let view = e.formula(s, Stage::Items, move |r| res.get(r));
    assert_eq!(e.pull(view), Load::Pending(None));
    assert_eq!(l.asked(), vec![1], "a pulled resource started no load");
    e.write(Origin::User, |w| q.set(w, 2));
    assert_eq!(e.pull(view), Load::Pending(None));
    assert_eq!(l.asked(), vec![1, 2], "a new key started no load");
    // the old load's future is dropped by the pool (it waits on a gate nobody opens)
    l.pool.block_on(l.gone(1).cancelled());
    l.release(2);
    e.settle_blocking();
    assert_eq!(e.pull(view), Load::Ready("v2".to_string()));
    e.frame(&[view.id()], FRAME);
    assert_eq!(l.asked(), vec![1, 2], "a landed result loaded again");
    assert_eq!(e.stats().jobs, 0);
}

#[test]
fn a_late_result_for_an_old_key_is_dropped() {
    let (_sb, mut e) = common::engine();
    let l = Loads::new();
    let s = e.slab(common::key("search", &[]));
    let q = e.state(s, 1u32);
    let res = e.resource(s, move |r| q.get(r), l.loader());
    let view = e.formula(s, Stage::Items, move |r| res.get(r));
    assert_eq!(e.pull(view), Load::Pending(None));
    assert_eq!(l.asked(), vec![1], "a pulled resource started no load");
    // key 1's result lands, but the key changes before anyone reads it
    l.release(1);
    e.settle_blocking();
    e.write(Origin::User, |w| q.set(w, 2));
    assert_eq!(
        e.pull(view),
        Load::Pending(None),
        "the old key's result was shown"
    );
    l.release(2);
    e.settle_blocking();
    assert_eq!(e.pull(view), Load::Ready("v2".to_string()));
}

#[test]
fn pending_keeps_the_last_ready_value_as_stale() {
    let (_sb, mut e) = common::engine();
    let l = Loads::new();
    let s = e.slab(common::key("search", &[]));
    let q = e.state(s, 1u32);
    let res = e.resource(s, move |r| q.get(r), l.loader());
    let view = e.formula(s, Stage::Items, move |r| res.get(r));
    assert_eq!(e.pull(view), Load::Pending(None));
    l.release(1);
    e.settle_blocking();
    assert_eq!(e.pull(view), Load::Ready("v1".to_string()));
    e.write(Origin::User, |w| q.set(w, 2));
    let shown = e.pull(view);
    assert_eq!(shown, Load::Pending(Some("v1".to_string())));
    assert_eq!(shown.stale().map(String::as_str), Some("v1"));
    l.release(2);
    e.settle_blocking();
    let shown = e.pull(view);
    assert_eq!(shown.ready().map(String::as_str), Some("v2"));
    assert_eq!(shown.stale(), None);
}

#[test]
fn a_resource_nobody_reads_never_loads() {
    let (_sb, mut e) = common::engine();
    let l = Loads::new();
    let s = e.slab(common::key("search", &[]));
    let q = e.state(s, 1u32);
    let res = e.resource(s, move |r| q.get(r), l.loader());
    for v in 2..5 {
        e.write(Origin::User, |w| q.set(w, v));
        e.frame(&[], FRAME);
    }
    assert!(l.asked().is_empty(), "an unread resource loaded");
    assert_eq!(e.stats().jobs, 0);
    // the first reader is the demand
    let view = e.formula(s, Stage::Items, move |r| res.get(r));
    assert_eq!(e.pull(view), Load::Pending(None));
    assert_eq!(l.asked(), vec![4], "the first read started no load");
    assert_eq!(e.stats().jobs, 1);
}

#[test]
fn a_failed_load_is_failed_with_the_error_and_retries_on_command() {
    let (_sb, mut e) = common::engine();
    let l = Loads::new();
    let s = e.slab(common::key("search", &[]));
    let q = e.state(s, 1u32);
    let res = e.resource(s, move |r| q.get(r), l.loader());
    let view = e.formula(s, Stage::Items, move |r| res.get(r));
    l.fail(1, true);
    assert_eq!(e.pull(view), Load::Pending(None));
    l.release(1);
    e.settle_blocking();
    match e.pull(view) {
        Load::Failed(err) => {
            assert_eq!(err.kind(), villa::Kind::Unavailable);
            assert_eq!(err.message(), "The source is down.");
        }
        other => panic!("a failed load shows {other:?}"),
    }
    // the same key does not load again by itself
    e.frame(&[view.id()], FRAME);
    assert_eq!(l.asked(), vec![1]);
    // the retry command loads the same key again
    l.fail(1, false);
    e.write(Origin::User, |w| res.retry(w));
    assert_eq!(e.pull(view), Load::Pending(None));
    assert_eq!(l.asked(), vec![1, 1], "a retry started no load");
    e.settle_blocking();
    assert_eq!(e.pull(view), Load::Ready("v1".to_string()));
}
