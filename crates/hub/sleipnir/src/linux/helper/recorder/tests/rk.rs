//! The live recorder's writer and its end (docs/plans/drgnx/2026-12-17-recorded-keys-phase1.md, Task 9, `r12`).

use std::path::Path;
use std::sync::mpsc;

use super::super::*;
use crate::helper::record::{RecEvent, transition, waiting};
use forseti::recorded::{Loss, LossReason, NoTraceReason, Outcome};
use njosn::{Event, TaskId};

fn gone(i: u32) -> Event {
    Event::Gone {
        task: TaskId {
            tid: i,
            tgid: i,
            start: 1,
        },
    }
}

fn queue(n: u32) -> mpsc::Receiver<Event> {
    let (tx, rx) = mpsc::sync_channel(16);
    for i in 0..n {
        tx.send(gone(i)).unwrap();
    }
    rx
}

/// R12: a file that cannot take the events (a full disk: `/dev/full` answers `ENOSPC` to every write) is a writer error:
/// the recording ends `Incomplete([Writer])`, and the queue is still drained, so no answering thread would block.
#[test]
fn r12_a_full_disk_gives_incomplete_writer() {
    saman::entry(|b| {
        let rx = queue(3);
        let mut seen = 0;
        let r = write_events(b, &rx, Path::new("/dev/full"), |_| seen += 1);
        assert!(r.is_err(), "{r:?}");
        assert_eq!(seen, 3, "every event was drained");
        let rec = [RecEvent::FdTaken, RecEvent::WriterError]
            .into_iter()
            .fold(waiting(1), transition);
        assert_eq!(
            crate::helper::record::outcome(&rec),
            Some(&Outcome::Incomplete(vec![Loss {
                reason: LossReason::Writer,
                path: None
            }]))
        );
    })
    .unwrap();
}

/// A writer that works writes one JSON line per event, in order, and tells how many.
#[test]
fn a_working_writer_writes_one_line_per_event() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join(READS);
        let n = write_events(b, &queue(5), &path, |_| {}).unwrap();
        assert_eq!(n, 5);
        let text = eitri::read_string(b, &path, eitri::SMALL_FILE).unwrap();
        let back: Vec<Event> = text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(back, (0..5).map(gone).collect::<Vec<_>>());
    })
    .unwrap();
}

/// F4: a recording carries the recorder's version with its facts, so the hub's fixed part holds it.
#[test]
fn a_recording_carries_the_recorder_version() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let spec = RecordSpec {
            nonce: 1,
            untraced: None,
            mounts: njosn::MountTable::default(),
            trace: forseti::recorded::TraceSpec::default(),
            tables_dir: None,
            maps: vec![],
            lowers: vec![],
        };
        let rec = conclude(b, &spec, d.path(), Outcome::Complete, None);
        assert_eq!(
            rec.facts.get(crate::helper::facts::RECORDER_KEY),
            Some(&crate::helper::facts::recorder_version())
        );
    })
    .unwrap();
}

/// L1: calls that went on unread (reading was off), and a listener that ended with an error, are typed losses of the
/// recording, not only numbers in its counts.
#[test]
fn unread_or_an_end_error_makes_the_recording_incomplete() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        // an event file with no event: a missing one is a writer loss of its own
        eitri::replace_file(b, &d.path().join(READS), b"").unwrap();
        let spec = RecordSpec {
            nonce: 1,
            untraced: None,
            mounts: njosn::MountTable::default(),
            trace: forseti::recorded::TraceSpec::default(),
            tables_dir: None,
            maps: vec![],
            lowers: vec![],
        };
        let writer_loss = |rec: &Recorded| match &rec.outcome {
            Outcome::Incomplete(l) => l.iter().any(|l| l.reason == LossReason::Writer),
            _ => false,
        };
        let quiet = conclude(
            b,
            &spec,
            d.path(),
            Outcome::Complete,
            Some(njosn::Ended::default()),
        );
        assert!(!writer_loss(&quiet));
        let unread = njosn::Ended {
            unread: 3,
            ..njosn::Ended::default()
        };
        let rec = conclude(b, &spec, d.path(), Outcome::Complete, Some(unread));
        assert!(writer_loss(&rec), "{:?}", rec.outcome);
        let failed = njosn::Ended {
            error: Some(njosn::EndError::Errno(5)),
            ..njosn::Ended::default()
        };
        let rec = conclude(b, &spec, d.path(), Outcome::Complete, Some(failed));
        assert!(writer_loss(&rec), "{:?}", rec.outcome);
    })
    .unwrap();
}

/// The state and the reducer's outcome make one: an untraced stage stays untraced, a loss of either side is kept once.
#[test]
fn the_outcomes_of_the_state_and_the_reducer_merge() {
    let loss = |reason| Loss { reason, path: None };
    assert_eq!(
        merge(
            Outcome::Untraced(NoTraceReason::NoHandoff),
            Outcome::Complete,
            vec![]
        ),
        Outcome::Untraced(NoTraceReason::NoHandoff)
    );
    assert_eq!(
        merge(Outcome::Complete, Outcome::Complete, vec![]),
        Outcome::Complete
    );
    assert_eq!(
        merge(
            Outcome::Incomplete(vec![loss(LossReason::Stopped)]),
            Outcome::Incomplete(vec![
                loss(LossReason::TreeChanged),
                loss(LossReason::Stopped)
            ]),
            vec![]
        ),
        Outcome::Incomplete(vec![
            loss(LossReason::TreeChanged),
            loss(LossReason::Stopped)
        ])
    );
    assert_eq!(
        merge(
            Outcome::Complete,
            Outcome::Complete,
            vec![loss(LossReason::UnreadPath)]
        ),
        Outcome::Incomplete(vec![loss(LossReason::UnreadPath)])
    );
}

/// A stage that ran untraced because the shim could not connect says so with the errno that the shim wrote in the
/// stage's log (`EACCES` from SELinux in the live run of 2026-12-18); without the line the reason stays `NoHandoff`.
#[test]
fn an_untraced_stage_carries_the_errno_of_the_shims_failed_connect() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let spec = RecordSpec {
            nonce: 1,
            untraced: None,
            mounts: njosn::MountTable::default(),
            trace: forseti::recorded::TraceSpec::default(),
            tables_dir: None,
            maps: vec![],
            lowers: vec![],
        };
        let none = conclude(
            b,
            &spec,
            d.path(),
            Outcome::Untraced(NoTraceReason::NoHandoff),
            None,
        );
        assert_eq!(none.outcome, Outcome::Untraced(NoTraceReason::NoHandoff));
        let line = njosn::record::no_recorder_line(&io::Error::from_raw_os_error(13));
        eitri::replace_file(
            b,
            &d.path().join("log"),
            format!("Compiling x\n{line}\n").as_bytes(),
        )
        .unwrap();
        let said = conclude(
            b,
            &spec,
            d.path(),
            Outcome::Untraced(NoTraceReason::NoHandoff),
            None,
        );
        assert_eq!(
            said.outcome,
            Outcome::Untraced(NoTraceReason::NoConnect(13))
        );
    })
    .unwrap();
}
