//! A runner that refuses a health check's canary for a lasting reason (on battery) is not offered a new canary every
//! 2 seconds: the check offers again when the runner's battery changed, and at no other time. A check starts on an event
//! only (a new link, a strike, `check now`, jobs switched on), never by the clock. test-pattern: [D] pure, the queue fed
//! by hand on the virtual clock.

use super::*;

/// Runner NAME says it is ready, ON_BATTERY or not, at NOW.
pub(super) fn ready_battery(q: &Queue, name: &str, on_battery: bool, now: u64) {
    state_with(q, name, 8000, &[], &[], on_battery, now);
}

/// Every canary the check on r1 offers from FROM to TO (a ready frame saying ON_BATTERY and a tick every 2 s),
/// each refused as the runner does on battery. The ids, in order.
pub(super) fn offers(q: &Queue, from: u64, to: u64, on_battery: bool) -> Vec<String> {
    let mut seen: Vec<String> = vec![];
    for now in (from..=to).step_by(2) {
        ready_battery(q, "r1", on_battery, now);
        q.tick(now);
        if let Some(id) = canary_of(q, "r1")
            && !seen.contains(&id)
        {
            let job = id.clone();
            // read without a panic on the owner thread: a canary that has no attempt fails here, by name
            let r = q.core(move |st| {
                st.attempts.current(&job).map(|(attempt, a)| JobRef {
                    job: job.clone(),
                    attempt,
                    nonce: a.nonce,
                })
            });
            let r = r.unwrap_or_else(|| panic!("{now}: canary {id} has no attempt"));
            frame(
                q,
                "r1",
                Frame::Refuse {
                    r,
                    why: "on battery".into(),
                    reason: Some(forseti::WaitReason::OnBattery),
                },
                now,
            );
            seen.push(id);
        }
    }
    seen
}

// [D] pure, the virtual clock a loop variable: a runner on battery refuses every canary at once; the check offers one in
// its whole wait, not one every 2 seconds (60), and never after a hold: only the battery changing offers another
#[test]
fn a_runner_on_battery_gets_one_canary_in_one_check() {
    let mut check = Check {
        started: 100,
        canary: None,
        last_offer: 0,
        refused: None,
        facts: Facts::default(),
    };
    let mut offered = 0;
    for now in 100..100 + health::CHECK_WAIT_S {
        // a new `state` frame each second: no refusal on battery is offered again for it
        let v = forseti::attempt::Version {
            epoch: 1,
            counter: now,
        };
        if check.may_offer(Some(true), v, now) {
            offered += 1;
            check.last_offer = now;
            // refused at once, as the runner does on battery
            check.canary = None;
            check.refused = Some(Refused {
                on_battery: Some(true),
                state_version: None,
            });
        }
    }
    assert_eq!(
        offered,
        1,
        "one canary in {} s on battery",
        health::CHECK_WAIT_S
    );
    assert!(
        check.may_offer(Some(false), Default::default(), 100 + health::CHECK_WAIT_S),
        "the battery changing offers another"
    );
}

// [D] pure (the runner faults of 2026-12-20: "turned down: needs 0 MiB of memory; -764 MiB is free for jobs ... the next
// waits for the battery to change", and the check could not tell for its whole wait): a canary turned down for the
// runner's load is offered again at the runner's next `state` frame, not at a battery change
#[test]
fn a_canary_turned_down_for_room_is_offered_again_at_the_next_state() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready_battery(&q, "r1", false, 100);
            q.check_now_on_owner("r1");
            q.tick(100);
            let first = canary_of(&q, "r1").expect("the check offered a canary");
            let job = first.clone();
            let r = q
                .core(move |st| {
                    st.attempts.current(&job).map(|(attempt, a)| JobRef {
                        job: job.clone(),
                        attempt,
                        nonce: a.nonce,
                    })
                })
                .expect("the canary has an attempt");
            frame(
                &q,
                "r1",
                Frame::Refuse {
                    r,
                    why: "no room".into(),
                    reason: Some(forseti::WaitReason::NoRoom {
                        need_mib: 0,
                        free_mib: -764,
                    }),
                },
                100,
            );
            q.tick(102);
            assert_eq!(
                canary_of(&q, "r1"),
                None,
                "no new canary before a new state"
            );
            // the battery stays as it was; the runner's next state (its room changed) is the event
            say_state(&q, "r1", 104, true, None, |_| {});
            q.tick(104);
            assert!(
                canary_of(&q, "r1").is_some_and(|c| c != first),
                "a new canary at the runner's next state"
            );
        })
    })
    .unwrap();
}

// [D] pure (the fleet's bench row, 2026-12-23): two checks of one runner in the same second give their canaries two ids.
// A runner refuses an id that another placement holds, with no typed reason, and that is a strike against a healthy
// runner. An id has only letters and digits (a runner takes no other job id) and says that it is a health check's
#[test]
fn two_checks_in_one_second_have_two_canary_ids() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r-1", 600);
            hello(&q, "r-1", true, 100);
            ready_battery(&q, "r-1", false, 100);
            let ids: Vec<String> = (0..2)
                .map(|n| {
                    q.check_now_on_owner("r-1");
                    q.tick(100);
                    let id = canary_of(&q, "r-1").unwrap_or_else(|| panic!("check {n}: no canary"));
                    check_answered(&q, "r-1", "pass", 100);
                    assert!(!checking(&q, "r-1"), "check {n} ended");
                    id
                })
                .collect();
            for id in &ids {
                assert!(
                    id.starts_with("healthr1") && id.chars().all(|c| c.is_ascii_alphanumeric()),
                    "{id}"
                );
            }
            assert_ne!(ids[0], ids[1], "each check has a canary id of its own");
        })
    })
    .unwrap();
}

/// Whether runner NAME has a check under way.
pub(super) fn checking(q: &Queue, name: &str) -> bool {
    let name = name.to_string();
    q.core(move |st| st.runners[&name].check.is_some())
}

// [D] pure, the virtual clock a loop variable (the user, 2026-12-14: 637 canary jobs a day): a runner whose check passed
// is never checked again by the clock, however many hours pass with ticks and ready frames
#[test]
fn a_healthy_runner_is_never_checked_by_the_clock() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready_battery(&q, "r1", false, 100);
            // the hello made its check due: it runs and its canary passes
            q.tick(100);
            assert!(checking(&q, "r1"), "the new link starts a check");
            check_answered(&q, "r1", "Pass", 101);
            assert!(!checking(&q, "r1"), "the pass ended the check");
            // eight hours, a tick and a ready frame every 20 s: no check starts
            for now in (200..200 + 8 * 3600).step_by(20) {
                ready_battery(&q, "r1", false, now);
                q.tick(now);
                assert!(!checking(&q, "r1"), "a check started by the clock at {now}");
            }
        })
    })
    .unwrap();
}

// [D] pure: a check is due on a link, and again on a strike and on `check now`
#[test]
fn a_new_link_and_a_strike_make_a_check_due() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            let due = |q: &Queue| q.core(|st| st.runners["r1"].next_check);
            assert_eq!(due(&q), 0, "none due before a link");
            hello(&q, "r1", true, 100);
            assert_ne!(due(&q), 0, "a hello makes one due");
            q.core(|st| st.runners.get_mut("r1").unwrap().next_check = 0);
            q.core(|st| {
                let v = forseti::Verdict::Infra(forseti::classify::infra::SETUP.into());
                Queue::strike_of(st, "r1", &v, 300);
            });
            assert_ne!(due(&q), 0, "a strike makes one due");
            q.core(|st| st.runners.get_mut("r1").unwrap().next_check = 0);
            q.check_now_on_owner("r1");
            assert_ne!(due(&q), 0, "`check now` makes one due");
        })
    })
    .unwrap();
}

// [D] pure (the update of 2026-12-14: after the hub's restart the first job waited 5 minutes, "its runner's health check has
// not passed yet"): a link made while a retry timer of an older check still runs makes the check due at once, so the
// first job after a restart never waits for that timer
#[test]
fn a_new_link_makes_the_check_due_at_once_whatever_a_retry_timer_says() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            // a check that could not tell left its retry 300 s ahead
            q.core(|st| st.runners.get_mut("r1").unwrap().next_check = 100 + health::RETRY_S);
            hello(&q, "r1", true, 100);
            ready_battery(&q, "r1", false, 100);
            q.tick(100);
            assert!(checking(&q, "r1"), "the link started its check at once");
        })
    })
    .unwrap();
}

// [D] pure (the user, 2026-12-14: the laptop's runner has jobs off and refused each canary): this machine's own runner
// with its jobs off is offered no canary; its check starts when they are switched on
#[test]
fn this_machines_runner_with_jobs_off_gets_no_canary_until_they_are_on() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let jobs = |on: bool, now: u64| {
                q.switches_on_owner(
                    runstav::methods::runners::SwitchParams {
                        jobs: Some(on),
                        ..Default::default()
                    },
                    now,
                )
            };
            jobs(false, 99);
            add(&q, LOCAL, 600);
            hello(&q, LOCAL, true, 100);
            for now in (100..=120).step_by(2) {
                ready_battery(&q, LOCAL, false, now);
                q.tick(now);
            }
            assert!(!checking(&q, LOCAL), "no check with jobs off");
            jobs(true, 122);
            q.tick(122);
            assert!(checking(&q, LOCAL), "a check once jobs are on");
            assert!(canary_of(&q, LOCAL).is_some());
        })
    })
    .unwrap();
}

// [D] pure: a canary the runner turns down on battery leaves its reason in the check's facts at once, in words, and
// the check's result says it
#[test]
fn a_canary_turned_down_on_battery_gives_the_check_its_reason() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready_battery(&q, "r1", true, 100);
            q.check_now_on_owner("r1");
            assert_eq!(offers(&q, 100, 104, true).len(), 1, "one canary, refused");
            let said = q.core(|st| {
                let c = st.runners["r1"].check.as_ref().expect("the check runs");
                (c.facts.turned_down.clone(), health::judge(&c.facts))
            });
            assert_eq!(said.0.as_deref(), Some("on battery"));
            // the runner's own answer (turned down) is no fact of its health, and says its reason, whatever else did not
            // answer yet
            let health::Judged::Unknown(text) = said.1 else {
                panic!("a canary turned down is no failure: {:?}", said.1);
            };
            assert!(text.contains("turned down: on battery"), "{text}");
            assert!(!text.contains("didn't finish"), "{text}");
        })
    })
    .unwrap();
}

// [D] pure (audit A1, 2026-12-18): a canary the runner refuses with text and no typed reason (a register that does not
// parse, a bundle that lacks a helper) puts that text in the check's result: a failure that names it, not "didn't finish"
#[test]
fn a_canary_refused_with_text_shows_that_text_in_the_check() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready_battery(&q, "r1", false, 100);
            q.check_now_on_owner("r1");
            q.tick(100);
            let id = canary_of(&q, "r1").expect("the check offered a canary");
            let job = id.clone();
            let r = q
                .core(move |st| {
                    st.attempts.current(&job).map(|(attempt, a)| JobRef {
                        job: job.clone(),
                        attempt,
                        nonce: a.nonce,
                    })
                })
                .expect("the canary has an attempt");
            frame(
                &q,
                "r1",
                Frame::Refuse {
                    r,
                    why: "the runner bundle lacks `drgnx-njosn`".into(),
                    reason: None,
                },
                100,
            );
            let judged = q.core(|st| {
                let c = st.runners["r1"].check.as_ref().expect("the check runs");
                health::judge(&c.facts)
            });
            let health::Judged::Fail(text) = judged else {
                panic!("a canary refused with text is a failure: {judged:?}");
            };
            assert!(
                text.contains("the runner bundle lacks `drgnx-njosn`"),
                "{text}"
            );
            assert!(!text.contains("didn't finish"), "{text}");
        })
    })
    .unwrap();
}

// [D] pure (audit A4 with the manager's event rule, 2026-12-18): a health check that ends tells the users' connections the
// event `runners/health-ended` with the runner, the verdict and the reason, so that a command waits on it and never polls
#[test]
fn a_health_check_that_ends_is_told_to_the_users_connections() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let told = std::sync::Arc::new(std::sync::Mutex::new(
                Vec::<(String, serde_json::Value)>::new(),
            ));
            let t = told.clone();
            q.keys
                .set_tell(move |e, d| saman::lock(&t).push((e.to_string(), d)));
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready_battery(&q, "r1", false, 100);
            q.tick(100);
            check_answered(&q, "r1", "Pass", 101);
            let got: Vec<_> = saman::lock(&told)
                .iter()
                .filter(|(e, _)| e == "runners/health-ended")
                .cloned()
                .collect();
            assert_eq!(got.len(), 1, "one event for the one check: {got:?}");
            assert_eq!(
                got[0].1,
                serde_json::json!({"name": "r1", "verdict": "pass", "reason": ""})
            );
        })
    })
    .unwrap();
}

// [D] pure: the runner's battery changing is what the refusal waits for: the next canary is offered at the next
// tick after the 2 s gap, not after the hold
#[test]
fn a_runner_that_leaves_battery_is_offered_a_canary_at_once() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready_battery(&q, "r1", true, 100);
            q.check_now_on_owner("r1");
            let first = offers(&q, 100, 104, true);
            assert_eq!(first.len(), 1, "one canary while it stays on battery");
            ready_battery(&q, "r1", false, 106);
            q.tick(106);
            let now = canary_of(&q, "r1");
            assert!(
                now.is_some_and(|c| c != first[0]),
                "a new canary once the battery changed"
            );
        })
    })
    .unwrap();
}
