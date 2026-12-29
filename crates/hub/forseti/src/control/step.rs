//! One step of the controller (the allocator design, 5.3): the facts and an event in, the state and the actions out.
//! `step` is one pure function; the helpers below are its parts and read nothing but their arguments.

use std::collections::BTreeMap;

use crate::ceiling;
use crate::model::{JobId, WaitReason};
use crate::sizing::SizingSettings;

use super::{
    Action, Ctl, Event, Facts, KeyEstimate, Knobs, Reason, Signal, StageTargets, State, StateFrame,
    Targets, WINDOW_MS, WhenEmpty, est_mib, free_for_jobs, freeze, mode_of, rank,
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
    // the start beside a paused job is judged anew on every event
    n.above = None;
    n.disk_window = None;
    n.slowed.retain(|j| f.running.iter().any(|r| r.job == *j));
    n.unended.retain(|j| f.running.iter().any(|r| r.job == *j));
    n.refused.retain(|j| {
        let cools = |r: &super::Running| r.job == *j && r.cool_until_ms > f.now_ms;
        f.running.iter().any(cools)
    });
    n.empty_since_ms = f
        .running
        .is_empty()
        .then(|| n.empty_since_ms.unwrap_or(f.now_ms));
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
        Event::FreezeFailed(j) => {
            // the platform refused the freeze (`serve` wrote no record of it): the job cools down as after a thaw (its
            // record's, written by `serve` on the `Cool`), so the next stage takes another candidate, and no state names
            // it frozen (`keep_freeze_state`)
            acts.push(freeze::cool(f, j));
            if !n.refused.contains(j) {
                n.refused.push(j.clone());
            }
            cx.evaluate(c, &mut n, &mut acts, window);
        }
        Event::ThawFailed(j) => {
            // the platform refused the thaw (`serve` kept the record frozen): the job is frozen, and no new thaw is
            // asked in this event (the next window judges it again)
            n.state = State::Freeze {
                reason: reason_of(&n.state),
                job: j.clone(),
                windows: 0,
            };
        }
        Event::SlowFailed(j) => {
            // the slow was not done: the job is not slowed (its record says so), and a state of slows with none left
            // ends as after an unslow
            n.slowed.retain(|x| x != j);
            if matches!(n.state, State::Slow { .. }) {
                n.state = after(&n, reason_of(&n.state));
            }
        }
        Event::UnslowFailed(j) => {
            // the lift was not done: the job is still slowed (its record says so)
            if !n.slowed.contains(j) {
                n.slowed.push(j.clone());
            }
        }
        _ => cx.evaluate(c, &mut n, &mut acts, window),
    }
    // the token total follows the free cores on every event (5.3.4)
    cx.tokens(&mut n, &mut acts);
    cx.rearm(&mut n, &mut acts, window);
    cx.frame(&mut n, &mut acts);
    (n, acts)
}

/// The windows a job asked to end for critical memory is waited for, as many as the slow rule waits before it sheds.
pub const UNENDED_WINDOWS: u32 = 4; // fixed: unit — the windows of the slow rule, counted, not timed

/// The reason a state carries (a `Fill` has none: it is the quiet state).
pub(super) fn reason_of(state: &State) -> Reason {
    match state {
        State::Fill => Reason::ModeChange,
        State::Hold(r) => r.clone(),
        State::Slow { reason, .. } | State::Shed { reason, .. } | State::Freeze { reason, .. } => {
            reason.clone()
        }
    }
}

/// The state after the stage that held the jobs ends: `Slow` while a job is still slowed, else `Hold`.
pub(super) fn after(n: &Ctl, reason: Reason) -> State {
    if n.slowed.is_empty() {
        State::Hold(reason)
    } else {
        State::Slow { reason, windows: 0 }
    }
}

/// What one step reads: the facts, the targets and the settings. Its rules for a paused job are in [`super::pause`].
pub(super) struct Cx<'a> {
    pub(super) f: &'a Facts,
    pub(super) tg: &'a StageTargets,
    pub(super) s: &'a SizingSettings,
    pub(super) k: Knobs,
    pub(super) mode: Mode,
}

impl Cx<'_> {
    /// The value of SIG in the last window, percent. Without a pressure file only the platform's signal (carried as
    /// memory some of the system) is read. With one, the memory row is the most stalled of the cgroups outside the work
    /// slice and the job slices (the design, 5.3.2).
    pub(super) fn val(&self, sig: Signal) -> f64 {
        let raw = |s: Signal| self.f.pressure.pct.get(&s).copied().unwrap_or(0.0);
        if !self.f.psi {
            return if sig == Signal::MemSomeSystem {
                raw(sig)
            } else {
                0.0
            };
        }
        match sig {
            Signal::MemSomeOtherJobs => self
                .f
                .running
                .iter()
                .map(|r| {
                    self.f
                        .pressure
                        .per_job_mem_some
                        .get(&r.job)
                        .copied()
                        .unwrap_or(0.0)
                })
                .fold(0.0, f64::max),
            Signal::MemSomeSystem => {
                raw(Signal::MemSomeOutside).max(self.val(Signal::MemSomeOtherJobs))
            }
            _ => raw(sig),
        }
    }

    /// Whether a stage may act on a job for SIG (the design, 5.3.5). The machine's own memory pressure acts only when the
    /// memory is short: with memory free it is page cache that is read again from the disk, and to slow or end a job
    /// frees nothing that anybody waits for (the desktop, 2026-12-24: 312 of 318 sheds). A signal of the user's session
    /// always acts, and so does the platform's signal of a machine with no pressure file.
    fn acts_for(&self, sig: Signal) -> bool {
        !self.f.psi || !matches!(sig, Signal::MemSomeSystem | Signal::MemFullWork) || self.short()
    }

    /// [`Cx::over`] of the signals that may act on a job now ([`Cx::acts_for`]).
    fn over_acting(&self, targets: &BTreeMap<Signal, f64>) -> Option<Reason> {
        let acting = targets
            .iter()
            .filter(|(sig, _)| self.acts_for(**sig))
            .map(|(sig, target)| (*sig, *target))
            .collect();
        self.over(&acting)
    }

    /// The first signal of TARGETS at or over its target.
    fn over(&self, targets: &BTreeMap<Signal, f64>) -> Option<Reason> {
        targets
            .iter()
            .filter(|(sig, _)| !matches!(sig, Signal::MemSomeOtherJobs | Signal::MemSomeOutside))
            .find(|(sig, target)| self.val(**sig) >= **target)
            .map(|(sig, target)| Reason::Over {
                signal: *sig,
                pct: self.val(*sig),
                target: *target,
            })
    }

    /// The first hold target that holds a start, after C's state: a hold that C holds for ends only under its target less
    /// its band (the control-loops standard's hysteresis; the reason then names that lower edge). The IO hold of an away
    /// or dedicated machine with no job of ours running holds nothing: that IO is not ours, and a hold would only leave
    /// the machine idle (work-conserving). The machine's own memory pressure holds only when the memory is short
    /// ([`Cx::acts_for`]). A job that runs is never touched by a hold.
    fn hold_over(&self, c: &Ctl) -> Option<Reason> {
        let held = match &c.state {
            State::Hold(Reason::Over { signal, .. }) => Some(*signal),
            _ => None,
        };
        let idle_io = self.f.running.is_empty() && self.mode != Mode::Present;
        self.tg
            .hold
            .iter()
            .filter(|(sig, _)| !matches!(sig, Signal::MemSomeOtherJobs | Signal::MemSomeOutside))
            .filter(|(sig, _)| !(idle_io && **sig == Signal::IoFullSystem))
            .filter(|(sig, _)| self.acts_for(**sig))
            .map(|(sig, target)| {
                let band = (held == Some(*sig))
                    .then(|| self.tg.hold_band.get(sig).copied())
                    .flatten()
                    .unwrap_or(0.0);
                (*sig, target - band)
            })
            .find(|(sig, target)| self.val(*sig) >= *target)
            .map(|(signal, target)| Reason::Over {
                signal,
                pct: self.val(signal),
                target,
            })
    }

    /// Whether the OTHERS are at their slow targets: the user session's signals, and the memory row (the cgroups outside
    /// the work slice and the jobs) while the memory is short. Only this starts a slow and keeps it: a slow takes CPU from
    /// a job and frees no memory, so a job that waits for room gets nothing from it.
    fn others_over(&self) -> bool {
        self.tg.slow.iter().any(|(sig, target)| {
            (sig.senses_others() || *sig == Signal::MemSomeSystem)
                && self.acts_for(*sig)
                && self.val(*sig) >= *target
        })
    }

    /// The free cores: the machine's cores less the threads the mode keeps for the user (none on a dedicated machine).
    fn token_cap(&self) -> u32 {
        let threads =
            ceiling::reserve(self.f.role, self.mode, self.f.user_need_mib, self.s).threads;
        self.f.cores.saturating_sub(threads).max(1)
    }

    /// A change of mode or role: the weights of the runner slice and the token total, in one step; no job is touched.
    fn mode_change(&self, n: &mut Ctl, acts: &mut Vec<Action>) {
        let w = self.tg.runner_weight;
        acts.push(Action::RunnerWeights { cpu: w, io: w });
        n.tokens = self.token_cap();
        acts.push(Action::Tokens { total: n.tokens });
        self.thaw(n, acts, self.over_acting(&self.tg.hold).is_none());
        if matches!(n.state, State::Fill | State::Hold(_)) {
            n.state = State::Hold(Reason::ModeChange);
        }
    }

    /// The job the start rule judges: the next job.
    pub(super) fn cand(&self) -> Option<&KeyEstimate> {
        self.f.next.as_ref().map(|x| &x.est)
    }

    /// The `mem.min` of the job the start rule judges.
    fn cand_min(&self) -> u64 {
        self.f.next.as_ref().map_or(0, |x| x.min_mib)
    }

    /// Whether a job with estimate CAND fits now (5.3.3, rules 2 and 3 and the ceiling); Err: why it does not.
    /// The one room formula ([`super::fits`]) on the frame this look makes, with the job's `mem.min`: the runner's
    /// admission reads the same frame and the same minimum, so a job it refused for room never finds the controller in
    /// `fill`.
    pub(super) fn fit(&self, cand: &KeyEstimate) -> Result<(), Reason> {
        let fr = self.frame_of(State::Fill);
        let min = self.cand_min();
        super::fits(cand, min, &fr, fr.free_for_jobs_mib).map_err(|why| match why {
            WaitReason::OverCeiling {
                need_mib,
                used_mib,
                ceiling_mib,
            } => Reason::OverCeiling {
                need_mib,
                used_mib,
                ceiling_mib,
            },
            _ => Reason::NoFit {
                need_mib: est_mib(cand, self.f).max(min),
                free_mib: fr.free_for_jobs_mib,
            },
        })
    }

    /// The state frame of this look in STATE.
    fn frame_of(&self, state: State) -> StateFrame {
        let (free, terms) = free_for_jobs(self.f, self.s);
        StateFrame {
            state,
            free_for_jobs_mib: free,
            mode: self.mode,
            role: self.f.role,
            ceiling_mib: self.f.ceiling_mib,
            need_mib: self.f.running.iter().map(|r| r.need_mib).sum(),
            terms,
            cache_margin_mib: self.k.cache_margin_mib,
            above: None,
            pause_swap_mib: super::pause_swap_mib(self.f),
            when_empty: None,
        }
    }

    /// An event that is not a change of mode: C is the state before it, N the state being made.
    fn evaluate(&self, c: &Ctl, n: &mut Ctl, acts: &mut Vec<Action>, window: bool) {
        let f = self.f;
        let hold = self.hold_over(c);
        let slow = self.over_acting(&self.tg.slow);
        let thawed = self.thaw(n, acts, hold.is_none());
        let disk = window.then(|| self.count_disk(n)).flatten();
        let mut quiet = false;
        // at critical memory the job asked to end is still here: its memory is not back, and no second job goes
        let ending = matches!(&n.state, State::Shed {
            reason: Reason::Over { signal: Signal::MemCritical, .. },
            job,
            ..
        } if f.running.iter().any(|r| r.job == *job));
        if window {
            if let State::Shed { reason, .. } = &n.state {
                // one window after a kill: the window of the kill said nothing of its effect yet (at critical memory,
                // the window in which the job is first gone)
                quiet = true;
                let r = reason.clone();
                if !ending {
                    n.state = after(n, r);
                } else if let State::Shed { job, windows, .. } = &mut n.state {
                    // it is asked again, as long as it may still end; then it is named, and another may go
                    *windows += 1;
                    let job = job.clone();
                    if *windows < UNENDED_WINDOWS {
                        acts.push(match self.mode {
                            Mode::Away => Action::Shed { job },
                            Mode::Present => Action::KillPresent { job },
                        });
                    } else {
                        acts.push(Action::Unended { job: job.clone() });
                        n.unended.push(job);
                        n.state = after(n, r);
                        quiet = false;
                    }
                }
            } else if let State::Slow { windows, .. } | State::Freeze { windows, .. } = &mut n.state
            {
                *windows += 1;
            }
            if self.others_over() {
                n.under_windows = 0;
            } else {
                n.under_windows += 1;
            }
        }
        self.keep_freeze_state(n);
        let mut acted = false;
        if window && f.psi && !quiet && !thawed {
            acted = self.past_max_kill(n, acts);
            if !acted {
                let direct = match self.mode {
                    Mode::Away => self.over_acting(&self.tg.shed),
                    Mode::Present => self.over_acting(&self.tg.freeze),
                };
                if let Some(r) = direct {
                    acted = self.stage_three(n, acts, r, true);
                }
            }
            if !acted
                && matches!(c.state, State::Slow { windows, .. } if windows + 1 >= 4)
                && self.others_over()
            {
                // the pressure that is over now, not a room or a pause that the state speaks of
                let why = slow.clone().unwrap_or_else(|| reason_of(&c.state));
                acted = self.stage_three(n, acts, why, false);
            }
        }
        // the one rule that needs no pressure file: the machine itself says its memory is critical (a Mac), and one job
        // ends for each window while it does, since nothing else frees memory there
        if window
            && !acted
            && !quiet
            && let Some(pct) = f.pressure.pct.get(&Signal::MemCritical).copied()
        {
            let reason = Reason::Over {
                signal: Signal::MemCritical,
                pct,
                target: pct,
            };
            acted = match self.mode {
                Mode::Away => self.stage_three(n, acts, reason, true),
                // no slow and no freeze on such a machine, whatever its swap
                Mode::Present => self.kill_present(n, acts, reason),
            };
        }
        if window
            && !acted
            && matches!(n.state, State::Fill | State::Hold(_) | State::Slow { .. })
            && let Some(r) = slow
            && self.others_over()
        {
            acted = self.slow_one(n, acts, r);
        }
        if !acted
            && !quiet
            && !thawed
            && let Some(d) = disk
        {
            acted = self.pause_for_disk(n, acts, &d);
        }
        // the others are under the slow targets, or the memory is not short, for two windows: the last slow is undone
        // (reverse order), whatever the hold targets say
        if window && !acted && matches!(n.state, State::Slow { .. }) && n.under_windows >= 2 {
            if let Some(j) = n.slowed.pop() {
                acts.push(Action::Unslow { job: j });
            }
            if n.slowed.is_empty() {
                n.state = State::Hold(reason_of(&n.state));
            }
        }
        // a job that goes on takes its memory back now, so no job starts in the same step
        let shut = thawed && self.mode == Mode::Away;
        let sticky = !window
            && matches!(
                n.state,
                State::Hold(Reason::ModeChange | Reason::ContentionOom)
            );
        if !sticky {
            self.name_paused(n, acts);
            if matches!(n.state, State::Fill | State::Hold(_)) {
                if !shut {
                    self.start_rule(n, acts, hold);
                }
            } else if !shut && !acted && hold.is_none() {
                self.start_above(n, acts);
            }
        }
        self.push_more(n, acts, window);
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

    /// The one-job kill of a job frozen for the user's pressure longer than `freeze-max` (one frozen for the disk and
    /// one on a machine with no user at it thaw instead).
    fn past_max_kill(&self, n: &mut Ctl, acts: &mut Vec<Action>) -> bool {
        let f = self.f;
        if self.mode == Mode::Away {
            return false;
        }
        let Some(j) = f.running.iter().find(|j| {
            freeze::past_max(j, f.now_ms, &self.k) && !j.est.protected && j.paused_for_memory()
        }) else {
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

    /// Away and dedicated: freeze a job that a freeze can help ([`Cx::pause_one`]), else shed the first of the rank; a
    /// machine that itself says its memory is critical has no swap to push to, and sheds. Present: freeze the first job of
    /// the rank whose memory can go to swap; without swap, or with every job in its cooldown, DIRECT only: the one-job
    /// kill.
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
                let critical = matches!(
                    reason,
                    Reason::Over {
                        signal: Signal::MemCritical,
                        ..
                    }
                );
                if !critical && self.pause_one(n, acts, reason.clone()) {
                    return true;
                }
                let list = rank::shed(f, &self.k, &n.unended);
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
                if f.swap_free_mib > 0 {
                    let skip = freeze::cooling(f, acts);
                    let list = rank::order(f, &self.k, &skip, true);
                    if let Some(r) = list.iter().find(|r| r.may_swap) {
                        acts.push(Action::Freeze {
                            job: r.job.clone(),
                            reclaim_mib: r.need_mib,
                            disk_mbs: None,
                        });
                        n.state = State::Freeze {
                            reason,
                            job: r.job.clone(),
                            windows: 0,
                        };
                        return true;
                    }
                }
                direct && self.kill_present(n, acts, reason)
            }
        }
    }

    /// The one-job kill of a present machine: the first job of the rank.
    fn kill_present(&self, n: &mut Ctl, acts: &mut Vec<Action>, reason: Reason) -> bool {
        let list = rank::order(self.f, &self.k, &n.unended, true);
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

    /// Slow the first job of the rank that is not slowed.
    fn slow_one(&self, n: &mut Ctl, acts: &mut Vec<Action>, reason: Reason) -> bool {
        let f = self.f;
        let skip: Vec<JobId> = n
            .slowed
            .iter()
            .cloned()
            .chain(f.running.iter().filter(|r| r.slowed).map(|r| r.job.clone()))
            .collect();
        let list = rank::order(f, &self.k, &skip, false);
        let Some(r) = list.first() else {
            return false;
        };
        acts.push(Action::Slow { job: r.job.clone() });
        n.slowed.push(r.job.clone());
        if !matches!(n.state, State::Slow { .. }) {
            n.state = State::Slow { reason, windows: 0 };
        }
        true
    }

    /// The start rule (5.3.3), in `Fill` or an open `Hold`: pull when every hold target is under, the job fits and the
    /// ceiling holds. HOLD is the first hold target that is over.
    fn start_rule(&self, n: &mut Ctl, acts: &mut Vec<Action>, hold: Option<Reason>) {
        if let Some(r) = hold {
            n.state = State::Hold(r);
            return;
        }
        let Some(cand) = self.cand() else {
            n.state = State::Fill;
            return;
        };
        if let Err(why) = self.fit(cand) {
            n.state = State::Hold(why);
            return;
        }
        if cand.mem_p95_mib.is_none() && n.settle_until_ms.is_some() {
            n.state = State::Hold(Reason::Settle);
            return;
        }
        self.pull(n, acts, cand);
        n.state = State::Fill;
    }

    /// Ask the hub for the job with estimate CAND, which fits.
    pub(super) fn pull(&self, n: &mut Ctl, acts: &mut Vec<Action>, cand: &KeyEstimate) {
        if cand.mem_p95_mib.is_none() {
            // a one-shot deadline: a job with no rows says nothing of its need, and no event ends the wait
            let at_ms = self.f.now_ms + WINDOW_MS;
            n.settle_until_ms = Some(at_ms);
            acts.push(Action::ArmSettle { at_ms });
        }
        acts.push(Action::Pull {
            free_for_jobs_mib: self.frame_of(State::Fill).free_for_jobs_mib,
        });
    }

    /// The jobserver token total (5.3.4, approved by the user 2026-12-21): the free cores, read on every look. Our own
    /// jobs' CPU contention never halves it; a change of the user's need or of the mode moves it on the same event.
    fn tokens(&self, n: &mut Ctl, acts: &mut Vec<Action>) {
        let next = self.token_cap();
        if next != n.tokens {
            n.tokens = next;
            acts.push(Action::Tokens { total: next });
        }
    }

    /// The bounded re-read (5.3.8): armed once per window, while a job waits that this runner could take (the hub's
    /// `job-waiting`, in `fill` too: no event says that another program gave memory back), while a job that it refused
    /// waits and it is not in `fill`, while a job is paused, or while the disk is full of work (no event says that a
    /// pressure fell). A look that is no window (a refusal's read) arms one when none is armed: an idle runner with a
    /// pressure trigger has no other window to come, and a job it refused would wait for ever.
    fn rearm(&self, n: &mut Ctl, acts: &mut Vec<Action>, window: bool) {
        let paused = matches!(n.state, State::Freeze { .. }) || !rank::paused(self.f).is_empty();
        let refused = self.f.refused && !matches!(n.state, State::Fill);
        let wants = self.f.waiting || refused || paused || n.disk_windows > 0;
        if wants {
            if window || n.reread_at_ms.is_none() {
                let at_ms = self.f.now_ms + WINDOW_MS;
                n.reread_at_ms = Some(at_ms);
                acts.push(Action::ArmReRead { at_ms });
            }
        } else if n.reread_at_ms.take().is_some() {
            acts.push(Action::DisarmReRead);
        }
    }

    /// What the machine would have for jobs with none of ours on it: the free memory less the floor and the reserve, and
    /// what a look measured for each job there. A job that no look read counts as 0, so our own starts never raise it.
    fn free_when_empty(&self) -> i64 {
        let (_, terms) = free_for_jobs(self.f, self.s);
        let ours: u64 = self.f.running.iter().map(|r| r.read_mib).sum();
        (terms.avail_mib + ours) as i64 - terms.floor_mib as i64 - terms.reserve_mib as i64
    }

    /// The state frame, only when it differs from the last one sent.
    fn frame(&self, n: &mut Ctl, acts: &mut Vec<Action>) {
        let free_mib = self.free_when_empty();
        let settled = n
            .empty_since_ms
            .is_some_and(|t| self.f.now_ms >= t + WINDOW_MS);
        if !self.f.running.is_empty() {
            n.with_jobs_mib = Some(free_mib);
        } else if settled && let Some(with_jobs_mib) = n.with_jobs_mib.take() {
            acts.push(Action::Settled {
                with_jobs_mib,
                free_mib,
            });
        }
        let frame = StateFrame {
            above: n.above,
            when_empty: Some(WhenEmpty { free_mib, settled }),
            ..self.frame_of(n.state.clone())
        };
        if n.sent.as_ref() != Some(&frame) {
            n.sent = Some(frame.clone());
            acts.push(Action::Send(frame));
        }
    }
}
