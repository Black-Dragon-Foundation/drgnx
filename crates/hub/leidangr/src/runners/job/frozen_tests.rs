//! test-pattern: pure (D): [`transition`] on a job built by hand and an event; no store, no clock. A job frozen for other
//! programs' load (job-sizing design §5.5; the user's ruling, 2026-12-14: our jobs give way): `Frozen` is a phase of the
//! job store with one writer, and the freezer and the mark follow it as effects.

use super::phase::{End, FrozenWhy, Job, Kind, Phase, Requeue, Site, Stop, Why};
use super::testkit::*;
use super::transition::{Effect, Event, transition};
use forseti::Verdict;

fn why() -> FrozenWhy {
    FrozenWhy::Control {
        need_mib: 4000,
        signal: Some(forseti::control::Signal::MemSomeSystem),
        pct: 12,
        disk_mbs: None,
    }
}

/// [D] (the user, 2026-12-24) `jobs` and `jobs why` say in plain words that a job is paused, for what, and what it waits
/// for.
#[test]
fn a_paused_job_says_what_for_and_what_it_waits_for() {
    use forseti::control::Signal;
    let control = |signal, pct| {
        FrozenWhy::Control {
            need_mib: 4000,
            signal,
            pct,
            disk_mbs: None,
        }
        .text()
    };
    assert_eq!(
        control(Some(Signal::MemFullWork), 22),
        "paused by its runner: the memory was short (memory pressure 22%); it goes on when its memory fits again"
    );
    assert_eq!(
        control(None, 0),
        "paused by its runner: the memory was short; it goes on when its memory fits again"
    );
    assert_eq!(
        control(Some(Signal::IoFullSystem), 82),
        "paused by its runner: the disk was full of work (82%); it goes on when the disk is calm"
    );
    let of_this_job = FrozenWhy::Control {
        need_mib: 4000,
        signal: Some(Signal::IoFullSystem),
        pct: 82,
        disk_mbs: Some(180),
    };
    assert_eq!(
        of_this_job.text(),
        "paused by its runner: the disk was full of its work (180 MB/s); it goes on when the disk is calm"
    );
    assert_eq!(
        FrozenWhy::Priority {
            need_mib: 4000,
            for_prio: forseti::Priority::P1,
        }
        .text(),
        "paused by its runner for a waiting P1 job; it goes on when that job has its room and its own memory fits"
    );
}

fn runner() -> Site {
    Site::Runner("r1".into())
}

/// [D] The reasons that a hub before the kept room stored still read, in the words of its rows.
#[test]
fn the_reasons_of_an_earlier_hub_still_read() {
    let paused: FrozenWhy =
        serde_json::from_str(r#"{"Priority":{"need_mib":4000,"for_prio":"P1"}}"#).unwrap();
    assert!(
        paused
            .text()
            .starts_with("paused by its runner for a waiting P1 job")
    );
    let waits: forseti::WaitReason =
        serde_json::from_str(r#"{"PriorityRoom":{"prio":1}}"#).unwrap();
    assert_eq!(waits, forseti::WaitReason::PriorityRoom { prio: 1 });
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

// [D] pure (allocator design, 5.3.5): a runner's controller thaws the job itself and says so (`thawed`): the job runs
// again and the hub sends nothing; a job frozen here is let go by the store's effect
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
        if site == Site::Local {
            assert_eq!(fx, vec![Effect::Thaw { site, attempt: 1 }]);
        } else {
            assert_eq!(fx, vec![], "the runner thawed it already");
        }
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

// [D] pure: the link to the runner goes while the attempt is frozen: the job is detached as a running one is, with its freeze's
// start and its time box's end; the runner's list at the next hello decides whether it is frozen still (one source)
#[test]
fn a_frozen_job_whose_link_is_lost_is_detached_and_frozen_again_by_the_runners_list() {
    let lost = transition(
        &frozen_on(runner(), 900),
        &Event::LinkLost { runs_on: true },
        &ctx(400),
    );
    assert!(lost.is_ok(), "{lost:?}");
    let (p, _) = lost.unwrap();
    assert!(
        matches!(&p, Phase::Detached { kept: Some(k), .. } if k.deadline == 900),
        "{p:?}"
    );
    let mut j = running_on(runner());
    j.phase = p;
    let load = FrozenWhy::Control {
        need_mib: 50,
        signal: None,
        pct: 0,
        disk_mbs: None,
    };
    let still = Event::Reattached {
        frozen: Some(super::transition::Reported {
            why: load.clone(),
            box_left_s: 450,
        }),
    };
    let back = transition(&j, &still, &ctx(450)).unwrap().0;
    assert!(
        matches!(&back, Phase::Frozen { deadline: 900, why, .. } if *why == load),
        "{back:?}"
    );
    let gone = transition(&j, &Event::Reattached { frozen: None }, &ctx(450))
        .unwrap()
        .0;
    assert_eq!(
        gone,
        Phase::Running {
            site: runner(),
            attempt: 1
        }
    );
}

// [D] pure: the hub starts again with the frozen unit here alive: the job stays frozen and the freeze is asked again
// (the effect is idempotent); a second start changes nothing
#[test]
fn a_restart_keeps_a_frozen_job_here_frozen_and_freezes_again() {
    let j = frozen_on(Site::Local, 900);
    let once = transition(&j, &Event::HubRestarted { found: ALIVE }, &ctx(500));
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
    let r = transition(&j, &Event::HubRestarted { found: GONE }, &ctx(500));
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
    let (p, _) = transition(&once_only, &Event::HubRestarted { found: GONE }, &ctx(500)).unwrap();
    assert!(ended(&p).is_some(), "{p:?}");
}

// [D] pure: the reason is typed and says what was read: `jobs why` shows its text
#[test]
fn the_reason_names_the_numbers_it_was_read_at() {
    let t = why().text();
    for n in ["12%", "memory"] {
        assert!(t.contains(n), "{t}");
    }
}

fn evicted() -> Event {
    Event::Evicted(super::transition::EvictRun {
        max: 2,
        state: "the machine had 900 MiB of memory available".into(),
    })
}

// [D] pure (audit fault 1): the ladder may pick a frozen attempt as its victim: the job goes back to the queue (it may run
// again) or ends `evicted` (it may not), as a running one does, and never stays `frozen` with no attempt
#[test]
fn a_frozen_attempt_the_ladder_evicts_goes_back_to_the_queue_or_ends_evicted() {
    let mut j = frozen_on(runner(), 900);
    j.spec.restartable = true;
    let (p, fx) = transition(&j, &evicted(), &ctx(300)).unwrap();
    assert!(matches!(p, Phase::Ready { .. }), "{p:?}");
    assert!(fx.contains(&Effect::Forget { attempt: 1 }), "{fx:?}");
    j.spec.restartable = false;
    let (p, _) = transition(&j, &evicted(), &ctx(300)).unwrap();
    assert!(
        matches!(ended(&p), Some(e) if matches!(e.how, super::phase::How::Ran(_))),
        "{p:?}"
    );
}

// [D] pure: a user's pause is no shelter at the last level: the job it froze ends `evicted` and its reason says whose pause it was
#[test]
fn a_paused_attempt_evicted_at_the_last_level_says_who_paused_it() {
    let mut j = frozen_on(runner(), 900);
    j.spec.restartable = false;
    j.phase = Phase::Frozen {
        site: runner(),
        attempt: 1,
        since: 200,
        deadline: 900,
        why: FrozenWhy::User { by: "ana".into() },
    };
    let (p, _) = transition(&j, &evicted(), &ctx(300)).unwrap();
    let text = format!("{:?}", ended(&p).unwrap());
    assert!(text.contains("evicted while paused by ana"), "{text}");
}

// [D] pure (audit fault 1): a frozen attempt the runner reports `oom` ends or goes back larger, as a running one does
#[test]
fn a_frozen_attempt_that_ends_oom_is_handled_as_a_running_one() {
    let mut j = frozen_on(runner(), 900);
    j.spec.restartable = false;
    let run = super::transition::OomRun {
        grant: forseti::OomGrant {
            cap_mib: 1000,
            jobs: 1,
        },
        ceiling_mib: 1000,
        peak_mib: 0,
        most_mib: None,
        mode: forseti::RerunMode::Off,
        max: 0,
        protected: false,
    };
    let (p, _) = transition(&j, &Event::Oom(run), &ctx(300)).unwrap();
    assert!(ended(&p).is_some(), "{p:?}");
}

// [D] pure (audit fault 3): the clock has a time for a frozen attempt: its time box's end, so its end arm runs in the store
#[test]
fn a_frozen_job_is_due_at_its_deadline() {
    let j = frozen_on(runner(), 900);
    assert_eq!(super::store::due_of(&j.phase, 60), Some(900));
}
