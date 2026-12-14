//! A job a runner's ladder froze for other programs' memory load (job-sizing design §5.5, "Other programs' load"): it
//! goes on another runner when that runner has room, on the runner's own event (its `ready`, which says how much room it
//! has; a `room` frame changes no figure read here), never on a timer.

use super::*;

impl Queue {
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
            .live()
            .into_iter()
            .filter_map(|j| match &j.phase {
                Phase::Frozen {
                    site: Site::Runner(from),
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
                reserve_mib: on.reserve_mib,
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
            if let Err(e) = st.store.edit(&id, |j| j.place.machine = target) {
                tracing::warn!("runners: {id}: not moved off {from}: {}", e.message());
                continue;
            }
            // its reservation is taken from the room it goes to, for the next job of this look
            if let Some(r) = room.iter_mut().find(|(n, _)| *n == to) {
                r.1 =
                    r.1.saturating_sub(st.on.get(&id).map_or(0, |o| o.reserve_mib));
            }
            let effects = st.attempts.step(
                now,
                AEvent::Move {
                    job: id.clone(),
                    reason: attempts::MOVED_FROZEN,
                },
            );
            self.apply(b, st, effects, now, out);
            self.wake_tick();
        }
    }
}
