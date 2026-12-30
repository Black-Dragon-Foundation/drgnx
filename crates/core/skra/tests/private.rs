//! What a journal keeps of a private file (the deny list names it, or git ignores it): its unsaved work, and nothing of its
//! text once the file has it all.
//!
//! test-pattern: pure (D) over real files in the sandbox's temp HOME; a crash is the folder as it was at that moment.

use std::path::{Path, PathBuf};

use skra::{
    Begin, DocId, EventId, Journal, JournalPos, Keep, Made, Settled, Step, StepEdit, StepKind,
    Unsaved, Version, WriterId, content_hash,
};

const ME: WriterId = WriterId([7; 16]);
const DOC: DocId = DocId(33);
/// A part of the file's text, and what is typed.
const TOKEN: &str = "TOKEN=abc";
const TYPED: &str = "typed-secret";

fn root(sb: &raun::Sandbox) -> PathBuf {
    sb.home().join("journals")
}

fn file() -> Option<PathBuf> {
    Some(PathBuf::from("/p/private.txt"))
}

fn text_of(text: &str) -> skra::TextOf {
    let bytes = text.as_bytes().to_vec();
    Box::new(move || Ok(bytes))
}

/// The segments of the journal, each with its bytes.
fn segments(b: &saman::Blocking, root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let dir = Journal::folder(root, DOC);
    let mut out = Vec::new();
    for entry in eitri::fs::read_dir(b, &dir).expect("the journal's folder") {
        let path = entry.expect("an entry").path();
        if path.extension().is_some_and(|e| e == "seg") {
            let bytes = eitri::fs::read(b, &path).expect("a segment");
            out.push((path, bytes));
        }
    }
    out.sort();
    out
}

/// Whether the journal has WORD somewhere.
fn has(b: &saman::Blocking, root: &Path, word: &str) -> bool {
    let word = word.as_bytes();
    let mut all = segments(b, root).into_iter();
    all.any(|(_, bytes)| bytes.windows(word.len()).any(|w| w == word))
}

fn open(b: &saman::Blocking, root: &Path, text: &str) -> Journal {
    let probe = Journal::probe(b, root, DOC)
        .expect("the look")
        .expect("nobody has the journal");
    let begin = Begin {
        path: file(),
        hash: content_hash(text.as_bytes()),
        text: text_of(text),
        head: None,
    };
    let j = Journal::open_later(root, DOC, probe, begin, None).expect("opens");
    j.sync(b).expect("the syncer opens it");
    j
}

/// TEXT is typed at the start of the document, as the event SEQ.
fn type_in(b: &saman::Blocking, j: &Journal, seq: u64, text: &str) {
    let step = Step {
        doc: DOC,
        first: EventId { writer: ME, seq },
        parents: Version::default(),
        time_ms: 5,
        kind: StepKind::Typed { continues: false },
        user: true,
        made: Made::Typed,
        group: None,
        line: 0,
        edits: vec![StepEdit {
            ins: text.into(),
            ..StepEdit::default()
        }],
        before: Vec::new(),
        after: Vec::new(),
    };
    j.append_step(b, &step).expect("typed");
    j.sync(b).expect("sync");
}

/// The file has the document's text TEXT now, up to the event SEQ.
fn save(b: &saman::Blocking, j: &Journal, seq: u64, text: &str) {
    let upto = Some(EventId { writer: ME, seq });
    let hash = content_hash(text.as_bytes());
    j.saving(DOC, upto, hash, vec![(ME, seq + 1)])
        .expect("the intent");
    j.mark_saved(b, DOC, upto, vec![(ME, seq + 1)])
        .expect("the save point");
}

fn settle(b: &saman::Blocking, j: &Journal, seq: u64, text: &str, keep: Keep) -> bool {
    let s = Settled {
        doc: DOC,
        path: file(),
        upto: Some(EventId { writer: ME, seq }),
        seqs: vec![(ME, seq + 1)],
        saved: true,
        hash: content_hash(text.as_bytes()),
        len: text.len(),
        text: text_of(text),
    };
    // no hub has read anything of the journal
    j.settle(b, s, keep, JournalPos::default())
        .expect("the journal settles")
}

fn unsaved(b: &saman::Blocking, root: &Path, now: &str) -> Unsaved {
    let now = content_hash(now.as_bytes());
    Journal::read_unsaved(b, root, DOC, &|h| Ok(*h == now)).expect("the journal reads")
}

#[test]
fn a_private_file_keeps_only_its_unsaved_work() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let root = root(&sb);
        let j = open(b, &root, TOKEN);
        type_in(b, &j, 0, TYPED);
        assert!(has(b, &root, TOKEN) && has(b, &root, TYPED), "a crash now");
        let one = format!("{TYPED}{TOKEN}");
        save(b, &j, 0, &one);
        assert!(settle(b, &j, 0, &one, Keep::Nothing));
        assert!(!has(b, &root, TOKEN) && !has(b, &root, TYPED), "one save");
        let got = unsaved(b, &root, &one);
        assert!(!got.is_some() && !got.has_text);
        assert_eq!(got.path, file(), "the journal still names its file");
        assert_eq!(got.seqs.get(&ME), Some(&1), "no number is used twice");

        // the first change after it writes what it stands on, so a restart needs no file
        type_in(b, &j, 1, "more");
        let got = unsaved(b, &root, "another text");
        assert_eq!(got.text.as_deref(), Some(one.as_bytes()));
        assert_eq!(
            (got.events.len(), got.base),
            (1, Some(content_hash(one.as_bytes())))
        );
        let two = format!("more{one}");
        save(b, &j, 1, &two);
        assert!(settle(b, &j, 1, &two, Keep::Nothing));
        assert!(
            !has(b, &root, TOKEN) && !has(b, &root, "more"),
            "a second save"
        );

        // a close, and the next run
        drop(j);
        let j = open(b, &root, &two);
        type_in(b, &j, 2, "last");
        let three = format!("last{two}");
        save(b, &j, 2, &three);
        assert!(settle(b, &j, 2, &three, Keep::Nothing));
        assert!(!has(b, &root, TOKEN) && !has(b, &root, "last"), "a restart");
    })
    .unwrap();
}

/// The journal kept the text of a normal file, and then the file is a private one with no save between.
#[test]
fn a_file_that_is_private_now_loses_what_a_normal_one_kept() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let root = root(&sb);
        let j = open(b, &root, TOKEN);
        type_in(b, &j, 0, TYPED);
        let one = format!("{TYPED}{TOKEN}");
        save(b, &j, 0, &one);
        assert!(settle(b, &j, 0, &one, Keep::Text));
        j.sync(b).expect("sync");
        assert!(has(b, &root, TYPED), "a normal file keeps its text");
        assert!(settle(b, &j, 0, &one, Keep::Nothing));
        assert!(!has(b, &root, TOKEN) && !has(b, &root, TYPED));
    })
    .unwrap();
}

#[test]
fn a_file_that_nobody_can_judge_loses_nothing_and_gets_no_text() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let root = root(&sb);
        let j = open(b, &root, TOKEN);
        type_in(b, &j, 0, TYPED);
        let one = format!("{TYPED}{TOKEN}");
        save(b, &j, 0, &one);
        j.sync(b).expect("sync");
        let before = segments(b, &root);
        assert!(!settle(b, &j, 0, &one, Keep::NotKnown));
        j.sync(b).expect("sync");
        assert_eq!(segments(b, &root), before, "nothing came and nothing went");
        assert!(
            settle(b, &j, 0, &one, Keep::Nothing),
            "the answer comes later"
        );
        assert!(!has(b, &root, TOKEN));
    })
    .unwrap();
}

#[test]
fn an_edit_after_the_save_keeps_the_journal_as_it_is() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let root = root(&sb);
        let j = open(b, &root, TOKEN);
        type_in(b, &j, 0, TYPED);
        let one = format!("{TYPED}{TOKEN}");
        save(b, &j, 0, &one);
        type_in(b, &j, 1, "more");
        assert!(!settle(b, &j, 0, &one, Keep::Nothing), "an edit came since");
        let got = unsaved(b, &root, "another text");
        assert_eq!(got.events.len(), 1, "what is not saved is there");
        assert!(got.text.is_some(), "with what it stands on");
    })
    .unwrap();
}

/// The new segment is on the disk and the older ones are not gone yet: a restart finds nothing unsaved, and the text goes
/// then.
#[test]
fn a_crash_before_the_old_text_is_gone_loses_nothing_and_the_next_start_removes_it() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let root = root(&sb);
        let j = open(b, &root, TOKEN);
        type_in(b, &j, 0, TYPED);
        let one = format!("{TYPED}{TOKEN}");
        save(b, &j, 0, &one);
        j.sync(b).expect("sync");
        let old = segments(b, &root);
        assert!(settle(b, &j, 0, &one, Keep::Nothing));
        assert!(
            !Journal::forget_left(b, &root, DOC, &|_| Ok(true), &|_| true).expect("a look"),
            "a journal that is open is not touched"
        );
        drop(j);
        for (path, bytes) in &old {
            if !eitri::fs::is_file(b, path) {
                eitri::fs::write(b, path, bytes).expect("the old segment");
            }
        }
        assert!(has(b, &root, TOKEN), "as after the crash");
        let got = unsaved(b, &root, &one);
        assert!(!got.is_some(), "nothing is unsaved: {got:?}");
        let now = content_hash(one.as_bytes());
        let gone = Journal::forget_left(b, &root, DOC, &|h| Ok(*h == now), &|u| !u.is_some());
        assert!(gone.expect("the text goes"));
        assert!(!has(b, &root, TOKEN) && !has(b, &root, TYPED));
        let got = unsaved(b, &root, &one);
        assert_eq!((got.is_some(), got.path), (false, file()));
        assert_eq!(got.seqs.get(&ME), Some(&1));
    })
    .unwrap();
}

#[test]
fn an_open_that_waits_for_nothing_says_when_it_did_not_open() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let root = root(&sb);
        let look = || Journal::probe(b, &root, DOC).expect("the look");
        let probe = look().expect("nobody has it");
        let first = open(b, &root, TOKEN);
        assert!(first.opened());
        assert_eq!(look(), None, "someone writes it now");
        type_in(b, &first, 0, TYPED);
        let before = segments(b, &root);
        // it was looked at before the other one opened it
        let begin = Begin {
            path: file(),
            hash: content_hash(b""),
            text: text_of(""),
            head: None,
        };
        let late = Journal::open_later(&root, DOC, probe, begin, None).expect("it does not wait");
        assert!(late.sync(b).is_err());
        assert!(!late.opened() && late.trouble().is_some());
        assert_eq!(segments(b, &root), before, "the other one's text is whole");
    })
    .unwrap();
}
