//! `ratatoskr sandbox-inner`, the inner helper, run for real without bwrap: fds 3 and 4 passed as the sandbox
//! backends pass them, the status line read with `gleipnir::inner::read_status`. Fixtures live under /tmp/glp-*.
//! Each test skips with the reason when the kernel has no Landlock.
// Linux only: the inner helper is Linux only (Android: no backend; apps get no user namespaces; fails closed).
#![cfg(target_os = "linux")]

use gleipnir::inner::{self, BrowserPlan, InnerSpec, LayersReport, RelayPlan};
use gleipnir::landlock::{self, LandlockPlan, Tier};
use gleipnir::validate::{Refusal, Rule};
use std::io::Read;
use std::os::fd::OwnedFd;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const HELPER: &str = env!("CARGO_BIN_EXE_drgnx");
const CANARY: &str = "glp-parent-canary-5b7e";

/// A test that cannot run on this machine says why and passes, but in the `agent-sandbox` stage (which sets the
/// variable) that is a failure: there, green means that the test ran.
fn skip(why: &str) {
    assert!(stig::var_os("DRGNX_TEST_SANDBOX_LANE").is_none(), "{why}");
    annall::err_line(why);
}

fn landlock_here(test: &str) -> bool {
    let abi = landlock::kernel_abi();
    if abi == 0 {
        skip(&format!("SKIP {test}: the kernel has no Landlock"));
    }
    abi > 0
}

fn fixture() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("glp-")
        .tempdir_in("/tmp")
        .unwrap()
}

/// A full-tier plan without bwrap: read everything, write only `dir`.
fn plan(dir: &Path) -> LandlockPlan {
    LandlockPlan {
        tier: Tier::Full,
        min_abi: 1,
        read_roots: vec!["/".into()],
        write_roots: vec![dir.to_owned()],
        dev_write_files: vec!["/dev/null".into()],
        unix_connect_roots: vec![],
        tcp_connect_ports: None,
        tcp_bind_ports: None,
    }
}

fn spec(dir: &Path) -> InnerSpec {
    let mut s = InnerSpec::new(plan(dir));
    s.env = vec![("PATH".into(), "/usr/bin:/bin".into())];
    s.chdir = Some(dir.to_owned());
    s
}

#[derive(Default)]
struct Opts {
    /// Spawn the helper as a process-group leader (`setpgid`), as draugr's `spawn` does.
    pgroup: bool,
    /// Spawn it as a session leader (`setsid` before exec).
    setsid: bool,
    /// Leave a non-CLOEXEC fd 7 open in the helper.
    canary_fd7: bool,
    /// An outer seccomp filter that makes this call fail with EPERM.
    deny: Option<libc::c_long>,
    /// Run the command directly, without the helper (a control).
    bare: bool,
    /// The browser's socketpair end, passed at fd 5 as the full tier passes it.
    hub: Option<OwnedFd>,
}

struct Outcome {
    status: Result<LayersReport, Refusal>,
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

/// Run the helper with `spec_fd` at 3 and a status pipe at 4, `cmd` after `--`. The process group (if the helper led
/// one) is killed once the helper's process is gone, so a relay left behind does not outlive the test.
fn run_fd(b2: &saman::Blocking, spec_fd: OwnedFd, cmd: &[&str], o: Opts) -> Outcome {
    let (rd, wr) = inner::status_pipe().unwrap();
    let (program, args): (&str, Vec<&str>) = if o.bare {
        (cmd[0], cmd[1..].to_vec())
    } else {
        (
            HELPER,
            ["sandbox-inner", "--spec-fd", "3", "--"]
                .into_iter()
                .chain(cmd.iter().copied())
                .collect(),
        )
    };
    let mut pass = vec![
        draugr::PassFd {
            fd: Arc::new(spec_fd),
            target: 3,
        },
        draugr::PassFd {
            fd: Arc::new(wr),
            target: 4,
        },
    ];
    if let Some(hub) = o.hub {
        pass.push(draugr::PassFd {
            fd: Arc::new(hub),
            target: 5,
        });
    }
    if o.canary_fd7 {
        // a descriptor the helper was not told about, open and not close-on-exec
        pass.push(draugr::PassFd {
            fd: Arc::new(OwnedFd::from(eitri::fs::open(b2, "/dev/null").unwrap())),
            target: 7,
        });
    }
    let spec = draugr::Spec {
        program: program.into(),
        args: args.into_iter().map(Into::into).collect(),
        env: vec![("GLP_PARENT_CANARY".into(), CANARY.into())],
        cwd: None,
        stdin_null: true,
        pass_fds: pass,
        new_session: o.setsid,
    };
    let opts = draugr::Opts {
        deny_syscall: o.deny,
        // a helper that makes its own session must not be spawned as a group leader
        inherit_group: !o.pgroup && !o.setsid,
        ..draugr::Opts::default()
    };
    let mut child = draugr::spawn_direct(b2, &spec, &opts).unwrap();
    drop(spec);
    let mut out = child.stdout.take().unwrap();
    let out = saman::spawn_thread("sandbox-inner-out", move |_b| {
        let mut s = String::new();
        annall::done(out.read_to_string(&mut s), "sandbox_inner");
        s
    })
    .unwrap();
    let err_buf = Arc::new(Mutex::new(String::new()));
    let mut err = child.stderr.take().unwrap();
    let eb = Arc::clone(&err_buf);
    // the reader says that stderr ended by dropping its sender: the tail is asked for after that, not on a clock
    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
    let err = saman::spawn_thread("sandbox-inner-err", move |_b| {
        let _done = done_tx;
        let mut chunk = [0u8; 4096];
        while let Ok(n @ 1..) = err.read(&mut chunk) {
            saman::lock(&eb).push_str(&String::from_utf8_lossy(&chunk[..n]));
        }
    })
    .unwrap();
    let tail = |d: Duration| {
        let _ended = saman::recv_timeout(b2, &done_rx, d);
        saman::lock(&err_buf).clone()
    };
    let status = inner::read_status(rd, &tail, Duration::from_secs(10));
    let code = child.wait().unwrap().code();
    if o.pgroup || o.setsid {
        // SAFETY: a signal to the process group our own child led.
        unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL) };
    }
    let stdout = saman::join(b2, out).unwrap();
    saman::join(b2, err).unwrap();
    let stderr = tail(Duration::ZERO);
    Outcome {
        status,
        code,
        stdout,
        stderr,
    }
}

fn run(b: &saman::Blocking, spec: &InnerSpec, cmd: &[&str], o: Opts) -> Outcome {
    run_fd(b, inner::spec_memfd(b, spec).unwrap(), cmd, o)
}

fn refusal(o: &Outcome) -> &Refusal {
    match &o.status {
        Err(r) => r,
        Ok(l) => panic!("the helper reported ok: {l:?}; stderr {}", o.stderr),
    }
}

#[test]
fn status_reports_layers() {
    saman::entry(|b| {
        if !landlock_here("status_reports_layers") {
            return;
        }
        let dir = fixture();
        let o = run(b, &spec(dir.path()), &["/usr/bin/pwd"], Opts::default());
        let l = o
            .status
            .as_ref()
            .unwrap_or_else(|r| panic!("{r}: {}", o.stderr));
        assert_eq!(
            l,
            &LayersReport {
                landlock_abi: landlock::effective_abi(landlock::kernel_abi(), None),
                landlock: "enforced".into(),
                seccomp: true,
                no_new_privs: true,
                new_session: false,
                relay: false,
                seatbelt: false,
                browser: false,
            }
        );
        assert_eq!(o.code, Some(0), "{}", o.stderr);
        assert_eq!(o.stdout.trim_end(), dir.path().to_str().unwrap(), "chdir");
    })
    .unwrap();
}

#[test]
fn env_is_exactly_the_specs() {
    saman::entry(|b| {
        if !landlock_here("env_is_exactly_the_specs") {
            return;
        }
        let dir = fixture();
        let mut s = spec(dir.path());
        s.env.push(("GLP_X".into(), "x y=z".into()));
        let o = run(
            b,
            &s,
            &["/usr/bin/cat", "/proc/self/environ"],
            Opts::default(),
        );
        assert_eq!(o.code, Some(0), "{}", o.stderr);
        assert_eq!(o.stdout, "PATH=/usr/bin:/bin\0GLP_X=x y=z\0");
        assert!(!o.stdout.contains(CANARY));
        // A bare name is searched in the spec's PATH, and only there.
        let o = run(b, &s, &["cat", "/proc/self/environ"], Opts::default());
        assert_eq!(o.code, Some(0), "{}", o.stderr);
        s.env = vec![("PATH".into(), "/nonexistent".into())];
        let o = run(b, &s, &["cat", "/proc/self/environ"], Opts::default());
        assert!(o.status.is_ok());
        assert_eq!(o.code, Some(inner::EXIT_NOT_FOUND), "{}", o.stderr);
    })
    .unwrap();
}

/// fd numbers above 2 that `ls -l /proc/self/fd` shows, except ls's own handle on that directory.
fn fds_above_2(listing: &str) -> Vec<u32> {
    listing
        .lines()
        .filter_map(|l| {
            let (left, target) = l.split_once(" -> ")?;
            let n: u32 = left.rsplit(' ').next()?.parse().ok()?;
            (n > 2 && !target.starts_with("/proc/")).then_some(n)
        })
        .collect()
}

#[test]
fn fds_above_2_are_closed() {
    saman::entry(|b| {
        if !landlock_here("fds_above_2_are_closed") {
            return;
        }
        let dir = fixture();
        let ls = ["/usr/bin/ls", "-l", "/proc/self/fd/"];
        let control = run(
            b,
            &spec(dir.path()),
            &ls,
            Opts {
                canary_fd7: true,
                bare: true,
                ..Opts::default()
            },
        );
        assert!(
            fds_above_2(&control.stdout).contains(&7),
            "control: fd 7 reaches a bare child: {}",
            control.stdout
        );
        let o = run(
            b,
            &spec(dir.path()),
            &ls,
            Opts {
                canary_fd7: true,
                ..Opts::default()
            },
        );
        assert_eq!(o.code, Some(0), "{}", o.stderr);
        assert_eq!(fds_above_2(&o.stdout), Vec::<u32>::new(), "{}", o.stdout);
    })
    .unwrap();
}

fn status_field(status: &str, name: &str) -> Option<u32> {
    status
        .lines()
        .find_map(|l| l.strip_prefix(name))
        .and_then(|v| v.trim().parse().ok())
}

#[test]
fn no_new_privs_and_seccomp_mode_2() {
    saman::entry(|b| {
        if !landlock_here("no_new_privs_and_seccomp_mode_2") {
            return;
        }
        let dir = fixture();
        let cat = ["/usr/bin/cat", "/proc/self/status"];
        let control = run(
            b,
            &spec(dir.path()),
            &cat,
            Opts {
                bare: true,
                ..Opts::default()
            },
        );
        let o = run(b, &spec(dir.path()), &cat, Opts::default());
        assert_eq!(o.code, Some(0), "{}", o.stderr);
        assert_eq!(status_field(&o.stdout, "NoNewPrivs:"), Some(1));
        assert_eq!(status_field(&o.stdout, "Seccomp:"), Some(2));
        // A container already runs under a filter of its own: the helper adds exactly one.
        let filters = |s: &str| status_field(s, "Seccomp_filters:").unwrap();
        assert_eq!(filters(&o.stdout), filters(&control.stdout) + 1);
    })
    .unwrap();
}

#[test]
fn below_min_abi_exits_125_with_status() {
    saman::entry(|b| {
        if !landlock_here("below_min_abi_exits_125_with_status") {
            return;
        }
        let dir = fixture();
        let marker = dir.path().join("marker");
        let mut s = spec(dir.path());
        s.landlock.min_abi = 99;
        let o = run(
            b,
            &s,
            &["/usr/bin/touch", marker.to_str().unwrap()],
            Opts::default(),
        );
        let r = refusal(&o);
        assert_eq!(r.rule, Rule::Setup);
        assert!(
            r.message.contains("Landlock") && r.message.contains("99"),
            "{}",
            r.message
        );
        assert_eq!(o.code, Some(inner::EXIT_SETUP));
        assert!(!eitri::fs::present(b, &marker), "nothing was exec'd");
    })
    .unwrap();
}

fn relay(script: &str, timeout_ms: u32) -> Option<RelayPlan> {
    Some(RelayPlan {
        argv: vec!["/bin/sh".into(), "-c".into(), script.into()],
        ready_timeout_ms: timeout_ms,
    })
}

#[test]
fn relay_ready_before_exec() {
    saman::entry(|b| {
        if !landlock_here("relay_ready_before_exec") {
            return;
        }
        let dir = fixture();
        let d = dir.path().to_str().unwrap();
        let mut s = spec(dir.path());
        s.relay = relay(
            &format!("sleep 0.3; : > {d}/relay-was-here; echo ready >&3; exec sleep 30"),
            5000,
        );
        let check = format!("test -e {d}/relay-was-here && echo after");
        let pg = || Opts {
            pgroup: true,
            ..Opts::default()
        };
        let o = run(b, &s, &["/bin/sh", "-c", &check], pg());
        assert!(o.status.as_ref().is_ok_and(|l| l.relay), "{}", o.stderr);
        assert_eq!(o.stdout, "after\n");
        // A relay that exits without `ready`, or is not ready in time: 125, and the program never runs.
        let marker = dir.path().join("marker");
        let touch = ["/usr/bin/touch", marker.to_str().unwrap()];
        for (script, timeout, why) in [
            ("exit 0", 5000, "exited before it was ready"),
            ("echo nope >&3; exec sleep 30", 5000, "not ready"),
            ("exec sleep 30", 300, "not ready within 300 ms"),
        ] {
            s.relay = relay(script, timeout);
            let o = run(b, &s, &touch, pg());
            let r = refusal(&o);
            assert!(r.message.contains(why), "{script}: {}", r.message);
            assert_eq!(o.code, Some(inner::EXIT_SETUP), "{script}");
            assert!(!eitri::fs::present(b, &marker), "{script}");
        }
    })
    .unwrap();
}

#[test]
fn an_unsealed_spec_is_refused() {
    saman::entry(|b| {
        if !landlock_here("an_unsealed_spec_is_refused") {
            return;
        }
        let dir = fixture();
        let fd = rustix::fs::memfd_create("unsealed", rustix::fs::MemfdFlags::CLOEXEC).unwrap();
        rustix::io::write(&fd, &serde_json::to_vec(&spec(dir.path())).unwrap()).unwrap();
        let o = run_fd(b, fd, &["/usr/bin/true"], Opts::default());
        assert!(
            refusal(&o).message.contains("sealed"),
            "{}",
            refusal(&o).message
        );
        assert_eq!(o.code, Some(inner::EXIT_SETUP));
    })
    .unwrap();
}

/// The session id of the process whose `/proc/PID/stat` is `stat`, and its pid.
fn pid_and_session(stat: &str) -> (u32, u32) {
    let (pid, rest) = stat.split_once(" (").unwrap();
    let fields: Vec<&str> = rest.rsplit_once(") ").unwrap().1.split(' ').collect();
    // state ppid pgrp session …
    (pid.parse().unwrap(), fields[3].parse().unwrap())
}

#[test]
fn reduced_starts_a_new_session() {
    saman::entry(|b| {
        if !landlock_here("reduced_starts_a_new_session") {
            return;
        }
        let dir = fixture();
        let mut s = spec(dir.path());
        s.new_session = true;
        let cat = ["/usr/bin/cat", "/proc/self/stat"];
        // The helper calls setsid itself; and a helper its spawner already made a session leader is accepted.
        for (o, how) in [
            (run(b, &s, &cat, Opts::default()), "plain"),
            (
                run(
                    b,
                    &s,
                    &cat,
                    Opts {
                        setsid: true,
                        ..Opts::default()
                    },
                ),
                "setsid",
            ),
        ] {
            assert!(
                o.status.as_ref().is_ok_and(|l| l.new_session),
                "{how}: {}",
                o.stderr
            );
            let (pid, sid) = pid_and_session(&o.stdout);
            assert_eq!(sid, pid, "{how}: getsid(0) == getpid()");
        }
        // A process-group leader cannot start a session: refused, never run without one.
        let o = run(
            b,
            &s,
            &cat,
            Opts {
                pgroup: true,
                ..Opts::default()
            },
        );
        assert!(
            refusal(&o).message.contains("new session"),
            "{}",
            refusal(&o).message
        );
        assert_eq!(o.code, Some(inner::EXIT_SETUP));
    })
    .unwrap();
}

/// A wrapper's outer filter makes one setup call fail: exit 125, `ok: false`, and the program never runs.
fn install_failure(b: &saman::Blocking, nr: libc::c_long, name: &str, want: &str) {
    if !landlock_here(name) {
        return;
    }
    let dir = fixture();
    let marker = dir.path().join("marker");
    let o = run(
        b,
        &spec(dir.path()),
        &["/usr/bin/touch", marker.to_str().unwrap()],
        Opts {
            deny: Some(nr),
            ..Opts::default()
        },
    );
    let r = refusal(&o);
    assert_eq!(r.rule, Rule::Setup);
    assert!(r.message.contains(want), "{}", r.message);
    assert_eq!(o.code, Some(inner::EXIT_SETUP));
    assert!(!eitri::fs::present(b, &marker));
}

#[test]
fn seccomp_install_failure_exits_125() {
    saman::entry(|b| {
        install_failure(
            b,
            libc::SYS_seccomp,
            "seccomp_install_failure_exits_125",
            "seccomp",
        );
    })
    .unwrap();
}

#[test]
fn landlock_restrict_failure_exits_125() {
    saman::entry(|b| {
        install_failure(
            b,
            libc::SYS_landlock_restrict_self,
            "landlock_restrict_failure_exits_125",
            "Landlock",
        );
    })
    .unwrap();
}

/// What the test's supervisor saw at a whole-tree spec's trace socket.
#[derive(Debug)]
enum AtSocket {
    /// No offer: only the test's own wake-up connected.
    Nothing,
    /// The listener came over the socket; every open it was notified of until the traced tree was gone.
    Traced {
        hello: gleipnir::trace::Hello,
        opens: Vec<gleipnir::trace::Open>,
    },
    /// The hello, answered `trace` with the read side already shut, so the fd could not arrive (the stream is held
    /// until the join).
    Shut {
        hello: String,
        _stream: std::os::unix::net::UnixStream,
    },
}

/// A supervisor for one offer at `sock`. `shut`: read the hello, shut the read side, then answer `trace`; otherwise
/// take the listener and answer every open until the traced tree is gone. Its result is taken with [`supervised`].
fn supervise(b2: &saman::Blocking, sock: &Path, shut: bool) -> std::thread::JoinHandle<AtSocket> {
    use gleipnir::trace as gt;
    use std::io::Write;
    let l = eitri::socket::listen_unix(b2, sock).unwrap();
    saman::spawn_thread("supervise", move |_b| {
        let Ok((s, _)) = l.accept() else {
            return AtSocket::Nothing;
        };
        if shut {
            let mut hello = Vec::new();
            let mut b = [0u8; 1];
            loop {
                match (&s).read(&mut b) {
                    Ok(1) if b[0] == b'\n' => break,
                    Ok(1) => hello.push(b[0]),
                    _ => return AtSocket::Nothing,
                }
            }
            s.shutdown(std::net::Shutdown::Read).unwrap();
            (&s).write_all(b"trace\n").unwrap();
            return AtSocket::Shut {
                hello: String::from_utf8_lossy(&hello).into_owned(),
                _stream: s,
            };
        }
        let Ok(offer) = gt::accept(s) else {
            return AtSocket::Nothing;
        };
        let hello = offer.hello.clone();
        match offer.trace() {
            Ok(gt::Handed::Listener(fd)) => {
                let (tx, rx) = std::sync::mpsc::channel();
                let listener = gt::listen(fd, gt::ListenOptions::default(), tx).unwrap();
                listener.join();
                AtSocket::Traced {
                    hello,
                    opens: rx.try_iter().collect(),
                }
            }
            other => panic!("the listener did not come over the socket: {other:?}"),
        }
    })
    .unwrap()
}

/// The supervisor's result once the helper is gone: a connection of our own wakes an `accept` the helper never
/// reached (it has exited, so it never will), and is then nothing.
fn supervised(b: &saman::Blocking, sock: &Path, h: std::thread::JoinHandle<AtSocket>) -> AtSocket {
    annall::done(
        eitri::socket::connect_unix(b, sock),
        "std::os::unix::net::UnixStream::connect",
    );
    saman::join(b, h).unwrap()
}

/// A whole-tree spec (pattern C, handshake: the helper offers and parks on the reply; nothing waits on time). The
/// listener is installed after Gleipnir's own layers, on the program's whole tree, and its fd reaches the supervisor:
/// one more filter than Gleipnir's, a child's open notified, none of the helper's own Landlock opens (`O_PATH`, before
/// the listener). A listener whose fd cannot reach the supervisor stops the setup: 125, and the program never runs.
#[test]
fn a_whole_tree_spec_hands_its_listener_over() {
    saman::entry(|b| {
        if !landlock_here("a_whole_tree_spec_hands_its_listener_over") {
            return;
        }
        let dir = fixture();
        let root = eitri::fs::canonicalize(b, dir.path()).unwrap();
        let marker = root.join("marker");
        eitri::fs::write(b, &marker, "seen\n").unwrap();
        let sock = root.join("trace.sock");
        let mut s = spec(&root);
        s.landlock.unix_connect_roots = vec![sock.clone()];
        s.trace_tree = Some(sock.clone());
        let status = ["/usr/bin/cat", "/proc/self/status"];
        let control = run(
            b,
            &s,
            &status,
            Opts {
                bare: true,
                ..Opts::default()
            },
        );
        let script = format!(
            "/usr/bin/cat {}; /usr/bin/cat /proc/self/status",
            marker.display()
        );
        let cmd = ["/bin/sh", "-c", script.as_str()];
        let h = supervise(b, &sock, false);
        let o = run(b, &s, &cmd, Opts::default());
        let seen = supervised(b, &sock, h);
        assert!(o.status.is_ok(), "{:?}: {}", o.status, o.stderr);
        assert_eq!(o.code, Some(0), "{}", o.stderr);
        let AtSocket::Traced { hello, opens } = seen else {
            panic!(
                "the listener never reached the supervisor: {seen:?}; stderr {}",
                o.stderr
            );
        };
        assert_eq!(hello.scope, gleipnir::trace::Scope::Tree);
        assert_eq!(hello.command, cmd.join(" "));
        assert!(
            opens
                .iter()
                .any(|p| p.full().as_deref() == Some(marker.as_path())),
            "the child's open of the marker was notified: {opens:?}"
        );
        let landlock_opens: Vec<_> = opens
            .iter()
            .filter(|p| {
                p.flags & libc::O_PATH as u64 != 0
                    && [Path::new("/"), root.as_path()].contains(&p.path.as_path())
            })
            .collect();
        assert_eq!(landlock_opens.len(), 0, "{landlock_opens:?}");
        let filters = |out: &str| status_field(out, "Seccomp_filters:").unwrap();
        assert_eq!(
            filters(&o.stdout),
            filters(&control.stdout) + 2,
            "Gleipnir's filter and the listener's"
        );
        assert_eq!(status_field(&o.stdout, "NoNewPrivs:"), Some(1));
        // The fd cannot arrive (the supervisor's read side is shut before it answers): setup fails, nothing runs.
        eitri::fs::remove_file(b, &sock).unwrap();
        let touched = root.join("touched");
        let h = supervise(b, &sock, true);
        let o = run(
            b,
            &s,
            &["/usr/bin/touch", touched.to_str().unwrap()],
            Opts::default(),
        );
        let seen = supervised(b, &sock, h);
        let AtSocket::Shut { hello, .. } = &seen else {
            panic!("the helper never offered: {seen:?}; stderr {}", o.stderr);
        };
        assert!(hello.contains(r#""scope":"tree""#), "{hello}");
        let r = refusal(&o);
        assert_eq!(r.rule, Rule::Setup);
        assert!(
            r.message.contains("trace:") && r.message.contains("did not reach the supervisor"),
            "{}",
            r.message
        );
        assert_eq!(o.code, Some(inner::EXIT_SETUP));
        assert!(!eitri::fs::present(b, &touched), "nothing was exec'd");
    })
    .unwrap();
}

/// The reduced run path end to end (ABI 9): a validated reduced spec, `reduced::inner_spec` and `prepare`, the
/// helper spawned as a session leader. The program writes its write root and nothing else, and reaches no TCP port.
#[test]
fn a_reduced_run_end_to_end() {
    saman::entry(|b| {
        let abi = landlock::kernel_abi();
        if abi < 9 {
            skip(&format!(
                "SKIP a_reduced_run_end_to_end: the kernel's Landlock ABI is {abi}, this needs 9"
            ));
            return;
        }
        use gleipnir::backend::linux::reduced;
        use gleipnir::{Layers, Net, Spec, Target};
        let dir = fixture();
        let root = eitri::fs::canonicalize(b, dir.path()).unwrap();
        for d in ["home", "w", "t", "out"] {
            eitri::fs::create_dir(b, root.join(d)).unwrap();
        }
        let ctx = gleipnir::validate::Context {
            home: root.join("home"),
            ..Default::default()
        };
        let s = Spec {
            read: vec![],
            write: vec![root.join("w")],
            hide: vec![],
            sockets: vec![],
            binds: vec![],
            home: None,
            run: None,
            env: vec![("PATH".into(), "/usr/bin".into())],
            chdir: root.join("w"),
            net: Net::Shared,
            tmp: Some(root.join("t")),
            layers: Layers::for_target(Target::LinuxReduced),
            extra_tcp_ports: vec![],
            rlimits: None,
            private: None,
            trace: Default::default(),
            browser: None,
        };
        let valid = gleipnir::validate::validate(b, s, &ctx, Target::LinuxReduced).unwrap();
        let inner = reduced::inner_spec(&valid, Path::new(HELPER), &["relay".into()]).unwrap();
        let out = root.join("out");
        // A listener made outside: unconfined, the connect would complete (the backlog takes it).
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let script = format!(
            "echo in > f && pwd && (echo x > {o}/f) 2>/dev/null || echo out-refused; \
         (exec 3<>/dev/tcp/127.0.0.1/{p}) 2>/dev/null || echo tcp-refused",
            o = out.display(),
            p = listener.local_addr().unwrap().port()
        );
        let run = reduced::prepare(
            b,
            &inner,
            Path::new(HELPER),
            &["sandbox-inner".into()],
            &["/bin/bash".into(), "-c".into(), script],
        )
        .unwrap();
        assert_eq!(run.fds.len(), 2);
        let mut fds = run.fds.into_iter();
        let (spec_fd, _) = fds.next().unwrap();
        // The prepared argv is what run_fd passes; run it the way Task 13 will (setsid before exec).
        let args: Vec<String> = run
            .args
            .iter()
            .map(|a| a.to_str().unwrap().to_owned())
            .collect();
        assert_eq!(&args[..4], ["sandbox-inner", "--spec-fd", "3", "--"]);
        let cmd: Vec<&str> = args[4..].iter().map(String::as_str).collect();
        drop((fds, run.status));
        let o = run_fd(
            b,
            spec_fd,
            &cmd,
            Opts {
                setsid: true,
                ..Opts::default()
            },
        );
        let l = o
            .status
            .as_ref()
            .unwrap_or_else(|r| panic!("{r}: {}", o.stderr));
        assert_eq!((l.landlock_abi, l.new_session, l.relay), (9, true, false));
        assert_eq!(o.code, Some(0), "{}", o.stderr);
        assert_eq!(
            o.stdout,
            format!("{}\nout-refused\ntcp-refused\n", root.join("w").display())
        );
        assert_eq!(
            eitri::fs::read_to_string(b, root.join("w/f")).unwrap(),
            "in\n"
        );
        assert!(!eitri::fs::present(b, out.join("f")));
    })
    .unwrap();
}

fn abi9_here(test: &str) -> bool {
    let abi = landlock::kernel_abi();
    if abi < 9 {
        skip(&format!(
            "SKIP {test}: the kernel's Landlock ABI is {abi}, the browser needs 9"
        ));
    }
    abi >= 9
}

/// A socketpair: (the hub's end, the browser host's end).
fn hub_pair() -> (std::os::unix::net::UnixStream, OwnedFd) {
    let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
    (ours, theirs.into())
}

/// The browser host's plan for a run without bwrap: `argv`, its own dir `dir/own`, the browser layer with `extra`
/// as more read roots.
fn browser(
    dir: &Path,
    argv: &[&str],
    timeout_ms: u32,
    extra: Vec<std::path::PathBuf>,
) -> BrowserPlan {
    let own = dir.join("own");
    BrowserPlan {
        hub_fd: 5,
        argv: argv.iter().map(|a| a.to_string()).collect(),
        env: vec![
            (stig::HOME_VAR.into(), own.to_str().unwrap().into()),
            ("PATH".into(), "/usr/bin:/bin".into()),
        ],
        own_dir: own.clone(),
        landlock: landlock::browser_plan(&gleipnir::BrowserInputs {
            tier: Tier::Full,
            program_dir: "/usr/bin".into(),
            own_dir: own,
            helper: HELPER.into(),
            extra_read: extra,
            web_port: 3130,
            local_ports: vec![],
        }),
        ready_timeout_ms: timeout_ms,
    }
}

/// The browser host is forked under its layer and ready before the program runs: it holds the hub's end at fd 3
/// (a socket: what it writes reaches the hub's end), writes in its own dir (made by the helper), and says `ready` on
/// fd 4; the status reports it. A host that exits first, says something else or is late fails the run (125), and the
/// program never runs.
#[test]
fn a_browser_host_is_ready_before_exec() {
    saman::entry(|b| {
    if !abi9_here("a_browser_host_is_ready_before_exec") {
        return;
    }
    let dir = fixture();
    let d = dir.path().to_str().unwrap();
    let host = "test -S /proc/self/fd/3 && printf hello >&3 && : > $HOME/host-was-here && echo ready >&4; \
                exec sleep 30";
    let mut s = spec(dir.path());
    s.browser = Some(browser(dir.path(), &["/bin/sh", "-c", host], 5000, vec![]));
    let check = format!("test -e {d}/own/host-was-here && echo after");
    let (mut ours, theirs) = hub_pair();
    let o = run(b,
        &s,
        &["/bin/sh", "-c", &check],
        Opts {
            pgroup: true,
            hub: Some(theirs),
            ..Opts::default()
        },
    );
    let l = o
        .status
        .as_ref()
        .unwrap_or_else(|r| panic!("{r}: {}", o.stderr));
    assert!(l.browser, "{l:?}");
    assert_eq!(o.stdout, "after\n", "{}", o.stderr);
    let mut hello = [0u8; 5];
    ours.read_exact(&mut hello).unwrap();
    assert_eq!(&hello, b"hello");
    // The status of a run that asked for the browser is read with it required; a v1 spec with one is refused.
    let marker = dir.path().join("marker");
    let touch = ["/usr/bin/touch", marker.to_str().unwrap()];
    for (script, timeout, why) in [
        (
            "exit 0",
            5000,
            "the browser host exited before it was ready",
        ),
        ("echo nope >&4; exec sleep 30", 5000, "not ready"),
        ("exec sleep 30", 300, "not ready within 300 ms"),
    ] {
        s.browser = Some(browser(
            dir.path(),
            &["/bin/sh", "-c", script],
            timeout,
            vec![],
        ));
        let o = run(b,
            &s,
            &touch,
            Opts {
                pgroup: true,
                hub: Some(hub_pair().1),
                ..Opts::default()
            },
        );
        let r = refusal(&o);
        assert!(r.message.contains(why), "{script}: {}", r.message);
        assert_eq!(o.code, Some(inner::EXIT_SETUP), "{script}");
        assert!(!eitri::fs::present(b, &marker), "{script}");
    }
    let mut v1 = s.clone();
    v1.version = inner::VERSION_V1;
    let o = run(b,
        &v1,
        &touch,
        Opts {
            hub: Some(hub_pair().1),
            ..Opts::default()
        },
    );
    assert!(
        refusal(&o).message.contains("version 2"),
        "{}",
        refusal(&o).message
    );
    // No hub end at fd 5: refused, nothing run.
    s.browser = Some(browser(dir.path(), &["/bin/sh", "-c", host], 5000, vec![]));
    let o = run(b, &s, &touch, Opts::default());
    assert!(
        refusal(&o).message.contains("fd 5"),
        "{}",
        refusal(&o).message
    );
    assert!(!eitri::fs::present(b, &marker));
}).unwrap();
}

/// The browser host runs under its own Landlock layer from its first instruction: the escape probe, run as the
/// host, cannot connect to the session's `hub.sock` (the agent can) or create a file in the agent's write root, and
/// can create one in its own dir; then it says `ready` and the agent's command runs.
#[test]
#[ignore = "the sandbox lane: gleipnir-probe next to drgnx, and Landlock ABI 9"]
fn a_browser_child_is_layered_before_it_runs() {
    saman::entry(|b2| {
    if !abi9_here("a_browser_child_is_layered_before_it_runs") {
        return;
    }
    let probe = Path::new(HELPER).with_file_name("gleipnir-probe");
    assert!(
        eitri::fs::present(b2, &probe),
        "build gleipnir-probe first: {}",
        probe.display()
    );
    let dir = fixture();
    let run_dir = dir.path().join("run");
    eitri::fs::create_dir(b2, &run_dir).unwrap();
    let sock = run_dir.join("hub.sock");
    let _listener = eitri::socket::listen_unix(b2, &sock).unwrap();
    let mut s = spec(dir.path());
    s.landlock.unix_connect_roots = vec![run_dir.clone()];
    let script = format!(
        "{p} connect-unix {sock} --and create {w}/agent-file --and create {w}/own/x >&2; echo ready >&4",
        p = probe.display(),
        sock = sock.display(),
        w = dir.path().display(),
    );
    s.browser = Some(browser(
        dir.path(),
        &["/bin/sh", "-c", &script],
        5000,
        vec![probe.parent().unwrap().to_owned()],
    ));
    let agent = format!(
        "{p} connect-unix {sock}",
        p = probe.display(),
        sock = sock.display()
    );
    let o = run(b2,
        &s,
        &["/bin/sh", "-c", &agent],
        Opts {
            pgroup: true,
            hub: Some(hub_pair().1),
            ..Opts::default()
        },
    );
    let l = o
        .status
        .as_ref()
        .unwrap_or_else(|r| panic!("{r}: {}", o.stderr));
    assert!(l.browser && l.landlock_abi >= 9, "{l:?}");
    let results = |text: &str| -> Vec<(String, String)> {
        text.lines()
            .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
            .map(|v| {
                (
                    v["probe"].as_str().unwrap_or("").to_owned(),
                    v["result"].as_str().unwrap_or("").to_owned(),
                )
            })
            .collect()
    };
    let browser_lines = results(&o.stderr);
    let want = [
        ("connect-unix", "blocked"),
        ("create", "blocked"),
        ("create", "reached"),
    ]
    .map(|(a, b)| (a.to_owned(), b.to_owned()));
    assert_eq!(browser_lines, want, "{}", o.stderr);
    assert_eq!(
        results(&o.stdout),
        [("connect-unix".to_owned(), "reached".to_owned())],
        "control: the agent reaches hub.sock"
    );
    assert!(!eitri::fs::present(b2, dir.path().join("agent-file")));
}).unwrap();
}

/// What the helper puts on its program: `RLIMIT_CORE` one byte (always) and each cap named, soft and hard alike.
fn caps(dir: &Path, r: gleipnir::Rlimits) -> InnerSpec {
    let mut s = spec(dir);
    s.rlimits = Some(r);
    s
}

#[test]
fn rlimits_are_set_before_the_exec_soft_and_hard() {
    saman::entry(|b| {
        if !landlock_here("rlimits_are_set_before_the_exec_soft_and_hard") {
            return;
        }
        let dir = fixture();
        let s = caps(
            dir.path(),
            gleipnir::Rlimits {
                address_space: Some(256 << 20),
                data: Some(128 << 20),
                cpu_seconds: Some(30),
                open_files: Some(64),
                file_size: None,
            },
        );
        let o = run(
            b,
            &s,
            &[
                "/bin/sh",
                "-c",
                "for o in v d t n; do echo $o $(ulimit -S$o) $(ulimit -H$o); done; grep 'Max core file size' /proc/self/limits | tr -s ' ' | cut -d' ' -f1-7",
            ],
            Opts::default(),
        );
        assert_eq!(o.code, Some(0), "{}", o.stderr);
        // ulimit -v and -d are in KiB; the core limit is one byte (not 0: a piped `core_pattern` ignores 0), which
        // `ulimit -c` would round down to 0 blocks, so the kernel's own table says it
        assert_eq!(
            o.stdout,
            "v 262144 262144\nd 131072 131072\nt 30 30\nn 64 64\nMax core file size 1 1 bytes\n",
            "{}",
            o.stderr
        );
        // with a field left out, no cap of that kind (the host's own, and not the cap's)
        let s = caps(
            dir.path(),
            gleipnir::Rlimits {
                cpu_seconds: Some(30),
                ..Default::default()
            },
        );
        let o = run(
            b,
            &s,
            &[
                "/bin/sh",
                "-c",
                "echo $(ulimit -St) $(ulimit -Sv); grep 'Max core file size' /proc/self/limits | tr -s ' ' | cut -d' ' -f1-7",
            ],
            Opts::default(),
        );
        assert_eq!(o.code, Some(0), "{}", o.stderr);
        let lines: Vec<&str> = o.stdout.lines().collect();
        let words: Vec<&str> = lines[0].split_whitespace().collect();
        assert_eq!(words[0], "30", "{}", o.stdout);
        assert_ne!(words[1], "128", "no address-space cap was named");
        assert_eq!(lines[1], "Max core file size 1 1 bytes", "{}", o.stdout);
        // and with no caps named at all: the core limit is the helper's own, always
        let o = run(
            b,
            &spec(dir.path()),
            &[
                "/bin/sh",
                "-c",
                "grep 'Max core file size' /proc/self/limits | tr -s ' ' | cut -d' ' -f1-7",
            ],
            Opts::default(),
        );
        assert_eq!(o.code, Some(0), "{}", o.stderr);
        assert_eq!(o.stdout, "Max core file size 1 1 bytes\n", "{}", o.stderr);
    })
    .unwrap();
}

/// 300 MB held by `tail` is fine without a cap and stopped (an allocation failure, `tail` fails) under a 128 MiB cap.
#[test]
fn a_program_over_its_address_space_cap_is_stopped() {
    saman::entry(|b| {
        if !landlock_here("a_program_over_its_address_space_cap_is_stopped") {
            return;
        }
        let hog = [
            "/bin/sh",
            "-c",
            "head -c 300000000 /dev/zero | tail -c 300000000 >/dev/null",
        ];
        let dir = fixture();
        let free = run(b, &spec(dir.path()), &hog, Opts::default());
        assert_eq!(free.code, Some(0), "control: {}", free.stderr);
        let capped = run(
            b,
            &caps(
                dir.path(),
                gleipnir::Rlimits {
                    address_space: Some(128 << 20),
                    ..Default::default()
                },
            ),
            &hog,
            Opts::default(),
        );
        assert!(capped.status.is_ok(), "{}", capped.stderr);
        assert_eq!(
            capped.code,
            Some(1),
            "tail fails its allocation: {}",
            capped.stderr
        );
    })
    .unwrap();
}

/// A program that burns CPU past its cap is killed by the kernel (`SIGXCPU`: no exit code); the run ends by itself
/// after a second of CPU, and nothing here reads a clock.
#[test]
fn a_program_past_its_cpu_cap_is_killed() {
    saman::entry(|b| {
        if !landlock_here("a_program_past_its_cpu_cap_is_killed") {
            return;
        }
        let dir = fixture();
        let o = run(
            b,
            &caps(
                dir.path(),
                gleipnir::Rlimits {
                    cpu_seconds: Some(1),
                    ..Default::default()
                },
            ),
            &["/bin/sh", "-c", "while :; do :; done"],
            Opts::default(),
        );
        assert!(o.status.is_ok(), "{}", o.stderr);
        assert_eq!(o.code, None, "killed by a signal: {}", o.stderr);
    })
    .unwrap();
}

#[test]
fn a_cap_the_kernel_refuses_is_a_setup_failure_and_the_program_never_runs() {
    saman::entry(|b| {
        if !landlock_here("a_cap_the_kernel_refuses_is_a_setup_failure_and_the_program_never_runs")
        {
            return;
        }
        let dir = fixture();
        // RLIMIT_NOFILE above the system's fs.nr_open cannot be set: the helper exits 125 before the exec
        let o = run(
            b,
            &caps(
                dir.path(),
                gleipnir::Rlimits {
                    open_files: Some(u64::MAX >> 1),
                    ..Default::default()
                },
            ),
            &["/bin/echo", "ran"],
            Opts::default(),
        );
        assert_eq!(o.code, Some(inner::EXIT_SETUP), "{}", o.stderr);
        assert!(!o.stdout.contains("ran"));
    })
    .unwrap();
}
