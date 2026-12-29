//! Which job to act on (the allocator design, 5.3.5): lowest priority first, then a build or a check of the code before a
//! test job, then the youngest, then the one acted on fewer times. A job near its end waits unless it is the only one, and at
//! a shortage of memory a pause names it too when it holds more than its start was given ([`to_pause`]); a protected job is
//! never named by a kill. A job that holds no memory (admitted, its inputs still on their way) is never named: an act on it
//! gives nothing back.

use crate::model::{JobId, Priority};

use super::{Facts, Knobs, Running, est_mib, start_need};

/// Whether J is near its end: past `near-end` of its median wall time, and not past its p95. After that its history does
/// not say when it ends: a build that starts cold has the median of warm ones, so it may have most of its work left.
fn near_end(j: &Running, k: &Knobs) -> bool {
    j.est.wall_p50_s.is_some_and(|w| {
        let past = j.est.wall_p95_s.is_some_and(|p| j.elapsed_s >= p.max(w));
        j.elapsed_s >= k.near_end * w && !past
    })
}

/// Whether J holds more, with what it has in swap, than the need that a start of it is admitted with: the start rule's own
/// figure ([`start_need`]). A job that is only a little over its usual need stays in the room that it was given.
fn over_start(j: &Running, f: &Facts, k: &Knobs) -> bool {
    j.need_mib + j.swap_mib > start_need(est_mib(&j.est, f), k.cache_margin_mib)
}

/// The jobs that may be acted on, in the order to act. SKIP names jobs to leave out; KILL leaves out the protected
/// jobs too (shed, freeze and the one-job kill; a slow may name them). A frozen job is never a target.
pub(super) fn order<'a>(f: &'a Facts, k: &Knobs, skip: &[JobId], kill: bool) -> Vec<&'a Running> {
    list(
        f,
        skip,
        |r| near_end(r, k),
        |r| r.frozen_since_ms.is_none() && !(kill && r.est.protected),
    )
}

/// The jobs that a freeze for memory may name, in the order to act: those of [`order`], and while the memory is SHORT also
/// a job near its end that holds more than its start was given. A freeze wastes none of its work, and its usual time is
/// mostly the time of smaller runs, which says nothing of its end.
pub(super) fn to_pause<'a>(
    f: &'a Facts,
    k: &Knobs,
    skip: &[JobId],
    short: bool,
) -> Vec<&'a Running> {
    list(
        f,
        skip,
        |r| near_end(r, k) && !(short && over_start(r, f, k)),
        |r| r.frozen_since_ms.is_none() && !r.est.protected,
    )
}

/// The jobs that a shed may end, in the order to act: those of [`order`], and beside them the jobs frozen for a pressure of
/// the machine, which still hold memory. A less important job that is paused ends before a more important one that runs.
pub(super) fn shed<'a>(f: &'a Facts, k: &Knobs, skip: &[JobId]) -> Vec<&'a Running> {
    list(
        f,
        skip,
        |r| near_end(r, k),
        |r| !r.est.protected && (r.frozen_since_ms.is_none() || r.frozen_for.is_none()),
    )
}

/// The jobs of F that PICK takes and that are not in SKIP, in the order to act. One that WAITS says yes to is left out,
/// unless it is alone.
fn list<'a>(
    f: &'a Facts,
    skip: &[JobId],
    waits: impl Fn(&Running) -> bool,
    pick: impl Fn(&Running) -> bool,
) -> Vec<&'a Running> {
    let alone = f.running.len() <= 1;
    let mut v: Vec<&Running> = f
        .running
        .iter()
        .filter(|r| r.need_mib > 0 && pick(r))
        .filter(|r| !skip.contains(&r.job))
        .filter(|r| alone || !waits(r))
        .collect();
    sort(&mut v);
    v
}

/// The candidates of the priority room for a head of PRIO (the priority-room design, 4): running jobs of a lower
/// priority, not frozen, not protected, not near their end (even alone) and not in SKIP (their freeze cooldown), in the
/// order to act. A job whose memory cannot go to swap, one that another can wait for, and one that the user paused give no
/// room.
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
        .filter(|r| r.may_swap && !r.shares_lock && !r.held)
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

/// The jobs of F frozen for a pressure of the machine, in the order to act: they thaw in the reverse of it.
pub(super) fn paused(f: &Facts) -> Vec<&Running> {
    let mut v: Vec<&Running> = f
        .running
        .iter()
        .filter(|r| r.frozen_since_ms.is_some() && r.frozen_for.is_none())
        .collect();
    sort(&mut v);
    v
}

/// The order to act: lowest priority first, then a job that is no test job, then the youngest, then the one acted on
/// fewer times.
fn sort(v: &mut [&Running]) {
    v.sort_by(|a, b| {
        b.priority
            .number()
            .cmp(&a.priority.number())
            .then(a.test_job.cmp(&b.test_job))
            .then(a.elapsed_s.total_cmp(&b.elapsed_s))
            .then(a.acted.cmp(&b.acted))
    });
}
