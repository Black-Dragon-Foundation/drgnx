//! Each session's block of loopback ports (spec §21): claimed machine-wide, probed, released; the listeners on it
//! checked to be the session's own.
use super::ports::{self, Blocks, LINUX_EPHEMERAL, MAC_EPHEMERAL, free};
use std::io::{BufRead, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

// The blocks' tests probe with their own function: on Linux other tests' outgoing connections take ports anywhere in
// 32768-60999, so a real probe of a fixed range would fail now and then. Each test has its own lock directory.

fn locks(t: &tempfile::TempDir) -> std::path::PathBuf {
    t.path().join("drgnx-debug-ports")
}

#[test]
fn the_default_range_is_below_the_ephemeral_ports_and_locks_in_the_shared_tmp() {
    let b = Blocks::default();
    // pure: against the two systems' defaults, not the runner's own `ip_local_port_range`. A port in either range can be
    // taken by any `bind(0)` or outgoing connection between the probe and the kernel's own bind (a flake of bok's
    // kernel start tests, c50-all3).
    assert!(b.range().end <= MAC_EPHEMERAL);
    assert!(b.range().end <= LINUX_EPHEMERAL, "{:?}", b.range());
    assert_eq!(b.size(), 8);
    assert!(
        Path::new(ports::LOCK_DIR).starts_with(if cfg!(target_os = "macos") {
            "/private/tmp"
        } else {
            "/tmp"
        })
    );
}

#[test]
fn a_port_a_listener_holds_is_not_free() {
    let held = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    assert!(!free(held.local_addr().unwrap().port()));
}

#[test]
fn the_real_probe_passes_over_a_block_with_a_held_port() {
    saman::entry(|b2| {
        // a port the kernel gave this test: the block that starts there is never handed out while it is held
        let held = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let p = held.local_addr().unwrap().port();
        let t = tempfile::tempdir().unwrap();
        let blocks = Blocks::with(p..p.saturating_add(16), 8, free, &locks(&t));
        if let Ok(b) = blocks.claim(b2) {
            assert!(!b.ports().contains(&p), "{:?} holds {p}", b.ports());
        }
    })
    .unwrap();
}

#[test]
fn two_sessions_get_disjoint_blocks_and_a_released_block_comes_back() {
    saman::entry(|b2| {
        let t = tempfile::tempdir().unwrap();
        let blocks = Blocks::with(46100..46124, 8, |_| true, &locks(&t));
        let a = blocks.claim(b2).unwrap();
        let b = blocks.claim(b2).unwrap();
        assert_eq!(a.ports(), (46100..46108).collect::<Vec<_>>());
        assert_eq!(b.ports(), (46108..46116).collect::<Vec<_>>());
        drop(a);
        let c = blocks.claim(b2).unwrap();
        assert_eq!(c.ports()[0], 46100);
        drop(b);
        drop(c);
    })
    .unwrap();
}

#[test]
fn a_block_with_a_port_another_process_listens_on_is_passed_over() {
    saman::entry(|b2| {
        // the block's fourth port is taken (as the macOS runner's 47610 was)
        let t = tempfile::tempdir().unwrap();
        let blocks = Blocks::with(46200..46216, 8, |p| p != 46203, &locks(&t));
        let b = blocks.claim(b2).unwrap();
        assert_eq!(b.ports()[0], 46208);
    })
    .unwrap();
}

#[test]
fn when_every_block_is_taken_the_session_is_refused_with_the_range() {
    saman::entry(|b| {
        let t = tempfile::tempdir().unwrap();
        let blocks = Blocks::with(46300..46316, 8, |p| p != 46310, &locks(&t));
        let _a = blocks.claim(b).unwrap();
        let e = blocks.claim(b).unwrap_err();
        assert!(
            e.message().contains("46300") && e.message().contains("46315"),
            "{e}"
        );
    })
    .unwrap();
}

#[test]
fn two_hubs_sharing_the_lock_directory_never_share_a_block() {
    saman::entry(|b2| {
        // two hubs' tables (no shared state but the directory): the lock file decides
        let t = tempfile::tempdir().unwrap();
        let one = Blocks::with(46400..46424, 8, |_| true, &locks(&t));
        let two = Blocks::with(46400..46424, 8, |_| true, &locks(&t));
        let a = one.claim(b2).unwrap();
        let b = two.claim(b2).unwrap();
        assert_ne!(a.ports()[0], b.ports()[0]);
        drop(a);
        assert_eq!(two.claim(b2).unwrap().ports()[0], 46400);
        // the directory is shared and sticky, each lock file open to every account
        let mode = |p: &Path| eitri::fs::metadata(b2, p).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode(&locks(&t)), 0o1777);
        assert_eq!(mode(&locks(&t).join("block-46400")), 0o666);
    })
    .unwrap();
}

#[test]
fn a_dropped_block_is_free_while_a_forked_child_still_holds_its_descriptor() {
    saman::entry(|b2| {
        // A child forked by another thread holds a copy of every descriptor until it execs (the copy shares the lock):
        // the block is free when the session lets it go, not when the last copy closes.
        let t = tempfile::tempdir().unwrap();
        let one = Blocks::with(46700..46716, 8, |_| true, &locks(&t));
        let two = Blocks::with(46700..46716, 8, |_| true, &locks(&t));
        let a = one.claim(b2).unwrap();
        // SAFETY: the child only waits for its kill (pause(2) is async-signal-safe) and never returns into the harness.
        let pid = unsafe { libc::fork() };
        if pid == 0 {
            loop {
                unsafe { libc::pause() };
            }
        }
        assert!(pid > 0);
        drop(a);
        let got = two.claim(b2).map(|b| b.ports()[0]);
        // SAFETY: the child forked above; reaped so it leaves no zombie.
        unsafe {
            libc::kill(pid, libc::SIGKILL);
            libc::waitpid(pid, std::ptr::null_mut(), 0);
        }
        assert_eq!(got, Ok(46700));
    })
    .unwrap();
}

#[test]
fn a_lock_directory_others_could_empty_is_refused() {
    saman::entry(|b| {
        // not sticky: another account could delete a held lock file and lock a new one of the same name
        let t = tempfile::tempdir().unwrap();
        let d = locks(&t);
        eitri::fs::create_dir(b, &d).unwrap();
        eitri::fs::set_permissions(b, &d, std::fs::Permissions::from_mode(0o777)).unwrap();
        let e = Blocks::with(46500..46508, 8, |_| true, &d)
            .claim(b)
            .unwrap_err();
        assert!(e.message().contains("sticky"), "{e}");
    })
    .unwrap();
}

const HOLDER: &str = "tests_ports::holder_of_a_block_for_another_test";

/// Not a test of its own: `a_block_another_process_holds_is_passed_over` runs it as a second process, which claims
/// a block in `DRGNX_TEST_HOLD_DIR`, says which, and holds it until its stdin closes.
#[test]
#[ignore = "a helper process of a_block_another_process_holds_is_passed_over"]
fn holder_of_a_block_for_another_test() {
    saman::entry(|b2| {
        let Some(dir) = stig::var_os("DRGNX_TEST_HOLD_DIR") else {
            return;
        };
        let blocks = Blocks::with(46600..46616, 8, |_| true, Path::new(&dir));
        let b = blocks.claim(b2).unwrap();
        annall::out_line(&format!("drgnx-held {}", b.ports()[0]));
        let mut rest = String::new();
        annall::done(
            std::io::Read::read_to_string(&mut std::io::stdin(), &mut rest),
            "std::io::Read::read_to_string",
        );
        drop(b);
    })
    .unwrap();
}

#[test]
fn a_block_another_process_holds_is_passed_over() {
    saman::entry(|b| {
        let t = tempfile::tempdir().unwrap();
        let mut child = crate::proc::Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                HOLDER,
                "--nocapture",
                "--test-threads=1",
            ])
            .env("DRGNX_TEST_HOLD_DIR", locks(&t))
            .spawn(
                b,
                crate::proc::Io::Pipe,
                crate::proc::Io::Pipe,
                crate::proc::Io::Null,
            )
            .unwrap();
        let mut out = BufReader::new(child.stdout.take().unwrap());
        let held: u16 = loop {
            let mut line = String::new();
            assert!(
                out.read_line(&mut line).unwrap() > 0,
                "the holder ended without a block"
            );
            // libtest writes the test's name on the same line first
            if let Some(p) = line.split("drgnx-held ").nth(1) {
                break p.trim().parse().unwrap();
            }
        };
        let blocks = Blocks::with(46600..46616, 8, |_| true, &locks(&t));
        let mine = blocks.claim(b).unwrap();
        assert_ne!(mine.ports()[0], held);
        // the lock dies with the process
        drop(child.stdin.take());
        assert!(child.wait().unwrap().success());
        drop(mine);
        let again = Blocks::with(46600..46616, 8, |_| true, &locks(&t));
        assert_eq!(again.claim(b).unwrap().ports()[0], 46600);
    })
    .unwrap();
}

#[test]
fn a_listener_is_the_sessions_only_when_its_process_group_is() {
    saman::entry(|b| {
        let held = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let p = held.local_addr().unwrap().port();
        let me = rustix::process::getpgrp().as_raw_nonzero().get();
        assert_eq!(ports::owned(b, p, &[me]), Ok(true));
        // another group's listener: never connected to, and named
        let e = ports::owned(b, p, &[me + 1_000_000]).unwrap_err();
        assert!(e.message().contains(&p.to_string()), "{e}");
        drop(held);
    })
    .unwrap();
}

/// A listening socket on 127.0.0.1:PORT (0: any) with SO_REUSEPORT as asked, and the port it got.
fn listen(port: u16, reuseport: bool) -> (std::os::fd::OwnedFd, u16) {
    use std::os::fd::{FromRawFd, OwnedFd};
    // SAFETY: plain socket calls on a descriptor made here and owned by the returned OwnedFd; the sockaddr is zeroed then set.
    unsafe {
        // close-on-exec from the start: a descriptor without it is inherited by every child another test spawns in the
        // meantime (a Command's fork/exec in a parallel test), and the child, in this process's group, keeps the
        // listener alive after it is dropped here, which the "nothing listens" check then finds
        let fd = cloexec_socket();
        assert!(fd >= 0);
        let owned = OwnedFd::from_raw_fd(fd);
        let on: libc::c_int = i32::from(reuseport);
        assert_eq!(
            libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_REUSEPORT,
                std::ptr::from_ref(&on).cast(),
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            ),
            0
        );
        let mut a: libc::sockaddr_in = std::mem::zeroed();
        a.sin_family = libc::AF_INET as libc::sa_family_t;
        a.sin_port = port.to_be();
        a.sin_addr.s_addr = u32::from_be_bytes([127, 0, 0, 1]).to_be();
        let len = std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t;
        assert_eq!(libc::bind(fd, std::ptr::from_ref(&a).cast(), len), 0);
        assert_eq!(libc::listen(fd, 8), 0);
        let mut got: libc::sockaddr_in = std::mem::zeroed();
        let mut l = len;
        assert_eq!(
            libc::getsockname(fd, std::ptr::from_mut(&mut got).cast(), &mut l),
            0
        );
        (owned, u16::from_be(got.sin_port))
    }
}

/// A same-account process that binds the port after the check can take connections meant for the kernel if the kernel's
/// listener allows it (SO_REUSEPORT): such a listener is refused, whoever owns it; one without it cannot be joined.
#[test]
fn a_listener_that_another_process_of_the_account_could_join_is_refused() {
    saman::entry(|b| {
        let me = rustix::process::getpgrp().as_raw_nonzero().get();
        let (plain, p) = listen(0, false);
        assert_eq!(ports::exclusively_owned(b, p, &[me]), Ok(true));
        // the port the kernel's own listener would hold: a second socket cannot bind it, with or without the option
        drop(plain);
        let (shared, p) = listen(0, true);
        let e = ports::exclusively_owned(b, p, &[me]).unwrap_err();
        assert!(
            e.message().contains(&p.to_string()) && e.message().contains("SO_REUSEPORT"),
            "{e}"
        );
        // a second same-uid listener on the port (it joined the group): the group's check names it as well, and it is refused too
        let (second, _) = listen(p, true);
        assert!(ports::exclusively_owned(b, p, &[me]).is_err());
        drop((shared, second));
        // nothing listens: not yet.  On a port nothing here ever listened on: the one just dropped can still be listening in
        // a child another test forked meanwhile (it holds a copy of every descriptor until its exec), which is a listener
        // of this process group until then, so asking about it again measures that child, not the check
        let (_bound, q) = reserve();
        assert_eq!(ports::exclusively_owned(b, q, &[me]), Ok(false));
    })
    .unwrap();
}

/// A TCP socket with close-on-exec: set at creation on Linux; elsewhere (macOS has no `SOCK_CLOEXEC`) by `fcntl` straight
/// after, which leaves a fork in between the two calls the one window. -1 when socket(2) fails.
///
/// # Safety
/// Plain socket(2) and fcntl(2) on a descriptor the caller then owns.
unsafe fn cloexec_socket() -> libc::c_int {
    unsafe {
        #[cfg(target_os = "linux")]
        let fd = libc::socket(libc::AF_INET, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0);
        #[cfg(not(target_os = "linux"))]
        let fd = {
            let fd = libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0);
            if fd >= 0 {
                assert_eq!(libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC), 0);
            }
            fd
        };
        fd
    }
}

/// A port 127.0.0.1 gives, held by a socket that is bound and does not listen (so no child's copy of it is a listener).
fn reserve() -> (std::os::fd::OwnedFd, u16) {
    use std::os::fd::{FromRawFd, OwnedFd};
    // SAFETY: plain socket calls on a descriptor made here and owned by the returned OwnedFd; the sockaddr is zeroed then set.
    unsafe {
        let fd = cloexec_socket();
        assert!(fd >= 0);
        let owned = OwnedFd::from_raw_fd(fd);
        let mut a: libc::sockaddr_in = std::mem::zeroed();
        a.sin_family = libc::AF_INET as libc::sa_family_t;
        a.sin_addr.s_addr = u32::from_be_bytes([127, 0, 0, 1]).to_be();
        let len = std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t;
        assert_eq!(libc::bind(fd, std::ptr::from_ref(&a).cast(), len), 0);
        let mut got: libc::sockaddr_in = std::mem::zeroed();
        let mut l = len;
        assert_eq!(
            libc::getsockname(fd, std::ptr::from_mut(&mut got).cast(), &mut l),
            0
        );
        (owned, u16::from_be(got.sin_port))
    }
}

/// A port check never outlasts its deadline: a command that does not exit is killed and the check fails, saying so
/// (the macOS check's lsof, the fork row's sweep).
#[test]
fn a_command_that_does_not_answer_is_killed_at_its_deadline() {
    saman::entry(|b| {
        // unbounded, it would end after 30 s with Ok
        let mut c = crate::proc::Command::new("sleep");
        c.arg("30");
        let r = ports::output_within(b, c, std::time::Duration::from_millis(300));
        assert!(
            r.as_ref()
                .is_err_and(|e| e.message().contains("did not answer")),
            "{r:?}"
        );
        let mut c = crate::proc::Command::new("echo");
        c.arg("hi");
        let r = ports::output_within(b, c, std::time::Duration::from_secs(5)).unwrap();
        assert_eq!(r.stdout, b"hi\n");
    })
    .unwrap();
}
