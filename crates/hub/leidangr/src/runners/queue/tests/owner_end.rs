//! The owner thread's report, its rebuild after a panic, and its end (the runners queue owner-thread design, "Failure",
//! "Shutdown"): the report names the phase and its age on the hub's clock; a panic builds the queue again from the job
//! store and no running job ends; a stop answers every waiting ask with `Cancelled`; no thread stays; a release from an
//! older state is ignored; a check's end is told once, and again after a rebuild; the queue's rules hold over random
//! sequences, and through the thread with senders that run at once.
//! test-pattern: [D] pure, the queue fed by hand with the test seams `Queue::tick_gate` and `Queue::rebuild`; the report's
//! test moves a `stund::Manual` clock; one property test (`proptest`) over `Queue`'s own methods. Each test names the
//! batch part that turns it green.

use super::owner_tests::{owned, reached};
use super::*;
use proptest::prelude::*;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicUsize, Ordering};

/// The messages the owner holds, drained from OUT: whether one says the owner rebuilt its state.
fn rebuilt_told(out: &mut Option<mpsc::UnboundedReceiver<Out>>) -> bool {
    let Some(rx) = out.as_mut() else {
        return false;
    };
    let mut told = false;
    while let Ok(o) = rx.try_recv() {
        told |= o.rebuilt;
    }
    told
}

/// A panic inside a message of the owner thread.
async fn panic_in_owner(q: &Queue) -> villa::Result<()> {
    q.ask_owner(|_, _, _| {
        panic!("a test panic in a message of the owner thread");
    })
    .await
}

/// The queue with job `xbusy` running here (adopted), restored: it holds the machine's one slot.
fn busy_queue(
    b: &saman::Blocking,
    rt: &saman::Executor,
    dir: &std::path::Path,
) -> (TestQueue, Option<mpsc::UnboundedReceiver<Out>>) {
    let (q, _rx) = rt.drive(async { test_queue_unrestored(b, dir, None, true) });
    let out = q.take_out();
    let alive: std::collections::HashSet<String> = ["xbusy".to_string()].into();
    let restored = rt.drive(q.restore_owned(Kept::default(), alive));
    assert!(restored.is_ok(), "the restore ran: {restored:?}");
    (q, out)
}

/// Whether job ID runs here now.
fn runs_here(q: &Queue, id: &str) -> bool {
    q.job_on_owner(id).is_some_and(|j| j.phase.here())
}

// the report names what the owner does and for how long, on the hub's clock: a tick held at its start shows as a tick, its
// age is the clock's advance, and the batch's time is the clock's too. Green with the report on the hub clock (B5a).
#[test]
fn the_owner_report_names_the_phase_and_its_age() {
    saman::entry(|b| {
        let clock = stund::Manual::default();
        let _on = clock.on_this_thread();
        let rt = saman::Executor::new(2).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (q, _out) = owned(b, &rt, dir.path(), false);
        // the restore's disk sources pass ends on its own thread and comes back as a batch of its own: taken before the
        // tick, so the last batch is the tick's (the c46 gate: a late pass made the last batch 0 ms)
        q.disk_idle(b);
        q.settle_owner(false);
        let gate = q.tick_gate();
        gate.hold();
        q.tick_soon();
        assert!(
            reached("the owner's tick holds", || gate.parked() == 1),
            "the owner took the tick"
        );
        let first = q.owner_report();
        assert_eq!(first.phase, saman::owner::Phase::Tick, "{first:?}");
        assert_eq!(first.age_ms, 0, "the tick began at this reading: {first:?}");
        clock.advance(Duration::from_secs(5));
        let later = q.owner_report();
        assert_eq!(later.phase, saman::owner::Phase::Tick, "{later:?}");
        assert_eq!(later.since_ms, first.since_ms, "the same phase");
        assert_eq!(
            later.age_ms, 5000,
            "five virtual seconds in the tick: {later:?}"
        );
        gate.release();
        assert!(
            reached("the owner is idle", || {
                q.owner_report().phase == saman::owner::Phase::Idle
            }),
            "the tick ended"
        );
        let done = q.owner_report();
        assert_eq!(
            done.last_batch_ms, 5000,
            "the batch took what the clock said"
        );
        assert!(done.batches >= 2, "the restore and the tick: {done:?}");
    })
    .unwrap();
}

// a panic in a message of the owner builds the queue again from the job store: the asker gets an error, the slots of the
// old state are of an older generation, and no job that runs here ends (the job layer says which units live); a job that
// waited still waits, and the queue takes new submits. Green with the rebuild (B5a).
#[test]
fn a_panic_rebuilds_the_queue_and_no_running_job_ends() {
    saman::entry(|b| {
        let rt = saman::Executor::new(2).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (q, mut out) = busy_queue(b, &rt, dir.path());
        let waits = rt.block_on(q.submit_owned(here_job("x2", Priority::P3, 64)));
        assert!(matches!(waits, Ok(Ok(None))), "x2 waits for the one slot");
        assert!(runs_here(&q, "xbusy"), "xbusy runs here before the panic");
        let before = q.generation();
        let asked = rt.block_on(panic_in_owner(&q));
        assert!(
            asked.is_err(),
            "the asker of the message that panicked gets an error"
        );
        assert!(
            reached("the owner says it rebuilt", || rebuilt_told(&mut out)),
            "the job layer is told to run the restart story"
        );
        assert_eq!(q.generation(), before + 1, "a new state, a new generation");
        // the owner holds every message until the restart story has run, then goes on
        let alive: std::collections::HashSet<String> = ["xbusy".to_string()].into();
        let restored = rt.block_on(q.restore_owned(Kept::default(), alive));
        assert!(restored.is_ok(), "the restart story ran: {restored:?}");
        let barrier = rt.block_on(q.ask_owner(|_, _, _| ()));
        assert!(barrier.is_ok(), "the owner is up again: {barrier:?}");
        assert!(
            runs_here(&q, "xbusy"),
            "no running job ended: {:?}",
            q.job_on_owner("xbusy").map(|j| j.phase)
        );
        assert!(
            q.job_on_owner("x2")
                .is_some_and(|j| j.phase.ended().is_none()),
            "the job that waited still waits"
        );
        let next = rt.block_on(q.submit_owned(here_job("x3", Priority::P3, 64)));
        assert!(
            matches!(next, Ok(Ok(None))),
            "the rebuilt queue takes a submit"
        );
    })
    .unwrap();
}

// another file stands at `jobs.db` when the owner panics, and no write has seen it: the rebuild does not open that file, for
// it does not hold what the old writer wrote. The queue is down with the reason, and the file is not touched
#[test]
fn a_panic_after_jobs_db_was_replaced_opens_no_other_file() {
    saman::entry(|b| {
        let rt = saman::Executor::new(2).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (q, _out) = busy_queue(b, &rt, dir.path());
        let mut other = jb::Store::open_writer(b, &dir.path().join("other.db")).unwrap();
        other.close(b, jb::CLOSE_BOUND);
        super::writer::move_store(b, dir.path(), "jobs.db", "moved.db");
        super::writer::move_store(b, dir.path(), "other.db", "jobs.db");
        let theirs = eitri::fs::read(b, dir.path().join("jobs.db")).unwrap();
        let before = q.generation();
        assert!(rt.block_on(panic_in_owner(&q)).is_err(), "the owner panics");
        assert!(
            reached("the queue is down, or it rebuilt", || q.down().is_some()
                || q.generation() != before),
            "the owner ends its turn"
        );
        let why = q.down().map(str::to_string).unwrap_or_default();
        assert!(*q.down_watch().borrow(), "a follower is not told");
        for word in ["jobs.db", "replaced", "drgnx stop"] {
            assert!(why.contains(word), "{word:?} not in {why:?}");
        }
        assert_eq!(q.generation(), before, "no state is made from the file");
        let now = eitri::fs::read(b, dir.path().join("jobs.db")).unwrap();
        assert!(now == theirs, "the other file is not touched");
    })
    .unwrap();
}

// the stop of the owner answers every ask that waits behind it with `Cancelled`; a submit that entered the store before
// the stop is answered "it waits" (the store holds it, so the reply agrees); an ask after the owner ended gets
// `Cancelled` at once.
#[test]
fn cancel_answers_waiting_asks() {
    saman::entry(|b| {
        let rt = saman::Executor::new(2).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (q, _out) = owned(b, &rt, dir.path(), false);
        let gate = q.tick_gate();
        gate.hold();
        q.tick_soon();
        assert!(
            reached("the owner's tick holds", || gate.parked() == 1),
            "the owner took the tick"
        );
        // a submit, then the stop, then three asks: all wait in the mailbox behind the held tick
        let submit = {
            let q = q.clone();
            rt.spawn("test:submit", async move {
                q.submit_owned(here_job("x1", Priority::P3, 64)).await
            })
        };
        assert!(
            reached("the submit waits", || q.owner_depth() == 1),
            "the submit is in the mailbox"
        );
        q.stop_soon();
        let asks: Vec<_> = (0..3)
            .map(|_| {
                let q = q.clone();
                rt.spawn("test:ask", async move { q.ask_owner(|_, _, _| ()).await })
            })
            .collect();
        assert!(
            reached("the asks wait", || q.owner_depth() == 5),
            "the submit, the stop and the three asks wait"
        );
        gate.release();
        let kinds = rt.block_on(async {
            let mut kinds = vec![match submit.await {
                Ok(Ok(_)) => "answered".to_string(),
                Ok(Err(e)) | Err(e) => e.kind().to_string(),
            }];
            for a in asks {
                kinds.push(match a.await {
                    Ok(Ok(())) => "answered".to_string(),
                    Ok(Err(e)) | Err(e) => e.kind().to_string(),
                });
            }
            kinds
        });
        // the submit had entered the store before the stop: its answer says so (it waits), so the asker and the store agree;
        // never `Cancelled` for a job the store holds
        assert_eq!(
            kinds,
            vec!["answered", "cancelled", "cancelled", "cancelled"],
            "each waiting ask is cancelled; the submit, which the store holds, is answered"
        );
        assert!(q.end(b).is_some(), "the owner ended and its writer ended");
        assert!(
            q.read_jobs()
                .iter()
                .any(|j| j.id == "x1" && j.phase.ended().is_none()),
            "the store holds the job the submit entered"
        );
        let late = rt.block_on(q.ask_owner(|_, _, _| ()));
        assert_eq!(
            late.map_err(|e| e.kind()),
            Err(villa::Kind::Cancelled),
            "an ask after the end is cancelled at once"
        );
    })
    .unwrap();
}

/// How many owner threads of this process still run: the queue's own count, which each thread's closure lowers before
/// `join` returns. (The kernel's task list is not exact: a thread that `join` returned for may still show as running.)
fn owner_threads() -> usize {
    super::super::OWNER_THREADS.load(Ordering::SeqCst)
}

// a queue's owner thread is joined by its stop: after `stop` no thread named `runners-queue` stays, for a restored queue
// and for one that never was. The owner holds the queue itself, so the stop is the only end (never a last handle that
// drops on the owner thread). Green with the stop (stop tree T3).
#[test]
fn no_owner_thread_leaks() {
    saman::entry(|b2| {
        let rt = saman::Executor::new(2).unwrap();
        let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        assert_eq!(owner_threads(), 0, "none before");
        let (restored, _out) = owned(b2, &rt, a.path(), false);
        let (never, _rx) = rt.block_on(async { test_queue_unrestored(b2, b.path(), None, false) });
        // a new thread carries its name from its first moment on, not from the spawn's return: the count is awaited
        assert!(
            reached("both owner threads carry their name", || owner_threads()
                == 2),
            "one thread for each queue: {}",
            owner_threads()
        );
        for q in [&restored, &never] {
            assert!(
                reached("the owner is idle", || {
                    q.owner_report().phase == saman::owner::Phase::Idle
                }),
                "the owner waits for a message"
            );
        }
        assert!(
            restored.end(b2).is_some(),
            "the restored queue ended and gave its file's end"
        );
        assert!(restored.is_stopped());
        assert_eq!(owner_threads(), 1, "the restored queue's thread was joined");
        assert!(
            never.end(b2).is_some(),
            "the queue that never restored ended too"
        );
        assert_eq!(
            owner_threads(),
            0,
            "the thread of a queue that never restored was joined"
        );
        assert!(
            saman::live_threads().iter().all(|t| ![
                "runners-queue",
                "queue-files",
                "queue-disk",
                "jobs-writer"
            ]
            .contains(&t.as_str())),
            "no thread of a stopped queue stays: {:?}",
            saman::live_threads()
        );
    })
    .unwrap();
}

// the owner holds the queue: a handle dropped while the owner works (even the last of the callers) frees nothing, and a
// second queue on the file is refused by the lease, the same way every time. The stop ends the owner and its writer, and
// the file's end opens the next queue. Red before T3: the last handle dropped on the owner thread, and the next open
// raced the old writer.
#[test]
fn a_queue_whose_last_handle_drops_on_its_owner_thread_frees_the_lease_before_the_next_open() {
    saman::entry(|b| {
        let rt = saman::Executor::new(2).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (q, _out) = owned(b, &rt, dir.path(), false);
        let gate = q.tick_gate();
        gate.hold();
        q.tick_soon();
        assert!(
            reached("the owner's tick holds", || gate.parked() == 1),
            "the owner took the tick"
        );
        let cfg = || QueueCfg {
            hub_id: "h".into(),
            exec_root: dir.path().to_path_buf(),
            local: LocalRunner::new(
                b,
                super::super::super::local::Admission::Fixed(1),
                dir.path(),
            ),
            store: dir.path().join("jobs.db"),
            store_must_exist: false,
            disks: urdr::disk::Disks::default(),
        };
        // every shared handle dropped while the owner is in its batch: the owner thread holds the queue
        let weak = Arc::downgrade(&q);
        let refused = Queue::open(b, cfg());
        assert!(weak.upgrade().is_some(), "the owner holds the queue");
        assert_eq!(
            refused.err().map(|e| e.kind()),
            Some(villa::Kind::Unavailable),
            "a second queue on a file whose writer lives is refused (the lease), every time"
        );
        gate.release();
        let ended = q.end(b).expect("the stop gave the file's end");
        let (next, _rx) =
            Queue::open_after(b, cfg(), &ended).expect("the next queue opens with the end");
        assert!(next.end(b).is_some());
    })
    .unwrap();
}

// a handle dropped without `end` is a leak: it panics in tests with the queue's name, and never blocks (the owner is
// asked to stop). Red before the handle type: the queue was an `Arc` that nobody had to end.
#[test]
#[should_panic(expected = "was dropped without `end()`")]
fn a_queue_owner_dropped_without_end_panics() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let (owner, _rx) = Queue::open(
            b,
            QueueCfg {
                hub_id: "dropped".into(),
                exec_root: dir.path().to_path_buf(),
                local: LocalRunner::new(
                    b,
                    super::super::super::local::Admission::Fixed(1),
                    dir.path(),
                ),
                store: dir.path().join("jobs.db"),
                store_must_exist: false,
                disks: urdr::disk::Disks::default(),
            },
        )
        .unwrap();
        drop(owner);
    })
    .unwrap();
}

// a load reads and packs every ended job, and what it freed goes back to the system once, before the queue works
#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[test]
fn the_load_of_the_queue_gives_its_free_pages_back() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let cfg = QueueCfg {
            hub_id: "loaded".into(),
            exec_root: dir.path().to_path_buf(),
            local: LocalRunner::new(
                b,
                super::super::super::local::Admission::Fixed(1),
                dir.path(),
            ),
            store: dir.path().join("jobs.db"),
            store_must_exist: false,
            disks: urdr::disk::Disks::default(),
        };
        let before = draugr::heap::trims();
        let (owner, _rx) = Queue::open(b, cfg).unwrap();
        assert!(draugr::heap::trims() > before, "no trim after the load");
        assert!(owner.end(b).is_some());
    })
    .unwrap();
}

// a store's end is for its own file: `open_after` with the end of another file is refused
#[test]
fn an_end_of_another_file_does_not_open_this_one() {
    saman::entry(|b2| {
        let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let mut first = jb::Store::open_writer(b2, &a.path().join("jobs.db")).unwrap();
        assert!(first.ended().is_none(), "a writer that runs has no end");
        first.close(b2, jb::CLOSE_BOUND);
        let ended = first.ended().expect("a joined writer has its end");
        let disks = urdr::disk::Disks::default();
        let refused = jb::Store::open_writer_after(b2, &b.path().join("jobs.db"), &ended, &disks);
        assert_eq!(refused.err().map(|e| e.kind()), Some(villa::Kind::Conflict));
        assert!(
            jb::Store::open_writer_after(b2, &a.path().join("jobs.db"), &ended, &disks).is_ok()
        );
    })
    .unwrap();
}

// the stop joins the file thread too: the queue's `queue-files` thread is not left to end by itself
#[test]
fn the_queue_stop_joins_its_file_thread() {
    saman::entry(|b2| {
        let rt = saman::Executor::new(2).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (q, _out) = owned(b2, &rt, dir.path(), false);
        let before = saman::live_threads()
            .iter()
            .filter(|t| *t == "queue-files")
            .count();
        assert!(before >= 1, "the queue's file thread runs");
        let disks = saman::live_threads()
            .iter()
            .filter(|t| *t == "queue-disk")
            .count();
        assert!(disks >= 1, "the queue's disk thread runs");
        let done = Arc::new(AtomicUsize::new(0));
        let d = done.clone();
        q.files.run(Box::new(move |_b| {
            d.fetch_add(1, Ordering::SeqCst);
        }));
        assert!(q.end(b2).is_some());
        assert_eq!(
            done.load(Ordering::SeqCst),
            1,
            "the work sent before the stop was carried out"
        );
        assert_eq!(
            saman::live_threads()
                .iter()
                .filter(|t| *t == "queue-files")
                .count(),
            before - 1,
            "the stop joined this queue's file thread"
        );
        assert_eq!(
            saman::live_threads()
                .iter()
                .filter(|t| *t == "queue-disk")
                .count(),
            disks - 1,
            "the stop joined this queue's disk thread"
        );
    })
    .unwrap();
}

// a slot made before a rebuild is of an older state: dropping it gives nothing back, so the job that runs here keeps its
// room. Green with the rebuild's new generation (B5a).
#[test]
fn a_release_from_an_old_core_is_ignored() {
    saman::entry(|b| {
        let rt = saman::Executor::new(2).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (q, mut out) = busy_queue(b, &rt, dir.path());
        let old = q.slot("xbusy");
        assert!(rt.block_on(panic_in_owner(&q)).is_err(), "the owner panics");
        assert!(
            reached("the owner says it rebuilt", || rebuilt_told(&mut out)),
            "the queue was rebuilt"
        );
        let alive: std::collections::HashSet<String> = ["xbusy".to_string()].into();
        let restored = rt.block_on(q.restore_owned(Kept::default(), alive));
        assert!(restored.is_ok(), "the restart story ran: {restored:?}");
        drop(old);
        // the drop's message (if it sent one) is behind this barrier
        assert!(
            rt.block_on(q.ask_owner(|_, _, _| ())).is_ok(),
            "the owner is up"
        );
        assert!(
            runs_here(&q, "xbusy"),
            "the old state's release ended nothing: {:?}",
            q.job_on_owner("xbusy").map(|j| j.phase)
        );
        // a slot of the new state does give its room back
        let fresh = q.slot("xbusy");
        drop(fresh);
        assert!(
            rt.block_on(q.ask_owner(|_, _, _| ())).is_ok(),
            "the owner is up"
        );
        assert!(
            !runs_here(&q, "xbusy"),
            "a release of the new state ends the job"
        );
    })
    .unwrap();
}

/// The rebuild and its restart story, as the job layer runs them: the owner says it rebuilt, then the restore (the jobs
/// ALIVE still run here) lets it go on.
fn rebuilt_and_restored(
    rt: &saman::Executor,
    q: &Arc<Queue>,
    out: &mut Option<mpsc::UnboundedReceiver<Out>>,
    alive: &[&str],
) {
    assert!(reached("the owner says it rebuilt", || rebuilt_told(out)));
    let alive: std::collections::HashSet<String> = alive.iter().map(|s| s.to_string()).collect();
    let restored = rt.block_on(q.restore_owned(Kept::default(), alive));
    assert!(restored.is_ok(), "the restart story ran: {restored:?}");
}

// an end the store gave outside a tick (a release, a stop) waits in the state's outbox for the next tick: a rebuild keeps
// it, so the job layer still hears it
#[test]
fn a_rebuild_keeps_the_ends_that_wait_for_the_next_tick() {
    saman::entry(|b| {
        let rt = saman::Executor::new(2).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (q, mut out) = busy_queue(b, &rt, dir.path());
        q.core(|st| st.outbox.push(Outcome::Lost { id: "gone".into() }));
        assert!(rt.block_on(panic_in_owner(&q)).is_err(), "the owner panics");
        rebuilt_and_restored(&rt, &q, &mut out, &["xbusy"]);
        // the restore's own tick gives it to the job layer, through the owner's output
        let mut given = vec![];
        assert!(
            reached("the end is given to the job layer", || {
                given.extend(outcomes_given(&mut out));
                given.contains(&Outcome::Lost { id: "gone".into() })
            }),
            "the end that waited is given at the next tick: {given:?}"
        );
    })
    .unwrap();
}

/// The outcomes the owner gave the job layer since the last call.
fn outcomes_given(out: &mut Option<mpsc::UnboundedReceiver<Out>>) -> Vec<Outcome> {
    let mut all = vec![];
    if let Some(rx) = out.as_mut() {
        while let Ok(o) = rx.try_recv() {
            all.extend(o.fx.outcomes);
        }
    }
    all
}

// a slot is a launch in flight until its process runs or it is dropped; the restart story after a rebuild waits for the
// launches in flight, so the process a launch is starting is found alive
#[test]
fn a_launch_in_flight_is_counted_and_awaited() {
    saman::entry(|b| {
        let rt = saman::Executor::new(2).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (q, _out) = owned(b, &rt, dir.path(), false);
        let slot = match rt.block_on(q.submit_owned(here_job("x1", Priority::P3, 64))) {
            Ok(Ok(Some(slot))) => slot,
            _ => panic!("the job takes the machine's one slot"),
        };
        assert_eq!(q.launching(), 1, "the slot is a launch in flight");
        let mut settled = Box::pin(q.launches_settled());
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        assert!(
            settled.as_mut().poll(&mut cx).is_pending(),
            "a launch is in flight: the wait goes on"
        );
        slot.to_process();
        assert_eq!(q.launching(), 0, "the process runs: the launch is over");
        rt.block_on(settled);
        // a slot dropped (the launch failed) ends its launch too
        let failed = q.slot("zz");
        assert_eq!(q.launching(), 1);
        drop(failed);
        assert_eq!(q.launching(), 0);
    })
    .unwrap();
}

// a job that was given its slot and never launched when the panic hit: it is still starting and its unit does not live,
// so the restart story puts it back in the queue (it never ran) and it is placed again; its old slot's drop changes
// nothing
#[test]
fn a_job_not_yet_launched_when_the_panic_hits_runs_again_after_the_restart() {
    saman::entry(|b| {
        let rt = saman::Executor::new(2).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (q, mut out) = owned(b, &rt, dir.path(), false);
        let slot = match rt.block_on(q.submit_owned(here_job("x1", Priority::P3, 64))) {
            Ok(Ok(Some(slot))) => slot,
            _ => panic!("the job takes the machine's one slot"),
        };
        assert!(rt.block_on(panic_in_owner(&q)).is_err(), "the owner panics");
        rebuilt_and_restored(&rt, &q, &mut out, &[]);
        // no process: the job is queued again by the restore, and it is placed once its last log is put aside
        assert!(reached("the job runs again after the restart", || {
            q.job_on_owner("x1")
                .is_some_and(|j| j.phase.ended().is_none() && j.attempt == 2)
        }));
        let slots = q.local_slots_on_owner();
        drop(slot);
        assert!(
            rt.block_on(q.ask_owner(|_, _, _| ())).is_ok(),
            "the owner is up"
        );
        assert_eq!(
            q.local_slots_on_owner(),
            slots,
            "the old slot's drop changes nothing"
        );
    })
    .unwrap();
}

// what the hub's start gave the queue and no store holds (the disk register's sources, the telemetry watchers) and the
// runners' upgrade drains carry over a rebuild
#[test]
fn a_rebuild_keeps_the_disk_sources_the_watchers_and_the_upgrade_drain() {
    saman::entry(|b2| {
        struct NoItems;
        impl forseti::disk::DiskSource for NoItems {
            fn name(&self) -> &'static str {
                "streams"
            }
            fn items(
                &self,
                _b: &saman::Blocking,
                _: u64,
            ) -> villa::Result<Vec<forseti::disk::DiskItem>> {
                Ok(vec![])
            }
            fn live(&self, _b: &saman::Blocking, _: &str) -> bool {
                false
            }
            fn remove(&self, _b: &saman::Blocking, _: &str) -> villa::Result<u64> {
                Ok(0)
            }
        }
        let rt = saman::Executor::new(2).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (q, mut out) = busy_queue(b2, &rt, dir.path());
        // the runner's link starts tasks: it is made inside the runtime
        rt.block_on(async { add(&q, "r1", 600) });
        q.add_disk_source(Arc::new(NoItems));
        let _drain = q.upgrade_drain_on_owner("r1");
        q.core(|st| st.telemetry.watch(1, "r1", Box::new(|_| true)));
        let seen = |q: &Queue| {
            q.core(|st| {
                (
                    st.disk.source_count(),
                    st.telemetry.counts().0,
                    st.runners["r1"].upgrade.is_some(),
                )
            })
        };
        assert_eq!(seen(&q), (1, 1, true), "set before the panic");
        assert!(rt.block_on(panic_in_owner(&q)).is_err(), "the owner panics");
        rebuilt_and_restored(&rt, &q, &mut out, &["xbusy"]);
        assert_eq!(seen(&q), (1, 1, true), "kept by the rebuild");
    })
    .unwrap();
}

/// The connections that may write `jobs.db` while its urdr store is open: the store thread's owner connection, which
/// writes every row, and its sync thread's, which only checkpoints (store batch 6c). No other one may hold the file.
#[cfg(target_os = "linux")]
const STORE_WRITERS: usize = 2;

/// How many open file descriptors of this process hold the file PATH with a write mode: each SQLite connection that may
/// write it holds one.
#[cfg(target_os = "linux")]
fn writers_of(b: &saman::Blocking, path: &std::path::Path) -> usize {
    let want = eitri::fs::canonicalize(b, path).unwrap();
    let mut n = 0;
    for fd in eitri::fs::read_dir(b, "/proc/self/fd").unwrap().flatten() {
        if eitri::fs::read_link(b, fd.path()).is_ok_and(|to| to == want) {
            let info = eitri::read_string(
                b,
                // by pid: `eitri` refuses a link in the path, and `/proc/self` is one
                std::path::Path::new(&format!(
                    "/proc/{}/fdinfo/{}",
                    std::process::id(),
                    fd.file_name().display()
                )),
                4096,
            )
            .unwrap_or_default();
            let flags = info
                .lines()
                .find_map(|l| l.strip_prefix("flags:"))
                .and_then(|f| u32::from_str_radix(f.trim(), 8).ok())
                .unwrap_or(0);
            // O_WRONLY or O_RDWR
            if flags & 0o3 != 0 {
                n += 1;
            }
        }
    }
    n
}

/// How many rows table TABLE of the `jobs.db` in DIR holds, read on a read-only connection of its own.
#[cfg(target_os = "linux")]
fn rows_of(b: &saman::Blocking, dir: &std::path::Path, table: &str) -> i64 {
    let file = urdr::open_store(
        b,
        &urdr::StoreSpec {
            path: dir.join("jobs.db"),
            mode: urdr::Mode::ReadOnly {
                readers: urdr::READERS,
            },
            must_exist: false,
            schema: Some(&crate::jobs_db::SCHEMA),
        },
    )
    .unwrap();
    file.query_row(&format!("select count(*) from {table}"), [], |r| r.get(0))
        .unwrap()
}

// `jobs.db` has one writing connection, the job store's, at every moment (data-flow design: one writer per file): the
// queue's own rows (the history placement learns from, the graph's events, the disk register's) go through it, and a
// rebuild lets the old connection go before the fresh one opens. Green with the one writer (S3b-2 stage 1).
#[cfg(target_os = "linux")]
#[test]
fn jobs_db_has_one_writing_connection() {
    saman::entry(|b| {
        let rt = saman::Executor::new(2).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("jobs.db");
        let (q, mut out) = busy_queue(b, &rt, dir.path());
        assert_eq!(
            writers_of(b, &file),
            STORE_WRITERS,
            "the job store's connections only"
        );
        // a run the queue learns from is kept in `rq_history`, through that connection
        let mut spec = blank_spec("x1");
        spec.command = vec!["make".into(), "check".into()];
        let ran = json!({"verdict": "Pass", "wall_s": 600.0, "cpu_s": 600.0, "mem_peak_mib": 100,
                     "io_mib": 1200, "disturbed": false});
        q.hand(move |_, q, st| q.record_run(st, &spec, "desktop", &ran, 10));
        rt.block_on(q.flush());
        assert_eq!(rows_of(b, dir.path(), "rq_history"), 1, "the run is kept");
        assert_eq!(
            writers_of(b, &file),
            STORE_WRITERS,
            "after a write of the queue's own rows"
        );
        // a panic builds the state again: the old connection ends first, then the fresh one opens
        assert!(rt.block_on(panic_in_owner(&q)).is_err(), "the owner panics");
        assert!(
            reached("the owner says it rebuilt", || rebuilt_told(&mut out)),
            "the owner rebuilt"
        );
        assert_eq!(writers_of(b, &file), STORE_WRITERS, "after a rebuild");
        assert_eq!(
            rows_of(b, dir.path(), "rq_history"),
            1,
            "the rows are the file's"
        );
    })
    .unwrap();
}

// the disk register's decided rows reach `jobs.db` through the job store's connection when the queue flushes
#[cfg(target_os = "linux")]
#[test]
fn the_disk_registers_rows_reach_jobs_db_on_a_flush() {
    saman::entry(|b| {
        use forseti::disk::{DiskItem, DiskReport, ItemKind};
        let rt = saman::Executor::new(2).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (q, _out) = busy_queue(b, &rt, dir.path());
        let item = DiskItem {
            id: "i1".into(),
            kind: ItemKind::Output,
            owner: "p".into(),
            machine: String::new(),
            bytes: 1 << 30,
            last_used: 900,
            created: 900,
            name: None,
            budget_bytes: None,
            shared: 0,
            family: None,
            sizing: Default::default(),
            trust: forseti::JobTrust::Private,
        };
        let report = DiskReport {
            free: 500 << 30,
            total: 1000 << 30,
            ours: 1 << 30,
            quota: None,
            btrfs_unallocated: None,
            classes: vec![],
            items: vec![item],
            fs: vec![],
            ephemeral: false,
            hosted: false,
            ..Default::default()
        };
        q.hand(move |_, _, st| st.disk.report("desktop", &report, 1000));
        rt.block_on(q.flush());
        assert_eq!(
            rows_of(b, dir.path(), "disk_items"),
            1,
            "the report's item is kept"
        );
    })
    .unwrap();
}

// a store whose writer ended holds no connection to its file: the rebuild closes it before it opens the fresh store
#[cfg(target_os = "linux")]
#[test]
fn a_closed_store_holds_no_connection_to_its_file() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("jobs.db");
        let mut store = jb::Store::open_writer(b, &file).unwrap();
        assert_eq!(writers_of(b, &file), STORE_WRITERS, "open");
        assert_eq!(
            store.close(b, jb::CLOSE_BOUND),
            urdr::StoreState::Ended(urdr::state::End::Closed),
            "the writer ended in time"
        );
        assert_eq!(writers_of(b, &file), 0, "closed");
    })
    .unwrap();
}

// the rebuild's own panic is caught: the owner stays up with its old state
#[test]
fn a_panic_in_the_rebuild_keeps_the_owner_up() {
    saman::entry(|b| {
        let rt = saman::Executor::new(2).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (q, _out) = busy_queue(b, &rt, dir.path());
        q.rebuild_panics_once();
        let generation = q.generation();
        assert!(rt.block_on(panic_in_owner(&q)).is_err(), "the owner panics");
        let barrier = rt.block_on(q.ask_owner(|_, _, _| ()));
        assert!(barrier.is_ok(), "the owner is up: {barrier:?}");
        assert_eq!(q.generation(), generation, "no new state was made");
        assert!(runs_here(&q, "xbusy"), "the old state stays");
    })
    .unwrap();
}

// a rebuild drops the routes of jobs that hold no attempt: the table is one for every state, and a row of a job the
// restart story does not know would answer a runner's old log frames
#[test]
fn a_rebuild_drops_the_routes_of_jobs_without_an_attempt() {
    saman::entry(|b| {
        let rt = saman::Executor::new(2).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (q, mut out) = busy_queue(b, &rt, dir.path());
        q.core(|st| st.routes.add_row("r1", "ghost", 1, hofr::Nonce([0; 16])));
        assert_eq!(q.core(|st| st.routes.len()), 1);
        assert!(rt.block_on(panic_in_owner(&q)).is_err(), "the owner panics");
        rebuilt_and_restored(&rt, &q, &mut out, &["xbusy"]);
        assert_eq!(
            q.core(|st| st.routes.len()),
            0,
            "no attempt holds the ghost's row"
        );
    })
    .unwrap();
}

// the limit on rebuilds: three in a minute are allowed, the fourth is not; a rebuild that came more than a minute before
// does not count. The times are offsets on the hub's clock, so no clock is moved here.
#[test]
fn the_rebuild_limit_counts_the_last_minute() {
    let s = Duration::from_secs;
    let mut limit = owner::RebuildLimit::default();
    assert!(limit.allow(s(0), 3), "the first");
    assert!(limit.allow(s(1), 3), "the second");
    assert!(limit.allow(s(2), 3), "the third");
    assert!(!limit.allow(s(3), 3), "the fourth in a minute is refused");
    assert!(
        limit.allow(s(63), 3),
        "the first three are more than a minute old"
    );
}

// a panic again and again does not loop: the fourth rebuild in a minute stops the owner. Each wait is bounded, so a
// queue that rebuilds without end fails the assertion and never hangs the test. The minute is the hub's clock, which the
// test holds still (`stund::Manual`): on the real clock a loaded desktop that took a minute for the three rebuilds made
// the fourth one allowed, and the ask below then waited for a restore that never came.
#[test]
fn a_fourth_rebuild_in_a_minute_stops_the_owner() {
    saman::entry(|b| {
        let clock = stund::Manual::default();
        let _on = clock.on_this_thread();
        let rt = saman::Executor::new(2).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (q, mut out) = busy_queue(b, &rt, dir.path());
        let first = q.generation();
        for n in 1..=3 {
            assert!(rt.block_on(panic_in_owner(&q)).is_err(), "the owner panics");
            rebuilt_and_restored(&rt, &q, &mut out, &["xbusy"]);
            assert_eq!(q.generation(), first + n, "rebuild {n}");
        }
        assert!(rt.block_on(panic_in_owner(&q)).is_err(), "the owner panics");
        // an owner that rebuilt holds this ask until a restore, which never comes: the bound turns that into a failure
        let late = rt.block_on(stund::real::timeout(
            Duration::from_secs(5),
            q.ask_owner(|_, _, _| ()),
        ));
        assert_eq!(
            late.map(|r| r.map_err(|e| e.kind())),
            Ok(Err(villa::Kind::Cancelled)),
            "the fourth rebuild in the minute stopped the owner"
        );
        assert_eq!(q.generation(), first + 3, "no fourth state was made");
    })
    .unwrap();
}

/// A check C1 whose one stage is job JOB.
fn check_of(check: &str, job: &str) -> super::super::checks::CheckRec {
    super::super::checks::CheckRec {
        check: check.into(),
        project: "p".into(),
        tree: "t".into(),
        commit: None,
        worktree: None,
        tag: None,
        role: Default::default(),
        stages: vec![super::super::checks::StageRec {
            stage: "test".into(),
            job: job.into(),
            command: None,
            filter: None,
            needs: vec![],
        }],
        artifacts: vec![],
        submitter: "user".into(),
        pipeline: vec![],
        refused: None,
    }
}

/// Check CHECK over job JOB (adopted, so it runs here): ended, so the check ends in the store.
fn ended_check(q: &Queue, check: &str, job: &str) {
    q.adopt_on_owner(job, Priority::P3, 100);
    q.open_check_on_owner(check_of(check, job), BTreeMap::new());
    q.ended_on_owner(job, Exited::new(forseti::Verdict::Pass, 1.0), 101);
    q.release_on_owner(job);
}

// a stage whose files did not come back says so in its result lines, and the install package comes back
#[test]
fn a_stage_whose_outputs_stayed_on_the_runner_says_so() {
    saman::entry(|b| {
        assert!(
            hofr::OUTPUTS_MAX >= std::hint::black_box(300 << 20),
            "the install package fits"
        );
        let rt = saman::Executor::new(2).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (q, _out) = owned(b, &rt, dir.path(), false);
        let job = dir.path().join("x1");
        eitri::fs::create_dir_all(b, &job).unwrap();
        let marker = super::super::returned_file(&job, "outputs", ".kept");
        eitri::fs::write(b, marker, "600000000\n").unwrap();
        ended_check(&q, "c1", "x1");
        let state = rt.block_on(q.check_state("c1")).unwrap().expect("c1");
        let said = &state.stages[0].warnings;
        assert!(
            said.iter()
                .any(|l| l.starts_with("test: its outputs (600000000 bytes)")),
            "{said:?}"
        );
    })
    .unwrap();
}

// a stage whose returned patch was kept, not applied, says so in its result lines: `jobs check` prints these, and no
// other line of the check names the patch
#[test]
fn a_stage_whose_patch_was_kept_says_so() {
    use crate::runners::returned::{Back, take_back};
    saman::entry(|b| {
        let rt = saman::Executor::new(2).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (q, _out) = owned(b, &rt, dir.path(), false);
        let job = dir.path().join("x1");
        eitri::fs::create_dir_all(b, &job).unwrap();
        let patch = super::super::returned_file(&job, "patch", "");
        eitri::fs::write(b, &patch, "a patch\n").unwrap();
        let back = Back {
            writes: vec!["*.txt".into()],
            worktree: None,
            from: hofr::JobRef {
                job: "x1".into(),
                attempt: 1,
                nonce: hofr::Nonce([0; 16]),
            },
            runner: "r1".into(),
            trust: forseti::RunnerTrust::Mine,
        };
        // its session's revert runs, so the patch is kept whatever it holds
        let lines = take_back(b, &job, &back, true, &|_, _| Ok(()));
        assert_eq!(lines.len(), 2, "{lines:?}");
        ended_check(&q, "c1", "x1");
        let state = rt.block_on(q.check_state("c1")).unwrap().expect("c1");
        let said = state.stages[0].warnings.join("\n");
        for word in [
            "test: ",
            "r1 returned changes",
            &patch.display().to_string(),
        ] {
            assert!(said.contains(word), "{word}: {said}");
        }
    })
    .unwrap();
}

/// The checks the owner gave the job layer so far, added to ALL.
fn ends_given(out: &mut Option<mpsc::UnboundedReceiver<Out>>, all: &mut Vec<String>) {
    let Some(rx) = out.as_mut() else { return };
    while let Ok(o) = rx.try_recv() {
        all.extend(o.ends.iter().map(|e| e.check.clone()));
    }
}

// a check's end goes to the job layer once, however many ticks come before it is acknowledged; once told, the store
// holds it no more; one whose acknowledgement was lost in a panic is told again after the rebuild. Green with the
// rebuild (B5a); the first parts are the cycle of `untold_ends`, `fire_check_ends` and `Told`.
#[test]
fn a_check_end_is_told_once_and_again_after_a_rebuild() {
    saman::entry(|b| {
        let rt = saman::Executor::new(2).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (q, mut out) = owned(b, &rt, dir.path(), false);
        let heard = Arc::new(AtomicUsize::new(0));
        let count = heard.clone();
        q.on_check_ended(Box::new(move |_| {
            count.fetch_add(1, Ordering::SeqCst);
        }));
        ended_check(&q, "c1", "x1");
        let mut given = vec![];
        q.tick_soon();
        assert!(
            reached("c1's end is given", || {
                ends_given(&mut out, &mut given);
                !given.is_empty()
            }),
            "the owner gave the end of c1"
        );
        // more ticks before the acknowledgement give it no second time
        for _ in 0..2 {
            q.tick_soon();
            let barrier = rt.block_on(q.ask_owner(|_, _, _| ()));
            assert!(barrier.is_ok(), "the owner is up: {barrier:?}");
            ends_given(&mut out, &mut given);
        }
        assert_eq!(given, vec!["c1".to_string()], "told once, not once a tick");
        // the job layer: the callbacks, then the acknowledgement
        let ends = q.core(|st| st.store.untold());
        assert_eq!(ends.len(), 1, "the store still holds it: not told yet");
        q.fire_check_ends(&ends);
        assert_eq!(heard.load(Ordering::SeqCst), 1, "its listeners were told");
        q.told(vec!["c1".into()]);
        q.tick_soon();
        let barrier = rt.block_on(q.ask_owner(|_, _, _| ()));
        assert!(barrier.is_ok(), "the owner is up: {barrier:?}");
        ends_given(&mut out, &mut given);
        assert_eq!(given.len(), 1, "an acknowledged end is not given again");
        assert!(
            q.core(|st| st.store.untold().is_empty()),
            "the store holds no untold end"
        );
        // a second check ends; its acknowledgement never comes (the owner panics first)
        ended_check(&q, "c2", "x2");
        q.tick_soon();
        assert!(
            reached("c2's end is given", || {
                ends_given(&mut out, &mut given);
                given.len() == 2
            }),
            "the owner gave the end of c2"
        );
        assert!(rt.block_on(panic_in_owner(&q)).is_err(), "the owner panics");
        assert!(
            reached("the owner says it rebuilt", || {
                let Some(rx) = out.as_mut() else { return false };
                let mut rebuilt = false;
                while let Ok(o) = rx.try_recv() {
                    rebuilt |= o.rebuilt;
                    given.extend(o.ends.iter().map(|e| e.check.clone()));
                }
                rebuilt
            }),
            "the queue was rebuilt"
        );
        let restored = rt.block_on(q.restore_owned(Kept::default(), Default::default()));
        assert!(restored.is_ok(), "the restart story ran: {restored:?}");
        q.tick_soon();
        assert!(
            reached("c2's end is given again", || {
                ends_given(&mut out, &mut given);
                given.len() == 3
            }),
            "the end that was not acknowledged is told again"
        );
        assert_eq!(
            given,
            vec!["c1".to_string(), "c2".to_string(), "c2".to_string()],
            "c1 was acknowledged, c2 was not"
        );
    })
    .unwrap();
}

// the queue's rules over random sequences of what the hub does to local jobs, restarts and rebuilds included:
// 1. every job that waits has a reason; 2. an end never changes; 3. a stop works from every state, and a stopped job is
// not queued; 4. a restart changes nothing a second time, and neither it nor a rebuild ends a job that runs here (its unit
// lives). Each tick reads the live jobs once, and its view equals the store's reading. After the last step every job
// stops and ends. Green with the rebuild (B5a).
const IDS: [&str; 4] = ["p0", "p1", "p2", "p3"];

#[derive(Clone, Debug)]
enum Op {
    Submit(usize),
    Tick,
    Step(usize),
    Stop(usize),
    Clock(u64),
    Restart,
    Panic,
}

fn op() -> impl Strategy<Value = Op> {
    let i = 0..IDS.len();
    prop_oneof![
        i.clone().prop_map(Op::Submit),
        Just(Op::Tick),
        i.clone().prop_map(Op::Step),
        i.prop_map(Op::Stop),
        (1u64..500).prop_map(Op::Clock),
        Just(Op::Restart),
        Just(Op::Panic),
    ]
}

/// FUT to its end. The answer is the owner's own event (its reply), so no real-time bound stands here: the owner's
/// rebuild and restart story read the job store, and how long that takes under load decides nothing (do-re8: 36 s of
/// a loaded machine failed a 10 s bound, with no fault in the queue). An owner that ended answers every ask with
/// `Cancelled` (never left open), so a wait that never ends is a deadlock in the owner, which the slow-test limit of
/// the run names.
fn bounded<T>(_what: &str, fut: impl std::future::Future<Output = T>) -> T {
    saman::block_on_current(fut)
}

struct Run {
    q: TestQueue,
    _dir: tempfile::TempDir,
    _rx: mpsc::UnboundedReceiver<LinkEvent>,
    now: u64,
    submitted: BTreeSet<String>,
    ends: BTreeMap<String, String>,
    panics: u32,
    /// What the owner gives the job layer.
    out: Option<mpsc::UnboundedReceiver<Out>>,
}

impl Run {
    fn new(b: &saman::Blocking) -> Run {
        let dir = tempfile::tempdir().unwrap();
        let (q, rx) = test_queue(b, dir.path(), None, false);
        // the limit on rebuilds is not this property's concern
        q.rebuilds_up_to(1000);
        let out = q.take_out();
        Run {
            q,
            out,
            _dir: dir,
            _rx: rx,
            now: 100,
            submitted: BTreeSet::new(),
            ends: BTreeMap::new(),
            panics: 0,
        }
    }

    /// The ids of the jobs that run here now.
    fn here(&self) -> BTreeSet<String> {
        IDS.iter()
            .filter(|id| runs_here(&self.q, id))
            .map(|id| id.to_string())
            .collect()
    }

    fn snapshot(&self) -> Vec<jb::Job> {
        self.q.core(|st| st.store.jobs())
    }

    /// A tick, and the job layer's acknowledgement of each start (the launch carried out); what it ended.
    fn tick(&mut self) -> Vec<Outcome> {
        let t = self.q.tick(self.now);
        for id in t.starts {
            self.q
                .core(move |st| Queue::started_ack(st, &id, &jb::Site::Local));
        }
        t.outcomes
    }

    /// The job here ends with its process's exit.
    fn exit(&mut self, id: &str) {
        if runs_here(&self.q, id) {
            self.q
                .ended_on_owner(id, Exited::new(forseti::Verdict::Pass, 1.0), self.now);
            self.q.release_on_owner(id);
        }
    }

    fn stop(&mut self, id: &str) {
        // a job that is not here, or has ended, is refused by the queue and not stopped again
        if self
            .q
            .job_on_owner(id)
            .is_none_or(|j| j.phase.ended().is_some())
        {
            return;
        }
        let phase = self.q.stop_on_owner(id, "t", self.now);
        let phase =
            phase.unwrap_or_else(|e| panic!("a stop works from every state: {}", e.message()));
        assert!(
            !matches!(phase, jb::Phase::Ready { .. } | jb::Phase::Held(_)),
            "a stopped job is not queued: {phase:?}"
        );
    }

    fn step(&mut self, op: &Op) {
        match op {
            Op::Submit(i) => {
                let id = IDS[*i];
                if self.submitted.insert(id.to_string()) {
                    self.q
                        .submit_on_owner(here_job(id, Priority::P3, 64), self.now);
                }
            }
            Op::Tick => {
                self.tick();
            }
            Op::Step(i) => self.exit(IDS[*i]),
            Op::Stop(i) => self.stop(IDS[*i]),
            Op::Clock(dt) => self.now += dt,
            Op::Restart => {
                let here = self.here();
                let alive: std::collections::HashSet<String> = here.iter().cloned().collect();
                self.q.restart_on_owner(alive.clone(), self.now);
                let once = self.snapshot();
                self.q.restart_on_owner(alive, self.now);
                assert_eq!(self.snapshot(), once, "a second restart changes nothing");
                for id in &here {
                    assert!(
                        runs_here(&self.q, id),
                        "a restart ended {id}, whose unit lives"
                    );
                }
            }
            Op::Panic => {
                let here = self.here();
                let generation = self.q.generation();
                self.panics += 1;
                let lost = format!("lost{}", self.panics);
                // a panic inside a message, on a half changed state: an end given outside a tick
                let end = lost.clone();
                let asked = bounded(
                    "Op::Panic's ask",
                    self.q.ask_owner(move |_, _, st| {
                        st.outbox.push(Outcome::Lost { id: end });
                        panic!("a panic inside a message, on a half changed state");
                    }),
                );
                assert!(asked.is_err(), "the asker of the panic gets an error");
                // the owner built the state again and holds every message until the restart story has run
                bounded(
                    "Op::Panic's restore",
                    self.q
                        .restore_owned(Kept::default(), here.iter().cloned().collect()),
                )
                .expect("the restart story ran");
                assert_eq!(self.q.generation(), generation + 1, "a new generation");
                for id in &here {
                    assert!(
                        runs_here(&self.q, id),
                        "a rebuild ended {id}, whose unit lives"
                    );
                }
                // the restore's tick gives the end that waited in the outbox to the job layer, through the output
                let mut outcomes = outcomes_given(&mut self.out);
                outcomes.extend(self.tick());
                assert!(
                    outcomes.contains(&Outcome::Lost { id: lost }),
                    "the end given before the panic reaches the job layer: {outcomes:?}"
                );
            }
        }
    }

    fn check(&mut self) {
        for j in self.snapshot() {
            if let jb::Phase::Ready {
                why: jb::Why::Machines(each),
                ..
            } = &j.phase
            {
                assert!(!each.is_empty(), "{} waits with no reason", j.id);
            }
            match j.phase.ended() {
                Some(e) => {
                    let end = format!("{e:?}");
                    let first = self.ends.entry(j.id.clone()).or_insert_with(|| end.clone());
                    assert_eq!(*first, end, "{}'s end never changes", j.id);
                }
                None => assert!(
                    !self.ends.contains_key(&j.id),
                    "{} ended, then came back",
                    j.id
                ),
            }
        }
    }

    /// Everything reaches an end: each job stops, and each process here exits.
    fn settle(&mut self) {
        for id in IDS {
            self.stop(id);
        }
        for _ in 0..IDS.len() * 3 {
            self.now += 3600;
            for id in IDS {
                self.exit(id);
            }
            self.tick();
            self.check();
        }
        let live: Vec<String> = self
            .q
            .core(|st| st.store.live_all())
            .into_iter()
            .map(|j| j.id)
            .collect();
        assert!(live.is_empty(), "jobs that never end: {live:?}");
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 32, ..ProptestConfig::default() })]

    // [D] property (a temp runtime.db per case): the rules hold after every step
    #[test]
    fn core_holds_the_four_rules(ops in proptest::collection::vec(op(), 1..30)) {
        let mut run = saman::entry(Run::new).unwrap();
        for op in &ops {
            run.step(op);
            run.check();
        }
        run.settle();
        saman::entry(|b| drop(run.q.end(b))).unwrap();
    }
}

// the same rules through the thread, with senders that run at once: every sender is answered, the one slot goes to one
// job, the rest wait; every job stops from where it is, and none stays. Green with the owner thread (B3), kept green
// by the rebuild (B5a).
#[test]
fn concurrent_senders_are_each_answered_and_the_state_holds() {
    saman::entry(|b2| {
        let rt = saman::Executor::new(4).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (q, _out) = owned(b2, &rt, dir.path(), false);
        let ids: Vec<String> = (0..8).map(|n| format!("c{n}")).collect();
        let senders: Vec<_> = ids
            .iter()
            .map(|id| {
                let (q, id) = (q.clone(), id.clone());
                rt.spawn("test:submit", async move {
                    q.submit_owned(here_job(&id, Priority::P3, 64)).await
                })
            })
            .collect();
        let answers = rt.block_on(async {
            let mut got = vec![];
            for s in senders {
                got.push(s.await);
            }
            got
        });
        let (mut slots, mut waits) = (0, 0);
        for a in answers {
            match a {
                // the launch is carried out: the job's process runs
                Ok(Ok(Ok(Some(slot)))) => {
                    slots += 1;
                    slot.to_process();
                }
                Ok(Ok(Ok(None))) => waits += 1,
                _ => {}
            }
        }
        assert_eq!((slots, waits), (1, 7), "one job has the slot, seven wait");
        let stops: Vec<_> = ids
            .iter()
            .map(|id| {
                let (q, id) = (q.clone(), id.clone());
                rt.spawn("test:stop", async move {
                    q.ask_owner(move |b, q, st| q.stop_in(b, st, &id, "t", 200).map(|_| ()))
                        .await
                })
            })
            .collect();
        let stopped = rt.block_on(async {
            let mut ok = 0;
            for s in stops {
                if matches!(s.await, Ok(Ok(Ok(())))) {
                    ok += 1;
                }
            }
            ok
        });
        assert_eq!(stopped, 8, "every job stops from where it is");
        // the one that ran here exits, and nothing is left
        let ended = rt.block_on(q.ask_owner(|b, q, st| {
            for id in (0..8).map(|n| format!("c{n}")) {
                if q.job_in(st, &id).is_some_and(|j| j.phase.here()) {
                    q.ended_in(b, st, &id, Exited::new(forseti::Verdict::Pass, 1.0), 201);
                    q.release_in(b, st, &id);
                }
            }
            st.store.live_all().len()
        }));
        assert!(matches!(ended, Ok(0)), "no job stays: {ended:?}");
    })
    .unwrap();
}

// what a connection followed ends with it, and nothing of another connection: a log, the test progress, a runner's samples
#[test]
fn a_closed_connection_follows_nothing() {
    use crate::exec::feed::{Delivery, Follow};
    saman::entry(|b| {
        let rt = saman::Executor::new(2).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (q, _out) = busy_queue(b, &rt, dir.path());
        // the runner's link starts tasks: it is made inside the runtime
        rt.block_on(async { add(&q, "r1", 600) });
        let log = dir.path().join("x.log");
        eitri::fs::write(b, &log, "one\n").unwrap();
        for conn in [1, 2] {
            let to_log = Follow::new(b, conn, "xbusy", &log, 0);
            let sink = Box::new(|_: &_| Delivery::Sent);
            q.feed().subscribe(b, to_log, None, sink).unwrap();
            let sink = Box::new(|_: &_| Delivery::Sent);
            q.tests_feed().subscribe(conn, &[], sink);
            q.core(move |st| st.telemetry.watch(conn, "r1", Box::new(|_| true)));
        }
        q.conn_closed(1);
        assert_eq!(q.core(|st| st.telemetry.counts().0), 1, "the samples");
        assert!(!q.feed().unsubscribe(1, "xbusy"), "the log");
        assert!(!q.tests_feed().unsubscribe(1, &[]), "the test progress");
        assert!(q.feed().unsubscribe(2, "xbusy"));
        assert!(q.tests_feed().unsubscribe(2, &[]));
    })
    .unwrap();
}
