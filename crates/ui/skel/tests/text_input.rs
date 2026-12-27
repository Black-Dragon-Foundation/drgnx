//! T1 tests of text-input-v3 against nh-recorder (`NH_RECORDER`; it needs the `delete` member of its `text_input`
//! command): enable and the cursor rectangle on enter, preedit and commit in the protocol's order, surrounding text
//! cut to 4000 bytes, and the preedit cleared when focus is lost.  Each test starts its own recorder with a temporary
//! `XDG_RUNTIME_DIR`.  Windows are bare surfaces, as in the keyboard tests: their id is the surface's protocol id.

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fd::BorrowedFd;
use skel::api::*;
use skel::event::*;
use skel::ime::{Cause, Surrounding};
use skel::wayland::WaylandShell;
use skel::wayland::text_input::{SURROUNDING_MAX, serial_since, truncate_surrounding};
use std::ffi::CString;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::Duration;
use stund::Instant;

struct Recorder {
    child: raun::proc::TestChild,
    dir: PathBuf,
    /// The scratch folder: removed when the recorder goes (after its drop has killed the child).
    _scratch: tempfile::TempDir,
}

impl Recorder {
    fn start(_b: &saman::Blocking) -> Recorder {
        // `NH_RECORDER`, else the workspace's own debug build (target/debug/nh-recorder)
        let bin = stig::var_os("NH_RECORDER")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../target/debug/nh-recorder")
            });
        let scratch = tempfile::Builder::new()
            .prefix("nhshell-textinput-")
            .tempdir()
            .unwrap();
        let dir = scratch.path().to_path_buf();
        let profile = Path::new(env!("CARGO_MANIFEST_DIR")).join("../ritari/profiles/sway.json");
        let control = dir.join("control");
        let mut child = raun::proc::TestChild::start(
            Path::new(&bin),
            &[
                "--socket".as_ref(),
                "wl".as_ref(),
                "--control".as_ref(),
                control.as_ref(),
                "--profile".as_ref(),
                profile.as_ref(),
            ],
            &[(stig::SYSTEM_RUNTIME_VAR, dir.as_os_str())],
        )
        .expect("spawn nh-recorder");
        assert_eq!(child.read_line().unwrap(), "READY\n");
        Recorder {
            child,
            dir,
            _scratch: scratch,
        }
    }

    fn open(&self, b: &saman::Blocking) -> WaylandShell {
        let display = CString::new(self.dir.join("wl").as_os_str().as_bytes()).unwrap();
        WaylandShell::open(b, Some(&display)).expect("open the shell on the recorder")
    }

    /// Send `req`; a command that fails (the text input is not enabled yet) is retried for 2 s.
    fn control(&self, b: &saman::Blocking, req: &str) -> String {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let mut s = eitri::socket::connect_unix(b, self.dir.join("control")).unwrap();
            writeln!(s, "{req}").unwrap();
            let mut line = String::new();
            BufReader::new(s).read_line(&mut line).unwrap();
            if line.contains("\"ok\":true") || Instant::now() > deadline {
                return line;
            }
            stund::sleep_blocking(Duration::from_millis(5));
        }
    }

    fn ok(&self, b: &saman::Blocking, req: &str) {
        let reply = self.control(b, req);
        assert!(reply.contains("\"ok\":true"), "{req}: {reply}");
    }

    fn log(&self, b: &saman::Blocking) -> String {
        self.control(b, r#"{"cmd":"input_log","since":0}"#)
    }

    /// Wait until the input log holds `n` entries of request `req`; returns the log.
    fn wait_log(&self, b: &saman::Blocking, req: &str, n: usize) -> String {
        let needle = format!("\"req\":\"{req}\"");
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let log = self.log(b);
            if log.matches(&needle).count() >= n || Instant::now() > deadline {
                assert!(log.matches(&needle).count() >= n, "{req} x{n}: {log}");
                return log;
            }
            stund::sleep_blocking(Duration::from_millis(10));
        }
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.child.kill();
    }
}

fn readable_within(fd: i32, ms: i64) -> bool {
    // SAFETY: the shell's wake descriptor stays open while the shell lives.
    let fd = unsafe { BorrowedFd::borrow_raw(fd) };
    let mut fds = [PollFd::new(&fd, PollFlags::IN)];
    let t = Timespec {
        tv_sec: ms / 1000,
        tv_nsec: (ms % 1000) * 1_000_000,
    };
    matches!(poll(&mut fds, Some(&t)), Ok(n) if n > 0)
}

/// What a text-input record came to, with its text fetched.
#[derive(Debug, PartialEq)]
enum Rec {
    Preedit(String, i32, i32),
    Commit(String),
    Delete(u32, u32),
}

/// The next `n` text-input records, with their texts taken.
fn records(shell: &mut WaylandShell, n: usize) -> Vec<Rec> {
    let mut out = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(3);
    while out.len() < n && Instant::now() < deadline {
        readable_within(shell.wake_fd(), 100);
        while let Some(ev) = shell.next_event().unwrap() {
            let mut text = |id: u32, len: u32| {
                if id == 0 {
                    assert_eq!(len, 0, "a record without text id has len 0");
                    return String::new();
                }
                assert_eq!(shell.text_len(id).unwrap(), len as usize);
                String::from_utf8(shell.take_text(id).unwrap()).unwrap()
            };
            match ev.event {
                ShellEvent::Preedit(t) => {
                    let s = text(t.id, t.len);
                    out.push(Rec::Preedit(s, t.cursor_begin, t.cursor_end));
                }
                ShellEvent::CommitText(t) => out.push(Rec::Commit(text(t.id, t.len))),
                ShellEvent::DeleteSurrounding(t) => out.push(Rec::Delete(t.before, t.after)),
                _ => {}
            }
        }
    }
    out
}

/// A shell with a surface that has text input enabled and keyboard focus; the recorder has seen the enable.
fn focused(b: &saman::Blocking) -> (Recorder, WaylandShell, u64) {
    let rec = Recorder::start(b);
    let mut shell = rec.open(b);
    let surface = shell.surface_new().unwrap();
    shell.flush().unwrap();
    shell.text_input_enable(surface, true).unwrap();
    rec.ok(b, &format!(r#"{{"cmd":"focus","surface":{surface}}}"#));
    rec.wait_log(b, "text_input.commit", 1);
    (rec, shell, surface)
}

#[allow(clippy::module_inception)]
mod text_input {
    use super::*;

    #[test]
    fn enable_on_enter_sends_enable_and_commit() {
        saman::entry(|b| {
            let rec = Recorder::start(b);
            let mut shell = rec.open(b);
            let surface = shell.surface_new().unwrap();
            shell.flush().unwrap();
            // asked for before the window has text-input focus: nothing goes out yet
            shell.text_input_enable(surface, true).unwrap();
            shell
                .text_input_cursor(surface, 10, 20, 3, 4)
                .expect("cursor");
            assert!(!rec.log(b).contains("text_input.enable"));
            rec.ok(b, &format!(r#"{{"cmd":"focus","surface":{surface}}}"#));
            let log = rec.wait_log(b, "text_input.commit", 1);
            let pos = |needle: &str| {
                log.find(needle)
                    .unwrap_or_else(|| panic!("{needle} in {log}"))
            };
            assert!(pos("text_input.enable") < pos("text_input.set_cursor_rectangle"));
            assert!(pos("text_input.set_cursor_rectangle") < pos("text_input.commit"));
            assert!(log.contains(r#""rect":[10,20,3,4]"#), "{log}");
        })
        .unwrap();
    }

    #[test]
    fn preedit_then_commit_in_done_order() {
        saman::entry(|b| {
            let (rec, mut shell, _) = focused(b);
            rec.ok(b, r#"{"cmd":"text_input","preedit":"ab","cursor":[0,1]}"#);
            assert_eq!(records(&mut shell, 1), [Rec::Preedit("ab".into(), 0, 1)]);
            // one `done` with a commit and a new preedit: the old preedit goes, then the commit, then the new preedit
            rec.ok(
                b,
                r#"{"cmd":"text_input","preedit":"cd","cursor":[2,2],"commit":"y"}"#,
            );
            assert_eq!(
                records(&mut shell, 3),
                [
                    Rec::Preedit(String::new(), 0, 0),
                    Rec::Commit("y".into()),
                    Rec::Preedit("cd".into(), 2, 2),
                ]
            );
            // a commit alone ends the preedit
            rec.ok(b, r#"{"cmd":"text_input","commit":"é"}"#);
            assert_eq!(
                records(&mut shell, 2),
                [Rec::Preedit(String::new(), 0, 0), Rec::Commit("é".into())]
            );
        })
        .unwrap();
    }

    #[test]
    fn cursor_rectangle_deduplicated() {
        saman::entry(|b2| {
            let (rec, mut shell, surface) = focused(b2);
            shell.text_input_cursor(surface, 10, 20, 3, 4).unwrap();
            shell.text_input_cursor(surface, 10, 20, 3, 4).unwrap();
            // a different rectangle still goes out, and nothing came between the first and it
            shell.text_input_cursor(surface, 5, 6, 7, 8).unwrap();
            let log = rec.wait_log(b2, "text_input.set_cursor_rectangle", 2);
            assert_eq!(
                log.matches("text_input.set_cursor_rectangle").count(),
                2,
                "{log}"
            );
            let a = log.find(r#""rect":[10,20,3,4]"#).expect("first");
            let b = log.find(r#""rect":[5,6,7,8]"#).expect("second");
            assert!(a < b);
        })
        .unwrap();
    }

    /// A line around point with NULs in it (a `.elc` file: `;ELC\x1f\0\0\0`) panicked in the protocol's string
    /// marshalling and killed the daemon: what is sent is the text between the NULs around the cursor.
    #[test]
    fn surrounding_text_never_holds_a_nul() {
        saman::entry(|b| {
            let (rec, mut shell, surface) = focused(b);
            shell
                .text_input_surrounding(
                    surface,
                    &Surrounding::from_bytes(";ELC\x1f\0\0\0abc\0def", 9, 9),
                    Cause::Other,
                )
                .unwrap();
            let log = rec.wait_log(b, "text_input.set_surrounding_text", 1);
            assert!(log.contains(r#""text":"abc""#), "{log}");
            assert_eq!(
                truncate_surrounding(";ELC\x1f\0\0\0abc\0def", 9, 2),
                ("abc".to_owned(), 1, 0)
            );
            assert_eq!(truncate_surrounding("\0", 0, 0), (String::new(), 0, 0));
        })
        .unwrap();
    }

    #[test]
    fn surrounding_text_truncated_on_a_char_boundary() {
        saman::entry(|b| {
            let (rec, mut shell, surface) = focused(b);
            let text = "é".repeat(2500);
            assert_eq!(text.len(), 5000);
            shell
                .text_input_surrounding(
                    surface,
                    &Surrounding::from_bytes(&text, 2500, 2500),
                    Cause::Other,
                )
                .unwrap();
            let log = rec.wait_log(b, "text_input.set_surrounding_text", 1);
            let from = log.find(r#""text":""#).expect("text") + 8;
            let sent = &log[from..from + log[from..].find('"').unwrap()];
            assert!(sent.len() <= SURROUNDING_MAX, "{} bytes", sent.len());
            assert!(sent.len() >= SURROUNDING_MAX - 1);
            assert!(sent.chars().all(|c| c == 'é'));
            // the pure function: cut around the cursor, offsets moved into the cut text
            let (cut, cursor, anchor) = truncate_surrounding(&text, 2500, 2400);
            assert_eq!((cursor as usize, anchor as usize), (2000, 1900));
            assert_eq!(cut.len(), SURROUNDING_MAX);
            let (cut, cursor, _) = truncate_surrounding(&text, 5000, 5000);
            assert_eq!((cut.len(), cursor as usize), (SURROUNDING_MAX, 4000));
        })
        .unwrap();
    }

    /// A key that the input method did not take reaches the host once, as a key: no text record doubles it.
    #[test]
    fn a_key_the_input_method_did_not_take_comes_once() {
        saman::entry(|b| {
            let (rec, mut shell, _) = focused(b);
            rec.ok(
                b,
                r#"{"cmd":"keymap","rmlvo":{"rules":"evdev","model":"pc105","layout":"us","variant":"","options":""}}"#,
            );
            rec.ok(b, r#"{"cmd":"key","text":"a"}"#);
            // a commit of the input method, sent after the key: it ends the wait for more records
            rec.ok(b, r#"{"cmd":"text_input","commit":"end"}"#);
            let (mut typed, mut composed) = (Vec::new(), Vec::new());
            let deadline = Instant::now() + Duration::from_secs(3);
            while (typed.len() < 2 || composed.is_empty()) && Instant::now() < deadline {
                readable_within(shell.wake_fd(), 100);
                while let Some(ev) = shell.next_event().unwrap() {
                    match ev.event {
                        ShellEvent::Key(k) => typed.push((k.pressed, k.utf8[0])),
                        ShellEvent::CommitText(t) => {
                            composed.push(shell.take_text(t.id).unwrap());
                        }
                        _ => {}
                    }
                }
            }
            assert_eq!(typed, [(1, b'a'), (0, b'a')]);
            assert_eq!(composed, [b"end".to_vec()]);
        })
        .unwrap();
    }

    /// The text field goes off and on: the input method is at the third commit, the first of the new field.
    fn next_field(b: &saman::Blocking, rec: &Recorder, shell: &mut WaylandShell, surface: u64) {
        shell.text_input_enable(surface, false).unwrap();
        shell.text_input_enable(surface, true).unwrap();
        rec.wait_log(b, "text_input.commit", 3);
    }

    /// A record carries the number of its field: the number that the field's `enable` returned.
    #[test]
    fn a_record_carries_the_number_of_its_fields_enable() {
        saman::entry(|b| {
            let (rec, mut shell, surface) = focused(b);
            assert_eq!(shell.text_input_enable(surface, true).unwrap(), 1);
            assert_eq!(shell.text_input_enable(surface, false).unwrap(), 1);
            assert_eq!(shell.text_input_enable(surface, true).unwrap(), 2);
            rec.wait_log(b, "text_input.commit", 3);
            rec.ok(b, r#"{"cmd":"text_input","commit":"x"}"#);
            let deadline = Instant::now() + Duration::from_secs(3);
            let mut numbers = Vec::new();
            while numbers.is_empty() && Instant::now() < deadline {
                readable_within(shell.wake_fd(), 100);
                while let Some(ev) = shell.next_event().unwrap() {
                    if let ShellEvent::CommitText(t) = ev.event {
                        numbers.push(t.enable);
                    }
                }
            }
            assert_eq!(numbers, [2]);
        })
        .unwrap();
    }

    /// The input method's answer crosses a new surrounding text on its way: it is applied, once.
    #[test]
    fn a_commit_that_crosses_a_new_text_arrives_once() {
        saman::entry(|b| {
            let (rec, mut shell, surface) = focused(b);
            let around = Surrounding::from_bytes("abc", 3, 3);
            shell
                .text_input_surrounding(surface, &around, Cause::Other)
                .unwrap();
            rec.wait_log(b, "text_input.commit", 2);
            rec.ok(b, r#"{"cmd":"text_input","commit":"x","behind":1}"#);
            rec.ok(b, r#"{"cmd":"text_input","commit":"y"}"#);
            assert_eq!(
                records(&mut shell, 2),
                [Rec::Commit("x".into()), Rec::Commit("y".into())]
            );
        })
        .unwrap();
    }

    /// An answer from before the field changed, or from before the keyboard left, reaches no field.
    #[test]
    fn a_commit_from_before_the_field_changed_arrives_nowhere() {
        saman::entry(|b| {
            let (rec, mut shell, surface) = focused(b);
            next_field(b, &rec, &mut shell, surface);
            rec.ok(b, r#"{"cmd":"text_input","commit":"old","behind":1}"#);
            rec.ok(b, r#"{"cmd":"text_input","commit":"older","behind":2}"#);
            rec.ok(b, r#"{"cmd":"focus","surface":null}"#);
            rec.ok(b, &format!(r#"{{"cmd":"focus","surface":{surface}}}"#));
            rec.wait_log(b, "text_input.commit", 4);
            rec.ok(b, r#"{"cmd":"text_input","commit":"left","behind":1}"#);
            rec.ok(b, r#"{"cmd":"text_input","commit":"new"}"#);
            assert_eq!(records(&mut shell, 1), [Rec::Commit("new".into())]);
        })
        .unwrap();
    }

    /// Nothing of a `done` that is dropped comes with the next one.
    #[test]
    fn a_dropped_done_leaves_no_part_behind() {
        saman::entry(|b| {
            let (rec, mut shell, surface) = focused(b);
            next_field(b, &rec, &mut shell, surface);
            rec.ok(
                b,
                r#"{"cmd":"text_input","commit":"old","delete":[2,0],"behind":1}"#,
            );
            rec.ok(b, r#"{"cmd":"text_input","preedit":"ab","cursor":[2,2]}"#);
            assert_eq!(records(&mut shell, 1), [Rec::Preedit("ab".into(), 2, 2)]);
        })
        .unwrap();
    }

    #[test]
    fn the_change_cause_says_who_changed_the_text() {
        saman::entry(|b| {
            let (rec, mut shell, surface) = focused(b);
            for (text, cause) in [("a", Cause::InputMethod), ("ab", Cause::Other)] {
                let around = Surrounding::from_bytes(text, text.len(), text.len());
                shell
                    .text_input_surrounding(surface, &around, cause)
                    .unwrap();
            }
            let log = rec.wait_log(b, "text_input.set_text_change_cause", 2);
            let at = |needle: &str| log.find(needle);
            let (input_method, other) = (at("InputMethod"), at("Other"));
            assert!(input_method.is_some() && input_method < other, "{log}");
        })
        .unwrap();
    }

    #[test]
    fn serials_compare_across_the_wrap() {
        assert!(serial_since(5, 3, 8));
        assert!(!serial_since(2, 3, 8));
        assert!(!serial_since(9, 3, 8));
        assert!(serial_since(u32::MAX, u32::MAX - 1, 2));
        assert!(serial_since(1, u32::MAX - 1, 2));
        assert!(!serial_since(u32::MAX - 2, u32::MAX - 1, 2));
    }

    #[test]
    fn leave_clears_preedit() {
        saman::entry(|b| {
            let (rec, mut shell, surface) = focused(b);
            rec.ok(b, r#"{"cmd":"text_input","preedit":"ab","cursor":[2,2]}"#);
            assert_eq!(records(&mut shell, 1), [Rec::Preedit("ab".into(), 2, 2)]);
            rec.ok(b, r#"{"cmd":"focus","surface":null}"#);
            assert_eq!(records(&mut shell, 1), [Rec::Preedit(String::new(), 0, 0)]);
            // the enabled state survives: focus again and the compositor hears `enable` a second time
            rec.ok(b, &format!(r#"{{"cmd":"focus","surface":{surface}}}"#));
            rec.wait_log(b, "text_input.enable", 2);
            rec.wait_log(b, "text_input.commit", 2);
        })
        .unwrap();
    }

    #[test]
    fn delete_surrounding_reported() {
        saman::entry(|b| {
            let (rec, mut shell, _) = focused(b);
            rec.ok(b, r#"{"cmd":"text_input","delete":[2,1]}"#);
            assert_eq!(records(&mut shell, 1), [Rec::Delete(2, 1)]);
        })
        .unwrap();
    }

    #[test]
    fn text_ids_are_single_use() {
        saman::entry(|b| {
            let (rec, mut shell, _) = focused(b);
            rec.ok(b, r#"{"cmd":"text_input","commit":"x"}"#);
            let mut id = 0;
            let deadline = Instant::now() + Duration::from_secs(3);
            while id == 0 && Instant::now() < deadline {
                readable_within(shell.wake_fd(), 100);
                while let Some(ev) = shell.next_event().unwrap() {
                    if let ShellEvent::CommitText(t) = ev.event {
                        id = t.id;
                    }
                }
            }
            assert_ne!(id, 0);
            assert_eq!(shell.take_text(id).unwrap(), b"x");
            assert_eq!(shell.take_text(id), Err(ShellError::State));
        })
        .unwrap();
    }
}
