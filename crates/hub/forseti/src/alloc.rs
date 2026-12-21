//! The allocation of the pool's tokens (the allocator design, 5.3.4): one pure function from the pool's jobs and the
//! controller's token total to how many tokens (parallel processes) each job holds, so that the check finishes soonest
//! on the cores there are.
//!
//! - **Work-conserving:** no token stays free while a job could use it.
//! - **Bounded:** a job never gets more than its measured parallelism can use.
//! - **Ordered:** spare tokens go by priority, then the job that other jobs wait for (a build before nextest), then the
//!   job that gains most time from one more token.
//!
//! Memory is not a term here: the controller's start rule, slow and shed are the memory guard (5.3.3), never a second
//! gate on tokens. `sleipnir::serve` calls it on every event (a job starts or ends, a `ready`, a new token total) and
//! writes the answer to each job's jobserver. Pure: no I/O, no clock, no state.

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
    /// The most tokens the job can use: the key's measured `par_peak`; none: the total's.
    pub parallel: Option<f64>,
    /// The controller froze it (the allocator design, 5.3.5): it holds no token, not even its first process's.
    pub frozen: bool,
}

/// The answer: the tokens of each job (index by index, its own first process included: at least 1) and the tokens no job
/// could use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shares {
    pub tokens: Vec<u32>,
    pub spare_cores: u32,
}

/// The tokens of each of JOBS from the controller's token TOTAL (each job's own first process included).
pub fn share(jobs: &[PoolJob], total: u32) -> Shares {
    let n = jobs.len();
    // every job that is not frozen keeps its own first process, even when the total is smaller than the jobs; a frozen
    // job holds no token (5.3.5)
    let live = u32::try_from(jobs.iter().filter(|j| !j.frozen).count()).unwrap_or(u32::MAX);
    let mut tokens: Vec<u32> = jobs.iter().map(|j| u32::from(!j.frozen)).collect();
    let mut extras = total.max(live) - live;
    // one token at a time, to the first job in the order that is under its bound: a high-priority job fills first and the
    // rest spills down; the gain of a token falls as the job's own tokens grow
    while extras > 0 {
        let pick = (0..n)
            .filter(|&i| !jobs[i].frozen && tokens[i] < bound(&jobs[i], total))
            .min_by(|&a, &b| order(&jobs[a], tokens[a]).cmp_to(&order(&jobs[b], tokens[b])));
        let Some(i) = pick else { break };
        tokens[i] += 1;
        extras -= 1;
    }
    let used: u32 = tokens.iter().sum();
    Shares {
        spare_cores: total.saturating_sub(used),
        tokens,
    }
}

/// The most tokens JOB can use: its measured parallelism, else the whole TOTAL.
fn bound(job: &PoolJob, total: u32) -> u32 {
    job.parallel
        .map_or(total, |p| p.ceil().max(1.0) as u32)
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
