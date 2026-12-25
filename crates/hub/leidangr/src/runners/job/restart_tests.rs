//! test-pattern: pure (D): [`transition`] on a job built by hand and a `HubRestarted` event. A queued job stays queued
//! across the restart of the jobs service (with the hub, as `ratatoskr update` does it, or alone), and its why line says it.

use super::phase::{End, Found, Held, How, Job, Kind, Lost, Phase, Proc, Site, Stop, Why};
use super::render;
use super::testkit::*;
use super::transition::{Effect, Event, transition};

// [D] pure: a job that waits to be placed is still ready after the restart, with its wait as it was (its time and its
// deadline), and `jobs why` says that the jobs service restarted, whatever it waited for before
#[test]
fn a_ready_job_stays_queued_across_a_restart_and_its_why_line_says_so() {
    let mut j = job("q1", &[]);
    j.phase = Phase::Ready {
        why: Why::Behind(forseti::Priority::P1),
        since: 150,
        deadline: Some(900),
    };
    let (p, fx) = transition(&j, &Event::HubRestarted { found: GONE }, &ctx(500)).unwrap();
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
    assert!(line.contains("the jobs service restarted"), "{line}");
}

/// The advice for a job that a restart cut in its work: nothing starts it again by itself.
const HALF_DONE: &str = "can be half done: look at what it wrote, then start it again";

// [D] pure: who reads the end of a job that a restart ended learns what restarted, and, when the job had begun its work,
// that the work can be half done and that only the user starts it again. The hub may have run all the time
#[test]
fn an_end_by_a_restart_names_the_jobs_service_and_says_what_to_do() {
    let gone = render::phase(&Phase::Ended(end_of(&ran_here(None), GONE, 500)));
    for (what, line) in [
        ("its process is gone", gone.as_str()),
        ("it has keys", crate::exec::KEYED_RESTART),
        ("it has the network", crate::exec::net::HUB_RESTARTED),
    ] {
        assert!(
            line.contains("the jobs service restarted"),
            "{what}: {line}"
        );
        assert!(line.contains(HALF_DONE), "{what}: {line}");
    }

    let mut server = ran_here(None);
    server.kind = Kind::Server;
    server.phase = Phase::Starting {
        site: Site::Local,
        attempt: 1,
        since: 100,
        unit: String::new(),
    };
    server.proc = None;
    let never = render::phase(&Phase::Ended(end_of(&server, GONE, 500)));
    assert!(never.contains("the jobs service restarted"), "{never}");
    assert!(!never.contains("half done"), "it never ran: {never}");
}

/// A job that ran here since 100 with a time box of 60 s, in the unit UNIT.
fn ran_here(unit: Option<&str>) -> Job {
    let mut j = job("q3", &[]);
    j.spec.timeout_s = 60;
    j.phase = Phase::Running {
        site: Site::Local,
        attempt: 1,
    };
    j.proc = Some(Proc {
        pid: 100,
        start_time: 7,
        pgid: 100,
        boot_id: "boot".into(),
        unit: unit.map(String::from),
        relay: None,
        keyed: false,
        entity: None,
        at: 100.0,
    });
    j
}

/// How job J ends when the hub is back at NOW and the kernel says FOUND.
fn end_of(j: &Job, found: Found, now: u64) -> End {
    let (p, fx) = transition(j, &Event::HubRestarted { found }, &ctx(now)).unwrap();
    assert!(!fx.contains(&Effect::Kill), "{fx:?}");
    match p {
        Phase::Ended(e) => e,
        other => panic!("its process is gone: {other:?}"),
    }
}

// [D] pure: a job here whose process is gone when the hub is back, after the time at which its scope ends it by itself
// (its time box and the slack), says that its time box ended while the service was down. Before that time, with no scope to
// end it, with no time box, or after a reboot, it is lost as before
#[test]
fn a_job_past_its_time_box_while_the_hub_was_down_ends_with_that_reason() {
    use How::ProcessLost;
    let over = 100 + 60 + crate::exec::unit::BOX_SLACK_S;
    let scoped = ran_here(Some("drgnx-exec-q3"));
    let e = end_of(&scoped, GONE, over);
    assert_eq!(e.how, ProcessLost(Lost::TimeBoxOver));
    // it may have ended by itself before: never a verdict on its work
    assert!(matches!(e.verdict, forseti::Verdict::Infra(_)), "{e:?}");
    let line = render::phase(&Phase::Ended(e));
    assert!(
        line.contains("time box ended while the jobs service was down"),
        "{line}"
    );

    let gone = ProcessLost(Lost::ProcessGone);
    assert_eq!(end_of(&scoped, GONE, over - 1).how, gone);
    assert_eq!(end_of(&ran_here(None), GONE, over).how, gone);
    let mut no_box = scoped.clone();
    no_box.spec.timeout_s = 0;
    assert_eq!(end_of(&no_box, GONE, over).how, gone);
    assert_eq!(
        end_of(&scoped, Found::Lost(Lost::Rebooted), over).how,
        ProcessLost(Lost::Rebooted)
    );
}

// [D] pure: a job that ran here and left its own exit while no hub ran is not ended by the restart: the job layer ends it
// by that exit. In any other phase the exit says nothing: a stop stays a stop, a start and a freeze are as with no process
#[test]
fn a_job_that_left_its_exit_stays_until_the_job_layer_ends_it() {
    let after = |phase: &Phase, found: Found| {
        let mut j = ran_here(None);
        j.phase = phase.clone();
        transition(&j, &Event::HubRestarted { found }, &ctx(500)).unwrap()
    };
    let running = ran_here(None).phase;
    assert_eq!(after(&running, Found::Exited), (running, vec![]));

    let mut j = ran_here(None);
    j.phase = Phase::Stopping {
        stop: Stop {
            by: "you".into(),
            at: 100,
        },
        site: Site::Local,
        attempt: 1,
        since: 100,
    };
    let starting = Phase::Starting {
        site: Site::Local,
        attempt: 1,
        since: 100,
        unit: "q3.1".into(),
    };
    for p in [j.phase, starting] {
        assert_eq!(after(&p, Found::Exited), after(&p, GONE), "{p:?}");
    }
}

// [D] pure: a job whose process the store holds and whose wrapper never had the word to start waits again, however far
// its record went; a user's server does not queue, and a stop stays a stop
#[test]
fn a_job_whose_wrapper_never_had_the_word_waits_again() {
    let after = |job: &Job, found: Found| {
        transition(job, &Event::HubRestarted { found }, &ctx(500))
            .unwrap()
            .0
    };
    let mut j = ran_here(None);
    let again = after(&j, Found::NotStarted);
    assert!(matches!(again, Phase::Ready { .. }), "{again:?}");
    let starting = Phase::Starting {
        site: Site::Local,
        attempt: 1,
        since: 100,
        unit: "q3.1".into(),
    };
    j.phase = starting;
    assert_eq!(after(&j, Found::NotStarted), again);

    let mut server = ran_here(None);
    server.kind = Kind::Server;
    let ended = after(&server, Found::NotStarted);
    assert!(render::phase(&ended).contains("never started"), "{ended:?}");

    j.phase = Phase::Stopping {
        stop: Stop {
            by: "you".into(),
            at: 100,
        },
        site: Site::Local,
        attempt: 1,
        since: 100,
    };
    assert_eq!(after(&j, Found::NotStarted), after(&j, GONE));
}

// [D] pure: a held job (its needs, a path, its inputs) is held as before: its why line is its hold's
#[test]
fn a_held_job_stays_held_across_a_restart() {
    let mut j = job("q2", &["q1"]);
    j.phase = Phase::Held(Held::Needs(vec!["q1".into()]));
    let (p, _) = transition(&j, &Event::HubRestarted { found: GONE }, &ctx(500)).unwrap();
    assert_eq!(p, j.phase);
}
