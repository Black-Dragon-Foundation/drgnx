//! What a document does when its journal cannot be written: the typing goes on, a save writes the file, and the journal
//! starts again with the whole text as soon as it can. And what the journals keep: a save retires what the file has, and
//! a damaged journal hides no other one.
//!
//! test-pattern: pure (D) over real files in the sandbox's temp HOME; a full disk is `skra::refuse_writes_under`.

use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use skjal::{DocState, Docs, Document};
use skra::{Keep, Trouble, WriterId, refuse_writes_under};
use vefr::Edit;

const ME: WriterId = WriterId([1; 16]);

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

fn read(b: &saman::Blocking, path: &Path) -> String {
    eitri::fs::read_to_string(b, path).expect("reads")
}

/// The file NAME with TEXT, and its document, whose journal is under the folder that comes first.
fn open(
    b: &saman::Blocking,
    sb: &raun::Sandbox,
    name: &str,
    text: &str,
) -> (PathBuf, PathBuf, Document) {
    let root = sb.home().join("journals");
    let path = sb.home().join(name);
    eitri::replace_file(b, &path, text.as_bytes()).expect("a file");
    let d = Document::open_file(b, &path, false)
        .expect("opens")
        .with_journal_root(root.clone());
    (root, path, d)
}

/// What a crash now leaves: the document as a new process opens it. `text`, not saved, and no change of the file.
fn after_a_crash(b: &saman::Blocking, root: &Path, path: &Path, want: &str) {
    let back =
        Document::restore(b, root, skra::doc_id_of(path), Some(path)).expect("the journal reads");
    assert_eq!(text(&back), want);
    assert!(
        matches!(back.state(), DocState::Dirty { .. }),
        "{:?}",
        back.state()
    );
}

#[test]
fn a_disk_that_is_full_and_gets_space_again_loses_no_text() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let (root, path, mut d) = open(b, &sb, "a.txt", "hello");
        d.edit(b, ME, ins(5, " world")).expect("typing");
        d.sync_journal(b).expect("on the disk");
        assert_eq!(d.trouble(), None);
        refuse_writes_under(&root, Some(ErrorKind::StorageFull));
        // the first one is on its way when the disk says no, the others know it
        for (at, c) in [(11, "!"), (12, "?"), (13, ".")] {
            d.edit(b, ME, ins(at, c)).expect("typing goes on");
            d.sync_journal(b).expect_err("the disk is full");
            assert_eq!(d.trouble(), Some(Trouble::DiskFull));
        }
        after_a_crash(b, &root, &path, "hello world");
        refuse_writes_under(&root, None);
        d.edit(b, ME, ins(14, ")")).expect("typing goes on");
        d.sync_journal(b).expect("there is space");
        assert_eq!(d.trouble(), None, "the text is kept again");
        after_a_crash(b, &root, &path, "hello world!?.)");
        // and what comes after stands on it
        d.edit(b, ME, ins(0, ">")).expect("typing");
        d.sync_journal(b).expect("on the disk");
        after_a_crash(b, &root, &path, ">hello world!?.)");
    })
    .unwrap();
}

#[test]
fn a_save_writes_the_file_when_the_journal_cannot_be_written() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let (root, path, mut d) = open(b, &sb, "a.txt", "hello");
        d.edit(b, ME, ins(5, " world")).expect("typing");
        d.sync_journal(b).expect("on the disk");
        refuse_writes_under(&root, Some(ErrorKind::StorageFull));
        d.save(b).expect("the file is written");
        assert_eq!(read(b, &path), "hello world");
        assert!(
            matches!(d.state(), DocState::Clean { .. }),
            "{:?}",
            d.state()
        );
        assert_eq!(
            d.disk(),
            Some(skra::content_hash(b"hello world")),
            "the editor's own write is no change from outside"
        );
        d.edit(b, ME, ins(11, "!")).expect("typing goes on");
        d.save(b).expect("and again");
        assert_eq!(read(b, &path), "hello world!");
        refuse_writes_under(&root, None);
        d.edit(b, ME, ins(12, "?")).expect("typing goes on");
        d.sync_journal(b).expect("there is space");
        after_a_crash(b, &root, &path, "hello world!?");
    })
    .unwrap();
}

#[test]
fn a_journal_folder_that_cannot_be_made_keeps_the_text_in_memory() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let (root, path, mut d) = open(b, &sb, "a.txt", "hello");
        let mut f = eitri::create_exclusive(b, &root, 0o600).expect("a file at the folder's place");
        f.write_all(b"x").expect("write");
        d.edit(b, ME, ins(5, "!")).expect("typing goes on");
        assert_eq!(text(&d), "hello!");
        assert!(
            matches!(d.trouble(), Some(Trouble::Other(_))),
            "{:?}",
            d.trouble()
        );
        d.save(b).expect("the file is written");
        assert_eq!(read(b, &path), "hello!");
        d.edit(b, ME, ins(6, "?")).expect("typing goes on");
        eitri::fs::remove_file(b, &root).expect("the place is free");
        d.edit(b, ME, ins(7, ".")).expect("the next step opens it");
        d.sync_journal(b).expect("on the disk");
        assert_eq!(d.trouble(), None);
        after_a_crash(b, &root, &path, "hello!?.");
    })
    .unwrap();
}

/// A save took its text, then the journal failed and started again with a later text: the end of the save is not the end
/// of what was typed since.
#[test]
fn a_save_from_before_the_journal_started_again_does_not_count_for_the_later_text() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let (root, path, mut d) = open(b, &sb, "a.txt", "hello");
        d.edit(b, ME, ins(5, " world")).expect("typing");
        d.sync_journal(b).expect("on the disk");
        let job = d.save_job().expect("the job takes the text now");
        refuse_writes_under(&root, Some(ErrorKind::StorageFull));
        d.edit(b, ME, ins(11, "!")).expect("during the save");
        d.sync_journal(b).expect_err("the disk is full");
        refuse_writes_under(&root, None);
        d.edit(b, ME, ins(12, "?"))
            .expect("the journal starts again");
        let receipt = job.run(b).expect("the file is written");
        assert!(receipt.unkept().is_none(), "{:?}", receipt.unkept());
        assert_eq!(read(b, &path), "hello world");
        after_a_crash(b, &root, &path, "hello world!?");
        d.saved(receipt).expect("the end of the save");
        assert!(
            matches!(d.state(), DocState::Dirty { .. }),
            "{:?}",
            d.state()
        );
        d.save(b).expect("the rest");
        d.sync_journal(b).expect("on the disk");
        let kept = skjal::unsaved_files(b, &root).expect("the journals read");
        assert!(kept.files.is_empty(), "nothing is unsaved: {kept:?}");
    })
    .unwrap();
}

/// Who shows the trouble hears that it began and that it ended, with no key press between the two.
#[test]
fn the_owner_is_told_when_the_trouble_begins_and_when_it_ends() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let (root, _, d) = open(b, &sb, "a.txt", "hello");
        let told = Arc::new(AtomicUsize::new(0));
        let mut docs = Docs::new();
        let count = told.clone();
        docs.seq_space().on_trouble(Arc::new(move || {
            count.fetch_add(1, Ordering::SeqCst);
        }));
        let id = d.id;
        docs.insert(d);
        let d = docs.get_mut(id).expect("open");
        d.edit(b, ME, ins(5, "!")).expect("typing");
        d.sync_journal(b).expect("on the disk");
        assert_eq!(told.load(Ordering::SeqCst), 0);
        refuse_writes_under(&root, Some(ErrorKind::StorageFull));
        d.edit(b, ME, ins(6, "?")).expect("typing");
        d.sync_journal(b).expect_err("the disk is full");
        assert_eq!(told.load(Ordering::SeqCst), 1, "it began");
        refuse_writes_under(&root, None);
        d.edit(b, ME, ins(7, ".")).expect("typing");
        d.sync_journal(b).expect("there is space");
        assert_eq!(told.load(Ordering::SeqCst), 2, "it ended");
    })
    .unwrap();
}

/// The bytes and the files in the journal's folder of the file `path`.
fn size_of(b: &saman::Blocking, root: &Path, path: &Path) -> (u64, usize) {
    let dir = root.join(format!("{:016x}", skra::doc_id_of(path).0));
    let mut size = (0, 0);
    for entry in eitri::fs::read_dir(b, dir).expect("the folder") {
        size.0 += entry.expect("an entry").metadata().expect("its size").len();
        size.1 += 1;
    }
    size
}

#[test]
fn many_saves_do_not_make_the_journal_grow() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        // a small file has its text in the journal at each save; a large one at some of them
        for (name, start, most, files) in [
            ("small.txt", "hello\n".to_owned(), 4 << 10, 3),
            ("large.txt", "hello\n".repeat(20_000), 400 << 10, 36),
        ] {
            let (root, path, mut d) = open(b, &sb, name, &start);
            for n in 0..200 {
                d.edit(b, ME, ins(0, "x")).expect("typing");
                d.save(b).expect("the save");
                let (bytes, count) = size_of(b, &root, &path);
                assert!(
                    bytes <= most && count <= files,
                    "{name} after save {n}: {bytes} bytes in {count} files"
                );
            }
        }
    })
    .unwrap();
}

/// The last record of the journal of `d` under `root` is the payload `bytes`, in a whole frame.
fn put_record(b: &saman::Blocking, root: &Path, d: &Document, bytes: &[u8]) {
    let mut frame = Vec::new();
    skra::frame(bytes, &mut frame);
    let at = skra::Journal::folder(root, d.id).join("0000.seg");
    eitri::open_append(b, &at, None)
        .expect("the segment")
        .write_all(&frame)
        .expect("write");
}

#[test]
fn a_journal_that_cannot_be_read_is_named_and_kept_and_hides_no_other_one() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let typed = |name| {
            let (root, path, mut d) = open(b, &sb, name, "hello");
            d.edit(b, ME, ins(5, "!")).expect("typing");
            d.sync_journal(b).expect("on the disk");
            (root, path, d)
        };
        let (root, bad, first) = typed("bad.txt");
        let (_, newer, second) = typed("newer.txt");
        let (_, good, other) = typed("good.txt");
        let ids = (first.id, second.id);
        put_record(b, &root, &first, &[0xff; 9]);
        put_record(b, &root, &second, &[skra::FORMAT_VERSION as u8 + 1, 1, 0]);
        drop((first, second, other));
        let mut kept = skjal::unsaved_files(b, &root).expect("the others read");
        assert_eq!(kept.files, [good]);
        kept.unread.sort_by_key(|u| u.path.clone());
        let unread = |path: &Path, id, why| skjal::Unread {
            path: Some(path.to_path_buf()),
            folder: skra::Journal::folder(&root, id),
            why,
        };
        assert_eq!(
            kept.unread,
            [
                unread(&bad, ids.0, skjal::WhyUnread::Damaged),
                unread(&newer, ids.1, skjal::WhyUnread::OtherVersion),
            ]
        );
        let e = Document::restore(b, &root, ids.0, Some(&bad)).err();
        assert_eq!(e.map(|e| e.kind()), Some(villa::Kind::Invalid));
        // it makes room for a new one, and stays
        let aside = skra::Journal::set_aside(b, &root, ids.0).expect("no one writes it");
        assert!(eitri::fs::present(b, aside.join("0000.seg")));
        let mut d = Document::restore(b, &root, ids.0, Some(&bad)).expect("opens");
        assert_eq!(text(&d), "hello");
        d.edit(b, ME, ins(0, ">")).expect("typing");
        d.sync_journal(b).expect("on the disk");
        after_a_crash(b, &root, &bad, ">hello");
    })
    .unwrap();
}

/// Whether some file of the journal of `path` has WORD.
fn journal_has(b: &saman::Blocking, root: &Path, path: &Path, word: &str) -> bool {
    let dir = skra::Journal::folder(root, skra::doc_id_of(path));
    let word = word.as_bytes();
    eitri::fs::read_dir(b, dir)
        .expect("the folder")
        .map(|e| eitri::fs::read(b, e.expect("an entry").path()).expect("reads"))
        .any(|bytes| bytes.windows(word.len()).any(|w| w == word))
}

/// A save as the editor makes it: what the journal keeps is not said yet.
fn save_only(b: &saman::Blocking, d: &mut Document) {
    let receipt = d.save_job().expect("a job").run(b).expect("the file");
    d.saved(receipt).expect("lands");
}

#[test]
fn a_private_document_has_its_text_in_the_journal_only_while_it_is_not_saved() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let (root, path, mut d) = open(b, &sb, "a.txt", "TOKEN=abc");
        d.edit(b, ME, ins(0, "typed ")).expect("typing");
        assert!(d.after_save().is_none(), "it is not saved");
        save_only(b, &mut d);
        assert!(journal_has(b, &root, &path, "TOKEN"), "nobody has said it");
        let settle = |d: &Document, keep| {
            let after = d.after_save().expect("it is saved");
            after.run(b, keep, None).expect("the journal settles")
        };
        assert!(!settle(&d, Keep::NotKnown));
        assert!(journal_has(b, &root, &path, "TOKEN"));
        assert!(settle(&d, Keep::Nothing));
        assert!(!journal_has(b, &root, &path, "TOKEN"));
        assert!(!journal_has(b, &root, &path, "typed"));
        // the undo steps of this run are there, and a crash after one loses nothing
        d.undo(b, ME, false, false, Vec::new()).expect("an undo");
        d.sync_journal(b).expect("on the disk");
        after_a_crash(b, &root, &path, "TOKEN=abc");
        // brought back to the file's text with no save
        d.undo(b, ME, false, true, Vec::new()).expect("a redo");
        assert!(settle(&d, Keep::Nothing));
        assert!(!journal_has(b, &root, &path, "TOKEN"));
        let kept = skjal::unsaved_files(b, &root).expect("reads");
        assert_eq!(kept, skjal::Kept::default());
    })
    .unwrap();
}

/// A crash after the save and before the answer who may keep the text: the next start asks again.
#[test]
fn a_start_removes_the_text_of_a_private_file_that_is_saved_and_of_no_other() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let (root, path, mut d) = open(b, &sb, "a.txt", "TOKEN=abc");
        d.edit(b, ME, ins(0, "typed ")).expect("typing");
        save_only(b, &mut d);
        assert!(
            !skjal::forget_saved(b, &root, &path).expect("a look"),
            "it is open"
        );
        drop(d);
        let (_, other, mut e) = open(b, &sb, "b.txt", "TOKEN=def");
        e.edit(b, ME, ins(0, "typed ")).expect("typing");
        e.sync_journal(b).expect("on the disk");
        drop(e);
        let kept = skjal::unsaved_files(b, &root).expect("reads");
        assert_eq!(
            (&kept.saved, &kept.files),
            (&vec![path.clone()], &vec![other.clone()])
        );
        assert!(skjal::forget_saved(b, &root, &path).expect("the text goes"));
        assert!(!journal_has(b, &root, &path, "TOKEN"));
        assert!(!skjal::forget_saved(b, &root, &other).expect("a look"));
        after_a_crash(b, &root, &other, "typed TOKEN=def");
    })
    .unwrap();
}
