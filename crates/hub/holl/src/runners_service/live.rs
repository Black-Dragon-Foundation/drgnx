//! What the hub follows of the jobs ([`leidangr::port::live`]): the whole set of the live jobs first on the link, then
//! each session that changed, and each job's end. The job store is the truth; this holds only what was told last.

use super::compose::Inner;
use crate::link::Link;
use leidangr::exec::{JobEvent, Runner};
use leidangr::port::live::{ENDED, LiveJob, SET, SessionJobs, Set};
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use tokio::sync::broadcast::{Receiver, error::RecvError};

type Sessions = BTreeMap<String, Vec<LiveJob>>;

#[derive(Default)]
pub(super) struct Told(Mutex<Last>);

#[derive(Default)]
struct Last {
    generation: u64,
    /// None before the whole set of the link went out.
    sessions: Option<Sessions>,
    /// The hub was told that the runner is down.
    down: bool,
}

impl Told {
    /// Tells the hub what the job store says now, if it is not what the hub was told last, and gives the generation
    /// that the hub has then. A queue that is not open says nothing: an empty set would mean no job runs.
    pub(super) fn sync(&self, link: &Link, runner: &Runner) -> u64 {
        let mut last = saman::lock(&self.0);
        // a runner that is down stays down: the hub is told once, and holds no session back for it
        if runner.down().is_some() {
            if !last.down {
                let set = Set {
                    generation: last.generation + 1,
                    whole: false,
                    sessions: Vec::new(),
                    down: true,
                };
                if link.event(SET, json!(set)) {
                    last.generation += 1;
                    last.down = true;
                } else {
                    tracing::warn!("the hub was not told that the runner is down");
                }
            }
            return last.generation;
        }
        if !runner.is_open() {
            return last.generation;
        }
        let now = runner.live().all();
        let (whole, sessions) = match &last.sessions {
            None => (true, now.iter().map(of).collect()),
            Some(before) => (false, changed(before, &now)),
        };
        if whole || !sessions.is_empty() {
            let set = Set {
                generation: last.generation + 1,
                whole,
                sessions,
                down: false,
            };
            // a set that did not go is told whole at the next sync; its generation is not given out
            if link.event(SET, json!(set)) {
                last.generation += 1;
                last.sessions = Some(now);
            } else {
                tracing::warn!("the hub was not told of the live jobs");
                last.sessions = None;
            }
        }
        last.generation
    }
}

fn of((session, jobs): (&String, &Vec<LiveJob>)) -> SessionJobs {
    SessionJobs {
        session: session.clone(),
        jobs: jobs.clone(),
    }
}

/// The sessions whose jobs differ; a session with no job any more is named with none.
fn changed(before: &Sessions, now: &Sessions) -> Vec<SessionJobs> {
    let gone = before
        .keys()
        .filter(|session| !now.contains_key(*session))
        .map(|session| SessionJobs {
            session: session.clone(),
            jobs: Vec::new(),
        });
    let other = now
        .iter()
        .filter(|(session, jobs)| before.get(*session) != Some(jobs))
        .map(of);
    gone.chain(other).collect()
}

/// Follows the jobs for as long as its task runs. ENDS is taken before the queue opens, so no end is missed.
pub(super) async fn follow(inner: Arc<Inner>, link: Arc<Link>, mut ends: Receiver<JobEvent>) {
    let mut changes = inner.runner.live().follow();
    loop {
        tokio::select! {
            biased;
            end = ends.recv() => match end {
                Ok(JobEvent::Done(done)) => {
                    link.event(ENDED, json!(done));
                }
                Ok(_) => {}
                // the ones that the hub has not taken are told again
                Err(RecvError::Lagged(_)) => {
                    match inner.runner.owed_ends().await {
                        Ok(owed) => {
                            for done in owed {
                                link.event(ENDED, json!(done));
                            }
                        }
                        Err(e) => tracing::error!("the ends that were missed are not told: {e}"),
                    }
                }
                Err(RecvError::Closed) => return,
            },
            _ = changes.next() => {
                inner.told.sync(&link, &inner.runner);
            }
        }
    }
}
