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
/// slow the machine is. Each reading's line differs from the last: a job that said the same line again with no CPU or
/// disk use is a stalled job to the guard (item 15 of the hub isolation plan), not a printing one.
#[test]
fn a_printing_local_job_is_not_stopped_and_ends() {
    saman::entry(|b2| {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let go = d.path().join("go");
        fifo(&go);
        let slice = idle_slice(b2, d.path());
        let exec = d.path().join("exec");
        let released = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let (hook_go, hook_exec) = (go.clone(), exec.clone());
        let r = open_with(b2,
            d.path(),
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
                        annall::done(
                            crate::clock::blocking(move |b| {
                                let len = |p: &Path| eitri::fs::metadata(b, p).map(|m| m.len()).unwrap_or(0);
                                let at = len(&log);
                                annall::done(
                                    eitri::fs::write_pipe(b, &go, "go\n"),
                                    "the job reads the pipe",
                                );
                                // the last dot ends the job: its end is what the last reading waits for. The guard is
                                // dropped at that end and the test's folder goes soon after, so the folder going ends
                                // the wait too: nothing is left behind to wait for a file that will never come.
                                skuld::wait_until("the job's next output", 60, || {
                                    ((n + 1 < DOTS && len(&log) > at)
                                        || eitri::fs::present(b, &exit)
                                        || !eitri::fs::present(b, &log))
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
            "echo deadline=$DRGNX_JOB_DEADLINE; i=0; while [ $i -lt {DOTS} ]; do read x < {}; echo line$i; i=$((i+1)); done",
            go.display()
        );
        let id = r.start(guarded_spec(d.path(), &script)).await.unwrap();
        // every reading's wait ends on the job's output or its end, and the order is what the test forces: a wait that
        // reached its bound would have panicked in the hook (no claim about how long the machine took)
        let row = ended(&r, &id).await;
        assert!(eitri::fs::present_async(&exec.join(&id).join("exit")).await, "its exit file");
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
        assert!(!eitri::fs::present_async(&dir.join("stuck.txt")).await);
        let log = eitri::fs::read_to_string_async(dir.join("log"))
            .await
            .unwrap();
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
}).unwrap();
}

/// [I] The order the flake had, forced: the guard's second reading comes before the job prints again, so two readings
/// in a row see no output and the stall rule stops the job (`infra`, never a red).  The same job passes the test above
/// when the readings wait for its output.
#[test]
fn two_readings_without_output_stop_a_printing_job_at_stall() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let d = tempfile::tempdir().unwrap();
            // never held: the guard reads again at once, whatever the job has printed
            let r = paced_guard(b, d.path(), false);
            // one dot, then nothing for as long as the job lives
            let id = r
                .start(guarded_spec(d.path(), "echo .; sleep 30"))
                .await
                .unwrap();
            let row = ended(&r, &id).await;
            local_stuck(b, d.path(), &row, &id, "stall");
        })
    })
    .unwrap();
}

/// A hub whose jobs' slices are SLICE (a fixture cgroup folder; none: unreadable).
fn guard_open(b: &saman::Blocking, root: &Path, slice: Option<PathBuf>) -> Runner {
    open_with(
        b,
        root,
        Hooks {
            guard_slice: Some(Arc::new(move |_| slice.clone())),
            ..hooks()
        },
    )
}

/// A fixture slice that never moves: no CPU, no IO. Its files are written on a thread of their own ([`blocking`]).
fn idle_slice(b2: &saman::Blocking, root: &Path) -> PathBuf {
    let s = root.join("slice");
    eitri::fs::create_dir_all(b2, &s).unwrap();
    let files = s.clone();
    blocking(b2, move |b| {
        for (f, t) in [
            ("memory.current", "1048576\n"),
            ("cpu.stat", "usage_usec 1000\n"),
            ("io.stat", ""),
            ("memory.events", "oom 0\noom_kill 0\n"),
        ] {
            eitri::fs::write(b, files.join(f), t).unwrap();
        }
    });
    s
}

/// SCRIPT as a job with the local rows' short limits (stall 2 s, silent 4 s: test settings, read every second).
fn guarded_spec(root: &Path, script: &str) -> ExecSpec {
    let mut s = spec(Starter::User, root, script, Duration::from_secs(60));
    s.user.stall_s = Some(2);
    s.user.silent_s = Some(4);
    s
}

/// A local job stopped as stuck by RULE: `infra`, its `why`, `stuck.txt` and the log's last line. The files are read on
/// a thread of their own ([`blocking`]).
fn local_stuck(b2: &saman::Blocking, root: &Path, row: &ExecRow, id: &str, rule: &str) {
    assert_eq!(row.status, ExecStatus::Infra, "{row:?}");
    let dir = root.join("exec").join(id);
    let (why, report, log) = blocking(b2, move |b| {
        let read = |f: &str| eitri::fs::read_to_string(b, dir.join(f)).unwrap();
        (read("why"), read("stuck.txt"), read("log"))
    });
    assert_eq!(why, format!("infra: stuck ({rule})"));
    assert!(report.starts_with(&format!("stuck ({rule}): ")), "{report}");
    assert!(
        log.lines()
            .last()
            .is_some_and(|l| l.starts_with(&format!("=== stopped as stuck ({rule}, "))),
        "{log}"
    );
}

/// [C] The hub's own job that sleeps (its slice shows no CPU, no IO, and it prints nothing) stops at stall, as
/// `infra: stuck (stall)`, with its report.
#[test]
fn progress_local_idle_job_stops_at_stall() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let d = tempfile::tempdir().unwrap();
            let r = guard_open(b, d.path(), Some(idle_slice(b, d.path())));
            let id = r.start(guarded_spec(d.path(), "sleep 60")).await.unwrap();
            // ended before the job's own 60 s: the stall rule stopped it (the row says so)
            let row = ended(&r, &id).await;
            local_stuck(b, d.path(), &row, &id, "stall");
        })
    })
    .unwrap();
}

/// [C] A job that a restarted hub adopts keeps its guard: its limits are those of its start request, and it stops at
/// stall as it would under the hub that started it.
#[test]
fn an_adopted_job_keeps_its_guard() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let mut stalled = crate::proc::Command::new("sleep")
            .arg("60")
            .spawn(
                b,
                crate::proc::Io::Inherit,
                crate::proc::Io::Inherit,
                crate::proc::Io::Inherit,
            )
            .unwrap();
        let pid = stalled.id() as i32;
        let start_time = draugr::start_time(b, pid).unwrap();
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let q = left_starting_as(b, d.path(), "xadopted", &guarded_spec(d.path(), "make"));
            q.launched_on_owner(
                "xadopted",
                crate::runners::job::Proc {
                    pid,
                    start_time,
                    pgid: pid,
                    boot_id: draugr::boot_id(b).unwrap(),
                    unit: None,
                    relay: None,
                    keyed: false,
                    entity: None,
                    at: now(),
                },
            )
            .unwrap();
            // closed before the restart opens the store again
            drop(q.end(b));
            eitri::fs::write(b, d.path().join("exec/xadopted/log"), "its last line\n").unwrap();
            let slice = idle_slice(b, d.path());
            let (tx, mut read) = tokio::sync::mpsc::unbounded_channel();
            let r = open_with(
                b,
                d.path(),
                Hooks {
                    guard_slice: Some(Arc::new(move |_| Some(slice.clone()))),
                    guard_read: Some(Arc::new(move |_| {
                        // the readings after the first one have no reader
                        annall::done(tx.send(()), "test: a reading of the guard");
                        Box::pin(std::future::ready(()))
                    })),
                    ..hooks()
                },
            );
            r.restored().await;
            assert_eq!(
                r.get("xadopted").await.unwrap().unwrap().status,
                ExecStatus::Running
            );
            // a guard reads each second
            assert!(
                stund::real::timeout(Duration::from_secs(10), read.recv())
                    .await
                    .is_ok_and(|told| told.is_some()),
                "nobody guards the adopted job"
            );
            let row = ended(&r, "xadopted").await;
            local_stuck(b, d.path(), &row, "xadopted", "stall");
        });
        annall::done(stalled.kill(), "tests");
        annall::done(stalled.wait(), "tests");
    })
    .unwrap();
}

/// [C] (Task 33) The guard's stop of the hub's own job keeps its report in the hub's reports folder, named for the job.
#[test]
fn a_stuck_local_job_keeps_its_report_in_the_reports_folder() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let d = tempfile::tempdir().unwrap();
            let r = guard_open(b, d.path(), Some(idle_slice(b, d.path())));
            let id = r.start(guarded_spec(d.path(), "sleep 60")).await.unwrap();
            let row = ended(&r, &id).await;
            local_stuck(b, d.path(), &row, &id, "stall");
            let kept: Vec<_> = eitri::fs::read_dir_async(d.path().join("reports"))
                .await
                .expect("a reports folder")
                .filter_map(Result::ok)
                .filter(|e| e.file_name().to_string_lossy().contains(&id))
                .collect();
            assert_eq!(kept.len(), 1, "one report for {id}");
            let text = eitri::fs::read_to_string_async(kept[0].path())
                .await
                .unwrap();
            assert!(text.contains("stuck (stall)"), "{text}");
        })
    })
    .unwrap();
}

/// [C] A busy loop that prints nothing stops at silent; a slice the hub can't read never stalls (an unknown is no
/// proof of idleness).
#[test]
fn progress_local_busy_job_stops_at_silent() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let d = tempfile::tempdir().unwrap();
            let r = guard_open(b, d.path(), None);
            let id = r
                .start(guarded_spec(d.path(), "while :; do :; done"))
                .await
                .unwrap();
            let row = ended(&r, &id).await;
            local_stuck(b, d.path(), &row, &id, "silent");
        })
    })
    .unwrap();
}

/// A guard whose readings the test paces.  With MORE_OUTPUT, after each reading the guard waits until the job's log has
/// grown beyond what it was at that reading (the test's event, not a clock); without, it reads again at once.  The order of
/// a job's output against the readings is the test's.
fn paced_guard(b2: &saman::Blocking, root: &Path, more_output: bool) -> Runner {
    let slice = idle_slice(b2, root);
    let exec = root.join("exec");
    open_with(
        b2,
        root,
        Hooks {
            guard_slice: Some(Arc::new(move |_| Some(slice.clone()))),
            guard_read: Some(Arc::new(move |id| {
                let log = exec.join(id).join("log");
                let exit = exec.join(id).join("exit");
                Box::pin(async move {
                    if !more_output {
                        return;
                    }
                    // on a blocking thread: the wait is a poll on the log's size, and the runtime keeps running; a job
                    // that exited prints no more (the reading after its last dot would otherwise wait out the 60 s)
                    annall::done(
                        crate::clock::blocking(move |b| {
                            let len =
                                |p: &Path| eitri::fs::metadata(b, p).map(|m| m.len()).unwrap_or(0);
                            let at = len(&log);
                            skuld::wait_until("the job's next output", 60, || {
                                (len(&log) > at || eitri::fs::present(b, &exit)).then_some(())
                            })
                        })
                        .await,
                        "tokio::task::spawn_blocking",
                    );
                })
            })),
            ..hooks()
        },
    )
}

/// [C] (Task 33, runners batch 2) While a local job is under the guard, `jobs --once` shows the guard's reading under
/// the local machine (read at the guard's own reading, mid-job); once the job ends, the line is gone.
#[test]
fn the_guard_line_shows_while_a_local_job_runs_and_goes_at_its_end() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let d = tempfile::tempdir().unwrap();
            let slice = idle_slice(b, d.path());
            let qcell: Arc<std::sync::OnceLock<Arc<Queue>>> = Arc::default();
            let seen: Arc<Mutex<Vec<Vec<String>>>> = Arc::default();
            let (q2, seen2) = (qcell.clone(), seen.clone());
            let r = open_with(
                b,
                d.path(),
                Hooks {
                    guard_slice: Some(Arc::new(move |_| Some(slice.clone()))),
                    guard_read: Some(Arc::new(move |_id| {
                        let (q2, seen2) = (q2.clone(), seen2.clone());
                        Box::pin(async move {
                            let block = match q2.get() {
                                Some(q) => q.machine_block(0).await.unwrap_or_default(),
                                None => vec![],
                            };
                            let notes = block
                                .into_iter()
                                .find(|l| l.name == queue::LOCAL)
                                .map(|l| l.notes)
                                .unwrap_or_default();
                            saman::lock(&seen2).push(notes);
                        })
                    })),
                    ..hooks()
                },
            );
            assert!(qcell.set(r.inner().unwrap().queue.clone()).is_ok());
            let id = r.start(guarded_spec(d.path(), "sleep 60")).await.unwrap();
            ended(&r, &id).await;
            let guard = format!("guard {id}: ");
            let mid = saman::lock(&seen).clone();
            assert!(
                mid.iter().any(|n| n.iter().any(|l| l.starts_with(&guard))),
                "the reading shows mid-job: {mid:?}"
            );
            let after = qcell.get().unwrap().machine_block(0).await.unwrap();
            let local = after.into_iter().find(|l| l.name == queue::LOCAL).unwrap();
            assert!(
                !local.notes.iter().any(|l| l.starts_with(&guard)),
                "gone at the end: {:?}",
                local.notes
            );
        })
    })
    .unwrap();
}
