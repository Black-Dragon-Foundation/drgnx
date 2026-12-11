//! T1 tests of xdg-activation against nh-recorder: a token from the environment, and a token the shell requests.
//! `NH_RECORDER` names the recorder binary; each test starts its own with a temporary `XDG_RUNTIME_DIR`.

#![cfg(target_os = "linux")]

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fd::BorrowedFd;
use skel::api::{ShellBackend, ShellError, WindowDesc};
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
    fn start(_b: &saman::Blocking, profile: &str) -> Recorder {
        // `NH_RECORDER`, else the workspace's own debug build (target/debug/nh-recorder)
        let bin = std::env::var_os("NH_RECORDER")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../target/debug/nh-recorder")
            });
        let scratch = tempfile::Builder::new()
            .prefix("nhshell-activation-")
            .tempdir()
            .unwrap();
        let dir = scratch.path().to_path_buf();
        let profile = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../ritari/profiles")
            .join(format!("{profile}.json"));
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

    /// The `activation_log` reply once it contains `want`, within 3 s.
    fn activations_with(
        &self,
        b: &saman::Blocking,
        shell: &mut WaylandShell,
        want: &str,
    ) -> String {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            // the requested token arrives on the main queue, so the shell must run
            let _event_read_below = shell.next_event();
            let log = self.control(b, r#"{"cmd":"activation_log"}"#);
            if log.contains(want) {
                return log;
            }
            assert!(Instant::now() < deadline, "no {want} in {log}");
            readable_within(shell.wake_fd(), 20);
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

/// The next record satisfying `want` within 3 s; other records are dropped.
fn wait_for(shell: &mut WaylandShell, want: impl Fn(&Record) -> bool) -> Record {
    let deadline = Instant::now() + Duration::from_secs(3);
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

/// A shell on a fresh recorder with one window that has its first configure and the keyboard focus.
fn setup(b: &saman::Blocking) -> (Recorder, WaylandShell, u64) {
    let rec = Recorder::start(b, "mutter");
    let mut shell = rec.open(b);
    let id = shell
        .window_new(&WindowDesc {
            w: 200,
            h: 100,
            title: "t".into(),
            app_id: "nidhogg.test".into(),
            flags: 0,
        })
        .unwrap();
    wait_for(&mut shell, |e| e.kind() == Kind::Configure);
    assert!(
        rec.control(b, r#"{"cmd":"focus","surface":"toplevel"}"#)
            .contains("\"ok\":true")
    );
    (rec, shell, id)
}

/// Press a button and request a token for window `id`; the token the compositor issued.  (The recorder honours only
/// tokens it issued, so a token to hand in has to come from a request.)
fn issued_token(b: &saman::Blocking, rec: &Recorder, shell: &mut WaylandShell, id: u64) -> String {
    rec.control(b, r#"{"cmd":"pointer","pos":[10,10]}"#);
    rec.control(b, r#"{"cmd":"button","button":272,"state":"press"}"#);
    wait_for(shell, |e| e.kind() == Kind::Button);
    shell.window_activate(id, None).unwrap();
    let log = rec.activations_with(b, shell, &format!(r#"{{"surface":{id},"token":""#));
    let at = log.find(r#""token":""#).unwrap() + r#""token":""#.len();
    log[at..at + log[at..].find('"').unwrap()].to_string()
}

#[allow(clippy::module_inception)]
mod activation {
    use super::*;

    #[test]
    fn token_from_env_is_used() {
        saman::entry(|b| {
            let (rec, mut shell, id) = setup(b);
            let token = issued_token(b, &rec, &mut shell, id);
            shell.window_activate(id, Some(&token)).unwrap();
            // the request activated once, the handed-in token activates again
            let entry = format!(r#"{{"surface":{id},"token":"{token}"}}"#);
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                let log = rec.activations_with(b, &mut shell, &entry);
                if log.matches(&entry).count() == 2 {
                    break;
                }
                assert!(Instant::now() < deadline, "one activation only in {log}");
                readable_within(shell.wake_fd(), 20);
            }
        })
        .unwrap();
    }

    #[test]
    fn requested_token_needs_a_serial() {
        saman::entry(|b| {
            let (rec, mut shell, id) = setup(b);
            assert_eq!(shell.window_activate(id, None), Err(ShellError::State));
            issued_token(b, &rec, &mut shell, id);
        })
        .unwrap();
    }
}
