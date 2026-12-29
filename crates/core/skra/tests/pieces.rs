//! The log of the pieces that were copied, cut and killed: what a delete leaves in the bytes, what a crash leaves of a
//! rewrite, the limits, and one state for each piece over every order of acts.
//!
//! test-pattern: real files in the sandbox's temp HOME, and a property (P) over random acts. The time is an argument;
//! nothing waits.

use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use proptest::prelude::*;
use skra::pieces::{
    How, Keep, Limits, NewPiece, NoDisk, Origin, Piece, PieceEvent, PieceId, PieceIds, PieceLog,
    PieceState, RewriteStep, Taken, Use, Why, stop_rewrites_under,
};
use skra::{Trouble, refuse_writes_under};

const DAY: u64 = 24 * 60 * 60 * 1000;
const NOW: u64 = 1_000 * DAY;

fn folder(sb: &raun::Sandbox) -> PathBuf {
    sb.home().join("state/text-history/pieces")
}

fn open(b: &saman::Blocking, dir: &Path) -> PieceLog {
    PieceLog::open(b, dir, Limits::default(), NOW)
}

fn file_origin() -> Origin {
    Origin::File {
        project: "/work/demo".into(),
        path: "/work/demo/src/gateway.rs".into(),
        line: 12,
        step: None,
    }
}

fn new_piece(id: PieceId, text: &str) -> NewPiece {
    NewPiece {
        id,
        how: How::Copied,
        origin: file_origin(),
        parts: Vec::new(),
        text: Arc::from(text),
    }
}

/// `text` copied at `now`, to the disk: its id.
fn copy(
    b: &saman::Blocking,
    log: &mut PieceLog,
    ids: &mut PieceIds,
    text: &str,
    now: u64,
) -> PieceId {
    let id = ids.next_id();
    let answer = log.add(b, new_piece(id, text), Keep::Disk, now);
    assert_eq!(
        answer.taken,
        Taken::New(id),
        "`{text}` is taken as a new piece"
    );
    id
}

/// The names in the folder that hold pieces: the parts and the left files of a rewrite.
fn part_files(b: &saman::Blocking, dir: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = eitri::fs::read_dir(b, dir)
        .expect("the folder of the pieces is there")
        .map(|e| e.expect("an entry").path())
        .filter(|p| p.file_name().is_some_and(|n| n != "lock"))
        .collect();
    out.sort();
    out
}

fn bytes_have(b: &saman::Blocking, dir: &Path, text: &str) -> bool {
    part_files(b, dir).iter().any(|p| {
        eitri::fs::read(b, p)
            .expect("a part reads")
            .windows(text.len())
            .any(|w| w == text.as_bytes())
    })
}

fn texts(log: &PieceLog) -> Vec<&str> {
    log.pieces().iter().map(|p| &*p.text).collect()
}

fn small_parts() -> Limits {
    Limits {
        part: 256,
        ..Limits::default()
    }
}

#[test]
fn a_piece_comes_back_after_a_start_with_all_its_fields() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let dir = folder(&sb);
        let mut ids = PieceIds::new_run(b).expect("ids");
        let mut log = open(b, &dir);
        assert_eq!(log.no_disk(), None);
        let origins = [
            file_origin(),
            Origin::Terminal {
                project: "/work/demo".into(),
            },
            Origin::Outside { program: None },
            Origin::Outside {
                program: Some("org.mozilla.firefox".into()),
            },
            Origin::Agent {
                name: "claude".into(),
            },
            Origin::Field,
            Origin::Edited {
                from: PieceId([7; 16]),
            },
        ];
        let hows = [
            How::Copied,
            How::Cut,
            How::Killed,
            How::Pasted,
            How::Edited,
            How::Copied,
            How::Cut,
        ];
        for (n, (origin, how)) in origins.into_iter().zip(hows).enumerate() {
            let text = format!("piece {n} é中\n");
            log.add(
                b,
                NewPiece {
                    id: ids.next_id(),
                    how,
                    origin,
                    parts: vec![3, 6],
                    text: Arc::from(text),
                },
                Keep::Disk,
                NOW + n as u64,
            );
        }
        let first = log.pieces()[0].id;
        log.pin(b, first, true).expect("a pin");
        log.name(b, first, "the first").expect("a name");
        let before = log.pieces().to_vec();
        assert_eq!(before.len(), 7);
        drop(log);
        let log = PieceLog::open(b, &dir, Limits::default(), NOW + DAY);
        assert_eq!(log.pieces(), before);
        assert_eq!(log.pieces()[0].state, PieceState::Pinned);
        assert_eq!(log.pieces()[0].name.as_deref(), Some("the first"));
    })
    .unwrap();
}

#[test]
fn only_the_user_reads_the_folder_and_its_files() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let dir = folder(&sb);
        let mut log = open(b, &dir);
        copy(
            b,
            &mut log,
            &mut PieceIds::new_run(b).expect("ids"),
            "x",
            NOW,
        );
        let mode = |p: &Path| eitri::fs::metadata(b, p).expect("stat").mode() & 0o777;
        assert_eq!(mode(&dir), 0o700);
        let files = part_files(b, &dir);
        assert_eq!(files.len(), 1);
        assert_eq!(mode(&files[0]), 0o600);
    })
    .unwrap();
}

#[test]
fn a_known_text_goes_to_the_top_and_is_no_second_piece() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let dir = folder(&sb);
        let mut ids = PieceIds::new_run(b).expect("ids");
        let mut log = open(b, &dir);
        let one = copy(b, &mut log, &mut ids, "one", NOW);
        copy(b, &mut log, &mut ids, "two", NOW + 1);

        let mut again = new_piece(ids.next_id(), "one");
        again.origin = Origin::Field;
        let answer = log.add(b, again, Keep::Disk, NOW + 2);
        assert_eq!(answer.taken, Taken::Known(one));
        assert_eq!(texts(&log), ["two", "one"], "the newest is the last");
        assert_eq!(
            log.pieces()[1].used.origin,
            Origin::Field,
            "a copy from another place gives the piece that place"
        );

        let mut pasted = new_piece(ids.next_id(), "two");
        pasted.how = How::Pasted;
        pasted.origin = Origin::Outside { program: None };
        log.add(b, pasted, Keep::Disk, NOW + 3);
        assert_eq!(texts(&log), ["one", "two"]);
        assert_eq!(
            log.pieces()[1].used.origin,
            file_origin(),
            "a text of the editor that comes back from outside keeps its place"
        );

        let mut asked = new_piece(ids.next_id(), "two");
        asked.origin = Origin::Field;
        let two = log.pieces()[1].id;
        log.add(b, asked, Keep::Memory, NOW + 4);
        assert_eq!(
            log.pieces()[1].used.origin,
            file_origin(),
            "a copy that waits for an answer writes no new place"
        );
        let used = Use {
            time_ms: 0,
            how: How::Copied,
            origin: Origin::Field,
            parts: Vec::new(),
        };
        log.keep(b, two, used).expect("the answer came");
        assert_eq!(log.pieces()[1].used.origin, Origin::Field);
        assert_eq!(log.pieces()[1].used.time_ms, NOW + 4);
        let before = log.pieces().to_vec();
        drop(log);
        assert_eq!(open(b, &dir).pieces().len(), 2);
        let log = PieceLog::open(b, &dir, Limits::default(), NOW + 9);
        assert_eq!(log.pieces(), before);
    })
    .unwrap();
}

#[test]
fn a_clock_that_goes_back_does_not_change_the_order() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let dir = folder(&sb);
        let mut ids = PieceIds::new_run(b).expect("ids");
        let mut log = open(b, &dir);
        copy(b, &mut log, &mut ids, "one", NOW);
        copy(b, &mut log, &mut ids, "two", NOW - DAY);
        assert_eq!(texts(&log), ["one", "two"]);
        drop(log);
        let log = PieceLog::open(b, &dir, Limits::default(), NOW - DAY);
        assert_eq!(texts(&log), ["one", "two"]);
    })
    .unwrap();
}

#[test]
fn a_deleted_piece_is_not_in_the_bytes_of_the_log() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let dir = folder(&sb);
        let mut ids = PieceIds::new_run(b).expect("ids");
        let mut log = PieceLog::open(b, &dir, small_parts(), NOW);
        let id = copy(b, &mut log, &mut ids, "the-token-of-the-user", NOW);
        // the first name goes into another part than the text, and the second into a third one
        for n in 0..8 {
            copy(
                b,
                &mut log,
                &mut ids,
                &format!("filler {n} {}", "x".repeat(40)),
                NOW,
            );
        }
        log.name(b, id, "first-name").expect("a name");
        for n in 0..8 {
            copy(
                b,
                &mut log,
                &mut ids,
                &format!("more {n} {}", "x".repeat(40)),
                NOW,
            );
        }
        log.name(b, id, "second-name").expect("a name");
        for word in ["the-token-of-the-user", "first-name", "second-name"] {
            assert!(bytes_have(b, &dir, word), "`{word}` was written");
        }

        let gone = log.delete(b, id).expect("the piece is deleted");
        assert_eq!(gone.state, PieceState::Kept, "it is given as it was");
        assert_eq!(&*gone.text, "the-token-of-the-user");
        for word in ["the-token-of-the-user", "first-name", "second-name"] {
            assert!(!bytes_have(b, &dir, word), "`{word}` is in the bytes");
        }
        let before = log.pieces().to_vec();
        assert_eq!(before.len(), 16, "the others stay");
        drop(log);
        assert_eq!(open(b, &dir).pieces(), before);
    })
    .unwrap();
}

#[test]
fn a_delete_takes_an_earlier_piece_of_the_same_text_that_a_limit_took() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let dir = folder(&sb);
        let mut ids = PieceIds::new_run(b).expect("ids");
        let limits = Limits {
            pieces: 2,
            ..Limits::default()
        };
        let mut log = PieceLog::open(b, &dir, limits, NOW);
        copy(b, &mut log, &mut ids, "the-token", NOW);
        copy(b, &mut log, &mut ids, "two", NOW);
        copy(b, &mut log, &mut ids, "three", NOW);
        assert_eq!(texts(&log), ["two", "three"]);
        assert!(
            bytes_have(b, &dir, "the-token"),
            "the part is not yet written again"
        );
        let id = copy(b, &mut log, &mut ids, "the-token", NOW);
        log.delete(b, id).expect("deleted");
        assert!(!bytes_have(b, &dir, "the-token"));
    })
    .unwrap();
}
#[test]
fn a_deleted_piece_comes_back_at_its_place_as_a_new_one() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let dir = folder(&sb);
        let mut ids = PieceIds::new_run(b).expect("ids");
        let mut log = open(b, &dir);
        copy(b, &mut log, &mut ids, "one", NOW);
        let two = copy(b, &mut log, &mut ids, "two", NOW + 1);
        copy(b, &mut log, &mut ids, "three", NOW + 2);
        log.pin(b, two, true).expect("a pin");
        log.name(b, two, "the second").expect("a name");
        let gone = log.delete(b, two).expect("deleted");
        assert_eq!(texts(&log), ["one", "three"]);

        let id = ids.next_id();
        assert_eq!(
            log.bring_back(b, gone, id, NOW + 3).taken,
            Taken::New(id),
            "it comes back under a new id"
        );
        assert_eq!(texts(&log), ["one", "two", "three"]);
        let back = log.pieces()[1].clone();
        assert_eq!(back.state, PieceState::Pinned);
        assert_eq!(back.name.as_deref(), Some("the second"));
        assert_eq!(back.used.time_ms, NOW + 1);
        let before = log.pieces().to_vec();
        drop(log);
        let log = PieceLog::open(b, &dir, Limits::default(), NOW + 3);
        assert_eq!(log.pieces(), before);
    })
    .unwrap();
}

#[test]
fn a_piece_above_its_age_is_not_in_the_bytes_after_a_start() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let dir = folder(&sb);
        let mut ids = PieceIds::new_run(b).expect("ids");
        let mut log = open(b, &dir);
        copy(b, &mut log, &mut ids, "an-old-token", NOW);
        let pinned = copy(b, &mut log, &mut ids, "a-pinned-one", NOW);
        log.pin(b, pinned, true).expect("a pin");
        copy(b, &mut log, &mut ids, "a-new-one", NOW + 20 * DAY);
        drop(log);
        let log = PieceLog::open(b, &dir, Limits::default(), NOW + 31 * DAY);
        assert_eq!(texts(&log), ["a-pinned-one", "a-new-one"]);
        assert!(!bytes_have(b, &dir, "an-old-token"));
        assert!(bytes_have(b, &dir, "a-pinned-one"));
    })
    .unwrap();
}

#[test]
fn the_limits_take_the_oldest_piece_that_has_no_pin() {
    saman::entry(|b| {
        let mut ids = PieceIds::new_run(b).expect("ids");
        let limits = Limits {
            pieces: 3,
            bytes: 100,
            largest: 60,
            ..Limits::default()
        };
        let mut log = PieceLog::in_memory(limits);
        let one = copy(b, &mut log, &mut ids, "one", NOW);
        log.pin(b, one, true).expect("a pin");
        let two = copy(b, &mut log, &mut ids, "two", NOW);
        copy(b, &mut log, &mut ids, "three", NOW);
        let four = ids.next_id();
        let answer = log.add(b, new_piece(four, "four"), Keep::Disk, NOW);
        assert_eq!(answer.gone, [(two, Why::Size)], "the count");
        assert_eq!(texts(&log), ["one", "three", "four"]);

        let long = "y".repeat(60);
        copy(b, &mut log, &mut ids, &long, NOW);
        assert_eq!(texts(&log), ["one", "four", &long]);
        copy(b, &mut log, &mut ids, &"z".repeat(40), NOW);
        assert_eq!(
            texts(&log),
            ["one", &"z".repeat(40)],
            "the size: 3 + 60 + 40 bytes are above 100"
        );

        let large = log.add(
            b,
            new_piece(ids.next_id(), &"w".repeat(61)),
            Keep::Disk,
            NOW,
        );
        assert_eq!(large.taken, Taken::TooLarge { bytes: 61 });
        assert_eq!(log.pieces().len(), 2);

        let gone = log.set_limits(
            b,
            Limits {
                age_ms: Some(DAY),
                ..limits
            },
            NOW + 2 * DAY,
        );
        assert_eq!(gone.len(), 1);
        assert_eq!(gone[0].1, Why::Age);
        assert_eq!(texts(&log), ["one"], "a pinned piece has no age");
    })
    .unwrap();
}

#[test]
fn the_thousandth_copy_writes_one_record_and_not_the_log() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let dir = folder(&sb);
        let mut ids = PieceIds::new_run(b).expect("ids");
        let mut log = open(b, &dir);
        for n in 0..999 {
            copy(b, &mut log, &mut ids, &format!("piece {n}"), NOW);
        }
        let stat = || {
            let files = part_files(b, &dir);
            assert_eq!(files.len(), 1);
            let m = eitri::fs::metadata(b, &files[0]).expect("stat");
            (m.ino(), m.len())
        };
        let (inode, len) = stat();
        copy(b, &mut log, &mut ids, "the thousandth", NOW);
        let (inode_after, len_after) = stat();
        assert_eq!(inode_after, inode, "the part is the same file");
        let grown = len_after - len;
        assert!((14..300).contains(&grown), "one record is {grown} bytes");
    })
    .unwrap();
}

#[test]
fn a_part_is_written_again_when_half_of_it_is_dead() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let dir = folder(&sb);
        let mut ids = PieceIds::new_run(b).expect("ids");
        let limits = Limits {
            pieces: 4,
            part: 4096,
            ..Limits::default()
        };
        let mut log = PieceLog::open(b, &dir, limits, NOW);
        for n in 0..200 {
            copy(
                b,
                &mut log,
                &mut ids,
                &format!("piece {n} {}", "x".repeat(100)),
                NOW,
            );
        }
        let bytes: u64 = part_files(b, &dir)
            .iter()
            .map(|p| eitri::fs::metadata(b, p).expect("stat").len())
            .sum();
        assert!(
            bytes < 3 * 4096,
            "four pieces of 110 bytes use {bytes} bytes of the disk"
        );
        let before = log.pieces().to_vec();
        drop(log);
        assert_eq!(PieceLog::open(b, &dir, limits, NOW).pieces(), before);
    })
    .unwrap();
}

#[test]
fn a_gone_record_stays_while_a_part_has_its_text() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let dir = folder(&sb);
        let mut ids = PieceIds::new_run(b).expect("ids");
        let limits = Limits {
            pieces: 6,
            part: 512,
            ..Limits::default()
        };
        let mut log = PieceLog::open(b, &dir, limits, NOW);
        // the first part keeps four pinned pieces, so it is never half dead
        let first = copy(b, &mut log, &mut ids, "victim", NOW);
        for n in 0..4 {
            let id = copy(
                b,
                &mut log,
                &mut ids,
                &format!("pin {n} {}", "p".repeat(50)),
                NOW,
            );
            log.pin(b, id, true).expect("a pin");
        }
        // the victim goes for the count, and the part that has its `Gone` is written again many times
        for n in 0..60 {
            copy(
                b,
                &mut log,
                &mut ids,
                &format!("turn {n} {}", "x".repeat(60)),
                NOW,
            );
        }
        assert!(log.pieces().iter().all(|p| p.id != first));
        assert!(
            bytes_have(b, &dir, "victim"),
            "the first part still has the text, else this test shows nothing"
        );
        let more = Limits {
            pieces: 100,
            ..limits
        };
        drop(log);
        let log = PieceLog::open(b, &dir, more, NOW);
        assert!(
            log.pieces().iter().all(|p| p.id != first),
            "a piece that went came back"
        );
        assert_eq!(log.pieces().len(), 6);
    })
    .unwrap();
}

#[test]
fn a_crash_at_each_step_of_a_rewrite_leaves_one_whole_part() {
    saman::entry(|b| {
        for (step, gone) in [
            (RewriteStep::Written, false),
            (RewriteStep::Synced, false),
            (RewriteStep::Renamed, true),
            (RewriteStep::FolderSynced, true),
        ] {
            let sb = raun::Sandbox::new();
            let dir = folder(&sb);
            let mut ids = PieceIds::new_run(b).expect("ids");
            let mut log = open(b, &dir);
            copy(b, &mut log, &mut ids, "one", NOW);
            let id = copy(b, &mut log, &mut ids, "the-token", NOW);
            copy(b, &mut log, &mut ids, "three", NOW);
            stop_rewrites_under(&dir, Some(step));
            let stopped = log.delete(b, id);
            stop_rewrites_under(&dir, None);
            assert!(stopped.is_err(), "{step:?}: the rewrite stopped");
            drop(log);

            let log = open(b, &dir);
            let want: &[&str] = if gone {
                &["one", "three"]
            } else {
                &["one", "the-token", "three"]
            };
            assert_eq!(texts(&log), want, "{step:?}");
            assert_eq!(
                part_files(b, &dir).len(),
                1,
                "{step:?}: one part, nothing left"
            );
            assert_eq!(bytes_have(b, &dir, "the-token"), !gone, "{step:?}");
        }
    })
    .unwrap();
}

#[test]
fn a_delete_that_fails_leaves_the_piece_and_can_be_done_again() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let dir = folder(&sb);
        let mut ids = PieceIds::new_run(b).expect("ids");
        let mut log = open(b, &dir);
        let id = copy(b, &mut log, &mut ids, "the-token", NOW);
        copy(b, &mut log, &mut ids, "two", NOW);
        refuse_writes_under(&dir, Some(ErrorKind::StorageFull));
        assert!(log.delete(b, id).is_err());
        assert_eq!(texts(&log), ["the-token", "two"]);
        assert_eq!(part_files(b, &dir).len(), 1, "nothing is left of the try");
        refuse_writes_under(&dir, None);
        log.delete(b, id).expect("the second try");
        assert!(!bytes_have(b, &dir, "the-token"));
        copy(b, &mut log, &mut ids, "three", NOW);
        drop(log);
        assert_eq!(texts(&open(b, &dir)), ["two", "three"]);
    })
    .unwrap();
}

#[test]
fn a_piece_that_a_full_disk_refused_is_written_with_the_next_one() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let dir = folder(&sb);
        let mut ids = PieceIds::new_run(b).expect("ids");
        let mut log = open(b, &dir);
        copy(b, &mut log, &mut ids, "one", NOW);
        refuse_writes_under(&dir, Some(ErrorKind::StorageFull));
        copy(b, &mut log, &mut ids, "two", NOW);
        assert_eq!(texts(&log), ["one", "two"], "the list has it");
        assert_eq!(
            log.no_disk(),
            Some(NoDisk::Trouble(Trouble::DiskFull)),
            "and the log says why the disk has not"
        );
        refuse_writes_under(&dir, None);
        copy(b, &mut log, &mut ids, "three", NOW);
        assert_eq!(log.no_disk(), None);
        drop(log);
        assert_eq!(texts(&open(b, &dir)), ["one", "two", "three"]);
    })
    .unwrap();
}

#[test]
fn a_piece_for_the_memory_only_is_never_in_the_bytes_until_it_is_kept() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let dir = folder(&sb);
        let mut ids = PieceIds::new_run(b).expect("ids");
        let mut log = open(b, &dir);
        copy(b, &mut log, &mut ids, "one", NOW);
        let wait = ids.next_id();
        log.add(b, new_piece(wait, "waits-for-an-answer"), Keep::Memory, NOW);
        let never = ids.next_id();
        log.add(b, new_piece(never, "of-an-ignored-file"), Keep::Memory, NOW);
        log.top(b, never, NOW + 1).expect("used");
        log.name(b, never, "its-name").expect("named");
        copy(b, &mut log, &mut ids, "two", NOW + 2);
        let secret = ids.next_id();
        log.add(
            b,
            new_piece(secret, "of-a-secret-file"),
            Keep::Memory,
            NOW + 3,
        );
        log.leave(secret);
        for word in [
            "waits-for-an-answer",
            "of-an-ignored-file",
            "its-name",
            "of-a-secret-file",
        ] {
            assert!(!bytes_have(b, &dir, word), "`{word}` is in the bytes");
        }
        let used = log.pieces()[1].used.clone();
        log.keep(b, wait, used).expect("kept");
        assert!(bytes_have(b, &dir, "waits-for-an-answer"));
        assert_eq!(log.pieces().len(), 4);
        drop(log);
        let log = PieceLog::open(b, &dir, Limits::default(), NOW + 9);
        assert_eq!(texts(&log), ["one", "waits-for-an-answer", "two"]);
    })
    .unwrap();
}

#[test]
fn a_second_program_keeps_pieces_in_memory_only() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let dir = folder(&sb);
        let mut ids = PieceIds::new_run(b).expect("ids");
        let mut one = open(b, &dir);
        copy(b, &mut one, &mut ids, "of-the-first", NOW);
        let mut two = open(b, &dir);
        assert_eq!(two.no_disk(), Some(NoDisk::OtherProgram));
        copy(b, &mut two, &mut ids, "of-the-second", NOW);
        assert_eq!(texts(&two), ["of-the-second"]);
        assert!(!bytes_have(b, &dir, "of-the-second"));
        drop((one, two));
        assert_eq!(texts(&open(b, &dir)), ["of-the-first"]);
    })
    .unwrap();
}

#[test]
fn a_log_of_a_newer_drgnx_is_not_read_and_not_written() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let dir = folder(&sb);
        let mut ids = PieceIds::new_run(b).expect("ids");
        drop(open(b, &dir));
        let mut head = b"drgnx-pieces".to_vec();
        head.extend([99, 1]);
        let mut bytes = Vec::new();
        skra::frame(&head, &mut bytes);
        let part = dir.join("00000001.pieces");
        eitri::fs::write(b, &part, &bytes).expect("a part of version 99");
        let mut log = open(b, &dir);
        assert_eq!(log.no_disk(), Some(NoDisk::Newer { version: 99 }));
        copy(b, &mut log, &mut ids, "one", NOW);
        assert_eq!(texts(&log), ["one"]);
        assert_eq!(eitri::fs::read(b, &part).expect("the part"), bytes);
        assert_eq!(part_files(b, &dir), [part]);
    })
    .unwrap();
}

#[test]
fn a_torn_tail_is_cut_off_and_the_next_piece_is_read_again() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let dir = folder(&sb);
        let mut ids = PieceIds::new_run(b).expect("ids");
        let mut log = open(b, &dir);
        copy(b, &mut log, &mut ids, "one", NOW);
        let part = part_files(b, &dir).remove(0);
        let whole = eitri::fs::metadata(b, &part).expect("stat").len();
        copy(b, &mut log, &mut ids, "half-written", NOW);
        drop(log);
        let f = eitri::open_lock(b, &part, 0o600).expect("the part opens");
        f.set_len(whole + 20).expect("the file is cut");
        drop(f);
        let mut log = open(b, &dir);
        assert_eq!(texts(&log), ["one"]);
        assert_eq!(log.cut_bytes(), 20);
        copy(b, &mut log, &mut ids, "three", NOW);
        drop(log);
        let log = open(b, &dir);
        assert_eq!(texts(&log), ["one", "three"]);
        assert_eq!(log.cut_bytes(), 0);
    })
    .unwrap();
}

#[test]
fn a_gone_piece_has_no_way_back_and_a_pinned_one_goes_only_by_the_user() {
    let events = [
        PieceEvent::Pin,
        PieceEvent::Unpin,
        PieceEvent::Go(Why::You),
        PieceEvent::Go(Why::Age),
        PieceEvent::Go(Why::Size),
    ];
    for by in [Why::You, Why::Age, Why::Size] {
        for event in events {
            assert_eq!(PieceState::Gone { by }.transition(event), None);
        }
    }
    let go = |state: PieceState| events.map(|e| state.transition(e));
    let gone = |by| Some(PieceState::Gone { by });
    assert_eq!(
        go(PieceState::Kept),
        [
            Some(PieceState::Pinned),
            None,
            gone(Why::You),
            gone(Why::Age),
            gone(Why::Size)
        ]
    );
    assert_eq!(
        go(PieceState::Pinned),
        [None, Some(PieceState::Kept), gone(Why::You), None, None]
    );
}

#[derive(Clone, Debug)]
enum Act {
    Copy(u8, Keep),
    Top(prop::sample::Index),
    Keep(prop::sample::Index),
    Pin(prop::sample::Index, bool),
    Name(prop::sample::Index, u8),
    Delete(prop::sample::Index),
    Days(u8),
    FullDisk(bool),
    Restart,
}

fn act() -> impl Strategy<Value = Act> {
    let at = || any::<prop::sample::Index>();
    prop_oneof![
        8 => (0u8..24, prop_oneof![4 => Just(Keep::Disk), 1 => Just(Keep::Memory)])
            .prop_map(|(t, k)| Act::Copy(t, k)),
        2 => at().prop_map(Act::Top),
        1 => at().prop_map(Act::Keep),
        2 => (at(), any::<bool>()).prop_map(|(i, on)| Act::Pin(i, on)),
        2 => (at(), 0u8..4).prop_map(|(i, n)| Act::Name(i, n)),
        3 => at().prop_map(Act::Delete),
        1 => (1u8..20).prop_map(Act::Days),
        1 => any::<bool>().prop_map(Act::FullDisk),
        2 => Just(Act::Restart),
    ]
}

/// What a restart must give: the pieces that are for the disk.
fn on_disk(log: &PieceLog) -> Vec<Piece> {
    log.pieces()
        .iter()
        .filter(|p| p.keep == Keep::Disk)
        .cloned()
        .collect()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(96))]

    #[test]
    fn each_piece_has_one_state_and_a_gone_one_never_comes_back(
        acts in proptest::collection::vec(act(), 1..60),
    ) {
        saman::entry(|b| {
            let sb = raun::Sandbox::new();
            let dir = folder(&sb);
            let limits = Limits { pieces: 7, bytes: 600, part: 400, ..Limits::default() };
            let mut ids = PieceIds::new_run(b).expect("ids");
            let mut log = PieceLog::open(b, &dir, limits, NOW);
            let (mut now, mut full) = (NOW, false);
            let mut gone: BTreeSet<PieceId> = BTreeSet::new();
            for act in acts {
                now += 1;
                let pick = |i: &prop::sample::Index, log: &PieceLog| {
                    (!log.pieces().is_empty()).then(|| i.get(log.pieces()).id)
                };
                let before: BTreeSet<PieceId> = log.pieces().iter().map(|p| p.id).collect();
                match &act {
                    Act::Copy(t, keep) => {
                        let text = format!("text-{t}-{}", "x".repeat(usize::from(*t) * 4));
                        let answer = log.add(b, new_piece(ids.next_id(), &text), *keep, now);
                        gone.extend(answer.gone.iter().map(|(id, _)| *id));
                        prop_assert_eq!(&*log.pieces().last().expect("the copy").text, &*text);
                        let free = log.pieces().iter().filter(|p| p.state == PieceState::Kept);
                        prop_assert!(log.pieces().len() <= 7 || free.count() <= 1, "above the count");
                    }
                    Act::Top(i) => if let Some(id) = pick(i, &log) {
                        log.top(b, id, now).expect("it is in the list");
                    },
                    Act::Keep(i) => if let Some(id) = pick(i, &log) {
                        let used = i.get(log.pieces()).used.clone();
                        log.keep(b, id, used).expect("it is in the list");
                    },
                    Act::Pin(i, on) => if let Some(id) = pick(i, &log) {
                        log.pin(b, id, *on).expect("it is in the list");
                    },
                    Act::Name(i, n) => if let Some(id) = pick(i, &log) {
                        log.name(b, id, &format!("name-{n}")).expect("it is in the list");
                    },
                    Act::Delete(i) => if let Some(id) = pick(i, &log) {
                        match log.delete(b, id) {
                            Ok(p) => {
                                gone.insert(id);
                                let text = p.text.trim_end_matches('x');
                                prop_assert!(!bytes_have(b, &dir, text), "{} is in the bytes", text);
                            }
                            Err(e) => prop_assert!(full, "a disk with room refused a delete: {e:?}"),
                        }
                    },
                    Act::Days(n) => now += u64::from(*n) * DAY,
                    Act::FullDisk(on) => {
                        full = *on;
                        refuse_writes_under(&dir, full.then_some(ErrorKind::StorageFull));
                    }
                    Act::Restart => {
                        // what the disk refused is lost with the program: with room again, one act writes it first
                        full = false;
                        refuse_writes_under(&dir, None);
                        log.add(b, new_piece(ids.next_id(), "last"), Keep::Disk, now);
                        let want: Vec<Piece> = on_disk(&log)
                            .into_iter()
                            .filter(|p| {
                                p.state == PieceState::Pinned || now - p.used.time_ms <= 30 * DAY
                            })
                            .collect();
                        drop(log);
                        log = PieceLog::open(b, &dir, limits, now);
                        prop_assert_eq!(log.no_disk(), None);
                        prop_assert_eq!(log.pieces(), &want[..], "a start gives the same list");
                    }
                }
                let after: BTreeSet<PieceId> = log.pieces().iter().map(|p| p.id).collect();
                gone.extend(before.difference(&after));
                prop_assert_eq!(after.len(), log.pieces().len(), "an id stands twice");
                prop_assert!(gone.is_disjoint(&after), "a piece that went is in the list");
                let kinds: BTreeSet<&str> = texts(&log).into_iter().collect();
                prop_assert_eq!(kinds.len(), log.pieces().len(), "a text stands twice");
                prop_assert!(
                    log.pieces().iter().all(|p| !matches!(p.state, PieceState::Gone { .. })),
                    "a gone piece is in the list"
                );
            }
            refuse_writes_under(&dir, None);
            Ok(())
        })
        .unwrap()?;
    }
}
