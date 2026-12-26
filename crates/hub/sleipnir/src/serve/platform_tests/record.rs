//! An attempt's record on the runner (runners repair, batch 6 part 2): `attempt.json` is the one place an attempt's
//! phase is kept, and `Serve::attempt_step` is the one writer. The hub's list holds and reaps, a cancel and an end move
//! the record, the hub's `done` closes it, and a restart reads it back.
//!
//! test-pattern: [D] `serve` driven by hand over the fake platform; no clock (a deadline is set in the record).

use super::*;
use forseti::attempt::{Cause, Phase, Release};

/// The files the runner kept as an attempt's state before its record held it all.
const OLD_STATE_FILES: [&str; 4] = ["held", "collected", "cancelled", "unit-look-failed"];

fn key() -> (String, u32) {
    ("j1".to_string(), 1)
}

/// The phase of attempt j1 in S's memory.
fn phase(s: &Serve<Out>) -> Option<Phase> {
    s.live.get(&key()).map(|l| l.meta.record.phase)
}

/// The phase of attempt j1 in its folder (what a restart reads).
fn on_disk(b: &saman::Blocking, d: &Path) -> Phase {
    let dir = attempts::dir(&d.join("root"), "j1", 1);
    attempts::read_meta(b, &dir).unwrap().record.phase
}

/// Panics when the attempt's folder holds a file that was state before the record.
fn no_old_state_file(b: &saman::Blocking, d: &Path, when: &str) {
    let dir = attempts::dir(&d.join("root"), "j1", 1);
    for name in OLD_STATE_FILES {
        assert!(
            !eitri::fs::present(b, dir.join(name)),
            "{when}: the folder holds `{name}`: the record is the one state"
        );
    }
}

/// A serve that starts again beside the runner folder of D.
fn again(b: &saman::Blocking, d: &Path, up: Up) -> Started {
    serve_up(
        b,
        d,
        MachineRole::Dedicated,
        Shared::default(),
        None,
        None,
        up,
    )
}

/// [D] (the restart story of a hold: the record is the memory) A running attempt the hub's list does not name is held,
/// with a deadline that the next list does not grow, and the hold is in its record: a `serve` that starts again beside
/// it holds it with the same deadline, and one the hub names again is held no more, after a restart either.
#[test]
fn a_hold_stands_across_a_serve_restart_with_its_deadline() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, _, _, up) = running_j1(b, d.path());
        let Some(Phase::Started { at: launched }) = phase(&s) else {
            panic!("a running attempt is started: {:?}", phase(&s));
        };
        s.handle(b, Frame::Named { attempts: vec![] });
        let Some(Phase::Held { until, .. }) = phase(&s) else {
            panic!("the attempt the hub does not name is held: {:?}", phase(&s));
        };
        s.handle(b, Frame::Named { attempts: vec![] });
        assert_eq!(
            phase(&s),
            Some(Phase::Held { launched, until }),
            "the next list does not grow the deadline"
        );
        assert_eq!(
            on_disk(b, d.path()),
            Phase::Held { launched, until },
            "the hold is in the record"
        );
        no_old_state_file(b, d.path(), "held");
        drop(s);
        let (mut s2, _, _, _) = again(b, d.path(), up.clone());
        assert_eq!(
            phase(&s2),
            Some(Phase::Held { launched, until }),
            "a restart reads the hold and its deadline from the record"
        );
        hello(b, &mut s2);
        s2.handle(
            b,
            Frame::Named {
                attempts: vec![jr()],
            },
        );
        assert_eq!(phase(&s2), Some(Phase::Started { at: launched }));
        drop(s2);
        let (s3, _, _, _) = again(b, d.path(), up);
        assert_eq!(
            phase(&s3),
            Some(Phase::Started { at: launched }),
            "a hold the hub ended stays ended after a restart"
        );
    })
    .unwrap();
}

/// [D] (the attempt's end after its grace) A held attempt whose grace has ended is killed as reaped, and once its kill is
/// done its record is closed (the hub does not want it), so the disk plan may take its folder.
#[test]
fn a_held_attempt_past_its_grace_is_reaped_and_its_record_closed() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, _, calls, up) = running_j1(b, d.path());
        s.handle(b, Frame::Named { attempts: vec![] });
        assert!(matches!(phase(&s), Some(Phase::Held { .. })), "held");
        assert!(s.reap_held() == Next::Go);
        assert!(
            saman::lock(&calls).killed.is_empty(),
            "its grace has not ended"
        );
        // the grace ran out
        let Some(Phase::Held { launched, .. }) = phase(&s) else {
            panic!("held");
        };
        if let Some(l) = s.live.get_mut(&key()) {
            l.meta.record.phase = Phase::Held { launched, until: 0 };
        }
        assert!(s.reap_held() == Next::Go);
        assert_eq!(saman::lock(&calls).killed, vec!["j1_1".to_string()]);
        assert_eq!(
            phase(&s),
            Some(Phase::Cancelling {
                launched,
                cause: Cause::Reaped
            })
        );
        no_old_state_file(b, d.path(), "reaped");
        // its unit is down: its end is read, its outputs are given back, and nobody waits for its result
        saman::lock(&up).clear();
        assert!(s.pump(b, true) == Next::Go);
        assert_eq!(
            on_disk(b, d.path()),
            Phase::Closed {
                why: Release::HubDropped
            }
        );
        no_old_state_file(b, d.path(), "closed");
    })
    .unwrap();
}

/// [D] A cancel of a running attempt stops its unit, and its end keeps the result for the hub (as cancelled); the hub's
/// `done` closes the record. At each step the folder holds no `held`, `collected`, `cancelled` or `unit-look-failed`.
#[test]
fn a_cancelled_attempt_is_kept_for_the_hub_and_closed_by_its_done() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, up) = running_j1(b, d.path());
        s.handle(b, Frame::Cancel { r: jr() });
        assert_eq!(saman::lock(&calls).killed, vec!["j1_1".to_string()]);
        assert!(matches!(
            phase(&s),
            Some(Phase::Cancelling {
                cause: Cause::Cancelled,
                ..
            })
        ));
        assert!(matches!(
            on_disk(b, d.path()),
            Phase::Cancelling {
                cause: Cause::Cancelled,
                ..
            }
        ));
        no_old_state_file(b, d.path(), "cancelling");
        saman::lock(&up).clear();
        assert!(s.pump(b, true) == Next::Go);
        assert!(
            out.take()
                .iter()
                .any(|f| matches!(f, Frame::Finished { .. })),
            "the hub hears the end"
        );
        assert_eq!(
            on_disk(b, d.path()),
            Phase::Kept {
                cause: Cause::Cancelled
            }
        );
        no_old_state_file(b, d.path(), "kept");
        assert!(phase(&s).is_none(), "nothing of it is live");
        s.handle(b, Frame::Done { r: jr() });
        assert_eq!(
            on_disk(b, d.path()),
            Phase::Closed {
                why: Release::Collected
            }
        );
        no_old_state_file(b, d.path(), "collected");
    })
    .unwrap();
}

/// [D] (the hub's stop cuts its links and waits for no runner) A result that went out just before the link's end, and that no
/// `done` answered, goes again: the next `serve` lists the attempt as finished, and its attach sends the same `finished`.
/// The hub's `done` then closes it. The hub's half is
/// `a_build_that_ends_while_the_hub_restarts_is_ended_once_and_a_queued_job_stays_queued`.
#[test]
fn a_result_that_no_done_answered_goes_again_after_the_next_hello() {
    let finished = |out: &Out| {
        out.take().into_iter().find_map(|f| match f {
            Frame::Finished { r, result } => Some((r, result)),
            _ => None,
        })
    };
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _, up) = running_j1(b, d.path());
        s.handle(b, Frame::Cancel { r: jr() });
        saman::lock(&up).clear();
        assert!(s.pump(b, true) == Next::Go);
        let first = finished(&out).expect("the first `finished`");
        drop(s);

        let (mut s2, out2, _, _) = again(b, d.path(), up);
        hello(b, &mut s2);
        let listed = out2.take().into_iter().find_map(|f| match f {
            Frame::HelloOk { attempts, .. } => attempts.into_iter().find(|a| a.r == jr()),
            _ => None,
        });
        assert_eq!(listed.map(|a| a.state), Some(hofr::AttemptState::Finished));
        s2.handle(
            b,
            Frame::Attach {
                r: jr(),
                log_offset: 0,
            },
        );
        assert!(s2.pump(b, true) == Next::Go);
        assert_eq!(finished(&out2), Some(first), "the same end, once more");
        s2.handle(b, Frame::Done { r: jr() });
        assert_eq!(
            on_disk(b, d.path()),
            Phase::Closed {
                why: Release::Collected
            }
        );
    })
    .unwrap();
}

/// [D] (proof run ipf7, 2026-12-15T19:49:38Z: after a redial the hub logged "a listed attempt ... which the hub never gave
/// it: ignored" for 25 old folders) The hello's inventory lists what the hub may still want: an attempt whose result the
/// hub has not taken is listed (kept), and one the hub took (`done`, the record closed) is not: its folder waits for its
/// cleanup and says nothing to a hub that forgot the job.
#[test]
fn the_hello_lists_no_attempt_whose_record_is_closed() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, _out, _, up) = running_j1(b, d.path());
        s.handle(b, Frame::Cancel { r: jr() });
        saman::lock(&up).clear();
        assert!(s.pump(b, true) == Next::Go);
        // one serve per hub and runner folder: the first ends before the next one starts
        drop(s);
        let listed = |b: &saman::Blocking, up: &Up| {
            let (mut s2, out2, _, _) = again(b, d.path(), up.clone());
            hello(b, &mut s2);
            out2.take()
                .into_iter()
                .find_map(|f| match f {
                    Frame::HelloOk { attempts, .. } => Some(attempts),
                    _ => None,
                })
                .expect("a hello-ok")
        };
        assert!(
            listed(b, &up).iter().any(|a| a.r == jr()),
            "the kept attempt is listed: the hub may still want its result"
        );
        // the hub collects the result from the restarted serve
        let (mut s4, _, _, _) = again(b, d.path(), up.clone());
        hello(b, &mut s4);
        s4.handle(b, Frame::Done { r: jr() });
        assert_eq!(
            on_disk(b, d.path()),
            Phase::Closed {
                why: Release::Collected
            }
        );
        drop(s4);
        assert!(
            listed(b, &up).iter().all(|a| a.r != jr()),
            "a closed attempt is not listed"
        );
    })
    .unwrap();
}

/// [D] (fault: an attempt the hub forgot was listed at every hello for a day, "which the hub never gave it: ignored") A
/// kept result is in no `serve`'s memory (it is not live), so the hub's list must reach it in its folder: one the list does
/// not name is closed as dropped by the hub and is listed no more; one the list names stays kept for the hub's `done`.
#[test]
fn a_kept_attempt_the_hubs_list_does_not_name_is_closed() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, _out, _, up) = running_j1(b, d.path());
        s.handle(b, Frame::Cancel { r: jr() });
        saman::lock(&up).clear();
        assert!(s.pump(b, true) == Next::Go);
        assert_eq!(
            on_disk(b, d.path()),
            Phase::Kept {
                cause: Cause::Cancelled
            }
        );
        // the hub names it: kept still
        s.handle(
            b,
            Frame::Named {
                attempts: vec![jr()],
            },
        );
        assert_eq!(
            on_disk(b, d.path()),
            Phase::Kept {
                cause: Cause::Cancelled
            },
            "a kept attempt the hub names waits for its done"
        );
        drop(s);
        // a serve that starts again, and a hub that does not name it
        let (mut s2, out2, _, _) = again(b, d.path(), up.clone());
        hello(b, &mut s2);
        out2.take();
        s2.handle(b, Frame::Named { attempts: vec![] });
        assert_eq!(
            on_disk(b, d.path()),
            Phase::Closed {
                why: Release::HubDropped
            },
            "the hub's list does not name it: closed"
        );
        drop(s2);
        let (mut s3, out3, _, _) = again(b, d.path(), up);
        hello(b, &mut s3);
        let listed = out3
            .take()
            .into_iter()
            .find_map(|f| match f {
                Frame::HelloOk { attempts, .. } => Some(attempts),
                _ => None,
            })
            .expect("a hello-ok");
        assert!(
            listed.iter().all(|a| a.r != jr()),
            "an attempt the hub dropped is not listed again"
        );
    })
    .unwrap();
}

/// [D] A cancel of an attempt that never launched ends it at once: it is collecting with no launch, then its result
/// (cancelled) is kept for the hub.
#[test]
fn a_cancel_before_the_start_ends_the_attempt_and_keeps_its_result() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _, _) = serve(b, d.path());
        hello(b, &mut s);
        offer(b, &mut s);
        out.take();
        s.handle(b, Frame::Cancel { r: jr() });
        assert!(matches!(
            phase(&s),
            Some(Phase::Collecting {
                launched: None,
                cause: Cause::Cancelled,
                ..
            })
        ));
        assert!(s.pump(b, true) == Next::Go);
        assert!(
            out.take()
                .iter()
                .any(|f| matches!(f, Frame::Finished { .. })),
            "the hub hears the end"
        );
        assert_eq!(
            on_disk(b, d.path()),
            Phase::Kept {
                cause: Cause::Cancelled
            }
        );
        no_old_state_file(b, d.path(), "cancelled before its start");
    })
    .unwrap();
}

/// Puts a large `tmp`, a layer and a file that the job gave back into the attempt's folder.
fn with_scratch(b: &saman::Blocking, d: &Path) -> std::path::PathBuf {
    let dir = attempts::dir(&d.join("root"), "j1", 1);
    for f in ["tmp/nested/storage/layer", "cow/deps/upper/x"] {
        let f = dir.join(f);
        eitri::fs::create_dir_all(b, f.parent().unwrap()).unwrap();
        eitri::fs::write(b, &f, vec![7u8; 1 << 20]).unwrap();
    }
    eitri::fs::write(b, dir.join("returned.tar"), b"tar").unwrap();
    dir
}

fn assert_only_the_records(b: &saman::Blocking, dir: &Path) {
    for gone in ["tmp", "cow"] {
        assert!(!eitri::fs::present(b, dir.join(gone)), "{gone} goes");
    }
    for stays in [attempts::META, attempts::LOG, RESULT, "returned.tar"] {
        assert!(eitri::fs::present(b, dir.join(stays)), "{stays} stays");
    }
}

/// [D] (desktop, 2026-12-25: seven ended jobs held 16 GB each in their `tmp` for a day, and the disk was full) The scratch of
/// an attempt goes when the hub collects it, not a day later; before that it stays. Its log, its result and what it gives
/// back stay for their keep time.
#[test]
fn the_scratch_of_an_attempt_goes_when_the_hub_collects_it() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, _out, _, up) = running_j1(b, d.path());
        let dir = with_scratch(b, d.path());
        s.handle(b, Frame::Cancel { r: jr() });
        saman::lock(&up).clear();
        assert!(s.pump(b, true) == Next::Go);
        assert!(
            eitri::fs::present(b, dir.join("tmp")),
            "kept until the hub has the result"
        );
        s.handle(b, Frame::Done { r: jr() });
        assert_only_the_records(b, &dir);
    })
    .unwrap();
}

/// [D] The restart story of the scratch: the closed record is the memory. A `serve` that ended between the close and the
/// removal leaves the scratch, and the next one removes it at its first settle.
#[test]
fn the_scratch_of_a_closed_attempt_goes_after_a_restart() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, _out, _, up) = running_j1(b, d.path());
        s.handle(b, Frame::Cancel { r: jr() });
        saman::lock(&up).clear();
        assert!(s.pump(b, true) == Next::Go);
        s.handle(b, Frame::Done { r: jr() });
        drop(s);
        let dir = with_scratch(b, d.path());
        let (mut s2, _, _, _) = again(b, d.path(), up);
        hello(b, &mut s2);
        assert!(s2.tick(b) == Next::Go);
        assert_only_the_records(b, &dir);
    })
    .unwrap();
}

/// [D] An attempt that the hub's list does not name closes with no `done`: its scratch goes with the close.
#[test]
fn the_scratch_of_an_attempt_that_the_hub_dropped_goes() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, _out, _, up) = running_j1(b, d.path());
        let dir = with_scratch(b, d.path());
        s.handle(b, Frame::Cancel { r: jr() });
        saman::lock(&up).clear();
        assert!(s.pump(b, true) == Next::Go);
        drop(s);
        let (mut s2, _, _, _) = again(b, d.path(), up);
        hello(b, &mut s2);
        s2.handle(b, Frame::Named { attempts: vec![] });
        assert_only_the_records(b, &dir);
    })
    .unwrap();
}
