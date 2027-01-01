//! The starts that only Linux can show: a seccomp filter, a death signal and `/proc`.

use super::*;

/// GL-T6-1: another thread closes a held number that is a target; std's exec-report socket may take it, and the
/// child's `dup2` onto it must not make a failed exec look like a start: the child stops (`EBUSY`), the spawn is
/// tried again, and the exec failure is then reported as it is.
///
/// Fd numbers are the process's: under `cargo test` the other tests' threads open files meanwhile and can take the
/// numbers this test frees before std's report pipe does, so the guard never fires (the escape lane, 2026-11-22).
/// The test therefore runs itself again as the only test of a process of its own (nextest gives each test one).
#[test]
fn a_failed_exec_is_reported_when_a_held_number_was_closed() {
    saman::block_on_current(async {
        const NAME: &str =
            "spawn::tests::linux::a_failed_exec_is_reported_when_a_held_number_was_closed";
        if stig::var_os("DRAUGR_TEST_ALONE").is_none() {
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", NAME, "--test-threads", "1", "--nocapture"])
                .env("DRAUGR_TEST_ALONE", "1")
                .output()
                .unwrap();
            let text = format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            assert!(out.status.success(), "the test alone failed:\n{text}");
            assert!(
                text.contains("1 passed"),
                "the test alone did not run:\n{text}"
            );
            return;
        }
        let (_r, w) = pipe();
        let w = Arc::new(w);
        let mut spec = sh("exit 0", true);
        spec.program = "/nonexistent/glp-no-such-program".into();
        // targets 3..=40, every filler gone: std opens /dev/null, two pipes for stdout and stderr, then its report pipe,
        // on the lowest free numbers (the test process holds most of 3..22), so the report pipe's write end (the
        // child's) lands on a target
        spec.pass_fds = (3..=40).map(|t| pass(&w, t)).collect();
        let before = GUARD_RETRIES.load(std::sync::atomic::Ordering::Relaxed);
        // the forking start (a seccomp filter asks for it): the other start has no report socket to guard
        let forking = Opts {
            deny_syscall: Some(libc::SYS_uname),
            ..Opts::default()
        };
        let err = saman::spawn_blocking("forking-start", move |b| {
            start_with(b, spec, &forking, |moved| {
                moved.held.retain(|f| f.as_raw_fd() > 40)
            })
        })
        .await
        .expect("the start thread ran")
        .err()
        .expect("a failed exec is an error");
        // the guard stopped the first try (EBUSY), the second try held the numbers again and std reported the exec
        assert!(
            GUARD_RETRIES.load(std::sync::atomic::Ordering::Relaxed) > before,
            "the guard never fired"
        );
        assert_eq!(err.raw_os_error(), Some(libc::ENOENT), "{err}");
    })
}

// Linux only, as the next test.
#[test]
fn a_direct_start_outlives_its_callers_thread() {
    saman::entry(|b| {
        let args = [
            "--pdeathsig",
            "KILL",
            "--",
            "/bin/sh",
            "-c",
            "echo ready; sleep 1",
        ];
        let spec = Spec {
            program: "/usr/bin/setpriv".into(),
            args: args.map(OsString::from).to_vec(),
            ..sh("", false)
        };
        let short = saman::spawn_thread("short", move |b| {
            let mut child = spawn_direct(b, &spec, &Opts::default()).unwrap();
            // the death signal is set once the program speaks
            let mut line = String::new();
            let out = child.stdout.take().unwrap();
            std::io::BufRead::read_line(&mut std::io::BufReader::new(out), &mut line).unwrap();
            assert_eq!(line, "ready\n");
            child
        })
        .unwrap();
        let mut child = saman::join(b, short).unwrap();
        let status = child.wait().unwrap();
        assert!(status.success(), "{status:?}");
    })
    .unwrap();
}

// Linux only: PR_SET_PDEATHSIG is a Linux prctl (Android: the same kernel, but the test needs util-linux's
// setpriv, which Android lacks).
#[test]
fn pinned_spawn_survives_its_callers_thread() {
    use tokio::io::AsyncWriteExt;
    // The runtime reports each thread that retires (its tid, from the thread itself).
    let (stopped_tx, mut stopped) = tokio::sync::mpsc::unbounded_channel();
    let rt = saman::Executor::tuned(1, |b| {
        b.thread_keep_alive(Duration::from_millis(100))
            .on_thread_stop(move || {
                // a closed channel means the test ended first
                stopped_tx
                    .send(unsafe { libc::gettid() })
                    .unwrap_or_default();
            });
    })
    .unwrap();
    rt.block_on(async {
        let spec = Spec {
            program: "/usr/bin/setpriv".into(),
            args: [
                "--pdeathsig",
                "KILL",
                "--",
                "/bin/sh",
                "-c",
                "read x; echo alive",
            ]
            .map(OsString::from)
            .to_vec(),
            ..sh("", false)
        };
        let mut child = saman::spawn_blocking("pinned-spawn", |_| {
            Handle::current().block_on(spawn_pinned(spec))
        })
        .await
        .unwrap()
        .unwrap();
        // The blocking thread retires after 100 ms idle; a child forked there would get SIGKILL as the thread
        // exits. Wait for the retirement itself: the runtime says it is stopping, and its /proc entry goes after
        // the kernel has sent the signals of its exit. (The deadline only bounds a failure.)
        let tid = stund::real::timeout(Duration::from_secs(30), stopped.recv())
            .await
            .expect("the blocking thread retired within 30 s")
            .expect("the runtime is running");
        let entry = format!("/proc/self/task/{tid}");
        stund::real::timeout(Duration::from_secs(30), async {
            while eitri::fs::present_async(&std::path::Path::new(&entry)).await {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the retired thread exited within 30 s");
        // Alive now means alive for good: the child answers, and a SIGKILL sent before this would have ended it.
        let mut stdin = child.take_stdin().unwrap();
        stdin.write_all(b"\n").await.unwrap();
        let mut lines = BufReader::new(child.take_stdout().unwrap()).lines();
        let said = lines.next_line().await.unwrap();
        if said.is_none() {
            unsafe { libc::kill(-child.id(), libc::SIGKILL) };
        }
        assert_eq!(
            said.as_deref(),
            Some("alive"),
            "the child died with its caller's thread"
        );
        assert!(child.wait().await.unwrap().unwrap().success());
    });
}
