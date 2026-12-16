//! The memory ceiling of a job is automatic (the user, 2026-12-16: "all this max min calculations should be automatic for
//! all steps"). A job's spec carries no stage number for it: `mem_mib.max` is [`AUTO`], and the only hard limit is the
//! machine's room. A key's own figure comes from its rows (`estimate`, `grant`): the grant, the live grow and the `oom`
//! re-run all go up to [`hard`] and not past it. A user's own `mem_mib` on a command stays a reservation as written.

/// A spec whose `mem_mib.max` is this has no maximum of its own: the machine's room is its ceiling.
pub const AUTO: u64 = 0;

/// The most MiB a job with SPEC_MAX_MIB may hold on a machine that gives jobs MACHINE_MIB (none: no figure yet). An
/// [`AUTO`] job takes the machine's room, or no limit where the hub has no figure (the grant then waits for the room it
/// needs, and the live grow stops at the budget); an explicit maximum is the smaller of it and the machine's.
pub fn hard(spec_max_mib: u64, machine_mib: Option<u64>) -> u64 {
    match (spec_max_mib, machine_mib) {
        (AUTO, Some(m)) => m,
        (AUTO, None) => u64::MAX,
        (max, Some(m)) => max.min(m),
        (max, None) => max,
    }
}
