//! A runner that refuses a job because its threads, slot family, island, output folder or admission are busy is offered
//! nothing for that job before something there can have changed (the concurrency audit, C3). test-pattern: [D] pure,
//! the queue fed by hand.

use super::*;
use crate::runners::attempts::{ASK_WAIT_S, EVICTED, LAST_ATTEMPT_WAIT_S};
use sleipnir::sync::slot::SlotFamily;

/// The refusals that a core more free may end.
fn core_reasons() -> Vec<forseti::WaitReason> {
    vec![
        forseti::WaitReason::Threads,
        forseti::WaitReason::IslandBusy,
        forseti::WaitReason::Busy,
    ]
}

/// The refusals whose end is an attempt finishing on the runner: it sends no room with them.
fn busy_reasons() -> Vec<forseti::WaitReason> {
    let mut all = core_reasons();
    all.push(slots_read(&job("x1", Priority::P3, 64), "x2"));
    all
}

/// The refusal of JOB because running jobs read every checkout slot of its family, HOLDER the first of them.
fn slots_read(job: &Submit, holder: &str) -> forseti::WaitReason {
    forseti::WaitReason::State {
        dir: std::path::Path::new("/r/slots").join(SlotFamily::of(&job.spec).id()),
        holder: forseti::JobId(holder.into()),
    }
}

/// Job ID of PROJECT: jobs of one project share a slot family here, jobs of two projects do not.
pub(super) fn of_project(id: &str, project: &str) -> Submit {
    let mut s = job(id, Priority::P3, 64);
    s.spec.project = ProjectId::from(project);
    s.spec.timeout_s = 600;
    s
}

/// r1 refuses JOB for REASON at NOW.
fn refuses(q: &Queue, job: &str, reason: forseti::WaitReason, now: u64) {
    let r = current(q, job);
    let why = format!("{reason:?}");
    let reason = Some(reason);
    frame(q, "r1", Frame::Refuse { r, why, reason }, now);
}

/// Where x1 is after r1 asked for a job at NOW.
pub(super) fn offered(q: &Queue, now: u64) -> Option<String> {
    pull_now(q, "r1", now);
    placed(q, now)
}

/// r1 admitted HOLDERS (each a job and its project) and started them if START; then it was offered x1 of project p1 and
/// did not answer yet.
pub(super) fn offered_beside(q: &Arc<Queue>, holders: &[(&str, &str)], start: bool) -> Submit {
    add(q, "r1", 600);
    hello(q, "r1", true, 100);
    ready(q, "r1", 8000, &[], &[], 100);
    for (id, project) in holders {
        q.submit_on_owner(of_project(id, project), 100);
        tick_pulling(q, "r1", 100, 1);
        let r = current(q, id);
        admitted(q, "r1", &r, 256, 100);
        if start {
            started(q, "r1", &r, 100);
        }
    }
    let x1 = of_project("x1", "p1");
    q.submit_on_owner(x1.clone(), 101);
    assert_eq!(offered(q, 101).as_deref(), Some("r1"));
    x1
}

/// [`offered_beside`] with HOLDERS started, and r1 refused x1 because the first of them reads its slots.
fn waits_for_a_slot(q: &Arc<Queue>, holders: &[(&str, &str)]) {
    let x1 = offered_beside(q, holders, true);
    refuses(q, "x1", slots_read(&x1, holders[0].0), 102);
    assert_eq!(offered(q, 102), None);
}

/// The attempt of job ID on r1 ends at NOW.
pub(super) fn ends(q: &Queue, id: &str, now: u64) {
    let r = current(q, id);
    let result = json!({ "verdict": "Pass" });
    frame(q, "r1", Frame::Finished { r, result }, now);
}

/// TEST with a queue of its own.
fn with_queue(test: impl FnOnce(&TestQueue)) {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            test(&q);
        })
    })
    .unwrap();
}

/// Job x1 offered to r1, which refuses it with REASON and sends nothing else: each tick and `ready` after makes no offer.
fn busy_refused(q: &Queue, reason: &forseti::WaitReason) {
    // the runner pulls (a job that ran before it may have used up the pull of its hello)
    pull_now(q, "r1", 100);
    q.submit_on_owner(job("x1", Priority::P3, 64), 100);
    assert_eq!(placed(q, 100).as_deref(), Some("r1"));
    let r = current(q, "x1");
    frame(
        q,
        "r1",
        Frame::Refuse {
            r,
            why: format!("{reason:?}"),
            reason: Some(reason.clone()),
        },
        101,
    );
    for now in 101..106 {
        ready(q, "r1", 8000, &[], &[], now);
        assert_eq!(
            placed(q, now),
            None,
            "{reason:?} at {now}: an offer again with nothing changed there"
        );
    }
}

// [D] pure: the job is offered to that runner again when an attempt finishes there, and not before
#[test]
fn a_busy_refusal_holds_the_job_off_the_runner_until_an_attempt_there_finishes() {
    for reason in busy_reasons() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let dir = tempfile::tempdir().unwrap();
                let (q, _rx) = test_queue(b, dir.path(), None, true);
                add(&q, "r1", 600);
                hello(&q, "r1", true, 100);
                ready(&q, "r1", 8000, &[], &[], 100);
                q.submit_on_owner(job("x2", Priority::P3, 64), 99);
                q.tick(99);
                busy_refused(&q, &reason);
                finished_on(&q, "r1", "x2", "Pass", 106);
                ready(&q, "r1", 8000, &[], &[], 107);
                assert_eq!(
                    placed(&q, 107).as_deref(),
                    Some("r1"),
                    "{reason:?}: offered again after a finish there"
                );
            })
        })
        .unwrap();
    }
}

// [D] pure: a core more free on the runner (a program that is not ours ended: no attempt of ours finished) ends the hold
#[test]
fn a_busy_refusal_ends_when_the_runner_reads_a_core_more_free() {
    for reason in core_reasons() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let dir = tempfile::tempdir().unwrap();
                let (q, _rx) = test_queue(b, dir.path(), None, true);
                add(&q, "r1", 600);
                hello(&q, "r1", true, 100);
                ready(&q, "r1", 8000, &[], &[], 100);
                busy_refused(&q, &reason);
                // the controller held (a core was short) and fills again: the state goes from hold to fill
                read_room(&q, "r1", 8000, true, 106);
                read_room(&q, "r1", 8000, false, 107);
                assert_eq!(
                    placed(&q, 107).as_deref(),
                    Some("r1"),
                    "{reason:?}: offered again after a core came free: {:?}",
                    q.row_on_owner("x1").unwrap().waiting
                );
            })
        })
        .unwrap();
    }
}

// [D] pure: a new link ends the hold, as for a probe refusal
#[test]
fn a_busy_refusal_ends_with_a_new_link() {
    for reason in busy_reasons() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let dir = tempfile::tempdir().unwrap();
                let (q, _rx) = test_queue(b, dir.path(), None, true);
                add(&q, "r1", 600);
                hello(&q, "r1", true, 100);
                ready(&q, "r1", 8000, &[], &[], 100);
                busy_refused(&q, &reason);
                hello(&q, "r1", true, 106);
                ready(&q, "r1", 8000, &[], &[], 106);
                assert_eq!(
                    placed(&q, 106).as_deref(),
                    Some("r1"),
                    "{reason:?}: offered again after a new link"
                );
            })
        })
        .unwrap();
    }
}

// [D] pure: a job refused for the checkout slots of its family is offered again when a job of that family ends, and not when
// a job of another family does: the slots are in use as before, and the runner would refuse it again (a build was offered
// and refused 9 times while one job held the slots)
#[test]
fn an_end_in_another_slot_family_offers_no_job_again() {
    with_queue(|q| {
        waits_for_a_slot(q, &[("x2", "p1"), ("x3", "p2")]);
        ends(q, "x3", 103);
        assert_eq!(offered(q, 103), None, "x2 reads the slots still");
        ends(q, "x2", 104);
        assert_eq!(offered(q, 104).as_deref(), Some("r1"));
    });
}

// [D] pure: a runner that held (its disk was slow) and fills again has the same slots in use
#[test]
fn a_runner_that_fills_again_offers_no_job_whose_slot_is_held() {
    with_queue(|q| {
        waits_for_a_slot(q, &[("x2", "p1")]);
        read_room(q, "r1", 8000, true, 103);
        read_room(q, "r1", 8000, false, 104);
        assert_eq!(offered(q, 104), None, "x2 reads the slots still");
        ends(q, "x2", 105);
        assert_eq!(offered(q, 105).as_deref(), Some("r1"));
    });
}

// [D] pure: an admitted job that the runner gives back (the result it starts from is gone) let go of its slot, and no
// `finished` says so
#[test]
fn a_holder_that_is_given_back_frees_its_slot() {
    with_queue(|q| {
        let x1 = offered_beside(q, &[("x2", "p1")], false);
        refuses(q, "x1", slots_read(&x1, "x2"), 102);
        assert_eq!(offered(q, 102), None);
        let gone = forseti::WaitReason::ResultGone {
            name: forseti::results::Name::new("x9", "target"),
            why: forseti::results::Gone::PowerLoss,
        };
        refuses(q, "x2", gone, 103);
        // x2 is in the queue again, before x1: one pull for each of them
        tick_pulling(q, "r1", 103, 2);
        assert_eq!(offered(q, 103).as_deref(), Some("r1"));
    });
}

// [D] pure: the refusal names the first holder only; the end of any holder of the family frees a slot
#[test]
fn each_holder_of_the_family_frees_a_slot() {
    with_queue(|q| {
        waits_for_a_slot(q, &[("x2", "p1"), ("x4", "p1")]);
        ends(q, "x4", 103);
        assert_eq!(offered(q, 103).as_deref(), Some("r1"));
    });
}

// [D] pure: a refused job had no slot, so its refusal frees none: else two refused jobs free each other without end
#[test]
fn a_refused_job_frees_no_slot() {
    with_queue(|q| {
        waits_for_a_slot(q, &[("x2", "p1")]);
        let x5 = of_project("x5", "p1");
        q.submit_on_owner(x5.clone(), 103);
        assert_eq!(offered(q, 103), None);
        refuses(q, "x5", slots_read(&x5, "x2"), 103);
        for now in 104..107 {
            assert_eq!(offered(q, now), None, "at {now}");
            let x5 = q.row_on_owner("x5").unwrap().machine;
            assert_eq!(x5, None, "x5 at {now}");
        }
    });
}

// [D] pure: the runner reads the holders when it takes the offer. A holder that ends before the answer goes out has freed the
// slot already, and no later end tells of it: the refusal is old, and the job is offered once more. An end in another
// family makes no refusal old
#[test]
fn a_refusal_that_crosses_the_end_of_its_holder_holds_nothing() {
    with_queue(|q| {
        let x1 = offered_beside(q, &[("x2", "p1"), ("x3", "p2"), ("x4", "p1")], true);
        ends(q, "x2", 102);
        refuses(q, "x1", slots_read(&x1, "x2"), 102);
        assert_eq!(offered(q, 103).as_deref(), Some("r1"), "the refusal is old");
        ends(q, "x3", 104);
        refuses(q, "x1", slots_read(&x1, "x4"), 104);
        assert_eq!(offered(q, 105), None, "x4 reads the slots");
    });
}

// [D] pure: a runner that can not make a job's end gives the attempt up and says nothing. The hub ends such an attempt by
// its own bound (the wall maximum, one ask, no word), and that end frees the slot as well: no job waits for ever
#[test]
fn a_holder_that_the_hub_ends_by_its_own_bound_frees_its_slot() {
    with_queue(|q| {
        waits_for_a_slot(q, &[("x2", "p1")]);
        assert_eq!(offered(q, 701), None, "x2 is asked for its state");
        q.tick(701 + ASK_WAIT_S);
        assert_eq!(offered(q, 702 + ASK_WAIT_S).as_deref(), Some("r1"));
    });
}

/// Job x2 is sent away from r1 at NOW: r1 is told to stop its attempt there, and may be silent about it.
fn sent_away(q: &Queue, now: u64) {
    q.hand(move |b, q, st| {
        let ev = AEvent::Move {
            job: "x2".into(),
            reason: EVICTED,
        };
        let effects = st.attempts.step(now, ev);
        q.apply(b, st, effects, now, &mut vec![]);
        Queue::put_attempts(st, "x2");
    });
}

// [D] pure: a runner that never says that a stopped attempt ended reads the slot for the longest wait, and not for ever
#[test]
fn a_stopped_holder_with_no_word_of_its_end_frees_its_slot_at_the_limit() {
    with_queue(|q| {
        waits_for_a_slot(q, &[("x2", "p1")]);
        sent_away(q, 103);
        let limit = 103 + LAST_ATTEMPT_WAIT_S;
        assert_eq!(offered(q, limit - 1), None, "x2 may run there still");
        // x2 is in the queue again, before x1: one pull for each of them
        tick_pulling(q, "r1", limit, 2);
        assert_eq!(offered(q, limit).as_deref(), Some("r1"));
    });
}

// [D] pure: the stopped attempt is over in the tick that asks for the word of the job's new attempt on another machine:
// the question is about the new one, and the slot of the old one is free
#[test]
fn a_stopped_holder_frees_its_slot_while_its_next_attempt_is_asked() {
    with_queue(|q| {
        waits_for_a_slot(q, &[("x2", "p1")]);
        sent_away(q, 103);
        add(q, "r2", 600);
        hello(q, "r2", true, 104);
        q.tick(104);
        let r = current(q, "x2");
        assert_eq!(r.attempt, 2);
        admitted(q, "r2", &r, 256, 104);
        started(q, "r2", &r, 104);
        // the time box of attempt 2 (600 s) and the wait for attempt 1 are over in one tick
        q.tick(800);
        let asked = q.core(|st| st.attempts.current("x2").and_then(|(_, a)| a.asked));
        assert_eq!(asked, Some(800), "attempt 2 is asked");
        assert_eq!(offered(q, 801).as_deref(), Some("r1"));
    });
}

// [D] pure: the job ended at its stop wait, and the hub does not have its record any more when the runner says that the
// attempt ended: its family is not known, and every refusal for a slot there ends
#[test]
fn the_end_of_a_job_that_the_hub_does_not_have_frees_the_slots() {
    with_queue(|q| {
        waits_for_a_slot(q, &[("x2", "p1")]);
        let r = current(q, "x2");
        q.stop_on_owner("x2", "you", 103).unwrap();
        let late = 103 + jb::STOP_WAIT_S + 1;
        assert_eq!(offered(q, late), None, "r1 did not say that x2 ended");
        assert!(q.core(|st| st.job("x2").is_none()), "x2 is live no more");
        let result = json!({ "verdict": "Cancelled" });
        frame(q, "r1", Frame::Finished { r, result }, late + 1);
        assert_eq!(offered(q, late + 2).as_deref(), Some("r1"));
    });
}
