//! The hub's part of the room that it keeps for a waiting job: what a look sees of each runner and of each waiting job,
//! for [`forseti::room::step`], the one writer of [`Core::rooms`], and the log of what changed. Not stored: after a
//! restart of the hub the first look makes it again, and no job starts on a runner before that runner has said a state.

use forseti::room::{self, Change, Event, Kept, Lacks, Seat, Waiter};

use super::*;
use crate::runners::job::phase::FrozenWhy;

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
    fn seats(&self, st: &Core, now: u64) -> BTreeMap<String, Seat> {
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
                let running = st.ours_on(name);
                let ends = running
                    .iter()
                    .map(|j| Self::usual_end(st, j, now))
                    .collect();
                let seat = Seat {
                    frame: rd.state.clone(),
                    pull_mib: r.pull,
                    running,
                    ends,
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

    /// When running job ID usually ends, and the memory it took: none for one that is over its usual time or does not
    /// run (a held one ends when a person or the machine says so).
    fn usual_end(st: &Core, id: &JobId, now: u64) -> (Option<u64>, u64) {
        let Some(on) = st.on.get(&id.0) else {
            return (None, 0);
        };
        let runs = st
            .job(&id.0)
            .is_some_and(|j| matches!(j.phase, Phase::Running { .. }));
        let end = on.since.saturating_add(on.expected_s.max(0.0) as u64);
        ((runs && end > now).then_some(end), on.need_mib)
    }

    /// The rooms after a look at the runners and at WAITERS.
    pub(super) fn look_at_rooms(&self, st: &mut Core, waiters: &[Waiter], now: u64) {
        let seats = self.seats(st, now);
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

    /// `jobs why` for the queued job Q, whose phase says PHASE: the room that is kept for it and the jobs that it waits
    /// for, or what it lacks on a runner where it does not fit even alone. With neither: PHASE.
    pub(super) fn room_words(st: &Core, q: &QJob, phase: String) -> String {
        let id = JobId(q.id.clone());
        let kept = st
            .rooms
            .iter()
            .find_map(|(name, room)| Some((name, room.kept.as_ref().filter(|k| k.job == id)?)));
        if let Some((name, kept)) = kept {
            return Self::kept_words(st, name, kept, phase);
        }
        let passed: Vec<String> = st
            .rooms
            .iter()
            .filter_map(|(name, room)| Some(Self::passed_words(st, name, room.passed.get(&id)?)))
            .collect();
        if passed.is_empty() {
            phase
        } else if passed.len() == st.rooms.len() {
            passed.join(" ")
        } else {
            format!("{phase}. {}", passed.join(" "))
        }
    }

    fn kept_words(st: &Core, name: &str, kept: &Kept, phase: String) -> String {
        let need = kept.claim.need_mib;
        let free = st
            .runners
            .get(name)
            .and_then(|r| r.ready.as_ref())
            .map(|rd| rd.state.free_for_jobs_mib);
        // a room can also wait for the ceiling or for a pull: then the phase says why
        let first = match free {
            Some(free) if i128::from(free) < i128::from(need) => {
                format!("needs {need} MiB of memory; {free} MiB is free for jobs")
            }
            _ => phase,
        };
        let mut text = format!(
            "{first}. Room is kept for it on {name} since {}.",
            jb::render::clock(kept.since_s)
        );
        match kept.opens_s {
            Some(at) => text.push_str(&format!(
                " A job that usually ends before {} can run there in the meantime.",
                jb::render::clock(at)
            )),
            None => text.push_str(
                " When its memory comes free is not known, so no other job takes that memory.",
            ),
        }
        // a job that a person paused goes on only when a person says so: no time limit of it bounds this wait
        let (mut running, mut by_hand) = (Vec::new(), Vec::new());
        for j in st.ours_on(name).iter().filter_map(|j| st.job(&j.0)) {
            match &j.phase {
                Phase::Frozen {
                    why: FrozenWhy::User { by },
                    ..
                } => by_hand.push(format!(
                    " It waits for job {} ({}), which {by} paused. That job goes on only after `jobs resume {}`, so this wait has no time limit.",
                    j.id, j.spec.name, j.id
                )),
                _ => running.push(Self::running_words(st, name, &j)),
            }
        }
        match running.len() {
            0 => {}
            1 => text.push_str(&format!(" It waits for 1 running job: {}.", running[0])),
            n => text.push_str(&format!(
                " It waits for {n} running jobs: {}.",
                running.join(", ")
            )),
        }
        text.extend(by_hand);
        text
    }

    /// A running job that a kept room waits for: its id, its name, and its usual and longest time.
    fn running_words(st: &Core, name: &str, j: &QJob) -> String {
        let mut parts = vec![j.spec.name.clone()];
        let est = st.estimate_on(&j.spec, j.place.sizing.as_ref(), name, j.evictions, false);
        if let Some(usual) = est.wall_p50_s {
            parts.push(format!("usually {:.0} min", (usual / 60.0).ceil()));
        }
        if j.spec.timeout_s > 0 {
            parts.push(format!("at most {} min", j.spec.timeout_s.div_ceil(60)));
        }
        format!("{} ({})", j.id, parts.join(", "))
    }

    fn passed_words(st: &Core, name: &str, lacks: &Lacks) -> String {
        match *lacks {
            Lacks::Memory {
                need_mib,
                free_mib,
                at_s,
            } => {
                let now = st
                    .runners
                    .get(name)
                    .and_then(|r| r.ready.as_ref())
                    .and_then(|rd| rd.state.when_empty);
                // the figure can be too small while jobs run there
                let about = if st.ours_on(name).is_empty() {
                    ""
                } else {
                    "about "
                };
                let now = now.map_or(String::new(), |w| {
                    format!(
                        ", and would have {about}{} MiB now without our jobs",
                        w.free_mib
                    )
                });
                format!(
                    "needs {need_mib} MiB. {name} had {free_mib} MiB for jobs when it was last empty ({}){now}: other programs and the reserve hold the rest. Other jobs go on. It gets its room when that much is there; there is no time limit for this wait.",
                    jb::render::clock(at_s)
                )
            }
            Lacks::Ceiling {
                need_mib,
                ceiling_mib,
            } => format!(
                "needs {need_mib} MiB; the ceiling for one job on {name} is {ceiling_mib} MiB. Other jobs go on. It cannot start there until the ceiling or its need changes."
            ),
            Lacks::Disk { need_mib, free_mib } => format!(
                "needs {need_mib} MiB of disk; {name} has {free_mib} MiB free. Other jobs go on. It cannot start there until the free disk or its need changes."
            ),
        }
    }

    /// After JOB was placed: if it was offered or started, it takes its room, it waits no more, and the rooms are looked
    /// at again with WAITERS, before the next job of this pass.
    pub(super) fn placed_in_room(
        &self,
        st: &mut Core,
        job: &Job,
        waiters: &mut Vec<Waiter>,
        now: u64,
    ) {
        if st
            .job(&job.id.0)
            .is_some_and(|j| matches!(j.phase, Phase::Ready { .. }))
        {
            return;
        }
        self.room_started(st, job, now);
        waiters.retain(|w| w.job != job.id);
        self.look_at_rooms(st, waiters, now);
    }

    /// JOB, which was waiting, was offered or started in this pass: it takes its room.
    fn room_started(&self, st: &mut Core, job: &Job, now: u64) {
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
