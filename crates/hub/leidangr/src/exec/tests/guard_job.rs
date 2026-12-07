//! The progress guard over local jobs that print: a printing job is never stopped, and two readings without output
//! stop it at its stall.

use super::*;

/// How many dots the printing job below prints, each one released by a reading of the guard.
const DOTS: u32 = 4;

/// [D] A job that prints in every reading window is never stopped: the tracker's rule, over readings whose log grew each
/// time (stall 2 s, silent 4 s, a reading every second), however long it goes on. An idle one stops at its stall.
#[test]
fn a_tracker_never_stops_a_job_whose_every_window_grew() {
    let l = GuardLimits {
        stall_s: 2,
        silent_s: 4,
        ..GuardLimits::defaults(3600)
    };
    let at = |s: u64, bytes: u64| pguard::Reading {
        at: Duration::from_secs(s),
        log_bytes: bytes,
        ..Default::default()
    };
    let mut t = pguard::Tracker::new(at(0, 0));
    for s in 1..=600 {
        assert_eq!(t.see(at(s, s), &l), None, "a reading at {s} s");
    }
    let stop = t.see(at(602, 600), &l).expect("two windows without output");
    assert_eq!(stop.rule, pguard::Rule::Stall);
}

/// [I] A job that prints is not stopped, ends through the job store's one end, and sees `DRGNX_JOB_DEADLINE` (epoch
/// seconds: its start plus its time box). A job with no limits named, no container and no test suite is not guarded.
/// Nothing here waits on a clock of the job's: it blocks on a pipe the guard's hook feeds, one dot for each reading, and
/// the hook waits until the dot shows in the log (or the job has ended), so every reading window holds output however
/// slow the machine is.
#[test]
fn a_printing_local_job_is_not_stopped_and_ends() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let go = d.path().join("go");
        fifo(&go);
        let slice = idle_slice(d.path());
        let exec = d.path().join("exec");
        let released = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let (hook_go, hook_exec) = (go.clone(), exec.clone());
        let r = Runner::default();
        r.open(
            exec.clone(),
            Hooks {
                guard_slice: Some(Arc::new(move |_| Some(slice.clone()))),
                guard_read: Some(Arc::new(move |id| {
                    let (go, log, exit) = (
                        hook_go.clone(),
                        hook_exec.join(id).join("log"),
                        hook_exec.join(id).join("exit"),
                    );
                    let n = released.fetch_add(1, Ordering::SeqCst);
                    Box::pin(async move {
                        if n >= DOTS {
                            return;
                        }
                        let len = |p: &Path| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
                        let at = len(&log);
                        annall::done(
                            crate::clock::blocking(move || {
                                annall::done(
                                    eitri::fs::write_pipe(&go, "go\n"),
                                    "the job reads the pipe",
                                );
                                // the last dot ends the job: its end is what the last reading waits for. The guard is
                                // dropped at that end and the test's folder goes soon after, so the folder going ends
                                // the wait too: nothing is left behind to wait for a file that will never come.
                                skuld::wait_until("the job's next output", 60, || {
                                    ((n + 1 < DOTS && len(&log) > at)
                                        || exit.exists()
                                        || !log.exists())
                                    .then_some(())
                                })
                            })
                            .await,
                            "the guard's wait",
                        );
                    })
                })),
                ..hooks()
            },
        );
        let start = now();
        let script = format!(
            "echo deadline=$DRGNX_JOB_DEADLINE; i=0; while [ $i -lt {DOTS} ]; do read x < {}; echo .; i=$((i+1)); done",
            go.display()
        );
        let began = crate::clock::real_now();
        let id = r.start(guarded_spec(d.path(), &script)).await.unwrap();
        let row = ended(&r, &id).await;
        // every reading's wait ends on the job's output or its end, so the job ends in seconds, not at a wait's bound
        let took = crate::clock::real_now() - began;
        assert!(took < Duration::from_secs(20), "the job took {took:?}");
        assert!(exec.join(&id).join("exit").exists(), "its exit file");
        assert_eq!(row.status, ExecStatus::Done, "{row:?}");
        assert_eq!(row.summary.unwrap().exit, Some(0));
        // its end is the job store's, through the one end
        let stored = r
            .inner
            .get()
            .unwrap()
            .queue
            .job(&id)
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            stored.phase.ended().map(|e| &e.verdict),
            Some(forseti::Verdict::Pass)
        ));
        assert_eq!(stored.exit, Some(0));
        let dir = exec.join(&id);
        assert!(!dir.join("stuck.txt").exists());
        let log = eitri::fs::read_to_string(dir.join("log")).unwrap();
        let deadline: f64 = log
            .lines()
            .find_map(|l| l.strip_prefix("deadline="))
            .and_then(|v| v.parse().ok())
            .unwrap_or_else(|| panic!("no deadline: {log}"));
        assert!(
            (start + 59.0..=start + 62.0).contains(&deadline),
            "{deadline} vs {start}"
        );
        // a job that names no limits has no guard
        let mut plain = spec(Starter::User, d.path(), "true", Duration::from_secs(60));
        plain.user.stall_s = None;
        assert!(guard_of(&plain).is_none());
    })
}

/// [I] The order the flake had, forced: the guard's second reading comes before the job prints again, so two readings
/// in a row see no output and the stall rule stops the job (`infra`, never a red).  The same job passes the test above
/// when the readings wait for its output.
#[test]
fn two_readings_without_output_stop_a_printing_job_at_stall() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        // never held: the guard reads again at once, whatever the job has printed
        let r = paced_guard(d.path(), false);
        // one dot, then nothing for as long as the job lives
        let id = r
            .start(guarded_spec(d.path(), "echo .; sleep 30"))
            .await
            .unwrap();
        let row = ended(&r, &id).await;
        local_stuck(d.path(), &row, &id, "stall");
    })
}
