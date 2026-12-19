//! Which job to act on (the allocator design, 5.3.5): lowest priority first, then the youngest, then the one acted on
//! fewer times. A job near its end waits unless it is the only one; a protected job is never named by a kill.

use crate::model::JobId;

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
        .filter(|r| r.frozen_since_ms.is_none())
        .filter(|r| !skip.contains(&r.job))
        .filter(|r| !(kill && r.est.protected))
        .filter(|r| alone || !near_end(r, k))
        .collect();
    v.sort_by(|a, b| {
        b.priority
            .number()
            .cmp(&a.priority.number())
            .then(a.elapsed_s.total_cmp(&b.elapsed_s))
            .then(a.acted.cmp(&b.acted))
    });
    v
}
