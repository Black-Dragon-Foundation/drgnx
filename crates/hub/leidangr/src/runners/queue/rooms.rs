//! The hub's part of the room that it keeps for a waiting job: what a look sees of each runner and of each waiting job,
//! for [`forseti::room::step`], the one writer of [`Core::rooms`], and the log of what changed. Not stored: after a
//! restart of the hub the first look makes it again, and no job starts on a runner before that runner has said a state.

use forseti::room::{self, Change, Event, Lacks, Seat, Waiter};

use super::*;

impl Queue {
    /// Each job of WAITING with the runners that could take it, in WAITING's order: placement's own rules, with no pull
    /// and no look at a room. A runner that never takes it, holds it for its disk limit, drains for another job or has
    /// not ended its last attempt is none of them.
    pub(super) fn could_take(
        &self,
        st: &Core,
        waiting: &[(Job, Priority)],
        now: u64,
    ) -> Vec<Waiter> {
        waiting
            .iter()
            .filter_map(|(job, priority)| {
                let q = st.job(&job.id.0)?;
                Some(Waiter {
                    job: job.id.clone(),
                    priority: *priority,
                    offers: self.offers_of(st, job, &q, now),
                })
            })
            .collect()
    }

    fn offers_of(&self, st: &Core, job: &Job, q: &QJob, now: u64) -> Vec<room::Offer> {
        if Self::whole_machine_waits(st, job).is_some() {
            return vec![];
        }
        let (cands, off) = self.candidates(st, job, q, None);
        let (need, low) = (q.disk_need_mib(), forseti::disk::hold::low(&job.spec));
        let send = q.place.send.forseti(self.local_takes_jobs(st));
        let ahead = st
            .frozen(q)
            .as_deref()
            .map_or(0, Frozen::commits_not_on_origin);
        let mut offers = vec![];
        for c in cands.iter().filter(|c| st.runners.contains_key(&c.name)) {
            let never = off
                .iter()
                .any(|f| f.machine == c.name && matches!(f.class, Class::Never));
            if never
                || forseti::place::filter(job, c, send, q.place.machines_cell, ahead).is_err()
                || st.drains.get(&c.name).is_some_and(|j| *j != job.id.0)
                || st.attempts.stopping_on(&job.id.0, &c.name).is_some()
            {
                continue;
            }
            let ready = st.runners.get(&c.name).and_then(|r| r.ready.as_ref());
            // the disk limit holds it: free memory there would not start it
            if q.place.forced_by.is_none()
                && ready.is_some_and(|rd| st.disk_limit_wait(job, &c.name, rd).is_some())
            {
                continue;
            }
            let disk_short = ready
                .and_then(|r| r.disk)
                .filter(|d| d.hold(need, low).is_some())
                .map(|d| (need, d.free_mib));
            offers.push(room::Offer {
                runner: c.name.clone(),
                est: st.estimate_on(
                    &job.spec,
                    q.place.sizing.as_ref(),
                    &c.name,
                    q.evictions,
                    !q.oom_grants.is_empty(),
                ),
                min_mib: job.spec.mem_mib.min,
                disk_short,
                end_s: forseti::finish_with(job, c, now, &st.learned, None).expected_s,
            });
        }
        offers
    }

    /// The runners whose room the hub keeps: each that has said a `state` and may be given jobs now.
    fn seats(&self, st: &Core) -> BTreeMap<String, Seat> {
        st.runners
            .iter()
            .filter_map(|(name, r)| {
                let rd = r.ready.as_ref()?;
                let takes = if name == LOCAL {
                    self.local_takes_jobs(st)
                } else {
                    st.state_of(name) == Some(RunnerState::Ready)
                };
                if !takes || r.upgrade.is_some() || self.paused_here(st, name).is_some() {
                    return None;
                }
                let seat = Seat {
                    frame: rd.state.clone(),
                    pull_mib: r.pull,
                    running: st.ours_on(name),
                    // a server has no planned end and no room of its own: its memory counts as another program's
                    in_place: name == LOCAL
                        && st
                            .store
                            .live_arcs()
                            .iter()
                            .any(|j| j.phase.here() && j.room.is_some()),
                };
                Some((name.clone(), seat))
            })
            .collect()
    }

    /// The rooms after a look at the runners and at WAITERS.
    pub(super) fn look_at_rooms(&self, st: &mut Core, waiters: &[Waiter], now: u64) {
        let seats = self.seats(st);
        let event = Event::Look {
            seats: &seats,
            waiters,
        };
        let (rooms, changes) = room::step(&st.rooms, event, now);
        st.rooms = rooms;
        for change in &changes {
            say(change, &seats);
        }
    }

    /// JOB, which was waiting, was offered or started in this pass: it takes its room.
    pub(super) fn room_started(&self, st: &mut Core, job: &Job, now: u64) {
        let Some(q) = st.job(&job.id.0) else { return };
        let on = match q.phase.runner() {
            Some(name) => name.to_string(),
            None if q.phase.here() => LOCAL.to_string(),
            None => return,
        };
        let Some(rd) = st.runners.get(&on).and_then(|r| r.ready.as_ref()) else {
            return;
        };
        let est = st.estimate_on(
            &job.spec,
            q.place.sizing.as_ref(),
            &on,
            q.evictions,
            !q.oom_grants.is_empty(),
        );
        let event = Event::Started {
            runner: &on,
            job: &job.id,
            claim: forseti::control::claim(&est, job.spec.mem_mib.min, &rd.state),
        };
        let (rooms, changes) = room::step(&st.rooms, event, now);
        st.rooms = rooms;
        for change in &changes {
            say(change, &BTreeMap::new());
        }
    }
}

impl Core {
    /// The jobs of ours on runner NAME: those placed on it, and, on this machine, those that act in place here.
    pub(super) fn ours_on(&self, name: &str) -> Vec<JobId> {
        self.store
            .live_arcs()
            .iter()
            .filter(|j| {
                j.phase.runner() == Some(name)
                    || name == LOCAL && j.phase.here() && j.room.is_some()
            })
            .map(|j| JobId(j.id.clone()))
            .collect()
    }
}

/// The log's line for CHANGE; SEATS: the runners of the look that made it.
fn say(change: &Change, seats: &BTreeMap<String, Seat>) {
    match change {
        Change::Kept { runner, job } => {
            tracing::info!("runners: {runner} keeps its room for job {}", job.0)
        }
        Change::Opened { runner, job } => {
            tracing::info!("runners: {runner} keeps no room for job {} any more", job.0)
        }
        Change::Passed { runner, job, lacks } => match lacks {
            Lacks::Memory {
                need_mib, free_mib, ..
            } => tracing::info!(
                "runners: job {} is passed on {runner}: it needs {need_mib} MiB, and {free_mib} MiB were free for jobs with none of ours there",
                job.0
            ),
            Lacks::Ceiling {
                need_mib,
                ceiling_mib,
            } => tracing::info!(
                "runners: job {} is passed on {runner}: it needs {need_mib} MiB, over the ceiling of {ceiling_mib} MiB",
                job.0
            ),
            Lacks::Disk { need_mib, free_mib } => tracing::info!(
                "runners: job {} is passed on {runner}: it needs {need_mib} MiB of disk, and {free_mib} MiB are free",
                job.0
            ),
        },
        Change::Back { runner, job } => {
            let free = seats
                .get(runner)
                .and_then(|s| s.frame.when_empty)
                .map_or(0, |w| w.free_mib);
            tracing::info!(
                "runners: job {} can get room on {runner} again: {free} MiB are free for jobs with none of ours there",
                job.0
            )
        }
    }
}
