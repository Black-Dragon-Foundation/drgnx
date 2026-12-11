//! T1 tests of popup windows and the requests every window shares against nh-recorder: input region, mapping, anchor
//! placement and dismissal, and the child kind Wayland refuses.  `NH_RECORDER` names the recorder binary; each test starts its own with a
//! temporary `XDG_RUNTIME_DIR`.  The recorder's `tree` reply has sorted keys, so each surface's object opens with
//! `{"above":`.

#![cfg(target_os = "linux")]

use glitnir::geom::Rect;
use kvardi::Px;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fd::BorrowedFd;
use skel::api::*;
use skel::event::*;
use skel::wayland::WaylandShell;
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
    fn start(b: &saman::Blocking) -> Recorder {
        Recorder::start_profile(b, "sway")
    }

    fn start_profile(_b: &saman::Blocking, name: &str) -> Recorder {
        // `NH_RECORDER`, else the workspace's own debug build (target/debug/nh-recorder)
        let bin = std::env::var_os("NH_RECORDER")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../target/debug/nh-recorder")
            });
        let scratch = tempfile::Builder::new()
            .prefix("nhshell-child-")
            .tempdir()
            .unwrap();
        let dir = scratch.path().to_path_buf();
        let profile = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../ritari/profiles")
            .join(format!("{name}.json"));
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

    fn control(&self, b: &saman::Blocking, req: &str) -> String {
        let mut s = eitri::socket::connect_unix(b, self.dir.join("control")).unwrap();
        writeln!(s, "{req}").unwrap();
        let mut line = String::new();
        BufReader::new(s).read_line(&mut line).unwrap();
        line
    }

    /// The `tree` reply split into one text per surface.
    fn tree(&self, b: &saman::Blocking) -> Vec<String> {
        let r = self.control(b, r#"{"cmd":"tree"}"#);
        r.split("{\"above\":")
            .skip(1)
            .map(|c| format!("{{\"above\":{c}"))
            .collect()
    }

    /// Window `id`'s tree entry once `pred` holds for it, within 3 s.  The recorder names a surface by its protocol id,
    /// with a generation above bit 32 once the client used that protocol id before, while the shell's window ids keep
    /// their own rule; so the entry is the one of the window's protocol id now, which no other live surface has.
    fn wait_window(
        &self,
        b: &saman::Blocking,
        shell: &WaylandShell,
        id: u64,
        pred: impl Fn(&str) -> bool,
    ) -> String {
        let pid = u64::from(shell.surface_protocol_id(id).expect("a window"));
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let node = self.tree(b).into_iter().find(|n| {
                n.split_once("\"id\":")
                    .and_then(|(_, r)| {
                        let end = r.find(|c: char| !c.is_ascii_digit()).unwrap_or(r.len());
                        r[..end].parse::<u64>().ok()
                    })
                    .is_some_and(|n| n & 0xffff_ffff == pid)
            });
            if let Some(n) = &node
                && pred(n)
            {
                return n.clone();
            }
            assert!(
                Instant::now() < deadline,
                "window {id} (protocol id {pid}) never matched; last: {node:?}"
            );
            stund::sleep_blocking(Duration::from_millis(10));
        }
    }

    fn wait_surfaces(&self, b: &saman::Blocking, n: usize) {
        let deadline = Instant::now() + Duration::from_secs(3);
        while self.tree(b).len() != n {
            assert!(Instant::now() < deadline, "never {n} surfaces");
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

/// The next record satisfying `pred` within 3 s; other records are dropped.
fn wait_for(shell: &mut WaylandShell, pred: impl Fn(&Record) -> bool) -> Record {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        while let Some(ev) = shell.next_event().unwrap() {
            if pred(&ev) {
                return ev;
            }
        }
        assert!(Instant::now() < deadline, "no matching record");
        readable_within(shell.wake_fd(), 50);
    }
}

/// A window of 200x100 logical pixels that is mapped: its first configure is acked, with the buffer that carries it.
fn window(shell: &mut WaylandShell) -> u64 {
    let id = shell
        .window_new(&WindowDesc {
            w: 200,
            h: 100,
            title: "t".into(),
            app_id: "nidhogg.test".into(),
            flags: 0,
        })
        .unwrap();
    let ev = wait_for(shell, |e| e.kind() == Kind::Configure);
    let ShellEvent::Configure(c) = ev.event else {
        unreachable!()
    };
    shell
        .ack_configure(id, c.serial, NHSHELL_ACK_CONTENT)
        .unwrap();
    draw(shell, id, 200, 100);
    id
}

fn child_desc(kind: u32, parent: u64, x: i32, y: i32, w: i32, h: i32) -> ChildDesc {
    ChildDesc {
        kind,
        parent,
        x,
        y,
        w,
        h,
        anchor: Anchor::default(),
        flags: 0,
    }
}

fn popup(shell: &mut WaylandShell, parent: u64, anchor: Anchor) -> u64 {
    let mut d = child_desc(NHSHELL_KIND_POPUP, parent, 0, 0, 60, 30);
    d.anchor = anchor;
    shell.child_new(&d).unwrap()
}

fn draw(shell: &mut WaylandShell, id: u64, w: i32, h: i32) {
    let b = shell.present_begin(id, w, h).unwrap();
    // SAFETY: the buffer is `stride * h` writable bytes.
    unsafe { std::ptr::write_bytes(b.pixels, 0x80, (b.stride * b.h) as usize) };
    shell
        .present_commit(id, &[Rect::new(Px(0), Px(0), Px(w), Px(h))])
        .unwrap();
    shell.flush().unwrap();
}

/// The recorder has handled every request the shell sent so far, and the shell every event the recorder sent before
/// answering: their records are queued, and a state the recorder reports now is the one those requests left.
fn sync(b: &saman::Blocking, shell: &WaylandShell) {
    shell
        .reader_roundtrip(b, Duration::from_secs(10))
        .expect("the reader's roundtrip");
}

/// The recorder's next commit number.
fn next_seq(b: &saman::Blocking, rec: &Recorder) -> u64 {
    let log = rec.control(b, r#"{"cmd":"log","since":1}"#);
    let at = log.find("\"next\":").expect("next") + "\"next\":".len();
    log[at..]
        .chars()
        .take_while(char::is_ascii_digit)
        .collect::<String>()
        .parse()
        .unwrap()
}

/// The commits the recorder logged from `seq` on, one text each (sorted keys: `ack_serial` opens each).
fn commits_since(b: &saman::Blocking, rec: &Recorder, seq: u64) -> Vec<String> {
    rec.control(b, &format!(r#"{{"cmd":"log","since":{seq}}}"#))
        .split("{\"ack_serial\":")
        .skip(1)
        .map(str::to_owned)
        .collect()
}

/// The commits of surface `id` from `seq` on.
fn commits_of(b: &saman::Blocking, rec: &Recorder, seq: u64, id: u64) -> Vec<String> {
    let key = format!("\"surface\":{id},");
    commits_since(b, rec, seq)
        .into_iter()
        .filter(|c| c.contains(&key))
        .collect()
}

mod windows {
    use super::*;
    use kvardi::Px;

    /// No host makes child windows, so Wayland has none: the kind, stacking and the stacked list say so, and no
    /// surface is made.
    #[test]
    fn a_child_window_is_refused() {
        saman::entry(|b| {
            let rec = Recorder::start(b);
            let mut shell = rec.open(b);
            let parent = window(&mut shell);
            rec.wait_surfaces(b, 1);
            let made = shell.child_new(&child_desc(NHSHELL_KIND_CHILD, parent, 0, 0, 100, 60));
            assert_eq!(made, Err(ShellError::Unsupported));
            assert_eq!(shell.stack(parent, 0, false), Err(ShellError::Unsupported));
            assert_eq!(shell.window_stacking(parent).unwrap(), Vec::<u64>::new());
            sync(b, &shell);
            assert_eq!(rec.tree(b).len(), 1, "a surface was made");
        })
        .unwrap();
    }

    #[test]
    fn input_region_excludes_shadow() {
        saman::entry(|b| {
            let rec = Recorder::start(b);
            let mut shell = rec.open(b);
            let w = window(&mut shell);
            shell
                .set_input_region(w, &[Rect::new(Px(10), Px(10), Px(80), Px(40))])
                .unwrap();
            // recorded: the window's next commit carries it
            shell.present_bare(w).unwrap();
            rec.wait_window(b, &shell, w, |n| {
                n.contains("\"input_region\":[[10,10,80,40]]")
            });
            // none at all: the whole surface again
            shell.set_input_region(w, &[]).unwrap();
            shell.present_bare(w).unwrap();
            rec.wait_window(b, &shell, w, |n| n.contains("\"input_region\":null"));
        })
        .unwrap();
    }

    #[test]
    fn an_unmapped_window_has_no_buffer() {
        saman::entry(|b| {
            let rec = Recorder::start(b);
            let mut shell = rec.open(b);
            let w = window(&mut shell);
            rec.wait_window(b, &shell, w, |n| n.contains("\"mapped\":true"));
            shell.set_mapped(w, false).unwrap();
            shell.present_bare(w).unwrap();
            let n = rec.wait_window(b, &shell, w, |n| n.contains("\"mapped\":false"));
            assert!(n.contains("\"buffer\":null"), "{n}");
        })
        .unwrap();
    }

    #[test]
    fn popup_is_placed_by_its_anchor() {
        saman::entry(|b| {
            let rec = Recorder::start(b);
            let mut shell = rec.open(b);
            let parent = window(&mut shell);
            let anchor = Anchor {
                x: 100,
                y: 50,
                w: 10,
                h: 10,
                gravity: 8,
                adjust: 0,
            };
            let p = popup(&mut shell, parent, anchor);
            // the first configure is acked with the popup's first buffer
            wait_for(&mut shell, |e| {
                e.kind() == Kind::FrameReady && e.window == p
            });
            draw(&mut shell, p, 60, 30);
            // below and right of the rectangle: its bottom-right corner is the popup's top-left
            let n = rec.wait_window(b, &shell, p, |n| n.contains("\"position\":[110,60]"));
            assert!(n.contains("\"role\":\"popup\""), "{n}");
            shell.set_position(p, 20, 25).unwrap();
            wait_for(&mut shell, |e| {
                e.kind() == Kind::FrameReady && e.window == p
            });
            shell.present_bare(p).unwrap();
            rec.wait_window(b, &shell, p, |n| n.contains("\"position\":[30,35]"));
        })
        .unwrap();
    }

    /// The tip bug: a reposition takes effect when the client acks and commits.  The ack makes the popup ready
    /// (`OWED`), and a bare commit carries it.
    #[test]
    fn popup_move_applies_with_the_acks_commit() {
        saman::entry(|b| {
            let rec = Recorder::start(b);
            let mut shell = rec.open(b);
            let parent = window(&mut shell);
            let anchor = Anchor {
                x: 100,
                y: 50,
                w: 10,
                h: 10,
                gravity: 8,
                adjust: 0,
            };
            let p = popup(&mut shell, parent, anchor);
            wait_for(&mut shell, |e| {
                e.kind() == Kind::FrameReady && e.window == p
            });
            draw(&mut shell, p, 60, 30);
            rec.wait_window(b, &shell, p, |n| n.contains("\"position\":[110,60]"));
            shell.set_position(p, 20, 25).unwrap();
            wait_for(&mut shell, |e| {
                e.kind() == Kind::FrameReady && e.window == p
            });
            assert_eq!(shell.window_ready(p).unwrap(), NHSHELL_READY_OWED);
            // acked, not committed: the position stays
            sync(b, &shell);
            rec.wait_window(b, &shell, p, |n| n.contains("\"position\":[110,60]"));
            shell.present_bare(p).unwrap();
            rec.wait_window(b, &shell, p, |n| n.contains("\"position\":[30,35]"));
        })
        .unwrap();
    }

    /// A popup takes no buffer before its first configure.
    #[test]
    fn popup_takes_no_buffer_before_its_first_configure() {
        saman::entry(|b| {
            let rec = Recorder::start(b);
            let mut shell = rec.open(b);
            let parent = window(&mut shell);
            let p = popup(&mut shell, parent, Anchor::default());
            shell.window_dirty(p).unwrap();
            assert_eq!(shell.window_ready(p).unwrap(), 0);
            assert!(shell.present_begin(p, 60, 30).is_err());
            // the configure is dispatched: its content ack makes the popup ready
            wait_for(&mut shell, |e| {
                e.kind() == Kind::FrameReady && e.window == p
            });
            assert_ne!(shell.window_ready(p).unwrap() & NHSHELL_READY_CONTENT, 0);
            assert!(shell.present_begin(p, 60, 30).is_ok());
        })
        .unwrap();
    }

    /// Below `xdg_popup` v3 a move recreates the popup: the answer is "redraw all", the old `xdg_surface` is acked
    /// no more, and the next buffer maps the new popup.
    #[test]
    fn popup_recreate_asks_for_a_redraw() {
        saman::entry(|b| {
            let rec = Recorder::start_profile(b, "xdg-v2");
            let mut shell = rec.open(b);
            let parent = window(&mut shell);
            let anchor = Anchor {
                x: 100,
                y: 50,
                w: 10,
                h: 10,
                gravity: 8,
                adjust: 0,
            };
            let p = popup(&mut shell, parent, anchor);
            wait_for(&mut shell, |e| {
                e.kind() == Kind::FrameReady && e.window == p
            });
            draw(&mut shell, p, 60, 30);
            rec.wait_window(b, &shell, p, |n| n.contains("\"position\":[110,60]"));
            assert!(shell.set_position(p, 20, 25).unwrap(), "redraw all");
            // the new popup is configured again, and that first configure wants a buffer
            wait_for(&mut shell, |e| {
                e.kind() == Kind::FrameReady && e.window == p
            });
            assert_ne!(shell.window_ready(p).unwrap() & NHSHELL_READY_CONTENT, 0);
            draw(&mut shell, p, 60, 30);
            let n = rec.wait_window(b, &shell, p, |n| n.contains("\"position\":[30,35]"));
            assert!(!n.contains("\"buffer\":null"), "{n}");
            // the connection is still up: the recorder raised no protocol error
            assert!(shell.next_event().is_ok());
        })
        .unwrap();
    }

    #[test]
    fn popup_done_event_posted() {
        saman::entry(|b| {
            let rec = Recorder::start(b);
            let mut shell = rec.open(b);
            let parent = window(&mut shell);
            let p = popup(&mut shell, parent, Anchor::default());
            rec.wait_window(b, &shell, p, |_| true);
            let r = rec.control(b, &format!(r#"{{"cmd":"popup_done","surface":{p}}}"#));
            assert!(r.contains("\"ok\":true"), "{r}");
            let ev = wait_for(&mut shell, |e| e.kind() == Kind::PopupDone);
            assert_eq!(ev.window, p);
        })
        .unwrap();
    }

    /// The host names a popup that went with its parent until it destroys the popup in turn: it is told, and no new
    /// window takes the id.  The client library hands out the lowest free ids, and the two kinds of window take
    /// different numbers of them, so their mix comes to it.
    #[test]
    fn a_popup_gone_with_its_parent_keeps_its_id_from_new_windows() {
        saman::entry(|b| {
            let rec = Recorder::start(b);
            let mut shell = rec.open(b);
            let parent = window(&mut shell);
            let other = window(&mut shell);
            let p = popup(&mut shell, other, Anchor::default());
            rec.wait_window(b, &shell, p, |_| true);
            shell.window_destroy(other).unwrap();
            let ev = wait_for(&mut shell, |e| e.kind() == Kind::PopupDone);
            assert_eq!(ev.window, p);
            rec.wait_surfaces(b, 1);
            // the ids the recorder let go of (`delete_id`) are read, so the client library hands them out again
            shell.roundtrip().unwrap();
            let top = WindowDesc {
                w: 200,
                h: 100,
                title: "t".into(),
                app_id: "nidhogg.test".into(),
                flags: 0,
            };
            let mut made = Vec::new();
            for i in 0..24 {
                made.push(match i % 3 {
                    2 => popup(&mut shell, parent, Anchor::default()),
                    _ => shell.window_new(&top).unwrap(),
                });
            }
            assert!(!made.contains(&p), "{p} in {made:?}");
            assert!(shell.window_destroy(p).is_err());
        })
        .unwrap();
    }
}

mod alpha {
    use super::*;

    /// The multiplier is recorded: nothing goes out until the window presents, and a bare commit carries it.
    #[test]
    fn recorded_multiplier_applies_bare() {
        saman::entry(|b| {
            let rec = Recorder::start(b);
            let mut shell = rec.open(b);
            let root = window(&mut shell);
            rec.wait_window(b, &shell, root, |n| n.contains("\"mapped\":true"));
            let seq = next_seq(b, &rec);
            shell.set_alpha(root, u32::MAX / 2).unwrap();
            sync(b, &shell);
            assert!(commits_since(b, &rec, seq).is_empty(), "recorded, not sent");
            shell.present_bare(root).unwrap();
            sync(b, &shell);
            let first = commits_of(b, &rec, seq, root)
                .into_iter()
                .next()
                .expect("a commit");
            assert!(first.contains("\"buffer\":null"), "{first}");
            assert!(first.contains("\"frame_cb\":false"), "{first}");
            let at = first.find("\"alpha\":").expect("an alpha") + "\"alpha\":".len();
            let alpha: f64 = first[at..]
                .split([',', '}'])
                .next()
                .unwrap()
                .parse()
                .unwrap();
            assert!((alpha - 0.5).abs() < 0.01, "alpha {alpha}");
        })
        .unwrap();
    }
}
