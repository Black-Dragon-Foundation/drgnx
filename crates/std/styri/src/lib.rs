//! styri (*stýri*, the rudder, the steering oar): the shape every control loop takes
//! (docs/develop/standards/control-loops.md).
//!
//! An adaptive operation is a control loop: one look makes the [`Loop::Facts`], one pure [`Loop::step`] gives the new
//! state and a list of [`Decision`]s, one owner commits the state, one executor does the actions (act, check, then
//! record), and each decision carries its typed [`Reason`] for the loop's view (`jobs why` for a runner loop). This
//! crate holds the shared types only. It is pure: no clock, no file, no lock; time comes in as `u64` ms in the facts or
//! the event.

use serde::{Deserialize, Serialize};

/// Why a loop decided what it did: a typed value with the numbers that made it, never free text.
pub trait Reason {
    /// A short stable code, for logs and tests (`over`, `quiet`).
    fn code(&self) -> &'static str;
    /// The reason in words, for the user (`the disk's IO full share is 45.0 %, over its target 30.0 %`).
    fn words(&self) -> String;
}

/// One action of a loop with the reason for it. [`Decision::new`] is the only way to make one, and it takes both: an
/// action with no reason does not compile.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Decision<A, R> {
    action: A,
    reason: R,
}

impl<A, R: Reason> Decision<A, R> {
    pub fn new(action: A, reason: R) -> Decision<A, R> {
        Decision { action, reason }
    }

    pub fn action(&self) -> &A {
        &self.action
    }

    pub fn reason(&self) -> &R {
        &self.reason
    }

    /// The action and its reason, for the executor and the trace.
    pub fn into_parts(self) -> (A, R) {
        (self.action, self.reason)
    }
}

/// A control loop's pure part. The owner holds the [`Loop::State`] and is its one writer: on each event it reads every
/// signal once into the facts, calls `step`, commits the state it gives and hands each decision to its executor.
pub trait Loop {
    type State;
    type Facts;
    type Event;
    type Action;
    type Reason: Reason;
    /// The levels at which the loop holds the system (one table, the only store of those levels).
    type Targets;
    /// The loop's limits, steps and caps: one snapshot of its settings for each event.
    type Settings;

    /// The new state and the decisions for event E on facts F. Pure: no clock, file, socket, lock or `async`.
    fn step(
        state: &Self::State,
        facts: &Self::Facts,
        event: &Self::Event,
        targets: &Self::Targets,
        settings: &Self::Settings,
    ) -> Stepped<Self>;
}

/// What [`Loop::step`] of loop L gives: its new state and its decisions.
pub type Stepped<L> = (
    <L as Loop>::State,
    Vec<Decision<<L as Loop>::Action, <L as Loop>::Reason>>,
);

/// A threshold with two levels, so a loop does not flap between two states at one level: the loop moves in when the
/// value passes `enter` and moves out only when it passes `leave`. Where `enter` is under `leave`, the band is on the
/// low side (in while the value is low: a quiet disk); where it is over, on the high side (in while the value is high: a
/// pressure). There is no band of one level.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "Levels", into = "Levels")]
pub struct Band {
    enter: f64,
    leave: f64,
}

/// A [`Band`]'s two levels as a setting holds them.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Levels {
    pub enter: f64,
    pub leave: f64,
}

impl Band {
    /// The band from ENTER to LEAVE; refused where they are the same or not numbers (a band of one level flaps).
    pub fn new(enter: f64, leave: f64) -> villa::Result<Band> {
        if enter.is_nan() || leave.is_nan() || enter == leave {
            return Err(villa::Error::new(
                villa::Kind::Invalid,
                format!("a band needs two levels: enter {enter}, leave {leave}"),
            ));
        }
        Ok(Band { enter, leave })
    }

    /// The band from ENTER to LEAVE for a default the code names, in a `const`: the build fails where the two levels are
    /// the same.
    pub const fn of(enter: f64, leave: f64) -> Band {
        assert!(enter != leave, "a band needs two levels");
        Band { enter, leave }
    }

    pub fn enter(&self) -> f64 {
        self.enter
    }

    pub fn leave(&self) -> f64 {
        self.leave
    }

    /// Whether the loop is in the band at VALUE, given whether it was in (WAS_IN): it moves in past `enter` and out past
    /// `leave`, and between the two it stays where it was.
    pub fn holds(&self, was_in: bool, value: f64) -> bool {
        let level = if was_in { self.leave } else { self.enter };
        if self.enter < self.leave {
            value < level
        } else {
            value > level
        }
    }
}

impl TryFrom<Levels> for Band {
    type Error = villa::Error;

    fn try_from(l: Levels) -> villa::Result<Band> {
        Band::new(l.enter, l.leave)
    }
}

impl From<Band> for Levels {
    fn from(b: Band) -> Levels {
        Levels {
            enter: b.enter,
            leave: b.leave,
        }
    }
}

/// A wait that grows after each failed try: `first_ms`, then `factor` times the last, never over `cap_ms`; with `stop`,
/// no wait after that many failed tries (the caller gives up). The one backoff of every loop: each use keeps its own
/// numbers (a setting, or the old values as its defaults), never its own doubling. A loop starts again from the first
/// wait only after a success that lasted, not after one good reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Steps", into = "Steps")]
pub struct Backoff {
    first_ms: u64,
    factor: u32,
    cap_ms: u64,
    stop: Option<u32>,
}

/// A [`Backoff`]'s numbers as a setting holds them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Steps {
    pub first_ms: u64,
    pub factor: u32,
    pub cap_ms: u64,
    #[serde(default)]
    pub stop: Option<u32>,
}

impl Backoff {
    /// The backoff of these numbers; refused where the first wait is zero, the factor is zero or the cap is under the
    /// first wait.
    pub fn new(
        first_ms: u64,
        factor: u32,
        cap_ms: u64,
        stop: Option<u32>,
    ) -> villa::Result<Backoff> {
        if first_ms == 0 || factor == 0 || cap_ms < first_ms {
            return Err(villa::Error::new(
                villa::Kind::Invalid,
                format!(
                    "a backoff needs a first wait over 0, a factor of 1 or more and a cap not under the first wait: \
                     first {first_ms} ms, factor {factor}, cap {cap_ms} ms"
                ),
            ));
        }
        Ok(Backoff {
            first_ms,
            factor,
            cap_ms,
            stop,
        })
    }

    /// The backoff for a default the code names, in a `const`: the build fails on numbers [`Backoff::new`] refuses.
    pub const fn of(first_ms: u64, factor: u32, cap_ms: u64) -> Backoff {
        assert!(
            first_ms > 0 && factor > 0 && cap_ms >= first_ms,
            "a backoff needs a first wait, a factor and a cap"
        );
        Backoff {
            first_ms,
            factor,
            cap_ms,
            stop: None,
        }
    }

    /// The same backoff, which gives up after TRIES failed tries.
    pub const fn stop_after(self, tries: u32) -> Backoff {
        Backoff {
            stop: Some(tries),
            ..self
        }
    }

    /// The wait after N failed tries (0: the first wait), ms; none once the backoff gave up.
    pub fn wait_ms(&self, n: u32) -> Option<u64> {
        if self.stop.is_some_and(|stop| n >= stop) {
            return None;
        }
        let factor = u64::from(self.factor);
        let mut wait = self.first_ms;
        // at most until the cap: a factor of 2 passes any u64 cap in 64 steps
        for _ in 0..n {
            if wait >= self.cap_ms || factor <= 1 {
                break;
            }
            wait = wait.saturating_mul(factor);
        }
        Some(wait.min(self.cap_ms))
    }

    /// [`Backoff::wait_ms`] as a duration.
    pub fn wait(&self, n: u32) -> Option<std::time::Duration> {
        self.wait_ms(n).map(std::time::Duration::from_millis)
    }
}

impl TryFrom<Steps> for Backoff {
    type Error = villa::Error;

    fn try_from(s: Steps) -> villa::Result<Backoff> {
        Backoff::new(s.first_ms, s.factor, s.cap_ms, s.stop)
    }
}

impl From<Backoff> for Steps {
    fn from(b: Backoff) -> Steps {
        Steps {
            first_ms: b.first_ms,
            factor: b.factor,
            cap_ms: b.cap_ms,
            stop: b.stop,
        }
    }
}
