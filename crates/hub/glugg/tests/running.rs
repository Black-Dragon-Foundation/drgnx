//! "A program runs": from the shell's OSC 133 marks, else from the shell having a child.
#![cfg(feature = "ghostty")]

use glugg::proto::{In, Out};
use glugg::pty::{Pty, winsize};
use glugg::run::run;
use glugg::worker::{Opts, Worker};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

struct Hub {
    w: UnixStream,
    r: BufReader<UnixStream>,
    req: u64,
    loop_: Option<std::thread::JoinHandle<std::io::Result<glugg::run::Exit>>>,
}

impl Hub {
    fn start(b2: &saman::Blocking, script: &str) -> Hub {
        let (hub, ctl) = UnixStream::pair().unwrap();
        let env = vec![(
            "PATH".to_owned(),
            stig::var("PATH").unwrap_or_else(|| "/usr/bin:/bin".into()),
        )];
        let pty = Pty::spawn(
            b2,
            "/bin/sh",
            &["-c".into(), script.into()],
            "/",
            &env,
            winsize(40, 4, (0, 0)),
        )
        .unwrap();
        let t = saman::spawn_thread("hub-loop", move |b| {
            let w = Worker::new(b, &Opts::default()).expect("engine");
            run(b, w, pty, Some(ctl), None)
        })
        .unwrap();
        hub.set_read_timeout(Some(Duration::from_millis(200)))
            .unwrap();
        Hub {
            w: hub.try_clone().unwrap(),
            r: BufReader::new(hub),
            req: 0,
            loop_: Some(t),
        }
    }

    fn send(&mut self, m: In) {
        let mut l = serde_json::to_vec(&m).unwrap();
        l.push(b'\n');
        self.w.write_all(&l).unwrap();
    }

    fn running(&mut self) -> bool {
        self.req += 1;
        let req = self.req;
        self.send(In::Status { req });
        let mut line = String::new();
        // each read gives up after the socket's 200 ms timeout; the wait bounds the whole answer
        skuld::wait_until("a status answer from the worker", 5, || {
            line.clear();
            match self.r.read_line(&mut line) {
                Ok(0) => panic!("the worker went away"),
                Ok(_) => match serde_json::from_str(&line) {
                    Ok(Out::Status {
                        req: r, running, ..
                    }) if r == req => Some(running),
                    _ => None,
                },
                Err(_) => None,
            }
        })
    }

    /// Ask until the answer is WANT (WHAT names it), for at most 5 s.
    fn becomes(&mut self, want: bool, what: &str) {
        skuld::wait_until(what, 5, || (self.running() == want).then_some(()));
    }

    fn close(mut self, b: &saman::Blocking) {
        self.send(In::Close { signal: Some(9) });
        saman::join(b, self.loop_.take().unwrap())
            .expect("the worker's loop")
            .expect("the worker's loop ended well");
    }
}

/// Catches: a program that writes without a stop keeps the worker in its reads: no line of the hub is served and no
/// frame goes out.
#[test]
fn endless_output_holds_no_line_and_no_frame() {
    saman::entry(|b| {
        let mut h = Hub::start(b, "exec yes");
        h.send(In::Attach {
            view: "term:t".into(),
            class: "editor".into(),
            hub: 1,
            env_epoch: 0,
        });
        let mut line = String::new();
        skuld::wait_until("a frame of the endless output", 20, || {
            line.clear();
            match h.r.read_line(&mut line) {
                Ok(0) => panic!("the worker went away"),
                Ok(_) => matches!(serde_json::from_str(&line), Ok(Out::Patch { .. })).then_some(()),
                Err(_) => None,
            }
        });
        // a question is answered while the program writes: the wait in `running` fails when none comes. `exec` leaves
        // no child, so the answer itself says that nothing runs
        h.running();
        h.close(b);
    })
    .unwrap();
}

#[test]
fn running_from_osc133() {
    saman::entry(|b| {
    let mut h = Hub::start(b,
        r#"printf '\033]133;A\007'; read x; printf '\033]133;C\007'; read y; printf '\033]133;D;0\007'; read z"#,
    );
    h.becomes(false, "at the prompt");
    h.send(In::Text { text: "\r".into() });
    h.becomes(true, "a command's output started (C)");
    h.send(In::Text { text: "\r".into() });
    h.becomes(false, "the command ended (D)");
    h.close(b);
}).unwrap();
}

#[test]
fn running_from_child_without_integration() {
    saman::entry(|b| {
        let mut h = Hub::start(b, "read x; sleep 30; true");
        h.becomes(false, "the shell waits on its own builtin: no child");
        h.send(In::Text { text: "\r".into() });
        h.becomes(true, "the shell's child (sleep) runs");
        h.close(b);
    })
    .unwrap();
}

/// What a connection of uid 65534 to SOCKET reads, in a child process: 0 when the worker drops it unread, 2 when it
/// says hello; 3 when the child cannot become that uid, 4 when it cannot connect, 5 when nothing comes in 5 s, 6 when
/// the read fails.
fn connect_as_nobody(socket: &std::path::Path) -> i32 {
    use std::os::unix::ffi::OsStrExt;
    // SAFETY: a zeroed sockaddr_un is valid; the path fits (a temp dir's)
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (d, s) in addr.sun_path.iter_mut().zip(socket.as_os_str().as_bytes()) {
        *d = *s as libc::c_char;
    }
    // SAFETY: the child calls only async-signal-safe syscalls on memory made before the fork, then _exit
    unsafe {
        let pid = libc::fork();
        if pid == 0 {
            let code = (|| {
                if libc::setgid(65534) != 0 || libc::setuid(65534) != 0 {
                    return 3;
                }
                let fd = libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0);
                let len = std::mem::size_of::<libc::sockaddr_un>() as libc::socklen_t;
                if libc::connect(fd, (&raw const addr).cast(), len) != 0 {
                    return 4;
                }
                let mut pfd = libc::pollfd {
                    fd,
                    events: libc::POLLIN,
                    revents: 0,
                };
                if libc::poll(&mut pfd, 1, 5000) != 1 {
                    return 5;
                }
                let mut b = [0u8; 64];
                match libc::read(fd, b.as_mut_ptr().cast(), b.len()) {
                    0 => 0,
                    n if n > 0 => 2,
                    _ => 6,
                }
            })();
            libc::_exit(code);
        }
        let mut status = 0;
        libc::waitpid(pid, &mut status, 0);
        libc::WEXITSTATUS(status)
    }
}

#[test]
fn the_socket_is_private_and_another_uid_is_dropped() {
    saman::entry(|b2| {
        use std::os::unix::fs::PermissionsExt;
        // under /tmp, which every user can cross: another uid must reach the socket, so only the worker stands in its way
        // (macOS's per-user temp directory is 0700 all the way up)
        let tmp = tempfile::Builder::new().tempdir_in("/tmp").unwrap();
        let socket = tmp.path().join("t.sock");
        let l = glugg::run::listen(b2, &socket).unwrap();
        let mode =
            |p: &std::path::Path| eitri::fs::metadata(b2, p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&socket), 0o600);
        let pty = Pty::spawn(
            b2,
            "/bin/sh",
            &["-c".into(), "read x".into()],
            "/",
            &[],
            winsize(40, 4, (0, 0)),
        )
        .unwrap();
        let t = saman::spawn_thread("path-loop", move |b| {
            let w = Worker::new(b, &Opts::default()).expect("engine");
            run(b, w, pty, None, Some(l))
        })
        .unwrap();
        let me = eitri::socket::connect_unix(b2, &socket).unwrap();
        let mut r = BufReader::new(me.try_clone().unwrap());
        let mut line = String::new();
        r.read_line(&mut line).unwrap();
        assert!(
            matches!(serde_json::from_str(&line), Ok(Out::Hello { .. })),
            "this user's connection is served: {line}"
        );
        if rustix::process::geteuid().is_root() {
            // the socket opened up, so only the worker's own check stands in the way
            eitri::fs::set_permissions(b2, tmp.path(), std::fs::Permissions::from_mode(0o755))
                .unwrap();
            eitri::fs::set_permissions(b2, &socket, std::fs::Permissions::from_mode(0o666))
                .unwrap();
            assert_eq!(
                connect_as_nobody(&socket),
                0,
                "another uid's connection is dropped unread"
            );
        } else {
            annall::cli_err(
                "another uid's connection: not checked (needs root, as in the test container)",
            )
            .unwrap();
        }
        // this user's connection is still the worker's hub
        let mut w = me;
        let mut msg = serde_json::to_vec(&In::Close { signal: Some(9) }).unwrap();
        msg.push(b'\n');
        w.write_all(&msg).unwrap();
        saman::join(b2, t)
            .expect("the worker's loop")
            .expect("the worker's loop ended well");
    })
    .unwrap();
}
