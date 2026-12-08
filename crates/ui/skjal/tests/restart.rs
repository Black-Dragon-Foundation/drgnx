//! What survives a restart: unsaved and untitled text from the editor's own journal (no hub), scratch documents in the
//! per-user stream, and the views per window preset as a TOML file.
//!
//! test-pattern: pure (D) over real files in the sandbox's temp HOME; no hub, no port.

use std::io::Write;
use std::path::PathBuf;

use skjal::{Docs, Document, Sel, View, Wrap, restore, scratch_stream};
use skra::{DocId, WriterId};
use vefr::Edit;

const ME: WriterId = WriterId([1; 16]);
const YOU: WriterId = WriterId([2; 16]);

fn file(sb: &raun::Sandbox, name: &str, text: &str) -> PathBuf {
    let p = sb.home().join(name);
    let mut f = eitri::create_exclusive(&p, 0o600).expect("a file in the sandbox");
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

#[test]
fn unsaved_and_untitled_text_survive_a_restart() {
    let sb = raun::Sandbox::new();
    let root = sb.home().join("journals");
    let path = file(&sb, "a.txt", "hello");
    let (file_id, untitled_id) = {
        let mut d = Document::open_file(&path, false)
            .expect("open")
            .with_journal_root(root.clone());
        d.edit(ME, ins(5, " world")).expect("unsaved typing");
        d.edit(
            ME,
            Edit {
                at: 0,
                del: 1,
                ins: "J".into(),
            },
        )
        .expect("a replacement");
        d.sync_journal().expect("sync");
        let mut u = Document::untitled(DocId(900)).with_journal_root(root.clone());
        u.edit(ME, ins(0, "notes")).expect("untitled typing");
        u.edit(YOU, ins(5, "!")).expect("another writer");
        u.sync_journal().expect("sync");
        (d.id, u.id)
    };
    // the process ended: only the journals and the file are left
    let mut d = Document::restore(&root, file_id, Some(&path)).expect("the file's journal replays");
    assert_eq!(text(&d), "Jello world", "the unsaved typing came back");
    let u = Document::restore(&root, untitled_id, None).expect("the untitled journal replays");
    assert_eq!(text(&u), "notes!", "the untitled text came back");
    assert_eq!(u.binding, None, "it is still untitled");
    // typing goes on from where it was: a new event follows the old ones
    d.edit(ME, ins(0, ">")).expect("edit after the restart");
    d.sync_journal().expect("sync");
    let again = Document::restore(&root, file_id, Some(&path)).expect("replays again");
    assert_eq!(text(&again), ">Jello world");
}

/// What the editor does at a save: the text goes to the file (a new file under the path, as the editor writes it), then
/// the document is told.
#[test]
fn save_writes_the_file_and_the_save_point_together() {
    let sb = raun::Sandbox::new();
    let root = sb.home().join("journals");
    let path = file(&sb, "a.txt", "hello");
    let mut d = Document::open_file(&path, false)
        .expect("open")
        .with_journal_root(root.clone());
    d.edit(ME, ins(5, " world")).expect("typing");
    assert_eq!(
        eitri::fs::read_to_string(&path).expect("reads"),
        "hello",
        "typing does not touch the file"
    );
    d.save().expect("saves");
    assert_eq!(
        eitri::fs::read_to_string(&path).expect("reads"),
        "hello world",
        "the save wrote the file"
    );
    d.edit(ME, ins(11, "!")).expect("typing after the save");
    d.sync_journal().expect("sync");
    // each edit counts once: the first is in the file, the second comes from the journal
    let back = Document::restore(&root, d.id, Some(&path)).expect("replays");
    assert_eq!(text(&back), "hello world!");
}

fn assert_send<T: Send>() {}

#[test]
fn an_edit_during_a_save_job_is_replayed_once() {
    let sb = raun::Sandbox::new();
    let root = sb.home().join("journals");
    let path = file(&sb, "a.txt", "hello");
    assert_send::<skjal::SaveJob>();
    let mut d = Document::open_file(&path, false)
        .expect("open")
        .with_journal_root(root.clone());
    d.edit(ME, ins(5, " world")).expect("before the job");
    let job = d.save_job().expect("the job takes the text now");
    // typing goes on while the job runs: it is not in the file
    d.edit(ME, ins(11, "!")).expect("during the job");
    let receipt = job.run().expect("the file is written");
    assert_eq!(
        eitri::fs::read_to_string(&path).expect("reads"),
        "hello world",
        "the file has the text the job took, not the later edit"
    );
    d.saved(receipt).expect("the save point");
    d.edit(ME, ins(12, "?")).expect("after the save point");
    d.sync_journal().expect("sync");
    let back = Document::restore(&root, d.id, Some(&path)).expect("replays");
    assert_eq!(
        text(&back),
        "hello world!?",
        "the edit during the job and the one after it are replayed once each; the one before it is in the file"
    );
}

#[test]
fn a_receipt_of_another_document_is_refused() {
    let sb = raun::Sandbox::new();
    let a = file(&sb, "a.txt", "a");
    let b = file(&sb, "b.txt", "b");
    let mut da = Document::open_file(&a, false).expect("open");
    let db = Document::open_file(&b, false).expect("open");
    let receipt = db.save_job().expect("job").run().expect("runs");
    assert_eq!(
        da.saved(receipt).expect_err("not its receipt").kind(),
        villa::Kind::Invalid
    );
}

#[test]
fn save_refuses_a_document_it_cannot_write() {
    let sb = raun::Sandbox::new();
    let path = file(&sb, "a.txt", "hello");
    let mut ro = Document::open_file(&path, true).expect("open");
    assert_eq!(
        ro.save().expect_err("read-only").kind(),
        villa::Kind::Refused
    );
    let mut untitled = Document::untitled(DocId(5));
    assert_eq!(
        untitled.save().expect_err("no file").kind(),
        villa::Kind::Invalid
    );
}

#[test]
fn a_save_cuts_the_journal_so_a_restart_applies_only_the_later_edits() {
    let sb = raun::Sandbox::new();
    let root = sb.home().join("journals");
    let path = file(&sb, "a.txt", "hello");
    let id = {
        let mut d = Document::open_file(&path, false)
            .expect("open")
            .with_journal_root(root.clone());
        d.edit(ME, ins(5, " world")).expect("before the save");
        d.save().expect("saves");
        d.edit(ME, ins(11, "!")).expect("after the save");
        d.sync_journal().expect("sync");
        d.id
    };
    let d = Document::restore(&root, id, Some(&path)).expect("replays");
    assert_eq!(
        text(&d),
        "hello world!",
        "the edit before the save is in the file, once; the one after it comes from the journal"
    );
    // a second save, with no edit since: the restart still gives the same text
    let again = {
        let mut d = d;
        d.save().expect("saves");
        d.sync_journal().expect("sync");
        Document::restore(&root, id, Some(&path)).expect("replays")
    };
    assert_eq!(
        text(&again),
        "hello world!",
        "a save with no edits since changes nothing"
    );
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
        let sb = raun::Sandbox::new();
        let root = sb.home().join("journals");
        let path = file(&sb, "p.txt", "seed");
        let id = skra::doc_id_of(&path);
        let mut model = String::from("seed");
        let mut d = Document::open_file(&path, false)
            .expect("open")
            .with_journal_root(root.clone());
        for s in steps {
            match s {
                Step::Type(at, ins_text) => {
                    let at = at % (model.len() + 1);
                    model.insert_str(at, &ins_text);
                    d.edit(ME, ins(at, &ins_text)).expect("edit");
                }
                Step::Save => d.save().expect("saves"),
                Step::Restart => {
                    d.sync_journal().expect("sync");
                    d = Document::restore(&root, id, Some(&path)).expect("replays");
                    proptest::prop_assert_eq!(text(&d), model.clone());
                }
            }
        }
        d.sync_journal().expect("sync");
        let last = Document::restore(&root, id, Some(&path)).expect("replays");
        proptest::prop_assert_eq!(text(&last), model);
    }
}

#[test]
fn a_document_with_no_journal_restores_as_it_was_opened() {
    let sb = raun::Sandbox::new();
    let root = sb.home().join("journals");
    let path = file(&sb, "a.txt", "plain");
    let d = Document::restore(&root, skra::doc_id_of(&path), Some(&path)).expect("opens");
    assert_eq!(text(&d), "plain");
    let u = Document::restore(&root, DocId(901), None).expect("opens");
    assert_eq!(
        text(&u),
        "",
        "an untitled document with no journal is empty"
    );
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
    let sb = raun::Sandbox::new();
    let path = file(&sb, "a.txt", "one\ntwo\nthree\nfour\n");
    let (docs, id) = docs_with(Document::open_file(&path, false).expect("open"));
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
}

#[test]
fn an_untitled_document_is_saved_by_its_id_and_a_missing_one_is_refused() {
    let mut u = Document::untitled(DocId(77));
    u.edit(ME, ins(0, "abc")).expect("typing");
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
}

#[test]
fn views_come_back_per_window_preset() {
    let sb = raun::Sandbox::new();
    let state = sb.home().join("state");
    let path = file(&sb, "a.txt", "one\ntwo\nthree\n");
    let (docs, id) = docs_with(Document::open_file(&path, false).expect("open"));
    let mut left = View::new(id);
    left.scroll.top_line = 5;
    let mut right = View::new(id);
    right.scroll.top_line = 9;
    restore::write(&state, "main", &[left], &docs).expect("writes main");
    restore::write(&state, "review", &[right.clone(), right], &docs).expect("writes review");
    assert!(
        state.join("views").join("main.toml").is_file(),
        "one file per preset"
    );
    let main = restore::read(&state, "main", &docs).expect("reads main");
    let review = restore::read(&state, "review", &docs).expect("reads review");
    assert_eq!(main.len(), 1);
    assert_eq!(main[0].scroll.top_line, 5);
    assert_eq!(review.len(), 2);
    assert_eq!(review[1].scroll.top_line, 9);
    assert!(
        restore::read(&state, "other", &docs)
            .expect("a preset never saved")
            .is_empty(),
        "no file, no views"
    );
    let e = restore::write(&state, "../escape", &[], &docs).expect_err("a path is no preset name");
    assert_eq!(e.kind(), villa::Kind::Invalid);
}
