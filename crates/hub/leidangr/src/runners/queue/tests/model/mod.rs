//! The runner model (prevention D, `docs/develop/testing.md`, "The runner model"): one test that drives the real queue
//! owner and real `serve`s on the fake platform through a model network and one virtual clock, in an order the driver
//! decides. The doors it uses (`doors.rs`): a wired session (`Session::wired`), `serve` by hand with deferred calls
//! (`sleipnir::serve::Hand`), the control plane's work meter (`saman::plane::spend`) and the wall-clock jump
//! (`stund::Manual::jump_wall`). The world (`world.rs`), the ops (`ops.rs`) and the invariants (`inv.rs`); each case is
//! a fresh world, random ops, then the calm suffix.
//! test-pattern: [D] model: real queue owner and real `serve`s on the fake platform, the network, the calls and the clock
//! driven by the test (no sleeps, no threads of its own); `proptest` over the op lists.

mod doors;
mod inv;
mod ops;
mod world;

use ops::{Op, op};
use proptest::prelude::*;
use world::World;

/// The calm suffix's bound, seconds: the largest protocol bound the D2 ops reach (the link's lost bound) plus a grace.
const CALM_S: u64 = 45 + 60;

/// One case: a fresh world, OPS with I1 after each, the calm suffix, I1 and I3. Returns the trace.
fn run(ops: &[Op]) -> Vec<String> {
    saman::entry(|b| {
        let clock = stund::Manual::default();
        let _on = clock.on_this_thread();
        let mut w = World::new(b, clock.clone());
        for o in ops {
            o.apply(b, &mut w);
            inv::reasons(&w);
        }
        w.trace.push("calm".into());
        w.calm(b, CALM_S);
        inv::reasons(&w);
        inv::stopped(&w);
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
