//! test-pattern: pure (D): what this machine's ladder decides is a value the test gives (the real one reads the machine);
//! the queue applies it as a tick does. Job-sizing design §5.5, "Other programs' load": a job of this machine within its
//! reservation is frozen by the job store (its one writer), the unit's freezer follows as an outcome, and the job goes on
//! when the ladder's reading is calm.

use super::*;
use crate::runners::job::phase::FrozenWhy;
use crate::runners::local::LocalLadder;

fn why() -> FrozenWhy {
    FrozenWhy::ExternalLoad {
        available_mib: 1500,
        floor_mib: 2048,
        ours_mib: 3000,
        others_mib: 20_000,
    }
}

/// Job `x1` placed on this machine and launched there (its process started at 100).
fn x1_running_here(q: &Queue) {
    q.submit_on_owner(job("x1", Priority::P3, 64), 100);
    let t = q.tick(100);
    assert!(t.starts.iter().any(|s| s == "x1"), "{:?}", t.starts);
    q.launched_on_owner(
        "x1",
        crate::runners::job::Proc {
            pid: 1,
            start_time: 1,
            unit: None,
            relay: None,
            keyed: false,
            entity: None,
            at: 100.0,
        },
    )
    .unwrap();
}

// [D] pure: the ladder's proposal to freeze a job of this machine is applied by the store's writer: the job is `Frozen`
// here with the reason, and the freezer of its unit is asked (an outcome the job layer carries out)
#[test]
fn a_freeze_the_local_ladder_proposes_makes_the_job_frozen_and_asks_the_freezer() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, false);
            x1_running_here(&q);
            let t = q.local_ladder_on_owner(
                LocalLadder {
                    freeze: vec![("x1".into(), why())],
                    ..LocalLadder::default()
                },
                200,
            );
            assert!(
                matches!(
                    phase_of(&q, "x1"),
                    Phase::Frozen {
                        site: Site::Local,
                        why: FrozenWhy::ExternalLoad {
                            floor_mib: 2048,
                            ..
                        },
                        ..
                    }
                ),
                "{:?}",
                phase_of(&q, "x1")
            );
            assert!(
                t.outcomes.contains(&Outcome::Freeze {
                    id: "x1".into(),
                    frozen: true
                }),
                "{:?}",
                t.outcomes
            );
        })
    })
    .unwrap();
}

// [D] pure: a job frozen here goes on when the ladder's reading is calm (the memory available is over the floor with
// headroom, the settle passed): the store's writer thaws it, and the freezer of its unit is asked to let it go
#[test]
fn a_calm_reading_of_the_local_ladder_thaws_the_job_frozen_here() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, false);
            x1_running_here(&q);
            q.local_ladder_on_owner(
                LocalLadder {
                    freeze: vec![("x1".into(), why())],
                    ..LocalLadder::default()
                },
                200,
            );
            let t = q.local_ladder_on_owner(
                LocalLadder {
                    reading: Some((20_000, 2048)),
                    ..LocalLadder::default()
                },
                5000,
            );
            assert!(
                matches!(
                    phase_of(&q, "x1"),
                    Phase::Running {
                        site: Site::Local,
                        ..
                    }
                ),
                "{:?}",
                phase_of(&q, "x1")
            );
            assert!(
                t.outcomes.contains(&Outcome::Freeze {
                    id: "x1".into(),
                    frozen: false
                }),
                "{:?}",
                t.outcomes
            );
        })
    })
    .unwrap();
}

fn phase_of(q: &Queue, id: &str) -> Phase {
    q.job_on_owner(id).unwrap().phase
}
