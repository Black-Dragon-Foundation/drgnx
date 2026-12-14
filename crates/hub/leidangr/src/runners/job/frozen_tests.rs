//! test-pattern: pure (D): [`transition`] on a job built by hand and an event; no store, no clock. A job frozen for other
//! programs' load (job-sizing design §5.5; the user's ruling, 2026-12-14: our jobs give way): `Frozen` is a phase of the
//! job store with one writer, and the freezer and the mark follow it as effects.

use super::phase::{End, FrozenWhy, Job, Kind, Phase, Requeue, Site, Stop, Why};
use super::testkit::*;
use super::transition::{Effect, Event, transition};
use forseti::Verdict;

fn why() -> FrozenWhy {
    FrozenWhy::ExternalLoad {
        available_mib: 1500,
        floor_mib: 2048,
        ours_mib: 4000,
        others_mib: 20_000,
    }
}

fn runner() -> Site {
    Site::Runner("r1".into())
}

/// Job `x1`, attempt 1, running on SITE.
fn running_on(site: Site) -> Job {
    let mut j = job("x1", &[]);
    j.attempt = 1;
    if site == Site::Local {
        j.room = Some(room(100));
    }
    j.phase = Phase::Running { site, attempt: 1 };
    j
}

/// Job `x1`, attempt 1, frozen on SITE since 200, its time box ending at DEADLINE.
fn frozen_on(site: Site, deadline: u64) -> Job {
    let mut j = running_on(site.clone());
    j.phase = Phase::Frozen {
        site,
        attempt: 1,
        since: 200,
        deadline,
        why: why(),
    };
    j
}

fn froze(deadline: u64) -> Event {
    Event::Froze {
        why: why(),
        deadline,
    }
}

fn external_load() -> Verdict {
    Verdict::Infra(forseti::classify::infra::EXTERNAL_LOAD.into())
}

/// The end the job's phase holds, if it ended.
fn ended(p: &Phase) -> Option<&End> {
    p.ended()
}

// [D] pure: the runner froze the running attempt at once and says so: the job is frozen with its reason, its site, its
// attempt and its deadline, and the hub freezes nothing (the runner already did)
#[test]
fn a_runner_that_froze_an_attempt_makes_the_job_frozen_with_its_reason() {
    let r = transition(&running_on(runner()), &froze(900), &ctx(300));
    assert!(r.is_ok(), "{r:?}");
    let (p, fx) = r.unwrap();
    assert_eq!(
        p,
        Phase::Frozen {
            site: runner(),
            attempt: 1,
            since: 300,
            deadline: 900,
            why: why()
        }
    );
    assert_eq!(fx, vec![]);
}

// [D] pure: the hub's own ladder proposed the freeze: the job is frozen and the store's effect freezes its unit here
#[test]
fn a_freeze_here_is_an_effect_of_the_store() {
    let r = transition(&running_on(Site::Local), &froze(900), &ctx(300));
    assert!(r.is_ok(), "{r:?}");
    let (p, fx) = r.unwrap();
    assert!(
        matches!(
            p,
            Phase::Frozen {
                site: Site::Local,
                ..
            }
        ),
        "{p:?}"
    );
    assert_eq!(fx, vec![Effect::Freeze { attempt: 1 }]);
}

// [D] pure: a server and a canary have no time box to freeze under, and a job that does not run is not frozen
#[test]
fn only_a_running_command_freezes() {
    let mut server = running_on(Site::Local);
    server.kind = Kind::Server;
    assert!(transition(&server, &froze(900), &ctx(300)).is_err());
    let mut canary = running_on(runner());
    canary.kind = Kind::Canary;
    assert!(transition(&canary, &froze(900), &ctx(300)).is_err());
    let ready = job("x2", &[]);
    assert!(transition(&ready, &froze(900), &ctx(300)).is_err());
    // a thaw of a job that is not frozen is refused as well
    assert!(transition(&running_on(runner()), &Event::Thawed, &ctx(300)).is_err());
}

// [D] pure: the thaw is the store's decision; the effect lets the attempt go on (a `thaw` frame to the runner)
#[test]
fn a_thaw_puts_the_attempt_back_to_running_and_says_where() {
    for site in [runner(), Site::Local] {
        let r = transition(&frozen_on(site.clone(), 900), &Event::Thawed, &ctx(400));
        assert!(r.is_ok(), "{r:?}");
        let (p, fx) = r.unwrap();
        assert_eq!(
            p,
            Phase::Running {
                site: site.clone(),
                attempt: 1
            }
        );
        assert_eq!(fx, vec![Effect::Thaw { site, attempt: 1 }]);
    }
}

// [D] pure: the time box counts while the job is frozen: at its deadline it ends `infra: external-load`, with the
// failure's class and the stop of its unit or its attempt; before it, nothing changes
#[test]
fn a_frozen_job_ends_external_load_at_its_deadline_and_not_before() {
    let before = transition(&frozen_on(runner(), 900), &Event::Clock, &ctx(899));
    assert!(before.is_ok(), "{before:?}");
    assert!(
        matches!(before.unwrap().0, Phase::Frozen { .. }),
        "the clock before the deadline changes nothing"
    );
    for (site, stop) in [
        (
            runner(),
            Effect::Cancel {
                runner: "r1".into(),
                attempt: 1,
            },
        ),
        (Site::Local, Effect::Kill),
    ] {
        let r = transition(&frozen_on(site, 900), &Event::Clock, &ctx(900));
        assert!(r.is_ok(), "{r:?}");
        let (p, fx) = r.unwrap();
        let e = ended(&p);
        assert!(e.is_some(), "{p:?}");
        assert_eq!(e.unwrap().verdict, external_load());
        assert!(e.unwrap().failure.is_some(), "{e:?}");
        assert!(fx.contains(&stop), "{fx:?}");
        assert!(fx.contains(&Effect::Ended(external_load())), "{fx:?}");
        assert!(fx.contains(&Effect::Forget { attempt: 1 }), "{fx:?}");
    }
}

// [D] pure: the runner's own copy of the time box ended it while the link was down: its result reaches the job when the
// link is back, and the job ends with it (a fact, not a second writer)
#[test]
fn the_runners_result_ends_a_frozen_job() {
    let r = transition(
        &frozen_on(runner(), 900),
        &Event::verdict(external_load()),
        &ctx(950),
    );
    assert!(r.is_ok(), "{r:?}");
    let (p, _) = r.unwrap();
    assert_eq!(ended(&p).map(|e| e.verdict.clone()), Some(external_load()));
}

// [D] pure: a stop works from a frozen job, here and on a runner
#[test]
fn a_stop_takes_a_frozen_job() {
    let stop = Stop {
        by: "you".into(),
        at: 400,
    };
    let r = transition(
        &frozen_on(runner(), 900),
        &Event::Stop(stop.clone()),
        &ctx(400),
    );
    assert!(r.is_ok(), "{r:?}");
    let (p, fx) = r.unwrap();
    assert!(matches!(p, Phase::Stopping { .. }), "{p:?}");
    assert_eq!(
        fx,
        vec![Effect::Cancel {
            runner: "r1".into(),
            attempt: 1
        }]
    );
    let r = transition(&frozen_on(Site::Local, 900), &Event::Stop(stop), &ctx(400));
    assert!(r.is_ok(), "{r:?}");
    let (p, fx) = r.unwrap();
    assert!(matches!(p, Phase::Stopping { .. }), "{p:?}");
    assert_eq!(fx, vec![Effect::Kill]);
}

// [D] pure: a job frozen on a runner that has room elsewhere moves: it goes back to the queue (no strike), as a running
// attempt on a runner does
#[test]
fn a_frozen_job_moves_by_a_requeue() {
    let r = transition(
        &frozen_on(runner(), 900),
        &Event::Requeued(Requeue::Moved),
        &ctx(400),
    );
    assert!(r.is_ok(), "{r:?}");
    let (p, fx) = r.unwrap();
    assert!(
        matches!(
            p,
            Phase::Ready {
                why: Why::New(Some(Requeue::Moved)),
                ..
            }
        ),
        "{p:?}"
    );
    assert_eq!(fx, vec![Effect::Forget { attempt: 1 }]);
}

// [D] pure: the link to the runner goes while the attempt is frozen: the job is detached as a running one is; the
// runner tells it again (a `froze` fact) when the link is back
#[test]
fn a_frozen_job_whose_link_is_lost_is_detached_and_frozen_again_by_the_runners_word() {
    let lost = transition(
        &frozen_on(runner(), 900),
        &Event::LinkLost {
            grace_until: Some(1000),
        },
        &ctx(400),
    );
    assert!(lost.is_ok(), "{lost:?}");
    let (p, _) = lost.unwrap();
    assert!(matches!(p, Phase::Detached { .. }), "{p:?}");
    let mut j = running_on(runner());
    j.phase = p;
    let back = transition(&j, &Event::Reattached, &ctx(450)).unwrap().0;
    assert_eq!(
        back,
        Phase::Running {
            site: runner(),
            attempt: 1
        }
    );
    j.phase = back;
    let again = transition(&j, &froze(900), &ctx(451));
    assert!(again.is_ok(), "{again:?}");
    assert!(matches!(again.unwrap().0, Phase::Frozen { .. }));
}

// [D] pure: the hub starts again with the frozen unit here alive: the job stays frozen and the freeze is asked again
// (the effect is idempotent); a second start changes nothing
#[test]
fn a_restart_keeps_a_frozen_job_here_frozen_and_freezes_again() {
    let j = frozen_on(Site::Local, 900);
    let once = transition(&j, &Event::HubRestarted { alive: true }, &ctx(500));
    assert!(once.is_ok(), "{once:?}");
    let (p, fx) = once.unwrap();
    assert_eq!(p, j.phase);
    assert_eq!(fx, vec![Effect::Freeze { attempt: 1 }]);
}

// [D] pure: the machine started again (nothing of the unit lives): a restartable job goes back to the queue as a new
// attempt, never straight to running; a job that may not run again ends
#[test]
fn a_reboot_sends_a_frozen_job_back_to_the_queue() {
    let j = frozen_on(Site::Local, 900);
    let r = transition(&j, &Event::HubRestarted { alive: false }, &ctx(500));
    assert!(r.is_ok(), "{r:?}");
    let (p, _) = r.unwrap();
    assert!(j.spec.restartable);
    assert!(
        matches!(
            p,
            Phase::Ready {
                why: Why::New(Some(Requeue::Rebooted)),
                ..
            }
        ),
        "{p:?}"
    );
    let mut once_only = frozen_on(Site::Local, 900);
    once_only.spec.restartable = false;
    let (p, _) = transition(&once_only, &Event::HubRestarted { alive: false }, &ctx(500)).unwrap();
    assert!(ended(&p).is_some(), "{p:?}");
}

// [D] pure: the reason is typed and says what was read: `jobs why` shows its text
#[test]
fn the_reason_names_the_numbers_it_was_read_at() {
    let t = why().text();
    for n in ["1500", "2048", "4000", "20000"] {
        assert!(t.contains(n), "{t}");
    }
}
