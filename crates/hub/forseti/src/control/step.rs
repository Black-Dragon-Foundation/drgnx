//! One step of the controller (the allocator design, 5.3): the facts and an event in, the state and the actions out.
//! `step` is one pure function; the helpers below are its parts and read nothing but their arguments.

use std::collections::BTreeMap;

use crate::ceiling;
use crate::model::JobId;
use crate::sizing::SizingSettings;

use super::{
    Action, Cooldown, Ctl, Event, Facts, Knobs, Reason, Signal, StageTargets, State, StateFrame,
    Targets, WINDOW_MS, est_mib, free_for_jobs, freeze, mode_of, rank, tokens,
};
use crate::ceiling::Mode;

/// What the controller does for one event: the new state and the actions. A change of mode, role or settings acts on no
/// job; the other events start jobs by the start rule, and the window events (a fresh pressure reading) also move the
/// stages.
pub fn step(c: &Ctl, f: &Facts, e: &Event, t: &Targets, s: &SizingSettings) -> (Ctl, Vec<Action>) {
    let mode = mode_of(f);
    let cx = Cx {
        f,
        tg: t.of(f.role, mode),
        s,
        k: Knobs::of(s),
        mode,
    };
    let mut n = c.clone();
    let mut acts = Vec::new();
    let window = matches!(e, Event::Window | Event::ReRead);
    n.slowed.retain(|j| f.running.iter().any(|r| r.job == *j));
    n.cooldown
        .retain(|j, _| f.running.iter().any(|r| r.job == *j));
    if matches!(e, Event::ReRead) {
        n.reread_at_ms = None;
    }
    if matches!(e, Event::SettleDone) {
        n.settle_until_ms = None;
    }
    match e {
        Event::Presence(_) | Event::Role(_) => cx.mode_change(&mut n, &mut acts),
        Event::Settings => {}
        Event::WorkEvents { oom_grew: true } => {
            if matches!(n.state, State::Fill | State::Hold(_)) {
                n.state = State::Hold(Reason::ContentionOom);
            }
        }
        _ => cx.evaluate(c, &mut n, &mut acts, window),
    }
    cx.rearm(&mut n, &mut acts, window);
    cx.frame(&mut n, &mut acts);
    (n, acts)
}

/// The reason a state carries (a `Fill` has none: it is the quiet state).
fn reason_of(state: &State) -> Reason {
    match state {
        State::Fill => Reason::ModeChange,
        State::Hold(r) => r.clone(),
        State::Slow { reason, .. } | State::Shed { reason, .. } | State::Freeze { reason, .. } => {
            reason.clone()
        }
    }
}

/// The state after the stage that held the jobs ends: `Slow` while a job is still slowed, else `Hold`.
fn after(n: &Ctl, reason: Reason) -> State {
    if n.slowed.is_empty() {
        State::Hold(reason)
    } else {
        State::Slow { reason, windows: 0 }
    }
}

struct Cx<'a> {
    f: &'a Facts,
    tg: &'a StageTargets,
    s: &'a SizingSettings,
    k: Knobs,
    mode: Mode,
}

impl Cx<'_> {
    /// The value of SIG in the last window, percent. Without a pressure file only the platform's signal (carried as
    /// memory some of the system) is read.
    fn val(&self, sig: Signal) -> f64 {
        if !self.f.psi && sig != Signal::MemSomeSystem {
            return 0.0;
        }
        if sig == Signal::MemSomeOtherJobs {
            return self
                .f
                .running
                .iter()
                .filter(|r| !r.slowed)
                .map(|r| {
                    self.f
                        .pressure
                        .per_job_mem_some
                        .get(&r.job)
                        .copied()
                        .unwrap_or(0.0)
                })
                .fold(0.0, f64::max);
        }
        self.f.pressure.pct.get(&sig).copied().unwrap_or(0.0)
    }

    /// The first signal of TARGETS at or over its target.
    fn over(&self, targets: &BTreeMap<Signal, f64>) -> Option<Reason> {
        targets
            .iter()
            .filter(|(sig, _)| **sig != Signal::MemSomeOtherJobs)
            .find(|(sig, target)| self.val(**sig) >= **target)
            .map(|(sig, target)| Reason::Over {
                signal: *sig,
                pct: self.val(*sig),
                target: *target,
            })
    }

    /// Whether the OTHERS are at their slow targets: the user session's signals, and the memory some of the jobs that are
    /// not slowed at the slow target of memory some. A slowed job's own stall never counts.
    fn others_over(&self) -> bool {
        self.tg.slow.iter().any(|(sig, target)| {
            (sig.senses_others() && self.val(*sig) >= *target)
                || (*sig == Signal::MemSomeSystem && self.val(Signal::MemSomeOtherJobs) >= *target)
        })
    }

    /// The most tokens the mode allows.
    fn token_cap(&self) -> u32 {
        let threads =
            ceiling::reserve(self.f.role, self.mode, self.f.user_need_mib, self.s).threads;
        self.f.cores.saturating_sub(threads).max(1)
    }

    /// A change of mode or role: the weights of the runner slice and the token total, in one step; no job is touched.
    fn mode_change(&self, n: &mut Ctl, acts: &mut Vec<Action>) {
        let w = self.tg.runner_weight;
        acts.push(Action::RunnerWeights { cpu: w, io: w });
        n.tokens = n.tokens.min(self.token_cap()).max(1);
        acts.push(Action::Tokens { total: n.tokens });
        self.thaw(n, acts, self.over(&self.tg.hold).is_none());
        if matches!(n.state, State::Fill | State::Hold(_)) {
            n.state = State::Hold(Reason::ModeChange);
        }
    }

    /// Thaw one frozen job when PRESSURE_UNDER (every hold target is under) and the memory allows it.
    fn thaw(&self, n: &mut Ctl, acts: &mut Vec<Action>, pressure_under: bool) -> bool {
        let f = self.f;
        let Some(j) = f.running.iter().find(|j| {
            j.frozen_since_ms.is_some() && freeze::may_thaw(j, f.avail_mib, pressure_under, &self.k)
        }) else {
            return false;
        };
        acts.push(Action::Thaw { job: j.job.clone() });
        if let Some(cd) = n.cooldown.get_mut(&j.job) {
            cd.until_ms = freeze::cooldown_until(cd.freezes, f.now_ms);
        }
        let reason = reason_of(&n.state);
        n.state = match f
            .running
            .iter()
            .find(|r| r.frozen_since_ms.is_some() && r.job != j.job)
        {
            Some(o) => State::Freeze {
                reason,
                job: o.job.clone(),
                windows: 0,
            },
            None => State::Slow { reason, windows: 0 },
        };
        n.under_windows = 0;
        true
    }

    /// An event that is not a change of mode: C is the state before it, N the state being made.
    fn evaluate(&self, c: &Ctl, n: &mut Ctl, acts: &mut Vec<Action>, window: bool) {
        let f = self.f;
        let hold = self.over(&self.tg.hold);
        let slow = self.over(&self.tg.slow);
        let thawed = self.thaw(n, acts, hold.is_none());
        let mut quiet = false;
        if window {
            if let State::Shed { reason, .. } = &n.state {
                // one window after a kill: the window of the kill said nothing of its effect yet
                quiet = true;
                let r = reason.clone();
                n.state = after(n, r);
            } else if let State::Slow { windows, .. } | State::Freeze { windows, .. } = &mut n.state
            {
                *windows += 1;
            }
            if hold.is_none() && slow.is_none() {
                n.under_windows += 1;
            } else {
                n.under_windows = 0;
            }
        }
        self.keep_freeze_state(n);
        let mut acted = false;
        if window && f.psi && !quiet && !thawed {
            acted = self.past_max_kill(n, acts);
            if !acted {
                let direct = match self.mode {
                    Mode::Away => self.over(&self.tg.shed),
                    Mode::Present => self.over(&self.tg.freeze),
                };
                if let Some(r) = direct {
                    acted = self.stage_three(n, acts, r, true);
                }
            }
            if !acted
                && matches!(c.state, State::Slow { windows, .. } if windows + 1 >= 4)
                && self.others_over()
            {
                acted = self.stage_three(n, acts, reason_of(&c.state), false);
            }
        }
        if window
            && !acted
            && matches!(n.state, State::Fill | State::Hold(_) | State::Slow { .. })
            && let Some(r) = slow
        {
            acted = self.slow_one(n, acts, r);
        }
        if window
            && !acted
            && hold.is_none()
            && matches!(n.state, State::Slow { .. })
            && n.under_windows >= 2
        {
            if let Some(j) = n.slowed.pop() {
                acts.push(Action::Unslow { job: j });
            }
            if n.slowed.is_empty() {
                n.state = State::Hold(reason_of(&n.state));
            }
        }
        if matches!(n.state, State::Fill | State::Hold(_)) {
            let sticky = !window
                && matches!(
                    n.state,
                    State::Hold(Reason::ModeChange | Reason::ContentionOom)
                );
            if !sticky {
                self.start_rule(n, acts, hold);
            }
        }
        if window {
            self.tokens(n, acts);
        }
    }

    /// A `Freeze` state names a frozen job: when there is none, the state is `Slow` or `Hold`; when its job went, the
    /// next frozen job.
    fn keep_freeze_state(&self, n: &mut Ctl) {
        let State::Freeze { reason, job, .. } = n.state.clone() else {
            return;
        };
        let frozen = |r: &&super::Running| r.frozen_since_ms.is_some();
        if self.f.running.iter().filter(frozen).any(|r| r.job == job) {
            return;
        }
        n.state = match self.f.running.iter().find(frozen) {
            Some(o) => State::Freeze {
                reason,
                job: o.job.clone(),
                windows: 0,
            },
            None => after(n, reason),
        };
    }

    /// The one-job kill of a job frozen longer than `freeze-max`.
    fn past_max_kill(&self, n: &mut Ctl, acts: &mut Vec<Action>) -> bool {
        let f = self.f;
        let Some(j) = f
            .running
            .iter()
            .find(|j| freeze::past_max(j, f.now_ms, &self.k) && !j.est.protected)
        else {
            return false;
        };
        acts.push(Action::KillPresent { job: j.job.clone() });
        n.slowed.retain(|x| *x != j.job);
        n.state = State::Shed {
            reason: reason_of(&n.state),
            job: j.job.clone(),
            windows: 0,
        };
        true
    }

    /// Shed (away, dedicated) or freeze (present, with swap) the first job in the rank; present without swap, or with
    /// every job in its cooldown, DIRECT only: the one-job kill.
    fn stage_three(
        &self,
        n: &mut Ctl,
        acts: &mut Vec<Action>,
        reason: Reason,
        direct: bool,
    ) -> bool {
        let f = self.f;
        match self.mode {
            Mode::Away => {
                let list = rank::order(f, &self.k, &[], true);
                let Some(r) = list.first() else { return false };
                acts.push(Action::Shed { job: r.job.clone() });
                n.slowed.retain(|x| *x != r.job);
                n.state = State::Shed {
                    reason,
                    job: r.job.clone(),
                    windows: 0,
                };
                true
            }
            Mode::Present => {
                if f.swap {
                    let skip: Vec<JobId> = n
                        .cooldown
                        .keys()
                        .filter(|j| freeze::in_cooldown(n, j, f.now_ms))
                        .cloned()
                        .collect();
                    if let Some(r) = rank::order(f, &self.k, &skip, true).first() {
                        acts.push(Action::Freeze {
                            job: r.job.clone(),
                            reclaim_mib: r.need_mib,
                            for_prio: None,
                        });
                        n.cooldown
                            .entry(r.job.clone())
                            .or_insert(Cooldown {
                                freezes: 0,
                                until_ms: 0,
                            })
                            .freezes += 1;
                        n.state = State::Freeze {
                            reason,
                            job: r.job.clone(),
                            windows: 0,
                        };
                        return true;
                    }
                }
                if !direct {
                    return false;
                }
                let list = rank::order(f, &self.k, &[], true);
                let Some(r) = list.first() else { return false };
                acts.push(Action::KillPresent { job: r.job.clone() });
                n.slowed.retain(|x| *x != r.job);
                n.state = State::Shed {
                    reason,
                    job: r.job.clone(),
                    windows: 0,
                };
                true
            }
        }
    }

    /// Slow the first job of the rank that is not slowed: `memory.high` at its `memory.current` of now, never lower.
    fn slow_one(&self, n: &mut Ctl, acts: &mut Vec<Action>, reason: Reason) -> bool {
        let f = self.f;
        let skip: Vec<JobId> = n
            .slowed
            .iter()
            .cloned()
            .chain(f.running.iter().filter(|r| r.slowed).map(|r| r.job.clone()))
            .collect();
        let list = rank::order(f, &self.k, &skip, false);
        let Some(r) = list.first() else { return false };
        acts.push(Action::Slow {
            job: r.job.clone(),
            memory_high_mib: r.current_mib,
        });
        n.slowed.push(r.job.clone());
        if !matches!(n.state, State::Slow { .. }) {
            n.state = State::Slow { reason, windows: 0 };
        }
        true
    }

    /// The start rule (5.3.3), in `Fill` or an open `Hold`: pull when every hold target is under, the job fits and the
    /// ceiling holds. HOLD is the first hold target that is over.
    fn start_rule(&self, n: &mut Ctl, acts: &mut Vec<Action>, hold: Option<Reason>) {
        let f = self.f;
        if let Some(r) = hold {
            n.state = State::Hold(r);
            return;
        }
        let (cand, drain) = match &f.head {
            Some(h) if h.drain_here => (Some(&h.est), Some(h.job.clone())),
            _ => (f.next.as_ref().map(|x| &x.est), None),
        };
        let Some(cand) = cand else {
            n.state = State::Fill;
            return;
        };
        let e = est_mib(cand, f);
        let (free, terms) = free_for_jobs(f, self.s);
        let need: u64 = f.running.iter().map(|r| r.need_mib).sum();
        let fits =
            free > (e + self.k.margin(e)) as i64 && need + terms.owed_mib + e <= f.ceiling_mib;
        if !fits {
            n.state = State::Hold(match drain {
                Some(head) => Reason::Drain { head },
                None => Reason::NoFit {
                    need_mib: e,
                    free_mib: free,
                },
            });
            return;
        }
        if cand.mem_p95_mib.is_none() {
            if n.settle_until_ms.is_some() {
                n.state = State::Hold(Reason::Settle);
                return;
            }
            // a one-shot deadline: a job with no rows says nothing of its need, and no event ends the wait
            let at_ms = f.now_ms + WINDOW_MS;
            n.settle_until_ms = Some(at_ms);
            acts.push(Action::ArmSettle { at_ms });
        }
        acts.push(Action::Pull {
            free_for_jobs_mib: free,
        });
        n.state = State::Fill;
    }

    /// The jobserver token total, once per window (5.3.4).
    fn tokens(&self, n: &mut Ctl, acts: &mut Vec<Action>) {
        let over = self
            .tg
            .hold
            .get(&Signal::CpuSomeWork)
            .is_some_and(|t| self.val(Signal::CpuSomeWork) >= *t);
        let wanted: u32 = self
            .f
            .running
            .iter()
            .filter(|r| r.frozen_since_ms.is_none())
            .map(|r| r.est.par_peak.unwrap_or(1))
            .sum();
        let next = tokens::next(n.tokens, self.token_cap(), over, wanted > n.tokens);
        if next != n.tokens {
            n.tokens = next;
            acts.push(Action::Tokens { total: next });
        }
    }

    /// The bounded re-read (5.3.8): armed once per window, only while the state is not `Fill` and a job waits.
    fn rearm(&self, n: &mut Ctl, acts: &mut Vec<Action>, window: bool) {
        let wants = !matches!(n.state, State::Fill) && self.f.waiting;
        if wants {
            if window {
                let at_ms = self.f.now_ms + WINDOW_MS;
                n.reread_at_ms = Some(at_ms);
                acts.push(Action::ArmReRead { at_ms });
            }
        } else if n.reread_at_ms.take().is_some() {
            acts.push(Action::DisarmReRead);
        }
    }

    /// The state frame, only when it differs from the last one sent.
    fn frame(&self, n: &mut Ctl, acts: &mut Vec<Action>) {
        let (free, terms) = free_for_jobs(self.f, self.s);
        let frame = StateFrame {
            state: n.state.clone(),
            free_for_jobs_mib: free,
            mode: self.mode,
            role: self.f.role,
            ceiling_mib: self.f.ceiling_mib,
            need_mib: self.f.running.iter().map(|r| r.need_mib).sum(),
            terms,
        };
        if n.sent.as_ref() != Some(&frame) {
            n.sent = Some(frame.clone());
            acts.push(Action::Send(frame));
        }
    }
}
