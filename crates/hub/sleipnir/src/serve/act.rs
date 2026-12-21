//! The controller's acts on jobs in `serve` (the allocator design, 5.3.5): slow, shed, freeze, thaw and the one-job
//! kill. Each attempt's record of what was done to it ([`jobexec::Control`], a file in its folder) is written first,
//! then the act is done: a `serve` that starts again reads the record, never the cgroups, and job-exec reads the frozen
//! time from it (frozen time is not run time).
//!
//! - **Slow:** the job slice's `MemoryHigh` at its use and its CPU weight at 1 (one pool order); unslow lifts both.
//! - **Shed** and the **one-job kill:** the record (`killed`: not acted on again while it ends, also after a restart),
//!   then the kill with the reason `evicted` (job-exec's verdict: `shed`), and the hub requeues it against `evict-max`.
//! - **Freeze:** the cgroup freezer, then a reclaim of the job's need (to swap); the hub hears `froze` with the pressure
//!   it was for. **Thaw:** the freezer let go; the hub hears `thawed` with the time it was frozen, and the box grows.

use std::io::Write;
use std::path::PathBuf;

use forseti::JobId;
use forseti::control::{Action, Event, Reason, Signal, State};

use super::{Next, Serve, calls, jobexec, pool};
use crate::proto::{Frame, JobRef};

/// What a freeze was for: the pressure over its target and its value then (percent).
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct FreezeWhy {
    pub signal: Option<Signal>,
    pub pct: u32,
}

impl FreezeWhy {
    /// The pressure of the controller's freeze or shed state STATE.
    pub(super) fn of(state: &State) -> FreezeWhy {
        match state {
            State::Freeze {
                reason: Reason::Over { signal, pct, .. },
                ..
            }
            | State::Shed {
                reason: Reason::Over { signal, pct, .. },
                ..
            } => FreezeWhy {
                signal: Some(*signal),
                pct: pct.round() as u32,
            },
            _ => FreezeWhy::default(),
        }
    }

    /// The signal and its value, in words, for a log line: `memory pressure 12 %`.
    fn words(self) -> String {
        match self.signal {
            Some(s) => format!("{} pressure {} %", s.pressure_name(), self.pct),
            None => "no pressure named".to_string(),
        }
    }
}

impl<W: Write + 'static> Serve<W> {
    /// The live attempt of JOB that has not ended: its reference and folder.
    fn acted_on(&self, job: &JobId) -> Option<(JobRef, PathBuf)> {
        self.live
            .values()
            .find(|l| l.meta.r.job == job.0 && !l.ended())
            .map(|l| (l.meta.r.clone(), l.dir.clone()))
    }

    /// The one change of JOB's record ([`jobexec::Control`]): CHANGE applied to the copy in its `Live` (write-through),
    /// and the new record to write in its folder before the act.
    fn control_record(
        &mut self,
        job: &JobId,
        change: impl FnOnce(&mut jobexec::Control),
    ) -> Option<jobexec::Control> {
        let l = self
            .live
            .values_mut()
            .find(|l| l.meta.r.job == job.0 && !l.ended())?;
        change(&mut l.control);
        Some(l.control)
    }

    /// Does the controller's action A (the frame and the settle are done by the link): WHY is what a freeze is for, and
    /// NEED_OF gives the need of a job (MiB) the facts held.
    pub(super) fn act(&mut self, a: &Action, why: FreezeWhy, need_of: impl Fn(&JobId) -> u64) {
        match a {
            Action::Slow {
                job,
                memory_high_mib,
            } => self.slow_job(job, Some(*memory_high_mib)),
            Action::Unslow { job } => self.slow_job(job, None),
            Action::Shed { job } | Action::KillPresent { job } => self.shed(job, why),
            Action::Freeze {
                job,
                reclaim_mib,
                for_prio,
            } => {
                self.freeze(job, *reclaim_mib, why, *for_prio, need_of(job));
            }
            Action::Thaw { job } => self.thaw(job),
            Action::Cool { .. } => {}
            // the runner slice's weights: one CPU and IO weight, the pool's to write
            Action::RunnerWeights { cpu, .. } => self.pool_runner_weight(*cpu),
            // the tokens, the re-read and the settle are the controller's state (`Ctl`, their one store): the pool reads
            // the tokens at its sizing after each look, and the wait reads the two deadlines
            Action::Tokens { .. }
            | Action::ArmReRead { .. }
            | Action::DisarmReRead
            | Action::Pull { .. }
            | Action::ArmSettle { .. }
            | Action::Send(_) => {}
        }
    }

    /// Slows JOB (MIB: its `MemoryHigh`) or, with none, lifts its slow: the record first, then the pool's order on its
    /// slice.
    fn slow_job(&mut self, job: &JobId, mib: Option<u64>) {
        let Some((_, dir)) = self.acted_on(job) else {
            return;
        };
        let Some(rec) = self.control_record(job, |c| {
            c.slowed = mib.is_some();
            if mib.is_some() {
                c.acted += 1;
            }
        }) else {
            return;
        };
        let (platform, id) = (self.platform.clone(), job.0.clone());
        self.call(
            &calls::CONTROL,
            "slow",
            None,
            move |b| {
                note_err("the control record", rec.write(b, &dir));
                platform.weight_unit(b, &id)
            },
            move |s, _b, done| {
                if let Ok(Some(slice)) = done {
                    s.pool_write(pool::Order::JobSlow { slice, mib }, |_| {});
                }
                Next::Go
            },
        );
    }

    /// Sheds JOB for WHY (and the one-job kill of a present runner): one log line, then the record (its act, and
    /// `killed`, so a restarted `serve` does not act on it again while it ends), then the kill with the reason
    /// `evicted`; job-exec's verdict is `shed`, and the hub requeues it.
    fn shed(&mut self, job: &JobId, why: FreezeWhy) {
        let Some((_, dir)) = self.acted_on(job) else {
            return;
        };
        let Some(rec) = self.control_record(job, |c| {
            c.acted += 1;
            c.killed = true;
        }) else {
            return;
        };
        annall::eline!(
            "sleipnir serve: the controller sheds job {}: {}",
            job.0,
            why.words()
        );
        let first: super::BeforeKill =
            Box::new(move |b, dir| note_err("the control record", rec.write(b, dir)));
        self.kill(None, Some(first), &dir, &job.0, jobexec::EVICTED);
    }

    /// Freezes JOB for WHY (FOR_PRIO: a priority freeze, for a waiting head of that priority): the record first (its
    /// freeze from now, its need NEED_MIB, what it is for), then the freezer; once the freeze took, the pool's reclaim of
    /// RECLAIM_MIB and the hub's `froze`.
    fn freeze(
        &mut self,
        job: &JobId,
        reclaim_mib: u64,
        why: FreezeWhy,
        for_prio: Option<forseti::Priority>,
        need_mib: u64,
    ) {
        let Some((r, dir)) = self.acted_on(job) else {
            return;
        };
        let since_ms = jobexec::wall_ms();
        let Some(rec) = self.control_record(job, |c| {
            c.freezes += 1;
            c.acted += 1;
            c.frozen_since_ms = Some(since_ms);
            c.signal = why.signal;
            c.pct = why.pct;
            c.need_mib = need_mib;
            c.for_prio = for_prio;
        }) else {
            return;
        };
        let box_left_s = self.box_left_s(job, &rec, since_ms);
        match for_prio {
            Some(p) => annall::eline!(
                "sleipnir serve: the controller freezes job {} for a waiting job of priority {}",
                job.0,
                p.number()
            ),
            None => annall::eline!(
                "sleipnir serve: the controller freezes job {}: {}",
                job.0,
                why.words()
            ),
        }
        let (platform, id) = (self.platform.clone(), job.0.clone());
        let (job, undo_dir) = (job.clone(), dir.clone());
        self.call(
            &calls::CONTROL,
            "freeze",
            None,
            move |b| {
                rec.write(b, &dir)?;
                note_err("the freeze mark", jobexec::disturbed(b, &dir, "paused"));
                platform.pause(b, &id)?;
                villa::Result::Ok(())
            },
            move |s, b, done| match done.and_then(|d| d) {
                Ok(()) => {
                    s.mark(&r.job, "paused", "the controller's freeze");
                    s.pool_reclaim(&r.job, reclaim_mib);
                    s.send(&Frame::Froze {
                        r,
                        need_mib,
                        signal: why.signal,
                        pct: why.pct,
                        since_ms,
                        box_left_s,
                        by: None,
                        for_prio,
                    })
                }
                Err(e) => {
                    // the freeze did not happen: the record (its one store) says the job runs again, and the controller
                    // hears it, so no state waits for a freeze that never was
                    annall::eline!(
                        "sleipnir serve: the freeze of {} failed ({e}): undone; the job runs",
                        r.job
                    );
                    if let Some(rec) = s.control_record(&job, |c| {
                        c.frozen_since_ms = None;
                        c.for_prio = None;
                    }) {
                        note_err("the control record", rec.write(b, &undo_dir));
                    }
                    s.ctl_step(Event::FreezeFailed(job), None)
                        .map_or(Next::Go, |(_, n)| n)
                }
            },
        );
    }

    /// Lets frozen JOB go on: the freezer let go, then the record (the freeze's time added to its frozen time); the hub
    /// hears `thawed` with the time, and the controller its event.
    fn thaw(&mut self, job: &JobId) {
        let Some((r, dir)) = self.acted_on(job) else {
            return;
        };
        let now = jobexec::wall_ms();
        let mut frozen_ms = 0;
        let Some(rec) = self.control_record(job, |c| {
            if let Some(since) = c.frozen_since_ms.take() {
                frozen_ms = now.saturating_sub(since);
                c.frozen_ms += frozen_ms;
            }
            c.for_prio = None;
        }) else {
            return;
        };
        let (platform, id) = (self.platform.clone(), job.0.clone());
        let job = job.clone();
        self.call(
            &calls::CONTROL,
            "thaw",
            None,
            move |b| {
                let thawed = platform.unpause(b, &id);
                note_err("the control record", rec.write(b, &dir));
                thawed
            },
            move |s, _b, done| {
                if let Err(e) = done.and_then(|d| d) {
                    annall::eline!("sleipnir serve: the thaw of {}: {e}", r.job);
                }
                s.mark(&r.job, "resumed", "");
                if s.send(&Frame::Thawed { r, frozen_ms }) == Next::Stop {
                    return Next::Stop;
                }
                s.ctl_step(Event::Thawed(job), None)
                    .map_or(Next::Go, |(_, n)| n)
            },
        );
    }

    /// What is left of JOB's time box at NOW_MS, seconds, with the frozen time in REC left out.
    fn box_left_s(&self, job: &JobId, rec: &jobexec::Control, now_ms: u64) -> u64 {
        let Some(l) = self
            .live
            .values()
            .find(|l| l.meta.r.job == job.0 && !l.ended())
        else {
            return 1;
        };
        let started_ms = l.meta.started().map_or(now_ms, |s| s * 1000);
        jobexec::time_box(l.meta.spec.timeout_s, rec, now_ms)
            .as_secs()
            .saturating_sub(now_ms.saturating_sub(started_ms) / 1000)
            .max(1)
    }

    /// Whether the controller slowed JOB (its record says so).
    #[cfg(test)]
    pub(super) fn slowed(&self, job: &str) -> bool {
        self.live
            .values()
            .any(|l| l.meta.r.job == job && !l.ended() && l.control.slowed)
    }
}

/// Says a step of an act that failed and that the act does without.
fn note_err<E: std::fmt::Display>(what: &str, r: Result<(), E>) {
    if let Err(e) = r {
        annall::eline!("sleipnir serve: {what}: {e}");
    }
}
