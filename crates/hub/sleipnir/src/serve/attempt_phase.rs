//! An attempt's phase on the runner across a hello: what the hub names, what it does not, and what the runner does with
//! each (stub: the first lines of every function are wrong on purpose; the tests below are red).
//!
//! The hub's hello names the attempts it holds (whole [`JobRef`]s, nonce included). The runner never ends a running
//! attempt the hello does not name: it holds it for a bounded grace (its pack's wall maximum) with its result kept, then
//! reaps it. An unnamed finished or lost attempt is closed without a re-send. Every phase is read back from the
//! attempt's folder after a restart ([`disk_of`], [`restore`]).
//!
//! test-pattern: D (pure), and a property over random event sequences, restart included.

use crate::proto::{AttemptState, JobRef};

/// Why an attempt is held.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// A hello did not name it: it may be the hub's from before a restart.
    NotNamedByHub,
}

/// An attempt's phase.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Its unit runs and the hub names it.
    Running,
    /// Its unit runs (or its result is kept) and no hello names it: until `until` (seconds), then it is reaped.
    Held { until: u64, why: Why, result: bool },
    /// Its result is written.
    Finished,
    /// Neither a unit nor a result.
    Lost,
    /// Collected or reaped: nothing is left to say.
    Closed,
}

/// What happens to an attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// A hello: the hub names the attempt, or not.
    Hello { named: bool },
    /// The clock, in seconds.
    Tick { now: u64 },
    /// Its result is written.
    Result,
    /// Its unit ends with no result.
    Exit,
    /// The user stops it.
    Stop,
    /// The hub collected it.
    Collect,
}

/// Whether R is named by NAMED: the whole reference, the nonce included, never the job's id and attempt alone.
pub fn is_named(named: &[JobRef], r: &JobRef) -> bool {
    named
        .iter()
        .any(|n| n.job == r.job && n.attempt == r.attempt && n.nonce == r.nonce)
}

/// An attempt folder the hello scan found.
#[derive(Clone, Debug)]
pub struct Seen {
    pub r: JobRef,
    pub state: AttemptState,
}

/// What the hello does with one attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Listed in `hello-ok` (the hub names it).
    Offer,
    /// Not listed; kept until the second `until` (the clock NOW plus its grace), its result held.
    Hold { until: u64 },
    /// Not listed, not re-sent: finished or lost and the hub does not name it.
    Close,
}

/// The hello's plan for SEEN under NAMED: GRACE_S is an attempt's grace in seconds, NOW the clock.
pub fn plan(
    seen: &[Seen],
    named: &[JobRef],
    now: u64,
    grace_s: &dyn Fn(&JobRef) -> u64,
) -> Vec<(JobRef, Action)> {
    seen.iter()
        .map(|s| {
            let action = if is_named(named, &s.r) {
                Action::Offer
            } else if s.state == AttemptState::Running {
                Action::Hold {
                    until: now.saturating_add(grace_s(&s.r)),
                }
            } else {
                Action::Close
            };
            (s.r.clone(), action)
        })
        .collect()
}

/// The phase after EVENT at second NOW, with GRACE_S the attempt's grace. A running attempt the hub does not name is
/// held, never ended: its grace is fixed when it is first held, and a later hello does not grow it.
pub fn next(p: &Phase, e: &Event, now: u64, grace_s: u64) -> Phase {
    let held = |result| Phase::Held {
        until: now.saturating_add(grace_s),
        why: Why::NotNamedByHub,
        result,
    };
    match (*p, *e) {
        (Phase::Closed, _) => Phase::Closed,
        (Phase::Finished | Phase::Lost, Event::Collect) => Phase::Closed,
        (Phase::Finished | Phase::Lost, _) => *p,
        (Phase::Running, Event::Hello { named: false }) => held(false),
        (Phase::Running, Event::Result) => Phase::Finished,
        (Phase::Running, Event::Exit | Event::Stop) => Phase::Lost,
        (Phase::Running, _) => Phase::Running,
        (Phase::Held { result: true, .. }, Event::Hello { named: true }) => Phase::Finished,
        (Phase::Held { result: false, .. }, Event::Hello { named: true }) => Phase::Running,
        (Phase::Held { until, .. }, Event::Tick { .. }) if now >= until => Phase::Closed,
        (Phase::Held { until, why, .. }, Event::Result) => Phase::Held {
            until,
            why,
            result: true,
        },
        (Phase::Held { result: false, .. }, Event::Exit) => Phase::Lost,
        (Phase::Held { result: true, .. }, Event::Stop) => Phase::Finished,
        (Phase::Held { result: false, .. }, Event::Stop) => Phase::Lost,
        (Phase::Held { .. }, _) => *p,
    }
}

/// What an attempt's folder says: the facts a restart reads.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Disk {
    pub result: bool,
    pub unit_active: bool,
    /// The `held` file: until when (seconds) the attempt is held.
    pub held_until: Option<u64>,
    pub collected: bool,
}

/// What the folder holds for a phase P.
pub fn disk_of(p: &Phase) -> Disk {
    match *p {
        Phase::Running => Disk {
            unit_active: true,
            ..Disk::default()
        },
        Phase::Held { until, result, .. } => Disk {
            result,
            unit_active: !result,
            held_until: Some(until),
            collected: false,
        },
        Phase::Finished => Disk {
            result: true,
            ..Disk::default()
        },
        Phase::Lost => Disk::default(),
        Phase::Closed => Disk {
            collected: true,
            ..Disk::default()
        },
    }
}

/// What the runner's answer to the hub's attach of a finished attempt came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Attach {
    /// The `finished` frame (and the log from the hub's offset) went out.
    Answered,
    /// A blocking class refused the read (full), or it failed: nothing went out.
    Refused,
}

/// Whether the attach is still owed after OUTCOME: an attach that got no answer is asked again at the next take, never
/// dropped with a line in the log.
pub fn owed_after(outcome: Attach) -> bool {
    outcome == Attach::Refused
}

/// The phase a restart reads from D: the folder's facts, never whether files merely exist.
pub fn restore(d: &Disk) -> Phase {
    if d.collected {
        Phase::Closed
    } else if let Some(until) = d.held_until {
        Phase::Held {
            until,
            why: Why::NotNamedByHub,
            result: d.result,
        }
    } else if d.result {
        Phase::Finished
    } else if d.unit_active {
        Phase::Running
    } else {
        Phase::Lost
    }
}

/// Whether P is an end: nothing more happens to it but its collection.
pub fn is_end(p: &Phase) -> bool {
    matches!(p, Phase::Finished | Phase::Lost | Phase::Closed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::Nonce;
    use proptest::prelude::*;

    fn r(job: &str, attempt: u32, nonce: u8) -> JobRef {
        JobRef {
            job: job.into(),
            attempt,
            nonce: Nonce([nonce; 16]),
        }
    }

    /// [D] pure: the whole reference names an attempt; the same job and attempt with another nonce is another attempt.
    #[test]
    fn a_hello_names_the_whole_reference() {
        let named = [r("x1", 1, 7)];
        assert!(is_named(&named, &r("x1", 1, 7)));
        assert!(!is_named(&named, &r("x1", 1, 8)), "another nonce");
        assert!(!is_named(&named, &r("x1", 2, 7)), "another attempt");
        assert!(!is_named(&named, &r("x2", 1, 7)), "another job");
    }

    /// [D] pure: a named attempt is listed whatever its state; an unnamed running one is held for its grace, never
    /// ended; an unnamed finished or lost one is closed and not re-sent.
    #[test]
    fn the_hello_plan_keeps_what_runs_and_closes_what_ended() {
        let named = [r("a", 1, 1), r("b", 1, 1)];
        let seen = [
            Seen {
                r: r("a", 1, 1),
                state: AttemptState::Running,
            },
            Seen {
                r: r("b", 1, 1),
                state: AttemptState::Finished,
            },
            Seen {
                r: r("c", 1, 1),
                state: AttemptState::Running,
            },
            Seen {
                r: r("d", 1, 1),
                state: AttemptState::Finished,
            },
            Seen {
                r: r("e", 1, 1),
                state: AttemptState::Lost,
            },
            // named job and attempt, another nonce: not the hub's
            Seen {
                r: r("a", 1, 2),
                state: AttemptState::Running,
            },
        ];
        let plan = plan(&seen, &named, 1000, &|_| 600);
        let of = |job: &str, nonce: u8| {
            plan.iter()
                .find(|(x, _)| x.job == job && x.nonce == Nonce([nonce; 16]))
                .map(|(_, a)| *a)
        };
        assert_eq!(of("a", 1), Some(Action::Offer));
        assert_eq!(of("b", 1), Some(Action::Offer));
        assert_eq!(of("c", 1), Some(Action::Hold { until: 1600 }));
        assert_eq!(of("d", 1), Some(Action::Close));
        assert_eq!(of("e", 1), Some(Action::Close));
        assert_eq!(of("a", 2), Some(Action::Hold { until: 1600 }));
    }

    /// [D] pure (proof run 9: a job that passed 1 s after the link was cut stayed running at the hub for ever): a `done`
    /// lost with the link reaches the hub after the redial. The new hello lists the finished attempt the hub names (the hub
    /// then attaches, and the attempt's `finished` frame answers it: `leidangr::runners::attempts::hello`), and an attach
    /// the full `serve-control` class refused is still owed, not dropped.
    #[test]
    fn a_done_lost_with_the_link_reaches_the_hub_after_the_redial_even_when_the_class_is_full() {
        let job = r("x1a26aeaea6d7", 1, 0x79);
        let seen = [Seen {
            r: job.clone(),
            state: AttemptState::Finished,
        }];
        let planned = plan(&seen, std::slice::from_ref(&job), 1000, &|_| 600);
        assert_eq!(planned, vec![(job, Action::Offer)]);
        assert!(
            owed_after(Attach::Refused),
            "a refused attach is asked again"
        );
        assert!(!owed_after(Attach::Answered), "an answered one is done");
    }

    /// [D] pure: an unnamed running attempt is held, not ended, and the grace does not grow at the next hello.
    #[test]
    fn an_unnamed_running_attempt_is_held_for_its_grace_and_then_reaped() {
        let held = next(&Phase::Running, &Event::Hello { named: false }, 100, 600);
        assert_eq!(
            held,
            Phase::Held {
                until: 700,
                why: Why::NotNamedByHub,
                result: false
            }
        );
        assert_eq!(next(&held, &Event::Hello { named: false }, 400, 600), held);
        assert_eq!(next(&held, &Event::Tick { now: 699 }, 699, 600), held);
        assert_eq!(
            next(&held, &Event::Tick { now: 700 }, 700, 600),
            Phase::Closed
        );
        // a hello that names it takes it back
        assert_eq!(
            next(&held, &Event::Hello { named: true }, 500, 600),
            Phase::Running
        );
        // its result is kept while it is held
        let done = next(&held, &Event::Result, 500, 600);
        assert_eq!(
            done,
            Phase::Held {
                until: 700,
                why: Why::NotNamedByHub,
                result: true
            }
        );
        assert_eq!(
            next(&done, &Event::Hello { named: true }, 600, 600),
            Phase::Finished
        );
    }

    /// The events of a sequence: a clock that only goes forward.
    fn event() -> impl Strategy<Value = Event> {
        prop_oneof![
            any::<bool>().prop_map(|named| Event::Hello { named }),
            (1u64..400).prop_map(|now| Event::Tick { now }),
            Just(Event::Result),
            Just(Event::Exit),
            Just(Event::Stop),
            Just(Event::Collect),
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig { cases: 128, ..ProptestConfig::default() })]

        // [D] property: the attempt's four rules over random event sequences, restarts included. Every held attempt has
        // its typed reason and a bound; every sequence ends (the clock past the bound, its unit's end, its collection);
        // a stop ends it from every phase; a restart reads back the phase it left, and a second changes nothing.
        #[test]
        fn an_attempts_phase_has_a_reason_an_end_a_stop_and_a_restart(
            events in proptest::collection::vec(event(), 1..40)
        ) {
            const GRACE: u64 = 600;
            let mut p = Phase::Running;
            let mut now = 0u64;
            for e in &events {
                if let Event::Tick { now: step } = e {
                    now += step;
                }
                let before = p;
                p = next(&p, e, now, GRACE);
                // a held attempt is bounded and says why
                if let Phase::Held { until, why, .. } = p {
                    prop_assert_eq!(why, Why::NotNamedByHub);
                    prop_assert!(until > 0 && until <= now + GRACE, "{p:?} at {now}");
                }
                // an end stays an end but for its collection
                if is_end(&before) && !matches!(before, Phase::Closed) {
                    prop_assert!(is_end(&p), "{before:?} -> {p:?} by {e:?}");
                }
                // a named, running attempt is never ended by a hello
                if before == Phase::Running && *e == (Event::Hello { named: true }) {
                    prop_assert_eq!(p, Phase::Running);
                }
                // a stop ends it, from here
                prop_assert!(is_end(&next(&p, &Event::Stop, now, GRACE)), "stop from {p:?}");
                // a restart reads back this phase, and a second one the same
                let back = restore(&disk_of(&p));
                prop_assert_eq!(back, p, "restore of {:?}", disk_of(&p));
                prop_assert_eq!(restore(&disk_of(&back)), back);
            }
            // the end: the clock past the bound, the unit's end, the collection
            p = next(&p, &Event::Tick { now: now + GRACE + 1 }, now + GRACE + 1, GRACE);
            p = next(&p, &Event::Exit, now + GRACE + 1, GRACE);
            prop_assert!(is_end(&p), "{p:?} is not an end");
        }
    }
}
