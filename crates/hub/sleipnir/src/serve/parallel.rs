//! What a job that takes part in the jobserver had of parallelism while it ran, for its result (`result.parallel`): the
//! tokens the pool held at each look, a change only; the most `rustc` processes its cgroup ran at a look; how many looks
//! there were. With the `{jobs}` the job was sized with, a proof reads from it whether cargo followed the pool or a `-j`
//! overrode it. A look is a `ready` (an event; no timer). In memory only: a `serve` that restarts starts the count again.

/// The tokens listed at most: a build's pool changes with the budget, which settles in a few steps.
const MAX_TOKENS: usize = 64;

/// One attempt's parallelism so far.
#[derive(Default)]
pub(super) struct Parallel {
    /// `(seconds since the epoch, tokens that exist)` at each look where the tokens differ from the one before.
    tokens: Vec<(u64, u32)>,
    peak_rustc: u32,
    samples: u32,
}

impl Parallel {
    /// A look at AT: the pool held TOTAL tokens and the cgroup ran RUSTC compilers.
    pub(super) fn look(&mut self, at: u64, total: u32, rustc: u32) {
        if self.tokens.last().map(|t| t.1) != Some(total) && self.tokens.len() < MAX_TOKENS {
            self.tokens.push((at, total));
        }
        self.peak_rustc = self.peak_rustc.max(rustc);
        self.samples = self.samples.saturating_add(1);
    }

    /// The `parallel` of a result, with the `{jobs}` the job was sized with.
    pub(super) fn report(&self, jobs: u32) -> serde_json::Value {
        serde_json::json!({
            "tokens": self.tokens.iter().map(|(at, n)| [*at, u64::from(*n)]).collect::<Vec<_>>(),
            "peak_rustc": self.peak_rustc,
            "samples": self.samples,
            "jobs": jobs,
        })
    }
}
