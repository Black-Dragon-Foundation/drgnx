//! The owner of the clipboard's pieces (`drgnx::clipboard`): what an act shows at once, what the disk has after it, and
//! what never gets there.
//!
//! test-pattern: real files in the sandbox's temp HOME and the owner's own thread. A wait is for the thread's answer.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use drgnx::clipboard::owner::{Act, NotKept, Pieces, Private, limits};
use drgnx::clipboard::rows::{self, Here, Question};
use drgnx::inbox::{Inbox, inbox};
use drgnx::link::Msg;
use skra::pieces::{How, Keep, Limits, NoDisk, Origin, PieceId};
use skra::refuse_writes_under;

const WINDOW: u64 = 1;

struct Bench {
    pieces: Pieces,
    inbox: Inbox<Msg>,
}

impl Bench {
    fn start(b: &saman::Blocking, dir: &Path, limits: Limits) -> Bench {
        let (inbox, post) = inbox().unwrap();
        let pieces = Pieces::start(b, Some(dir.to_path_buf()), limits, post).unwrap();
        Bench { pieces, inbox }
    }

    /// Each act so far has its answer. An act of its own waits for the read of the log too.
    fn settle(&mut self) {
        self.pieces.take(Act::Limits(Limits::default()));
        while self.pieces.waits() {
            saman::ui::wait_readable(&[self.inbox.wake_fd()]).unwrap();
            self.inbox.take();
            self.pieces.answers();
        }
    }

    fn new_piece(&mut self, how: How, text: &str, private: Option<Private>) -> PieceId {
        let made = self.pieces.take(Act::New {
            how,
            origin: gateway(),
            parts: Vec::new(),
            text: Arc::from(text),
            private,
        });
        made.expect("the text is a piece")
    }

    fn copy(&mut self, text: &str) -> PieceId {
        self.new_piece(How::Copied, text, Some(Private::Normal))
    }

    fn texts(&self) -> Vec<&str> {
        self.pieces.rows().iter().map(|p| &*p.text).collect()
    }
}

fn gateway() -> Origin {
    Origin::File {
        project: "/work/demo".into(),
        path: "/work/demo/src/gateway.rs".into(),
        line: 119,
        step: None,
    }
}

fn folder(sb: &raun::Sandbox) -> PathBuf {
    sb.home().join("state/text-history/pieces")
}

pub(crate) fn bytes_have(b: &saman::Blocking, dir: &Path, text: &str) -> bool {
    let Ok(files) = eitri::fs::read_dir(b, dir) else {
        return false;
    };
    files.into_iter().any(|e| {
        let bytes = eitri::fs::read(b, e.unwrap().path()).unwrap();
        bytes.windows(text.len()).any(|w| w == text.as_bytes())
    })
}

#[test]
fn a_copy_does_not_wait_for_the_disk() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let mut bench = Bench::start(b, &folder(&sb), Limits::default());
        bench.copy("one");
        bench.copy("two");
        assert_eq!(bench.texts(), ["two", "one"], "no answer was taken yet");
        assert!(bench.pieces.waits());
        bench.settle();
        assert_eq!(bench.texts(), ["two", "one"]);
    })
    .unwrap();
}

#[test]
fn a_copy_makes_one_piece_and_the_same_text_goes_to_the_top() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let mut bench = Bench::start(b, &folder(&sb), Limits::default());
        bench.copy("one");
        bench.copy("two");
        bench.copy("one");
        bench.settle();
        assert_eq!(bench.texts(), ["one", "two"]);
    })
    .unwrap();
}

#[test]
fn a_text_that_comes_back_from_a_manager_is_not_a_second_piece() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let mut bench = Bench::start(b, &folder(&sb), Limits::default());
        bench.copy("one");
        bench.copy("two");
        bench.pieces.take(Act::New {
            how: How::Pasted,
            origin: Origin::Outside { program: None },
            parts: Vec::new(),
            text: Arc::from("one"),
            private: Some(Private::Normal),
        });
        bench.settle();
        assert_eq!(bench.texts(), ["one", "two"]);
        let rows = bench.pieces.rows();
        assert_eq!(rows[0].used.origin, gateway(), "it keeps its place");
    })
    .unwrap();
}

#[test]
fn a_copy_that_is_made_before_the_log_is_read_goes_on_top() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let dir = folder(&sb);
        let mut first = Bench::start(b, &dir, Limits::default());
        first.copy("of the last time");
        first.pieces.end(b);

        let mut bench = Bench::start(b, &dir, Limits::default());
        bench.copy("of now");
        assert_eq!(bench.texts().first(), Some(&"of now"));
        bench.settle();
        assert_eq!(bench.texts(), ["of now", "of the last time"]);
    })
    .unwrap();
}

#[test]
fn the_end_of_the_program_waits_for_the_last_copy() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let dir = folder(&sb);
        let mut bench = Bench::start(b, &dir, Limits::default());
        for n in 0..50 {
            bench.copy(&format!("copy number {n}."));
        }
        bench.pieces.end(b);
        assert!(bytes_have(b, &dir, "copy number 49."));
    })
    .unwrap();
}

#[test]
fn a_pause_writes_no_piece() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let dir = folder(&sb);
        let mut bench = Bench::start(b, &dir, Limits::default());
        bench.copy("before");
        bench.pieces.take(Act::Pause(true));
        assert!(bench.pieces.paused());
        for how in [How::Copied, How::Cut, How::Killed, How::Pasted] {
            let made = bench.pieces.take(Act::New {
                how,
                origin: gateway(),
                parts: Vec::new(),
                text: Arc::from("in the pause"),
                private: Some(Private::Normal),
            });
            assert_eq!(made, None, "{how:?}");
        }
        bench.settle();
        assert_eq!(bench.texts(), ["before"]);
        assert!(!bytes_have(b, &dir, "in the pause"));
        bench.pieces.take(Act::Pause(false));
        bench.copy("after");
        bench.settle();
        assert_eq!(bench.texts(), ["after", "before"]);
    })
    .unwrap();
}

#[test]
fn a_copy_waits_for_the_private_answer_and_then_is_kept() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let dir = folder(&sb);
        let mut bench = Bench::start(b, &dir, Limits::default());
        let id = bench.new_piece(How::Copied, "waits-for-word", None);
        bench.settle();
        assert_eq!(bench.texts(), ["waits-for-word"]);
        assert_eq!(bench.pieces.rows()[0].keep, Keep::Memory);
        assert!(!bytes_have(b, &dir, "waits-for-word"), "nobody said yes");
        bench.pieces.take(Act::Answered(id, Private::Normal));
        bench.settle();
        assert_eq!(bench.pieces.rows()[0].keep, Keep::Disk);
        assert!(bytes_have(b, &dir, "waits-for-word"));
    })
    .unwrap();
}

#[test]
fn a_copy_waits_for_the_private_answer_and_then_is_not_kept() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let dir = folder(&sb);
        let mut bench = Bench::start(b, &dir, Limits::default());
        let id = bench.new_piece(How::Copied, "of-a-listed-file", None);
        bench.copy("another");
        bench.settle();
        assert_eq!(bench.texts(), ["another", "of-a-listed-file"]);
        assert!(!bytes_have(b, &dir, "of-a-listed-file"));
        bench.pieces.take(Act::Answered(id, Private::Denied));
        bench.settle();
        assert_eq!(bench.texts(), ["another"]);
        bench.pieces.end(b);
        assert!(!bytes_have(b, &dir, "of-a-listed-file"));
    })
    .unwrap();
}

#[test]
fn a_copy_from_an_ignored_file_is_in_memory_only() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let dir = folder(&sb);
        let mut bench = Bench::start(b, &dir, Limits::default());
        bench.new_piece(How::Cut, "known-as-ignored", Some(Private::Ignored));
        let id = bench.new_piece(How::Copied, "ignored-by-the-answer", None);
        bench.pieces.take(Act::Answered(id, Private::Ignored));
        bench.settle();
        assert_eq!(bench.texts(), ["ignored-by-the-answer", "known-as-ignored"]);
        bench.pieces.end(b);
        assert!(!bytes_have(b, &dir, "ignored"));
    })
    .unwrap();
}

#[test]
fn a_known_text_of_another_file_has_its_new_place_after_the_answer() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let mut bench = Bench::start(b, &folder(&sb), Limits::default());
        bench.copy("one");
        bench.copy("two");
        let field = |private| Act::New {
            how: How::Cut,
            origin: Origin::Field,
            parts: Vec::new(),
            text: Arc::from("one"),
            private,
        };
        let id = bench.pieces.take(field(None)).expect("a piece");
        bench.pieces.take(Act::Answered(id, Private::Normal));
        bench.settle();
        assert_eq!(bench.texts(), ["one", "two"]);
        assert_eq!(bench.pieces.rows()[0].used.origin, Origin::Field);
        // the text of a file that may be kept stays, also when it was copied from a secret file later
        let id = bench.pieces.take(field(None)).expect("a piece");
        bench.pieces.take(Act::Answered(id, Private::Denied));
        bench.settle();
        assert_eq!(bench.texts(), ["one", "two"]);
        // and so does one that is in memory only
        let ignored = |private| Act::New {
            how: How::Copied,
            origin: gateway(),
            parts: Vec::new(),
            text: Arc::from("three"),
            private,
        };
        bench.pieces.take(ignored(Some(Private::Ignored)));
        let id = bench.pieces.take(ignored(None)).expect("a piece");
        bench.pieces.take(Act::Answered(id, Private::Denied));
        bench.settle();
        assert_eq!(bench.texts(), ["three", "one", "two"]);
    })
    .unwrap();
}

#[test]
fn a_text_that_is_not_kept_is_said_while_the_clipboard_has_it() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let dir = folder(&sb);
        let mut bench = Bench::start(b, &dir, Limits::default());
        let copy = |text: &str, private| Act::New {
            how: How::Copied,
            origin: gateway(),
            parts: Vec::new(),
            text: Arc::from(text),
            private,
        };
        let secret = copy("hunter2-hunter2", Some(Private::Denied));
        assert_eq!(bench.pieces.take(secret), None);
        assert_eq!(bench.pieces.not_kept(), Some(NotKept::Secret));
        bench.copy("one");
        assert_eq!(
            bench.pieces.not_kept(),
            None,
            "the clipboard has another text"
        );

        let bytes = (16 << 20) + 1;
        let large = copy(&"x".repeat(bytes), Some(Private::Normal));
        assert_eq!(bench.pieces.take(large), None);
        let too_large = Some(NotKept::TooLarge {
            bytes: bytes as u64,
        });
        assert_eq!(bench.pieces.not_kept(), too_large);
        bench.pieces.take(Act::ClipboardLost);
        assert_eq!(bench.pieces.not_kept(), None);
        bench.settle();
        assert_eq!(bench.texts(), ["one"]);
        bench.pieces.end(b);
        assert!(!bytes_have(b, &dir, "hunter2"));
    })
    .unwrap();
}

#[test]
fn an_answer_that_a_text_is_secret_says_so_while_the_clipboard_has_it() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let mut bench = Bench::start(b, &folder(&sb), Limits::default());
        let id = bench.new_piece(How::Copied, "of-a-listed-file", None);
        bench.pieces.take(Act::Answered(id, Private::Denied));
        assert_eq!(bench.pieces.not_kept(), Some(NotKept::Secret));
        let id = bench.new_piece(How::Copied, "of-a-listed-file", None);
        bench.copy("one");
        bench.pieces.take(Act::Answered(id, Private::Denied));
        assert_eq!(bench.pieces.not_kept(), None, "another text is there now");
    })
    .unwrap();
}

#[test]
fn bring_back_works_until_the_view_closes_and_writes_nothing_before() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let dir = folder(&sb);
        // the place of a piece is its time: each copy has another one
        let start = std::time::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let clock = stund::Manual::with_wall(start);
        let _now = clock.on_this_thread();
        let mut bench = Bench::start(b, &dir, Limits::default());
        bench.copy("first-text");
        clock.advance(Duration::from_secs(1));
        let id = bench.copy("second-text");
        clock.advance(Duration::from_secs(1));
        bench.copy("third-text");
        bench.settle();
        bench.pieces.take(Act::Delete { id, view: WINDOW });
        assert_eq!(
            bench.texts().len(),
            3,
            "it is not said before the disk has it"
        );
        bench.settle();
        assert_eq!(bench.texts(), ["third-text", "first-text"]);
        assert!(!bytes_have(b, &dir, "second-text"));
        let deleted = |bench: &Bench, os| -> Vec<PieceId> {
            bench.pieces.deleted_in(os).map(|p| p.id).collect()
        };
        assert_eq!(deleted(&bench, WINDOW), [id]);
        assert_eq!(
            deleted(&bench, WINDOW + 1),
            [],
            "another window's view did not"
        );

        let other = Act::BringBack {
            id,
            view: WINDOW + 1,
        };
        assert_eq!(bench.pieces.take(other), None, "nor can it bring it back");
        let back = bench.pieces.take(Act::BringBack { id, view: WINDOW });
        assert!(back.is_some_and(|new| new != id), "it is a new piece");
        assert_eq!(bench.texts(), ["third-text", "second-text", "first-text"]);
        assert_eq!(deleted(&bench, WINDOW), []);
        bench.settle();
        assert_eq!(bench.texts(), ["third-text", "second-text", "first-text"]);
        assert!(bytes_have(b, &dir, "second-text"));

        let id = back.expect("the piece");
        bench.pieces.take(Act::Delete { id, view: WINDOW });
        bench.settle();
        bench.pieces.take(Act::ViewClosed(WINDOW));
        assert_eq!(deleted(&bench, WINDOW), []);
        assert_eq!(bench.pieces.take(Act::BringBack { id, view: WINDOW }), None);
        bench.settle();
        assert_eq!(bench.texts(), ["third-text", "first-text"]);
    })
    .unwrap();
}

#[test]
fn a_view_that_closed_before_the_delete_ended_keeps_nothing_to_bring_back() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let mut bench = Bench::start(b, &folder(&sb), Limits::default());
        let id = bench.copy("one");
        bench.copy("two");
        bench.settle();
        bench.pieces.take(Act::Delete { id, view: WINDOW });
        bench.pieces.take(Act::ViewClosed(WINDOW));
        bench.settle();
        assert_eq!(bench.texts(), ["two"]);
        assert_eq!(bench.pieces.deleted_in(WINDOW).count(), 0);
    })
    .unwrap();
}

#[test]
fn a_piece_that_could_not_be_deleted_stays_and_says_why() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let dir = folder(&sb);
        let mut bench = Bench::start(b, &dir, Limits::default());
        let id = bench.copy("one");
        bench.settle();
        refuse_writes_under(&dir, Some(ErrorKind::StorageFull));
        bench.pieces.take(Act::Delete { id, view: WINDOW });
        bench.settle();
        assert_eq!(bench.texts(), ["one"]);
        let why = bench.pieces.could_not_delete(id).map(str::to_owned);
        assert!(why.is_some_and(|why| !why.is_empty()));
        assert_eq!(bench.pieces.deleted_in(WINDOW).count(), 0);

        refuse_writes_under(&dir, None);
        bench.pieces.take(Act::Delete { id, view: WINDOW });
        assert_eq!(bench.pieces.could_not_delete(id), None, "it is tried again");
        bench.settle();
        assert_eq!(bench.texts(), Vec::<&str>::new());
    })
    .unwrap();
}

#[test]
fn a_piece_that_is_copied_from_the_list_goes_to_the_top() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let mut bench = Bench::start(b, &folder(&sb), Limits::default());
        let id = bench.copy("one");
        bench.copy("two");
        bench.pieces.take(Act::Used(id));
        assert_eq!(bench.texts(), ["one", "two"], "at once");
        bench.settle();
        assert_eq!(bench.texts(), ["one", "two"]);
    })
    .unwrap();
}

#[test]
fn a_second_program_says_that_it_keeps_nothing_on_the_disk() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let dir = folder(&sb);
        let mut first = Bench::start(b, &dir, Limits::default());
        first.copy("of the first");
        first.settle();
        let mut second = Bench::start(b, &dir, Limits::default());
        second.copy("of the second");
        second.settle();
        assert_eq!(second.texts(), ["of the second"]);
        assert_eq!(second.pieces.no_disk(), Some(&NoDisk::OtherProgram));
        assert_eq!(first.pieces.no_disk(), None);
        assert!(!bytes_have(b, &dir, "of the second"));
    })
    .unwrap();
}

#[test]
fn the_limits_are_settings_and_a_change_counts_at_once() {
    saman::entry(|b| {
        let settings = skipan::Settings::new();
        let shipped = include_str!("../../settings/defaults.toml");
        skipan::define_shipped(&settings, shipped).unwrap();
        assert_eq!(limits(&settings).unwrap(), Limits::default());
        let set = |key, n: u64| {
            settings
                .set_override(b, key, serde_json::json!(n), None, "t")
                .unwrap();
        };
        set("clipboard.pieces", 2);
        set("clipboard.limit-mib", 1);
        set("clipboard.days", 3);
        let small = limits(&settings).unwrap();
        assert_eq!((small.pieces, small.bytes), (2, 1 << 20));
        assert_eq!(small.largest, 1 << 20, "one piece is never above all");
        assert_eq!(small.age_ms, Some(3 * 24 * 60 * 60 * 1000));

        let sb = raun::Sandbox::new();
        let mut bench = Bench::start(b, &folder(&sb), Limits::default());
        for text in ["one", "two", "three"] {
            bench.copy(text);
        }
        bench.pieces.take(Act::Limits(small));
        bench.settle();
        assert_eq!(bench.texts(), ["three", "two"]);
    })
    .unwrap();
}

fn copied(origin: Origin, text: &str, private: Private) -> Act {
    Act::New {
        how: How::Copied,
        origin,
        parts: Vec::new(),
        text: Arc::from(text),
        private: Some(private),
    }
}

/// The rows that QUESTION has, each as its words.
fn found(bench: &Bench, question: &Question) -> Vec<String> {
    let all = rows::gather(&bench.pieces, WINDOW, Vec::new(), &[]);
    let found = question.pick(&all, &saman::Cancel::new()).expect("no stop");
    let here = Here::default();
    found.iter().map(|r| here.words(r)).collect()
}

#[test]
fn a_search_finds_each_word_in_the_text_the_file_or_the_project() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let mut bench = Bench::start(b, &folder(&sb), Limits::default());
        let notes = Origin::File {
            project: "/work/notes-app".into(),
            path: "/work/notes-app/package.json".into(),
            line: 0,
            step: None,
        };
        let field = Origin::Field;
        bench
            .pieces
            .take(copied(notes, "\"vite\": 5", Private::Normal));
        bench
            .pieces
            .take(copied(gateway(), "let Retry = 3;", Private::Normal));
        bench
            .pieces
            .take(copied(field, "retry later", Private::Normal));
        let ask = |words: &str| Question {
            words: words.to_owned(),
            ..Question::default()
        };
        let retry = ["retry later", "let Retry = 3;"];
        assert_eq!(found(&bench, &ask("RETRY")), retry);
        assert_eq!(found(&bench, &ask("retry gateway")), ["let Retry = 3;"]);
        assert_eq!(found(&bench, &ask("in:gateway.rs")), ["let Retry = 3;"]);
        assert_eq!(found(&bench, &ask("notes-app")), ["\"vite\": 5"]);
        assert_eq!(found(&bench, &ask("in:gateway.rs vite")), [""; 0]);
        assert_eq!(found(&bench, &ask("  ")).len(), 3);
        let here = Question {
            project: Some("/work/demo".into()),
            ..Question::default()
        };
        assert_eq!(found(&bench, &here), ["let Retry = 3;"]);
        // a search that is given up has no rows
        let stop = saman::Cancel::new();
        stop.cancel();
        let all = rows::gather(&bench.pieces, WINDOW, Vec::new(), &[]);
        assert!(ask("retry").pick(&all, &stop).is_none());
    })
    .unwrap();
}

#[test]
fn the_places_of_the_words_are_bytes_of_the_text_and_never_overlap() {
    let hits = |text: &str, words: &[&str], most| {
        let words: Vec<String> = words.iter().map(|w| (*w).to_owned()).collect();
        rows::hits(text, &words, most)
    };
    assert_eq!(hits("one Two two", &["two"], 9), [(4, 7), (8, 11)]);
    assert_eq!(hits("retry", &["retr", "etry"], 9), [(0, 5)]);
    assert_eq!(hits("aaaa", &["a"], 2), [(0, 1), (1, 2)]);
    // the small letter of this one is longer than the letter
    assert_eq!(hits("\u{130}x", &["x"], 9), [(2, 3)]);
    assert!(hits("one", &[], 9).is_empty());
}

#[test]
fn each_row_has_spoken_words() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let mut bench = Bench::start(b, &folder(&sb), Limits::default());
        let start = std::time::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let clock = stund::Manual::with_wall(start);
        let _now = clock.on_this_thread();
        let here = Here {
            project: Some("/work/demo".into()),
            day: stund::local(1_800_000_000).day,
        };
        let says = |bench: &Bench, here: &Here| {
            let all = rows::gather(&bench.pieces, WINDOW, Vec::new(), &[]);
            here.says(&all[0])
        };
        let long = format!("\n  {}\nlast", "x".repeat(100));
        bench
            .pieces
            .take(copied(gateway(), &long, Private::Ignored));
        let said = says(&bench, &here);
        let first = "x".repeat(80);
        let want = format!("Copied text, 3 lines: {first}. From gateway.rs, line 120, ");
        assert!(said.starts_with(&want), "{said}");
        let why = " Not kept on the disk: git ignores this file.";
        assert!(said.ends_with(why), "{said}");
        let other = says(&bench, &Here::default());
        assert!(other.contains("line 120 in demo, "), "{other}");

        let secret = copied(gateway(), "hunter2", Private::Denied);
        bench.pieces.take(secret);
        assert_eq!(says(&bench, &here), "Not kept, secret.");
        let large = "x".repeat((16 << 20) + 1);
        bench
            .pieces
            .take(copied(gateway(), &large, Private::Normal));
        assert_eq!(says(&bench, &here), "17 MB, too large to keep.");
        bench.pieces.take(Act::ClipboardLost);

        bench.settle();
        let id = bench.pieces.rows()[0].id;
        bench.pieces.take(Act::Delete { id, view: WINDOW });
        bench.settle();
        assert_eq!(says(&bench, &here), "Deleted. Enter brings it back.");
    })
    .unwrap();
}

#[test]
fn a_kill_that_goes_on_joins_the_text_of_each_cursor() {
    let of = |parts: &[&str], line| {
        let parts = parts.iter().map(|p| (*p).to_owned()).collect();
        mynd::Taken::of(parts, line)
    };
    let two = of(&["a", "b"], 4);
    let next = of(&["c", "d"], 3);
    let after = two.joined(&next, false).expect("two cursors each");
    assert_eq!((after.text.as_str(), after.line), ("ac\nbd", 4));
    assert_eq!(after.sizes(), [2, 2]);
    let before = two.joined(&next, true).expect("two cursors each");
    assert_eq!((before.text.as_str(), before.line), ("ca\ndb", 3));
    assert!(two.joined(&of(&["c"], 0), false).is_none());
    let one = of(&["a"], 0).joined(&of(&["b"], 0), false);
    let one = one.expect("one cursor each");
    assert_eq!((one.text.as_str(), one.parts().is_none()), ("ab", true));
}
