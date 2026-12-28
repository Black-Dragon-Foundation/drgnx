//! test-pattern: pure (D): `serve` against the fake platform on a manual clock; the memory figures, the swap and the hub's
//! frames are values the test gives. The pause before the stop (the allocator design, 5.3.5, the second revision of
//! 2026-12-24): the reclaim of a frozen job goes step by step, a restart takes it up, a stop ends a frozen job, and a job's
//! CPU and disk weights follow its priority.

use super::act::window;
use super::*;
use crate::linux::jobexec::Control;
use forseti::Priority;
use jord::linux::probe::JobRead;

/// The test's clock, with a time of day of its own: how long a job runs is read from that.
pub(super) fn on_clock() -> stund::Manual {
    stund::Manual::with_wall(UNIX_EPOCH + Duration::from_secs(1_800_000_000))
}

/// Attempt 1 of job J2.
fn second() -> JobRef {
    JobRef {
        job: "j2".into(),
        attempt: 1,
        nonce: hofr::Nonce([2; 16]),
    }
}

/// Job R of PRIORITY, whose stage reads its rows with PARSER, admitted and started; its folder.
pub(super) fn starts(
    b: &saman::Blocking,
    (s, out): (&mut Serve<Out>, &Out),
    r: &JobRef,
    priority: Priority,
    parser: &str,
) -> PathBuf {
    s.handle(
        b,
        Frame::Job {
            r: r.clone(),
            spec: Box::new(crate::serve::tests_spec()),
            priority,
            expected: None,
            input_key: String::new(),
            head: None,
            est: forseti::estimate::KeyEstimate {
                wall_p50_s: Some(3000.0),
                wall_p95_s: Some(6000.0),
                ..crate::serve::warm_est(1024)
            },
        },
    );
    let answer = out.take();
    assert!(
        answer.iter().any(|f| matches!(f, Frame::Admit { .. })),
        "admitted: {answer:?}"
    );
    s.handle(
        b,
        Frame::Start {
            r: r.clone(),
            image: Some(TESTS_IMAGE.into()),
            env: vec![],
            net_hosts: vec![],
            net: vec![],
            pins: vec![],
            parser: parser.into(),
        },
    );
    let dir = attempts::dir(&s.cfg.root, &r.job, r.attempt);
    // the fake's job-exec wrote its result at launch; a running attempt has none yet
    eitri::fs::remove_file(b, dir.join(RESULT)).unwrap();
    out.take();
    dir
}

/// CALLS as a machine with pressure files and with swap, on which each job holds 8000 MiB and a reclaim frees FREES MiB.
fn machine(calls: &Shared<Calls>, frees: u64) {
    let mut c = saman::lock(calls);
    c.psi_trigger = true;
    c.swap = true;
    c.reclaim_frees_mib = frees;
    for id in ["j1_1", "j2_1"] {
        c.job_reads.insert(
            id.into(),
            JobRead {
                need_mib: 8000,
                current_mib: 8000,
                peak_mib: 8000,
                ..JobRead::default()
            },
        );
    }
}

/// A dedicated `serve` with `j1` and the younger `j2`, both P3, on a machine whose reclaims free FREES MiB each.
fn two_jobs(
    b: &saman::Blocking,
    d: &Path,
    clock: &stund::Manual,
    frees: u64,
) -> (Serve<Out>, Out, Shared<Calls>, Up, PathBuf) {
    let (mut s, out, calls, up) = serve_with(b, d, MachineRole::Dedicated, Shared::default());
    machine(&calls, frees);
    hello(b, &mut s);
    s.ready(b);
    out.take();
    starts(b, (&mut s, &out), &jr(), Priority::P3, "");
    window(b, (&mut s, &out), clock, &calls, |_| {});
    let dir = starts(b, (&mut s, &out), &second(), Priority::P3, "");
    window(b, (&mut s, &out), clock, &calls, |_| {});
    (s, out, calls, up, dir)
}

/// [`two_jobs`]; then 900 MiB are available and free for jobs (the floor is no term of a dedicated machine), the work slice
/// stalls on memory for one window, and `serve` looks once.
fn short(
    b: &saman::Blocking,
    d: &Path,
    clock: &stund::Manual,
    frees: u64,
) -> (Serve<Out>, Out, Shared<Calls>, Up, PathBuf) {
    let (mut s, out, calls, up, dir) = two_jobs(b, d, clock, frees);
    set_avail(&calls, 900);
    window(b, (&mut s, &out), clock, &calls, |r| {
        r.mem_full_work_us += 600_000
    });
    (s, out, calls, up, dir)
}

fn reclaims(calls: &Shared<Calls>) -> Vec<(String, u64)> {
    saman::lock(calls).reclaimed.clone()
}

/// [D] A dedicated machine short of memory pauses the youngest job and pushes its memory out in steps: each step ends in a
/// look, the next step asks for what is still missing, and it stops when memory is not short any more, with most of the
/// job still in memory. No job ends, and the hub hears what the pause is for.
#[test]
fn a_short_machine_pushes_out_only_what_is_missing() {
    saman::entry(|b| {
        let clock = on_clock();
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let (mut s, _out, calls, _, dir) = short(b, d.path(), &clock, 150);
        assert_eq!(saman::lock(&calls).paused, vec!["j2_1".to_string()]);
        let rec = Control::read(b, &dir);
        assert_eq!(
            (rec.freezes, rec.signal),
            (1, Some(forseti::control::Signal::MemFullWork)),
            "{rec:?}"
        );
        // the step landed: the look is due at once, no window needs to pass
        for _ in 0..6 {
            if s.ready_due {
                s.ready(b);
            }
        }
        // 900 free, the goal is 1280: 380 are missing, then 230, then 80
        let asked = |mib| ("j2_1".to_string(), mib);
        assert_eq!(reclaims(&calls), vec![asked(380), asked(230), asked(80)]);
        assert!(saman::lock(&calls).killed.is_empty());
    })
    .unwrap();
}

/// [D] A step that moves nothing is the last one of that job. With no other job that a freeze can help, the memory stays
/// short and the paused job, the first of the rank, is shed.
#[test]
fn a_reclaim_that_moves_nothing_ends_and_the_paused_job_is_shed() {
    saman::entry(|b| {
        let clock = on_clock();
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _, dir) = short(b, d.path(), &clock, 0);
        // two windows: the fake's memory does not come back at a kill, so a later one would end the next job
        for _ in 0..2 {
            window(b, (&mut s, &out), &clock, &calls, |r| {
                r.mem_full_work_us += 600_000
            });
        }
        assert_eq!(reclaims(&calls), vec![("j2_1".to_string(), 380)]);
        assert_eq!(saman::lock(&calls).killed, vec!["j2_1".to_string()]);
        assert!(Control::read(b, &dir).killed);
    })
    .unwrap();
}

/// [D] A `serve` that starts again in the middle of a reclaim finds the job frozen by its record: it does not freeze it
/// again and does not let it go, and goes on with the reclaim while memory is short.
#[test]
fn a_restart_goes_on_with_a_reclaim() {
    saman::entry(|b| {
        let clock = on_clock();
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let (s, _out, calls, up, _) = short(b, d.path(), &clock, 300);
        assert_eq!(saman::lock(&calls).paused, vec!["j2_1".to_string()]);
        s.end(b);
        let (mut s, out, calls, _) = serve_up(
            b,
            d.path(),
            MachineRole::Dedicated,
            Shared::default(),
            None,
            None,
            up,
        );
        machine(&calls, 300);
        set_avail(&calls, 900);
        hello(b, &mut s);
        s.ready(b);
        for _ in 0..3 {
            window(b, (&mut s, &out), &clock, &calls, |r| {
                r.mem_full_work_us += 600_000
            });
        }
        let c = saman::lock(&calls);
        assert_eq!(c.reclaimed.first(), Some(&("j2_1".to_string(), 380)));
        assert!(
            c.paused.is_empty() && c.unpaused.is_empty() && c.killed.is_empty(),
            "paused {:?}, let go {:?}, killed {:?}",
            c.paused,
            c.unpaused,
            c.killed
        );
    })
    .unwrap();
}

/// The deferred calls run, oldest first, with those that their ends make, but none named HELD: how many of these wait.
fn run_but(b: &saman::Blocking, s: &mut Serve<Out>, held: &str) -> usize {
    for _ in 0..60 {
        let next = s.calls.pending().into_iter().find(|c| c.1 != held);
        let Some((id, ..)) = next else {
            return s.calls.pending().len();
        };
        let (_, work) = s.calls.take_deferred(id, true).unwrap();
        let done = work(b);
        assert!(s.call_done(b, id, Ok(done)) == Next::Go);
    }
    panic!("the calls have no end: {:?}", s.calls.pending());
}

/// [D] (the fleet's row, 2026-12-24: podman refused the second thaw of one pause, and the job was said to stay frozen) A
/// freeze or a thaw that takes longer than a window is asked once: the looks before its end start no second one.
#[test]
fn a_freeze_and_a_thaw_that_run_are_not_asked_again() {
    saman::entry(|b| {
        let clock = on_clock();
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _, dir) = two_jobs(b, d.path(), &clock, 300);
        s.calls.defer();
        for (act, avail) in [("freeze", 900), ("thaw", 16_384)] {
            set_avail(&calls, avail);
            let mut waits = 0;
            for _ in 0..3 {
                window(b, (&mut s, &out), &clock, &calls, |r| {
                    if act == "freeze" {
                        r.mem_full_work_us += 600_000
                    }
                });
                waits = run_but(b, &mut s, act);
            }
            assert_eq!(waits, 1, "one {act} runs: {:?}", s.calls.pending());
            assert_eq!(run_but(b, &mut s, ""), 0);
            let frozen = Control::read(b, &dir).frozen_since_ms.is_some();
            assert_eq!(frozen, act == "freeze", "after the {act}");
        }
        let c = saman::lock(&calls);
        let once = vec!["j2_1".to_string()];
        assert_eq!((&c.paused, &c.unpaused), (&once, &once));
    })
    .unwrap();
}

/// [D] `jobs stop` of a job that is frozen for memory ends it where it stands: its processes are killed with no thaw before,
/// its end is told as cancelled, and no reclaim is asked for it any more.
#[test]
fn a_stop_ends_a_paused_job() {
    saman::entry(|b| {
        let clock = on_clock();
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, up, _) = short(b, d.path(), &clock, 300);
        assert_eq!(saman::lock(&calls).paused, vec!["j2_1".to_string()]);
        s.handle(b, Frame::Cancel { r: second() });
        assert_eq!(saman::lock(&calls).killed, vec!["j2_1".to_string()]);
        saman::lock(&up).remove("fake-j2");
        s.pump(b, true);
        let told = out.take();
        assert!(
            told.iter().any(|f| matches!(
                f,
                Frame::Finished { r, result } if *r == second() && result["verdict"] == "Cancelled"
            )),
            "{told:?}"
        );
        let before = reclaims(&calls).len();
        window(b, (&mut s, &out), &clock, &calls, |_| {});
        assert_eq!(reclaims(&calls).len(), before);
        assert!(saman::lock(&calls).unpaused.is_empty(), "no thaw");
    })
    .unwrap();
}

/// [D] A disk that is full of work freezes the older job, which works it, not the younger one, which does not. The hub hears
/// its disk work, and the job's record keeps it for the list that a later link sends.
#[test]
fn a_full_disk_pauses_the_job_that_works_it_and_says_how_much() {
    saman::entry(|b| {
        let clock = on_clock();
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _, _) = two_jobs(b, d.path(), &clock, 0);
        let mut looks = |windows: usize, mb: [u64; 2], full_us: u64| -> Vec<Frame> {
            (0..windows)
                .flat_map(|_| {
                    for (id, mb) in ["j1_1", "j2_1"].into_iter().zip(mb) {
                        let mut c = saman::lock(&calls);
                        let r = c.job_reads.get_mut(id).unwrap();
                        r.io_bytes = Some(r.io_bytes.unwrap_or(0) + mb * 1_000_000);
                    }
                    window(b, (&mut s, &out), &clock, &calls, |r| {
                        r.io_full_system_us += full_us
                    })
                })
                .collect()
        };
        looks(1, [0, 0], 0);
        let told = looks(15, [360, 2], 1_800_000);
        assert_eq!(saman::lock(&calls).paused, vec!["j1_1".to_string()]);
        assert!(
            told.iter()
                .any(|f| matches!(f, Frame::Froze { r, disk_mbs: Some(180), .. } if *r == jr())),
            "{told:?}"
        );
        let l = s.live_attempt("j1").unwrap();
        let listed = attempts::frozen_of(b, &l.dir, &l.meta).unwrap();
        assert_eq!(listed.disk_mbs, Some(180));
    })
    .unwrap();
}

/// What two jobs on a full disk get, window after window: the pauses, the thaws and the kills so far. RECORDS: the windows
/// are recorded; without, the recording is emptied before each window.
fn on_a_full_disk(records: bool) -> (Vec<[usize; 3]>, Vec<forseti::control::DiskWindow>) {
    saman::entry(|b| {
        let clock = on_clock();
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _, _) = two_jobs(b, d.path(), &clock, 0);
        let mut acts = vec![];
        for i in 0..30 {
            if !records {
                s.link.disk_minutes = Default::default();
            }
            window(b, (&mut s, &out), &clock, &calls, |r| {
                r.io_full_system_us += if i == 0 { 0 } else { 1_800_000 }
            });
            let c = saman::lock(&calls);
            acts.push([c.paused.len(), c.unpaused.len(), c.killed.len()]);
        }
        let windows = s.link.disk_minutes.windows.values();
        (acts, windows.flat_map(|w| w.iter()).collect())
    })
    .unwrap()
}

/// [D] The recording has the windows as the rule counted them: fifteen full ones up to the pause, then those of the paused
/// job.
#[test]
fn the_recording_has_the_windows_that_the_rule_counted() {
    use forseti::control::DiskWindow::{Full, Paused};
    let (acts, windows) = on_a_full_disk(true);
    let at = acts.iter().position(|a| a[0] == 1).expect("a pause");
    assert_eq!(at, 15, "{acts:?}");
    let row = windows
        .windows(17)
        .any(|w| w[..15].iter().all(|w| *w == Full) && w[15] == Paused && w[16] == Paused);
    assert!(row, "{windows:?}");
}

/// [D] The controller does the same with the recording and without it, window after window.
#[test]
fn the_recording_of_the_windows_changes_no_act() {
    let (with, without) = (on_a_full_disk(true).0, on_a_full_disk(false).0);
    assert_eq!(with, without);
    assert!(with.iter().any(|a| a[0] == 1), "{with:?}");
}

/// The CPU and the IO weight of the last properties in PROPS that hold them.
fn weights(props: &[(String, String)]) -> (Option<&str>, Option<&str>) {
    let last = |name: &str| {
        props
            .iter()
            .rev()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    };
    (last("CPUWeight"), last("IOWeight"))
}

/// The properties that `serve` wrote on the slice of `j1` after its start.
fn written(calls: &Shared<Calls>) -> Vec<(String, String)> {
    saman::lock(calls)
        .props
        .iter()
        .filter(|(unit, _)| unit.contains("j1_1"))
        .flat_map(|(_, p)| p.clone())
        .collect()
}

/// [D] (the user, 2026-12-24: slow it down by the job's priority) A job starts with the CPU and the disk weight of its
/// priority: each priority counts at least twice the next one.
#[test]
fn a_job_starts_with_the_weights_of_its_priority() {
    for (priority, weight) in [
        (Priority::P1, "100"),
        (Priority::P2, "50"),
        (Priority::P3, "20"),
        (Priority::P4, "10"),
        (Priority::P5, "5"),
    ] {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let (mut s, out, calls, _) = serve(b, d.path());
            hello(b, &mut s);
            s.ready(b);
            out.take();
            starts(b, (&mut s, &out), &jr(), priority, "");
            let c = saman::lock(&calls);
            assert_eq!(
                weights(&c.start_limits[0].1),
                (Some(weight), Some(weight)),
                "{priority:?}"
            );
        })
        .unwrap();
    }
}

/// [D] (point a: a gate joins an author's job) The hub's word that a running job counts with a higher priority: its
/// weights are written, its record keeps the priority for a restart, and the controller ranks it by it. The same word again
/// writes nothing.
#[test]
fn a_change_of_priority_moves_the_weights_and_the_rank() {
    saman::entry(|b| {
        let clock = on_clock();
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _) = serve(b, d.path());
        machine(&calls, 0);
        hello(b, &mut s);
        s.ready(b);
        out.take();
        let dir = starts(b, (&mut s, &out), &jr(), Priority::P3, "");
        let to = |priority| Frame::Priority { r: jr(), priority };
        s.handle(b, to(Priority::P1));
        assert_eq!(weights(&written(&calls)), (Some("100"), Some("100")));
        assert_eq!(Control::read(b, &dir).prio, Some(Priority::P1));
        s.ready(b);
        let last = s.link.last.clone().unwrap();
        assert_eq!(s.facts(&last, None).running[0].priority, Priority::P1);
        let writes = saman::lock(&calls).props.len();
        s.handle(b, to(Priority::P1));
        assert_eq!(saman::lock(&calls).props.len(), writes, "the same word");
    })
    .unwrap();
}

/// [D] A slowed job keeps the slow's weight through a change of its priority; when the slow is lifted it gets the weights
/// of the priority it has then.
#[test]
fn a_lifted_slow_gives_the_weights_of_the_priority_back() {
    saman::entry(|b| {
        let clock = on_clock();
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _) = serve(b, d.path());
        machine(&calls, 0);
        hello(b, &mut s);
        s.ready(b);
        out.take();
        starts(b, (&mut s, &out), &jr(), Priority::P3, "");
        let job = forseti::JobId("j1".into());
        let slow = |s: &mut Serve<Out>, a: forseti::control::Action| {
            s.act(&a, Default::default(), |_| FIGURES);
        };
        slow(&mut s, forseti::control::Action::Slow { job: job.clone() });
        assert_eq!(weights(&written(&calls)).0, Some("1"));
        s.handle(
            b,
            Frame::Priority {
                r: jr(),
                priority: Priority::P2,
            },
        );
        assert_eq!(weights(&written(&calls)).0, Some("1"), "it stays slowed");
        slow(&mut s, forseti::control::Action::Unslow { job });
        assert_eq!(weights(&written(&calls)), (Some("50"), Some("50")));
    })
    .unwrap();
}

/// [D] (the manager, 2026-12-24: the pack says what a test job is, never a stage's name) An attempt whose stage reads rows
/// is a test job for the rank; one whose exit code decides is not.
#[test]
fn a_stage_that_reads_rows_is_a_test_job() {
    for (parser, test_job) in [("junit", true), ("exit", false), ("", false)] {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let (mut s, out, _, _) = serve(b, d.path());
            hello(b, &mut s);
            s.ready(b);
            out.take();
            starts(b, (&mut s, &out), &jr(), Priority::P3, parser);
            let l = s.live_attempt("j1").unwrap();
            assert_eq!(l.meta.test_job, test_job, "{parser:?}");
        })
        .unwrap();
    }
}

const FIGURES: crate::serve::act::Figures = crate::serve::act::Figures {
    free_mib: 500,
    avail_mib: 900,
    swap_free_mib: 64_000,
    need_mib: 8000,
    priority: Priority::P3,
};

/// [D] The line of an act says the figures that it was decided on.
#[test]
fn an_acts_line_says_its_figures() {
    assert_eq!(
        FIGURES.words(),
        "free for jobs 500 MiB, available 900 MiB, free swap 64000 MiB; the job holds 8000 MiB and has priority 3"
    );
}
