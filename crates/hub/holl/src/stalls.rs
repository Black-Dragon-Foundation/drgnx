//! The hub's stall ring: the last stalls of the runtime, as the stall watchdog judged them (`stalls/list`; the Freezes
//! page of the classic views, V9).
//!
//! One store: the ring in this owner's memory. One writer: [`Stalls::transition`], which only the watchdog's thread
//! calls (through the sink it was started with, `eykt::stall::Sink`). Each transition that changes the ring publishes one
//! change on the bus store `stalls`, naming the rows it wrote. No timer: the watchdog's look is the event.
//!
//! The state of a row is [`StallState`]: a stall is `Going` until the watchdog tells its end (`Ended`) or the hub stops
//! (`HubStopped`); a machine's lateness is `Told` (there is nothing to end). Restart story: the ring is memory, so a new
//! hub starts empty, with a new instance on the bus (a subscriber of the old hub resyncs once); a stall that was going
//! when the hub stopped was ended by [`Stalls::stop`].

use std::collections::{BTreeSet, VecDeque};
use std::sync::{Mutex, OnceLock};

use runstav::methods::hub::{Stall, StallKind, StallState, StallsList};

/// The rows the ring keeps: the oldest goes first. A bound of memory, not a policy that adapts.
pub const KEEP: usize = 64;

/// What moves the ring: what the watchdog told, and the hub's stop.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Input {
    /// The watchdog told it at AT_MS (milliseconds since the epoch).
    Told { at_ms: u64, told: eykt::stall::Told },
    /// The hub stops: a stall still going ends as `HubStopped`.
    Stop,
}

#[derive(Default)]
struct Ring {
    /// The last row's id (0: none yet).
    last: u64,
    /// The rows, the oldest first.
    rows: VecDeque<Stall>,
}

impl Ring {
    /// The ring after INPUT, and the ids of the rows it wrote.
    fn step(&mut self, input: Input) -> BTreeSet<u64> {
        let mut wrote = BTreeSet::new();
        match input {
            Input::Told { at_ms, told } => match told {
                eykt::stall::Told::Stall {
                    late_ms,
                    unexplained,
                    owner,
                    line,
                } => {
                    // a new stall while one is going: the old one ended unseen (the watchdog tells one stall at a time)
                    wrote.extend(self.end_going(&StallState::Ended { lasted_ms: 0 }));
                    let kind = if unexplained {
                        StallKind::Unexplained
                    } else {
                        StallKind::Held
                    };
                    wrote.insert(self.push(at_ms, late_ms, kind, owner, line, StallState::Going));
                }
                eykt::stall::Told::Late { late_ms, line } => {
                    wrote.insert(self.push(
                        at_ms,
                        late_ms,
                        StallKind::Machine,
                        "machine".to_string(),
                        line,
                        StallState::Told,
                    ));
                }
                eykt::stall::Told::Ended { lasted_ms } => {
                    wrote.extend(self.end_going(&StallState::Ended { lasted_ms }));
                }
            },
            Input::Stop => wrote.extend(self.end_going(&StallState::HubStopped)),
        }
        wrote
    }

    fn push(
        &mut self,
        at_ms: u64,
        late_ms: u64,
        kind: StallKind,
        owner: String,
        summary: String,
        state: StallState,
    ) -> u64 {
        self.last += 1;
        if self.rows.len() == KEEP {
            self.rows.pop_front();
        }
        self.rows.push_back(Stall {
            id: self.last,
            at_ms,
            late_ms,
            kind,
            owner,
            summary,
            state,
        });
        self.last
    }

    /// Every going row takes END; their ids.
    fn end_going(&mut self, end: &StallState) -> Vec<u64> {
        self.rows
            .iter_mut()
            .filter(|r| r.state == StallState::Going)
            .map(|r| {
                r.state = end.clone();
                r.id
            })
            .collect()
    }
}

/// The owner of the stall ring and of the bus store `stalls`.
#[derive(Default)]
pub struct Stalls {
    ring: Mutex<Ring>,
    /// The bus this ring publishes on, once the hub made it so ([`Stalls::publish_to`]).
    bus: OnceLock<straumr::Volatile>,
}

impl Stalls {
    /// This ring is the owner of `stalls` on BUS from now on: its truth is memory, so INSTANCE is made for this run.
    pub fn publish_to(&self, bus: &straumr::Bus, instance: String) {
        if self
            .bus
            .set(straumr::Volatile::new(bus, "stalls", instance))
            .is_err()
        {
            tracing::warn!("the stall ring publishes on a bus already");
        }
    }

    /// The one writer: INPUT moves the ring, and the rows it wrote are one change on the bus.
    pub fn transition(&self, input: Input) {
        let wrote = saman::lock(&self.ring).step(input);
        if wrote.is_empty() {
            return;
        }
        if let Some(owner) = self.bus.get() {
            owner.transition(straumr::Delta::Stalls {
                ids: wrote.iter().map(u64::to_string).collect(),
            });
        }
    }

    /// The hub stops: a stall still going ends.
    pub fn stop(&self) {
        self.transition(Input::Stop);
    }

    /// `stalls/list`: the rows, the newest first.
    pub fn list(&self) -> StallsList {
        StallsList {
            stalls: saman::lock(&self.ring).rows.iter().rev().cloned().collect(),
        }
    }

    /// The watchdog's sink: each told stall moves this ring, stamped with the wall time.
    pub fn sink(self: &std::sync::Arc<Self>) -> eykt::stall::Sink {
        let me = self.clone();
        std::sync::Arc::new(move |told| {
            let at_ms = (crate::clock::wall_secs() * 1000.0) as u64;
            me.transition(Input::Told { at_ms, told });
        })
    }
}

#[cfg(test)]
mod tests;
