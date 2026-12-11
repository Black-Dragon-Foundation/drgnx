//! The restart story after a panic in the queue's owner (`Inner::rebuilt`).

use super::*;

/// A panic in the queue's owner builds its state again, and the job layer runs the restart story (`Inner::rebuilt`): the
/// job that runs here keeps running, the queue answers again, and the job stops as before.
#[test]
fn a_rebuild_of_the_queue_keeps_a_running_job_running() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let d = tempfile::tempdir().unwrap();
            let r = open(b, d.path());
            let id = r
                .start(spec(
                    Starter::User,
                    d.path(),
                    "sleep 60",
                    Duration::from_secs(60),
                ))
                .await
                .unwrap();
            let q = r.queue().unwrap();
            // The job must run before the panic: a panic in the batch that decides the start loses that batch's launch (the
            // restart story then ends a job that never ran: its end is a whole second, before its start's fraction). The
            // store keeps the process once the launch answered, so that is the precondition; the deadline only bounds a failure.
            stund::real::timeout(Duration::from_secs(30), async {
                while r.meta(&id).await.is_none_or(|m| m.pid.is_none()) {
                    stund::real::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .expect("the job's process is the store's before the panic");
            assert!(q.owner_panics().await.is_err(), "the owner panics");
            // the owner answers only once the restart story has run
            let row = stund::real::timeout(Duration::from_secs(30), r.get(&id))
                .await
                .expect("the queue answers after its rebuild")
                .expect("the job");
            assert_eq!(row.status, ExecStatus::Running, "{row:?}");
            assert_eq!(r.stop(&id).await.unwrap().status, ExecStatus::Stopped);
        })
    })
    .unwrap();
}

/// The owner panics right after a submit entered its state, before the batch that holds it was sent: that batch is
/// dropped with the state, so the store holds no job and the caller gets an error (never an `Ok` for a job that is not on
/// the disk). The same start again enters the job and it runs once.
#[test]
fn a_submit_cut_short_by_a_panic_is_not_entered_and_runs_once_when_asked_again() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let d = tempfile::tempdir().unwrap();
            let r = open(b, d.path());
            // the queue has restored: its asks are answered
            assert!(r.list(None, true).await.unwrap().is_empty());
            let q = r.queue().unwrap();
            let ran = d.path().join("ran");
            let script = format!("echo ran >> {}", ran.display());
            q.panics_after_next_submit();
            let first = r
                .start(spec(
                    Starter::User,
                    d.path(),
                    &script,
                    Duration::from_secs(30),
                ))
                .await;
            assert!(first.is_err(), "the cut short submit is refused");
            assert!(
                r.list(None, true).await.unwrap().is_empty(),
                "no job is stored"
            );
            let id = r
                .start(spec(
                    Starter::User,
                    d.path(),
                    &script,
                    Duration::from_secs(30),
                ))
                .await
                .expect("the second start is entered");
            let kept = q.job(&id).await.unwrap();
            assert!(kept.is_some(), "the job is in the store");
            let row = ended(&r, &id).await;
            assert_eq!(row.status, ExecStatus::Done, "{row:?}");
            let lines = eitri::read_string_async(&ran, 4096).await.unwrap();
            assert_eq!(lines.lines().count(), 1, "it ran once: {lines:?}");
        })
    })
    .unwrap();
}

/// The restart's sweeps act outside on what they read (test 18, second half): they read the job store as its last
/// acknowledged batch left it, never the owner's memory. An end the owner decided and the writer has not acknowledged is
/// not an end to record yet, and its process is still a live unit; after the ack it is an end.
#[test]
fn the_restart_reads_acked_state_for_live_units() {
    saman::entry(|b2| {
        saman::block_on_current(async move {
            let d = tempfile::tempdir().unwrap();
            let r = open(b2, d.path());
            let id = r
                .start(spec(
                    Starter::User,
                    d.path(),
                    "sleep 60",
                    Duration::from_secs(60),
                ))
                .await
                .unwrap();
            stund::real::timeout(Duration::from_secs(30), async {
                while r.meta(&id).await.is_none_or(|m| m.pid.is_none()) {
                    stund::real::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .expect("the job's process is the store's");
            let inner = r.inner.get().unwrap().clone();
            saman::lock(&inner.finishing).insert(id.clone());
            let q = r.queue().unwrap();
            let hold = q.pause_writer(b2);
            let (q2, id2) = (q.clone(), id.clone());
            let mut end = Box::pin(async move {
                q2.ended(
                    &id2,
                    crate::runners::queue::Exited::new(forseti::Verdict::Pass, 1.0),
                    now() as u64,
                )
                .await
            });
            let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
            assert!(
                std::future::Future::poll(end.as_mut(), &mut cx).is_pending(),
                "the end's answer waits for the ack"
            );
            // a read of memory: the owner has decided the end
            let decided = q.job(&id).await.unwrap().expect("the job");
            assert!(decided.phase.ended().is_some(), "{:?}", decided.phase);
            let sweep = |inner: &Arc<Inner>| {
                let inner = inner.clone();
                crate::clock::blocking(move |b| (inner.unrecorded_ends(b), inner.live_units(b)))
            };
            let (ends, live) = sweep(&inner).await.unwrap();
            assert!(ends.is_empty(), "no end before its ack: {ends:?}");
            assert!(
                live.contains(&id),
                "still a live unit before the ack: {live:?}"
            );
            hold.release();
            stund::real::timeout(Duration::from_secs(30), end)
                .await
                .expect("the end's answer after the ack")
                .unwrap();
            let (ends, _) = sweep(&inner).await.unwrap();
            assert_eq!(ends, vec![id.clone()], "the end after its ack");
            saman::lock(&inner.finishing).remove(&id);
        })
    })
    .unwrap();
}

/// A job the store ended whose end no folder records (its end was in the batch that panicked) is found by the sweep the
/// rebuild runs: the job layer records it.
#[test]
fn the_rebuild_finds_an_end_the_store_settled_and_no_folder_records() {
    saman::entry(|b2| {
        saman::block_on_current(async move {
            let d = tempfile::tempdir().unwrap();
            let r = open(b2, d.path());
            let id = r
                .start(spec(
                    Starter::User,
                    d.path(),
                    "sleep 60",
                    Duration::from_secs(60),
                ))
                .await
                .unwrap();
            let inner = r.inner.get().unwrap().clone();
            // nothing records the end while the id is marked
            saman::lock(&inner.finishing).insert(id.clone());
            let q = r.queue().unwrap();
            q.ended(
                &id,
                crate::runners::queue::Exited::new(forseti::Verdict::Pass, 1.0),
                now() as u64,
            )
            .await
            .unwrap();
            q.release(&id).await.unwrap();
            let ids = {
                let inner = inner.clone();
                crate::clock::blocking(move |b| inner.unrecorded_ends(b))
                    .await
                    .unwrap()
            };
            assert_eq!(ids, vec![id.clone()], "the end the store settled is found");
            saman::lock(&inner.finishing).remove(&id);
        })
    })
    .unwrap();
}
