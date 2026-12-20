//! T1 tests of the cursor against nh-recorder: the Xcursor theme without `wp_cursor_shape_manager_v1`, and the hidden
//! pointer.  `NH_RECORDER` names the recorder binary; each test starts its own with a temporary `XDG_RUNTIME_DIR`.

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fd::BorrowedFd;
use skel::api::{NHSHELL_CURSOR_HIDDEN, NHSHELL_CURSOR_TEXT, ShellBackend, WindowDesc};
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
        let bin = stig::var_os("NH_RECORDER")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../target/debug/nh-recorder")
            });
        let scratch = tempfile::Builder::new()
            .prefix("nhshell-cursor-")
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
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.child.kill();
    }
}

fn number(json: &str, key: &str) -> Option<u64> {
    let pat = format!("\"{key}\":");
    let rest = json[json.find(&pat)? + pat.len()..].trim_start();
    let end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    rest[..end].parse().ok()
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

/// The next record of `kind` within 3 s; other records are dropped.
fn wait_event(shell: &mut WaylandShell, kind: Kind) -> Record {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        while let Some(ev) = shell.next_event().unwrap() {
            if ev.kind() == kind {
                return ev;
            }
        }
        assert!(Instant::now() < deadline, "the awaited record never came");
        readable_within(shell.wake_fd(), 50);
    }
}

/// A shell on a fresh recorder with one window that has its first configure, the keyboard focus and the pointer.
fn setup(b: &saman::Blocking, profile: &str) -> (Recorder, WaylandShell, u64) {
    let rec = Recorder::start(b, profile);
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
    wait_event(&mut shell, Kind::Configure);
    assert!(
        rec.control(b, r#"{"cmd":"focus","surface":"toplevel"}"#)
            .contains("\"ok\":true")
    );
    rec.control(b, r#"{"cmd":"pointer","pos":[10,10]}"#);
    wait_event(&mut shell, Kind::PointerEnter);
    (rec, shell, id)
}

/// One xcursor image: a solid square of `size` pixels with the hotspot in its middle.
fn xcursor_image(size: u32) -> Vec<u8> {
    let mut b = Vec::new();
    for v in [36, 0xfffd_0002, size, 1, size, size, size / 2, size / 2, 0] {
        b.extend(v.to_le_bytes());
    }
    b.extend((0..size * size).flat_map(|_| 0xff80_8080u32.to_le_bytes()));
    b
}

/// The environment variable that is set only in the child that runs a theme test ([`in_theme_child`]).
const THEME_CHILD: &str = "NH_SKEL_CURSOR_THEME_CHILD";

/// A theme test runs its body in a child of this test binary, whose environment names the theme folder in
/// `XCURSOR_PATH`: the Xcursor loader reads that variable from the environment of its own process, and a process never
/// changes its own. In the child this is true (the body goes on); in the parent it starts the child, waits for it, fails
/// with the child's output when it failed, and is false (the test is done).
fn in_theme_child(b: &saman::Blocking, test: &str) -> bool {
    if stig::var_os(THEME_CHILD).is_some() {
        return true;
    }
    let root = theme_dir(b);
    // the test's name in the one test program `it`: this file's module, then its `mod cursor`
    let name = format!("cursor::cursor::{test}");
    let recorder = stig::var_os("NH_RECORDER");
    let mut env: Vec<(&str, &std::ffi::OsStr)> = vec![
        ("XCURSOR_PATH", root.as_os_str()),
        (THEME_CHILD, std::ffi::OsStr::new("1")),
    ];
    if let Some(r) = &recorder {
        env.push(("NH_RECORDER", r));
    }
    let run = raun::proc::rerun_test(&name, false, &env).expect("run the test in its child");
    assert!(
        run.status.success(),
        "the theme test failed in its child:\n{}",
        run.output
    );
    false
}

/// A theme `nhtest` with `left_ptr` and `xterm` at 24 and 48 pixels, in a folder of its own: the folder.
fn theme_dir(b: &saman::Blocking) -> PathBuf {
    let root = std::env::temp_dir().join(format!("nhshell-cursor-theme-{}", std::process::id()));
    let cursors = root.join("nhtest/cursors");
    eitri::fs::create_dir_all(b, &cursors).unwrap();
    let images = [xcursor_image(24), xcursor_image(48)];
    let mut file = b"Xcur".to_vec();
    for v in [16u32, 0x10000, 2] {
        file.extend(v.to_le_bytes());
    }
    let first = 16 + 2 * 12;
    let mut pos = first;
    for (size, image) in [24u32, 48].iter().zip(&images) {
        for v in [0xfffd_0002u32, *size, pos as u32] {
            file.extend(v.to_le_bytes());
        }
        pos += image.len();
    }
    for (size, image) in [24u32, 48].iter().zip(&images) {
        // the chunk header carries the nominal size as its subtype
        let mut chunk = image.clone();
        chunk[8..12].copy_from_slice(&size.to_le_bytes());
        file.extend(chunk);
    }
    for name in ["left_ptr", "xterm"] {
        eitri::replace_file(b, &cursors.join(name), &file).unwrap();
    }
    root
}

/// The (buffer height, buffer scale) of every commit on a cursor surface, oldest first.
fn cursor_commits(b: &saman::Blocking, rec: &Recorder) -> Vec<(u64, u64)> {
    let log = rec.control(b, r#"{"cmd":"log","since":1}"#);
    log.split("{\"ack_serial\":")
        .skip(1)
        .filter(|c| c.contains("\"role\":\"cursor\"") && c.contains("\"buffer\":{"))
        .map(|c| {
            let buffer = &c[c.find("\"buffer\":{").unwrap()..];
            (
                number(buffer, "h").unwrap(),
                number(c, "buffer_scale").unwrap(),
            )
        })
        .collect()
}

/// Poll `want` on the recorder's replies for 3 s; the last reply when it never holds.
fn wait_reply(
    b: &saman::Blocking,
    rec: &Recorder,
    req: &str,
    want: impl Fn(&str) -> bool,
) -> String {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let r = rec.control(b, req);
        if want(&r) || Instant::now() > deadline {
            return r;
        }
        stund::sleep_blocking(Duration::from_millis(10));
    }
}

#[allow(clippy::module_inception)]
mod cursor {
    use super::*;

    #[test]
    fn theme_fallback_without_cursor_shape() {
        saman::entry(|b| {
            if !in_theme_child(b, "theme_fallback_without_cursor_shape") {
                return;
            }
            let (rec, mut shell, id) = setup(b, "no-cursor-shape");
            assert_eq!(shell.caps().cursor_shape, 0);
            shell.set_cursor_theme("nhtest", 24).unwrap();
            shell.set_cursor(id, NHSHELL_CURSOR_TEXT).unwrap();
            wait_reply(b, &rec, r#"{"cmd":"log","since":1}"#, |_| {
                !cursor_commits(b, &rec).is_empty()
            });
            // the theme size times the scale (1): a 24 px buffer at scale 1
            assert_eq!(
                cursor_commits(b, &rec),
                [(24, 1)],
                "{}",
                rec.control(b, r#"{"cmd":"log","since":1}"#)
            );
            let log = rec.control(b, r#"{"cmd":"input_log","since":1}"#);
            assert!(
                log.contains(r#""req":"set_cursor""#) && !log.contains(r#""surface":null"#),
                "no cursor surface in {log}"
            );

            // a scale change loads the theme again at the new size
            rec.control(b, r#"{"cmd":"scale","value120":240}"#);
            wait_event(&mut shell, Kind::Scale);
            shell.set_cursor(id, NHSHELL_CURSOR_TEXT).unwrap();
            wait_reply(b, &rec, r#"{"cmd":"log","since":1}"#, |_| {
                cursor_commits(b, &rec).len() > 1
            });
            assert_eq!(cursor_commits(b, &rec), [(24, 1), (48, 2)]);
        })
        .unwrap();
    }

    #[test]
    fn hidden_pointer_has_no_cursor_surface() {
        saman::entry(|b| {
            let (rec, mut shell, id) = setup(b, "mutter");
            shell.set_cursor(id, NHSHELL_CURSOR_HIDDEN).unwrap();
            let log = wait_reply(b, &rec, r#"{"cmd":"input_log","since":1}"#, |l| {
                l.contains(r#""surface":null"#)
            });
            assert!(
                log.contains(r#""req":"set_cursor""#) && log.contains(r#""surface":null"#),
                "no hidden cursor in {log}"
            );
            shell.set_cursor(id, NHSHELL_CURSOR_TEXT).unwrap();
            let log = wait_reply(b, &rec, r#"{"cmd":"input_log","since":1}"#, |l| {
                l.contains(r#""shape":"text""#)
            });
            assert!(log.contains(r#""shape":"text""#), "no shape in {log}");
        })
        .unwrap();
    }
}
