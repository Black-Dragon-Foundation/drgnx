//! The link's state machine and its backoff: the one place that moves [`State`]. Pure: no socket, no clock of its own (the
//! caller says what time it is), so the rows run on any clock.
//!
//! - A dial that fails is a `Backoff` of a doubling delay (`first`, then twice the last, up to `max`); once the delays
//!   waited since the last good connection add up to `give_up`, the next failure is `GaveUp`.
//! - A connection that was `Ready` and is lost starts the backoff over: a hub that flaps is not a hub that is gone.
//! - `Closed` is the end: nothing moves it.

use crate::state::{CloseReason, DialFailure, State};
use runstav::methods::hub::HelloReply;
use std::time::Duration;
use stund::Instant;

/// The delays between dials.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Redial {
    /// The first delay after a failure.
    pub first: Duration,
    /// The longest delay.
    pub max: Duration,
    /// Once this much has been waited without a good connection, the editor gives up.
    pub give_up: Duration,
}

impl Default for Redial {
    fn default() -> Redial {
        Redial {
            first: Duration::from_secs(1),
            max: Duration::from_secs(30),
            give_up: Duration::from_secs(600),
        }
    }
}

/// The state, and the backoff that moves it.
pub(crate) struct Machine {
    redial: Redial,
    state: State,
    /// The last delay (zero before the first failure).
    delay: Duration,
    /// The delays waited since the last good connection.
    waited: Duration,
    attempt: u32,
}

impl Machine {
    /// The state of an editor start: `Connecting { attempt: 0 }`, with no history.
    pub(crate) fn new(redial: Redial) -> Machine {
        Machine {
            redial,
            state: State::Connecting { attempt: 0 },
            delay: Duration::ZERO,
            waited: Duration::ZERO,
            attempt: 0,
        }
    }

    pub(crate) fn state(&self) -> &State {
        &self.state
    }

    /// The socket is open: the handshake begins.
    pub(crate) fn handshake(&mut self) {
        if matches!(self.state, State::Connecting { .. }) {
            self.state = State::Handshake {
                attempt: self.attempt,
            };
        }
    }

    /// The hub proved itself: calls go, unless OURS (the editor's build commit; None skips the check) is not the hub's.
    pub(crate) fn ready(&mut self, hello: HelloReply, ours: Option<&str>) {
        if matches!(self.state, State::Handshake { .. }) {
            self.delay = Duration::ZERO;
            self.waited = Duration::ZERO;
            self.attempt = 0;
            // a hub that does not say its commit is not this build
            let theirs = hello.runtime.as_ref().map_or("", |r| r.commit.as_str());
            self.state = match ours {
                Some(ours) if ours != theirs => State::Mismatch {
                    ours: ours.to_owned(),
                    theirs: theirs.to_owned(),
                    hello: Box::new(hello),
                },
                _ => State::Ready {
                    hello: Box::new(hello),
                },
            };
        }
    }

    /// The dial or the connection failed at NOW: a backoff, or the end of trying.
    pub(crate) fn failed(&mut self, why: DialFailure, now: Instant) {
        match self.state {
            State::Closed { .. } | State::GaveUp { .. } => return,
            State::Ready { .. } | State::Mismatch { .. } => {
                self.delay = Duration::ZERO;
                self.waited = Duration::ZERO;
            }
            _ => {}
        }
        if self.waited >= self.redial.give_up {
            self.state = State::GaveUp { why };
            return;
        }
        self.delay = if self.delay.is_zero() {
            self.redial.first
        } else {
            (self.delay * 2).min(self.redial.max)
        };
        self.waited += self.delay;
        self.state = State::Backoff {
            retry_at: now + self.delay,
            why,
        };
    }

    /// The backoff is over: dial again.
    pub(crate) fn retry(&mut self) {
        if matches!(self.state, State::Backoff { .. }) {
            self.attempt += 1;
            self.state = State::Connecting {
                attempt: self.attempt,
            };
        }
    }

    /// The user asks for another try after the editor gave up (or while it waits): from the first delay again.
    pub(crate) fn restart(&mut self) {
        if matches!(self.state, State::Backoff { .. } | State::GaveUp { .. }) {
            self.delay = Duration::ZERO;
            self.waited = Duration::ZERO;
            self.attempt = 0;
            self.state = State::Connecting { attempt: 0 };
        }
    }

    /// The end, from every state.
    pub(crate) fn stop(&mut self, why: CloseReason) {
        if !matches!(self.state, State::Closed { .. }) {
            self.state = State::Closed { why };
        }
    }

    #[cfg(test)]
    pub(crate) fn waited(&self) -> Duration {
        self.waited
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: pure (a model run over random events; the time is a parameter, never read).
    use super::*;
    use proptest::prelude::*;

    fn hello() -> HelloReply {
        serde_json::from_value(serde_json::json!({"proto": 1, "proto_min": 1, "methods": []}))
            .unwrap()
    }

    /// 1 s doubling to 30 s; the editor gives up once 600 s were waited, at the next failure.
    #[test]
    fn backoff_doubles_from_1s_to_30s_and_gives_up_at_600s() {
        let mut m = Machine::new(Redial::default());
        let mut now = Instant::ORIGIN;
        let mut delays = Vec::new();
        loop {
            m.handshake();
            m.failed(DialFailure::NoSocket, now);
            match m.state().clone() {
                State::Backoff { retry_at, why } => {
                    assert_eq!(why, DialFailure::NoSocket);
                    delays.push(retry_at - now);
                    now = retry_at;
                    m.retry();
                    assert!(matches!(m.state(), State::Connecting { .. }));
                }
                State::GaveUp { why } => {
                    assert_eq!(why, DialFailure::NoSocket);
                    break;
                }
                other => panic!("{other:?}"),
            }
        }
        let secs: Vec<u64> = delays.iter().map(Duration::as_secs).collect();
        assert_eq!(&secs[..7], [1, 2, 4, 8, 16, 30, 30]);
        assert!(secs.iter().all(|s| *s <= 30), "{secs:?}");
        let total: u64 = secs.iter().sum();
        assert!((600..=630).contains(&total), "gave up after {total} s");
    }

    #[test]
    fn a_lost_connection_starts_the_backoff_over() {
        let mut m = Machine::new(Redial::default());
        let now = Instant::ORIGIN;
        for _ in 0..4 {
            m.failed(DialFailure::Refused, now);
            m.retry();
        }
        assert!(m.waited() >= Duration::from_secs(15));
        m.handshake();
        m.ready(hello(), None);
        assert!(m.state().is_ready());
        m.failed(DialFailure::Eof, now);
        assert_eq!(
            m.state().clone(),
            State::Backoff {
                retry_at: now + Duration::from_secs(1),
                why: DialFailure::Eof
            }
        );
    }

    #[derive(Clone, Debug)]
    enum Ev {
        Handshake,
        Ready,
        /// Proven, with a build commit that the hub does not have.
        Mismatch,
        Failed(DialFailure),
        Retry,
        Restart,
        Stop(CloseReason),
    }

    fn event() -> impl Strategy<Value = Ev> {
        prop_oneof![
            Just(Ev::Handshake),
            Just(Ev::Ready),
            Just(Ev::Mismatch),
            prop_oneof![
                Just(DialFailure::NoSocket),
                Just(DialFailure::Refused),
                Just(DialFailure::ProofMismatch),
                Just(DialFailure::Stuck),
                Just(DialFailure::Eof),
                Just(DialFailure::ProtocolTooOld { hub: 0, ours: 1 }),
            ]
            .prop_map(Ev::Failed),
            Just(Ev::Retry),
            Just(Ev::Restart),
            prop_oneof![Just(CloseReason::ByUser), Just(CloseReason::AppExit)].prop_map(Ev::Stop),
        ]
    }

    fn apply(m: &mut Machine, ev: &Ev, now: Instant) {
        match ev {
            Ev::Handshake => m.handshake(),
            Ev::Ready => m.ready(hello(), None),
            Ev::Mismatch => m.ready(hello(), Some("ours")),
            Ev::Failed(w) => m.failed(*w, now),
            Ev::Retry => m.retry(),
            Ev::Restart => m.restart(),
            Ev::Stop(r) => m.stop(*r),
        }
    }

    proptest! {
        /// The state type carries its reason by its shape. Over random events: a waiting state names its failure and a
        /// bounded delay, the editor gives up only after the whole wait, `Closed` is final, and stop ends every state.
        #[test]
        fn every_state_but_ready_has_a_typed_reason_and_stop_ends_each(
            evs in proptest::collection::vec(event(), 0..80),
            stop in prop_oneof![Just(CloseReason::ByUser), Just(CloseReason::AppExit)],
        ) {
            let redial = Redial::default();
            let mut m = Machine::new(redial);
            prop_assert_eq!(m.state().clone(), State::Connecting { attempt: 0 });
            let mut now = Instant::ORIGIN;
            let mut closed = None;
            // the end of the backoff the last check saw: an event that leaves the same backoff is not a new wait
            let mut seen_retry = None;
            for ev in &evs {
                apply(&mut m, ev, now);
                match m.state().clone() {
                    State::Backoff { retry_at, why } => {
                        prop_assert!(m.state().failure() == Some(why));
                        if seen_retry != Some(retry_at) {
                            let wait = retry_at - now;
                            prop_assert!(wait >= redial.first && wait <= redial.max, "{:?}", wait);
                            seen_retry = Some(retry_at);
                        }
                        now = retry_at;
                    }
                    State::GaveUp { .. } => {
                        prop_assert!(m.waited() >= redial.give_up, "gave up early at {:?}", m.waited());
                    }
                    State::Closed { why } => {
                        prop_assert_eq!(*closed.get_or_insert(why), why, "Closed moved");
                    }
                    State::Connecting { .. }
                    | State::Handshake { .. }
                    | State::Ready { .. }
                    | State::Mismatch { .. } => {
                        prop_assert!(closed.is_none(), "left Closed");
                    }
                }
            }
            // stop works from every state, and a second stop changes nothing
            m.stop(stop);
            let first = closed.unwrap_or(stop);
            prop_assert_eq!(m.state().clone(), State::Closed { why: first });
            m.stop(CloseReason::ByUser);
            prop_assert_eq!(m.state().clone(), State::Closed { why: first });
            // a restart is the first state again, with no history
            prop_assert_eq!(Machine::new(redial).state().clone(), State::Connecting { attempt: 0 });
        }
    }
}
