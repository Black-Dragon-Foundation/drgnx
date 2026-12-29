//! The hub's followed copy of the jobs service's live jobs, and the job ends it is told ([`leidangr::port::live`]).
//! The service is the one writer. With the service away the last set stays, and says that it is old.

use leidangr::port::live::{LiveJob, Set};
use runstav::methods::exec::ExecDone;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use tokio::sync::{broadcast, watch};

#[cfg(test)]
mod tests;

/// What the hub hears of job ends: an end, or that ends may be missing (a new link).
#[derive(Clone, Debug)]
pub enum Told {
    Done(ExecDone),
    Gap,
}

#[derive(Default)]
struct State {
    /// The set of the running process of the service is held whole.
    whole: bool,
    /// The supervisor has the service as down for good.
    service_down: bool,
    /// The running process of the service says that its runner is down.
    runner_down: bool,
    generation: u64,
    /// The links that ended.
    ended: u64,
    sessions: BTreeMap<String, Vec<LiveJob>>,
}

impl State {
    fn known_down(&self) -> bool {
        self.service_down || self.runner_down
    }
}

pub struct LiveJobs {
    state: Mutex<State>,
    /// Moves at each change of the state.
    changed: watch::Sender<u64>,
    ends: broadcast::Sender<Told>,
}

impl LiveJobs {
    pub fn new() -> Arc<LiveJobs> {
        Arc::new(LiveJobs {
            state: Mutex::default(),
            changed: watch::channel(0).0,
            ends: broadcast::channel(256).0,
        })
    }

    fn change(&self, apply: impl FnOnce(&mut State)) {
        apply(&mut saman::lock(&self.state));
        self.changed.send_modify(|n| *n += 1);
    }

    /// A link to a new process of the service starts: its generations count from none, and what is held is old until
    /// its whole set.
    pub fn linked(&self) {
        self.change(|s| {
            s.whole = false;
            s.runner_down = false;
            s.generation = 0;
        });
    }

    /// The new process takes calls: ends may be missing since the last link.
    pub fn gap(&self) {
        saman::delivered(self.ends.send(Told::Gap), "live: a gap in the ends");
    }

    /// The link ended: what is held is old until the whole set of the next link.
    pub fn lost(&self) {
        self.change(|s| {
            s.whole = false;
            s.ended += 1;
        });
    }

    /// Whether the supervisor has the service as down for good.
    pub fn service_down(&self, down: bool) {
        if saman::lock(&self.state).service_down != down {
            self.change(|s| s.service_down = down);
        }
    }

    pub fn set(&self, set: Set) {
        self.change(|s| {
            if set.down {
                // what was said last stays for display; no set of this process comes
                s.whole = false;
                s.runner_down = true;
                s.generation = set.generation;
                return;
            }
            if set.whole {
                s.sessions.clear();
                s.whole = true;
            } else if !s.whole {
                tracing::warn!("a part of the live jobs before the whole set of its link");
                return;
            }
            s.generation = set.generation;
            for of in set.sessions {
                if of.jobs.is_empty() {
                    s.sessions.remove(&of.session);
                } else {
                    s.sessions.insert(of.session, of.jobs);
                }
            }
        });
    }

    pub fn ended(&self, done: ExecDone) {
        saman::delivered(self.ends.send(Told::Done(done)), "live: a job's end");
    }

    /// No whole set of the service's running process is held.
    pub fn away(&self) -> bool {
        !saman::lock(&self.state).whole
    }

    /// The live jobs of SESSION, as the service last said them.
    pub fn jobs(&self, session: &str) -> Vec<LiveJob> {
        let state = saman::lock(&self.state);
        state.sessions.get(session).cloned().unwrap_or_default()
    }

    /// Whether SESSION is to be taken as waiting on a job, for a decision. With the service away for a short time,
    /// yes: no session is taken as idle. With the service or its runner known to be down, no: none of its jobs will be
    /// told, and a session is not held back for them.
    pub fn has_jobs(&self, session: &str) -> bool {
        let state = saman::lock(&self.state);
        !state.known_down() && (!state.whole || state.sessions.contains_key(session))
    }

    /// Ready once the set holds GENERATION, or the link ended: no later set of that process comes. Ready at once while
    /// the service or its runner is known to be down.
    pub async fn reached(&self, generation: u64) {
        let mut changed = self.changed.subscribe();
        let at = saman::lock(&self.state).ended;
        loop {
            {
                let state = saman::lock(&self.state);
                if state.ended != at
                    || state.known_down()
                    || state.whole && state.generation >= generation
                {
                    return;
                }
            }
            if changed.changed().await.is_err() {
                return;
            }
        }
    }

    /// Moves at each change of the set or of [`LiveJobs::away`].
    pub fn changes(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    /// The ends from now on.
    pub fn ends(&self) -> broadcast::Receiver<Told> {
        self.ends.subscribe()
    }
}
