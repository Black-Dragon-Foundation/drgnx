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
    /// Runner R's `serve` restarts (its link goes with it), then once more at once: the second restart changes nothing
    /// (I4). Then its link is dialled.
    ServeRestart(usize),
    /// The hub restarts over its one store, then once more at once: the second restart changes nothing (I4). Then every
    /// link is dialled.
    HubRestart,
    /// The user pauses the Nth job submitted.
    Pause(usize),
    /// The user resumes the Nth job submitted.
    Resume(usize),
    /// Runner R's machine refuses each freeze (or each thaw) from now on, or takes them again.
    FreezeFails { r: usize, thaw: bool, on: bool },
    /// Runner R's Nth running attempt ends with a result: a pass or a red.
    UnitEnds { r: usize, nth: usize, pass: bool },
    /// Runner R's Nth running attempt dies with no result.
    UnitDies { r: usize, nth: usize },
    /// The user starts the Nth job submitted again on runner R, which can be the runner that has it now.
    Again { n: usize, r: usize },
    /// Runner R is away for longer than its grace: its link is cut, the time passes, its link is dialled. Its units run on.
    Away(usize),
    /// The network and the calls go on until nothing moves: no clock move and no end of a unit.
    Settle,
}

/// How long [`Op::Away`] takes, seconds: more than the grace of the world's runners (600 s).
const AWAY_S: u64 = 610;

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
        1 => (0usize..2).prop_map(Op::ServeRestart),
        1 => (0usize..2).prop_map(Op::Away),
        1 => Just(Op::Settle),
    ]
}

/// One op, weighted toward restarts (`model_restarts`).
pub fn restart_op() -> impl Strategy<Value = Op> {
    prop_oneof![
        2 => (256u64..4096).prop_map(|mem| Op::Submit { mem }),
        1 => (0usize..8).prop_map(Op::Stop),
        4 => (0usize..2, any::<bool>(), 1usize..4).prop_map(|(r, to_runner, n)| Op::Deliver { r, to_runner, n }),
        2 => (0usize..2, 0usize..3).prop_map(|(r, nth)| Op::RunCall { r, nth }),
        1 => (1u64..60).prop_map(Op::Advance),
        3 => (0usize..2).prop_map(Op::ServeRestart),
        2 => Just(Op::HubRestart),
        1 => (0usize..2).prop_map(Op::Cut),
        1 => (0usize..2).prop_map(Op::Away),
        1 => unit_op(),
    ]
}

/// The end of a running attempt.
fn unit_op() -> impl Strategy<Value = Op> {
    prop_oneof![
        3 => (0usize..2, 0usize..3, any::<bool>()).prop_map(|(r, nth, pass)| Op::UnitEnds { r, nth, pass }),
        1 => (0usize..2, 0usize..3).prop_map(|(r, nth)| Op::UnitDies { r, nth }),
    ]
}

/// One op, weighted toward the user's control of running jobs (`model_control`).
pub fn control_op() -> impl Strategy<Value = Op> {
    prop_oneof![
        2 => (256u64..4096).prop_map(|mem| Op::Submit { mem }),
        1 => (0usize..8).prop_map(Op::Stop),
        2 => (0usize..8).prop_map(Op::Pause),
        2 => (0usize..8).prop_map(Op::Resume),
        1 => (0usize..2, any::<bool>(), any::<bool>()).prop_map(|(r, thaw, on)| Op::FreezeFails { r, thaw, on }),
        6 => (0usize..2, any::<bool>(), 1usize..6).prop_map(|(r, to_runner, n)| Op::Deliver { r, to_runner, n }),
        4 => (0usize..2, 0usize..3).prop_map(|(r, nth)| Op::RunCall { r, nth }),
        1 => (1u64..60).prop_map(Op::Advance),
        2 => unit_op(),
        2 => (0usize..8, 0usize..2).prop_map(|(n, r)| Op::Again { n, r }),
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
            Op::Away(r) => {
                w.cut(b, r);
                w.rest();
                w.advance(b, AWAY_S);
                w.dial(b, r, false);
                w.rest();
            }
            Op::Settle => w.drain(b),
            Op::Dial(r) => {
                if w.runners[r].wire.is_none() {
                    w.dial(b, r, false);
                    w.rest();
                }
            }
            Op::RunCall { r, nth } => w.call(b, r, nth, true),
            Op::RefuseCall { r, nth } => w.call(b, r, nth, false),
            Op::Advance(secs) => w.advance(b, secs),
            Op::ServeRestart(r) => {
                let (once, twice) = w.serve_restart(b, r);
                super::inv::same_after_restart(w, "serve", &once, &twice);
            }
            Op::HubRestart => {
                let (once, twice) = w.hub_restart(b);
                super::inv::same_after_restart(w, "hub", &once, &twice);
            }
            Op::Pause(n) | Op::Resume(n) => {
                if w.jobs.is_empty() {
                    return;
                }
                let id = w.jobs[n % w.jobs.len()].0.clone();
                // a job that cannot be paused or resumed now refuses it with its reason, and stays as it is
                let said = if matches!(self, Op::Pause(_)) {
                    w.q.pause_on_owner(&id, "user", w.now())
                } else {
                    w.q.resume_on_owner(&id, w.now())
                };
                w.trace.push(format!("{id}: {}", said.is_ok()));
                w.rest();
            }
            Op::FreezeFails { r, thaw, on } => {
                let mut c = saman::lock(&w.runners[r].calls);
                if thaw {
                    c.unpause_fails = on;
                } else {
                    c.pause_fails = on;
                }
            }
            Op::UnitEnds { r, nth, pass } => {
                w.unit_ends(b, r, nth, Some(pass));
            }
            Op::UnitDies { r, nth } => {
                w.unit_ends(b, r, nth, None);
            }
            Op::Again { n, r } => {
                if w.jobs.is_empty() {
                    return;
                }
                let id = w.jobs[n % w.jobs.len()].0.clone();
                let to = super::super::Machine::Runner(w.runners[r].name.to_string());
                // a job that does not run on a runner now refuses it, and stays as it is
                let said = w.q.restart_on_on_owner(&id, to, "user", w.now());
                w.trace.push(format!("{id}: {}", said.is_ok()));
                w.rest();
            }
        }
    }
}
