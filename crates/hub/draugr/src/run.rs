//! A child run to its end by a caller that has no runtime of its own (a build script, a command line, a test): the
//! blocking form of [`crate::spawn`] that keeps stdout.

use std::io;
use std::process::ExitStatus;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::spawn::{Spec, spawn};

/// A word that a run is not wanted any more, the same for each clone: [`run_until`] ends the child's process group at
/// once, and starts no child after it.
#[derive(Clone, Debug, Default)]
pub struct Stop(std::sync::Arc<tokio::sync::watch::Sender<bool>>);

impl Stop {
    pub fn stop(&self) {
        self.0.send_replace(true);
    }

    pub fn is_stopped(&self) -> bool {
        *self.0.borrow()
    }

    async fn stopped(&self) {
        // the sender is this value's own: the wait ends by a stop alone
        let mut seen = self.0.subscribe();
        if seen.wait_for(|stop| *stop).await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

fn stopped_error() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "the run was stopped")
}

/// [`run`] that STOP ends from another thread: [`io::ErrorKind::Interrupted`] then.
#[track_caller]
pub fn run_until(
    b: &saman::Blocking,
    spec: Spec,
    deadline: Duration,
    stop: &Stop,
) -> io::Result<Output> {
    saman::plane::check("draugr::run");
    let stop = stop.clone();
    saman::apart(b, "draugr-run", async move {
        run_stoppable(spec, Vec::new(), deadline, &stop).await
    })
    .map_err(io::Error::other)?
}

/// What a child printed and how it ended.
#[derive(Debug)]
pub struct Output {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    /// The tail of its stderr ([`crate::spawn::STDERR_TAIL_CHARS`] characters), as bytes.
    pub stderr: Vec<u8>,
}

impl Output {
    /// The stderr tail as text (invalid UTF-8 replaced).
    pub fn stderr_text(&self) -> String {
        String::from_utf8_lossy(&self.stderr).into_owned()
    }
}

/// Start SPEC and wait for it on this thread: its stdout is read to the end, and once DEADLINE has passed on the
/// installed clock its whole process group is killed. The thread blocks, so the caller shows the [`saman::Blocking`]
/// token; an async caller awaits [`run_async`]. [`io::ErrorKind::TimedOut`] when the deadline passed before the child
/// closed its stdout. A call on a control-plane thread is a fault that names the caller's line (`saman::plane::check`).
#[track_caller]
pub fn run(b: &saman::Blocking, spec: Spec, deadline: Duration) -> io::Result<Output> {
    run_with_input(b, spec, Vec::new(), deadline)
}

/// [`run`] with a bound that only catches a hang: WINDOW is how long the child's process group may make no progress (no
/// CPU time and no bytes read or written, [`crate::progress::group_work`]). A window that ends with the group having
/// worked is not an end: the one deadline is armed again for another window, so a slow child that works is never
/// killed, however long it takes (the caller's own time box is the absolute bound). A window with no work kills the
/// group: [`io::ErrorKind::TimedOut`]. Where progress cannot be read the first window's end kills, as [`run`] does.
#[track_caller]
pub fn run_supervised(b: &saman::Blocking, spec: Spec, window: Duration) -> io::Result<Output> {
    run_supervised_with_input(b, spec, Vec::new(), window)
}

/// [`run_supervised`] with INPUT written to the child's stdin (as [`run_with_input`] does).
#[track_caller]
pub fn run_supervised_with_input(
    b: &saman::Blocking,
    spec: Spec,
    input: Vec<u8>,
    window: Duration,
) -> io::Result<Output> {
    saman::plane::check("draugr::run_supervised");
    saman::apart(b, "draugr-run", run_supervised_async(spec, input, window))
        .map_err(io::Error::other)?
}

async fn run_supervised_async(spec: Spec, input: Vec<u8>, window: Duration) -> io::Result<Output> {
    // the child is alone in its group at its start: only a window that ends reads the list of all processes
    let first = |pgid| saman::block_in_place(|b| crate::progress::leader_work(b, pgid));
    let work = |pgid| saman::block_in_place(|b| crate::progress::group_work(b, pgid));
    supervised(spec, input, window, (first, work)).await
}

/// The supervised run, with FIRST and WORK as the measure of what the child's group has done, at its start and at the end of
/// a window: a test steps them, so that what a window's end does never depends on how much of the CPU a child got.
async fn supervised(
    spec: Spec,
    input: Vec<u8>,
    window: Duration,
    (first, work): (impl FnOnce(i32) -> Option<u64>, impl Fn(i32) -> Option<u64>),
) -> io::Result<Output> {
    let mut child = spawn(spec).await?;
    let pgid = child.id();
    let mut stdout = child.take_stdout();
    let mut stdin = child.take_stdin();
    let write = async {
        if let Some(mut pipe) = stdin.take() {
            match pipe.write_all(&input).await {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::BrokenPipe => {}
                Err(e) => return Err(e),
            }
        }
        Ok::<_, io::Error>(())
    };
    let read = async {
        let mut bytes = Vec::new();
        if let Some(out) = stdout.as_mut() {
            out.read_to_end(&mut bytes).await?;
        }
        Ok::<_, io::Error>(bytes)
    };
    let mut read = Box::pin(async { tokio::join!(write, read) });
    let mut seen = first(pgid);
    let (written, bytes) = loop {
        match stund::within(window, &mut read).await {
            Ok(done) => break done,
            Err(over) => {
                // timer: a hung process gives no event, so this one deadline is a look at its group's work, armed again
                // while the group works (never a repeating tick)
                let now = work(pgid);
                if now.is_some() && now != seen {
                    seen = now;
                    continue;
                }
                child.wait_deadline(Duration::ZERO).await?;
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!(
                        "the child made no progress for {} s: {over}",
                        window.as_secs()
                    ),
                ));
            }
        }
    };
    written?;
    let status = child
        .wait_deadline(window)
        .await?
        .ok_or_else(|| io::Error::other("the child was already waited for"))?;
    Ok(Output {
        status,
        stdout: bytes?,
        stderr: child.stderr_tail().into_bytes(),
    })
}

/// [`run`] for an async caller: the child is awaited on the caller's runtime, and no thread waits.
pub async fn run_async(spec: Spec, deadline: Duration) -> io::Result<Output> {
    run_with_input_async(spec, Vec::new(), deadline).await
}

/// [`run`] with INPUT written to the child's stdin (closed after it; SPEC must not have `stdin_null`, or INPUT is
/// dropped). A child that stops reading early (git failing on its arguments) is not an error here: its status says so.
/// The run is [`run_with_input_async`] on a thread and a runtime of its own (`saman::apart`), so it runs under any
/// caller, one inside a `block_on` too.
#[track_caller]
pub fn run_with_input(
    b: &saman::Blocking,
    spec: Spec,
    input: Vec<u8>,
    deadline: Duration,
) -> io::Result<Output> {
    saman::plane::check("draugr::run");
    saman::apart(b, "draugr-run", run_with_input_async(spec, input, deadline))
        .map_err(io::Error::other)?
}

/// [`run_with_input`] for an async caller.
pub async fn run_with_input_async(
    spec: Spec,
    input: Vec<u8>,
    deadline: Duration,
) -> io::Result<Output> {
    run_stoppable(spec, input, deadline, &Stop::default()).await
}

async fn run_stoppable(
    spec: Spec,
    input: Vec<u8>,
    deadline: Duration,
    stop: &Stop,
) -> io::Result<Output> {
    if stop.is_stopped() {
        return Err(stopped_error());
    }
    {
        let mut child = spawn(spec).await?;
        let mut stdout = child.take_stdout();
        let mut stdin = child.take_stdin();
        let write = async {
            if let Some(mut pipe) = stdin.take() {
                match pipe.write_all(&input).await {
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::BrokenPipe => {}
                    Err(e) => return Err(e),
                }
            }
            Ok::<_, io::Error>(())
        };
        let read = async {
            let mut bytes = Vec::new();
            if let Some(out) = stdout.as_mut() {
                out.read_to_end(&mut bytes).await?;
            }
            Ok::<_, io::Error>(bytes)
        };
        // the window is spent by the time this wait ran: a host that froze the process does not end the child's run
        let joined = tokio::select! {
            joined = stund::within(deadline, async { tokio::join!(write, read) }) => joined,
            () = stop.stopped() => {
                // the child's group is ended and reaped
                child.wait_deadline(Duration::ZERO).await?;
                return Err(stopped_error());
            }
        };
        let (written, bytes) = match joined {
            Ok(done) => done,
            Err(over) => {
                // the child's group is ended and reaped; its stdout never closed in time
                child.wait_deadline(Duration::ZERO).await?;
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("the child did not finish in time: {over}"),
                ));
            }
        };
        written?;
        let status = child
            .wait_deadline(deadline)
            .await?
            .ok_or_else(|| io::Error::other("the child was already waited for"))?;
        Ok(Output {
            status,
            stdout: bytes?,
            stderr: child.stderr_tail().into_bytes(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sh(script: &str) -> Spec {
        Spec {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), script.into()],
            env: crate::env::build(&["PATH"], &[], &[]),
            cwd: None,
            stdin_null: true,
            pass_fds: vec![],
            new_session: false,
        }
    }

    /// A real run whose child ends in its window: the child's own files are read at its start, and the list of every process
    /// is not.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn a_real_run_that_ends_in_its_window_reads_no_list_of_processes() {
        saman::entry(|b| {
            // the child leads its group: its pid is the group's id
            let out = run_supervised(b, sh("echo $$"), Duration::from_secs(600)).unwrap();
            let pgid: i32 = String::from_utf8_lossy(&out.stdout).trim().parse().unwrap();
            let read = saman::lock(&crate::progress::GROUPS_READ).clone();
            assert!(
                !read.contains(&pgid),
                "the list of processes was read: {read:?}"
            );
        })
        .unwrap();
    }

    // Linux only: PR_SET_PDEATHSIG (what bwrap's `--die-with-parent` sets) fires when the thread that started the
    // child ends, and a runtime ends a thread of its pool that is idle.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_run_that_outlives_the_threads_of_the_pool_ends_by_itself() {
        let rt = saman::Executor::tuned(1, |b| {
            b.thread_keep_alive(Duration::from_millis(100));
        })
        .unwrap();
        let args = [
            "--pdeathsig",
            "KILL",
            "--",
            "/bin/sh",
            "-c",
            "sleep 1; echo alive",
        ];
        let spec = Spec {
            program: "/usr/bin/setpriv".into(),
            args: args.map(Into::into).to_vec(),
            ..sh("")
        };
        let out = rt
            .block_on(run_async(spec, Duration::from_secs(60)))
            .unwrap();
        assert!(out.status.success(), "{:?}", out.status);
        assert_eq!(out.stdout, b"alive\n");
    }

    // [D] a wait on a control-plane thread is a fault of whoever asks for the run: the fault names that line, not this file's
    #[test]
    fn a_run_on_a_control_plane_thread_names_the_line_that_asked_for_it() {
        type Run = fn(&saman::Blocking);
        const LIMIT: Duration = Duration::from_secs(30);
        static AT: std::sync::Mutex<(String, u32)> = std::sync::Mutex::new((String::new(), 0));
        // each on its own line: the line of the call is the answer
        let runs: [(u32, Run); 4] = [
            (line!(), |b| drop(run(b, sh("true"), LIMIT))),
            (line!(), |b| {
                drop(run_with_input(b, sh("true"), vec![], LIMIT))
            }),
            (line!(), |b| drop(run_supervised(b, sh("true"), LIMIT))),
            (line!(), |b| {
                drop(run_supervised_with_input(b, sh("true"), vec![], LIMIT))
            }),
        ];
        saman::plane::strict(true);
        std::panic::set_hook(Box::new(|p| {
            let at = p.location().map(|l| (l.file().to_string(), l.line()));
            *saman::lock(&AT) = at.unwrap_or_default();
        }));
        let mut seen = vec![];
        for (_, run) in &runs {
            let ended = std::panic::catch_unwind(|| {
                saman::entry(|b| {
                    let _plane = saman::plane::enter("owner");
                    run(b);
                })
            });
            seen.push((ended.is_err(), saman::lock(&AT).clone()));
        }
        drop(std::panic::take_hook());
        for ((line, _), (failed, (file, at))) in runs.iter().zip(seen) {
            assert!(failed, "the run on line {line} is refused");
            assert!(file.ends_with("draugr/src/run.rs"), "{file}");
            assert!((*line..*line + 2).contains(&at), "line {line}, named {at}");
        }
    }

    #[test]
    fn a_run_keeps_stdout_the_stderr_tail_and_the_status() {
        let out = saman::entry(|b| {
            run(
                b,
                sh("echo out; echo err >&2; exit 3"),
                Duration::from_secs(30),
            )
        })
        .unwrap()
        .unwrap();
        assert_eq!(out.stdout, b"out\n");
        assert_eq!(out.stderr_text().trim(), "err");
        assert_eq!(out.status.code(), Some(3));
    }

    #[test]
    fn the_input_reaches_the_childs_stdin_and_a_child_that_ignores_it_is_no_error() {
        saman::entry(|b| {
            let mut cat = sh("cat");
            cat.stdin_null = false;
            let out = run_with_input(b, cat, b"hello".to_vec(), Duration::from_secs(30)).unwrap();
            assert_eq!(out.stdout, b"hello");
            let mut quiet = sh("exit 0");
            quiet.stdin_null = false;
            let big = vec![b'x'; 4 << 20];
            let out = run_with_input(b, quiet, big, Duration::from_secs(30)).unwrap();
            assert_eq!(out.status.code(), Some(0));
        })
        .unwrap();
    }

    /// An async caller awaits the async forms: stdout, input and the deadline all as on a plain thread.
    #[test]
    fn a_run_from_inside_a_runtime_gives_the_same_answer() {
        saman::block_on_current(async {
            let out = run_async(sh("echo in"), Duration::from_secs(30))
                .await
                .unwrap();
            assert_eq!(
                (out.stdout.as_slice(), out.status.code()),
                (&b"in\n"[..], Some(0))
            );
            let mut cat = sh("cat");
            cat.stdin_null = false;
            let out = run_with_input_async(cat, b"hello".to_vec(), Duration::from_secs(30))
                .await
                .unwrap();
            assert_eq!(out.stdout, b"hello");
            let e = run_async(sh("sleep 600"), Duration::from_millis(200))
                .await
                .unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::TimedOut);
        });
    }

    /// The async form never holds its worker: on a runtime of one thread, another task runs to its end while the child
    /// still runs.
    #[test]
    fn the_async_form_leaves_the_worker_free_while_the_child_runs() {
        let order = std::sync::Mutex::new(Vec::new());
        saman::block_on_current(async {
            let child = async {
                let e = run_async(sh("sleep 600"), Duration::from_millis(500))
                    .await
                    .unwrap_err();
                assert_eq!(e.kind(), io::ErrorKind::TimedOut);
                saman::lock(&order).push("child");
            };
            let other = async {
                saman::lock(&order).push("other");
            };
            tokio::join!(child, other);
        });
        assert_eq!(*saman::lock(&order), ["other", "child"]);
    }

    /// The sync run under a caller that is inside a `block_on` (a token step of a test body or of a blocking class's
    /// work): it answers, where a runtime of its own on the caller's thread would panic.
    #[test]
    fn a_sync_run_under_a_block_on_answers() {
        let out = saman::entry(|b| {
            saman::Executor::new(2)
                .unwrap()
                .block_on(async { run(b, sh("echo under"), Duration::from_secs(30)) })
        })
        .unwrap()
        .unwrap();
        assert_eq!(
            (out.stdout.as_slice(), out.status.code()),
            (&b"under\n"[..], Some(0))
        );
    }

    /// A child that is slow but works is not killed at the end of a window: the window is armed again while its group
    /// makes progress; one that stops is killed in one window. The clock and the measure of its work are the test's,
    /// so the order is the test's too.
    #[test]
    fn a_supervised_child_that_works_outlives_its_window_and_one_that_hangs_does_not() {
        const WINDOW: Duration = Duration::from_secs(3600);
        let clock = stund::Manual::default();
        let _on = clock.on_this_thread();
        let looks = std::sync::atomic::AtomicUsize::new(0);
        // it worked in the first window, and not in the second
        let work = |_| {
            looks.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Some(1)
        };
        let seen = |n| looks.load(std::sync::atomic::Ordering::SeqCst) == n;
        let e = saman::block_on_current(async {
            let run = supervised(sh("sleep 600"), Vec::new(), WINDOW, (|_| Some(0), work));
            let steps = async {
                for look in [0, 1] {
                    while !(seen(look) && clock.next_due() == Some(WINDOW)) {
                        tokio::task::yield_now().await;
                    }
                    clock.advance(WINDOW);
                }
            };
            tokio::join!(run, steps).0
        })
        .unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::TimedOut);
        assert!(e.to_string().contains("no progress"), "{e}");
        // the look at the group reads every process of the machine: a child that ends in its window costs none
        assert!(seen(2), "one look at the group at the end of each window");
    }

    /// The measure of the real runs: a child that ends by itself in its window gives its output.
    #[test]
    fn a_supervised_child_that_ends_gives_its_output() {
        saman::entry(|b| {
            let out = run_supervised(b, sh("echo done"), Duration::from_secs(60)).unwrap();
            assert_eq!(out.stdout, b"done\n");
            assert_eq!(out.status.code(), Some(0));
        })
        .unwrap();
    }

    /// A stop ends a child that runs, long before its deadline; after a stop no child is started.
    #[test]
    fn a_stop_ends_a_running_child_at_once() {
        const DEADLINE: Duration = Duration::from_secs(3600);
        let clock = stund::Manual::default();
        let _on = clock.on_this_thread();
        let stop = Stop::default();
        let e = saman::block_on_current(async {
            let run = run_stoppable(sh("sleep 600"), Vec::new(), DEADLINE, &stop);
            let steps = async {
                // the wait for the child is armed: it runs
                while clock.next_due() != Some(DEADLINE) {
                    tokio::task::yield_now().await;
                }
                stop.stop();
            };
            tokio::join!(run, steps).0
        })
        .unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::Interrupted);
        let e = saman::entry(|b| run_until(b, sh("echo late"), DEADLINE, &stop))
            .unwrap()
            .unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::Interrupted);
    }

    #[test]
    fn a_child_that_never_finishes_is_killed_at_the_deadline() {
        let e = saman::entry(|b| run(b, sh("sleep 600"), Duration::from_millis(200)))
            .unwrap()
            .unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::TimedOut);
    }
}
