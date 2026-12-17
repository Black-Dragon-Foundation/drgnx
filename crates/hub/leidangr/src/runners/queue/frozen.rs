//! A job a runner's ladder froze for other programs' memory load (job-sizing design §5.5, "Other programs' load"): it
//! goes on another runner when that runner has room, on the runner's own event (its `ready`, which says how much room it
//! has; a `room` frame changes no figure read here), never on a timer.

use super::*;
use crate::runners::job::phase::FrozenWhy;

/// A runner that the attempt after attempt AFTER tries first ([`Placement::try_first`]): a preference, never a pin. It
/// holds only while the job's attempt is still AFTER, so the placing of the next attempt ends it with no write, and a
/// runner that can't take the job (down, refused, full) leaves the job free to go where it may (audit finding 6).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TryFirst {
    pub runner: String,
    pub after: u32,
}

impl Queue {
    /// What this machine's ladder decided at one look (LOOKED): the jobs to stop go to T's evictions, the jobs it proposes
    /// to freeze are frozen by the store's writer, and the jobs frozen here go on when its reading is calm.
    pub(super) fn apply_local_ladder(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        looked: crate::runners::local::LocalLadder,
        now: u64,
        t: &mut Ticked,
    ) {
        for id in looked.evict {
            if !t.evict.contains(&id) {
                t.evict.push(id);
            }
        }
        self.freeze_here(b, st, looked.freeze, now, &mut t.outcomes);
        self.thaw_here(b, st, looked.reading, now, &mut t.outcomes);
    }

    /// The jobs the store holds frozen on this machine.
    pub(super) fn frozen_here(st: &Core) -> std::collections::BTreeSet<String> {
        st.store
            .live_arcs()
            .into_iter()
            .filter(|j| {
                matches!(
                    j.phase,
                    Phase::Frozen {
                        site: Site::Local,
                        ..
                    }
                )
            })
            .map(|j| j.id.clone())
            .collect()
    }

    /// This machine's ladder proposed to freeze FREEZE (each with the numbers it read): each that runs here is frozen by
    /// the store's writer, its time box ending at its start plus its limit; its effect freezes the unit.
    pub(super) fn freeze_here(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        freeze: Vec<(String, FrozenWhy)>,
        now: u64,
        out: &mut Vec<Outcome>,
    ) {
        for (id, why) in freeze {
            let Some(j) = st.store.get(&id) else {
                continue;
            };
            // the box counts from the process's start (the store's `proc.at`), from now when it has none yet
            let started = j.proc.as_ref().map_or(now, |p| p.at as u64);
            let deadline = started.saturating_add(j.spec.timeout_s);
            let fx = st.apply(&id, jb::Event::Froze { why, deadline }, now);
            self.carry(b, st, fx, None, now, out);
        }
    }

    /// The jobs frozen here go on when this machine's look READING (available memory and the floor) shows it calm, the
    /// settle having passed ([`forseti::ladder::thaw_due`]).
    pub(super) fn thaw_here(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        reading: Option<(u64, u64)>,
        now: u64,
        out: &mut Vec<Outcome>,
    ) {
        let Some((available, floor)) = reading else {
            return;
        };
        let frozen: Vec<(String, u64)> = st
            .store
            .live_arcs()
            .into_iter()
            .filter_map(|j| match &j.phase {
                Phase::Frozen {
                    site: Site::Local,
                    since,
                    why: FrozenWhy::ExternalLoad { .. },
                    ..
                } => Some((j.id.clone(), *since)),
                _ => None,
            })
            .collect();
        for (id, since) in frozen {
            let Some(q) = st.job(&id) else {
                continue;
            };
            let settle = st
                .basis_on(&q.spec, q.place.sizing.as_ref(), LOCAL, q.evictions)
                .settings
                .danger_settle_s;
            if forseti::ladder::thaw_due(since, now, settle, available, floor) {
                let fx = st.apply(&id, jb::Event::Thawed, now);
                self.carry(b, st, fx, None, now, out);
            }
        }
    }

    /// Every job the store holds frozen on RUNNER, whose `ready` has just arrived and shows the memory calm again, the
    /// settle having passed since it was frozen ([`forseti::ladder::thaw_due`]): the store's writer lets it go on
    /// (`Event::Thawed`), and the effect tells the runner with a `thaw` frame. The one wake source is that `ready` (a fresh
    /// reading; a stored one from before the freeze must never thaw a job), so there is no timer of its own.
    pub(super) fn thaw_frozen(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        on_runner: &str,
        now: u64,
        out: &mut Vec<Outcome>,
    ) {
        let frozen: Vec<(String, String, u64, u64)> = st
            .store
            .live_arcs()
            .into_iter()
            .filter_map(|j| match &j.phase {
                Phase::Frozen {
                    site: Site::Runner(on),
                    since,
                    why: FrozenWhy::ExternalLoad { floor_mib, .. },
                    ..
                } if on == on_runner => Some((j.id.clone(), on.clone(), *since, *floor_mib)),
                _ => None,
            })
            .collect();
        for (id, runner, since, floor_mib) in frozen {
            let Some(available) = st
                .runners
                .get(&runner)
                .and_then(|r| r.ready.as_ref())
                .map(|r| r.available_mib)
            else {
                continue;
            };
            let Some(q) = st.job(&id) else {
                continue;
            };
            let settle = st
                .basis_on(&q.spec, q.place.sizing.as_ref(), &runner, q.evictions)
                .settings
                .danger_settle_s;
            if forseti::ladder::thaw_due(since, now, settle, available, floor_mib) {
                let fx = st.apply(&id, jb::Event::Thawed, now);
                self.carry(b, st, fx, None, now, out);
            }
        }
    }

    /// Every job the store holds frozen on a runner that another runner has room for: its attempt there is
    /// cancelled and the job goes back to the queue pinned to the runner that has room (`forseti::ladder::moves`). A runner
    /// takes it only if it may (`refusal_on`: trust, accept, OS, features). What ended comes back as outcomes into OUT.
    pub(super) fn move_frozen(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        now: u64,
        out: &mut Vec<Outcome>,
    ) {
        // the room of every runner that is up and has said how much it has, MiB
        let mut room: Vec<(String, u64)> = st
            .runners
            .iter()
            .filter(|(_, r)| r.up())
            .filter_map(|(n, r)| {
                let free = r.ready.as_ref()?.budget.mem_mib;
                Some((n.clone(), free.max(0) as u64))
            })
            .collect();
        room.sort();
        // the job store's `Frozen` phase is the one truth of what is frozen where
        let frozen: Vec<(String, String)> = st
            .store
            .live_arcs()
            .into_iter()
            .filter_map(|j| match &j.phase {
                Phase::Frozen {
                    site: Site::Runner(from),
                    why: FrozenWhy::ExternalLoad { .. },
                    ..
                } => Some((from.clone(), j.id.clone())),
                _ => None,
            })
            .collect();
        for (from, id) in frozen {
            // the job is still on the runner that froze it
            let Some(on) = st.on.get(&id).filter(|o| o.machine == from) else {
                continue;
            };
            let wanted = forseti::ladder::Frozen {
                job: JobId(id.clone()),
                reserve_mib: st.held_mib(&id, on),
            };
            let elsewhere: Vec<(String, u64)> =
                room.iter().filter(|(n, _)| *n != from).cloned().collect();
            let Some((_, to)) = forseti::ladder::moves(&[wanted], &elsewhere).pop() else {
                continue;
            };
            let target = Machine::Runner(to.clone());
            let Some(q) = st.job(&id) else {
                continue;
            };
            if q.phase.runner().is_none()
                || matches!(q.phase, Phase::Stopping { .. })
                || self.refusal_on(st, &q, &target).is_some()
            {
                continue;
            }
            // the runner is the next attempt's first try, never the job's pin (audit finding 6)
            let attempt = q.attempt;
            let first = TryFirst {
                runner: to.clone(),
                after: attempt,
            };
            if let Err(e) = st.store.edit(&id, |j| j.place.try_first = Some(first)) {
                tracing::warn!("runners: {id}: not moved off {from}: {}", e.message());
                continue;
            }
            // its reservation is taken from the room it goes to, for the next job of this look
            if let Some(r) = room.iter_mut().find(|(n, _)| *n == to) {
                r.1 =
                    r.1.saturating_sub(st.on.get(&id).map_or(0, |o| st.held_mib(&id, o)));
            }
            let effects = st.attempts.step(
                now,
                AEvent::Move {
                    job: id.clone(),
                    reason: attempts::MOVED_FROZEN,
                },
            );
            self.apply(b, st, effects, now, out);
            st.ask_place();
        }
    }
}
