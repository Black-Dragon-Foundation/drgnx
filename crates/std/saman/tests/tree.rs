//! The stop tree (`saman::tree`): every owner ends, last started first, within a bound, with a typed end; a tree dropped
//! with a live owner names it.
//!
//! test-pattern: pure (D): the owners are closures a test controls, the bounds read `stund::Manual`, and a wait advances
//! the clock only once every owner that can end has ended, so nothing depends on how fast the machine is.

use saman::tree::{Boxed, End, Kind, Mode, Spec, Tree, WITHIN};
use saman::{Cancel, lock};
use std::future::Future;
use std::sync::{Arc, Mutex};
use stund::Manual;

/// The names an owner of the property test has, by number.
const NAMES: [&str; 48] = [
    "o0", "o1", "o2", "o3", "o4", "o5", "o6", "o7", "o8", "o9", "o10", "o11", "o12", "o13", "o14",
    "o15", "o16", "o17", "o18", "o19", "o20", "o21", "o22", "o23", "o24", "o25", "o26", "o27",
    "o28", "o29", "o30", "o31", "o32", "o33", "o34", "o35", "o36", "o37", "o38", "o39", "o40",
    "o41", "o42", "o43", "o44", "o45", "o46", "o47",
];

/// FUT to its end on the clock CLOCK: the clock moves by the bound only after every owner that can end has had many turns,
/// so what is still waiting is stuck.
async fn drive<F: Future>(clock: &Manual, fut: F) -> F::Output {
    let mut fut = std::pin::pin!(fut);
    loop {
        for _ in 0..16 {
            tokio::select! {
                biased;
                v = &mut fut => return v,
                () = tokio::task::yield_now() => {}
            }
        }
        if clock.sleepers() > 0 {
            clock.advance(WITHIN);
        }
    }
}

/// An owner that ends at once, and says in LOG when it was asked (`ask:NAME`) and when it ended (`end:NAME`).
fn owner(tree: &Tree, name: &'static str, log: &Arc<Mutex<Vec<String>>>) {
    let log = log.clone();
    tree.add(Spec::new(name, Kind::Thread), move || {
        lock(&log).push(format!("ask:{name}"));
        Box::pin(async move {
            tokio::task::yield_now().await;
            lock(&log).push(format!("end:{name}"));
            End::Stopped
        })
    });
}

/// An owner whose end never comes.
fn stuck(tree: &Tree, name: &'static str, said: &'static str) {
    tree.add(
        Spec::new(name, Kind::Thread).state(move || said.to_string()),
        || Box::pin(std::future::pending::<End>()),
    );
}

#[test]
#[should_panic(expected = "was dropped with live owners: the-owner")]
fn a_tree_dropped_with_a_live_owner_names_it() {
    let tree = Tree::strict("t", Mode::InOrder);
    tree.add(Spec::new("the-owner", Kind::Task), || {
        Box::pin(async { End::Stopped })
    });
    drop(tree);
}

#[test]
fn a_tree_that_ended_drops_clean_and_a_lenient_tree_asks_its_owner() {
    saman::block_on_current(async move {
        let strict = Tree::strict("t", Mode::InOrder);
        let log = Arc::new(Mutex::new(Vec::new()));
        owner(&strict, "a", &log);
        strict.stop(&Cancel::new()).await;
        drop(strict);
        let lenient = Tree::new("l", Mode::InOrder);
        owner(&lenient, "late", &log);
        lock(&log).clear();
        drop(lenient);
        assert_eq!(*lock(&log), vec!["ask:late"], "the drop asked the owner");
    })
}

#[test]
fn the_stop_runs_in_reverse_start_order_and_asks_each_after_the_one_before_ended() {
    saman::block_on_current(async move {
        let tree = Tree::strict("t", Mode::InOrder);
        let log = Arc::new(Mutex::new(Vec::new()));
        for name in ["a", "b", "c"] {
            owner(&tree, name, &log);
        }
        let ends = tree.stop(&Cancel::new()).await;
        let paths: Vec<&str> = ends.iter().map(|(p, _)| p.as_str()).collect();
        assert_eq!(paths, ["t/c", "t/b", "t/a"]);
        assert!(ends.iter().all(|(_, e)| *e == End::Stopped));
        assert_eq!(
            *lock(&log),
            ["ask:c", "end:c", "ask:b", "end:b", "ask:a", "end:a"],
            "each is asked only once the owner that started after it has ended"
        );
    })
}

#[test]
fn a_together_tree_asks_all_at_once_last_started_first() {
    saman::block_on_current(async move {
        let tree = Tree::strict("t", Mode::Together);
        let log = Arc::new(Mutex::new(Vec::new()));
        for name in ["a", "b", "c"] {
            owner(&tree, name, &log);
        }
        let ends = tree.stop(&Cancel::new()).await;
        assert_eq!(ends.len(), 3);
        let asks: Vec<String> = lock(&log)
            .iter()
            .filter(|l| l.starts_with("ask:"))
            .cloned()
            .collect();
        assert_eq!(asks, ["ask:c", "ask:b", "ask:a"]);
        assert_eq!(
            lock(&log)[..3],
            ["ask:c", "ask:b", "ask:a"],
            "every ask comes before any end"
        );
    })
}

#[test]
fn an_owner_past_its_bound_ends_stuck_with_what_it_says_of_itself() {
    let clock = Manual::default();
    let _clock = clock.on_this_thread();
    saman::block_on_current(async move {
        let tree = Tree::strict("t", Mode::InOrder);
        let log = Arc::new(Mutex::new(Vec::new()));
        owner(&tree, "fine", &log);
        stuck(&tree, "hung", "3 requests queued, running a write");
        let ends = drive(&clock, tree.stop(&Cancel::new())).await;
        assert_eq!(
            ends.as_slice(),
            [
                (
                    "t/hung".to_string(),
                    End::Stuck {
                        after: WITHIN,
                        call: "3 requests queued, running a write".to_string()
                    }
                ),
                ("t/fine".to_string(), End::Stopped),
            ],
            "the stuck owner is named, the stop goes on to the owner before it"
        );
    })
}

#[test]
fn an_unbounded_owner_is_cut_by_the_abandon_token_and_not_before() {
    saman::block_on_current(async move {
        let tree = Tree::strict("t", Mode::InOrder);
        tree.add(Spec::new("store", Kind::Store), || -> Boxed<End> {
            Box::pin(std::future::pending())
        });
        let abandon = Cancel::new();
        let mut stop = std::pin::pin!(tree.stop(&abandon));
        for _ in 0..16 {
            tokio::select! {
                biased;
                _ = &mut stop => panic!("an unbounded owner ended with no answer and no abandon"),
                () = tokio::task::yield_now() => {}
            }
        }
        abandon.cancel();
        let ends = stop.await;
        assert_eq!(ends.as_slice(), [("t/store".to_string(), End::Abandoned)]);
    })
}

#[test]
fn a_task_ends_stopped_and_one_that_ended_before_is_finished() {
    saman::block_on_current(async move {
        let tree = Tree::strict("t", Mode::InOrder);
        tree.task("long", std::future::pending::<()>());
        tree.task("short", async {});
        // the short one runs to its end before the stop
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
        let ends = tree.stop(&Cancel::new()).await;
        assert_eq!(
            ends.as_slice(),
            [
                ("t/short".to_string(), End::Finished),
                ("t/long".to_string(), End::Stopped)
            ]
        );
    })
}

#[test]
fn a_task_that_panicked_ends_panicked() {
    saman::block_on_current(async move {
        let tree = Tree::strict("t", Mode::InOrder);
        tree.task("bad", async {
            panic!("a task of the test panics");
        });
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
        let ends = tree.stop(&Cancel::new()).await;
        assert_eq!(ends.as_slice(), [("t/bad".to_string(), End::Panicked)]);
    })
}

#[test]
fn a_sub_tree_ends_as_one_entry_where_it_started_and_a_kept_owner_is_listed() {
    saman::block_on_current(async move {
        let tree = Tree::strict("root", Mode::InOrder);
        let log = Arc::new(Mutex::new(Vec::new()));
        owner(&tree, "a", &log);
        let sub = tree.sub("s", Mode::Together);
        owner(&sub, "x", &log);
        owner(&sub, "y", &log);
        tree.kept("control", "it ends the process: it ends last");
        owner(&tree, "b", &log);
        assert_eq!(tree.names(), ["a", "s/x", "s/y", "control", "b"]);
        let ends = tree.stop(&Cancel::new()).await;
        let paths: Vec<&str> = ends.iter().map(|(p, _)| p.as_str()).collect();
        assert_eq!(
            paths,
            ["root/b", "root/control", "root/s/y", "root/s/x", "root/a"]
        );
        assert_eq!(
            ends[1].1,
            End::Kept("it ends the process: it ends last"),
            "a kept owner is listed and not ended"
        );
    })
}

#[test]
fn a_stop_during_a_stop_waits_for_it_and_a_stop_after_gives_the_same_list() {
    saman::block_on_current(async move {
        let tree = Tree::strict("t", Mode::InOrder);
        let log = Arc::new(Mutex::new(Vec::new()));
        owner(&tree, "a", &log);
        let abandon = Cancel::new();
        let (first, second) = tokio::join!(tree.stop(&abandon), tree.stop(&abandon));
        assert!(Arc::ptr_eq(&first, &second), "one stop, one list");
        assert_eq!(lock(&log).iter().filter(|l| *l == "ask:a").count(), 1);
        assert!(Arc::ptr_eq(&first, &tree.stop(&abandon).await));
    })
}

#[test]
fn an_owner_started_after_the_stop_is_asked_at_once() {
    saman::block_on_current(async move {
        let tree = Tree::strict("t", Mode::InOrder);
        tree.stop(&Cancel::new()).await;
        let log = Arc::new(Mutex::new(Vec::new()));
        owner(&tree, "late", &log);
        assert_eq!(*lock(&log), ["ask:late"]);
        assert!(tree.names().is_empty(), "nothing late stays in the tree");
    })
}

#[test]
fn a_store_owners_end_comes_only_after_its_thread_is_joined() {
    saman::block_on_current(async move {
        let tree = Tree::strict("t", Mode::InOrder);
        let held = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let (ask, asked) = std::sync::mpsc::channel::<()>();
        let h = held.clone();
        let thread = saman::spawn_thread("tree-test-store", move |_b| {
            // the thread holds its "lease" until it is asked, then lets it go as it ends
            saman::delivered(asked.recv(), "the test store");
            h.store(false, std::sync::atomic::Ordering::SeqCst);
        })
        .unwrap();
        assert!(saman::live_threads().contains(&"tree-test-store".to_string()));
        tree.blocking(Spec::new("store", Kind::Store), move |_b| {
            saman::delivered(ask.send(()), "the test store's ask");
            thread.join().unwrap();
        });
        let ends = tree.stop(&Cancel::new()).await;
        assert_eq!(ends.as_slice(), [("t/store".to_string(), End::Stopped)]);
        assert!(
            !held.load(std::sync::atomic::Ordering::SeqCst),
            "the end was given after the thread let its lease go"
        );
        assert!(!saman::live_threads().contains(&"tree-test-store".to_string()));
    })
}

#[test]
fn a_stuck_blocking_owner_does_not_hold_the_runtimes_drop() {
    let clock = Manual::default();
    let _clock = clock.on_this_thread();
    let ex = saman::Executor::new(1).expect("a pool");
    let (release, held) = std::sync::mpsc::channel::<()>();
    let end = ex.block_on(async {
        let tree = Tree::strict("t", Mode::InOrder);
        // an owner whose stop waits on a channel: it does not come until the test lets it
        tree.blocking(Spec::new("hung", Kind::Thread), move |_b| {
            saman::delivered(held.recv(), "the test owner's hold");
        });
        drive(&clock, tree.stop(&Cancel::new())).await
    });
    assert!(
        matches!(end.as_slice(), [(p, End::Stuck { .. })] if p == "t/hung"),
        "the owner is Stuck at its bound: {end:?}"
    );
    // the runtime goes on a helper thread: a stop that sat on the runtime's blocking pool would hold this drop
    let (dropped, ended) = std::sync::mpsc::channel::<()>();
    saman::spawn_thread("tree-test-runtime-drop", move |_b| {
        drop(ex);
        saman::delivered(dropped.send(()), "the drop's end");
    })
    .expect("a helper thread");
    let in_time = ended.recv_timeout(std::time::Duration::from_secs(2));
    saman::delivered(release.send(()), "the owner's release");
    assert!(
        in_time.is_ok(),
        "the runtime's drop waited for the stuck owner"
    );
}

#[test]
fn a_thread_owner_ends_with_no_pool_thread() {
    let ex = saman::Executor::tuned(1, |b| {
        b.max_blocking_threads(1);
    })
    .expect("a pool");
    // the pool's one blocking thread is held for the whole stop
    let (hold, held) = std::sync::mpsc::channel::<()>();
    let pool = ex.handle();
    let _in_pool = pool.enter();
    let _hold = saman::spawn_blocking("tree-test-hold", move |_b| {
        saman::delivered(held.recv(), "the pool's hold");
    });
    let ends = ex.block_on(async {
        let tree = Tree::strict("t", Mode::InOrder);
        let (ask_tx, asked) = std::sync::mpsc::channel::<()>();
        let ask_tx = Mutex::new(ask_tx);
        let thread = saman::owner::ThreadEnd::start(
            "tree-test-thread-owner",
            move || {
                saman::delivered(lock(&ask_tx).send(()), "the owner's ask");
            },
            move |_b| {
                saman::delivered(asked.recv(), "the owner's wait for its ask");
            },
        )
        .expect("a thread");
        tree.thread(Spec::new("owner", Kind::Thread), thread);
        tree.stop(&Cancel::new()).await
    });
    saman::delivered(hold.send(()), "the hold's release");
    assert_eq!(ends.as_slice(), [("t/owner".to_string(), End::Stopped)]);
}

#[test]
fn a_restarted_tree_ends_only_what_started_after_the_restart() {
    saman::block_on_current(async move {
        let tree = Tree::strict("t", Mode::InOrder);
        let log = Arc::new(Mutex::new(Vec::new()));
        owner(&tree, "old", &log);
        let first = tree.stop(&Cancel::new()).await;
        tree.restart();
        owner(&tree, "new", &log);
        let second = tree.stop(&Cancel::new()).await;
        assert_eq!(first.as_slice(), [("t/old".to_string(), End::Stopped)]);
        assert_eq!(second.as_slice(), [("t/new".to_string(), End::Stopped)]);
    })
}

/// One step of the property test.
#[derive(Clone, Debug)]
enum Op {
    /// A new owner; it hangs (never ends) when true.
    Start(bool),
    Stop,
    /// The same stop again.
    StopAgain,
    Restart,
}

/// The sequence of steps SEED stands for (a fixed generator: the same seeds every run, so a failure names its seed).
fn ops_of(seed: u64) -> Vec<Op> {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut next = move || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    let len = 1 + next() % 39;
    (0..len)
        .map(|_| match next() % 9 {
            0..=3 => Op::Start(next() % 2 == 0),
            4 | 5 => Op::Stop,
            6 => Op::StopAgain,
            _ => Op::Restart,
        })
        .collect()
}

/// Over any sequence of starts, stops, stops again and restarts, with owners that hang: every owner has exactly one end, a
/// hung one is `Stuck` with its state, the asks go in reverse start order, a second stop gives the list of the first, and
/// a restarted tree ends only what started after the restart. 300 sequences from fixed seeds.
#[test]
fn any_start_stop_restart_sequence_keeps_the_tree_rules() {
    for seed in 0..300 {
        run_sequence(ops_of(seed));
    }
}

fn run_sequence(ops: Vec<Op>) {
    {
        let clock = Manual::default();
        let _clock = clock.on_this_thread();
        saman::block_on_current(async move {
            let tree = Tree::strict("p", Mode::InOrder);
            let asks: Arc<Mutex<Vec<usize>>> = Arc::default();
            let abandon = Cancel::new();
            // (number, hangs) of the owners started since the last restart, in start order
            let mut started: Vec<(usize, bool)> = Vec::new();
            let mut next = 0;
            let mut last: Option<Arc<saman::tree::Ends>> = None;
            let check = |ends: &saman::tree::Ends, started: &[(usize, bool)], asked: &[usize]| {
                let want: Vec<(String, bool)> = started
                    .iter()
                    .rev()
                    .map(|(n, hangs)| (format!("p/{}", NAMES[*n]), *hangs))
                    .collect();
                assert_eq!(ends.len(), want.len(), "one end for each owner");
                for ((path, end), (wpath, hangs)) in ends.iter().zip(&want) {
                    assert_eq!(path, wpath, "reverse start order");
                    match (end, hangs) {
                        (End::Stuck { after, call }, true) => {
                            assert_eq!(*after, WITHIN);
                            assert!(!call.is_empty(), "a stuck owner says what it was in");
                        }
                        (End::Stopped, false) => {}
                        (other, hangs) => panic!("{path}: hangs {hangs}, ended {other}"),
                    }
                }
                let want_asks: Vec<usize> = started.iter().rev().map(|(n, _)| *n).collect();
                assert_eq!(asked, want_asks, "asked in reverse start order");
            };
            for op in ops {
                match op {
                    Op::Start(hangs) => {
                        if last.is_some() || next >= NAMES.len() {
                            continue;
                        }
                        let n = next;
                        next += 1;
                        started.push((n, hangs));
                        let asks = asks.clone();
                        tree.add(
                            Spec::new(NAMES[n], Kind::Thread).state(move || format!("owner {n}")),
                            move || {
                                lock(&asks).push(n);
                                if hangs {
                                    Box::pin(std::future::pending::<End>()) as Boxed<End>
                                } else {
                                    Box::pin(async { End::Stopped }) as Boxed<End>
                                }
                            },
                        );
                    }
                    Op::Stop => {
                        if last.is_some() {
                            continue;
                        }
                        let ends = drive(&clock, tree.stop(&abandon)).await;
                        check(&ends, &started, &lock(&asks));
                        last = Some(ends);
                    }
                    Op::StopAgain => {
                        if let Some(first) = &last {
                            let again = drive(&clock, tree.stop(&abandon)).await;
                            assert!(
                                Arc::ptr_eq(first, &again),
                                "a second stop gives the list of the first"
                            );
                        }
                    }
                    Op::Restart => {
                        if last.take().is_some() {
                            tree.restart();
                            started.clear();
                            lock(&asks).clear();
                        }
                    }
                }
            }
            if last.is_none() {
                let ends = drive(&clock, tree.stop(&abandon)).await;
                check(&ends, &started, &lock(&asks));
            }
        });
    }
}

#[test]
fn the_live_threads_name_a_thread_until_it_is_joined() {
    let (stop, stopped) = std::sync::mpsc::channel::<()>();
    let thread = saman::spawn_thread("live-test-thread", move |_b| {
        saman::delivered(stopped.recv(), "the live thread");
    })
    .unwrap();
    assert!(
        saman::live_threads().contains(&"live-test-thread".to_string()),
        "counted from the spawn on"
    );
    saman::delivered(stop.send(()), "the live thread's stop");
    thread.join().unwrap();
    assert!(
        !saman::live_threads().contains(&"live-test-thread".to_string()),
        "gone once the join returned"
    );
}
