//! The file of a document changes under it: another program writes it, git changes the branch, it goes away or is no text
//! any more. What the document takes, what the user chooses, and that no text of the user is lost or goes into another
//! branch.
//!
//! test-pattern: pure (D) over real files in the sandbox's temp HOME. The folder of git is written as git writes it, in
//! its order: the files, the index, `HEAD`. No git runs.

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use skjal::head::with_git;
use skjal::{
    CameLines, Conflict, DocState, Document, Found, NewStep, OnDisk, Slot, Took, Undone,
    Unreadable, give_back_in, keep_mine_in, take_in,
};
use skra::{Caret, KeptText, Made, WhyKept, WriterId};
use vefr::Edit;

const ME: WriterId = WriterId([1; 16]);
const DISK: WriterId = WriterId([9; 16]);

/// A document that nobody else has.
struct One(RefCell<Document>);

impl Slot for One {
    fn with<R>(&self, f: impl FnOnce(&mut Document) -> villa::Result<R>) -> villa::Result<R> {
        f(&mut self.0.borrow_mut())
    }
}

/// F over D as an owner's document.
fn owned<R>(d: Document, f: impl FnOnce(&One) -> R) -> (Document, R) {
    let one = One(RefCell::new(d));
    let r = f(&one);
    (one.0.into_inner(), r)
}

/// What the file at PATH has now.
fn on_disk(b: &saman::Blocking, path: &Path) -> OnDisk {
    let (found, git) = with_git(b, path, || match eitri::fs::read(b, path) {
        Ok(now) => Found::of(&now),
        Err(_) => Found::Gone,
    });
    OnDisk { found, git }
}

/// The document D after a look at its file, as an editor looks when it hears of a change.
pub(crate) fn look(b: &saman::Blocking, d: Document, path: &Path) -> Document {
    let now = on_disk(b, path);
    owned(d, |one| {
        for _ in 0..3 {
            let Some(merge) = one.with(|d| d.look(&now)).expect("the look") else {
                return;
            };
            let merged = merge.run().expect("the texts compare");
            if take_in(b, one, DISK, merged).expect("the take") != Took::LookAgain {
                return;
            }
        }
        panic!("the look has no end");
    })
    .0
}

/// The user chooses "Keep mine", as the store does it.
pub(crate) fn keep_mine(b: &saman::Blocking, d: Document) -> Document {
    owned(d, |one| {
        match one.with(|d| Ok(d.mine())).expect("the question") {
            Some(merge) => {
                let merged = merge.run().expect("the texts compare");
                let took = take_in(b, one, ME, merged).expect("the choice");
                assert_eq!(took, Took::In);
            }
            None => keep_mine_in(b, one).expect("keep mine"),
        }
    })
    .0
}

fn root(sb: &raun::Sandbox) -> PathBuf {
    sb.home().join("journals")
}

fn text(d: &Document) -> String {
    d.buffer().slice(0..d.buffer().len_chars())
}

fn write(b: &saman::Blocking, path: &Path, text: &str) {
    eitri::replace_file(b, path, text.as_bytes()).expect("another program writes");
}

/// The document of the file as a start of the editor gives it.
fn open(b: &saman::Blocking, sb: &raun::Sandbox, path: &Path) -> Document {
    Document::restore_text(b, &root(sb), path, &on_disk(b, path), None).expect("the file opens")
}

/// The document after a crash.
fn crash(b: &saman::Blocking, sb: &raun::Sandbox, d: Document, path: &Path) -> Document {
    d.sync_journal(b).expect("sync");
    drop(d);
    open(b, sb, path)
}

/// The file `a.txt` with TEXT, in a checkout on `main`, and its document.
fn on_main(b: &saman::Blocking, sb: &raun::Sandbox, text: &str) -> (Document, PathBuf) {
    head(b, sb, "main");
    index(b, sb, 0);
    let path = sb.home().join("a.txt");
    write(b, &path, text);
    (open(b, sb, &path), path)
}

pub(crate) fn head(b: &saman::Blocking, sb: &raun::Sandbox, branch: &str) {
    let git = sb.home().join(".git");
    eitri::fs::create_dir_all(b, &git).expect("a folder");
    let text = format!("ref: refs/heads/{branch}\n");
    eitri::replace_file(b, &git.join("HEAD"), text.as_bytes()).expect("HEAD");
}

/// git writes its index: N makes it another one each time.
fn index(b: &saman::Blocking, sb: &raun::Sandbox, n: usize) {
    let text = "i".repeat(n + 1);
    eitri::replace_file(b, &sb.home().join(".git/index"), text.as_bytes()).expect("the index");
}

/// The user types S at P.
fn typed(d: &mut Document, b: &saman::Blocking, p: usize, s: &str) {
    let e = Edit {
        at: p,
        del: 0,
        ins: s.into(),
    };
    let step = NewStep {
        user: true,
        ..NewStep::by(ME, vec![e])
    };
    d.step(b, step).expect("typing");
}

fn undo(d: &mut Document, b: &saman::Blocking) -> Undone {
    d.undo(b, ME, true, false, Vec::new()).expect("an undo")
}

#[track_caller]
fn is_clean(d: &Document) {
    assert!(
        matches!(d.state(), DocState::Clean { .. }),
        "{:?}",
        d.state()
    );
}

#[track_caller]
fn is_dirty(d: &Document) {
    assert!(
        matches!(d.state(), DocState::Dirty { .. }),
        "{:?}",
        d.state()
    );
}

/// Why the document waits for the user.
#[track_caller]
fn why(d: &Document) -> Conflict {
    match d.state() {
        DocState::Conflicted { why, .. } => why.clone(),
        state => panic!("nothing to choose: {state:?}"),
    }
}

#[test]
fn a_clean_document_reloads_an_outside_change_as_one_edit_by_disk() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let (mut d, path) = on_main(b, &sb, "one\ntwo\nthree\n");
        // never edited: it has no journal, and the next step stands on the new text
        write(b, &path, "one\ntwo\nTHREE\n");
        d = look(b, d, &path);
        assert_eq!(text(&d), "one\ntwo\nTHREE\n");
        is_clean(&d);
        typed(&mut d, b, 0, "0 ");
        d.save(b).expect("saves");
        write(b, &path, "0 one\nzwei\nTHREE\nfour\n");
        d = look(b, d, &path);
        assert_eq!(text(&d), "0 one\nzwei\nTHREE\nfour\n");
        is_clean(&d);
        assert_eq!(
            d.came_lines(),
            [],
            "nothing of the user is unsaved: no marks"
        );
        // the step before the change can still be taken back, and the change stays
        assert!(matches!(undo(&mut d, b), Undone::Done(_)));
        assert_eq!(text(&d), "one\nzwei\nTHREE\nfour\n");
        assert_eq!(
            undo(&mut d, b),
            Undone::Nothing,
            "the change is not the user's"
        );
        is_dirty(&d);
        let d = crash(b, &sb, d, &path);
        assert_eq!(text(&d), "one\nzwei\nTHREE\nfour\n");
        is_dirty(&d);
    })
    .unwrap();
}

#[test]
fn a_dirty_document_becomes_conflicted_on_an_outside_change() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let (mut d, path) = on_main(b, &sb, "one\ntwo\nthree\n");
        typed(&mut d, b, 7, "!");
        // the same line, and a line that touches it
        for now in ["one\nTWO\nthree\n", "one\ntwo\nTHREE\n"] {
            write(b, &path, now);
            d = look(b, d, &path);
            assert_eq!(text(&d), "one\ntwo!\nthree\n", "the user's text stays");
            let hash = skra::content_hash(now.as_bytes());
            assert_eq!(why(&d), Conflict::DiskChanged { hash });
            d = crash(b, &sb, d, &path);
            assert_eq!(why(&d), Conflict::DiskChanged { hash }, "after a crash too");
        }
        typed(&mut d, b, 0, "> ");
        d.save(b).expect_err("the user did not choose");
        // "Keep mine": a crash before the save does not ask again
        d = keep_mine(b, d);
        is_dirty(&d);
        d = crash(b, &sb, d, &path);
        is_dirty(&d);
        assert_eq!(text(&d), "> one\ntwo!\nthree\n");
        // and what comes from the disk after it is merged with the text that the user looked at
        write(b, &path, "one\ntwo\nTHREE\nfour\n");
        d = look(b, d, &path);
        let hash = skra::content_hash(b"one\ntwo\nTHREE\nfour\n");
        assert_eq!(
            why(&d),
            Conflict::DiskChanged { hash },
            "the user's line 3 is another"
        );
        d = keep_mine(b, d);
        d.save(b).expect("saves over the text that the user saw");
        assert_eq!(
            eitri::fs::read_to_string(b, &path).expect("reads"),
            "> one\ntwo!\nthree\n"
        );
    })
    .unwrap();
}

/// "Keep mine" after one outside change of the user's line and of another one: the user's line stays, the other one comes
/// in, and one undo takes the choice back.
#[test]
fn keep_mine_keeps_the_lines_that_both_changed_and_takes_the_others() {
    let theirs = "one\nZWEI\nthree\nfour\nFIVE\n";
    let mine = "one\ntwo!\nthree\nfour\nfive\n";
    let both = "one\ntwo!\nthree\nfour\nFIVE\n";
    let hash = skra::content_hash(theirs.as_bytes());
    // the undo comes at once, or after a crash
    for crashes in [false, true] {
        saman::entry(|b| {
            let sb = raun::Sandbox::new();
            let (mut d, path) = on_main(b, &sb, "one\ntwo\nthree\nfour\nfive\n");
            let file = |b: &saman::Blocking| eitri::fs::read_to_string(b, &path).expect("reads");
            typed(&mut d, b, 7, "!");
            write(b, &path, theirs);
            d = look(b, d, &path);
            assert_eq!(why(&d), Conflict::DiskChanged { hash });
            assert!(!d.keeps_whole());
            d = keep_mine(b, d);
            assert_eq!(text(&d), both);
            is_dirty(&d);
            assert_eq!(
                d.came_lines(),
                [CameLines {
                    rows: 4..5,
                    lines: 1
                }]
            );
            assert_eq!(file(b), theirs, "nothing is written until the save");
            if crashes {
                d = crash(b, &sb, d, &path);
                assert_eq!(text(&d), both);
                is_dirty(&d);
            }
            assert!(matches!(undo(&mut d, b), Undone::Done(_)));
            for start in 0..2 {
                assert_eq!(text(&d), mine, "start {start}");
                assert_eq!(why(&d), Conflict::DiskChanged { hash }, "start {start}");
                d = crash(b, &sb, d, &path);
            }
            d.save(b).expect_err("the question is there again");
            d = keep_mine(b, d);
            // what the user types after the choice goes first
            typed(&mut d, b, 0, "> ");
            assert!(matches!(undo(&mut d, b), Undone::Done(_)));
            assert_eq!(text(&d), both);
            is_dirty(&d);
            d.save(b).expect("over the text that the user saw");
            assert_eq!(file(b), both);
            is_clean(&d);
            // a save is the end of the choice: the undo is one of the text only
            assert!(matches!(undo(&mut d, b), Undone::Done(_)));
            assert_eq!(text(&d), mine);
            is_dirty(&d);
        })
        .unwrap();
    }
}

#[test]
fn a_choice_that_brings_no_lines_is_taken_back_by_one_undo_too() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let (mut d, path) = on_main(b, &sb, "one\n");
        typed(&mut d, b, 0, "1 ");
        write(b, &path, "uno\n");
        d = look(b, d, &path);
        d = keep_mine(b, d);
        is_dirty(&d);
        typed(&mut d, b, 0, "x");
        assert!(matches!(undo(&mut d, b), Undone::Done(_)));
        is_dirty(&d);
        assert!(matches!(undo(&mut d, b), Undone::Done(_)));
        let hash = skra::content_hash(b"uno\n");
        for start in 0..2 {
            assert_eq!(text(&d), "1 one\n", "start {start}");
            assert_eq!(why(&d), Conflict::DiskChanged { hash }, "start {start}");
            d = crash(b, &sb, d, &path);
        }
    })
    .unwrap();
}

/// The user took every step back while the question stands: "Keep mine" has no line of theirs, so the file's text comes.
#[test]
fn keep_mine_of_a_text_with_every_step_taken_back_is_the_files_text() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let (mut d, path) = on_main(b, &sb, "one\n");
        typed(&mut d, b, 0, "1 ");
        write(b, &path, "uno\n");
        d = crash(b, &sb, d, &path);
        assert!(matches!(undo(&mut d, b), Undone::Done(_)));
        assert_eq!(text(&d), "one\n");
        d = keep_mine(b, d);
        assert_eq!(text(&d), "uno\n");
        is_clean(&d);
    })
    .unwrap();
}

/// A kept text of which nobody knows what it was made on: no merge is possible, and the document says so.
#[test]
fn with_no_base_keep_mine_keeps_the_whole_text() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let (mut d, path) = on_main(b, &sb, "one\ntwo\nthree\n");
        typed(&mut d, b, 0, "1 ");
        let keeping = d.keeping(WhyKept::KeptFile).expect("a file's text");
        let mut kept = keeping.text().expect("the text");
        kept.base = None;
        undo(&mut d, b);
        is_clean(&d);
        write(b, &path, "one\ntwo\n3\n");
        d = look(b, d, &path);
        let giving = d.giving_back(kept).expect("nothing unsaved");
        let given = giving.run().expect("runs");
        (d, _) = owned(d, |one| give_back_in(b, one, ME, given).expect("goes back"));
        assert!(matches!(why(&d), Conflict::DiskChanged { .. }));
        assert!(d.keeps_whole());
        assert!(d.mine().is_none());
        // the file's text may still be the choice: then the whole text is one to keep
        let keeping = d.keeping(WhyKept::KeptFile).expect("a file's text");
        let all = keeping.text().expect("the text").text;
        assert_eq!(all, b"1 one\ntwo\nthree\n");
        d = keep_mine(b, d);
        is_dirty(&d);
        // an undo gives the same question back
        assert!(matches!(undo(&mut d, b), Undone::Done(_)));
        assert_eq!(text(&d), "1 one\ntwo\nthree\n");
        assert!(matches!(why(&d), Conflict::DiskChanged { .. }));
        assert!(d.keeps_whole());
        d = keep_mine(b, d);
        d.save(b).expect("saves");
        assert_eq!(
            eitri::fs::read_to_string(b, &path).expect("reads"),
            "1 one\ntwo\nthree\n"
        );
    })
    .unwrap();
}
#[test]
fn a_change_on_other_lines_comes_in_and_my_undo_leaves_it() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let (mut d, path) = on_main(b, &sb, "one\ntwo\nthree\nfour\nfive\n");
        typed(&mut d, b, 0, "1 ");
        // line 3 is new, line 5 goes
        write(b, &path, "one\ntwo\nTHREE\n3b\nfour\n");
        d = look(b, d, &path);
        let both = "1 one\ntwo\nTHREE\n3b\nfour\n";
        assert_eq!(text(&d), both);
        is_dirty(&d);
        let at = |rows, lines| CameLines { rows, lines };
        assert_eq!(d.came_lines(), [at(2..4, 2), at(5..5, 1)]);
        assert_eq!(d.came_count(), 3);
        assert_eq!(d.came_some(1), [at(2..4, 2)]);
        assert_eq!(d.came_at(0..2), [at(2..4, 2)], "it stands at the edge");
        assert_eq!(d.came_at(0..1), []);
        assert!(!d.went_to(0));
        assert!(d.went_to(3), "the cursor came to the block");
        assert_eq!(d.came_lines(), [at(5..5, 1)]);
        // a later change of other lines keeps the marks that are there, and each block has its own
        write(b, &path, "one\ntwo\nTHREE\n3B\nfour\n");
        d = look(b, d, &path);
        assert_eq!(d.came_lines(), [at(3..4, 1), at(5..5, 1)]);
        assert!(d.went_to_char(16), "the line that is new");
        write(b, &path, "one\ntwo\nTHREE\n3b\nfour\n");
        d = look(b, d, &path);
        assert!(d.went_to(3));
        assert_eq!(d.came_lines(), [at(5..5, 1)]);
        d = crash(b, &sb, d, &path);
        assert_eq!(text(&d), both);
        is_dirty(&d);
        // one more change, after the crash
        write(b, &path, "one\ntwo\nTHREE\n3b\n4\n");
        d = look(b, d, &path);
        assert!(matches!(undo(&mut d, b), Undone::Done(_)));
        assert_eq!(text(&d), "one\ntwo\nTHREE\n3b\n4\n");
        is_clean(&d);
        assert_eq!(
            undo(&mut d, b),
            Undone::Nothing,
            "the change is not the user's"
        );
        // a save writes both
        d.undo(b, ME, true, true, Vec::new()).expect("a redo");
        is_dirty(&d);
        d.save(b).expect("the file is as the document knows it");
        assert_eq!(
            eitri::fs::read_to_string(b, &path).expect("reads"),
            "1 one\ntwo\nTHREE\n3b\n4\n"
        );
        assert_eq!(d.came_lines(), []);
    })
    .unwrap();
}

// Proves: lines that another program took away, and those that go with "Keep mine", are no deletions of the user; the
// user's own one stays in the list over them, and goes and comes with an undo and a redo.
#[test]
fn what_goes_on_the_disk_is_no_deletion_of_the_user() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let lines = "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\n";
        let (mut d, path) = on_main(b, &sb, lines);
        let caret = |anchor, head| vec![Caret { anchor, head }];
        let four = Edit {
            at: 14,
            del: 5,
            ins: String::new(),
        };
        let step = NewStep {
            user: true,
            made: Made::Deleted,
            before: caret(14, 19),
            after: caret(14, 14),
            ..NewStep::by(ME, vec![four])
        };
        d.step(b, step).expect("a deletion");
        let gone = |d: &Document| -> Vec<String> {
            let all = d.deletions();
            all.map(|x| x.parts.concat()).collect()
        };
        write(b, &path, &lines.replace("two\n", ""));
        d = look(b, d, &path);
        assert_eq!(text(&d), "one\nthree\nfive\nsix\nseven\neight\n");
        assert_eq!(gone(&d), ["four\n"]);
        assert!(matches!(undo(&mut d, b), Undone::Done(_)));
        assert_eq!(text(&d), lines.replace("two\n", ""));
        assert_eq!(gone(&d), [""; 0]);
        d.undo(b, ME, true, true, Vec::new()).expect("a redo");
        assert_eq!(gone(&d), ["four\n"]);
        typed(&mut d, b, 3, "!");
        write(b, &path, "ONE\nthree\nfour\nfive\nsix\nseven\n");
        d = look(b, d, &path);
        d = keep_mine(b, d);
        assert_eq!(text(&d), "one!\nthree\nfive\nsix\nseven\n");
        assert_eq!(gone(&d), ["four\n"]);
        assert!(matches!(undo(&mut d, b), Undone::Done(_)));
        assert!(matches!(why(&d), Conflict::DiskChanged { .. }));
        assert_eq!(text(&d), "one!\nthree\nfive\nsix\nseven\neight\n");
        assert_eq!(gone(&d), ["four\n"]);
        // a restart reads the history again: what went on the disk is still no deletion
        d.sync_journal(b).expect("sync");
        drop(d);
        let now = OnDisk::of(Found::of(b"ONE\nthree\nfour\nfive\nsix\nseven\n"));
        let d = Document::restore_text(b, &root(&sb), &path, &now, None).expect("the restart");
        assert_eq!(gone(&d), ["four\n"]);
    })
    .unwrap();
}

/// The branch changes under unsaved text: nothing of a branch comes into the text of another one, whenever the editor
/// looks between git's writes, and the way back ends the question.
#[test]
fn a_branch_change_never_moves_text_into_another_branch() {
    let main = "one\ntwo\nthree\n";
    let fix = "one\ntwo\nTHREE of fix\n";
    let mine = "1 one\ntwo\nthree\n";
    saman::entry(|b| {
        for (n, looks) in [[true, true], [true, false], [false, true], [false, false]]
            .into_iter()
            .enumerate()
        {
            let sb = raun::Sandbox::new();
            let (mut d, path) = on_main(b, &sb, main);
            typed(&mut d, b, 0, "1 ");
            // git writes the file, then its index, and HEAD last
            let lock = sb.home().join(".git/index.lock");
            eitri::replace_file(b, &lock, b"").expect("git works");
            write(b, &path, fix);
            if looks[0] {
                d = look(b, d, &path);
                assert_eq!(
                    text(&d),
                    "1 one\ntwo\nTHREE of fix\n",
                    "no branch changed yet"
                );
            }
            index(b, &sb, n + 1);
            eitri::fs::remove_file(b, &lock).expect("git is done with it");
            if looks[1] {
                d = look(b, d, &path);
            }
            head(b, &sb, "fix");
            d = look(b, d, &path);
            assert_eq!(text(&d), mine, "{looks:?}");
            let asks = |d: &Document| {
                let Conflict::BranchChanged { hash, head } = why(d) else {
                    panic!("{looks:?}: {:?}", d.state());
                };
                assert_eq!(hash, Some(skra::content_hash(fix.as_bytes())));
                let branch = head.and_then(|h| h.branch);
                assert_eq!(branch.as_deref(), Some("refs/heads/fix"));
                let of = d.head().and_then(|h| h.branch.as_deref());
                assert_eq!(of, Some("refs/heads/main"), "the text is of main");
            };
            asks(&d);
            d.save(b)
                .expect_err("no save goes into the other branch unasked");
            d = crash(b, &sb, d, &path);
            assert_eq!(text(&d), mine, "{looks:?}");
            asks(&d);
            write(b, &path, main);
            index(b, &sb, n + 7);
            head(b, &sb, "main");
            d = look(b, d, &path);
            assert_eq!(text(&d), mine);
            is_dirty(&d);
        }
    })
    .unwrap();
}

#[test]
fn a_crash_before_head_says_the_branch_leaves_no_line_of_it_in_my_text() {
    let main = "one\ntwo\nthree\n";
    let fix = "one\ntwo\nTHREE of fix\n";
    let mine = "1 one\ntwo\nthree\n";
    saman::entry(|b| {
        // the editor looks while git holds the lock of its index, and after git wrote the index
        for locked in [true, false] {
            let sb = raun::Sandbox::new();
            let (mut d, path) = on_main(b, &sb, main);
            typed(&mut d, b, 0, "1 ");
            let lock = sb.home().join(".git/index.lock");
            eitri::replace_file(b, &lock, b"").expect("git works");
            write(b, &path, fix);
            if !locked {
                index(b, &sb, 1);
                eitri::fs::remove_file(b, &lock).expect("git is done with it");
            }
            d = look(b, d, &path);
            assert_eq!(text(&d), "1 one\ntwo\nTHREE of fix\n", "{locked}");
            d.sync_journal(b).expect("sync");
            drop(d);
            // the editor is gone while git goes on to `HEAD`
            if locked {
                index(b, &sb, 1);
                eitri::fs::remove_file(b, &lock).expect("git is done with it");
            }
            head(b, &sb, "fix");
            let d = open(b, &sb, &path);
            assert_eq!(text(&d), mine, "{locked}");
            let Conflict::BranchChanged { hash, head } = why(&d) else {
                panic!("{locked}: {:?}", d.state());
            };
            assert_eq!(hash, Some(skra::content_hash(fix.as_bytes())));
            let branch = head.and_then(|h| h.branch);
            assert_eq!(branch.as_deref(), Some("refs/heads/fix"));
            // and once more: the journal says it now
            let d = crash(b, &sb, d, &path);
            assert_eq!(text(&d), mine, "{locked}");
        }
    })
    .unwrap();
}

#[test]
fn a_file_that_is_the_same_on_both_branches_asks_nothing() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let (mut d, path) = on_main(b, &sb, "one\ntwo\n");
        typed(&mut d, b, 0, "1 ");
        head(b, &sb, "fix");
        d = look(b, d, &path);
        is_dirty(&d);
        let of = |d: &Document| d.head().and_then(|h| h.branch.clone());
        assert_eq!(of(&d).as_deref(), Some("refs/heads/fix"));
        d = crash(b, &sb, d, &path);
        assert_eq!(text(&d), "1 one\ntwo\n");
        is_dirty(&d);
        // the way back, where the file is another one by now: it was typed on fix
        write(b, &path, "one\n");
        head(b, &sb, "main");
        d = look(b, d, &path);
        assert!(matches!(why(&d), Conflict::BranchChanged { .. }));
        // a branch that has no such file
        eitri::fs::remove_file(b, &path).expect("gone");
        d = look(b, d, &path);
        assert!(matches!(
            why(&d),
            Conflict::BranchChanged { hash: None, .. }
        ));
        assert_eq!(text(&d), "1 one\ntwo\n");
    })
    .unwrap();
}

#[test]
fn a_file_that_cannot_be_compared_leaves_the_text_and_the_choice() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let (mut d, path) = on_main(b, &sb, "one\n");
        typed(&mut d, b, 0, "1 ");
        let bytes = [0xff, 0xfe, 0x00];
        eitri::replace_file(b, &path, &bytes).expect("no text");
        d = look(b, d, &path);
        let no_text = Conflict::Unreadable {
            why: Unreadable::NotText,
        };
        assert_eq!(why(&d), no_text);
        d = crash(b, &sb, d, &path);
        assert_eq!(why(&d), no_text);
        assert_eq!(text(&d), "1 one\n");
        d = keep_mine(b, d);
        d.save(b).expect("over the bytes that were there");
        assert_eq!(eitri::fs::read(b, &path).expect("reads"), b"1 one\n");
    })
    .unwrap();
}

/// "Show the file": the text is kept, and comes back as one step when its branch does.
#[test]
fn a_kept_text_goes_back_into_its_document_with_its_branch() {
    // on the way back the file is as it was, has another line, or has the same line changed
    for (now, want, asks) in [
        ("one\ntwo\nthree\n", "1 one\ntwo\nthree\n", false),
        ("one\ntwo\n3\n", "1 one\ntwo\n3\n", false),
        ("uno\ntwo\nthree\n", "1 one\ntwo\nthree\n", true),
    ] {
        saman::entry(|b| {
            let sb = raun::Sandbox::new();
            let (mut d, path) = on_main(b, &sb, "one\ntwo\nthree\n");
            typed(&mut d, b, 0, "1 ");
            write(b, &path, "one\ntwo\n");
            head(b, &sb, "fix");
            d = look(b, d, &path);
            let id = d
                .keeping(WhyKept::ShowedFile)
                .expect("a file's text")
                .run(b, &root(&sb))
                .expect("kept");
            let merge = d.theirs().expect("a choice").run().expect("the texts");
            let took;
            (d, took) = owned(d, |one| {
                take_in(b, one, DISK, merge).expect("the file's text")
            });
            assert_eq!(took, Took::In);
            assert_eq!(text(&d), "one\ntwo\n");
            is_clean(&d);
            d = crash(b, &sb, d, &path);
            assert_eq!(text(&d), "one\ntwo\n");
            is_clean(&d);

            write(b, &path, now);
            head(b, &sb, "main");
            d = look(b, d, &path);
            is_clean(&d);
            let kept = KeptText::read(b, &root(&sb), &id).expect("reads");
            assert_eq!(kept.what.lines, 1);
            assert!(kept.what.waits);
            let given = d
                .giving_back(kept)
                .expect("nothing unsaved")
                .run()
                .expect("runs");
            let back;
            (d, back) = owned(d, |one| give_back_in(b, one, ME, given).expect("goes back"));
            assert!(back);
            for start in 0..2 {
                assert_eq!(text(&d), want, "start {start}");
                if asks {
                    let hash = skra::content_hash(now.as_bytes());
                    assert_eq!(why(&d), Conflict::DiskChanged { hash });
                } else {
                    is_dirty(&d);
                }
                d = crash(b, &sb, d, &path);
            }
        })
        .unwrap();
    }
}
