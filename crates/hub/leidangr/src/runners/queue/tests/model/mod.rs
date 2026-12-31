//! The runner model (prevention D, `docs/develop/testing.md`, "The runner model"): one test that drives the real queue
//! owner and real `serve`s on the fake platform through a model network and one virtual clock, in an order the driver
//! decides. The doors it uses (`doors.rs`): a wired session (`Session::wired`), `serve` by hand with deferred calls
//! (`sleipnir::serve::Hand`), the control plane's work meter (`saman::plane::spend`) and the wall-clock jump
//! (`stund::Manual::jump_wall`). The world (`world.rs`), the ops (`ops.rs`) and the invariants (`inv.rs`: I1 reasons, I2
//! runners at the end, I3 stops, I4 a second restart of a `serve` or of the hub changes nothing, I5 the strict control
//! plane, I6 no job left frozen, I7 no detached job that nothing will end, I8 no two attempts of a job that live on one
//! runner); each case is a fresh world, random ops, then the calm suffix.
//! test-pattern: [D] model: real queue owner and real `serve`s on the fake platform, the network, the calls and the clock
//! driven by the test (no sleeps, no threads of its own); `proptest` over the op lists.

mod doors;
mod inv;
mod ops;
mod world;

use ops::{Op, control_op, op, restart_op};
use proptest::prelude::*;
use world::World;

/// The calm suffix's bound, seconds: the largest protocol bound the D2 ops reach (the link's lost bound) plus a grace.
const CALM_S: u64 = 45 + 60;

/// The time of day at which each case starts: any fixed one.
const WALL: std::time::Duration = std::time::Duration::from_secs(1_800_000_000);

/// One case: a fresh world, OPS with I1, I7 and I8 after each, the calm suffix, then every invariant. Returns the trace.
fn run(ops: &[Op]) -> Vec<String> {
    saman::entry(|b| {
        // the time of day is the model's too: `serve` reads the disk at each whole minute of it, and with the real one a
        // minute that ended between two runs of the same ops gave one of them an event more
        let clock = stund::Manual::with_wall(std::time::UNIX_EPOCH + WALL);
        let _on = clock.on_this_thread();
        // I5: a blocking call on `serve`'s loop (or the queue owner) fails with its name
        saman::plane::strict(true);
        let mut w = World::new(b, clock.clone());
        for o in ops {
            o.apply(b, &mut w);
            inv::reasons(&w);
            inv::detached_are_held(&w);
            inv::one_attempt_there(b, &w);
        }
        w.trace.push("calm".into());
        w.calm(b, CALM_S);
        inv::reasons(&w);
        inv::detached_are_held(&w);
        inv::one_attempt_there(b, &w);
        inv::stopped(&w);
        inv::runners_end(&w);
        inv::none_frozen(&w);
        w.trace
    })
    .unwrap()
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 8, ..ProptestConfig::default() })]

    // [D] model (prevention D, batch D2): over random submits, stops, deliveries, cuts, dials, calls and clock moves, every
    // job that waits has a reason after every step, a stop is accepted from every live phase, and after the calm suffix
    // every stopped job has ended with no unit of it up
    #[test]
    fn model_jobs_and_links(ops in prop::collection::vec(op(), 1..40)) {
        run(&ops);
    }

    // [D] model (prevention D, batch D3): the same world weighted toward restarts of a `serve` and of the hub: a second
    // restart at once changes no job's phase and no attempt record (I4), and every runner ends the calm suffix in rotation
    // or with a reason (I2)
    #[test]
    fn model_restarts(ops in prop::collection::vec(restart_op(), 1..40)) {
        run(&ops);
    }

    // [D] model (prevention D, batch D3): the same world weighted toward pauses, resumes, refused freezes and thaws and the
    // ends of running attempts: after the calm suffix, where the user resumed every job, no job's processes stand still (I6)
    #[test]
    fn model_control(ops in prop::collection::vec(control_op(), 1..40)) {
        run(&ops);
    }
}

// [D] model (prevention D, batch D3): the model runs jobs: a job submitted to a calm world is launched on one runner, its
// unit ends and the job ends with a pass, so the invariants above are read over running jobs and not over a queue that
// offers nothing
#[test]
fn model_runs_a_job_to_its_end() {
    let trace = run(&[Op::Submit { mem: 512 }]);
    // the runners' health canaries run too, so only what follows the end of the job's own unit is the job's
    let ended = trace.iter().position(|l| l.contains("unit x0.1 passes"));
    assert!(
        ended.is_some_and(|i| trace[i..].iter().any(|l| l.ends_with("-> finished"))),
        "job x0 did not run to its end:\n{}",
        trace.join("\n")
    );
}

// [D] model: a runner is away for longer than its grace while it runs a job, and it is the only machine: when it comes back,
// its own records never hold two attempts of the job that live, and the job runs again there after the first one ended
#[test]
fn case_a_runner_that_was_away_ends_the_old_attempt_before_it_gets_the_next() {
    // each machine first runs its health canary, and one that was away for long runs another: x0 starts after it. Units are
    // in launch order: the second canary comes after the x0 that still runs, and is the only one when that x0 was stopped
    let canary_ends = |nth| Op::UnitEnds {
        r: 0,
        nth,
        pass: true,
    };
    let trace = run(&[
        Op::Cut(1),
        Op::Submit { mem: 512 },
        Op::Settle,
        canary_ends(0),
        Op::Settle,
        Op::Advance(10),
        Op::Settle,
        Op::Away(0),
        Op::Settle,
        canary_ends(1),
        Op::Settle,
        Op::Advance(10),
        Op::Settle,
    ]);
    for want in ["r1 <- cancel", "unit x0.2 passes"] {
        assert!(
            trace.iter().any(|l| l.contains(want)),
            "{want} is not in the trace:\n{}",
            trace.join("\n")
        );
    }
}

// [D] model (prevention D, the determinism check): one op list run twice gives the same trace, frame by frame, so a
// shrunk case replays as it failed
#[test]
fn model_determinism() {
    let ops = vec![
        Op::Submit { mem: 512 },
        Op::Deliver {
            r: 0,
            to_runner: true,
            n: 3,
        },
        Op::Deliver {
            r: 0,
            to_runner: false,
            n: 3,
        },
        Op::Submit { mem: 1024 },
        Op::RunCall { r: 0, nth: 0 },
        Op::Cut(1),
        Op::Advance(12),
        Op::Stop(0),
        Op::Dial(1),
    ];
    let (one, two) = (run(&ops), run(&ops));
    let first = one.iter().zip(&two).position(|(a, b)| a != b);
    assert!(
        first.is_none() && one.len() == two.len(),
        "the traces differ at step {first:?}:\n{one:#?}\n{two:#?}"
    );
}
