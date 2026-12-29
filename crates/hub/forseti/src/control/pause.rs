//! The pause before the stop (the allocator design, 5.3.5, the second revision of 2026-12-24): at a shortage of memory a
//! machine with no user at it freezes the first job of the rank and pushes its memory to swap, and it ends a job only when
//! no freeze can help; a disk that stays full freezes one job. The parts of [`super::step`] for it.

use crate::ceiling::Mode;
use crate::model::JobId;

use super::step::{Cx, after, reason_of};
use super::{
    Action, Ctl, DiskFreeze, DiskWindow, PauseLook, Push, Reason, Running, Signal, State,
    WINDOW_MS, freeze, rank,
};

/// One step of a reclaim, MiB: a freeze looks at its effect before it pushes more out.
const STEP_MIB: u64 = 1024; // fixed: unit — 1 GiB, a fraction of a second of a disk's writes

/// Free for jobs must rise by this much in one window to say that a reclaim works, MiB.
const RISE_MIB: i64 = 64; // fixed: floor — less is the noise of a page cache

/// The disk work under which a job does none, MB/s: its pause would give the disk nothing.
const DISK_WORK_MBS: f64 = 1.0; // fixed: floor — less is a log line now and then

/// The count of the windows of a full disk starts again.
fn end_disk_count(n: &mut Ctl) {
    n.disk_windows = 0;
    n.disk_work.clear();
}

/// Whether paused job R has memory that one more step of a reclaim can move to swap.
fn can_push(r: &Running) -> bool {
    r.push == Push::Can && r.need_mib > 0 && r.may_swap
}

/// Whether JOB is still paused after ACTS: this step neither lets it go on nor ends it.
fn stays(job: &JobId, acts: &[Action]) -> bool {
    !acts.iter().any(|a| {
        matches!(a, Action::Thaw { job: j } | Action::Shed { job: j } | Action::KillPresent { job: j } if j == job)
    })
}

impl Cx<'_> {
    /// Free for jobs by what the jobs hold now, MiB: with nothing taken off for the growth that they can still have. A
    /// growth that nobody has yet holds a start; it freezes and ends no job.
    fn held_free(&self) -> i64 {
        let (free, terms) = super::free_for_jobs(self.f, self.s);
        free + terms.owed_mib as i64
    }

    /// Whether the machine is short of memory: free for jobs is under the cache margin, the room that the start rule keeps
    /// for a cache.
    pub(super) fn short(&self) -> bool {
        self.held_free() < self.k.cache_margin_mib as i64
    }

    /// Where a reclaim ends, MiB of free for jobs: the cache margin and a quarter of it, so a value at the margin does not
    /// start one again and again.
    fn band(&self) -> i64 {
        (self.k.cache_margin_mib + self.k.cache_margin_mib / 4) as i64
    }

    fn running(&self) -> usize {
        self.f.running.iter().filter(|r| r.runs()).count()
    }

    /// The jobs that stay frozen for memory after ACTS, in the order to act.
    fn paused(&self, acts: &[Action]) -> Vec<&Running> {
        rank::paused(self.f)
            .into_iter()
            .filter(|r| r.paused_for_memory() && stays(&r.job, acts))
            .collect()
    }

    /// Let one job that was frozen for a pressure of the machine go on, the most important one first: with PRESSURE_UNDER
    /// (every hold target is under) and the memory for it on a machine with a user, with the memory for it on any other,
    /// and with a calm disk after a freeze for the disk. A job that is alone, one that another can wait for and one at
    /// `freeze-max` go on whatever the machine says (a priority-frozen job thaws by [`Cx::prio_thaw`]).
    pub(super) fn thaw(&self, n: &mut Ctl, acts: &mut Vec<Action>, pressure_under: bool) -> bool {
        let f = self.f;
        let away = self.mode == Mode::Away;
        let alone = self.running() == 0;
        let free = super::free_for_jobs(f, self.s).0;
        let mut refused = false;
        let mut found = None;
        for j in rank::paused(f).into_iter().rev() {
            let past = freeze::past_max(j, f.now_ms, &self.k);
            let disk = j.paused_for_disk();
            let forced = (away || disk) && (alone || j.shares_lock || past);
            let need = freeze::thaw_need(j, f, &self.k);
            let goes = if disk {
                self.disk_done(n, j)
            } else if away {
                // the first that finds no room keeps it from the less important ones
                let fits = !refused && free > need as i64 && !self.room_first(n, j, acts);
                refused |= !fits;
                fits
            } else {
                pressure_under && f.avail_mib > need
            };
            if forced || goes {
                found = Some((j, past && !goes));
                break;
            }
        }
        let Some((j, late)) = found else {
            return false;
        };
        acts.push(Action::Thaw { job: j.job.clone() });
        acts.push(if late {
            freeze::cool_long(f, &j.job, &self.k)
        } else {
            freeze::cool(f, &j.job)
        });
        n.under_windows = 0;
        let named = matches!(&n.state, State::Freeze { job, .. } if *job == j.job);
        if away && !named {
            return true;
        }
        let reason = reason_of(&n.state);
        let other = f
            .running
            .iter()
            .find(|r| r.frozen_since_ms.is_some() && r.job != j.job);
        n.state = match other {
            Some(o) => State::Freeze {
                reason,
                job: o.job.clone(),
                windows: 0,
            },
            None if away => after(n, reason),
            None => State::Slow { reason, windows: 0 },
        };
        true
    }

    /// Whether the freeze of J for the disk is over: the disk is calm, or it had its windows to help and did not.
    fn disk_done(&self, n: &Ctl, j: &Running) -> bool {
        let d = self.tg.disk_freeze.unwrap_or_default();
        let io = self.val(Signal::IoFullSystem);
        let since = j.frozen_since_ms.unwrap_or(self.f.now_ms);
        let windows = self.f.now_ms.saturating_sub(since) / WINDOW_MS;
        let at = match &n.state {
            State::Freeze {
                reason:
                    Reason::Over {
                        signal: Signal::IoFullSystem,
                        pct,
                        ..
                    },
                job,
                ..
            } if *job == j.job => *pct,
            _ => d.over,
        };
        io < d.under || (windows >= u64::from(d.look) && io > at - d.fall)
    }

    /// Whether the room that is free now is kept for a head that is more important than the paused job J: the priority room
    /// is made for it, or the jobs that run can still give what it lacks.
    fn room_first(&self, n: &Ctl, j: &Running, acts: &[Action]) -> bool {
        if n.room.as_ref().is_some_and(|r| r.prio > j.priority) {
            return true;
        }
        let Some(h) = n
            .room_head
            .filter(|h| h.takes_room() && h.prio > j.priority && self.f.swap_free_mib > 0)
        else {
            return false;
        };
        let lack = self.lack(&h);
        let give: u64 = rank::room(self.f, &self.k, h.prio, &freeze::cooling(self.f, acts))
            .iter()
            .map(|r| r.need_mib)
            .sum();
        lack > 0 && give >= lack.unsigned_abs()
    }

    /// What the head H lacks here, MiB.
    pub(super) fn lack(&self, h: &super::RoomHead) -> i64 {
        (h.need_mib + self.k.margin(h.need_mib)) as i64 - super::free_for_jobs(self.f, self.s).0
    }

    /// The shortage of a machine with no user at it: freeze the first job of the rank that a freeze can help, and look at
    /// its effect in the next window; while free for jobs rises, or a paused job has memory whose reclaim did not begin at
    /// this shortage, no other job is acted on. False: no freeze can help, so a job must end.
    ///
    /// The cooldown only chooses between jobs of one priority: a job that is not in its cooldown goes before one that is. It
    /// puts the shortage on no more important job, and it ends no job: a pause wastes no work, and an end wastes all of it.
    pub(super) fn pause_one(&self, n: &mut Ctl, acts: &mut Vec<Action>, reason: Reason) -> bool {
        let f = self.f;
        let free = self.held_free();
        let paused = self.paused(acts);
        if !paused.is_empty() {
            let more = f.swap_free_mib > 0 && paused.iter().any(|r| can_push(r));
            match n.pause {
                Some(l) if free < l.free_mib + RISE_MIB && (l.pushing || !more) => {}
                _ => return true,
            }
        }
        if self.running() < 2 {
            return false;
        }
        let lack = (self.band() - free).max(1).unsigned_abs();
        let skip = [&n.unended[..], &n.refused[..]].concat();
        let mut list = rank::to_pause(f, &self.k, &skip, self.short());
        list.retain(|r| {
            r.may_swap && !r.held && !r.shares_lock && f.swap_free_mib >= r.need_mib.min(lack)
        });
        let Some(first) = list.first().copied() else {
            return false;
        };
        let cooling = freeze::cooling(f, acts);
        let r = list
            .into_iter()
            .find(|r| r.priority == first.priority && !cooling.contains(&r.job))
            .unwrap_or(first);
        acts.push(Action::Freeze {
            job: r.job.clone(),
            reclaim_mib: lack.min(STEP_MIB).min(r.need_mib),
            for_prio: None,
            disk_mbs: None,
        });
        n.state = State::Freeze {
            reason,
            job: r.job.clone(),
            windows: 0,
        };
        n.pause = Some(PauseLook {
            free_mib: free,
            pushing: true,
        });
        true
    }

    /// The jobs that get no freeze for the disk now: in their cooldown, or asked to end already.
    fn no_freeze(&self, n: &Ctl, acts: &[Action]) -> Vec<JobId> {
        let mut skip = freeze::cooling(self.f, acts);
        skip.extend(n.unended.iter().cloned());
        skip
    }

    /// Count a window in which the disk was full of work, with two or more jobs that run and none that a pressure froze, and
    /// the work that each job did on it.
    pub(super) fn count_disk(&self, n: &mut Ctl) -> Option<DiskFreeze> {
        let full = self.tg.disk_freeze.filter(|d| {
            self.mode == Mode::Away
                && self.val(Signal::IoFullSystem) >= d.over
                && self.running() >= 2
        });
        let (window, full) = match full {
            _ if !rank::paused(self.f).is_empty() => (DiskWindow::Paused, None),
            Some(d) => (DiskWindow::Full, Some(d)),
            None => (DiskWindow::Calm, None),
        };
        n.disk_window = Some(window);
        let Some(d) = full else {
            end_disk_count(n);
            return None;
        };
        n.disk_windows = n.disk_windows.saturating_add(1);
        for (job, mbs) in &self.f.pressure.per_job_disk {
            *n.disk_work.entry(job.clone()).or_default() += mbs;
        }
        (n.disk_windows >= d.windows).then_some(d)
    }

    /// The disk stayed full for the windows of D: freeze the job that did the most work on it in those windows, of the jobs
    /// of the lowest priority, with nothing pushed to swap (that would be more work for the disk). The first of the rank
    /// where no job's disk work can be measured; none where no job does any: another program fills the disk then, and the
    /// count starts again. Never a kill.
    pub(super) fn pause_for_disk(
        &self,
        n: &mut Ctl,
        acts: &mut Vec<Action>,
        d: &DiskFreeze,
    ) -> bool {
        let skip = self.no_freeze(n, acts);
        let mut list = rank::order(self.f, &self.k, &skip, true);
        list.retain(|r| !r.held && !r.shares_lock);
        let Some(first) = list.first().copied() else {
            return false;
        };
        let mut most: Option<(&Running, f64)> = None;
        for r in list.iter().filter(|r| r.priority == first.priority) {
            let Some(sum) = n.disk_work.get(&r.job) else {
                continue;
            };
            let mbs = sum / f64::from(n.disk_windows);
            if most.is_none_or(|(_, m)| mbs > m) {
                most = Some((*r, mbs));
            }
        }
        if most.is_some_and(|(_, mbs)| mbs < DISK_WORK_MBS) {
            end_disk_count(n);
            return false;
        }
        let job = most.map_or(first, |(r, _)| r).job.clone();
        acts.push(Action::Freeze {
            job: job.clone(),
            reclaim_mib: 0,
            for_prio: None,
            disk_mbs: most.map(|(_, mbs)| mbs.round() as u64),
        });
        n.state = State::Freeze {
            reason: Reason::Over {
                signal: Signal::IoFullSystem,
                pct: self.val(Signal::IoFullSystem),
                target: d.over,
            },
            job,
            windows: 0,
        };
        end_disk_count(n);
        true
    }

    /// A machine on which a job stays frozen for memory is not open: its state names the job that goes on first.
    pub(super) fn name_paused(&self, n: &mut Ctl, acts: &[Action]) {
        if !matches!(n.state, State::Fill | State::Hold(_)) {
            return;
        }
        if let Some(first) = self.paused(acts).last() {
            n.state = State::Freeze {
                reason: Reason::PausedFirst {
                    job: first.job.clone(),
                },
                job: first.job.clone(),
                windows: 0,
            };
        }
    }

    /// The start beside a job that is frozen for memory, on a machine with no user at it: only a job of a higher priority,
    /// by the usual start rule. The frame says over which priority, and a pull goes out when the hub's head is over it.
    pub(super) fn start_above(&self, n: &mut Ctl, acts: &mut Vec<Action>) {
        let room = matches!(
            &n.state,
            State::Freeze {
                reason: Reason::PriorityRoom { .. },
                ..
            }
        );
        if self.mode != Mode::Away
            || room
            || !matches!(n.state, State::Freeze { .. })
            || n.settle_until_ms.is_some()
        {
            return;
        }
        let Some(above) = self.paused(acts).last().map(|r| r.priority) else {
            return;
        };
        n.above = Some(above);
        if n.room_head.is_some_and(|h| h.prio > above)
            && let Some(cand) = self.cand().0
            && self.fit(cand).is_ok()
        {
            self.pull(n, acts, cand);
        }
    }

    /// Whether the priority room may open for a head of PRIO while the state is a freeze: only beside jobs frozen for
    /// memory that are less important than the head.
    pub(super) fn over_paused(&self, n: &Ctl, prio: crate::model::Priority) -> bool {
        matches!(n.state, State::Freeze { .. })
            && self
                .paused(&[])
                .last()
                .is_some_and(|first| prio > first.priority)
    }

    /// The reclaim of the paused jobs, one step on each event: while free for jobs is under the cache margin, and once
    /// begun up to its band. A step that runs, or one whose effect is not read yet, is waited for; a job whose last step
    /// moved nothing is left alone. The look of a window is what the next one compares with.
    pub(super) fn push_more(&self, n: &mut Ctl, acts: &mut Vec<Action>, window: bool) {
        let f = self.f;
        let paused = self.paused(acts);
        let froze = acts.iter().any(
            |a| matches!(a, Action::Freeze { for_prio: None, reclaim_mib, .. } if *reclaim_mib > 0),
        );
        if froze {
            return;
        }
        if self.mode != Mode::Away || paused.is_empty() {
            n.pause = None;
            return;
        }
        let free = self.held_free();
        let look = n.pause.unwrap_or(PauseLook {
            free_mib: free,
            pushing: false,
        });
        let pushing = self.short() || (look.pushing && free < self.band());
        n.pause = Some(PauseLook {
            free_mib: if window { free } else { look.free_mib },
            pushing,
        });
        if !pushing || f.swap_free_mib == 0 || paused.iter().any(|r| r.push == Push::Runs) {
            return;
        }
        if let Some(r) = paused.iter().find(|r| can_push(r)) {
            let more = (self.band() - free).max(1).unsigned_abs();
            acts.push(Action::Reclaim {
                job: r.job.clone(),
                mib: more.min(STEP_MIB).min(r.need_mib),
            });
        }
    }
}
