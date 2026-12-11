//! A runner that refuses a health check's canary for a lasting reason (on battery) is not offered a new canary every
//! 2 seconds: the check offers again when the runner's battery changed, or after `CANARY_HOLD_S`. test-pattern: [D] pure,
//! the queue fed by hand on the virtual clock.

use super::*;

/// Runner NAME says it is ready, ON_BATTERY or not, at NOW.
fn ready_battery(q: &Queue, name: &str, on_battery: bool, now: u64) {
    let f = Frame::Ready {
        free_mib: 8000,
        mem_available_mib: 7000,
        free_cpu: 8.0,
        psi: Default::default(),
        running: vec![],
        slots: vec![],
        images: vec![],
        on_battery,
        sampled_ms: 0,
    };
    frame(q, name, f, now);
}

/// Every canary the check on r1 offers from FROM to TO (a ready frame saying ON_BATTERY and a tick every 2 s),
/// each refused as the runner does on battery. The ids, in order.
fn offers(q: &Queue, from: u64, to: u64, on_battery: bool) -> Vec<String> {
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

// [D] pure, the virtual clock a loop variable: a runner on battery refuses every canary at once; the check offers at
// most `CHECK_WAIT_S / CANARY_HOLD_S + 1` of them in its whole wait, not one every 2 seconds (60)
#[test]
fn a_runner_on_battery_gets_a_bounded_number_of_canaries_in_one_check() {
    let mut check = Check {
        started: 100,
        canary: None,
        last_offer: 0,
        refused: None,
        facts: Facts::default(),
    };
    let mut offered = 0;
    for now in 100..100 + health::CHECK_WAIT_S {
        if check.may_offer(Some(true), now) {
            offered += 1;
            check.last_offer = now;
            // refused at once, as the runner does on battery
            check.canary = None;
            check.refused = Some(Refused {
                on_battery: Some(true),
                at: now,
            });
        }
    }
    let bound = (health::CHECK_WAIT_S / health::CANARY_HOLD_S + 1) as usize;
    assert!(offered >= 1, "the check offers its first canary");
    assert!(
        offered <= bound,
        "{offered} canaries in {} s on battery, the bound is {bound}",
        health::CHECK_WAIT_S
    );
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
            // the runner's own answer (turned down) is a failure with its reason, whatever else did not answer yet
            let health::Judged::Fail(text) = said.1 else {
                panic!("a canary turned down is a failure: {:?}", said.1);
            };
            assert!(text.contains("turned down: on battery"), "{text}");
            assert!(!text.contains("didn't finish"), "{text}");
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
