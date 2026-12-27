//! test-pattern: pure (D): [`transition`] on a job built by hand and an event. `jobs pause` and `jobs resume`: a queued job
//! is held with its pauser, a running attempt is frozen (here at once, on a runner by a `freeze` effect and the runner's
//! `froze`), and `resume` undoes each; nothing but the store's one writer changes the phase.

use super::phase::{FrozenWhy, Held, Job, Phase, Site, Why};
use super::render;
use super::testkit::*;
use super::transition::{Effect, Event, Reported, transition};

fn runner() -> Site {
    Site::Runner("r1".into())
}

fn user() -> FrozenWhy {
    FrozenWhy::User { by: "you".into() }
}

fn running_on(site: Site) -> Job {
    let mut j = job("x1", &[]);
    j.attempt = 1;
    if site == Site::Local {
        j.room = Some(room(100));
    }
    j.phase = Phase::Running { site, attempt: 1 };
    j
}

fn paused_job() -> Job {
    let mut j = job("x1", &[]);
    j.phase = Phase::Held(Held::Paused {
        by: "you".into(),
        at: 300,
        needs: vec![],
    });
    j
}

/// A dependent paused with NEEDS left (it needs xa and xb).
fn paused_dependent(needs: &[&str]) -> Job {
    let mut j = job("x1", &["xa", "xb"]);
    j.phase = Phase::Held(Held::Paused {
        by: "you".into(),
        at: 300,
        needs: needs.iter().map(|n| n.to_string()).collect(),
    });
    j
}

fn pause() -> Event {
    Event::Paused { by: "you".into() }
}

// [D] pure: a paused attempt waits for the user: no clock ends it, here or on a runner, however long the pause is
#[test]
fn no_clock_ends_an_attempt_that_the_user_paused() {
    for site in [Site::Local, runner()] {
        let mut j = running_on(site.clone());
        j.phase = Phase::Frozen {
            site,
            attempt: 1,
            since: 200,
            deadline: 900,
            why: user(),
        };
        assert_eq!(super::store::due_of(&j.phase, 60), None);
        let (p, fx) = transition(&j, &Event::Clock, &ctx(90_000)).unwrap();
        assert_eq!((p, fx), (j.phase, vec![]));
    }
}

// [D] pure: the answer of `jobs pause` and the row name a job paused only from the freeze on
#[test]
fn a_pause_of_a_running_job_says_paused_only_when_its_machine_froze_it() {
    let on_runner = running_on(runner()).phase;
    assert_eq!(
        render::pause_answer(&on_runner),
        "r1 is asked to pause it; it runs until r1 says that it is paused"
    );
    assert_eq!(render::paused(&on_runner), None);
    let frozen = Phase::Frozen {
        site: runner(),
        attempt: 1,
        since: 200,
        deadline: 900,
        why: user(),
    };
    assert_eq!(render::pause_answer(&frozen), "frozen on r1: paused by you");
    assert_eq!(render::paused(&frozen).as_deref(), Some("paused by you"));
    assert_eq!(
        render::pause_answer(&paused_job().phase),
        "paused by you: `jobs resume` lets it go on"
    );
}

// [D] pure: a queued job paused is held with who and when
#[test]
fn a_queued_job_paused_is_held_with_its_pauser() {
    let mut j = job("x1", &[]);
    j.phase = Phase::Ready {
        why: Why::New(None),
        since: 100,
        deadline: Some(900),
    };
    let r = transition(&j, &pause(), &ctx(300));
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(
        r.unwrap().0,
        Phase::Held(Held::Paused {
            by: "you".into(),
            at: 300,
            needs: vec![]
        })
    );
}

// [D] pure: a job that waits for other jobs is paused too, and keeps the needs that are left (fault: `jobs pause` refused
// a dependent, "can't be paused now: waits for job …")
#[test]
fn a_job_that_waits_for_another_is_paused_and_keeps_its_needs() {
    let mut j = job("x1", &["xa", "xb"]);
    j.phase = Phase::Held(Held::Needs(vec!["xa".into(), "xb".into()]));
    let r = transition(&j, &pause(), &ctx(300));
    assert!(r.is_ok(), "a dependent can be paused: {r:?}");
    let (p, fx) = r.unwrap();
    assert_eq!(p, paused_dependent(&["xa", "xb"]).phase);
    assert_eq!(fx, vec![]);
    assert_eq!(
        Held::Paused {
            by: "you".into(),
            at: 300,
            needs: vec!["xb".into()]
        }
        .needs(),
        ["xb".to_string()],
        "the store's index of waiting jobs reads the needs of a paused dependent"
    );
}

// [D] pure: while it is paused, a need that passes leaves its list, and a need that fails ends it as a need's failure
#[test]
fn a_need_that_ends_while_paused_leaves_the_list_and_a_failed_one_ends_the_job() {
    let passed = Event::NeedEnded {
        job: "xa".into(),
        verdict: forseti::Verdict::Pass,
        no_tree: None,
        ran_on: None,
    };
    let r = transition(&paused_dependent(&["xa", "xb"]), &passed, &ctx(400));
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(r.unwrap().0, paused_dependent(&["xb"]).phase);
    let failed = Event::NeedEnded {
        job: "xb".into(),
        verdict: forseti::Verdict::Red,
        no_tree: None,
        ran_on: None,
    };
    let r = transition(&paused_dependent(&["xb"]), &failed, &ctx(410));
    assert!(r.is_ok(), "{r:?}");
    let (p, _) = r.unwrap();
    assert!(
        matches!(&p, Phase::Ended(e) if matches!(&e.how, super::phase::How::Need { job, .. } if job == "xb")),
        "a failed need ends the paused job: {p:?}"
    );
}

// [D] pure: a paused dependent whose need says that the tree does not compile ends as not run, like one that is not paused
#[test]
fn a_paused_dependent_of_a_tree_that_does_not_compile_is_not_run() {
    let found = Event::NeedEnded {
        job: "xb".into(),
        verdict: forseti::Verdict::Red,
        ran_on: None,
        no_tree: Some(super::phase::By::DoesNotCompile {
            stage: "build".into(),
            job: "xb".into(),
        }),
    };
    let (p, _) = transition(&paused_dependent(&["xb"]), &found, &ctx(410)).unwrap();
    let end = p.ended().expect("it ends");
    assert_eq!(end.not_run(), Some(("build", "xb")), "{end:?}");
}

// [D] pure: resume holds a paused dependent for the needs that are left, and queues it when none is left
#[test]
fn resume_of_a_paused_dependent_waits_for_the_needs_left() {
    let r = transition(&paused_dependent(&["xb"]), &Event::Resumed, &ctx(500));
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(r.unwrap().0, Phase::Held(Held::Needs(vec!["xb".into()])));
    let r = transition(&paused_dependent(&[]), &Event::Resumed, &ctx(500));
    assert!(r.is_ok(), "{r:?}");
    assert!(
        matches!(r.unwrap().0, Phase::Ready { since: 500, .. }),
        "no need left: ready"
    );
}

// [D] pure: resume queues a paused job again, with a fresh wait
#[test]
fn a_resumed_job_is_queued_again() {
    let r = transition(&paused_job(), &Event::Resumed, &ctx(400));
    assert!(r.is_ok(), "{r:?}");
    assert!(
        matches!(r.unwrap().0, Phase::Ready { since: 400, .. }),
        "ready since the resume"
    );
}

// [D] pure: a running attempt here is frozen at once for the user, and the unit's freezer follows as an effect
#[test]
fn a_running_attempt_here_paused_is_frozen_for_the_user() {
    let r = transition(&running_on(Site::Local), &pause(), &ctx(300));
    assert!(r.is_ok(), "{r:?}");
    let (p, fx) = r.unwrap();
    assert!(
        matches!(&p, Phase::Frozen { why, since: 300, .. } if *why == user()),
        "{p:?}"
    );
    assert_eq!(fx, vec![Effect::Freeze { attempt: 1 }]);
}

// [D] pure: an attempt on a runner stays running until the runner says it froze; the hub asks it to
#[test]
fn a_running_attempt_on_a_runner_paused_asks_the_runner_to_freeze() {
    let r = transition(&running_on(runner()), &pause(), &ctx(300));
    assert!(r.is_ok(), "{r:?}");
    let (p, fx) = r.unwrap();
    assert_eq!(
        p,
        Phase::Running {
            site: runner(),
            attempt: 1
        }
    );
    assert_eq!(
        fx,
        vec![Effect::FreezeAsk {
            runner: "r1".into(),
            attempt: 1,
            by: "you".into()
        }]
    );
}

// [D] pure: resume lets a user-frozen attempt go on; a job frozen for the load is not the user's to resume
#[test]
fn resume_thaws_a_user_freeze_and_refuses_a_load_freeze() {
    let mut j = running_on(runner());
    j.phase = Phase::Frozen {
        site: runner(),
        attempt: 1,
        since: 200,
        deadline: 900,
        why: user(),
    };
    let (p, fx) = transition(&j, &Event::Resumed, &ctx(400)).unwrap();
    assert_eq!(
        p,
        Phase::Running {
            site: runner(),
            attempt: 1
        }
    );
    assert_eq!(
        fx,
        vec![Effect::Thaw {
            site: runner(),
            attempt: 1
        }]
    );
    j.phase = Phase::Frozen {
        site: runner(),
        attempt: 1,
        since: 200,
        deadline: 900,
        why: FrozenWhy::Control {
            need_mib: 1,
            signal: None,
            pct: 0,
            disk_mbs: None,
        },
    };
    assert!(transition(&j, &Event::Resumed, &ctx(400)).is_err());
}

// [D] pure: pausing twice changes nothing; resuming a job that is not paused, or pausing one that starts, is refused
#[test]
fn pause_twice_is_nothing_and_the_wrong_state_is_refused() {
    let r = transition(&paused_job(), &pause(), &ctx(500)).unwrap();
    assert_eq!(r.0, paused_job().phase);
    let mut j = job("x1", &[]);
    j.attempt = 1;
    j.phase = Phase::Offered {
        runner: "r1".into(),
        attempt: 1,
    };
    assert!(transition(&j, &pause(), &ctx(300)).is_err());
    assert!(transition(&running_on(runner()), &Event::Resumed, &ctx(300)).is_err());
}

// [D] pure: stop works from a paused job
#[test]
fn a_paused_job_can_be_stopped() {
    let stop = super::phase::Stop {
        by: "you".into(),
        at: 500,
    };
    let (p, _) = transition(&paused_job(), &Event::Stop(stop), &ctx(500)).unwrap();
    assert!(p.ended().is_some());
}

// [D] pure: a restart keeps a paused job paused, twice over (the store holds `Held::Paused`; nothing re-queues it)
#[test]
fn a_restart_keeps_a_paused_job_paused() {
    let mut j = paused_job();
    for now in [500, 600] {
        let (p, fx) = transition(&j, &Event::HubRestarted { found: GONE }, &ctx(now)).unwrap();
        assert_eq!(p, paused_job().phase);
        assert_eq!(fx, vec![]);
        j.phase = p;
    }
}

// [D] pure: a user-frozen attempt on a runner through a hub restart: the hub's attempt detaches, keeping its freeze's start and
// its time box's end, and the runner's list at its hello (the one source of the fact) decides: frozen as before, or going on
#[test]
fn a_user_freeze_on_a_runner_comes_back_after_a_hub_restart() {
    let mut j = running_on(runner());
    j.phase = Phase::Frozen {
        site: runner(),
        attempt: 1,
        since: 200,
        deadline: 900,
        why: user(),
    };
    let step = |j: &mut Job, ev: Event, now: u64| {
        j.phase = transition(j, &ev, &ctx(now)).unwrap().0;
    };
    step(&mut j, Event::HubRestarted { found: ALIVE }, 500);
    step(&mut j, Event::LinkLost { runs_on: true }, 501);
    assert!(
        matches!(&j.phase, Phase::Detached { kept: Some(k), .. } if k.since == 200 && k.deadline == 900),
        "{:?}",
        j.phase
    );
    let listed = Event::Reattached {
        frozen: Some(Reported {
            why: user(),
            box_left_s: 390,
        }),
    };
    let mut back = j.clone();
    step(&mut back, listed, 510);
    assert_eq!(
        back.phase,
        Phase::Frozen {
            site: runner(),
            attempt: 1,
            since: 200,
            deadline: 900,
            why: user()
        },
        "frozen as before: the time box is the one the hub kept"
    );
    // the runner lists it going on (its freeze is gone): running
    step(&mut j, Event::Reattached { frozen: None }, 510);
    assert_eq!(
        j.phase,
        Phase::Running {
            site: runner(),
            attempt: 1
        }
    );
}

// [D] pure: a runner reports a frozen attempt the hub held as running (a hub that lost its record): it is frozen, and its time
// box is what the runner says is left
#[test]
fn a_reported_freeze_the_hub_did_not_know_is_taken_with_the_runners_time_box() {
    let mut j = running_on(runner());
    j.phase = transition(&j, &Event::LinkLost { runs_on: true }, &ctx(500))
        .unwrap()
        .0;
    let ev = Event::Reattached {
        frozen: Some(Reported {
            why: user(),
            box_left_s: 120,
        }),
    };
    let p = transition(&j, &ev, &ctx(510)).unwrap().0;
    assert_eq!(
        p,
        Phase::Frozen {
            site: runner(),
            attempt: 1,
            since: 510,
            deadline: 630,
            why: user()
        }
    );
}
