//! The controller's acts on jobs in `serve` (the allocator design, 5.3.5): slow, shed, freeze, thaw and the one-job
//! kill. Each attempt's record of what was done to it ([`jobexec::Control`], a file in its folder) is its one store: a
//! `serve` that starts again reads the record, never the cgroups, and job-exec reads the frozen time from it (frozen
//! time is not run time).
//!
//! **Act, check, then record** (audit D9, prevention C): every act goes through [`Serve::acted`]. The act runs on the
//! control class and says whether it took; only then does the owner change the record, through `set_control` (its one
//! writer, called only by `acted`), and write it. An act that failed writes nothing, and the controller hears the
//! failure (`FreezeFailed`, `ThawFailed`, `SlowFailed`, `UnslowFailed`), so the record never says what the kernel did
//! not do.
//!
//! - **Slow:** the job slice's CPU weight at 1, and no limit on its memory; unslow gives it the weights of its priority and
//!   takes off the `MemoryHigh` that an older `serve` set. A `serve` that starts lifts every slow it finds in a record at
//!   once.
//! - **Priority:** the hub says when a job that runs counts with another priority (a more important job waits for it): its
//!   slice's CPU and IO weights, then the record.
//! - **Shed** and the **one-job kill:** the record (`killed`: not acted on again while it ends, also after a restart),
//!   then the kill with the reason `evicted` (job-exec's verdict: `shed`), and the hub requeues it against `evict-max`.
//! - **Freeze:** the cgroup freezer, then a reclaim of as much as the controller asks for (to swap), and more of it at each
//!   later ask ([`super::push`]); the hub hears `froze` with the pressure it was for. **Thaw:** the freezer let go; the hub hears `thawed` with the time it was frozen, and the box grows.
//!   A thaw the platform refused keeps the record frozen and tells the hub nothing. One freeze or thaw of an attempt runs at
//!   a time: a look before its end reads the record of before, and what it asks for again is not done twice.
//! - **Cool:** the controller's cooldown of a job (after a thaw or a refused freeze) goes into its record (the wall
//!   clock), the one store of it, so a restart of `serve` keeps it.
//! - **The user's pause and resume** (`jobs pause`, `jobs resume`: the hub's `freeze` and `thaw`) are acts too: the
//!   freezer, then the record's `by_user` (who paused it), the pause's one store; a refused one records nothing, so the
//!   next frame asks again. The start's resume of what an earlier `serve` left paused goes the same way, never inline.

use std::io::Write;
use std::path::PathBuf;

use forseti::JobId;
use forseti::control::{Action, Event, Reason, Signal, State};

use super::{Live, Next, Serve, calls, jobexec, pool};
use hofr::{Frame, JobRef};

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
            Some(Signal::MemCritical) => "the machine's memory pressure is critical".to_string(),
            Some(s) => format!("{} pressure {} %", s.pressure_name(), self.pct),
            None => "no pressure named".to_string(),
        }
    }
}

/// What a freeze was for beside the pressure: PRIO, the waiting head of a priority freeze; DISK_MBS, the job's own work on
/// the full disk (MB/s), where it was measured.
#[derive(Clone, Copy, Debug)]
struct WhatFor {
    prio: Option<forseti::Priority>,
    disk_mbs: Option<u64>,
}

/// The figures that an act was decided on, for its log line.
#[derive(Clone, Copy, Debug)]
pub(super) struct Figures {
    pub free_mib: i64,
    pub avail_mib: u64,
    pub swap_free_mib: u64,
    pub need_mib: u64,
    pub priority: forseti::Priority,
}

impl Figures {
    /// In words: the machine's memory, then the job's.
    pub(super) fn words(self) -> String {
        format!(
            "free for jobs {} MiB, available {} MiB, free swap {} MiB; the job holds {} MiB and has priority {}",
            self.free_mib,
            self.avail_mib,
            self.swap_free_mib,
            self.need_mib,
            self.priority.number()
        )
    }
}

/// The act of [`Serve::acted`]: the platform's call, on the control class; Ok: it took.
type Work = Box<dyn FnOnce(&saman::Blocking) -> villa::Result<()> + Send>;

/// An attempt's controller record as its `Live` holds it ([`jobexec::Control`], a write-through copy of the file): every
/// reader reads it as the record (`Deref`), and only this module changes it, through `set`, which `Serve::set_control`
/// calls only from [`Serve::acted`] (prevention A and C: a `[[state_type]]` row in standards.toml).
#[derive(Clone, Debug, Default)]
pub(super) struct HeldControl {
    record: jobexec::Control,
}

impl HeldControl {
    /// The record a restart read back from the attempt's folder (its one store).
    pub(super) fn restored(record: jobexec::Control) -> HeldControl {
        HeldControl { record }
    }

    /// CHANGE applied; the record as it is now.
    fn set(&mut self, change: impl FnOnce(&mut jobexec::Control)) -> jobexec::Control {
        change(&mut self.record);
        self.record.clone()
    }
}

impl std::ops::Deref for HeldControl {
    type Target = jobexec::Control;

    fn deref(&self) -> &jobexec::Control {
        &self.record
    }
}

impl<W: Write + 'static> Serve<W> {
    /// JOB's live attempt: the newest one here that has not ended. The one answer to "which attempt" for the controller's
    /// acts and the pool. A job can have two for a while: the hub gave up on one whose start did not answer and sent the
    /// next, and the older one is still ending here (the desktop, 2026-12-24: the acts went to the older one, 45 times).
    pub(super) fn live_attempt(&self, job: &str) -> Option<&Live> {
        self.live
            .values()
            .filter(|l| l.meta.r.job == job && !l.ended())
            .max_by_key(|l| l.meta.r.attempt)
    }

    /// The live attempt of JOB: its reference and folder.
    fn acted_on(&self, job: &JobId) -> Option<(JobRef, PathBuf)> {
        self.live_attempt(&job.0)
            .map(|l| (l.meta.r.clone(), l.dir.clone()))
    }

    /// Attempt R as it is held here, when it has not ended.
    fn attempt(&self, r: &JobRef) -> Option<&Live> {
        self.live
            .get(&(r.job.clone(), r.attempt))
            .filter(|l| !l.ended())
    }

    /// The one writer of attempt R's record ([`jobexec::Control`]): CHANGE applied to the copy in its `Live`
    /// (write-through), and the new record to write in its folder. Called only by [`Serve::acted`].
    fn set_control(
        &mut self,
        r: &JobRef,
        change: impl FnOnce(&mut jobexec::Control),
    ) -> Option<jobexec::Control> {
        let l = self
            .live
            .get_mut(&(r.job.clone(), r.attempt))
            .filter(|l| !l.ended())?;
        Some(l.control.set(change))
    }

    /// Act, check, then record: ACT (none: a record with no act, the cooldown) runs on the control class as LABEL; once
    /// it took, RECORD changes attempt R's record and the record is written in its folder, on the record class (one
    /// thread, so the writes land in their order; never on the loop: the desktop, 2026-12-22, a record's write under
    /// memory pressure held the loop past a second). An act that failed changes nothing. THEN gets the act's result on
    /// the owner, once the record landed (a write that failed is said). An attempt that ended is not acted on.
    fn acted(
        &mut self,
        label: &'static str,
        r: &JobRef,
        act: Option<Work>,
        record: impl FnOnce(&mut jobexec::Control) + 'static,
        then: impl FnOnce(&mut Serve<W>, villa::Result<()>) -> Next + 'static,
    ) -> Next {
        let Some(dir) = self.attempt(r).map(|l| l.dir.clone()) else {
            return Next::Go;
        };
        let of = r.clone();
        let done = move |s: &mut Serve<W>, r: villa::Result<()>| {
            if r.is_ok()
                && let Some(rec) = s.set_control(&of, record)
            {
                // THEN goes once the record landed: a shed's kill never comes before its record
                return s.write_record(rec, dir, move |s| then(s, Ok(())));
            }
            then(s, r)
        };
        match act {
            Some(act) => self.call(&calls::CONTROL, label, None, act, move |s, _b, r| {
                done(s, r.and_then(|d| d))
            }),
            None => done(self, Ok(())),
        }
    }

    /// Writes REC, an attempt's control record, in its folder DIR on the record class (one thread: the writes land in the
    /// order they were made), then AFTER on the owner. A write that failed is said, and AFTER still runs.
    fn write_record(
        &mut self,
        rec: jobexec::Control,
        dir: PathBuf,
        after: impl FnOnce(&mut Serve<W>) -> Next + 'static,
    ) -> Next {
        self.call(
            &calls::RECORD,
            "record",
            None,
            move |b| rec.write(b, &dir),
            move |s, _, r| {
                match r {
                    Ok(w) => note_err("the control record", w),
                    Err(e) => note_err("the control record", Err::<(), _>(e)),
                }
                after(s)
            },
        )
    }

    /// Does the controller's action A (the frame and the settle are done by the link): WHY is what a freeze is for, and
    /// FIGURES gives the figures that the controller decided on, for an act on a job.
    pub(super) fn act(&mut self, a: &Action, why: FreezeWhy, figures: impl Fn(&JobId) -> Figures) {
        match a {
            Action::Slow { job } => self.slow_job(job, true),
            Action::Unslow { job } => self.slow_job(job, false),
            Action::Shed { job } | Action::KillPresent { job } => {
                self.shed(job, why, figures(job));
            }
            Action::Unended { job } => annall::eline!(
                "sleipnir serve: job {} did not end though it was asked to for critical memory; another job may be ended",
                job.0
            ),
            Action::Freeze {
                job,
                reclaim_mib,
                for_prio,
                disk_mbs,
            } => {
                let what_for = WhatFor {
                    prio: *for_prio,
                    disk_mbs: *disk_mbs,
                };
                self.freeze(job, *reclaim_mib, why, what_for, figures(job));
            }
            Action::Thaw { job } => self.thaw(job),
            Action::Cool { job, until_ms } => self.cool(job, *until_ms),
            Action::Reclaim { job, mib } => self.push(job, *mib, figures(job)),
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

    /// Slows JOB's live attempt, or (not SLOW) lifts its slow.
    fn slow_job(&mut self, job: &JobId, slow: bool) {
        if let Some((r, _)) = self.acted_on(job) {
            self.slow_attempt(&r, slow);
        }
    }

    /// The act of ORDER on attempt R's slice (its name given to ORDER): a slice that is not found, or an order that is not
    /// written, is its error.
    fn slice_order(
        &self,
        r: &JobRef,
        order: impl FnOnce(String) -> pool::Order + Send + 'static,
    ) -> Work {
        let (platform, id) = (self.platform.clone(), r.run_id());
        Box::new(move |b| {
            let slice = platform.weight_unit(b, &id).ok_or_else(|| {
                villa::Error::not_found(format!("the slice of job {id} is not found"))
            })?;
            let (unit, props) = order(slice).order();
            platform.set_properties(b, &unit, &props)
        })
    }

    /// Slows attempt R, or (not SLOW) lifts its slow and gives it the weights of its priority: the pool's order on its
    /// slice, in one call, then the record. An order that was not done: the controller hears it.
    fn slow_attempt(&mut self, r: &JobRef, slow: bool) {
        let Some(priority) = self.attempt(r).map(Live::priority) else {
            return;
        };
        let act = self.slice_order(r, move |slice| {
            if slow {
                pool::Order::JobSlow { slice }
            } else {
                pool::Order::JobWeights { slice, priority }
            }
        });
        let failed = JobId(r.job.clone());
        self.acted(
            "slow",
            r,
            Some(act),
            move |c| {
                c.slowed = slow;
                if slow {
                    c.acted += 1;
                }
            },
            move |s, r| match r {
                Ok(()) => Next::Go,
                Err(e) => {
                    annall::eline!("sleipnir serve: the slow of {}: {e}", failed.0);
                    let e = if slow {
                        Event::SlowFailed(failed)
                    } else {
                        Event::UnslowFailed(failed)
                    };
                    s.ctl_step(e, None).map_or(Next::Go, |(_, n)| n)
                }
            },
        );
    }

    /// The hub's `priority` frame: attempt R counts with PRIORITY from now on, for the controller's rank and for its CPU
    /// and disk weights. The weights first, then the record. A job that has not started, or is slowed, gets its record
    /// only: its start ([`Serve::started_as`]) or the end of its slow writes the weights.
    pub(super) fn priority_told(&mut self, r: &JobRef, priority: forseti::Priority) -> Next {
        let Some(l) = self.attempt(r) else {
            return Next::Go;
        };
        if l.priority() == priority {
            return Next::Go;
        }
        let act = (l.meta.started().is_some() && !l.control.slowed && self.platform.cgroups())
            .then(|| self.slice_order(r, move |slice| pool::Order::JobWeights { slice, priority }));
        let job = r.job.clone();
        self.acted(
            "priority",
            r,
            act,
            move |c| c.prio = Some(priority),
            move |_, done| {
                note_err(&format!("the priority of {job}"), done);
                Next::Go
            },
        )
    }

    /// Attempt R started with the weights of priority WAS: when the hub gave it another one during its start, the weights of
    /// that one are written now.
    pub(super) fn started_as(&mut self, r: &JobRef, was: forseti::Priority) {
        let Some(priority) = self
            .attempt(r)
            .map(Live::priority)
            .filter(|p| *p != was && self.platform.cgroups())
        else {
            return;
        };
        let act = self.slice_order(r, move |slice| pool::Order::JobWeights { slice, priority });
        let job = r.job.clone();
        self.acted(
            "priority",
            r,
            Some(act),
            |_| {},
            move |_, done| {
                note_err(&format!("the weights of {job}"), done);
                Next::Go
            },
        );
    }

    /// Pushes MIB more of frozen JOB's memory out (the controller's `Reclaim`): FIGURES give what the job holds.
    fn push(&mut self, job: &JobId, mib: u64, figures: Figures) {
        let Some(id) = self.live_attempt(&job.0).map(|l| l.meta.r.run_id()) else {
            return;
        };
        annall::eline!(
            "sleipnir serve: the controller pushes {mib} MiB more of job {} out ({})",
            job.0,
            figures.words()
        );
        self.push_out(&id, mib);
    }

    /// Starts the push of MIB of frozen attempt ID's memory (its run id).
    fn push_out(&mut self, id: &str, mib: u64) {
        let held = self.link.held_mib(id);
        self.link.pushes.ask(id, mib, held);
        self.pool_reclaim(id);
    }

    /// Sheds JOB for WHY (and the one-job kill of a present runner): one log line with its FIGURES, then the record (its
    /// act, and `killed`, so a restarted `serve` does not act on it again while it ends), then the kill with the reason
    /// `evicted`; job-exec's verdict is `shed`, and the hub requeues it. The kill goes when the record landed
    /// ([`Serve::acted`]).
    fn shed(&mut self, job: &JobId, why: FreezeWhy, figures: Figures) {
        let Some((r, dir)) = self.acted_on(job) else {
            return;
        };
        annall::eline!(
            "sleipnir serve: the controller sheds job {}: {} ({})",
            job.0,
            why.words(),
            figures.words()
        );
        self.acted(
            "shed",
            &r.clone(),
            None,
            |c| {
                c.acted += 1;
                c.killed = true;
            },
            move |s, _| {
                s.kill(None, None, &dir, &r, jobexec::EVICTED);
                Next::Go
            },
        );
    }

    /// Freezes JOB for WHY (WHAT_FOR: the waiting head of a priority freeze, or the job's own work on a full disk): the
    /// freezer, then (once it took) the record (its freeze from now, its need, what it is for), the pool's reclaim of
    /// RECLAIM_MIB and the hub's `froze`. A freeze the platform refused writes nothing, and the controller hears it.
    fn freeze(
        &mut self,
        job: &JobId,
        reclaim_mib: u64,
        why: FreezeWhy,
        what_for: WhatFor,
        figures: Figures,
    ) {
        let need_mib = figures.need_mib;
        let since_ms = jobexec::wall_ms();
        let Some((r, dir, box_left_s)) = self
            .live_attempt(&job.0)
            .map(|l| (l.meta.r.clone(), l.dir.clone(), box_left_s(l, since_ms)))
        else {
            return;
        };
        let (platform, id) = (self.platform.clone(), r.run_id());
        if !self.link.turning.insert(id.clone()) {
            return;
        }
        match (what_for.prio, what_for.disk_mbs) {
            (Some(p), _) => annall::eline!(
                "sleipnir serve: the controller freezes job {} for a waiting job of priority {} ({})",
                job.0,
                p.number(),
                figures.words()
            ),
            (None, Some(mbs)) => annall::eline!(
                "sleipnir serve: the controller freezes job {}: {}, and its disk work was {mbs} MB/s ({})",
                job.0,
                why.words(),
                figures.words()
            ),
            (None, None) => annall::eline!(
                "sleipnir serve: the controller freezes job {}: {} ({})",
                job.0,
                why.words(),
                figures.words()
            ),
        }
        // the push stands from the freeze's record on: a look between that and the first step asks for no second one
        if reclaim_mib > 0 {
            let held = self.link.held_mib(&id);
            self.link.pushes.ask(&id, reclaim_mib, held);
        }
        // the mark first: a `serve` killed between the freeze and its record lets the job go at its start
        let act: Work = Box::new(move |b| {
            note_err("the freeze mark", jobexec::disturbed(b, &dir, "paused"));
            platform.pause(b, &id)
        });
        let failed = job.clone();
        self.acted(
            "freeze",
            &r.clone(),
            Some(act),
            move |c| {
                c.freezes += 1;
                c.acted += 1;
                c.frozen_since_ms = Some(since_ms);
                c.signal = why.signal;
                c.pct = why.pct;
                c.need_mib = need_mib;
                c.for_prio = what_for.prio;
                c.disk_mbs = what_for.disk_mbs;
            },
            move |s, done| {
                s.link.turning.remove(&r.run_id());
                match done {
                    Ok(()) => {
                        s.mark(&r.job, "paused", "the controller's freeze");
                        s.pool_reclaim(&r.run_id());
                        s.send(&Frame::Froze {
                            r,
                            need_mib,
                            signal: why.signal,
                            pct: why.pct,
                            since_ms,
                            box_left_s,
                            by: None,
                            for_prio: what_for.prio,
                            disk_mbs: what_for.disk_mbs,
                        })
                    }
                    Err(e) => {
                        // the freeze did not happen: the record (its one store) was not touched, and the controller hears
                        // it, so no state waits for a freeze that never was
                        annall::eline!(
                            "sleipnir serve: the freeze of {} failed ({e}): the job runs",
                            r.job
                        );
                        s.link.pushes.end(&r.run_id());
                        s.ctl_step(Event::FreezeFailed(failed), None)
                            .map_or(Next::Go, |(_, n)| n)
                    }
                }
            },
        );
    }

    /// Lets frozen JOB go on: the freezer let go, then (once it took) the record (the freeze's time added to its frozen
    /// time); the hub hears `thawed` with the time, and the controller its event. A thaw the platform refused keeps the
    /// record frozen, tells the hub nothing, and the controller hears it.
    fn thaw(&mut self, job: &JobId) {
        let now = jobexec::wall_ms();
        let Some((r, since)) = self
            .live_attempt(&job.0)
            .map(|l| (l.meta.r.clone(), l.control.frozen_since_ms))
        else {
            return;
        };
        let frozen_ms = since.map_or(0, |since| now.saturating_sub(since));
        let (platform, id) = (self.platform.clone(), r.run_id());
        if !self.link.turning.insert(id.clone()) {
            return;
        }
        let swap_mib = self.link.swapped_mib(&id);
        let act: Work = Box::new(move |b| platform.unpause(b, &id));
        let job = job.clone();
        self.acted(
            "thaw",
            &r.clone(),
            Some(act),
            move |c| {
                if c.frozen_since_ms.take().is_some() {
                    c.frozen_ms += frozen_ms;
                }
                c.for_prio = None;
                c.disk_mbs = None;
            },
            move |s, done| {
                s.link.turning.remove(&r.run_id());
                if let Err(e) = done {
                    annall::eline!(
                        "sleipnir serve: the thaw of {} failed ({e}): the job stays frozen",
                        r.job
                    );
                    return s
                        .ctl_step(Event::ThawFailed(job), None)
                        .map_or(Next::Go, |(_, n)| n);
                }
                annall::eline!(
                    "sleipnir serve: job {} goes on after {} s; {swap_mib} MiB of it are in swap",
                    r.job,
                    frozen_ms / 1000
                );
                s.link.pushes.end(&r.run_id());
                s.mark(&r.job, "resumed", "");
                if s.send(&Frame::Thawed { r, frozen_ms }) == Next::Stop {
                    return Next::Stop;
                }
                s.ctl_step(Event::Thawed(job), None)
                    .map_or(Next::Go, |(_, n)| n)
            },
        );
    }

    /// The user's `jobs pause` (the hub's `freeze` frame) of attempt R by BY: the `disturbed` mark and the freezer, then
    /// (once it took) the record's `by_user` (the pause's one store: a restart reads it there) and the hub's `froze` with
    /// BY. A freeze the platform refused records nothing and tells the hub nothing, so the next `freeze` asks again. Only
    /// the hub's `thaw` lets it go. An attempt the user paused already is not frozen again. The paused time is no run time
    /// ([`jobexec::Control::paused`]): neither the time box nor the progress guard ends a paused job.
    pub(super) fn user_pause(&mut self, r: &JobRef, by: String) {
        let Some(l) = self.attempt(r) else {
            return;
        };
        if l.control.by_user.is_some() {
            return;
        }
        let (r, dir) = (l.meta.r.clone(), l.dir.clone());
        let box_left_s = box_left_s(l, jobexec::wall_ms());
        let (platform, id) = (self.platform.clone(), r.run_id());
        // the mark first: a `serve` killed between the freeze and its record lets the job go at its start
        let act: Work = Box::new(move |b| {
            note_err("the paused mark", jobexec::disturbed(b, &dir, "paused"));
            platform.pause(b, &id)
        });
        let who = by.clone();
        self.acted(
            "pause",
            &r.clone(),
            Some(act),
            // from when it took: the job ran until then
            move |c| c.paused(who, jobexec::wall_ms()),
            move |s, done| match done {
                Ok(()) => {
                    s.mark(&r.job, "paused", &by);
                    s.link.disk_minutes.paused_by_hand();
                    s.send(&Frame::Froze {
                        r,
                        need_mib: 0,
                        signal: None,
                        pct: 0,
                        since_ms: 0,
                        box_left_s,
                        by: Some(by),
                        for_prio: None,
                        disk_mbs: None,
                    })
                }
                Err(e) => {
                    annall::eline!(
                        "sleipnir serve: the pause of {} failed ({e}): the job runs",
                        r.job
                    );
                    Next::Go
                }
            },
        );
    }

    /// The hub's `thaw` of attempt R that the user paused (`jobs resume`), or the start's resume of an attempt an earlier
    /// `serve` left paused: the freezer let go, then (once it took) the record's `by_user` cleared. A thaw the platform
    /// refused keeps the record, so the attempt stays paused and the next `thaw` asks again.
    pub(super) fn user_resume(&mut self, r: &JobRef) {
        let Some(r) = self.attempt(r).map(|l| l.meta.r.clone()) else {
            return;
        };
        let (platform, id) = (self.platform.clone(), r.run_id());
        let act: Work = Box::new(move |b| platform.unpause(b, &id));
        // to before the act: from then on the job may run
        let now = jobexec::wall_ms();
        self.acted(
            "resume",
            &r.clone(),
            Some(act),
            move |c| c.resumed(now),
            move |s, done| {
                match done {
                    Ok(()) => s.mark(&r.job, "resumed", ""),
                    Err(e) => annall::eline!(
                        "sleipnir serve: the resume of {} failed ({e}): the job stays paused",
                        r.job
                    ),
                }
                Next::Go
            },
        );
    }

    /// At the start: an attempt an earlier `serve` left paused (its `disturbed` mark says so) goes on, unless its record
    /// says the controller froze it (this controller takes the freeze up) or the user paused it (only the hub's `thaw`
    /// lets it go).
    pub(super) fn resume_left(&mut self, b: &saman::Blocking) {
        let refs: Vec<JobRef> = self
            .live
            .values()
            .filter(|l| {
                eitri::read_string(b, &l.dir.join(jobexec::DISTURBED), eitri::SMALL_FILE)
                    .is_ok_and(|s| s.trim() == "paused")
                    && l.control.frozen_since_ms.is_none()
                    && l.control.by_user.is_none()
            })
            .map(|l| l.meta.r.clone())
            .collect();
        for r in refs {
            self.user_resume(&r);
        }
    }

    /// At the start: a slow that an earlier `serve` left in an attempt's record is lifted. An older one put a memory limit
    /// on the job at what it used then, which no pressure of now asks for. One that cannot be lifted stays in the record,
    /// and the controller lifts it by its own rule.
    pub(super) fn lift_left(&mut self) {
        let refs: Vec<JobRef> = self
            .live
            .values()
            .filter(|l| l.control.slowed && !l.ended())
            .map(|l| l.meta.r.clone())
            .collect();
        for r in refs {
            self.slow_attempt(&r, false);
        }
    }

    /// JOB's cooldown to UNTIL_MS (the controller's clock): into its record, on the wall clock.
    fn cool(&mut self, job: &JobId, until_ms: u64) {
        let Some((r, _)) = self.acted_on(job) else {
            return;
        };
        let wall = jobexec::wall_ms() + until_ms.saturating_sub(super::control_link::ctl_ms());
        self.acted(
            "cool",
            &r,
            None,
            move |c| c.cool_until_ms = wall,
            |_, _| Next::Go,
        );
    }

    /// Whether the controller slowed JOB (its record says so).
    #[cfg(test)]
    pub(super) fn slowed(&self, job: &str) -> bool {
        self.live
            .values()
            .any(|l| l.meta.r.job == job && !l.ended() && l.control.slowed)
    }
}

/// How long started attempt L runs, its pauses with it, on the clock that its job-exec counts the time box on: a suspend of
/// the machine and a step of the wall clock are no run time. Never more than job-exec counts ([`Live::runs_from`]).
fn ran(l: &Live) -> std::time::Duration {
    match l.meta.started() {
        Some(_) => l.runs_from.since(stund::Instant::now()),
        None => std::time::Duration::ZERO,
    }
}

/// What is left of attempt L's time box at NOW_MS (the wall clock, which its record's pauses are on), seconds, with its frozen
/// time left out.
fn box_left_s(l: &Live, now_ms: u64) -> u64 {
    jobexec::time_box(l.meta.spec.timeout_s, &l.control, now_ms)
        .saturating_sub(ran(l))
        .as_secs()
        .max(1)
}

/// Whether the time box of started attempt L, with its pauses up to NOW_MS (the wall clock), ended so long ago that its
/// job-exec, which ends the job at the box, must hang. A paused job is never there: its box grows with the pause.
pub(super) fn past_box(l: &Live, now_ms: u64) -> bool {
    let limit = jobexec::time_box(l.meta.spec.timeout_s, &l.control, now_ms)
        + std::time::Duration::from_secs(jord::linux::unit::UNIT_SLACK_S);
    ran(l) > limit
}

/// Says a step of an act that failed and that the act does without.
fn note_err<E: std::fmt::Display>(what: &str, r: Result<(), E>) {
    if let Err(e) = r {
        annall::eline!("sleipnir serve: {what}: {e}");
    }
}
