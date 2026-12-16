//! test-pattern: pure (D): [`transition`] on a job built by hand and a `HubRestarted` event. A queued job stays queued
//! across the hub's restart (`ratatoskr update` does not wait for it), and its why line says the hub restarted.

use super::phase::{Held, Phase, Why};
use super::render;
use super::testkit::*;
use super::transition::{Event, transition};

// [D] pure: a job that waits to be placed is still ready after the restart, with its wait as it was (its time and its
// deadline), and `jobs why` says the hub restarted, whatever it waited for before
#[test]
fn a_ready_job_stays_queued_across_a_restart_and_its_why_line_says_so() {
    let mut j = job("q1", &[]);
    j.phase = Phase::Ready {
        why: Why::Behind(forseti::Priority::P1),
        since: 150,
        deadline: Some(900),
    };
    let (p, fx) = transition(&j, &Event::HubRestarted { alive: false }, &ctx(500)).unwrap();
    assert!(fx.is_empty(), "{fx:?}");
    let Phase::Ready {
        why,
        since,
        deadline,
    } = p
    else {
        panic!("a queued job stays queued: {p:?}");
    };
    assert_eq!((since, deadline), (150, Some(900)));
    let line = render::why(&why);
    assert!(line.contains("the hub restarted"), "{line}");
}

// [D] pure: a held job (its needs, a path, its inputs) is held as before: its why line is its hold's
#[test]
fn a_held_job_stays_held_across_a_restart() {
    let mut j = job("q2", &["q1"]);
    j.phase = Phase::Held(Held::Needs(vec!["q1".into()]));
    let (p, _) = transition(&j, &Event::HubRestarted { alive: false }, &ctx(500)).unwrap();
    assert_eq!(p, j.phase);
}
