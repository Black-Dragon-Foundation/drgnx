//! test-pattern: property (P) and pure (D): every job a runner keeps as `wanted` (refused for room, not admitted: the running
//! jobs give memory back for it) ends by an event. The ends are: the runner admits it; the hub withdraws it (it stopped,
//! ended or placed the job elsewhere: it sends a `cancel` for each job a room still holds that it no longer offers there);
//! a new link (the hello) drops them all; and a restart of the runner is a new `RoomOut` with none. Nothing sleeps; the hub
//! and the runner are the pure cores, fed random events.

use forseti::attempt::{RoomOut, RoomView};
use proptest::prelude::*;
use std::collections::BTreeSet;

const JOBS: u8 = 4;

#[derive(Clone, Debug)]
enum Op {
    /// The hub offered the job and the runner refused it for room.
    Refuse(u8, u16),
    /// The machine is read: this much is free for jobs.
    Read(u16),
    /// The runner admitted the job (the hub placed it here).
    PlaceHere(u8),
    /// The hub placed the job on another runner, or stopped it, or it ended: no offer for it here any more.
    Leave(u8),
    /// The link ended and the hub that comes after knows nothing: the hello.
    NewLink,
    /// The runner restarted.
    Restart,
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        4 => (0..JOBS, 1u16..40_000).prop_map(|(j, n)| Op::Refuse(j, n)),
        3 => (0u16..60_000).prop_map(Op::Read),
        2 => (0..JOBS).prop_map(Op::PlaceHere),
        3 => (0..JOBS).prop_map(Op::Leave),
        1 => Just(Op::NewLink),
        1 => Just(Op::Restart),
    ]
}

fn name(j: u8) -> String {
    format!("j{j}")
}

/// The hub's pass: it withdraws every job a room holds that it does not offer here, and the runner ends the row at its
/// `cancel`; the runner says its room when that changed. Repeats until nothing changes.
fn settle(out: &mut RoomOut, seen: &mut RoomView, live: &BTreeSet<String>, free: i64) {
    for _ in 0..8 {
        let dead = seen.withdrawals(|j| live.contains(j));
        for j in &dead {
            out.admitted(j);
        }
        match out.changed(free, false, vec![], None) {
            // the hub takes a room only when it is newer than the last it took
            Some(view) => {
                seen.take(view);
            }
            None if dead.is_empty() => return,
            None => {}
        }
    }
}

proptest! {
    /// [P] After any events, once the hub has passed, a job the runner still wants room for is a job the hub offers here.
    #[test]
    fn no_wanted_job_outlives_the_hubs_offer(ops in proptest::collection::vec(op(), 1..60)) {
        let mut epoch = 1u64;
        let mut out = RoomOut::new(epoch, 64);
        let mut seen = RoomView::default();
        let mut live: BTreeSet<String> = (0..JOBS).map(name).collect();
        let mut free = 0i64;
        settle(&mut out, &mut seen, &live, free);
        for o in ops {
            match o {
                Op::Refuse(j, need) => {
                    // the hub offers only a job it still holds for this runner
                    if live.contains(&name(j)) {
                        let view = out.refused(&name(j), u64::from(need), free);
                        seen.take(view);
                    }
                }
                Op::Read(n) => free = i64::from(n),
                Op::PlaceHere(j) => {
                    if live.remove(&name(j)) {
                        out.admitted(&name(j));
                    }
                }
                Op::Leave(j) => {
                    live.remove(&name(j));
                }
                Op::NewLink => {
                    out.forget_wanted();
                    seen = RoomView::default();
                }
                Op::Restart => {
                    epoch += 1;
                    out = RoomOut::new(epoch, 64);
                    seen = RoomView::default();
                }
            }
            settle(&mut out, &mut seen, &live, free);
            let wanted: BTreeSet<&str> = seen.wanted.iter().map(|w| w.job.as_str()).collect();
            prop_assert!(
                wanted.iter().all(|j| live.contains(*j)),
                "a wanted job the hub does not offer: {:?} (offered {:?})",
                seen.wanted,
                live
            );
            // the runner's own count is the room it said
            prop_assert_eq!(out.waiting_needs_mib().len(), seen.wanted.len());
        }
    }
}

/// [D] pure: for each way a job can leave after its wait row went (free memory rose to its need): the hub placed it on
/// another runner, stopped it, or it ended (no offer here: the hub's `cancel`), the runner admitted it, a new link, a restart.
/// None leaves a wanted row.
#[test]
fn every_way_a_job_leaves_after_its_wait_row_went_ends_its_wanted_row() {
    for path in ["elsewhere", "here", "new-link", "restart"] {
        let mut out = RoomOut::new(1, 64);
        let mut seen = RoomView::default();
        let mut live: BTreeSet<String> = ["x1".to_string()].into();
        settle(&mut out, &mut seen, &live, 1_000);
        seen.take(out.refused("x1", 11_000, 1_000));
        // the memory rises to its need: the room drops the wait row, and the runner still wants the job
        settle(&mut out, &mut seen, &live, 30_000);
        assert!(
            seen.waits.is_empty() && seen.wanted.len() == 1,
            "{path}: {seen:?}"
        );
        match path {
            "elsewhere" => {
                live.clear();
            }
            "here" => {
                live.clear();
                out.admitted("x1");
            }
            "new-link" => {
                out.forget_wanted();
                seen = RoomView::default();
            }
            _ => {
                out = RoomOut::new(2, 64);
                seen = RoomView::default();
            }
        }
        settle(&mut out, &mut seen, &live, 30_000);
        assert!(seen.wanted.is_empty(), "{path}: {:?}", seen.wanted);
        assert!(out.waiting_needs_mib().is_empty(), "{path}");
    }
}

/// [D] pure: the need of a refused job is kept after the room's wait row went, so the running jobs go on giving memory back
/// for it until it is admitted.
#[test]
fn a_refused_job_stays_wanted_after_its_wait_row_went_until_it_is_admitted() {
    let mut out = RoomOut::new(1, 64);
    out.refused("x1", 11_000, 1_000);
    let room = out.changed(30_000, false, vec![], None).unwrap();
    assert!(room.waits.is_empty(), "the need fits: no wait row");
    assert_eq!(out.waiting_needs_mib(), [11_000]);
    assert!(out.admitted("x1"));
    assert!(out.waiting_needs_mib().is_empty());
}

/// [D] pure: a new link drops every wanted row, and the next room says so.
#[test]
fn a_new_link_drops_every_wanted_row() {
    let mut out = RoomOut::new(1, 64);
    out.refused("x1", 11_000, 1_000);
    assert!(out.forget_wanted());
    assert!(out.waiting_needs_mib().is_empty());
    let room = out.changed(1_000, false, vec![], None).unwrap();
    assert!(room.wanted.is_empty());
}
