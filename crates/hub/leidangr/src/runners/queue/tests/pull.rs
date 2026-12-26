//! A runner in `fill` pulls and the hub answers with a job (allocator design 5.3.7): a job goes only to a runner that
//! pulls and that it fits, the hub keeps no figure of what a runner holds, `job-waiting` goes on change, and the head
//! drains on one runner only. test-pattern: [D] pure, the queue fed by hand on the virtual clock.

use super::*;

type Heard = tokio::io::Lines<tokio::io::BufReader<tokio::io::DuplexStream>>;

/// The frames that RUNNER was sent up to now, as JSON: read up to a `ping` sent after them (one session sends in order).
async fn heard(q: &Queue, runner: &str, lines: &mut Heard, mark: u64) -> Vec<Value> {
    let name = runner.to_string();
    assert!(q.core(move |st| {
        st.runners[&name]
            .session
            .send(Frame::Ping { at: mark, ms: 0 })
    }));
    let mut all = vec![];
    while let Some(line) = lines.next_line().await.unwrap() {
        let Ok(f) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if f["t"] == "ping" && f["at"] == mark {
            return all;
        }
        all.push(f);
    }
    panic!("the link to {runner} ended");
}

/// The frames of kind T among FRAMES.
fn of(frames: &[Value], t: &str) -> Vec<Value> {
    frames.iter().filter(|f| f["t"] == t).cloned().collect()
}

fn machine(q: &Queue, id: &str) -> Option<String> {
    q.row_on_owner(id).unwrap().machine
}

// [D] pure: a pull gets the first job of the queue's order that fits it: the first one (priority 1) needs more than the
// runner says is free, so the second one, behind it, takes the pull
#[test]
fn a_pull_gets_the_first_job_that_fits() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello_free(&q, "r1", true, 3000, 100);
            q.submit_on_owner(job("big", Priority::P1, 9000), 100);
            q.submit_on_owner(job("small", Priority::P3, 64), 100);
            q.tick(100);
            assert_eq!(machine(&q, "big"), None, "9 GiB is not free there");
            assert_eq!(machine(&q, "small").as_deref(), Some("r1"));
        })
    })
    .unwrap();
}

// [D] pure: the pull stands until a job comes: a job that arrives later gets it, with no new state and no new pull
#[test]
fn a_standing_pull_gets_a_job_on_arrival() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            q.tick(100);
            q.tick(150);
            q.submit_on_owner(job("x1", Priority::P3, 64), 200);
            assert_eq!(placed(&q, 200).as_deref(), Some("r1"));
        })
    })
    .unwrap();
}

// [D] pure (c45 item a; the allocator design 5.2): the state frame handler keeps a runner's standing pull while it drains
// with a backfill window (`takes_pulls`), and ends it at a drain with none
#[test]
fn a_standing_pull_holds_through_a_drain_only_with_a_backfill_window() {
    use forseti::control::{Backfill, Reason, State};
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            let pull = |q: &Queue| q.core(|st| st.runners.get("r1").and_then(|r| r.pull));
            assert!(pull(&q).is_some(), "fill: the pull stands");
            let drain = |counter: u64, backfill: Option<Backfill>| {
                let said = says::Said {
                    free_mib: 20_000,
                    avail_mib: 30_000,
                    ..Default::default()
                };
                let version = forseti::attempt::Version { epoch: 1, counter };
                let mut f = says::state_frame_at(version, &said, vec![]);
                if let Frame::State { frame, .. } = &mut f {
                    frame.state = State::Hold(Reason::Drain {
                        head: forseti::JobId("head".into()),
                    });
                    frame.backfill = backfill;
                }
                f
            };
            let window = Backfill {
                before_s: 600,
                spare_mib: 0,
            };
            frame(&q, "r1", drain(1000, Some(window)), 101);
            assert!(pull(&q).is_some(), "a drain with a window keeps the pull");
            frame(&q, "r1", drain(1001, None), 102);
            assert!(pull(&q).is_none(), "a drain with no window ends it");
        })
    })
    .unwrap();
}

// [D] pure (desktop, 2026-12-22 10:20Z: a `fmt` job waited for "desktop: io pressure"): a runner that holds for the disk's
// pressure keeps its pull, and the hub gives it a light job; a heavy job ahead of it in the order stays, with the pressure
// as its reason, and starts when the runner fills again
#[test]
fn a_light_job_goes_to_a_runner_that_holds_for_the_disks_pressure() {
    use forseti::control::{Reason, Signal, State};
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            // both jobs ran before: their estimates have rows
            for id in ["heavy", "light"] {
                let ran = json!({"verdict": "Pass", "wall_s": 5.0, "cpu_s": 5.0, "mem_peak_mib": 64, "jobs": 1});
                let spec = job(id, Priority::P2, 64).spec;
                q.hand(move |_, q, st| q.record_run(st, &spec, "r1", &ran, 50));
            }
            let said = says::Said {
                free_mib: 20_000,
                avail_mib: 30_000,
                ..Default::default()
            };
            let state = |counter: u64, state: State| {
                let version = forseti::attempt::Version { epoch: 1, counter };
                let mut f = says::state_frame_at(version, &said, vec![]);
                if let Frame::State { frame, .. } = &mut f {
                    frame.state = state;
                }
                f
            };
            let over = State::Hold(Reason::Over {
                signal: Signal::IoFullSystem,
                pct: 32.7,
                target: 30.0,
            });
            frame(&q, "r1", state(1000, over), 101);
            let mut heavy = job("heavy", Priority::P1, 64);
            heavy.spec.weight = forseti::Weight::Heavy;
            q.submit_on_owner(heavy, 101);
            q.submit_on_owner(job("light", Priority::P4, 64), 101);
            q.tick(101);
            assert_eq!(machine(&q, "heavy"), None, "the disk is over its target");
            let waiting = q.row_on_owner("heavy").unwrap().waiting.unwrap_or_default();
            assert!(waiting.contains("io"), "{waiting}");
            assert_eq!(machine(&q, "light").as_deref(), Some("r1"));
            let r = current(&q, "light");
            admitted(&q, "r1", &r, 64, 102);
            frame(&q, "r1", state(2000, State::Fill), 103);
            frame(
                &q,
                "r1",
                Frame::Pull {
                    version: forseti::attempt::Version {
                        epoch: 1,
                        counter: 2000,
                    },
                    free_for_jobs_mib: 20_000,
                },
                103,
            );
            q.tick(103);
            assert_eq!(machine(&q, "heavy").as_deref(), Some("r1"));
        })
    })
    .unwrap();
}

// [D] pure (R-G 2 part 2): a job whose least memory is more than a runner's ceiling for one job is refused there with
// `BelowFloor` (it never fits, whatever is free) and runs on a runner whose ceiling covers it
#[test]
fn a_job_above_a_runners_ceiling_is_refused_there_and_runs_elsewhere() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello_free(&q, "r1", true, 40_000, 100);
            frame(&q, "r1", Frame::Ceiling { mib: 16_384 }, 100);
            q.submit_on_owner(job("big", Priority::P3, 24_576), 100);
            q.tick(100);
            assert_eq!(machine(&q, "big"), None, "16 GiB is its ceiling");
            let waiting = q.row_on_owner("big").unwrap().waiting.unwrap_or_default();
            assert!(
                waiting.contains("the machine's ceiling for one job is 16384 MiB"),
                "{waiting}"
            );
            add(&q, "r2", 600);
            hello_free(&q, "r2", true, 40_000, 101);
            frame(&q, "r2", Frame::Ceiling { mib: 65_536 }, 101);
            q.tick(101);
            assert_eq!(machine(&q, "big").as_deref(), Some("r2"));
        })
    })
    .unwrap();
}

// [D] pure: a pull is used up by its job: the next job waits until the runner pulls again (after it admitted the first)
#[test]
fn a_pull_is_used_up_by_its_job() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            q.submit_on_owner(job("x1", Priority::P2, 64), 100);
            q.submit_on_owner(job("x2", Priority::P4, 64), 100);
            q.tick(100);
            assert_eq!(machine(&q, "x1").as_deref(), Some("r1"));
            assert_eq!(machine(&q, "x2"), None, "one pull, one job");
            let r = current(&q, "x1");
            admitted(&q, "r1", &r, 64, 101);
            q.tick(101);
            assert_eq!(machine(&q, "x2").as_deref(), Some("r1"), "it pulled again");
        })
    })
    .unwrap();
}

// [D] pure: the hub keeps no permanent decision from a state: a runner that holds for a pressure, or says little free,
// gets no job meanwhile, and the next state that fills with room gets it, with nothing else needed
#[test]
fn the_hub_takes_no_permanent_decision_from_a_state_frame() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            // a job runs there; a state that says less than nothing is free and holds ends, requeues, evicts and moves
            // nothing
            q.submit_on_owner(job("x0", Priority::P3, 64), 100);
            q.tick(100);
            let r = current(&q, "x0");
            admitted(&q, "r1", &r, 64, 100);
            started(&q, "r1", &r, 100);
            let before = q.row_on_owner("x0").unwrap();
            say_state(&q, "r1", 101, false, None, |s| {
                s.over = true;
                s.free_mib = -512;
            });
            q.tick(101);
            let after = q.row_on_owner("x0").unwrap();
            assert_eq!(after.machine, before.machine, "{after:?}");
            assert_eq!(after.attempt, before.attempt, "{after:?}");
            say_state(&q, "r1", 101, false, None, |s| s.free_mib = 8000);
            say_state(&q, "r1", 101, false, None, |s| s.over = true);
            q.submit_on_owner(job("x1", Priority::P3, 500), 101);
            assert_eq!(placed(&q, 101), None, "its controller holds");
            say_state(&q, "r1", 102, false, None, |s| {
                s.over = false;
                s.free_mib = 100;
            });
            assert_eq!(
                placed(&q, 102),
                None,
                "100 MiB free is less than the job needs"
            );
            say_state(&q, "r1", 103, false, None, |s| s.free_mib = 8000);
            assert_eq!(
                placed(&q, 103).as_deref(),
                Some("r1"),
                "{:?}",
                q.row_on_owner("x1").unwrap().waiting
            );
        })
    })
    .unwrap();
}

// [D] pure (the fleet's disk drill, 2026-12-25: a job that waited for the disk in the hub was not offered, so nothing on the
// idle runner read the disk again) `job-waiting` names the free disk at which the first job that the runner's disk holds
// starts: the smallest need over its floor, half of the floor for a job over a result; none when the disk covers them all
#[test]
fn job_waiting_names_the_disk_that_a_held_job_needs() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let (mut lines, _answer) = add_heard(&q, "r1");
            hello(&q, "r1", true, 100);
            set_disk("r1", 9 * 1024, 20 * 1024);
            read_room(&q, "r1", 8001, false, 100);
            ready(&q, "r1", 8001, &[], &[], 100);
            let mut build = job("x1", Priority::P3, 64);
            build.spec.disk_gib = 30;
            q.submit_on_owner(build, 101);
            q.tick(101);
            let f = heard(&q, "r1", &mut lines, 1).await;
            let last = of(&f, "job-waiting").pop().unwrap();
            assert_eq!(last["disk_mib"], 50 * 1024, "{f:?}");
            q.submit_on_owner(job("x2", Priority::P3, 64), 102);
            q.tick(102);
            let f = heard(&q, "r1", &mut lines, 2).await;
            let last = of(&f, "job-waiting").pop().unwrap();
            assert_eq!(last["disk_mib"], 20 * 1024, "the floor alone: {f:?}");
            set_disk("r1", 100 * 1024, 20 * 1024);
            ready(&q, "r1", 8001, &[], &[], 103);
            q.tick(103);
            let f = heard(&q, "r1", &mut lines, 3).await;
            let last = of(&f, "job-waiting").pop().unwrap();
            assert_eq!(last["disk_mib"], Value::Null, "{f:?}");
        })
    })
    .unwrap();
}

// [D] pure: `job-waiting` goes to a runner on change only: none waits at its first look, one waits that it could take, and
// none again when the job is placed; a tick that changes nothing sends nothing
#[test]
fn job_waiting_is_sent_on_change() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let (mut lines, _answer) = add_heard(&q, "r1");
            hello(&q, "r1", true, 100);
            q.tick(100);
            let f = heard(&q, "r1", &mut lines, 1).await;
            assert_eq!(of(&f, "job-waiting").len(), 1, "{f:?}");
            assert_eq!(of(&f, "job-waiting")[0]["yes"], false);
            q.submit_on_owner(job("x1", Priority::P3, 9000), 101);
            q.tick(101);
            q.tick(102);
            let f = heard(&q, "r1", &mut lines, 2).await;
            assert_eq!(of(&f, "job-waiting").len(), 1, "{f:?}");
            assert_eq!(of(&f, "job-waiting")[0]["yes"], true);
            say_state(&q, "r1", 103, false, None, |s| s.free_mib = 20_000);
            q.tick(103);
            assert_eq!(machine(&q, "x1").as_deref(), Some("r1"));
            let f = heard(&q, "r1", &mut lines, 3).await;
            assert_eq!(of(&f, "job").len(), 1, "{f:?}");
            assert_eq!(of(&f, "job-waiting").len(), 1, "{f:?}");
            assert_eq!(of(&f, "job-waiting")[0]["yes"], false);
        })
    })
    .unwrap();
}

// [D] pure (the priority-room design, 3): `job-waiting` names the best job that waits for the runner by priority, with
// its `mem_p95`; a better head that comes later is told again (a change), and no head when none waits
#[test]
fn job_waiting_carries_the_head_priority_and_need() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let (mut lines, _answer) = add_heard(&q, "r1");
            hello(&q, "r1", true, 100);
            q.tick(100);
            heard(&q, "r1", &mut lines, 1).await;
            q.submit_on_owner(job("bulk", Priority::P4, 9000), 101);
            q.tick(101);
            let f = heard(&q, "r1", &mut lines, 2).await;
            let w = of(&f, "job-waiting");
            assert_eq!(w.len(), 1, "{f:?}");
            assert_eq!(w[0]["yes"], true);
            assert_eq!(w[0]["head"]["prio"], serde_json::json!(Priority::P4));
            assert_eq!(w[0]["head"]["need_mib"], 9000, "{f:?}");
            // an urgent job comes: it is the head now, and the runner hears it
            q.submit_on_owner(job("urgent", Priority::P1, 12_000), 102);
            q.tick(102);
            let f = heard(&q, "r1", &mut lines, 3).await;
            let w = of(&f, "job-waiting");
            assert_eq!(w.len(), 1, "{f:?}");
            assert_eq!(w[0]["head"]["prio"], serde_json::json!(Priority::P1));
            assert_eq!(w[0]["head"]["need_mib"], 12_000, "{f:?}");
        })
    })
    .unwrap();
}

// [D] pure (a job that runs counts with the highest priority of the jobs that wait for it): when a gate's job needs a job
// that runs already, the runner hears the new priority once, and the job's own one again when the waiting job counts less
#[test]
fn a_running_job_hears_the_priority_of_the_job_that_waits_for_it() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let (mut lines, _answer) = add_heard(&q, "r1");
            hello_free(&q, "r1", true, 20_000, 100);
            q.submit_on_owner(job("build", Priority::P3, 64), 100);
            q.tick(100);
            let r = current(&q, "build");
            admitted(&q, "r1", &r, 64, 101);
            started(&q, "r1", &r, 101);
            q.tick(102);
            let f = heard(&q, "r1", &mut lines, 1).await;
            assert!(
                of(&f, "priority").is_empty(),
                "the offer said its priority: {f:?}"
            );
            let mut gate = job("gate", Priority::P2, 64);
            gate.spec.needs = vec![forseti::JobId("build".into())];
            q.submit_on_owner(gate, 103);
            q.tick(103);
            q.tick(104);
            let f = heard(&q, "r1", &mut lines, 2).await;
            let told = of(&f, "priority");
            assert_eq!(told.len(), 1, "{f:?}");
            assert_eq!(told[0]["r"]["job"], "build");
            assert_eq!(told[0]["priority"], serde_json::json!(Priority::P2));
            assert!(q.hand(|_, q, st| q.set_own_in(st, "gate", Priority::P4)));
            q.tick(105);
            let f = heard(&q, "r1", &mut lines, 3).await;
            let told = of(&f, "priority");
            assert_eq!(told.len(), 1, "{f:?}");
            assert_eq!(told[0]["priority"], serde_json::json!(Priority::P3));
        })
    })
    .unwrap();
}

// [D] pure: the head that no pull serves drains on ONE runner after `head-wait` (6 s): the one that finishes it first (a
// tie: the first name); only that runner hears `no-job` with the head, and when the head is placed it hears it end
#[test]
fn the_head_drains_on_one_runner_only() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let (mut one, _a1) = add_heard(&q, "r1");
            let (mut two, _a2) = add_heard(&q, "r2");
            hello_free(&q, "r1", true, 1000, 100);
            hello_free(&q, "r2", true, 1000, 100);
            q.submit_on_owner(job("x1", Priority::P1, 3500), 100);
            q.tick(100);
            q.tick(105);
            let f = heard(&q, "r1", &mut one, 1).await;
            assert!(of(&f, "no-job").is_empty(), "head-wait is 6 s: {f:?}");
            q.tick(106);
            let f1 = heard(&q, "r1", &mut one, 2).await;
            let f2 = heard(&q, "r2", &mut two, 2).await;
            let told = of(&f1, "no-job");
            assert_eq!(told.len(), 1, "{f1:?}");
            assert_eq!(told[0]["head"]["job"], "x1");
            assert_eq!(told[0]["head"]["drain_here"], true);
            assert!(of(&f2, "no-job").is_empty(), "r2 keeps its pulls: {f2:?}");
            // the head is placed (r1 says it has room now): r1 hears that no head waits
            say_state(&q, "r1", 107, false, None, |s| s.free_mib = 20_000);
            q.tick(107);
            assert_eq!(machine(&q, "x1").as_deref(), Some("r1"));
            let f1 = heard(&q, "r1", &mut one, 3).await;
            let told = of(&f1, "no-job");
            assert_eq!(told.len(), 1, "{f1:?}");
            assert!(told[0]["head"].is_null(), "{told:?}");
        })
    })
    .unwrap();
}
