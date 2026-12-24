//! Which job to act on (the allocator design, 5.3.5): lowest priority first, then the youngest, then the one acted on
//! fewer times. A job near its end waits unless it is the only one; a protected job is never named by a kill. A job that
//! holds no memory (admitted, its inputs still on their way) is never named: an act on it gives nothing back.

use crate::model::{JobId, Priority};

use super::{Facts, Knobs, Running};

/// Whether J is within `near-end` of its median wall time.
fn near_end(j: &Running, k: &Knobs) -> bool {
    j.est
        .wall_p50_s
        .is_some_and(|w| j.elapsed_s >= k.near_end * w)
}

/// The jobs that may be acted on, in the order to act. SKIP names jobs to leave out; KILL leaves out the protected
/// jobs too (shed, freeze and the one-job kill; a slow may name them). A frozen job is never a target.
pub(super) fn order<'a>(f: &'a Facts, k: &Knobs, skip: &[JobId], kill: bool) -> Vec<&'a Running> {
    let alone = f.running.len() <= 1;
    let mut v: Vec<&Running> = f
        .running
        .iter()
        .filter(|r| r.frozen_since_ms.is_none() && r.need_mib > 0)
        .filter(|r| !skip.contains(&r.job))
        .filter(|r| !(kill && r.est.protected))
        .filter(|r| alone || !near_end(r, k))
        .collect();
    sort(&mut v);
    v
}

/// The candidates of the priority room for a head of PRIO (the priority-room design, 4): running jobs of a lower
/// priority, not frozen, not protected, not near their end (even alone) and not in SKIP (their freeze cooldown), in the
/// order to act.
pub(super) fn room<'a>(
    f: &'a Facts,
    k: &Knobs,
    prio: Priority,
    skip: &[JobId],
) -> Vec<&'a Running> {
    let mut v: Vec<&Running> = f
        .running
        .iter()
        .filter(|r| r.frozen_since_ms.is_none() && r.need_mib > 0 && r.priority < prio)
        .filter(|r| !r.est.protected && !near_end(r, k) && !skip.contains(&r.job))
        .collect();
    sort(&mut v);
    v
}

/// The priority-frozen jobs of F in the reverse of the order to act: the one frozen last thaws first (the priority-room
/// design, 5).
pub(super) fn thaw_order(f: &Facts) -> Vec<&Running> {
    let mut v: Vec<&Running> = f
        .running
        .iter()
        .filter(|r| r.frozen_since_ms.is_some() && r.frozen_for.is_some())
        .collect();
    sort(&mut v);
    v.reverse();
    v
}

/// The order to act: lowest priority first, then the youngest, then the one acted on fewer times.
fn sort(v: &mut [&Running]) {
    v.sort_by(|a, b| {
        b.priority
            .number()
            .cmp(&a.priority.number())
            .then(a.elapsed_s.total_cmp(&b.elapsed_s))
            .then(a.acted.cmp(&b.acted))
    });
}
