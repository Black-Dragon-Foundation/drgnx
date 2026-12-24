//! The hub's followed copy of the jobs service's live jobs, and the job ends it is told ([`leidangr::port::live`]).
//! The service is the one writer. With the service away the last set stays, and says that it is old.

use leidangr::port::live::{LiveJob, Set};
use runstav::methods::exec::ExecDone;
use std::sync::Arc;
use tokio::sync::{broadcast, watch};

#[cfg(test)]
mod tests;

/// What the hub hears of job ends: an end, or that ends may be missing (a new link).
#[derive(Clone, Debug)]
pub enum Told {
    Done(ExecDone),
    Gap,
}

pub struct LiveJobs {
    /// The generation of the set that the hub holds, and the sessions that the last change named.
    changed: watch::Sender<u64>,
    ends: broadcast::Sender<Told>,
}

impl LiveJobs {
    pub fn new() -> Arc<LiveJobs> {
        Arc::new(LiveJobs {
            changed: watch::channel(0).0,
            ends: broadcast::channel(256).0,
        })
    }

    /// A link to a new process of the service starts.
    pub fn linked(&self) {}

    /// The link ended: what is held is old until the whole set of the next link.
    pub fn lost(&self) {}

    pub fn set(&self, _set: Set) {}

    pub fn ended(&self, done: ExecDone) {
        saman::delivered(self.ends.send(Told::Done(done)), "live: a job's end");
    }

    /// No whole set of the service's running process is held.
    pub fn away(&self) -> bool {
        false
    }

    /// The live jobs of SESSION, as the service last said them.
    pub fn jobs(&self, _session: &str) -> Vec<LiveJob> {
        Vec::new()
    }

    /// Whether SESSION is to be taken as waiting on a job, for a decision: with the service away, yes.
    pub fn has_jobs(&self, _session: &str) -> bool {
        false
    }

    /// Ready once the set holds GENERATION.
    pub async fn reached(&self, _generation: u64) {}

    /// Moves at each change of the set or of [`LiveJobs::away`].
    pub fn changes(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    /// The ends from now on.
    pub fn ends(&self) -> broadcast::Receiver<Told> {
        self.ends.subscribe()
    }
}
