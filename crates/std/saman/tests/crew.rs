//! [`saman::crew::Crew`]: the threads that help a caller with work in parts. Each part goes to one thread, a call ends when
//! every thread is out of it, also after a panic, and callers share the threads.
//!
//! test-pattern: thread (T): the parts wait for each other on a condition that the test controls (never a sleep), and every
//! wait has a bound that fails the test.

use saman::crew::Crew;
use saman::tree::End;
use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, PoisonError};
use std::time::Duration;

/// How long a part waits for another one before the test fails.
const BOUND: Duration = Duration::from_secs(20);

/// A count that parts wait for.
#[derive(Default)]
struct Count {
    n: Mutex<usize>,
    more: Condvar,
}

impl Count {
    /// One more.
    fn add(&self) {
        *saman::lock(&self.n) += 1;
        self.more.notify_all();
    }

    /// Wait until there are N.
    #[track_caller]
    fn wait(&self, n: usize) {
        let (count, waited) = self
            .more
            .wait_timeout_while(saman::lock(&self.n), BOUND, |c| *c < n)
            .unwrap_or_else(PoisonError::into_inner);
        let count = *count;
        assert!(!waited.timed_out(), "only {count} of {n} came");
    }
}

/// CREW's threads end, each when it is asked.
fn end(crew: Crew, n: usize) {
    assert_eq!(crew.threads(), n);
    let ends = crew.end(BOUND);
    assert_eq!(ends, vec![End::Stopped; n]);
}

#[test]
fn each_part_goes_to_one_thread() {
    let crew = Crew::default();
    // the parts are the caller's, and are written in place
    let mut rows = vec![0u32; 1000];
    let come = Count::default();
    for round in 1..=20 {
        let parts: Vec<(usize, &mut [u32])> = rows.chunks_mut(7).enumerate().collect();
        let count = parts.len();
        let mut done = crew
            .each(4, parts, |(n, part)| {
                for v in part {
                    *v += 1;
                }
                if round == 1 && n < 4 {
                    // four threads are in the work at the same time
                    come.add();
                    come.wait(4);
                }
                n
            })
            .unwrap();
        done.sort_unstable();
        assert_eq!(done, (0..count).collect::<Vec<_>>());
        assert!(rows.iter().all(|v| *v == round), "round {round}");
    }
    end(crew, 3);
}

/// Work for one thread stays on the caller's, and makes no other.
#[test]
fn work_for_one_thread_makes_none() {
    let crew = Crew::default();
    let here = std::thread::current().id();
    for (threads, parts) in [(1, 9), (0, 9), (8, 1), (8, 0)] {
        let on = crew
            .each(threads, vec![(); parts], |()| std::thread::current().id())
            .unwrap();
        assert_eq!(on, vec![here; parts]);
    }
    end(crew, 0);
}

/// The threads are made once.
#[test]
fn the_threads_stay_for_the_next_call() {
    let crew = Crew::default();
    let mut ids = HashSet::new();
    for _ in 0..50 {
        let come = Count::default();
        let on = crew.each(3, vec![(); 3], |()| {
            come.add();
            come.wait(3);
            std::thread::current().id()
        });
        ids.extend(on.unwrap());
    }
    assert_eq!(ids.len(), 3);
    end(crew, 2);
}

/// A part panics on a helper or on the caller's thread, while another part runs: the call ends when that one is through, the
/// parts that are left are dropped, and the crew works on.
#[test]
fn a_panic_ends_the_call_and_not_the_crew() {
    let crew = Crew::default();
    let here = std::thread::current().id();
    for on_a_helper in [true, false] {
        let (come, broken) = (Count::default(), Count::default());
        let ran = AtomicUsize::new(0);
        let through = AtomicUsize::new(0);
        let e = crew
            .each(2, (0..100).collect(), |_: i32| {
                ran.fetch_add(1, Ordering::SeqCst);
                come.add();
                // both threads are in a part
                come.wait(2);
                if (std::thread::current().id() != here) == on_a_helper {
                    broken.add();
                    panic!("a part is broken");
                }
                broken.wait(1);
                // time for the call to end too early, if it does not wait for this part
                for _ in 0..20_000 {
                    std::thread::yield_now();
                }
                through.fetch_add(1, Ordering::SeqCst);
            })
            .expect_err("a part panicked");
        assert_eq!(e.to_string(), "a part is broken");
        // the other thread can take parts until the panic is caught, and all that it took are through
        let (ran, through) = (ran.into_inner(), through.into_inner());
        assert!(through >= 1);
        assert_eq!(ran, through + 1);
        let ok = crew.each(2, vec![1, 2, 3], |n| n * 2).unwrap();
        assert_eq!(ok.iter().sum::<i32>(), 12);
    }
    end(crew, 1);
}

/// An item that is broken when it is dropped, when it has a count: that says that it was dropped.
struct Fragile<'a>(Option<&'a Count>);

impl Drop for Fragile<'_> {
    fn drop(&mut self) {
        if let Some(gone) = self.0 {
            gone.add();
            panic!("an item that was left is broken too");
        }
    }
}

/// A part panics on a helper, and so does the drop of an item that is left: the answer is the first panic, not a list that
/// lacks something, and the crew works on.
#[test]
fn a_panic_is_kept_when_an_item_that_is_left_panics_too() {
    let crew = Crew::default();
    let here = std::thread::current().id();
    let (come, gone) = (Count::default(), Count::default());
    let items = vec![Fragile(None), Fragile(None), Fragile(Some(&gone))];
    let done = crew.each(2, items, |_part| {
        come.add();
        come.wait(2);
        assert!(std::thread::current().id() == here, "a part is broken");
        // the helper drops the last item, so this thread never takes it
        gone.wait(1);
    });
    let e = done.expect_err("a part panicked");
    assert_eq!(e.to_string(), "a part is broken");
    let ok = crew.each(2, vec![1, 2, 3], |n| n * 2).unwrap();
    assert_eq!(ok.iter().sum::<i32>(), 12);
    crew.end(BOUND);
}

/// The system gives no thread: the caller does all of the work. When there is room again, the next call has its helpers.
#[cfg(target_os = "linux")]
#[test]
fn a_crew_without_threads_does_the_work() {
    use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
    let crew = Crew::default();
    let here = std::thread::current().id();
    let parts = vec![(); 100];
    // no new memory for this process, so none for the stack of a thread
    let was = getrlimit(Resource::As);
    let none = Rlimit {
        current: Some(4096),
        maximum: was.maximum,
    };
    setrlimit(Resource::As, none).unwrap();
    let on = crew.each(4, parts, |()| std::thread::current().id());
    let threads = crew.threads();
    setrlimit(Resource::As, was).unwrap();
    assert_eq!(threads, 0);
    assert_eq!(on.unwrap(), vec![here; 100]);
    let come = Count::default();
    let on = crew.each(4, vec![(); 4], |()| {
        come.add();
        come.wait(4);
        std::thread::current().id()
    });
    assert_eq!(on.unwrap().into_iter().collect::<HashSet<_>>().len(), 4);
    end(crew, 3);
}

/// The helpers have the priority of the thread that made them, also when that one is not the default.
#[cfg(target_os = "linux")]
#[test]
fn the_helpers_inherit_a_priority() {
    use rustix::process::{getpriority_process, setpriority_process};
    // with no process named, Linux answers for the thread that asks
    let mine = || getpriority_process(None).unwrap();
    let before = mine();
    setpriority_process(None, before + 3).unwrap();
    let crew = Crew::default();
    let come = Count::default();
    let all = crew.each(3, vec![(); 3], |()| {
        come.add();
        come.wait(3);
        mine()
    });
    assert_eq!(all.unwrap(), vec![before + 3; 3]);
    end(crew, 2);
}

/// Several callers at the same time, and a part that calls the crew itself: a call waits for no helper, so none waits for
/// another.
#[test]
fn callers_share_the_threads() {
    let crew = Crew::default();
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| {
                for _ in 0..50 {
                    let sums = crew.each(3, (0..10u64).collect(), |n| {
                        let inner = crew.each(3, (0..n).collect(), |i| i).unwrap();
                        inner.iter().sum::<u64>()
                    });
                    assert_eq!(sums.unwrap().iter().sum::<u64>(), 120);
                }
            });
        }
    });
    end(crew, 2);
}
