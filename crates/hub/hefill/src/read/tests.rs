//! What an agent is told for a read, one read after another over a real ledger table: the lines and their handle, the one
//! line for what it has, the diff for what changed, the cut at 100 lines, and the way back to the full text.
//!
//! test-pattern: pure (A) for the answer's text; the ledger is a scratch `runtime.db`-shaped file.

const MAIN: crate::handle::Checkout = crate::handle::Checkout::main();

use super::*;
use crate::seen::{CREATE, SeenState, state_of};

const MAX: u64 = 40;

fn db() -> (tempfile::TempDir, urdr::Connection) {
    let dir = tempfile::tempdir().expect("a folder");
    let c = urdr::open_fixture(&dir.path().join("read.db")).expect("a scratch store");
    urdr::run_script(&c, CREATE).expect("the tables");
    (dir, c)
}

/// A file with a 40-line function `alpha` on lines 3 to 42, and a tail.
fn source() -> String {
    let mut text = String::from("// head\n\n");
    text.push_str("fn alpha() {\n");
    for i in 1..=38 {
        text.push_str(&format!("    let v{i} = {i};\n"));
    }
    text.push_str("}\n");
    text.push_str("// tail\n");
    text
}

fn alpha() -> Target {
    Target {
        path: "src/a.rs".to_owned(),
        symbol: Some("alpha".to_owned()),
        start: 3,
        end: 42,
    }
}

fn whole(path: &str, start: u32, end: u32) -> Target {
    Target {
        path: path.to_owned(),
        symbol: None,
        start,
        end,
    }
}

/// The line that a read of HANDLE's lines of FILE ends with.
fn proof_of(path: Option<&str>, handle: &crate::handle::Handle, file: &str) -> String {
    let key = crate::handle::Index::new(file).short_key(handle.start, handle.end);
    MAIN.short_line(path, handle, key)
}

fn ask(c: &urdr::Connection, t: &Target, file: &str, fresh: bool, limit: Option<u32>) -> String {
    let asked = Asked {
        at: Some(&MAIN),
        fold: None,
        numbers: true,
        fresh,
        whole: false,
    };
    through(c, "k", t, file, asked, limit, MAX).unwrap_or_else(|e| panic!("{e:?}"))
}

/// A checkout that git cannot name: the lines, and no handle.
#[test]
fn a_read_for_a_checkout_that_is_not_known_names_no_handle() {
    let t = Target {
        path: "a.rs".to_owned(),
        symbol: None,
        start: 1,
        end: 2,
    };
    let asked = Asked {
        fresh: true,
        whole: true,
        at: None,
        fold: None,
        numbers: false,
    };
    let said = read(&[], &t, "one\ntwo\n", asked, None, 1, 100)
        .map(|o| o.text)
        .unwrap_or_default();
    assert!(said.contains("two") && said.ends_with("\n@1-2"), "{said}");
}

/// A key that more than one agent asks under (a session and its subagents): every line each time, never "unchanged" and
/// never a diff against text that another agent was sent.
#[test]
fn a_read_under_a_shared_key_answers_the_text_every_time() {
    let (_d, c) = db();
    let file = source();
    let shared = |file: &str| {
        let asked = Asked {
            at: Some(&MAIN),
            fold: None,
            numbers: true,
            fresh: false,
            whole: true,
        };
        through(&c, "k", &alpha(), file, asked, None, MAX).unwrap_or_else(|e| panic!("{e:?}"))
    };
    let first = shared(&file);
    assert_eq!(shared(&file), first);
    let edited = file.replace("    let v7 = 7;\n", "    let v7 = 70;\n");
    let after = shared(&edited);
    assert_eq!(after.lines().count(), 41, "{after}");
    assert!(after.contains("10:     let v7 = 70;"), "{after}");
}

#[test]
fn a_read_answers_the_lines_and_one_proof_line() {
    let (_d, c) = db();
    let file = source();
    let text = ask(&c, &alpha(), &file, false, None);
    let body: String = crate::ledger::lines(&file, 3, 42);
    let lines: Vec<&str> = text.lines().collect();
    // 40 numbered lines, then the proof
    assert_eq!(lines.len(), 41, "{text}");
    assert_eq!(lines[0], "3: fn alpha() {");
    assert_eq!(lines[39], "42: }");
    let handle = handle_of(&alpha(), &file);
    // asked by a name: the path stands in front, so that the line is what `change` takes as `at`
    assert_eq!(lines[40], proof_of(Some("src/a.rs"), &handle, &file));
    assert!(lines[40].starts_with("src/a.rs@3-42 "), "{text}");
    // the numbers and the proof are the only extra bytes
    assert!(
        text.len() <= body.len() + 40 * 4 + 90,
        "{} bytes",
        text.len()
    );
}

/// With no numbers a read is the lines as the file has them, and its last line says the range, also with no proof.
#[test]
fn a_read_with_no_numbers_sends_the_lines_as_the_file_has_them() {
    let t = whole("a.rs", 2, 3);
    let file = "one\r\n  two\r\nthree\r\n";
    let main = MAIN;
    let plain = |at| {
        let asked = Asked {
            fresh: true,
            whole: true,
            at,
            fold: None,
            numbers: false,
        };
        read(&[], &t, file, asked, None, 1, MAX)
            .map(|o| o.text)
            .unwrap_or_default()
    };
    let proof = proof_of(None, &handle_of(&t, file), file);
    assert!(proof.starts_with("@2-3 "), "{proof}");
    assert_eq!(plain(Some(&main)), format!("  two\nthree\n{proof}"));
    assert_eq!(plain(None), "  two\nthree\n@2-3");
}

#[test]
fn a_second_read_of_an_unchanged_symbol_answers_at_most_120_bytes() {
    let (_d, c) = db();
    let file = source();
    ask(&c, &alpha(), &file, false, None);
    let second = ask(&c, &alpha(), &file, false, None);
    assert!(
        second.starts_with("3-42 unchanged since call 1"),
        "{second}"
    );
    assert!(second.len() <= 120, "{} bytes: {second}", second.len());
    assert!(second.contains("read fresh=true for the text"), "{second}");
    // it says nothing more: no line numbers, no second handle line
    assert_eq!(second.lines().count(), 1, "{second}");
    // a third read still names the call that sent the text
    let third = ask(&c, &alpha(), &file, false, None);
    assert!(third.starts_with("3-42 unchanged since call 1"), "{third}");
}

#[test]
fn a_read_after_a_disk_change_answers_only_the_diff() {
    let (_d, c) = db();
    let file = source();
    ask(&c, &alpha(), &file, false, None);
    let edited = file.replace("    let v7 = 7;\n", "    let v7 = 70;\n");
    let second = ask(&c, &alpha(), &edited, false, None);
    let minus = second.lines().filter(|l| l.starts_with('-')).count();
    let plus = second.lines().filter(|l| l.starts_with('+')).count();
    assert_eq!((minus, plus), (1, 1), "{second}");
    assert!(second.contains("-    let v7 = 7;"), "{second}");
    assert!(second.contains("+    let v7 = 70;"), "{second}");
    // the new proof is there, and the answer is far shorter than the text
    let handle = handle_of(&alpha(), &edited);
    assert!(
        second.contains(&proof_of(Some("src/a.rs"), &handle, &edited)),
        "{second}"
    );
    assert!(second.len() < 500, "{} bytes", second.len());
    // the changed lines are seen now: a read of the edited text is unchanged, at the call that sent the diff
    let third = ask(&c, &alpha(), &edited, false, None);
    assert!(third.contains("unchanged since call"), "{third}");
}

#[test]
fn a_read_by_default_stops_at_100_lines() {
    let (_d, c) = db();
    let file: String = (1..=300).map(|i| format!("line {i}\n")).collect();
    let text = ask(&c, &whole("big.txt", 1, 300), &file, false, Some(100));
    let numbered = text.lines().filter(|l| l.contains(": line ")).count();
    assert_eq!(numbered, 100, "{text}");
    assert!(text.lines().any(|l| l == "more: lines 101-300"), "{text}");
    // the proof is the proof of the lines that were sent
    let sent = handle_of(&whole("big.txt", 1, 100), &file);
    assert!(text.contains(&proof_of(None, &sent, &file)), "{text}");
    // a range the agent names is not cut
    let all = ask(&c, &whole("big.txt", 1, 300), &file, true, None);
    assert_eq!(all.lines().filter(|l| l.contains(": line ")).count(), 300);
    assert!(!all.contains("more: lines"), "{all}");
}

#[test]
fn a_fresh_read_answers_the_full_text_after_an_unchanged() {
    let (_d, c) = db();
    let file = source();
    ask(&c, &alpha(), &file, false, None);
    let unchanged = ask(&c, &alpha(), &file, false, None);
    assert!(unchanged.contains("unchanged"), "{unchanged}");
    let fresh = ask(&c, &alpha(), &file, true, None);
    assert!(fresh.starts_with("3: fn alpha() {"), "{fresh}");
    assert_eq!(fresh.lines().count(), 41, "{fresh}");
    // that read proved the client lost call 1, which is dropped; the fresh read's own entry is the one that counts now
    let after = ask(&c, &alpha(), &file, false, None);
    assert!(after.starts_with("3-42 unchanged since call 3"), "{after}");
}

#[test]
fn a_fresh_read_drops_what_the_client_lost_besides_the_range_it_asked() {
    let (_d, c) = db();
    let file: String = (1..=20).map(|i| format!("line {i}\n")).collect();
    // call 1 sent b.txt, call 2 sent a.txt; the client then says it lost a.txt, so it lost call 2 and what came before
    ask(&c, &whole("b.txt", 1, 5), &file, false, None);
    ask(&c, &whole("a.txt", 1, 5), &file, false, None);
    ask(&c, &whole("a.txt", 1, 5), &file, true, None);
    let b = ask(&c, &whole("b.txt", 1, 5), &file, false, None);
    assert!(b.starts_with("1: line 1"), "{b}");
    // a.txt was sent again by the fresh read (call 3), so it is known
    let a = ask(&c, &whole("a.txt", 1, 5), &file, false, None);
    assert!(a.contains("unchanged since call 3"), "{a}");
}

#[test]
fn a_read_of_lines_30_80_after_1_50_answers_30_50_unchanged_and_51_80_in_full() {
    let (_d, c) = db();
    let file: String = (1..=100).map(|i| format!("line {i}\n")).collect();
    ask(&c, &whole("a.txt", 1, 50), &file, false, None);
    let second = ask(&c, &whole("a.txt", 30, 80), &file, false, None);
    let lines: Vec<&str> = second.lines().collect();
    assert!(
        lines
            .first()
            .is_some_and(|l| l.starts_with("30-50 unchanged since call 1")),
        "{second}"
    );
    assert_eq!(lines[1], "51: line 51");
    assert_eq!(lines[30], "80: line 80", "{second}");
    assert_eq!(
        lines[31],
        proof_of(None, &handle_of(&whole("a.txt", 30, 80), &file), &file)
    );
    assert_eq!(lines.len(), 32);
}

#[test]
fn an_entry_past_the_bound_is_sent_again() {
    let (_d, c) = db();
    let file = source();
    let one = Target {
        symbol: None,
        ..alpha()
    };
    through(
        &c,
        "k",
        &one,
        &file,
        Asked {
            fresh: false,
            whole: false,
            at: Some(&MAIN),
            fold: None,
            numbers: true,
        },
        None,
        2,
    )
    .unwrap();
    // call 2 is inside the bound of 2, call 3 is not
    let second = through(
        &c,
        "k",
        &one,
        &file,
        Asked {
            fresh: false,
            whole: false,
            at: Some(&MAIN),
            fold: None,
            numbers: true,
        },
        None,
        2,
    )
    .unwrap();
    assert!(second.contains("unchanged since call 1"), "{second}");
    let third = through(
        &c,
        "k",
        &one,
        &file,
        Asked {
            fresh: false,
            whole: false,
            at: Some(&MAIN),
            fold: None,
            numbers: true,
        },
        None,
        2,
    )
    .unwrap();
    assert!(third.starts_with("3: fn alpha() {"), "{third}");
}

#[test]
fn a_read_of_lines_the_file_does_not_have_is_refused_with_the_line_count() {
    let (_d, c) = db();
    let file = source();
    match through(
        &c,
        "k",
        &whole("src/a.rs", 100, 120),
        &file,
        Asked {
            fresh: false,
            whole: false,
            at: Some(&MAIN),
            fold: None,
            numbers: true,
        },
        None,
        MAX,
    ) {
        Err(Failure::Refused(why)) => assert!(why.contains("43 lines"), "{why}"),
        other => panic!("{other:?}"),
    }
    // a refused read is no call
    assert_eq!(state_of(&c, "k").unwrap(), None::<SeenState>);
}

#[test]
fn a_read_with_no_ledger_sends_every_line_each_time() {
    let file = source();
    let first = read(
        &[],
        &alpha(),
        &file,
        Asked {
            fresh: false,
            whole: false,
            at: Some(&MAIN),
            fold: None,
            numbers: true,
        },
        None,
        1,
        MAX,
    )
    .unwrap();
    let again = read(
        &[],
        &alpha(),
        &file,
        Asked {
            fresh: false,
            whole: false,
            at: Some(&MAIN),
            fold: None,
            numbers: true,
        },
        None,
        2,
        MAX,
    )
    .unwrap();
    assert_eq!(first.text, again.text);
    assert_eq!(first.puts.len(), 1);
    assert_eq!(first.puts[0].handle, handle_of(&alpha(), &file));
    assert_eq!(first.lost, None);
}
