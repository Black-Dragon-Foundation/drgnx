//! The runner model's ops (prevention D, batch D2): each is valid in every state, and one that does not apply does
//! nothing, so a shrink may delete any op. `Op`'s `Debug` is Rust: a shrunk list goes into `cases.rs` as it prints.

use super::world::World;
use proptest::prelude::*;

#[derive(Clone, Debug)]
pub enum Op {
    /// The user submits a job (P4, the given memory floor in MiB).
    Submit { mem: u64 },
    /// The user stops the Nth job submitted.
    Stop(usize),
    /// N frames of runner R's link move hub to runner (TO_RUNNER) or runner to hub.
    Deliver { r: usize, to_runner: bool, n: usize },
    /// Runner R's link is cut: its queues lost, its `serve` ends.
    Cut(usize),
    /// Runner R's `serve` starts again and its link is dialled (a live link: nothing).
    Dial(usize),
    /// Runner R's Nth waiting call runs.
    RunCall { r: usize, nth: usize },
    /// Runner R's Nth waiting call is refused as a full class refuses it.
    RefuseCall { r: usize, nth: usize },
    /// The clock moves SECS.
    Advance(u64),
}

/// One op, weighted toward the network and the calls (they make the orders a live system can take).
pub fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        2 => (256u64..4096).prop_map(|mem| Op::Submit { mem }),
        1 => (0usize..8).prop_map(Op::Stop),
        6 => (0usize..2, any::<bool>(), 1usize..4).prop_map(|(r, to_runner, n)| Op::Deliver { r, to_runner, n }),
        1 => (0usize..2).prop_map(Op::Cut),
        1 => (0usize..2).prop_map(Op::Dial),
        3 => (0usize..2, 0usize..3).prop_map(|(r, nth)| Op::RunCall { r, nth }),
        1 => (0usize..2, 0usize..3).prop_map(|(r, nth)| Op::RefuseCall { r, nth }),
        1 => (1u64..60).prop_map(Op::Advance),
    ]
}

impl Op {
    /// OP applied to W; a stop's answer is checked at once (I3: a stop is accepted from every live phase).
    pub fn apply(&self, b: &saman::Blocking, w: &mut World) {
        w.trace.push(format!("{self:?}"));
        match *self {
            Op::Submit { mem } => {
                let id = format!("x{}", w.jobs.len());
                w.q.submit_on_owner(super::super::job(&id, forseti::Priority::P4, mem), w.now());
                w.jobs.push((id, false));
                w.rest();
            }
            Op::Stop(n) => {
                if w.jobs.is_empty() {
                    return;
                }
                let k = n % w.jobs.len();
                let id = w.jobs[k].0.clone();
                let ended =
                    w.q.job_on_owner(&id)
                        .is_some_and(|j| j.phase.ended().is_some());
                let r = w.q.stop_on_owner(&id, "user", w.now());
                assert!(
                    ended || r.is_ok(),
                    "I3: the stop of live job {id} was refused: {r:?}\n{}",
                    w.trace.join("\n")
                );
                w.jobs[k].1 = true;
                w.rest();
            }
            Op::Deliver { r, to_runner, n } => w.deliver(b, r, to_runner, n),
            Op::Cut(r) => {
                w.cut(b, r);
                w.rest();
            }
            Op::Dial(r) => {
                if w.runners[r].wire.is_none() {
                    w.dial(b, r, false);
                    w.rest();
                }
            }
            Op::RunCall { r, nth } => w.call(b, r, nth, true),
            Op::RefuseCall { r, nth } => w.call(b, r, nth, false),
            Op::Advance(secs) => w.advance(b, secs),
        }
    }
}
