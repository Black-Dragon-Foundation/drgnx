//! test-pattern: pure (D): links fed by hand; the runners' frames are the test's. Job-sizing design §5.5, "Other programs'
//! load": a runner's `froze` is a fact the job store records as the phase `Frozen` (its one writer), the thaw is the
//! store's decision on the runner's `ready`, and a job frozen on a runner that has no room goes to one that has.

use super::disk_pins::frames_heard;
use super::*;
use crate::runners::job::phase::FrozenWhy;

/// What a runner's load says when its last `ready` named no person at the machine (the tests' `ready` frames do not).
fn loaded(ours_mib: u64, others_mib: u64, frozen: Vec<String>) -> RunnerLoad {
    RunnerLoad {
        ours_mib,
        others_mib,
        frozen,
        mode: forseti::ceiling::Mode::Away,
    }
}

/// Runner RUNNER's `ready` with AVAIL MiB available: our jobs use 3000 MiB there, the rest of the machine 20000.
fn ready_avail(q: &Queue, runner: &str, free_mib: i64, avail: u64, now: u64) {
    // as a runner's read: the room first, then the `ready` that carries the same facts
    settle_room(q, runner, free_mib, now);
    ready_alone(q, runner, avail, now);
}

/// [`ready_avail`]'s `ready` alone: no room goes with it.
fn ready_alone(q: &Queue, runner: &str, avail: u64, now: u64) {
    let name = runner.to_string();
    let running = q.core(move |st| st.attempts.held(&name));
    let f = Frame::Ready {
        mem_available_mib: avail,
        free_cpu: 8.0,
        psi: Default::default(),
        running,
        slots: vec![],
        images: vec![],
        on_battery: false,
        sampled_ms: 0,
        ours_mib: 3000,
        others_mib: 20_000,
        mode: forseti::ceiling::Mode::Away,
    };
    frame(q, runner, f, now);
}

/// Runner `r1` froze attempt R for the load, its time box having 3000 s left.
fn froze(q: &Queue, r: &JobRef, now: u64) {
    let f = Frame::Froze {
        r: r.clone(),
        available_mib: 1500,
        floor_mib: 2048,
        ours_mib: 3000,
        others_mib: 20_000,
        box_left_s: 3000,
        by: None,
    };
    frame(q, "r1", f, now);
}

/// Job `x1` placed on runner `r1`, admitted with 3000 MiB and started there; the local slot is busy, so `r1` takes it.
fn x1_on_r1(q: &Arc<Queue>) -> JobRef {
    add(q, "r1", 600);
    hello(q, "r1", true, 100);
    ready(q, "r1", 8000, &[], &[], 100);
    started_x1(q)
}

/// The job and its start, on a queue whose `r1` is there already.
fn started_x1(q: &Arc<Queue>) -> JobRef {
    q.submit_on_owner(job("x1", Priority::P3, 64), 100);
    q.tick(100);
    assert_eq!(q.row_on_owner("x1").unwrap().machine.as_deref(), Some("r1"));
    let r = current(q, "x1");
    admitted(q, "r1", &r, 3000, 101);
    started(q, "r1", &r, 101);
    r
}

fn phase(q: &Queue, id: &str) -> Phase {
    q.job_on_owner(id).unwrap().phase
}

// [D] pure: the load a runner's `ready` carries is the queue's, for the runner list; what is frozen there is the store's
#[test]
fn a_ready_carries_the_load_to_the_queue() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let _r = x1_on_r1(&q);
            assert_eq!(q.load("r1").await.unwrap(), Some(loaded(0, 0, vec![])));
            ready_avail(&q, "r1", 100, 7000, 105);
            assert_eq!(
                q.load("r1").await.unwrap(),
                Some(loaded(3000, 20_000, vec![]))
            );
        })
    })
    .unwrap();
}

// [D] pure: a runner's `froze` for a running attempt is a fact: the job's phase is `Frozen` with the reason and the
// deadline (the hub's clock plus the box the runner has left), and the runner list shows it frozen
#[test]
fn a_froze_frame_makes_the_job_frozen_in_the_store() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let r = x1_on_r1(&q);
            ready_avail(&q, "r1", 100, 1500, 104);
            froze(&q, &r, 105);
            assert_eq!(
                phase(&q, "x1"),
                Phase::Frozen {
                    site: Site::Runner("r1".into()),
                    attempt: 1,
                    since: 105,
                    deadline: 3105,
                    why: FrozenWhy::ExternalLoad {
                        available_mib: 1500,
                        floor_mib: 2048,
                        ours_mib: 3000,
                        others_mib: 20_000
                    }
                }
            );
            assert_eq!(
                q.load("r1").await.unwrap(),
                Some(loaded(3000, 20_000, vec!["x1".to_string()]))
            );
        })
    })
    .unwrap();
}

// [D] pure: a `froze` for an attempt the hub does not hold as running (another attempt number, a job it does not know)
// changes nothing
#[test]
fn a_froze_frame_for_another_attempt_changes_nothing() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let mut r = x1_on_r1(&q);
            let was = phase(&q, "x1");
            r.attempt = 9;
            froze(&q, &r, 105);
            assert_eq!(phase(&q, "x1"), was);
            let mut other = r.clone();
            other.job = "nobody".into();
            froze(&q, &other, 106);
            assert_eq!(phase(&q, "x1"), was);
        })
    })
    .unwrap();
}

// [D] pure: a job frozen on r1 goes to r2 when r2 reports room: the job's attempt on r1 ends as moved (no strike) and the
// job is placed on r2
#[test]
fn a_frozen_job_moves_when_another_runner_reports_room() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let r = x1_on_r1(&q);
            froze(&q, &r, 105);
            // r2 joins with room, and says so in its `ready`
            add(&q, "r2", 600);
            hello(&q, "r2", true, 110);
            ready(&q, "r2", 8000, &[], &[], 110);
            q.tick(111);
            let row = q.row_on_owner("x1").unwrap();
            assert_eq!(row.machine.as_deref(), Some("r2"), "{row:?}");
            assert_eq!(
                q.core(|st| st.attempts.held("r1")),
                vec![],
                "r1 holds nothing of it any more"
            );
            assert!(
                !matches!(phase(&q, "x1"), Phase::Frozen { .. }),
                "{:?}",
                phase(&q, "x1")
            );
        })
    })
    .unwrap();
}

// [D] pure: a job frozen on r1 stays while no other runner has room for its reservation
#[test]
fn a_frozen_job_stays_while_no_runner_has_room() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let r = x1_on_r1(&q);
            froze(&q, &r, 105);
            add(&q, "r2", 600);
            hello(&q, "r2", true, 110);
            // r2's room (1000 MiB) is under the job's reservation (3000)
            ready(&q, "r2", 1000, &[], &[], 110);
            q.tick(111);
            assert_eq!(q.row_on_owner("x1").unwrap().machine.as_deref(), Some("r1"));
            assert!(matches!(phase(&q, "x1"), Phase::Frozen { .. }));
        })
    })
    .unwrap();
}

// [D] pure: the thaw is the store's decision and has one wake source: the runner's `ready` once the settle has passed and
// the memory is calm. Before the settle, or while the memory is short, the job stays frozen; then it is running again and
// the runner is told with a `thaw` frame (the runner never thaws a job it froze for the load by itself)
#[test]
fn a_frozen_job_thaws_on_a_calm_ready_after_the_settle_and_the_runner_is_told() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let (mut heard, _answer) = add_heard(&q, "r1");
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            q.core(|st| st.runners.get_mut("r1").unwrap().next_check = 0);
            let r = started_x1(&q);
            froze(&q, &r, 105);
            let settle = forseti::SizingSettings::default().danger_settle_s;
            ready_avail(&q, "r1", 100, 20_000, 106);
            assert!(
                matches!(phase(&q, "x1"), Phase::Frozen { .. }),
                "before the settle it stays"
            );
            ready_avail(&q, "r1", 100, 1500, 105 + settle);
            assert!(
                matches!(phase(&q, "x1"), Phase::Frozen { .. }),
                "while the memory is short it stays"
            );
            ready_avail(&q, "r1", 100, 20_000, 106 + settle);
            q.settle(b);
            assert_eq!(
                phase(&q, "x1"),
                Phase::Running {
                    site: Site::Runner("r1".into()),
                    attempt: 1
                }
            );
            let told = frames_heard(&q, "r1", &mut heard, 7, "thaw").await;
            assert_eq!(told.len(), 1, "one thaw frame: {told:?}");
        })
    })
    .unwrap();
}

// [D] pure (the wiring whose loss leaves a frozen job waiting for ever): the thaw is also decided when a newer room comes.
// The last `ready` read the memory calm before the settle had passed; no `ready` comes after it, only the runner's room
// when the settle is over: the job is running again then
#[test]
fn a_newer_room_thaws_a_frozen_job_whose_settle_has_passed() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let r = x1_on_r1(&q);
            froze(&q, &r, 105);
            let settle = forseti::SizingSettings::default().danger_settle_s;
            ready_alone(&q, "r1", 20_000, 106);
            assert!(
                matches!(phase(&q, "x1"), Phase::Frozen { .. }),
                "before the settle it stays"
            );
            settle_room(&q, "r1", 4000, 106 + settle);
            q.settle(b);
            assert_eq!(
                phase(&q, "x1"),
                Phase::Running {
                    site: Site::Runner("r1".into()),
                    attempt: 1
                }
            );
        })
    })
    .unwrap();
}

// [D] pure (the same wiring): a job frozen on r1 goes to r2 when r2's room comes, though r2's `ready` came first and its
// room was not told yet
#[test]
fn a_newer_room_moves_a_frozen_job_to_the_runner_it_covers() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let r = x1_on_r1(&q);
            froze(&q, &r, 105);
            add(&q, "r2", 600);
            let f = Frame::HelloOk {
                version: PROTO_VERSION,
                bundle: String::new(),
                hub_id: "h".into(),
                runner_id: String::new(),
                boot_id: String::new(),
                linger: true,
                attempts: vec![],
                missing: vec![],
                ceiling_mib: 0,
            };
            frame(&q, "r2", f, 110);
            ready_alone(&q, "r2", 20_000, 110);
            q.tick(111);
            assert_eq!(
                q.row_on_owner("x1").unwrap().machine.as_deref(),
                Some("r1"),
                "r2 has told no room: the job stays"
            );
            settle_room(&q, "r2", 8000, 112);
            q.tick(113);
            let row = q.row_on_owner("x1").unwrap();
            assert_eq!(row.machine.as_deref(), Some("r2"), "{row:?}");
        })
    })
    .unwrap();
}

// [D] pure (audit finding 6): the runner a frozen job moves to is a preference for that one attempt, never the job's pin. The
// job's own placement stays as its starter gave it: when the runner it moved to is lost, the job goes where it may, the
// machine it left among them
#[test]
fn the_runner_a_frozen_job_moves_to_is_no_pin_and_its_loss_lets_the_job_go_back() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let r = x1_on_r1(&q);
            froze(&q, &r, 105);
            // r2's link ends its jobs with it (no linger): its loss requeues the attempt at once
            add(&q, "r2", 600);
            hello(&q, "r2", false, 110);
            ready(&q, "r2", 8000, &[], &[], 110);
            q.tick(111);
            let row = q.row_on_owner("x1").unwrap();
            assert_eq!(row.machine.as_deref(), Some("r2"), "{row:?}");
            let placed = q.job_on_owner("x1").unwrap().place;
            assert_eq!(placed.machine, Machine::Auto, "the move pinned the job");
            assert!(!placed.by_user, "the move is no choice of the user's");
            let r2 = current(&q, "x1");
            started(&q, "r2", &r2, 112);
            lost(&q, "r2", 120);
            q.tick(121);
            let row = q.row_on_owner("x1").unwrap();
            assert_eq!(
                row.machine.as_deref(),
                Some("r1"),
                "the job can run on the machine it left: {row:?}"
            );
        })
    })
    .unwrap();
}
