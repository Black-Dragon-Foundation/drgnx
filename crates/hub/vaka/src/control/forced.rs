//! The forced end: what the control thread does when a stop or a restart was asked for and the hub did not end in time
//! (its runtime is blocked, so the orderly stop in `server::run` cannot run).
//!
//! In this order, each step bounded, none of them on the runtime:
//! 1. every store thread is asked to close ([`Drain`]) and waited for, [`DRAIN_WITHIN`] in total: each writes what is
//!    queued to it first, so no queued write is lost;
//! 2. every process group the hub started (`draugr::groups`) is ended (`draugr::reap_blocking`): a job never outlives
//!    the hub that holds its sandbox;
//! 3. the process ends with 75 (restart) or 0. `drgnx-term` workers are not in the registry: they live on and the next
//!    hub adopts them.

use std::time::Duration;

/// How long the forced end waits for all the store threads together.
pub const DRAIN_WITHIN: Duration = Duration::from_secs(5);

/// The time a stop gets before it is forced.
pub const STOP_WITHIN: Duration = Duration::from_secs(10);

/// One store thread the forced end drains: its stopper asks it to close, and waits for its end signal.
pub struct Drain {
    pub name: &'static str,
    pub stopper: urdr::Stopper,
}

/// Ask every thread of DRAINS to end, then wait for their end signals, at most WITHIN together: the names of those that
/// did not end. A stuck thread uses up the time of those after it, but not their ask: each of them is still named only if
/// it has not ended by then.
pub fn drain(b: &saman::Blocking, drains: &[Drain], within: Duration) -> Vec<&'static str> {
    let begun = stund::real::instant();
    for d in drains {
        d.stopper.ask();
    }
    drains
        .iter()
        .filter(|d| {
            let left = within.saturating_sub(begun.elapsed());
            !d.stopper.wait_ended(b, left)
        })
        .map(|d| d.name)
        .collect()
}

/// The groups the forced end ends: the hub's children. A job's process outlives the hub on purpose (the next hub's job
/// store adopts it), so it is not among them.
pub(crate) fn groups_to_end(b: &saman::Blocking) -> Vec<draugr::Record> {
    draugr::groups::live_of(b, draugr::groups::Owner::Hub)
}

/// The whole forced end: drains, groups, then the process ends. RESTART: exit 75, else 0.
pub fn end(b: &saman::Blocking, drains: &[Drain], restart: bool, log: &super::Log) -> ! {
    log.warn("the hub did not stop in time: the forced end".into());
    let open = drain(b, drains, DRAIN_WITHIN);
    for name in &open {
        log.error(format!(
            "the forced end left {name} still stopping: its queued writes may be lost"
        ));
    }
    let groups = groups_to_end(b);
    let outcomes = draugr::reap_blocking(b, &groups, &draugr::RealSignaller);
    for (g, o) in groups.iter().zip(&outcomes) {
        log.warn(format!(
            "the forced end ended the process group of pid {:?}: {o:?}",
            g.pid
        ));
    }
    // what was said is written before the process ends: the control log thread has passed every line on, and the file's
    // worker has written them (both waits are for their events; their bound only holds a disk that does not answer)
    log.drain(b);
    annall::end(b, if restart { 75 } else { 0 });
}
