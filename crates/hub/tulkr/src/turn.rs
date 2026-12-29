//! Whose turn it is at one server: one view at a time, a person before the agents. A person who waits stops an agent's
//! turn; that agent waits for the next one and asks again.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use tokio::sync::{Notify, oneshot};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Caller {
    Person,
    Agent,
}

#[derive(Default)]
struct Queue {
    /// Who holds the turn, and what tells it to give it up.
    held: Option<(Caller, Arc<Notify>)>,
    persons: VecDeque<oneshot::Sender<Arc<Notify>>>,
    agents: VecDeque<oneshot::Sender<Arc<Notify>>>,
}

impl Queue {
    /// The turn goes to the next one that still waits: a person before an agent.
    fn pass(&mut self) {
        self.held = None;
        loop {
            let (caller, next) = match self.persons.pop_front() {
                Some(next) => (Caller::Person, next),
                None => match self.agents.pop_front() {
                    Some(next) => (Caller::Agent, next),
                    None => return,
                },
            };
            let stop = Arc::new(Notify::new());
            // one that went away takes no turn
            if next.send(stop.clone()).is_ok() {
                self.held = Some((caller, stop));
                return;
            }
        }
    }
}

#[derive(Clone, Default)]
pub struct Turns(Arc<Mutex<Queue>>);

/// A turn. Dropped, it goes to the next one.
pub struct Turn {
    turns: Turns,
    /// Told when a person waits and this turn is an agent's: [`Turn::stopped`].
    stop: Arc<Notify>,
}

impl Turns {
    /// Waits for a turn of CALLER. `None`: the queue was dropped.
    pub async fn take(&self, caller: Caller) -> Option<Turn> {
        let waits = {
            let mut q = saman::lock(&self.0);
            let (tell, told) = oneshot::channel();
            match caller {
                Caller::Person => {
                    q.persons.push_back(tell);
                    if let Some((Caller::Agent, stop)) = &q.held {
                        stop.notify_one();
                    }
                }
                Caller::Agent => q.agents.push_back(tell),
            }
            if q.held.is_none() {
                q.pass();
            }
            told
        };
        let stop = waits.await.ok()?;
        Some(Turn {
            turns: self.clone(),
            stop,
        })
    }
}

impl Turn {
    /// Ends when a person waits for the server that this agent's turn holds.
    pub async fn stopped(&self) {
        self.stop.notified().await;
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        saman::lock(&self.turns.0).pass();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_question_of_a_person_goes_before_an_agents_turn() {
        saman::block_on_paused(async {
            let turns = Turns::default();
            let first = turns.take(Caller::Agent).await.unwrap();
            let order = Arc::new(Mutex::new(Vec::new()));
            let mut waiting = Vec::new();
            for (name, caller) in [("agent", Caller::Agent), ("person", Caller::Person)] {
                let (turns, order) = (turns.clone(), order.clone());
                waiting.push(crate::clock::spawn("test:turn", async move {
                    let _turn = turns.take(caller).await.unwrap();
                    saman::lock(&order).push(name);
                }));
                // the task is in the queue before the next one
                tokio::task::yield_now().await;
            }
            first.stopped().await;
            drop(first);
            for w in waiting {
                w.await.unwrap();
            }
            assert_eq!(*saman::lock(&order), ["person", "agent"]);
        });
    }
}
