//! The T1 tests' harness: each test starts its own nh-recorder (`NH_RECORDER`, a built `nidhogg/test/recorder`) with a
//! temporary `XDG_RUNTIME_DIR` and connects by absolute socket path, never to the environment's display.
#![allow(dead_code)]

use kvardi::Px;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fd::BorrowedFd;
use rustix::process::{Pid, Signal, kill_process};
use skel::api::ShellBackend;
use skel::event::{ConfigureEv, Kind, OutputEv, PointerEv, Record, ShellEvent};
use skel::wayland::WaylandShell;
use std::ffi::CString;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::Duration;
use stund::Instant;

pub struct Recorder {
    child: raun::proc::TestChild,
    pub dir: PathBuf,
    /// The scratch folder: removed when the recorder goes (after its drop has killed the child).
    _scratch: tempfile::TempDir,
}

impl Recorder {
    /// A recorder imitating `profile` (`nidhogg/test/recorder/profiles/PROFILE.json`) on the real-time clock.
    pub fn start(b: &saman::Blocking, profile: &str) -> Recorder {
        Recorder::start_clock(b, profile, "auto")
    }

    /// The same on `clock`: `auto`, or `manual` (frames only on the `present` command).
    pub fn start_clock(b: &saman::Blocking, profile: &str, clock: &str) -> Recorder {
        Recorder::start_refresh(b, profile, clock, 60_000)
    }

    /// The same with an output that refreshes at `refresh_mhz` (what presentation feedback reports).
    pub fn start_refresh(
        _b: &saman::Blocking,
        profile: &str,
        clock: &str,
        refresh_mhz: u32,
    ) -> Recorder {
        // `NH_RECORDER`, else the workspace's own debug build (target/debug/nh-recorder)
        let bin = stig::var_os("NH_RECORDER")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../target/debug/nh-recorder")
            });
        let scratch = tempfile::Builder::new()
            .prefix("nhshell-t1-")
            .tempdir()
            .unwrap();
        let dir = scratch.path().to_path_buf();
        let profile = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../ritari/profiles")
            .join(format!("{profile}.json"));
        let control = dir.join("control");
        let refresh = refresh_mhz.to_string();
        let mut child = raun::proc::TestChild::start(
            Path::new(&bin),
            &[
                "--socket".as_ref(),
                "wl".as_ref(),
                "--clock".as_ref(),
                clock.as_ref(),
                "--control".as_ref(),
                control.as_ref(),
                "--profile".as_ref(),
                profile.as_ref(),
                "--refresh-mhz".as_ref(),
                refresh.as_ref(),
            ],
            &[(stig::SYSTEM_RUNTIME_VAR, dir.as_os_str())],
        )
        .expect("spawn nh-recorder");
        assert_eq!(
            child.read_line().unwrap(),
            "READY
"
        );
        Recorder {
            child,
            dir,
            _scratch: scratch,
        }
    }

    pub fn display(&self) -> CString {
        CString::new(self.dir.join("wl").as_os_str().as_bytes()).unwrap()
    }

    /// The shell on this recorder, with the compositor's decorations (`force_csd` off, whatever the environment says).
    pub fn open(&self, b: &saman::Blocking) -> WaylandShell {
        self.open_forcing_csd(b, false)
    }

    /// The same with client-side decorations forced or not (what `NIDHOGG_SHELL_FORCE_CSD` says to `WaylandShell::open`).
    pub fn open_forcing_csd(&self, b: &saman::Blocking, force_csd: bool) -> WaylandShell {
        WaylandShell::open_with(b, Some(&self.display()), force_csd)
            .expect("open the shell on the recorder")
    }

    /// One control command; the reply line.
    pub fn control(&self, b: &saman::Blocking, req: &str) -> String {
        let mut s = eitri::socket::connect_unix(b, self.dir.join("control")).unwrap();
        writeln!(s, "{req}").unwrap();
        let mut line = String::new();
        BufReader::new(s).read_line(&mut line).unwrap();
        line
    }

    /// Retry a control command until it succeeds (a request the shell just flushed may not be processed yet).
    pub fn control_ok(&self, b: &saman::Blocking, req: &str) -> String {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let reply = self.control(b, req);
            if reply.contains("\"ok\":true") || Instant::now() > deadline {
                return reply;
            }
            stund::sleep_blocking(Duration::from_millis(5));
        }
    }

    /// One frame of a manual clock: it moves on by `advance_ns`, and what waits for a frame is answered.
    pub fn present(&self, b: &saman::Blocking, advance_ns: u64) {
        let r = self.control(
            b,
            &format!(r#"{{"cmd":"present","advance_ns":{advance_ns}}}"#),
        );
        assert!(r.contains("\"ok\":true"), "{r}");
    }

    /// The output as the compositor shows it now: (width, its BGRA pixels, 4 bytes each, rows packed).
    pub fn snapshot(&self, b: &saman::Blocking) -> (usize, Vec<u8>) {
        let path = self.dir.join("snap.bgra");
        let r = self.control(
            b,
            &format!(
                r#"{{"cmd":"snapshot","path":"{}","format":"bgra"}}"#,
                path.display()
            ),
        );
        let w = number(&r, "w").unwrap_or_else(|| panic!("snapshot: {r}")) as usize;
        (w, eitri::fs::read(b, &path).unwrap())
    }

    /// The pixel at (`x`, `y`) of a snapshot, as premultiplied ARGB.
    pub fn snapshot_pixel(snap: &(usize, Vec<u8>), x: usize, y: usize) -> u32 {
        let at = (y * snap.0 + x) * 4;
        u32::from_le_bytes(snap.1[at..at + 4].try_into().unwrap())
    }

    /// The recorder's surface `id`'s entry in the `tree` reply once `pred` holds for it, within 3 s.  `id` is the
    /// recorder's own name, a protocol id of a connection that reused none; a shell window goes through `wait_window`.
    pub fn wait_node(&self, b: &saman::Blocking, id: u64, pred: impl Fn(&str) -> bool) -> String {
        self.wait_entry(b, &format!("surface {id}"), |n| n == id, pred)
    }

    /// Window `id`'s entry in the `tree` reply once `pred` holds for it, within 3 s.  The recorder names a surface by
    /// its protocol id, with a generation above bit 32 when the client used that protocol id for a surface before;
    /// the shell's window ids keep their own rule.  So the entry is the one of the window's protocol id now, which no
    /// other live surface has.
    pub fn wait_window(
        &self,
        b: &saman::Blocking,
        shell: &WaylandShell,
        id: u64,
        pred: impl Fn(&str) -> bool,
    ) -> String {
        let pid = u64::from(shell.surface_protocol_id(id).expect("a window"));
        self.wait_entry(
            b,
            &format!("window {id} (protocol id {pid})"),
            |n| n & 0xffff_ffff == pid,
            pred,
        )
    }

    /// The `tree` entry whose id satisfies `which` once `pred` holds for it, within 3 s.  The reply's keys are sorted,
    /// so each surface's object opens with `{"above":`, and its first `"id":` is the surface's.
    fn wait_entry(
        &self,
        b: &saman::Blocking,
        what: &str,
        which: impl Fn(u64) -> bool,
        pred: impl Fn(&str) -> bool,
    ) -> String {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let r = self.control(b, r#"{"cmd":"tree"}"#);
            let node = r
                .split("{\"above\":")
                .skip(1)
                .find(|n| number(n, "id").is_some_and(&which))
                .map(|n| format!("{{\"above\":{n}"));
            if let Some(n) = &node
                && pred(n)
            {
                return n.clone();
            }
            assert!(
                Instant::now() < deadline,
                "{what} never matched; last: {node:?}"
            );
            stund::sleep_blocking(Duration::from_millis(10));
        }
    }

    /// The shell's reader has handled every event the recorder sent so far, the protocol ids it let go of
    /// (`wl_display.delete_id`) included, and nothing was made for it: the recorder's `xdg_wm_base.ping`, which the
    /// reader answers.  What the shell queued is flushed first, so the recorder handles it before it pings.  A
    /// roundtrip would make a callback, which takes an id and lets it go again.
    pub fn ping(&self, b: &saman::Blocking, shell: &WaylandShell) {
        shell.flush().unwrap();
        let r = self.control(b, r#"{"cmd":"ping"}"#);
        assert!(r.contains("\"pong_ms\""), "no pong: {r}");
    }

    /// The number of surfaces of `role` (`toplevel`, `popup`, `subsurface`) in the `tree` reply.
    pub fn surfaces(&self, b: &saman::Blocking, role: &str) -> usize {
        self.control(b, r#"{"cmd":"tree"}"#)
            .matches(&format!("\"role\":\"{role}\""))
            .count()
    }

    pub fn signal(&self, sig: Signal) {
        let pid = Pid::from_raw(self.child.pid()).unwrap();
        kill_process(pid, sig).unwrap();
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.child.kill();
    }
}

/// The number after `"key":` in a JSON reply (no JSON crate: nhshell takes no third-party crates).
pub fn number(json: &str, key: &str) -> Option<u64> {
    let pat = format!("\"{key}\":");
    let rest = json[json.find(&pat)? + pat.len()..].trim_start();
    let end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    rest[..end].parse().ok()
}

pub fn readable_within(fd: i32, ms: i64) -> bool {
    // SAFETY: the shell's wake descriptor stays open while the shell lives.
    let fd = unsafe { BorrowedFd::borrow_raw(fd) };
    let mut fds = [PollFd::new(&fd, PollFlags::IN)];
    let t = Timespec {
        tv_sec: ms / 1000,
        tv_nsec: (ms % 1000) * 1_000_000,
    };
    matches!(poll(&mut fds, Some(&t)), Ok(n) if n > 0)
}

/// The recorder has handled every request the shell sent so far, and the shell every event the recorder sent before
/// answering: their records are queued, and a state the recorder reports now is the one those requests left.
pub fn sync(b: &saman::Blocking, shell: &dyn ShellBackend) {
    shell
        .reader_roundtrip(b, Duration::from_secs(10))
        .expect("the reader's roundtrip");
}

/// The next record satisfying `want` within 5 s; other records are dropped.
pub fn wait_for(shell: &mut WaylandShell, want: impl Fn(&Record) -> bool) -> Record {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        while let Some(ev) = shell.next_event().unwrap() {
            if want(&ev) {
                return ev;
            }
        }
        assert!(Instant::now() < deadline, "the awaited record never came");
        readable_within(shell.wake_fd(), 50);
    }
}

pub fn wait_event(shell: &mut WaylandShell, kind: Kind) -> Record {
    wait_for(shell, |e| e.kind() == kind)
}

/// A `CONFIGURE` record's payload.
pub fn configure_of(ev: &Record) -> ConfigureEv {
    match ev.event {
        ShellEvent::Configure(c) => c,
        e => panic!("not a configure: {e:?}"),
    }
}

/// An output record's payload (add, change, remove, enter, leave).
pub fn output_of(ev: &Record) -> OutputEv {
    match ev.event {
        ShellEvent::OutputAdd(o)
        | ShellEvent::OutputChange(o)
        | ShellEvent::OutputRemove(o)
        | ShellEvent::EnterOutput(o)
        | ShellEvent::LeaveOutput(o) => o,
        e => panic!("not an output record: {e:?}"),
    }
}

/// A pointer record's payload (enter, leave, motion, button).
pub fn pointer_of(ev: &Record) -> PointerEv {
    match ev.event {
        ShellEvent::PointerEnter(p)
        | ShellEvent::PointerLeave(p)
        | ShellEvent::PointerMotion(p)
        | ShellEvent::Button(p) => p,
        e => panic!("not a pointer record: {e:?}"),
    }
}

/// A top-level window of `w` x `h` logical pixels, mapped: its first configure acked with the buffer that carries it.
pub fn mapped_window(shell: &mut WaylandShell, w: i32, h: i32) -> u64 {
    use skel::api::{NHSHELL_ACK_CONTENT, WindowDesc};
    let id = shell
        .window_new(&WindowDesc {
            w,
            h,
            title: "t".into(),
            app_id: "nidhogg.test".into(),
            flags: 0,
        })
        .unwrap();
    let ev = wait_event(shell, Kind::Configure);
    let serial = configure_of(&ev).serial;
    shell
        .ack_configure(id, serial, NHSHELL_ACK_CONTENT)
        .unwrap();
    draw(shell, id, w, h);
    id
}

/// Present a buffer of `w` x `h` device pixels on window `id`, all of it damaged.
pub fn draw(shell: &mut WaylandShell, id: u64, w: i32, h: i32) {
    let all = glitnir::geom::Rect::new(Px(0), Px(0), Px(w), Px(h));
    fill(shell, id, (w, h), GREY, &[all]);
}

/// The colour that [`draw`] fills with.
pub const GREY: u32 = 0x8080_8080;

/// One picture of `size` device pixels on window `id`: begun, filled with `colour`, committed with `damage`.  The age of
/// the buffer it went into.
pub fn fill(
    shell: &mut WaylandShell,
    id: u64,
    (w, h): (i32, i32),
    colour: u32,
    damage: &[glitnir::geom::Rect],
) -> u32 {
    let mut leases = shell.present_begin(id, w, h).unwrap();
    assert_eq!(leases.size(), (w, h));
    let age = leases.age();
    leases.canvas().target.px.fill(colour);
    shell.present_commit(id, leases, damage).unwrap();
    shell.flush().unwrap();
    age
}

/// How many window and layer buffers this process has mapped (the names of their memfds).
pub fn mapped_buffers(b: &saman::Blocking) -> usize {
    let maps = eitri::fs::read_sys_to_string(b, "/proc", "/proc/self/maps").unwrap();
    maps.lines()
        .filter(|l| l.contains("memfd:nhshell-buffer"))
        .count()
}

/// Every record that arrives within `ms` of quiet.
pub fn collect(shell: &mut WaylandShell, ms: i64) -> Vec<Record> {
    let mut out = Vec::new();
    loop {
        while let Some(ev) = shell.next_event().unwrap() {
            out.push(ev);
        }
        if !readable_within(shell.wake_fd(), ms) {
            return out;
        }
    }
}

/// The kernel's mark on a task that has begun to exit (`PF_EXITING`, include/linux/sched.h).
const PF_EXITING: u64 = 0x4;

/// The process's threads that still run.  A joined thread is not among them, though its entry in `/proc/self/task`
/// outlives the join for a moment: the kernel wakes the joiner from the thread's exit (clearing its tid) before it
/// reaps it, and marks it exiting before that.
pub fn live_threads(b: &saman::Blocking) -> usize {
    eitri::fs::read_dir(b, "/proc/self/task")
        .unwrap()
        .filter_map(|e| eitri::read_string(b, &e.ok()?.path().join("stat"), 1 << 16).ok())
        .filter(|stat| {
            // after the name's ")": state, ppid, pgrp, session, tty_nr, tpgid, flags
            let flags = stat
                .rsplit_once(") ")
                .and_then(|(_, rest)| rest.split(' ').nth(6))
                .and_then(|f| f.parse::<u64>().ok());
            flags.is_some_and(|f| f & PF_EXITING == 0)
        })
        .count()
}
