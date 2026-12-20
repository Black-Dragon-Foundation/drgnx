//! Properties of the runner's attempt records ([D] pure, proptest): random sequences of admissions, launches, the hub's
//! lists, the clock, cancels, ends, hand-backs, collects, link loss, runner restarts and hub restarts, with the hub's
//! frames in any order, and a model machine (reservation file, job slice, folder) that the runner clears by what each
//! record [owes](Attempt::owed). The code is `forseti::attempt`: the same `step`, `owed`, `held_mib` and `sweep` the
//! runner uses.

use forseti::attempt::{
    Attempt, BadStep, Cause, Event, Phase, Release, Seen, epoch, held_mib, sweep,
};
use proptest::prelude::*;

const CAP: i64 = 10_000;
const GRACE: u64 = 60;

#[derive(Clone, Debug)]
enum Op {
    Admit(u64),
    Launch(usize),
    Cancel(usize),
    End(usize, u8),
    Give(usize),
    Collect(usize),
    Tick(u64),
    LinkLost,
    RunnerRestart(u8, u8),
    HubRestart,
    Hello,
    Named(u8),
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        4 => (1u64..6_000).prop_map(Op::Admit),
        3 => (0usize..8).prop_map(Op::Launch),
        2 => (0usize..8).prop_map(Op::Cancel),
        2 => (0usize..8, 0u8..2).prop_map(|(i, w)| Op::End(i, w)),
        2 => (0usize..8).prop_map(Op::Give),
        2 => (0usize..8).prop_map(Op::Collect),
        3 => (1u64..40).prop_map(Op::Tick),
        1 => Just(Op::LinkLost),
        1 => (any::<u8>(), any::<u8>()).prop_map(|(a, b)| Op::RunnerRestart(a, b)),
        1 => Just(Op::HubRestart),
        1 => Just(Op::Hello),
        3 => any::<u8>().prop_map(Op::Named),
    ]
}

/// What exists on the machine for one attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Machine {
    reservation: bool,
    slice: bool,
    folder: bool,
}

/// How far an attempt has come: no phase goes back past its stage (`Held` and `Started` are one stage: a list moves it
/// between them).
fn stage(p: &Phase) -> u8 {
    match p {
        Phase::Admitted { .. } => 0,
        Phase::Started { .. } | Phase::Held { .. } => 1,
        Phase::Cancelling { .. } => 2,
        Phase::Collecting { .. } => 3,
        Phase::Kept { .. } => 4,
        Phase::Closed { .. } => 5,
    }
}

/// The runner (its attempts and its machine).
struct Sim {
    rs: Vec<Attempt>,
    machine: Vec<Machine>,
    last_epoch: u64,
    now: u64,
    next: u32,
}

impl Sim {
    fn new() -> Sim {
        Sim {
            rs: vec![],
            machine: vec![],
            last_epoch: epoch(1_000, 0),
            now: 1_000,
            next: 0,
        }
    }

    fn free(&self) -> i64 {
        CAP - i64::try_from(held_mib(&self.rs)).unwrap()
    }

    /// The runner removes what each record owes, as it does after each transition (the one place the machine changes).
    fn clear(&mut self) {
        for (r, m) in self.rs.iter().zip(self.machine.iter_mut()) {
            let owed = r.owed();
            if owed.reservation {
                m.reservation = false;
            }
            if owed.slice {
                m.slice = false;
            }
            if owed.folder {
                m.folder = false;
            }
        }
    }

    /// The machine holds exactly what the records say: a reservation file for an attempt that holds memory, a slice for
    /// one whose unit may run, and nothing at all for a closed one.
    fn machine_matches(&self) -> Result<(), String> {
        for (r, m) in self.rs.iter().zip(&self.machine) {
            if m.reservation != r.counts() {
                return Err(format!(
                    "{}: reservation file {m:?} in {:?}",
                    r.job, r.phase
                ));
            }
            if r.counts() && !m.slice {
                return Err(format!("{}: no slice for a live unit {:?}", r.job, r.phase));
            }
            if r.over() && (m.reservation || m.slice || m.folder) {
                return Err(format!("{}: closed, and the machine holds {m:?}", r.job));
            }
        }
        Ok(())
    }

    fn pick(&self, i: usize, f: impl Fn(&Attempt) -> bool) -> Option<usize> {
        let ix: Vec<usize> = (0..self.rs.len()).filter(|k| f(&self.rs[*k])).collect();
        (!ix.is_empty()).then(|| ix[i % ix.len()])
    }

    /// One step of attempt K by the one writer, checking that no phase goes back.
    fn step(&mut self, k: usize, e: Event) -> Result<(), String> {
        let before = self.rs[k].phase;
        self.rs[k].step(e).map_err(|b: BadStep| b.to_string())?;
        let after = self.rs[k].phase;
        if stage(&after) < stage(&before) {
            return Err(format!("{before:?} went back to {after:?} on {e:?}"));
        }
        if matches!(before, Phase::Cancelling { .. })
            && matches!(after, Phase::Started { .. } | Phase::Held { .. })
        {
            return Err("a cancelling attempt went back to running".into());
        }
        Ok(())
    }

    fn apply(&mut self, op: &Op) -> Result<(), String> {
        self.now += 1;
        match op {
            Op::Admit(need) => {
                // the runner admits only what fits what it holds: the one admitter
                if i64::try_from(*need).unwrap() <= self.free() {
                    self.next += 1;
                    let job = format!("j{}", self.next);
                    self.rs
                        .push(Attempt::admitted(&job, 1, *need, *need, self.now));
                    self.machine.push(Machine {
                        reservation: true,
                        slice: true,
                        folder: true,
                    });
                }
                if self.free() < 0 {
                    return Err(format!("held {} of {CAP}", held_mib(&self.rs)));
                }
            }
            Op::Launch(i) => {
                if let Some(k) = self.pick(*i, |r| matches!(r.phase, Phase::Admitted { .. })) {
                    self.step(k, Event::Launch { at: self.now })?;
                }
            }
            Op::Cancel(i) => {
                if let Some(k) = self.pick(*i, |r| !r.ended()) {
                    self.step(k, Event::Cancel { at: self.now })?;
                }
            }
            Op::End(i, w) => {
                // the job has its result (or died): a running or cancelling attempt, or one that never launched
                if let Some(k) = self.pick(*i, |r| !r.ended()) {
                    let cause = [Cause::Finished, Cause::Failed][usize::from(*w) % 2];
                    self.step(
                        k,
                        Event::Ended {
                            at: self.now,
                            cause,
                        },
                    )?;
                }
            }
            Op::Give(i) => {
                if let Some(k) = self.pick(*i, |r| matches!(r.phase, Phase::Collecting { .. })) {
                    self.step(k, Event::Given)?;
                }
            }
            Op::Collect(i) => {
                if let Some(k) = self.pick(*i, |r| matches!(r.phase, Phase::Kept { .. })) {
                    self.step(k, Event::Collect)?;
                }
            }
            Op::Tick(dt) => {
                self.now += dt;
                for k in 0..self.rs.len() {
                    let before = self.rs[k].phase;
                    self.step(k, Event::Tick { now: self.now })?;
                    // only the clock past a deadline cancels a held attempt, and as reaped
                    if let (Phase::Held { until, .. }, Phase::Cancelling { cause, .. }) =
                        (before, self.rs[k].phase)
                    {
                        if self.now < until || cause != Cause::Reaped {
                            return Err(format!("{before:?} cancelled by a tick at {}", self.now));
                        }
                    } else if stage(&before) != stage(&self.rs[k].phase) {
                        return Err(format!("a tick moved {before:?} to {:?}", self.rs[k].phase));
                    }
                }
            }
            // attempts live on in their units across a lost link, a hub restart and a hello: no record changes, and the
            // machine must still match the records after them
            Op::LinkLost | Op::HubRestart | Op::Hello => {}
            Op::RunnerRestart(alive_mask, result_mask) => {
                // what the machine says: a unit is up for an attempt that counts (a mask picks the ones that died with
                // the restart), a result is there for the ones that ended
                let (a, rm) = (*alive_mask, *result_mask);
                let seen = |r: &Attempt| {
                    let k = r.job.trim_start_matches('j').parse::<u8>().unwrap_or(0);
                    Seen {
                        unit_alive: r.counts()
                            && !matches!(r.phase, Phase::Admitted { .. })
                            && (a >> (k % 8)) & 1 == 1,
                        result: (rm >> (k % 8)) & 1 == 1,
                    }
                };
                let bad = sweep(&mut self.rs, self.now, &seen);
                if !bad.is_empty() {
                    return Err(format!("the settle took a bad step: {bad:?}"));
                }
                let once = self.rs.clone();
                if !sweep(&mut self.rs, self.now, &seen).is_empty() || self.rs != once {
                    return Err("the settle is not the same twice".into());
                }
                // a swept attempt kept nothing in memory: the machine of an attempt that does not count is cleared
                self.clear();
                // the new life has a later epoch, even when the clock went back
                let e = epoch(self.now.saturating_sub(500), self.last_epoch);
                if e <= self.last_epoch {
                    return Err("the epoch did not grow".into());
                }
                self.last_epoch = e;
            }
            Op::Named(mask) => {
                // the hub's list: the attempts it names are the ones its mask keeps; an unnamed launched one is held
                // for its grace, never ended by the list
                for k in 0..self.rs.len() {
                    let named = (mask >> (k % 8)) & 1 == 1;
                    let before = self.rs[k].phase;
                    self.step(
                        k,
                        Event::Named {
                            named,
                            now: self.now,
                            grace_s: GRACE,
                        },
                    )?;
                    let after = self.rs[k].phase;
                    // a result kept for a hub that does not name it is dropped (its `finished` got no `done`); a list
                    // that names it leaves it kept
                    if matches!(before, Phase::Kept { .. }) {
                        let want = if named {
                            before
                        } else {
                            Phase::Closed {
                                why: Release::HubDropped,
                            }
                        };
                        if after != want {
                            return Err(format!(
                                "a list (named {named}) moved {before:?} to {after:?}"
                            ));
                        }
                    } else if stage(&before) != stage(&after) {
                        return Err(format!("a list moved {before:?} to {after:?}"));
                    }
                    if matches!(before, Phase::Admitted { .. }) && before != after {
                        return Err("a list touched an admitted attempt".into());
                    }
                }
            }
        }
        self.clear();
        self.machine_matches()?;
        Ok(())
    }

    /// Stops every attempt that is left, from whatever phase it is in, and gives its result back and collects it: the
    /// chain of events that every phase has to its close.
    fn drain(&mut self) -> Result<(), String> {
        for k in 0..self.rs.len() {
            for _ in 0..8 {
                let e = match self.rs[k].phase {
                    Phase::Admitted { .. } | Phase::Started { .. } | Phase::Held { .. } => {
                        Event::Cancel { at: self.now }
                    }
                    Phase::Cancelling { .. } => Event::Ended {
                        at: self.now,
                        cause: Cause::Failed,
                    },
                    Phase::Collecting { .. } => Event::Given,
                    Phase::Kept { .. } => Event::Collect,
                    Phase::Closed { .. } => break,
                };
                self.step(k, e)?;
            }
        }
        self.clear();
        self.machine_matches()
    }
}

// Whatever the sequence, the runner holds no more than it has, no phase goes back, the clock past a deadline is the only
// thing that cancels a held attempt, a list or a lost link never ends one, a settle run twice is the settle once, a runner
// that restarted has a later epoch, the machine holds exactly what the records say, and every attempt reaches its close
// from whatever phase it is in, with nothing of it left on the machine.
proptest! {
    #[test]
    fn the_attempts_stay_in_the_budget_and_reach_their_close(ops in proptest::collection::vec(op(), 1..80)) {
        let mut sim = Sim::new();
        for o in &ops {
            let done = sim.apply(o);
            prop_assert!(done.is_ok(), "{:?}: {:?}", o, done);
        }
        let drained = sim.drain();
        prop_assert!(drained.is_ok(), "{:?}", drained);
        prop_assert!(sim.rs.iter().all(Attempt::over));
        prop_assert_eq!(held_mib(&sim.rs), 0);
        prop_assert!(
            sim.machine.iter().all(|m| !m.reservation && !m.slice && !m.folder),
            "something of a closed attempt is left"
        );
    }
}

// A closed record takes no step but the clock's and the list's observations: nothing is written for a closed attempt.
#[test]
fn a_closed_attempt_takes_no_step() {
    let mut r = Attempt::admitted("j", 1, 10, 10, 1);
    r.step(Event::Close(Release::Swept)).unwrap();
    assert!(r.over());
    for e in [
        Event::Launch { at: 2 },
        Event::Ended {
            at: 2,
            cause: Cause::Failed,
        },
        Event::Given,
        Event::Collect,
        Event::Close(Release::HubDropped),
    ] {
        assert!(r.step(e).is_err(), "{e:?}");
    }
}
