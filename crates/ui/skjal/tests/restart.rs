//! What survives a restart: unsaved and untitled text from the editor's own journal (no hub), scratch documents in the
//! per-user stream, and the views per window preset as a TOML file.
//!
//! test-pattern: pure (D) over real files in the sandbox's temp HOME; no hub, no port.

use std::io::Write;
use std::path::PathBuf;

use skjal::{
    Conflict, DocEvent, DocState, Docs, Document, Found, OnDisk, Sel, StreamPort, View, Wrap,
    restore, scratch_stream,
};
use skra::{DocId, Event, EventId, Journal, JournalPos, Op, Version, WriterId};
use vefr::Edit;

const ME: WriterId = WriterId([1; 16]);
const YOU: WriterId = WriterId([2; 16]);

fn file(b: &saman::Blocking, sb: &raun::Sandbox, name: &str, text: &str) -> PathBuf {
    let p = sb.home().join(name);
    let mut f = eitri::create_exclusive(b, &p, 0o600).expect("a file in the sandbox");
    f.write_all(text.as_bytes()).expect("write");
    p
}

fn ins(at: usize, s: &str) -> Edit {
    Edit {
        at,
        del: 0,
        ins: s.into(),
    }
}

fn text(d: &Document) -> String {
    d.buffer().slice(0..d.buffer().len_chars())
}

/// A hub that has taken the journal as far as `.0` says (`None`: it does not answer).
struct Hub(Option<JournalPos>);

impl StreamPort for Hub {
    fn journal_root(&self) -> PathBuf {
        PathBuf::new()
    }

    fn taken(&self, _doc: DocId) -> Option<JournalPos> {
        self.0
    }
}

/// Every event of the document's journal, as the hub's reader sees it.
fn journal_events(b: &saman::Blocking, root: &std::path::Path, doc: DocId) -> Vec<Event> {
    Journal::read_from(b, root, doc, JournalPos::default())
        .expect("the journal reads")
        .0
}

fn assert_unique(ids: &[EventId]) -> Result<(), proptest::test_runner::TestCaseError> {
    let mut sorted = ids.to_vec();
    sorted.sort();
    sorted.dedup();
    proptest::prop_assert_eq!(
        sorted.len(),
        ids.len(),
        "an event id was used twice: {:?}",
        ids
    );
    Ok(())
}

#[test]
fn unsaved_and_untitled_text_survive_a_restart() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let root = sb.home().join("journals");
        let path = file(b, &sb, "a.txt", "hello");
        let (file_id, untitled_id) = {
            let mut d = Document::open_file(b, &path, false)
                .expect("open")
                .with_journal_root(root.clone());
            d.edit(b, ME, ins(5, " world")).expect("unsaved typing");
            d.edit(
                b,
                ME,
                Edit {
                    at: 0,
                    del: 1,
                    ins: "J".into(),
                },
            )
            .expect("a replacement");
            d.sync_journal(b).expect("sync");
            let mut u = Document::untitled(DocId(900)).with_journal_root(root.clone());
            u.edit(b, ME, ins(0, "notes")).expect("untitled typing");
            u.edit(b, YOU, ins(5, "!")).expect("another writer");
            u.sync_journal(b).expect("sync");
            (d.id, u.id)
        };
        // the process ended: only the journals and the file are left
        let mut d =
            Document::restore(b, &root, file_id, Some(&path)).expect("the file's journal replays");
        assert_eq!(text(&d), "Jello world", "the unsaved typing came back");
        let u =
            Document::restore(b, &root, untitled_id, None).expect("the untitled journal replays");
        assert_eq!(text(&u), "notes!", "the untitled text came back");
        assert_eq!(u.binding, None, "it is still untitled");
        // typing goes on from where it was: a new event follows the old ones
        d.edit(b, ME, ins(0, ">")).expect("edit after the restart");
        d.sync_journal(b).expect("sync");
        let again = Document::restore(b, &root, file_id, Some(&path)).expect("replays again");
        assert_eq!(text(&again), ">Jello world");
    })
    .unwrap();
}

/// A save writes only over the text the document holds: a file that another program changed is not written over, the
/// typed text stays, and after a save the next one expects the saved text.
#[test]
fn a_save_over_a_changed_file_is_refused_and_the_text_stays() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let root = sb.home().join("journals");
        let path = file(b, &sb, "a.txt", "hello");
        let mut d = Document::open_file(b, &path, false)
            .expect("open")
            .with_journal_root(root);
        d.edit(b, ME, ins(5, " world")).expect("typing");
        d.save(b).expect("saves");
        d.edit(b, ME, ins(11, "!")).expect("typing after the save");
        d.save(b).expect("saves over its own text");
        eitri::fs::write(b, &path, "theirs").expect("another program");
        d.edit(b, ME, ins(0, ">")).expect("typing");
        let refused = d.save(b).expect_err("another text is in the file");
        assert_eq!(refused.kind(), villa::Kind::Refused, "{refused}");
        assert!(refused.to_string().contains("a.txt"), "{refused}");
        assert_eq!(
            eitri::fs::read_to_string(b, &path).expect("reads"),
            "theirs"
        );
        assert_eq!(text(&d), ">hello world!");
        assert!(
            matches!(d.state(), DocState::Conflicted { .. }),
            "{:?}",
            d.state()
        );
    })
    .unwrap();
}

/// "Keep mine" after a refused save: the next save replaces the text that the refusal saw, and no other one.
#[test]
fn a_save_after_keep_mine_replaces_the_text_that_was_refused() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let path = file(b, &sb, "a.txt", "hello");
        let mut d = Document::open_file(b, &path, false)
            .expect("open")
            .with_journal_root(sb.home().join("journals"));
        d.edit(b, ME, ins(5, " world")).expect("typing");
        eitri::fs::write(b, &path, "theirs").expect("another program");
        d.save(b).expect_err("another text is in the file");
        d.transition(skjal::DocEvent::KeepMine).expect("keep mine");
        d.save(b).expect("saves over the refused text");
        assert_eq!(
            eitri::fs::read_to_string(b, &path).expect("reads"),
            "hello world"
        );
    })
    .unwrap();
}

/// A save that put the text in the file and did not come to its end: the document holds that the file has it.
#[test]
fn a_save_that_landed_with_an_error_leaves_the_document_on_the_new_text() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let path = file(b, &sb, "a.txt", "hello");
        let mut d = Document::open_file(b, &path, false)
            .expect("open")
            .with_journal_root(sb.home().join("journals"));
        d.edit(b, ME, ins(5, " world")).expect("typing");
        drop(d.save_job().expect("the job"));
        eitri::fs::write(b, &path, "hello world").expect("the write landed");
        d.save_failed(&skjal::SaveFailed {
            error: Box::new(villa::Error::io("a folder was not synced".to_string())),
            why: None,
            found: Some(Some(skra::content_hash(b"hello world"))),
            gone: false,
            written: true,
        })
        .expect("the save ends");
        d.edit(b, ME, ins(11, "!")).expect("typing");
        d.save(b).expect("saves over its own text");
        assert_eq!(
            eitri::fs::read_to_string(b, &path).expect("reads"),
            "hello world!"
        );
    })
    .unwrap();
}

/// The file is written and the journal's save point then fails: the document takes the new text's id all the same.
#[test]
fn a_save_point_that_fails_after_the_write_leaves_the_document_on_the_new_text() {
    use std::os::unix::fs::PermissionsExt;
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let path = file(b, &sb, "a.txt", "hello");
        let journals = sb.home().join("journals");
        let mut d = Document::open_file(b, &path, false)
            .expect("open")
            .with_journal_root(journals.clone());
        d.edit(b, ME, ins(5, " world")).expect("typing");
        // no new segment can be made in the journal's folder, so the save point fails after the file is written
        let mode = |b: &saman::Blocking, bits: u32| {
            for folder in eitri::fs::read_dir(b, &journals)
                .expect("journals")
                .flatten()
            {
                eitri::fs::set_permissions(b, folder.path(), PermissionsExt::from_mode(bits))
                    .expect("mode");
            }
        };
        mode(b, 0o500);
        let saved = d.save(b);
        mode(b, 0o700);
        saved.expect("the file has the text: the journal does not fail a save");
        assert_eq!(
            eitri::fs::read_to_string(b, &path).expect("reads"),
            "hello world",
            "the write landed"
        );
        d.edit(b, ME, ins(11, "!")).expect("typing");
        d.save(b).expect("saves over its own text");
        assert_eq!(
            eitri::fs::read_to_string(b, &path).expect("reads"),
            "hello world!"
        );
    })
    .unwrap();
}

/// A save of a file that is a symbolic link writes the file that the link points to, and the link stays a link.
#[test]
fn a_save_through_a_link_writes_its_target_and_keeps_the_link() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let target = file(b, &sb, "real.txt", "hello");
        let link = sb.home().join("link.txt");
        eitri::fs::symlink(b, "real.txt", &link).expect("a link");
        let mut d = Document::open_bytes(&link, b"hello", None)
            .with_journal_root(sb.home().join("journals"));
        for (at, more) in [(5, " world"), (11, "!")] {
            d.edit(b, ME, ins(at, more)).expect("typing");
            d.save(b).expect("saves");
            let kind = eitri::fs::symlink_metadata(b, &link).expect("the link");
            assert!(kind.file_type().is_symlink(), "the link stays");
            assert_eq!(
                eitri::fs::read_to_string(b, &target).expect("reads"),
                text(&d)
            );
        }
    })
    .unwrap();
}

/// What the editor does at a save: the text goes to the file (a new file under the path, as the editor writes it), then
/// the document is told.
#[test]
fn save_writes_the_file_and_the_save_point_together() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let root = sb.home().join("journals");
        let path = file(b, &sb, "a.txt", "hello");
        let mut d = Document::open_file(b, &path, false)
            .expect("open")
            .with_journal_root(root.clone());
        d.edit(b, ME, ins(5, " world")).expect("typing");
        assert_eq!(
            eitri::fs::read_to_string(b, &path).expect("reads"),
            "hello",
            "typing does not touch the file"
        );
        d.save(b).expect("saves");
        assert_eq!(
            eitri::fs::read_to_string(b, &path).expect("reads"),
            "hello world",
            "the save wrote the file"
        );
        d.edit(b, ME, ins(11, "!")).expect("typing after the save");
        d.sync_journal(b).expect("sync");
        // each edit counts once: the first is in the file, the second comes from the journal
        let back = Document::restore(b, &root, d.id, Some(&path)).expect("replays");
        assert_eq!(text(&back), "hello world!");
    })
    .unwrap();
}

#[test]
fn a_save_cut_off_before_its_save_point_is_no_change_outside() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let root = sb.home().join("journals");
        let path = file(b, &sb, "a.txt", "hello");
        let id = {
            let mut d = Document::open_file(b, &path, false)
                .expect("open")
                .with_journal_root(root.clone());
            d.edit(b, ME, ins(5, " world")).expect("typing");
            d.sync_journal(b).expect("sync");
            d.id
        };
        // the save wrote its intent and the file, and the process ended
        let events = journal_events(b, &root, id);
        let last = events.last().expect("the typed event").id;
        let j = Journal::open(b, &root, id).expect("the journal opens");
        j.saving(
            id,
            Some(last),
            skra::content_hash(b"hello world"),
            vec![(ME, last.seq + 1)],
        )
        .expect("the intent")
        .sync(b)
        .expect("sync");
        drop(j);
        eitri::fs::write(b, &path, "hello world").expect("the file");
        for start in 1..=2 {
            let d = Document::restore(b, &root, id, Some(&path)).expect("replays");
            assert_eq!(text(&d), "hello world", "start {start}");
            assert!(
                !matches!(d.state(), DocState::Conflicted { .. }),
                "start {start}: {:?}",
                d.state()
            );
            d.sync_journal(b).expect("sync");
        }
    })
    .unwrap();
}

/// DOC is `Conflicted` by a change outside, with FILE the text its file has.
#[track_caller]
fn assert_conflicted(doc: &Document, file: &str) {
    let now = skra::content_hash(file.as_bytes());
    assert!(
        matches!(
            doc.state(),
            DocState::Conflicted {
                why: Conflict::DiskChanged { hash: h },
                since: Some(_),
            } if *h == now
        ),
        "{:?}",
        doc.state()
    );
}

#[test]
fn a_document_changed_outside_since_its_save_restores_conflicted() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let root = sb.home().join("journals");
        let path = file(b, &sb, "a.txt", "hello");
        let id = {
            let mut d = Document::open_file(b, &path, false)
                .expect("open")
                .with_journal_root(root.clone());
            d.edit(b, ME, ins(5, " world")).expect("typing");
            d.save(b).expect("saves");
            d.edit(b, ME, ins(11, "!")).expect("typing after the save");
            d.sync_journal(b).expect("sync");
            d.id
        };
        eitri::replace_file(b, &path, b"another text").expect("another program writes the file");
        // twice: the answer does not use up what it is made from
        for _ in 0..2 {
            let back = Document::restore(b, &root, id, Some(&path)).expect("restores");
            back.sync_journal(b).expect("sync");
            assert_eq!(text(&back), "hello world!", "the user's text shows");
            assert_conflicted(&back, "another text");
        }
        assert_eq!(
            journal_events(b, &root, id).len(),
            2,
            "the journal keeps the edits"
        );
        // the file has the text of the save again: there is no conflict
        eitri::replace_file(b, &path, b"hello world").expect("the text of the save is back");
        let back = Document::restore(b, &root, id, Some(&path)).expect("restores");
        assert_eq!(text(&back), "hello world!");
        assert!(
            matches!(back.state(), DocState::Dirty { .. }),
            "{:?}",
            back.state()
        );
    })
    .unwrap();
}

#[test]
fn a_file_never_saved_and_changed_outside_restores_conflicted() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let root = sb.home().join("journals");
        let path = file(b, &sb, "a.txt", "hello");
        let id = {
            let mut d = Document::open_file(b, &path, false)
                .expect("open")
                .with_journal_root(root.clone());
            d.edit(b, ME, ins(5, " world")).expect("typing");
            d.sync_journal(b).expect("sync");
            d.id
        };
        eitri::replace_file(b, &path, b"HELLO").expect("same length, another text");
        for _ in 0..2 {
            let back = Document::restore(b, &root, id, Some(&path)).expect("restores");
            assert_eq!(text(&back), "hello world", "the user's text shows");
            assert_conflicted(&back, "HELLO");
        }
        assert_eq!(journal_events(b, &root, id).len(), 1);
    })
    .unwrap();
}

/// A document in conflict takes typing, a restart gives it all back, and a save waits for the user's choice.
#[test]
fn edits_on_a_conflicted_document_come_back_and_no_save_writes_over_the_file() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let root = sb.home().join("journals");
        let path = file(b, &sb, "a.txt", "hello");
        let id = {
            let mut d = Document::open_file(b, &path, false)
                .expect("open")
                .with_journal_root(root.clone());
            d.edit(b, ME, ins(5, " world")).expect("typing");
            d.sync_journal(b).expect("sync");
            d.id
        };
        eitri::replace_file(b, &path, b"other").expect("another program writes the file");
        {
            let mut d = Document::restore(b, &root, id, Some(&path)).expect("restores");
            d.edit(b, YOU, ins(11, "?")).expect("typing goes on");
            d.sync_journal(b).expect("sync");
        }
        let mut d = Document::restore(b, &root, id, Some(&path)).expect("restores");
        assert_eq!(text(&d), "hello world?", "all that was typed is back");
        assert_conflicted(&d, "other");
        let e = d.save(b).expect_err("the user did not choose");
        assert_eq!(e.kind(), villa::Kind::Refused);
        assert_eq!(eitri::fs::read(b, &path).expect("reads"), b"other");
        d.transition(DocEvent::KeepMine).expect("the choice");
        d.save_on(
            b,
            &Hub(Some(JournalPos {
                segment: u32::MAX,
                offset: 0,
            })),
        )
        .expect("saves");
        drop(d);
        let back = Document::restore(b, &root, id, Some(&path)).expect("restores");
        assert_eq!(text(&back), "hello world?");
        assert_eq!(back.state(), &DocState::Clean { v: None });
    })
    .unwrap();
}

/// A file that was deleted while its text was not saved: the text shows, and the document says that the file is gone.
#[test]
fn a_deleted_file_makes_the_document_conflicted_not_closed() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let root = sb.home().join("journals");
        let path = file(b, &sb, "a.txt", "hello");
        let mut d = Document::open_bytes(&path, b"hello", None).with_journal_root(root.clone());
        d.edit(b, ME, ins(5, "!")).expect("typing");
        let gone = OnDisk::of(Found::Gone);
        assert!(d.look(&gone).expect("the file is gone").is_none());
        d.sync_journal(b).expect("sync");
        eitri::fs::remove_file(b, &path).expect("deleted");
        let back = Document::restore_text(b, &root, &path, &gone, None).expect("the text is there");
        for doc in [&d, &back] {
            assert_eq!(text(doc), "hello!");
            assert!(
                matches!(
                    doc.state(),
                    DocState::Conflicted {
                        why: Conflict::Gone,
                        ..
                    }
                ),
                "{:?}",
                doc.state()
            );
        }
        // a file with nothing unsaved that is gone is not found
        let other = sb.home().join("b.txt");
        assert_eq!(
            Document::restore_text(b, &root, &other, &gone, None)
                .err()
                .map(|e| e.kind()),
            Some(villa::Kind::NotFound)
        );
    })
    .unwrap();
}

/// A save tells a file that is gone, or its folder, from one that it cannot write.
#[test]
fn a_save_with_no_file_to_write_over_says_that_the_file_is_gone() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let folder = sb.home().join("folder");
        let path = folder.join("a.txt");
        let open = || {
            eitri::fs::create_dir_all(b, &folder).expect("a folder");
            eitri::fs::write(b, &path, "hello").expect("the file");
            let mut d = Document::open_file(b, &path, false).expect("open");
            d.edit(b, ME, ins(5, "!")).expect("typing");
            d
        };
        let why = |d: &Document| match d.state() {
            DocState::Conflicted { why, .. } => why.clone(),
            state => panic!("the save ended well: {state:?}"),
        };
        let mut d = open();
        eitri::fs::remove_file(b, &path).expect("deleted");
        d.save(b).expect_err("the file is gone");
        assert_eq!(why(&d), Conflict::Gone);
        let mut d = open();
        eitri::fs::remove_dir_all(b, &folder).expect("deleted");
        d.save(b).expect_err("the folder is gone");
        assert_eq!(why(&d), Conflict::Gone);
        // the user puts the file back, and there is still no folder
        d.transition(skjal::DocEvent::KeepMine).expect("keep mine");
        d.save(b).expect_err("no folder");
        assert!(matches!(why(&d), Conflict::SaveFailed { .. }));
        assert_eq!(text(&d), "hello!");
    })
    .unwrap();
}

/// The marks of a start: the files with text that is not saved, and not those whose changes were saved or taken back.
#[test]
fn the_journals_name_the_files_with_unsaved_text() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let root = sb.home().join("journals");
        assert_eq!(
            skjal::unsaved_files(b, &root).expect("no journals"),
            skjal::Kept::default(),
            "no folder yet"
        );
        let open = |name: &str| {
            let path = file(b, &sb, name, "hello");
            let mut d = Document::open_bytes(&path, b"hello", None).with_journal_root(root.clone());
            d.edit(b, ME, ins(0, "x")).expect("typing");
            (d, path)
        };
        let (typed, typed_path) = open("typed.txt");
        let (mut saved, saved_path) = open("saved.txt");
        saved.save(b).expect("saves");
        let (mut undone, undone_path) = open("undone.txt");
        undone
            .undo(b, ME, false, false, Vec::new())
            .expect("taken back");
        for d in [&typed, &saved, &undone] {
            d.sync_journal(b).expect("sync");
        }
        let mut kept = skjal::unsaved_files(b, &root).expect("the journals read");
        kept.saved.sort();
        assert_eq!(
            kept,
            skjal::Kept {
                files: vec![typed_path],
                saved: vec![saved_path, undone_path],
                unread: Vec::new(),
            }
        );
    })
    .unwrap();
}

/// Events with no record of the text they stand on are replayed on no text.
#[test]
fn an_event_with_no_base_record_is_not_replayed() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let (made, root) = (sb.home().join("made"), sb.home().join("journals"));
        let path = file(b, &sb, "a.txt", "hello");
        let id = {
            let mut d = Document::open_file(b, &path, false)
                .expect("open")
                .with_journal_root(made.clone());
            d.edit(b, ME, ins(5, "!")).expect("typing");
            d.sync_journal(b).expect("sync");
            d.id
        };
        let j = Journal::open(b, &root, id).expect("a journal");
        for ev in journal_events(b, &made, id) {
            j.append(b, &ev).expect("the event alone");
        }
        j.sync(b).expect("sync");
        drop(j);
        for now in ["hello", "changed"] {
            eitri::replace_file(b, &path, now.as_bytes()).expect("the file");
            let back = Document::restore(b, &root, id, Some(&path)).expect("restores");
            assert_eq!(text(&back), now);
            assert_conflicted(&back, now);
        }
    })
    .unwrap();
}

#[test]
fn an_untitled_document_replays_on_its_empty_text() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let root = sb.home().join("journals");
        let id = DocId(77);
        {
            let mut d = Document::untitled(id).with_journal_root(root.clone());
            d.edit(b, ME, ins(0, "notes")).expect("typing");
            d.sync_journal(b).expect("sync");
        }
        for _ in 0..2 {
            let back = Document::restore(b, &root, id, None).expect("restores");
            assert_eq!(text(&back), "notes");
            assert!(
                matches!(back.state(), DocState::Dirty { .. }),
                "{:?}",
                back.state()
            );
        }
    })
    .unwrap();
}

fn assert_send<T: Send>() {}

#[test]
fn an_edit_during_a_save_job_is_replayed_once() {
    saman::entry(|b| {
    let sb = raun::Sandbox::new();
    let root = sb.home().join("journals");
    let path = file(b, &sb, "a.txt", "hello");
    assert_send::<skjal::SaveJob>();
    let mut d = Document::open_file(b, &path, false)
        .expect("open")
        .with_journal_root(root.clone());
    d.edit(b, ME, ins(5, " world")).expect("before the job");
    let job = d.save_job().expect("the job takes the text now");
    // typing goes on while the job runs: it is not in the file
    d.edit(b, ME, ins(11, "!")).expect("during the job");
    let receipt = job.run(b).expect("the file is written");
    assert_eq!(
        eitri::fs::read_to_string(b, &path).expect("reads"),
        "hello world",
        "the file has the text the job took, not the later edit"
    );
    d.saved(receipt).expect("the save point");
    d.edit(b, ME, ins(12, "?")).expect("after the save point");
    d.sync_journal(b).expect("sync");
    let back = Document::restore(b, &root, d.id, Some(&path)).expect("replays");
    assert_eq!(
        text(&back),
        "hello world!?",
        "the edit during the job and the one after it are replayed once each; the one before it is in the file"
    );
}).unwrap();
}

#[test]
fn a_receipt_of_another_document_is_refused() {
    saman::entry(|b2| {
        let sb = raun::Sandbox::new();
        let a = file(b2, &sb, "a.txt", "a");
        let b = file(b2, &sb, "b.txt", "b");
        let mut da = Document::open_file(b2, &a, false).expect("open");
        let mut db = Document::open_file(b2, &b, false).expect("open");
        let receipt = db.save_job().expect("job").run(b2).expect("runs");
        assert_eq!(
            da.saved(receipt).expect_err("not its receipt").kind(),
            villa::Kind::Invalid
        );
    })
    .unwrap();
}

#[test]
fn save_refuses_a_document_it_cannot_write() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let path = file(b, &sb, "a.txt", "hello");
        let mut ro = Document::open_file(b, &path, true).expect("open");
        assert_eq!(
            ro.save(b).expect_err("read-only").kind(),
            villa::Kind::Refused
        );
        let mut untitled = Document::untitled(DocId(5));
        assert_eq!(
            untitled.save(b).expect_err("no file").kind(),
            villa::Kind::Invalid
        );
    })
    .unwrap();
}

#[test]
fn a_save_cuts_the_journal_so_a_restart_applies_only_the_later_edits() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let root = sb.home().join("journals");
        let path = file(b, &sb, "a.txt", "hello");
        let id = {
            let mut d = Document::open_file(b, &path, false)
                .expect("open")
                .with_journal_root(root.clone());
            d.edit(b, ME, ins(5, " world")).expect("before the save");
            d.save(b).expect("saves");
            d.edit(b, ME, ins(11, "!")).expect("after the save");
            d.sync_journal(b).expect("sync");
            d.id
        };
        let d = Document::restore(b, &root, id, Some(&path)).expect("replays");
        assert_eq!(
            text(&d),
            "hello world!",
            "the edit before the save is in the file, once; the one after it comes from the journal"
        );
        // a second save, with no edit since: the restart still gives the same text
        let again = {
            let mut d = d;
            d.save(b).expect("saves");
            d.sync_journal(b).expect("sync");
            Document::restore(b, &root, id, Some(&path)).expect("replays")
        };
        assert_eq!(
            text(&again),
            "hello world!",
            "a save with no edits since changes nothing"
        );
    })
    .unwrap();
}

#[derive(Clone, Debug)]
enum Step {
    Type(usize, String),
    Save,
    Restart,
}

fn step() -> impl proptest::strategy::Strategy<Value = Step> {
    use proptest::prelude::*;
    prop_oneof![
        6 => (any::<usize>(), "[a-z]{1,4}").prop_map(|(at, s)| Step::Type(at, s)),
        2 => Just(Step::Save),
        2 => Just(Step::Restart),
    ]
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig::with_cases(24))]

    /// Over random typing, saves and restarts, the document after a restart has the text it had at its last edit, and no
    /// edit is applied twice (an edit before a save is in the file; one after it is in the journal).
    #[test]
    fn a_restart_gives_the_text_of_the_last_edit_whatever_came_before(
        steps in proptest::collection::vec(step(), 1..40)
    ) {
        // the case runs with the test thread's blocking token B
        saman::entry(|b| -> Result<(), proptest::test_runner::TestCaseError> {
        let sb = raun::Sandbox::new();
        let root = sb.home().join("journals");
        let path = file(b, &sb, "p.txt", "seed");
        let id = skra::doc_id_of(&path);
        let mut model = String::from("seed");
        let mut d = Document::open_file(b, &path, false)
            .expect("open")
            .with_journal_root(root.clone());
        for s in steps {
            match s {
                Step::Type(at, ins_text) => {
                    let at = at % (model.len() + 1);
                    model.insert_str(at, &ins_text);
                    d.edit(b, ME, ins(at, &ins_text)).expect("edit");
                }
                Step::Save => d.save(b).expect("saves"),
                Step::Restart => {
                    d.sync_journal(b).expect("sync");
                    d = Document::restore(b, &root, id, Some(&path)).expect("replays");
                    proptest::prop_assert_eq!(text(&d), model.clone());
                }
            }
        }
        d.sync_journal(b).expect("sync");
        let last = Document::restore(b, &root, id, Some(&path)).expect("replays");
        proptest::prop_assert_eq!(text(&last), model);
        // a restart never numbers an event twice (the hub drops a number it already has)
        let ids: Vec<EventId> = journal_events(b, &root, id).iter().map(|e| e.id).collect();
        assert_unique(&ids)
        })
        .expect("the test thread takes the token")?;
    }
}

#[test]
fn an_edit_after_a_restart_never_reuses_an_event_number() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let root = sb.home().join("journals");
        let path = file(b, &sb, "a.txt", "hello");
        let id = {
            let mut d = Document::open_file(b, &path, false)
                .expect("open")
                .with_journal_root(root.clone());
            d.edit(b, ME, ins(5, " world")).expect("typing");
            d.save(b).expect("saves");
            d.id
        };
        let mut d = Document::restore(b, &root, id, Some(&path)).expect("replays");
        d.edit(b, ME, ins(0, ">"))
            .expect("typing after the restart");
        d.sync_journal(b).expect("sync");
        let ids: Vec<EventId> = journal_events(b, &root, id).iter().map(|e| e.id).collect();
        assert_eq!(ids.len(), 2);
        assert_ne!(
            ids[0], ids[1],
            "the edit after the restart has a number of its own"
        );
    })
    .unwrap();
}

#[test]
fn remote_events_are_journaled_so_a_restart_gives_the_same_text() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let root = sb.home().join("journals");
        let path = file(b, &sb, "a.txt", "ab");
        let mut d = Document::open_file(b, &path, false)
            .expect("open")
            .with_journal_root(root.clone());
        let remote = Event {
            id: EventId {
                writer: YOU,
                seq: 0,
            },
            parents: Version::default(),
            task: None,
            time_ms: 0,
            op: Op::Insert {
                doc: d.id,
                pos: 0,
                text: "XYZ".into(),
            },
        };
        d.apply_remote(b, &[remote]).expect("the bus event applies");
        d.edit(b, ME, ins(5, "!")).expect("a local edit after it");
        d.sync_journal(b).expect("sync");
        assert_eq!(text(&d), "XYZab!");
        let back = Document::restore(b, &root, d.id, Some(&path));
        assert!(
            back.is_ok(),
            "the replay has every position against the text it was made on"
        );
        assert_eq!(text(&back.expect("replays")), "XYZab!");
    })
    .unwrap();
}

/// The records of the journal segment `n` of document `doc`, as they are on disk.
fn segment_records(
    b: &saman::Blocking,
    root: &std::path::Path,
    doc: DocId,
    n: u32,
) -> Vec<skra::Record> {
    let dir = root.join(format!("{:016x}", doc.0));
    skra::Segment::reader(b, &dir, &format!("{n:04}.seg"), 0)
        .map(|r| r.expect("a whole record").1)
        .collect()
}

fn is_save_record(r: &skra::Record) -> bool {
    matches!(r, skra::Record::Saving { .. } | skra::Record::Saved { .. })
}

/// Each `Base` record of the document's journal, in order: the hash and the file.
fn base_records(
    b: &saman::Blocking,
    root: &std::path::Path,
    doc: DocId,
) -> Vec<([u8; 32], Option<PathBuf>)> {
    (0..8)
        .take_while(|n| {
            let seg = root.join(format!("{:016x}/{n:04}.seg", doc.0));
            eitri::fs::symlink_metadata(b, seg).is_ok()
        })
        .flat_map(|n| segment_records(b, root, doc, n))
        .filter_map(|r| match r {
            skra::Record::Base { hash, path, .. } => Some((hash, path)),
            _ => None,
        })
        .collect()
}

/// The hub finds the text that typing stands on by the last `Base` before it, so a restart that replays nothing writes
/// one: what is typed next does not stand on an event of the run before.
#[test]
fn a_restart_that_replays_nothing_writes_what_the_next_typing_stands_on() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let root = sb.home().join("journals");
        let path = file(b, &sb, "a.txt", "one");
        let mut d = Document::open_file(b, &path, false)
            .expect("open")
            .with_journal_root(root.clone());
        d.edit(b, ME, ins(3, " two")).expect("typing");
        d.save(b).expect("saved");
        d.sync_journal(b).expect("sync");
        let id = d.id;
        drop(d);
        let mut back = Document::restore(b, &root, id, Some(&path)).expect("restores");
        back.edit(b, ME, ins(7, " three")).expect("typing after");
        back.sync_journal(b).expect("sync");
        assert_eq!(
            base_records(b, &root, id),
            [
                (skra::content_hash(b"one"), Some(path.clone())),
                (skra::content_hash(b"one two"), Some(path.clone())),
            ]
        );
        let last = journal_events(b, &root, id).pop().expect("the event");
        assert_eq!(last.parents, Version::default());
    })
    .unwrap();
}

#[test]
fn a_held_save_job_has_done_no_journal_write_and_the_owner_still_answers_edits() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let root = sb.home().join("journals");
        let path = file(b, &sb, "a.txt", "hello");
        let mut d = Document::open_file(b, &path, false)
            .expect("open")
            .with_journal_root(root.clone());
        d.edit(b, ME, ins(5, " world")).expect("typing");
        let job = d.save_job().expect("the owner takes the job");
        d.sync_journal(b).expect("sync");
        assert!(
            !segment_records(b, &root, d.id, 0)
                .iter()
                .any(is_save_record),
            "taking the job hashes nothing and writes no save record: that is the worker's"
        );
        d.edit(b, ME, ins(11, "!"))
            .expect("the owner answers an edit while the job is held");
        assert_eq!(text(&d), "hello world!");
        assert_eq!(
            eitri::fs::read_to_string(b, &path).expect("reads"),
            "hello",
            "the file is not written until the job runs"
        );
        let receipt = job.run(b).expect("the worker runs it");
        d.saved(receipt)
            .expect("the receipt lands, and writes nothing");
        d.sync_journal(b).expect("sync");
        let saves: Vec<skra::Record> = segment_records(b, &root, d.id, 0)
            .into_iter()
            .filter(is_save_record)
            .collect();
        assert!(
            matches!(
                saves.as_slice(),
                [skra::Record::Saving { .. }, skra::Record::Saved { .. }]
            ),
            "the job wrote the intent and then the save point"
        );
    })
    .unwrap();
}

#[test]
fn a_save_point_the_job_wrote_survives_a_receipt_that_never_landed() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let root = sb.home().join("journals");
        let path = file(b, &sb, "a.txt", "hello");
        let mut d = Document::open_file(b, &path, false)
            .expect("open")
            .with_journal_root(root.clone());
        d.edit(b, ME, ins(5, " world")).expect("typing");
        d.sync_journal(b).expect("sync");
        let id = d.id;
        let receipt = d
            .save_job()
            .expect("the job")
            .run(b)
            .expect("the file is written");
        // the process dies here: no `saved` call
        drop((receipt, d));
        assert_eq!(
            eitri::fs::read_to_string(b, &path).expect("reads"),
            "hello world"
        );
        let back = Document::restore(b, &root, id, Some(&path)).expect("replays");
        assert_eq!(
            text(&back),
            "hello world",
            "the file has the edit: the journal's copy of it is not applied again"
        );
    })
    .unwrap();
}

#[test]
fn a_crash_before_the_file_write_replays_everything() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let root = sb.home().join("journals");
        let path = file(b, &sb, "a.txt", "hello");
        let mut d = Document::open_file(b, &path, false)
            .expect("open")
            .with_journal_root(root.clone());
        d.edit(b, ME, ins(5, " world")).expect("typing");
        d.sync_journal(b).expect("sync");
        let id = d.id;
        let job = d.save_job().expect("the job");
        // the process dies before the job runs
        drop((job, d));
        let back = Document::restore(b, &root, id, Some(&path)).expect("replays");
        assert_eq!(
            text(&back),
            "hello world",
            "the file is the old one: the whole journal is replayed"
        );
    })
    .unwrap();
}

fn segment_exists(b: &saman::Blocking, root: &std::path::Path, doc: DocId, n: u32) -> bool {
    eitri::fs::present(
        b,
        root.join(format!("{:016x}", doc.0))
            .join(format!("{n:04}.seg")),
    )
}

#[test]
fn a_save_retires_the_segments_the_hub_has_taken() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let root = sb.home().join("journals");
        let path = file(b, &sb, "a.txt", "hello");
        let mut d = Document::open_file(b, &path, false)
            .expect("open")
            .with_journal_root(root.clone());
        let hub = Hub(Some(JournalPos {
            segment: 99,
            offset: 0,
        }));
        d.edit(b, ME, ins(5, " world")).expect("typing");
        d.save_on(b, &hub).expect("the first save");
        d.edit(b, ME, ins(11, "!")).expect("typing");
        d.save_on(b, &hub).expect("the second save");
        d.sync_journal(b).expect("sync");
        assert!(
            !segment_exists(b, &root, d.id, 0),
            "the hub has all of segment 0 and the file no longer needs it"
        );
        assert!(
            segment_exists(b, &root, d.id, 1),
            "the one holding the file's last event stays"
        );
        let back = Document::restore(b, &root, d.id, Some(&path)).expect("replays");
        assert_eq!(text(&back), "hello world!");
    })
    .unwrap();
}

#[test]
fn a_save_retires_what_the_file_has_also_with_no_hub() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let root = sb.home().join("journals");
        let path = file(b, &sb, "a.txt", "hello");
        let mut d = Document::open_file(b, &path, false)
            .expect("open")
            .with_journal_root(root.clone());
        let silent = Hub(None);
        d.edit(b, ME, ins(5, " world")).expect("typing");
        d.save_on(b, &silent).expect("the first save");
        d.edit(b, ME, ins(11, "!")).expect("typing");
        d.save_on(b, &silent).expect("the second save");
        d.sync_journal(b).expect("sync");
        assert!(
            !segment_exists(b, &root, d.id, 0),
            "the file has all of segment 0"
        );
        assert_eq!(
            eitri::fs::read_to_string(b, &path).expect("reads"),
            "hello world!"
        );
    })
    .unwrap();
}

#[test]
fn a_document_with_no_journal_restores_as_it_was_opened() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let root = sb.home().join("journals");
        let path = file(b, &sb, "a.txt", "plain");
        let d = Document::restore(b, &root, skra::doc_id_of(&path), Some(&path)).expect("opens");
        assert_eq!(text(&d), "plain");
        let u = Document::restore(b, &root, DocId(901), None).expect("opens");
        assert_eq!(
            text(&u),
            "",
            "an untitled document with no journal is empty"
        );
    })
    .unwrap();
}

#[test]
fn scratch_documents_live_in_the_per_user_stream() {
    let a = Document::scratch(ME);
    let b = Document::scratch(ME);
    let c = Document::scratch(YOU);
    assert_eq!(a.stream_name.as_deref(), Some(scratch_stream(ME).as_str()));
    assert_eq!(b.stream_name, a.stream_name, "one stream for one user");
    assert_ne!(c.stream_name, a.stream_name, "another user, another stream");
    assert!(scratch_stream(ME).starts_with("scratch:"));
    assert_ne!(a.id, b.id, "two scratch documents of one user differ");
    assert_eq!(a.binding, None, "a scratch document has no file");
    assert_eq!(text(&a), "");
}

fn docs_with(d: Document) -> (Docs, DocId) {
    let id = d.id;
    let mut docs = Docs::new();
    docs.insert(d);
    (docs, id)
}

#[test]
fn the_restore_file_is_toml_and_round_trips() {
    saman::entry(|b2| {
        let sb = raun::Sandbox::new();
        let path = file(b2, &sb, "a.txt", "one\ntwo\nthree\nfour\n");
        let (docs, id) = docs_with(Document::open_file(b2, &path, false).expect("open"));
        let buf = docs.get(id).expect("open").buffer();
        let mut v = View::new(id);
        v.cursors.set(
            ME,
            buf,
            &[Sel { anchor: 4, head: 7 }, Sel { anchor: 0, head: 0 }],
        );
        v.cursors.set(YOU, buf, &[Sel { anchor: 9, head: 9 }]);
        v.scroll.top_line = 2;
        v.scroll.left_col = 3;
        v.folds.fold(buf, 8, 13);
        v.wrap = Wrap::Soft;
        v.follow = Some(YOU);
        let plain = View::new(id);

        let out = restore::save("main", &[v.clone(), plain], &docs).expect("saves");
        let table: toml::Table = out.parse().expect("the text is TOML");
        assert_eq!(table["preset"].as_str(), Some("main"));
        assert_eq!(table["view"].as_array().map(Vec::len), Some(2));

        let back = restore::load(&out, &docs).expect("loads");
        assert_eq!(back.len(), 2);
        let b = docs.get(id).expect("open").buffer();
        assert_eq!(back[0].doc, id);
        assert_eq!(
            back[0].cursors.get(ME, b).expect("mine"),
            vec![Sel { anchor: 4, head: 7 }, Sel { anchor: 0, head: 0 }]
        );
        assert_eq!(
            back[0].cursors.get(YOU, b).expect("yours"),
            vec![Sel { anchor: 9, head: 9 }]
        );
        assert_eq!(back[0].scroll, v.scroll);
        assert_eq!(back[0].folds.ranges(b).expect("folds"), vec![(8, 13)]);
        assert_eq!(back[0].wrap, Wrap::Soft);
        assert_eq!(back[0].follow, Some(YOU));
        assert_eq!(back[1].scroll, skjal::Scroll::default());
        assert!(back[1].cursors.writers().is_empty());
    })
    .unwrap();
}

#[test]
fn an_untitled_document_is_saved_by_its_id_and_a_missing_one_is_refused() {
    saman::entry(|b| {
        let mut u = Document::untitled(DocId(77));
        u.edit(b, ME, ins(0, "abc")).expect("typing");
        let (docs, id) = docs_with(u);
        let mut v = View::new(id);
        v.cursors.set(
            ME,
            docs.get(id).expect("open").buffer(),
            &[Sel { anchor: 2, head: 2 }],
        );
        let out = restore::save("main", &[v], &docs).expect("saves");
        let back = restore::load(&out, &docs).expect("loads");
        assert_eq!(back[0].doc, DocId(77));
        let empty = Docs::new();
        let e = restore::load(&out, &empty).expect_err("the document is not open");
        assert_eq!(e.kind(), villa::Kind::NotFound);
    })
    .unwrap();
}

#[test]
fn views_come_back_per_window_preset() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let state = sb.home().join("state");
        let path = file(b, &sb, "a.txt", "one\ntwo\nthree\n");
        let (docs, id) = docs_with(Document::open_file(b, &path, false).expect("open"));
        let mut left = View::new(id);
        left.scroll.top_line = 5;
        let mut right = View::new(id);
        right.scroll.top_line = 9;
        restore::write(b, &state, "main", &[left], &docs).expect("writes main");
        restore::write(b, &state, "review", &[right.clone(), right], &docs).expect("writes review");
        assert!(
            eitri::fs::is_file(b, state.join("views").join("main.toml")),
            "one file per preset"
        );
        let main = restore::read(b, &state, "main", &docs).expect("reads main");
        let review = restore::read(b, &state, "review", &docs).expect("reads review");
        assert_eq!(main.len(), 1);
        assert_eq!(main[0].scroll.top_line, 5);
        assert_eq!(review.len(), 2);
        assert_eq!(review[1].scroll.top_line, 9);
        assert!(
            restore::read(b, &state, "other", &docs)
                .expect("a preset never saved")
                .is_empty(),
            "no file, no views"
        );
        let e = restore::write(b, &state, "../escape", &[], &docs)
            .expect_err("a path is no preset name");
        assert_eq!(e.kind(), villa::Kind::Invalid);
    })
    .unwrap();
}
