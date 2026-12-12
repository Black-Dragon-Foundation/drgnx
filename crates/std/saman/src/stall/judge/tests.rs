//! The judge's cases, each a value in and a verdict out.
//! test-pattern: pure (D)

use super::*;

const MS: fn(u64) -> Duration = Duration::from_millis;

fn worker(on_cpu: u64, run_wait: u64) -> Worker {
    Worker {
        thread: "saman-worker-7".into(),
        tid: 7,
        state: "R (running)".into(),
        wchan: "0".into(),
        on_cpu: MS(on_cpu),
        run_wait: MS(run_wait),
    }
}

fn read(workers: Vec<Worker>, throttled: Option<u64>, pressure: Option<(f64, f64)>) -> Evidence {
    Evidence::Read {
        workers,
        throttled: throttled.map(MS),
        pressure: pressure.map(|(cpu, io)| Pressure {
            cpu,
            io,
            from: PressureFrom::Cgroup,
        }),
    }
}

fn judged(late: u64, held: &[HeldPoll], evidence: Evidence) -> Verdict {
    judge(&Look {
        late: MS(late),
        threshold: MS(250),
        held,
        evidence,
    })
}

fn poll(task: &str, ms: u128, wait: Option<(&str, &str)>) -> HeldPoll {
    HeldPoll {
        thread: "saman-worker-7".into(),
        task: task.into(),
        ms,
        wait: wait.map(|(s, w)| (s.to_owned(), w.to_owned())),
    }
}

/// The case of the gate `ui-w6-g4`: late 1505 ms, the workers ran and did not wait, the machine shows no load: the hub's
/// own code held the worker, though no task is named.
#[test]
fn a_late_runtime_whose_worker_ran_with_no_load_is_held_unnamed() {
    let v = judged(
        1505,
        &[],
        read(vec![worker(1300, 40)], Some(0), Some((1.0, 0.5))),
    );
    let Verdict::Held(lines) = v else {
        panic!("{v:?}")
    };
    assert!(lines[0].contains("ran 1300 ms on the CPU"), "{lines:?}");
}

/// The same lateness with the run-queue wait of most of it: the machine did not run the thread.
#[test]
fn a_worker_that_waited_to_run_for_half_the_lateness_is_the_machines() {
    let v = judged(
        1505,
        &[],
        read(vec![worker(100, 1300)], Some(0), Some((1.0, 0.5))),
    );
    let Verdict::Late(line) = v else {
        panic!("{v:?}")
    };
    assert!(line.contains("waited 1300 ms to run"), "{line}");
    // and a throttle, or a pressure over its bound, is the machine's although the thread's wait is small
    for ev in [
        read(vec![worker(1300, 40)], Some(300), Some((1.0, 0.5))),
        read(vec![worker(1300, 40)], Some(0), Some((25.0, 0.5))),
        read(vec![worker(1300, 40)], Some(0), Some((1.0, 12.0))),
    ] {
        assert!(matches!(judged(1505, &[], ev), Verdict::Late(_)));
    }
}

/// A poll in progress past the threshold is the hub's code, named.
#[test]
fn a_poll_held_past_the_threshold_is_held_with_its_task() {
    let v = judged(
        60,
        &[poll(
            "session:turn",
            400,
            Some(("S (sleeping)", "futex_wait_queue")),
        )],
        read(vec![worker(10, 10)], Some(0), Some((1.0, 0.5))),
    );
    let Verdict::Held(lines) = v else {
        panic!("{v:?}")
    };
    assert_eq!(lines.len(), 1);
    assert!(
        lines[0].starts_with("saman-worker-7 in session:turn for 400 ms"),
        "{lines:?}"
    );
}

/// A poll the machine did not run (the worker waited on a run queue for half of it) is the machine's lateness; the same
/// poll with the worker on the CPU is the hub's code.
#[test]
fn a_poll_whose_worker_waited_to_run_is_the_machines_and_one_that_ran_is_held() {
    let p = [poll("search:tier2", 14_876, Some(("R (running)", "0")))];
    let waited = read(vec![worker(100, 14_000)], Some(0), Some((1.0, 0.5)));
    assert!(matches!(judged(14_878, &p, waited), Verdict::Late(_)));
    let ran = read(vec![worker(14_000, 100)], Some(0), Some((1.0, 0.5)));
    assert!(matches!(judged(14_878, &p, ran), Verdict::Held(_)));
}

/// A task that waits on a lock whose owner is not known is still a hold, with the owner `unknown`.
#[test]
fn a_lock_wait_with_an_unknown_owner_is_held() {
    let v = judged(
        60,
        &[poll("lock wait (owner unknown)", 400, None)],
        Evidence::Unavailable,
    );
    assert!(
        matches!(&v, Verdict::Held(l) if l[0].contains("owner unknown")),
        "{v:?}"
    );
}

/// A held worker in a wait inside a file system, with the disk's pressure over its bound, is the disk's load; with the
/// disk quiet it is the hub's call.
#[test]
fn a_held_worker_in_a_disk_wait_is_the_disks_only_while_the_disk_is_loaded() {
    let p = [poll(
        "proc:record",
        282,
        Some(("D (disk sleep)", "folio_wait_bit_common")),
    )];
    assert!(matches!(
        judged(300, &p, read(vec![], Some(0), Some((1.0, 30.0)))),
        Verdict::Late(_)
    ));
    assert!(matches!(
        judged(300, &p, read(vec![], Some(0), Some((1.0, 1.0)))),
        Verdict::Held(_)
    ));
    // no evidence is no proof of a load: the hold stands
    assert!(matches!(
        judged(300, &p, Evidence::Unavailable),
        Verdict::Held(_)
    ));
}

/// Late with nothing held, no machine cause and no worker on the CPU: nothing explains it.
#[test]
fn a_lateness_nothing_explains_is_unexplained_and_fails_a_test() {
    let idle = Worker {
        state: "S (sleeping)".into(),
        wchan: "ep_poll".into(),
        ..worker(5, 5)
    };
    let v = judged(
        5100,
        &[],
        read(vec![idle.clone()], Some(0), Some((1.0, 0.5))),
    );
    assert!(matches!(&v, Verdict::Unexplained(_)), "{v:?}");
    assert!(v.fails_a_test());
    // late 30 s with the CPU's pressure high: the machine's, a warning
    let v = judged(30_000, &[], read(vec![idle], Some(0), Some((60.0, 0.5))));
    assert!(matches!(&v, Verdict::Late(_)), "{v:?}");
    assert!(!v.fails_a_test());
}

/// Evidence that cannot be read is not proven: a warning, never a fail.
#[test]
fn evidence_that_cannot_be_read_is_a_warning() {
    let v = judged(5100, &[], Evidence::Unavailable);
    assert!(
        matches!(&v, Verdict::Late(l) if l.contains("not proven")),
        "{v:?}"
    );
    assert!(!v.fails_a_test());
    assert_eq!(judged(100, &[], Evidence::Unavailable), Verdict::Quiet);
}

/// One failing look is a thread that was not scheduled; two in a row are a stall, told once, and its end is told once.
/// A machine's lateness before the hold in the same episode does not tell the stall away.
#[test]
fn a_stall_is_two_failing_looks_after_a_late_one_in_one_episode() {
    let mut e = Episode::default();
    let held = Verdict::Held(vec!["w in t for 400 ms".into()]);
    let late = Verdict::Late("the machine".into());
    assert_eq!(e.step(&Verdict::Quiet), Event::Nothing);
    assert_eq!(e.step(&late), Event::Late("the machine".into()));
    // told once
    assert_eq!(e.step(&late), Event::Nothing);
    assert_eq!(e.step(&held), Event::Nothing);
    assert_eq!(
        e.step(&held),
        Event::Stall {
            unexplained: false,
            line: "w in t for 400 ms".into()
        }
    );
    assert_eq!(e.step(&held), Event::Nothing);
    assert_eq!(e.step(&Verdict::Quiet), Event::Ended);
    // a late look between two failing ones breaks the run
    assert_eq!(e.step(&held), Event::Nothing);
    assert!(matches!(e.step(&late), Event::Late(_)));
    assert_eq!(e.step(&held), Event::Nothing);
    // unexplained is a stall that says so
    let mut e = Episode::default();
    let un = Verdict::Unexplained("nothing".into());
    assert_eq!(e.step(&un), Event::Nothing);
    assert!(matches!(
        e.step(&un),
        Event::Stall {
            unexplained: true,
            ..
        }
    ));
}

/// The control plane's reading: a lateness that is the machine's or unexplained reads slow, for under the unit's own
/// watchdog; a hold of the hub's code and a lateness past the watchdog never do.
#[test]
fn a_lateness_that_is_not_the_hubs_reads_slow_until_the_unit_watchdog() {
    let late = Verdict::Late("the machine".into());
    let un = Verdict::Unexplained("nothing".into());
    let held = Verdict::Held(vec!["w in t".into()]);
    assert!(reads_slow(&late, MS(30_000)));
    assert!(reads_slow(&un, MS(30_000)));
    assert!(!reads_slow(&held, MS(300)));
    assert!(!reads_slow(&Verdict::Quiet, MS(300)));
    // at the unit's watchdog the beat reads as it stands: the ping stops
    assert!(!reads_slow(&late, WATCHDOG_SEC));
    assert!(!reads_slow(&un, WATCHDOG_SEC + MS(1)));
    assert!(reads_slow(&un, WATCHDOG_SEC - MS(1)));
}

/// macOS (test j): the host's busy share from two reads of its tick counters, and the process evidence by value.
#[test]
fn the_macos_readings_parse_by_value() {
    assert_eq!(busy_percent([10, 10, 80, 0], [20, 20, 160, 0]), Some(20.0));
    assert_eq!(busy_percent([1, 1, 1, 1], [1, 1, 1, 1]), None);
    // an idle host: no pressure; a busy one over the CPU bound reads the machine's
    let ev = process_evidence(MS(100), busy_percent([0, 0, 0, 0], [50, 30, 20, 0]));
    assert!(matches!(
        &ev,
        Evidence::Read { pressure: Some(p), .. } if p.cpu == 80.0 && p.from == PressureFrom::Host
    ));
    assert!(matches!(judged(5100, &[], ev), Verdict::Late(_)));
    // the process ran through the lateness on a quiet host: the hub's own
    let ran = process_evidence(MS(4000), busy_percent([0, 0, 0, 0], [1, 1, 98, 0]));
    assert!(matches!(judged(5100, &[], ran), Verdict::Held(_)));
    // a quiet host and a quiet process: nothing explains it
    let quiet = process_evidence(MS(10), Some(1.0));
    assert!(matches!(judged(5100, &[], quiet), Verdict::Unexplained(_)));
}

/// Test (g): over any sequence of looks, the episode tells each stall once and its end once, and each machine cause once
/// between two quiet looks. A stall is a maximal run of two or more failing looks (`Held`, `Unexplained`); a look that is
/// not failing ends it.
#[test]
fn over_any_order_of_looks_the_episode_tells_one_line_for_each_stall() {
    let kinds = |n: u64| match n % 4 {
        0 => Verdict::Quiet,
        1 => Verdict::Late("machine".into()),
        2 => Verdict::Held(vec!["w in t".into()]),
        _ => Verdict::Unexplained("nothing".into()),
    };
    let failing = |v: &Verdict| matches!(v, Verdict::Held(_) | Verdict::Unexplained(_));
    for seed in 1..=300u64 {
        let mut rng = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        let mut next = move || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };
        let looks: Vec<Verdict> = (0..60).map(|_| kinds(next())).collect();
        let mut e = Episode::default();
        let (mut stalls, mut ends, mut runs) = (0u32, 0u32, 0u32);
        let (mut lates, mut open) = (0u32, false);
        let mut run = 0u32;
        for (i, v) in looks.iter().enumerate() {
            // the model of a stall: a run of failing looks reaching two
            run = if failing(v) { run + 1 } else { 0 };
            if run == 2 {
                runs += 1;
            }
            match e.step(v) {
                Event::Stall { .. } => {
                    assert!(
                        run >= 2,
                        "seed {seed} look {i}: a stall before two failing looks"
                    );
                    assert!(!open, "seed {seed} look {i}: a second stall in one episode");
                    open = true;
                    stalls += 1;
                }
                Event::Ended => {
                    assert!(open, "seed {seed} look {i}: an end with no stall");
                    assert!(!failing(v), "seed {seed} look {i}: ended by a failing look");
                    open = false;
                    ends += 1;
                }
                Event::Late(_) => {
                    lates += 1;
                    assert!(lates <= 1, "seed {seed} look {i}: a cause told twice");
                    assert!(matches!(v, Verdict::Late(_)));
                }
                Event::Nothing => {}
            }
            if matches!(v, Verdict::Quiet) {
                lates = 0;
            }
        }
        assert_eq!(
            stalls, runs,
            "seed {seed}: one line for each run of failing looks"
        );
        assert_eq!(
            stalls - ends,
            u32::from(open),
            "seed {seed}: every stall but the open one has its end"
        );
    }
}

// ---- the readers' fixtures ----

#[test]
fn schedstat_gives_the_time_on_the_cpu_and_the_wait_to_run() {
    assert_eq!(
        parse_schedstat("1500000000 300000000 42\n"),
        Some((MS(1500), MS(300)))
    );
    assert_eq!(parse_schedstat("nope"), None);
}

#[test]
fn cpu_stat_gives_the_throttled_time() {
    let text = "usage_usec 100\nuser_usec 60\nsystem_usec 40\nnr_periods 9\nnr_throttled 3\nthrottled_usec 250000\nnr_bursts 0\n";
    assert_eq!(parse_throttled(text), Some(MS(250)));
    assert_eq!(parse_throttled("usage_usec 100\n"), None);
}

#[test]
fn a_pressure_file_gives_some_avg10() {
    let text = "some avg10=23.45 avg60=10.00 avg300=1.00 total=123456\nfull avg10=1.00 avg60=0.00 avg300=0.00 total=1\n";
    assert_eq!(parse_pressure(text), Some(23.45));
    assert_eq!(parse_pressure("full avg10=1.00\n"), None);
}

#[test]
fn the_own_cgroup_folder_is_read_from_proc_self_cgroup() {
    assert_eq!(
        cgroup_dir("0::/user.slice/app.scope\n").as_deref(),
        Some("/sys/fs/cgroup/user.slice/app.scope")
    );
    // in a container with its own cgroup namespace the hub's folder is the root of the mount
    assert_eq!(cgroup_dir("0::/\n").as_deref(), Some("/sys/fs/cgroup"));
    assert_eq!(cgroup_dir("12:cpu:/x\n"), None);
}

/// The hub's cgroup first; the host's `/proc/pressure` only for a file that is missing.
#[test]
fn the_pressure_is_the_hubs_cgroup_and_the_hosts_only_where_that_is_missing() {
    let own_cpu = "some avg10=5.00 avg60=0 avg300=0 total=1\n";
    let own_io = "some avg10=6.00 avg60=0 avg300=0 total=1\n";
    let host_cpu = "some avg10=90.00 avg60=0 avg300=0 total=1\n";
    let host_io = "some avg10=80.00 avg60=0 avg300=0 total=1\n";
    // the cgroup's files answer: the host's load is not the hub's
    let p = pressure_from(Some(own_cpu), Some(own_io), Some(host_cpu), Some(host_io)).unwrap();
    assert_eq!((p.cpu, p.io, p.from), (5.0, 6.0, PressureFrom::Cgroup));
    // no cgroup files: the host's
    let p = pressure_from(None, None, Some(host_cpu), Some(host_io)).unwrap();
    assert_eq!((p.cpu, p.io, p.from), (90.0, 80.0, PressureFrom::Host));
    // nothing anywhere: no pressure
    assert_eq!(pressure_from(None, None, None, None), None);
}
