//! The allocation of the pool's tokens (the runners-repair ledger, "F2 design: the allocation objective"): one pure function
//! from the pool's jobs and the machine's room to how many tokens (parallel processes) each job holds, so that the check
//! finishes soonest on the resources there are.
//!
//! - **Work-conserving:** no core and no unit of memory stays free while a job could use it.
//! - **Bounded:** a job never gets more than its measured parallelism can use.
//! - **Ordered:** spare capacity goes by priority, then the job that other jobs wait for (a build before nextest), then the
//!   job that gains most time from one more token.
//!
//! `sleipnir::serve` calls it on every event (a job starts or ends, a `ready`, a told parallelism) and applies the answer:
//! the caps first ([`pool_cap`]), then the tokens. Pure: no I/O, no clock, no state.

use crate::model::Priority;

/// One job of the pool.
#[derive(Clone, Debug, PartialEq)]
pub struct PoolJob {
    pub id: String,
    pub priority: Priority,
    /// The jobs that wait for this one, transitively (a build before nextest and conformance).
    pub dependents: u32,
    /// The expected wall time left, seconds (history: the key's expected time less its elapsed).
    pub remaining_s: f64,
    /// The most tokens the job can use: the key's measured `parallel` (already with its margin), none: the machine's.
    pub parallel: Option<f64>,
    /// The memory one more token of this job takes, MiB (its unit peak).
    pub unit_mib: u64,
}

/// What the pool may give.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Room {
    /// The cores for all the pool's jobs together, each job's own first process included.
    pub cores: u32,
    /// The memory the pool's extra tokens may take together, MiB.
    pub mem_mib: u64,
    /// The cores a waiting P1 or P2 job needs: tokens are left for it first.
    pub waiting_p12_cores: u32,
}

/// The answer: the tokens of each job (index by index, its own first process included: at least 1) and what no job could
/// use, for an admission.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shares {
    pub tokens: Vec<u32>,
    pub spare_cores: u32,
    pub spare_mib: u64,
}

/// The tokens of each of JOBS in ROOM.
pub fn share(jobs: &[PoolJob], room: &Room) -> Shares {
    let n = jobs.len();
    let cores = room.cores.saturating_sub(room.waiting_p12_cores);
    // every job keeps its own first process, even when the room is smaller than the jobs
    let total = cores.max(u32::try_from(n).unwrap_or(u32::MAX));
    let mut tokens = vec![1u32; n];
    let mut extras = total - u32::try_from(n).unwrap_or(u32::MAX);
    let mut mem = room.mem_mib;
    // one token at a time, to the first job in the order that is under its bound and can afford it: a high-priority job
    // fills first and the rest spills down; the gain of a token falls as the job's own tokens grow
    while extras > 0 {
        let pick = (0..n)
            .filter(|&i| tokens[i] < bound(&jobs[i], room) && jobs[i].unit_mib <= mem)
            .min_by(|&a, &b| order(&jobs[a], tokens[a]).cmp_to(&order(&jobs[b], tokens[b])));
        let Some(i) = pick else { break };
        tokens[i] += 1;
        mem -= jobs[i].unit_mib;
        extras -= 1;
    }
    let used: u32 = tokens.iter().sum();
    Shares {
        spare_cores: cores.saturating_sub(used),
        spare_mib: mem,
        tokens,
    }
}

/// The most tokens JOB can use: its measured parallelism, else the machine's cores.
fn bound(job: &PoolJob, room: &Room) -> u32 {
    job.parallel
        .map_or(room.cores, |p| p.ceil().max(1.0) as u32)
        .max(1)
}

/// The key of the order for one more token of a job that holds TOKENS now: priority, then the jobs that wait for it, then
/// the time that one more token saves.
struct Key {
    priority: u8,
    dependents: u32,
    gain: f64,
}

fn order(job: &PoolJob, tokens: u32) -> Key {
    let n = f64::from(tokens.max(1));
    Key {
        priority: job.priority.number(),
        dependents: job.dependents,
        gain: job.remaining_s * (1.0 / n - 1.0 / (n + 1.0)),
    }
}

impl Key {
    /// Less is first.
    fn cmp_to(&self, o: &Key) -> std::cmp::Ordering {
        self.priority
            .cmp(&o.priority)
            .then(o.dependents.cmp(&self.dependents))
            .then(o.gain.total_cmp(&self.gain))
    }
}

/// The memory room for caps, MiB: what the budget has free (BUDGET_MIB, a negative one is none) and the HELD_MIB the jobs in
/// question hold beyond their use already (their own reservation counts as their own). The ONE computation of this number:
/// [`share`] gets its room from it with the whole pool's held memory, and a job's cap raise is checked against it with that
/// job's own held memory, at the choice and again under the admission lock.
pub fn room_mib(budget_mib: i64, held_mib: u64) -> u64 {
    u64::try_from(budget_mib)
        .unwrap_or(0)
        .saturating_add(held_mib)
}

/// The pool's memory room MEM_MIB after the jobs that wait for room (NEEDS, MiB each, from the room's refusals). A waiting job
/// is work the machine does not run: the running jobs give memory back for it, smallest need first, as many as the room
/// covers; a need the room cannot cover whole is left out (no giving back for a job that still could not start).
pub fn after_waiting(mem_mib: u64, needs: &[u64]) -> u64 {
    let mut sorted = needs.to_vec();
    sorted.sort_unstable();
    let mut left = mem_mib;
    for need in sorted {
        match left.checked_sub(need) {
            Some(rest) => left = rest,
            None => break,
        }
    }
    left
}

/// The memory cap of a pool job that may hold TOKENS tokens: its base grant, plus the biggest UNITS (`grant::top_sum`) for
/// the tokens beyond its first, never over HARD (the machine's room) and never under the base. One number for the pool
/// and the cap: the cap is raised before the tokens reach the job, so a burst of processes never passes it.
pub fn pool_cap(
    base_mib: u64,
    tokens: u32,
    units: &[(String, u64)],
    unit_mib: u64,
    hard_mib: u64,
) -> u64 {
    let extra = crate::grant::top_sum(units, tokens.saturating_sub(1), unit_mib);
    base_mib.saturating_add(extra).min(hard_mib).max(base_mib)
}
