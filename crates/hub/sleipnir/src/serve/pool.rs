//! What `serve` keeps of each job that takes part in the jobserver, from its admission to its end: one entry per job, one
//! writer (the owner's loop). The pool is one fifo per job (`<root>/jobserver/<job>/pool`), sized from
//! [`forseti::alloc::share`] on every `ready`: the tokens of each job are decided together, from the one budget, so the
//! machine's spare cores go where they finish the check soonest, and the count of tokens a job may hold is known (`serve`
//! wrote it) for its memory cap ([`forseti::alloc::pool_cap`], raised before the tokens).

/// One job of the pool.
pub(super) struct Entry {
    /// The measured unit peaks the job was admitted with, MiB, biggest first.
    pub(super) units: Vec<u64>,
    /// Its cap at admission, MiB: the base of [`forseti::alloc::pool_cap`].
    pub(super) base_mib: u64,
    /// The key's measured parallelism: the most tokens the job can use (none: the machine's cores).
    pub(super) parallel: Option<f64>,
}

impl Entry {
    /// The processes the job may run at once now: its own first and the tokens `serve` wrote to its fifo.
    pub(super) fn parallelism(&self) -> u32 {
        1
    }

    /// A job admitted with UNITS, a cap of BASE_MIB and PARALLEL.
    pub(super) fn admitted(units: Vec<u64>, base_mib: u64, parallel: Option<f64>) -> Entry {
        Entry {
            units,
            base_mib,
            parallel,
        }
    }
}
