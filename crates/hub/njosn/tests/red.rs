//! test-pattern: real tasks (C), no subprocess harness. A test thread installs njosn's filter on itself, so every task it
//! then makes (a thread, a forked child, an exec) is under the listener that the test starts on the returned fd. The
//! test thread runs the calls; its result and the events come back after the last task is gone (`POLLHUP`), so no test
//! waits on time. Run in the nextest container: seccomp user notification needs a real kernel. A container that refuses
//! user namespaces fails `r08` with that errno (no skip).
//!
//! The tests name the plan's `r00` to `r22` (docs/plans/drgnx/2026-12-17-recorded-keys-phase1.md, Tasks 3 to 6); `r02`
//! (a reused tid) cannot be forced in a container and has no test here.
#![cfg(target_os = "linux")]

use std::ffi::CString;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use forseti::recorded::LossReason;
use njosn::{Call, CallKind, CallSet, Ended, Event, InstallOptions, Listener, Options, SockAddr};

fn install_opts(calls: CallSet) -> InstallOptions {
    InstallOptions {
        calls,
        wait_killable: false,
        restart_before_recv: false,
    }
}

/// Start the log capture of every thread (the answering and pump threads log what a failed test needs to show). Once per
/// process: nextest runs each test in its own.
fn trace_on() {
    drop(annall::daily::capture_all());
}

/// What those threads logged so far, in order, as JSON lines.
fn trace_text() -> String {
    String::from_utf8_lossy(&saman::lock(&annall::daily::capture_all())).into_owned()
}

/// Forget what was logged so far: a test that repeats a case shows only the trace of the run that failed.
fn trace_clear() {
    saman::lock(&annall::daily::capture_all()).clear();
}

/// The stacks that the threads of this process gave ([`thread_stacks`]).
static STACKS: Mutex<String> = Mutex::new(String::new());
static STACKS_GIVEN: AtomicUsize = AtomicUsize::new(0);

extern "C" fn give_stack(_: i32) {
    // not safe in a handler in general (it allocates); a process that hangs has nothing more to lose
    let stack = std::backtrace::Backtrace::force_capture().to_string();
    // SAFETY: the calling thread's own id.
    let tid = unsafe { libc::gettid() };
    saman::lock(&STACKS).push_str(&format!("stack of thread {tid}:\n{stack}\n"));
    STACKS_GIVEN.fetch_add(1, Ordering::AcqRel);
}

/// How many seccomp filters thread T of this process has.
fn filters(b: &saman::Blocking, t: u32) -> Option<u32> {
    // not by `/proc/self`: it is a link, which eitri does not follow
    proc_text(b, &format!("/proc/{}/task/{t}/status", std::process::id()))
        .lines()
        .find_map(|l| l.strip_prefix("Seccomp_filters:"))
        .and_then(|n| n.trim().parse().ok())
}

/// The stack of each other thread of this process that is not traced, asked one after the other by `SIGUSR2`. A traced
/// thread (it has a filter more than this one) is not asked: to give its stack it may open files, and then it waits for
/// the listener that hangs. [`group_state`] says in which call it is.
fn thread_stacks(b: &saman::Blocking) -> String {
    // the symbols are read here once, before a thread needs them
    drop(std::backtrace::Backtrace::force_capture().to_string());
    let mut act: libc::sigaction = unsafe_zeroed();
    act.sa_sigaction = give_stack as extern "C" fn(i32) as usize;
    act.sa_flags = libc::SA_RESTART;
    // SAFETY: a valid action; the handler lives as long as the process.
    assert_eq!(
        unsafe { libc::sigaction(libc::SIGUSR2, &act, std::ptr::null_mut()) },
        0
    );
    // SAFETY: the calling thread's own id.
    let own = unsafe { libc::gettid() } as u32;
    let untraced = filters(b, own);
    assert!(untraced.is_some(), "the kernel gives a thread's filters");
    for t in proc_ids(b, "/proc/self/task") {
        if t == own || filters(b, t) != untraced {
            continue;
        }
        let before = STACKS_GIVEN.load(Ordering::Acquire);
        // SAFETY: a signal to a thread of this process; one that has ended meanwhile gives an error, and no stack.
        let sent = unsafe { libc::syscall(libc::SYS_tgkill, std::process::id(), t, libc::SIGUSR2) };
        while sent == 0
            && STACKS_GIVEN.load(Ordering::Acquire) == before
            && proc_ids(b, "/proc/self/task").contains(&t)
        {
            std::thread::yield_now();
        }
    }
    saman::lock(&STACKS).clone()
}

fn proc_text(b: &saman::Blocking, path: &str) -> String {
    eitri::read_string(b, Path::new(path), 1 << 16).unwrap_or_else(|e| format!("({e})"))
}

fn proc_ids(b: &saman::Blocking, dir: &str) -> Vec<u32> {
    let Ok(entries) = eitri::fs::read_dir(b, dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.parse().ok())
        .collect()
}

/// What each thread of this process group does now, by the kernel: its state, where it waits and in which call. The
/// children of a test are in its group (nextest gives each test a group of its own), also after their parent went.
fn group_state(b: &saman::Blocking) -> String {
    // SAFETY: a plain call.
    let group = unsafe { libc::getpgrp() }.to_string();
    let mut out = String::new();
    for pid in proc_ids(b, "/proc") {
        let stat = proc_text(b, &format!("/proc/{pid}/stat"));
        // after the name in parentheses: the state, the parent, the group
        let mut fields = stat
            .rsplit_once(')')
            .map_or("", |(_, rest)| rest)
            .split_whitespace();
        let (state, parent) = (fields.next(), fields.next());
        if fields.next() != Some(group.as_str()) {
            continue;
        }
        out.push_str(&format!(
            "process {pid}: state {state:?}, parent {parent:?}\n"
        ));
        for t in proc_ids(b, &format!("/proc/{pid}/task")) {
            let at = format!("/proc/{pid}/task/{t}");
            out.push_str(&format!(
                "  thread {t} {}: waits in {}, call {}\n",
                proc_text(b, &format!("{at}/comm")).trim(),
                proc_text(b, &format!("{at}/wchan")).trim(),
                proc_text(b, &format!("{at}/syscall")).trim(),
            ));
        }
    }
    out
}

/// Held by a row that could hang. After 100 seconds, which is before nextest ends the test (300 s), it writes what every
/// thread does and the listener's trace, then the stacks, as the messages of panics of its own threads: nextest shows
/// them with the timeout.
struct Watch {
    /// Its drop ends the watch.
    _held: mpsc::Sender<()>,
}

fn watch() -> Watch {
    trace_on();
    trace_clear();
    let (held, gone) = mpsc::channel::<()>();
    drop(
        saman::spawn_thread("njosn-test-watch", move |b| {
            if saman::recv_timeout(b, &gone, Duration::from_secs(100))
                == Err(mpsc::RecvTimeoutError::Timeout)
            {
                // in a thread of its own, so it is out before the stacks are asked for
                let state = format!("HUNG\n{}\ntrace:\n{}", group_state(b), trace_text());
                let first = saman::spawn_thread("njosn-test-state", move |_b| panic!("{state}"));
                assert!(saman::join(b, first.unwrap()).is_err());
                panic!("HUNG, the stacks\n{}", thread_stacks(b));
            }
        })
        .unwrap(),
    );
    Watch { _held: held }
}

/// The report of a hang names each thread and child with what it waits for, and gives the threads' stacks.
#[test]
fn a_hang_report_names_the_threads_and_the_children() {
    saman::entry(|b| {
        let (go, gone) = mpsc::channel::<()>();
        // a new thread takes its name itself, after it started: the report is read when the thread runs this closure
        let (ready, named) = mpsc::channel::<()>();
        let held = saman::spawn_thread("njosn-test-held", move |b| {
            ready.send(()).unwrap();
            assert!(saman::recv(b, &gone).is_err());
        })
        .unwrap();
        saman::recv(b, &named).unwrap();
        let child = raw_fork();
        assert!(child >= 0);
        if child == 0 {
            loop {
                // SAFETY: waits for a signal.
                unsafe { libc::pause() };
            }
        }
        let state = group_state(b);
        let stacks = thread_stacks(b);
        // SAFETY: our own child.
        unsafe {
            libc::kill(child, libc::SIGKILL);
            libc::waitpid(child, std::ptr::null_mut(), 0);
        }
        drop(go);
        saman::join(b, held).unwrap();
        assert!(state.contains("njosn-test-held"), "{state}");
        assert!(!state.contains("Link"), "each file was read: {state}");
        assert!(state.contains(&format!("process {child}:")), "{state}");
        assert!(
            stacks.contains("a_hang_report_names_the_threads_and_the_children"),
            "the held thread's closure is in its stack: {stacks}"
        );
    })
    .unwrap();
}

/// The events of one listener, and how it ended.
struct Seen {
    events: Vec<Event>,
    ended: Ended,
}

impl Seen {
    /// The calls in the order of their numbers, as the reducer reads them: the events of two answering threads arrive in
    /// any order.
    fn calls(&self) -> Vec<&Call> {
        let mut calls: Vec<&Call> = self
            .events
            .iter()
            .filter_map(|e| match e {
                Event::Call(c) => Some(c),
                _ => None,
            })
            .collect();
        calls.sort_by_key(|c| c.seq);
        calls
    }

    /// The first call at PATH.
    fn call_at(&self, path: &str) -> Option<&Call> {
        self.calls()
            .into_iter()
            .find(|c| c.path.as_deref() == Some(Path::new(path)))
    }

    fn losses(&self, reason: LossReason) -> usize {
        self.events
            .iter()
            .filter(|e| matches!(e, Event::Loss { loss, .. } if loss.reason == reason))
            .count()
    }
}

/// Collect a listener's events on a thread of their own (the sink is bounded).
fn collect(rx: mpsc::Receiver<Event>) -> (saman::owner::ThreadEnd, Arc<Mutex<Vec<Event>>>) {
    let out = Arc::new(Mutex::new(Vec::new()));
    let into = out.clone();
    let t = saman::owner::ThreadEnd::start(
        "njosn-test-collect",
        || (),
        move |b| {
            while let Ok(e) = saman::recv(b, &rx) {
                saman::lock(&into).push(e);
            }
        },
    )
    .unwrap();
    (t, out)
}

/// Start `fd`'s listener and collect until it ends.
fn listen_until_end(_b: &saman::Blocking, fd: OwnedFd) -> Seen {
    let (tx, rx) = mpsc::sync_channel(4096);
    let (mut collector, events) = collect(rx);
    let listener = Listener::start(fd, Options::default(), tx).expect("start");
    let ended = listener.join();
    assert_ne!(collector.wait_blocking(), saman::tree::End::Panicked);
    Seen {
        events: std::mem::take(&mut *saman::lock(&events)),
        ended,
    }
}

/// A listener whose events a test lets through one by one. The sink holds no event (a rendezvous channel). When the
/// listener has one answering thread (`threads`), while the collector waits for a permit, the listener waits to hand over the
/// event of the call it has just answered, and answers no other call: a task that makes a call is blocked until the
/// test gives a permit. The gate starts `open` (setup calls pass, no permit taken), and the collector closes it when it
/// sees a call at `freeze`; from then on it takes a permit before each event. The flag and the count are apart, so the
/// close cannot erase a permit that the test gave before the collector got to it.
struct Gate {
    open: AtomicBool,
    permits: AtomicUsize,
    freeze: &'static str,
    /// The listener's answering threads. With two, one waits with its event while the other answers one more call. The gate
    /// then closes only when the event of every call before the one at `freeze` has come (the calls' numbers have no gap):
    /// a thread that still held such an event would stay held with it, and no thread would be left for the next call.
    threads: u8,
}

/// Lets every event through when it drops, so a test that fails (a panic) does not leave the listener held.
struct OpenOnDrop(Arc<Gate>);

impl Drop for OpenOnDrop {
    fn drop(&mut self) {
        self.0.open.store(true, Ordering::Release);
    }
}

/// Like `run`, with the listener held by `gate`.
fn run_gated<R: Send + 'static>(
    calls: CallSet,
    gate: Arc<Gate>,
    work: impl FnOnce(&saman::Blocking) -> R + Send + 'static,
) -> (Seen, R) {
    let _watch = watch();
    saman::entry(|b| {
        let (fd_tx, fd_rx) = mpsc::channel();
        let (res_tx, res_rx) = mpsc::channel();
        // kept until the listener has ended (see `run_hooked`)
        let worker = saman::spawn_thread("njosn-test-work", move |b| {
            let fd = njosn::install(&install_opts(calls)).expect("install");
            fd_tx.send(fd).expect("the fd");
            res_tx.send(work(b)).expect("the result");
        })
        .unwrap();
        let fd = saman::recv(b, &fd_rx).expect("the work thread installed the filter");
        let (tx, rx) = mpsc::sync_channel(0);
        let out = Arc::new(Mutex::new(Vec::new()));
        let into = out.clone();
        let threads = gate.threads;
        let mut collector = saman::owner::ThreadEnd::start(
            "njosn-test-collect",
            || (),
            move |b| {
                let mut calls = 0u64;
                let mut frozen_at = None;
                loop {
                    // the permits end the wait: no clock
                    while !gate.open.load(Ordering::Acquire)
                        && gate.permits.load(Ordering::Acquire) == 0
                    {
                        std::thread::yield_now();
                    }
                    if !gate.open.load(Ordering::Acquire) {
                        gate.permits.fetch_sub(1, Ordering::AcqRel);
                    }
                    let Ok(e) = saman::recv(b, &rx) else { break };
                    if let Event::Call(c) = &e {
                        calls += 1;
                        if c.path.as_deref() == Some(Path::new(gate.freeze)) {
                            frozen_at = Some(c.seq);
                        }
                        if frozen_at.is_some_and(|at| threads == 1 || calls > at) {
                            frozen_at = None;
                            gate.open.store(false, Ordering::Release);
                        }
                    }
                    saman::lock(&into).push(e);
                }
            },
        )
        .unwrap();
        let options = Options {
            threads,
            ..Options::default()
        };
        let listener = Listener::start(fd, options, tx).expect("start");
        let ended = listener.join();
        assert_ne!(collector.wait_blocking(), saman::tree::End::Panicked);
        let seen = Seen {
            events: std::mem::take(&mut *saman::lock(&out)),
            ended,
        };
        let r = saman::recv(b, &res_rx).expect("the work thread ended with a result");
        assert!(saman::join(b, worker).is_ok());
        (seen, r)
    })
    .unwrap()
}

/// Install the filter on a thread, run `work` on it, and listen until every task it made is gone.
fn run<R: Send + 'static>(
    calls: CallSet,
    work: impl FnOnce(&saman::Blocking) -> R + Send + 'static,
) -> (Seen, R) {
    run_hooked(calls, |_, _| {}, work)
}

/// Like `run`, with `spawned` called with the work thread's id directly after the thread was made, before the listener
/// starts.
///
/// The work thread's handle is kept until the listener has ended, and is then joined. A drop of the handle is a
/// `pthread_detach`, and glibc (2.34 and later, BZ #19951) does not return from the detach of a thread that is already in
/// its end: it waits until the kernel has ended it. The first notified call of a work thread can be its own `exit`,
/// which only this listener answers, so a drop before the listener starts was a deadlock.
fn run_hooked<R: Send + 'static>(
    calls: CallSet,
    spawned: impl FnOnce(&saman::Blocking, u32),
    work: impl FnOnce(&saman::Blocking) -> R + Send + 'static,
) -> (Seen, R) {
    let _watch = watch();
    saman::entry(|b| {
        let (tid_tx, tid_rx) = mpsc::channel();
        let (fd_tx, fd_rx) = mpsc::channel();
        let (res_tx, res_rx) = mpsc::channel();
        let worker = saman::spawn_thread("njosn-test-work", move |b| {
            // SAFETY: the calling thread's own id.
            tid_tx
                .send(unsafe { libc::gettid() } as u32)
                .expect("the tid");
            let fd = njosn::install(&install_opts(calls)).expect("install");
            fd_tx.send(fd).expect("the fd");
            res_tx.send(work(b)).expect("the result");
        })
        .unwrap();
        spawned(b, saman::recv(b, &tid_rx).expect("the work thread runs"));
        let fd = saman::recv(b, &fd_rx).expect("the work thread installed the filter");
        let seen = listen_until_end(b, fd);
        let r = saman::recv(b, &res_rx).expect("the work thread ended with a result");
        assert!(saman::join(b, worker).is_ok());
        (seen, r)
    })
    .unwrap()
}

/// Wait until thread `tid` of this process is in its `exit` call, where it waits for a listener.
fn wait_until_in_exit(b: &saman::Blocking, tid: u32) {
    let path = format!("/proc/{}/task/{tid}/syscall", std::process::id());
    let exit = format!("{} ", libc::SYS_exit);
    while !proc_text(b, &path).starts_with(&exit) {
        std::thread::yield_now();
    }
}

/// The work thread is already in its `exit`, which the filter notifies, when the listener has not started: the helper
/// must not wait for that thread before it starts the listener.
#[test]
fn r05b_a_work_thread_that_waits_in_exit_before_the_listener_starts_does_not_hang_the_helper() {
    let (done, end) = mpsc::channel();
    drop(
        saman::spawn_thread("njosn-test-helper", move |_b| {
            run_hooked(CallSet::Reads, wait_until_in_exit, |_b| {});
            done.send(()).unwrap();
        })
        .unwrap(),
    );
    saman::entry(|b| {
        // the bound is for the red alone: the green ends by the helper's own events
        assert_eq!(
            saman::recv_timeout(b, &end, Duration::from_secs(60)),
            Ok(()),
            "the helper did not end: it waits for its work thread, which waits for the listener"
        );
    })
    .unwrap();
}

fn cstr(p: &str) -> CString {
    CString::new(p).unwrap()
}

fn errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

/// `open(2)` of `p`: the fd, or the negated errno.
fn open_ro(p: &str) -> i32 {
    let c = cstr(p);
    // SAFETY: a valid C string.
    let fd = unsafe { libc::open(c.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC) };
    if fd < 0 { -errno() } else { fd }
}

/// `open(2)` of a C string that exists already: no allocation, for a child that was forked in this process.
fn open_c(c: &CString) -> i32 {
    // SAFETY: a valid C string.
    let fd = unsafe { libc::open(c.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC) };
    if fd < 0 { -errno() } else { fd }
}

/// `fork` as a bare `clone(SIGCHLD)`. `libc::fork` holds the allocator's locks while the kernel waits for the answer to
/// the notified `clone`, and the answering threads of these tests are in this same process and allocate: a deadlock.
/// (In the runner the listener is another process.) A child of this makes no allocation.
fn raw_fork() -> i32 {
    // SAFETY: a clone with only SIGCHLD is a fork; the callers' children make plain calls and `_exit`.
    unsafe {
        libc::syscall(
            libc::SYS_clone,
            libc::SIGCHLD as u64,
            0u64,
            0u64,
            0u64,
            0u64,
        ) as i32
    }
}

fn close(fd: i32) {
    // SAFETY: an fd this test opened.
    assert_eq!(unsafe { libc::close(fd) }, 0);
}

/// Fork; the child runs `child` and `_exit`s with its code. The parent waits and gives the exit code.
fn fork_wait(child: impl FnOnce() -> i32) -> i32 {
    let pid = raw_fork();
    assert!(pid >= 0, "fork: {}", errno());
    if pid == 0 {
        let code = child();
        // SAFETY: `_exit` never returns.
        unsafe { libc::_exit(code) };
    }
    let mut status = 0;
    // SAFETY: our own child.
    assert_eq!(unsafe { libc::waitpid(pid, &mut status, 0) }, pid);
    assert!(libc::WIFEXITED(status), "the child did not exit: {status}");
    libc::WEXITSTATUS(status)
}

fn tree() -> (tempfile::TempDir, PathBuf) {
    saman::entry(|b| {
        let t = tempfile::tempdir().unwrap();
        let root = eitri::fs::canonicalize(b, t.path()).unwrap();
        eitri::replace_file(b, &root.join("target.txt"), b"x").unwrap();
        eitri::fs::symlink(b, "target.txt", root.join("link")).unwrap();
        eitri::fs::symlink(b, "loop2", root.join("loop1")).unwrap();
        eitri::fs::symlink(b, "loop1", root.join("loop2")).unwrap();
        (t, root)
    })
    .unwrap()
}

/// F1: a path is read from the memory of the task that made the call, after an `exec` too. The parent's memory holds
/// `/A`; the spawned child runs `cat /B`.
#[test]
fn r01_a_posix_spawn_childs_path_after_exec_comes_from_its_own_memory() {
    let (seen, pid) = run(CallSet::Opens, |_b| {
        let a = cstr("/A");
        assert!(open_ro(a.to_str().unwrap()) < 0);
        let prog = cstr("/bin/cat");
        let args = [
            prog.as_ptr(),
            cstr("/B").into_raw().cast_const(),
            std::ptr::null(),
        ];
        let mut pid = 0;
        // SAFETY: valid C strings and a null-terminated argv; the environment is ours.
        let rc = unsafe {
            libc::posix_spawn(
                &mut pid,
                prog.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                args.as_ptr().cast(),
                std::ptr::null(),
            )
        };
        assert_eq!(rc, 0);
        let mut status = 0;
        // SAFETY: our own child.
        assert_eq!(unsafe { libc::waitpid(pid, &mut status, 0) }, pid);
        pid as u32
    });
    let at_b: Vec<_> = seen
        .calls()
        .into_iter()
        .filter(|c| c.path.as_deref() == Some(Path::new("/B")))
        .collect();
    assert!(!at_b.is_empty(), "{:?}", seen.events);
    assert!(at_b.iter().all(|c| c.task.tgid == pid), "{at_b:?}");
    let at_a = seen.call_at("/A").expect("the parent's own open");
    assert_ne!(at_a.task.tgid, pid);
}

/// F3: an `int 0x80` call and an x32 call are reported, not allowed unseen.
#[cfg(target_arch = "x86_64")]
#[test]
fn r03_an_int_0x80_open_gives_foreign_abi() {
    let (seen, ()) = run(CallSet::Opens, |_b| {
        let p = cstr("/dev/null");
        let ret: i64;
        // SAFETY: the i386 `open` (5) with a valid path. `rbx` is reserved by the compiler: swapped in and out.
        unsafe {
            std::arch::asm!(
                "xchg {tmp:r}, rbx",
                "int 0x80",
                "xchg {tmp:r}, rbx",
                tmp = inout(reg) p.as_ptr() as u64 => _,
                inout("rax") 5i64 => ret,
                in("rcx") 0u64,
                in("rdx") 0u64,
            );
        }
        // an answer from the kernel (a file number or an error): either way the call was seen
        std::hint::black_box(ret);
        // SAFETY: the x32 number (bit 30) of `open`; the kernel refuses it or runs it.
        unsafe { libc::syscall(0x4000_0000 | 2, p.as_ptr(), 0, 0) };
    });
    assert_eq!(seen.losses(LossReason::ForeignAbi), 2, "{:?}", seen.events);
}

/// The shim with the reads set reaches `execve`: the `Exec` is confirmed from `/proc/<tid>/exe`.
#[test]
fn r00_the_shim_with_the_reads_set_reaches_execve() {
    let (seen, code) = run(CallSet::Reads, |_b| {
        let prog = cstr("/bin/true");
        let args = [prog.as_ptr(), std::ptr::null()];
        fork_wait(|| {
            // SAFETY: valid C strings and a null-terminated argv.
            unsafe { libc::execv(prog.as_ptr(), args.as_ptr()) };
            100 + errno()
        })
    });
    assert_eq!(code, 0);
    assert!(
        seen.events
            .iter()
            .any(|e| matches!(e, Event::Exec { exe, .. } if exe.ends_with("true"))),
        "{:?}",
        seen.events
    );
    assert!(
        seen.call_at("/bin/true")
            .is_some_and(|c| c.kind == CallKind::Exec)
    );
}

/// An answering thread lets the task go on and only then sends the call's event, so the event of the task's next call,
/// which the other thread answers, may arrive first. The calls' numbers give their order, not the arrival: the first
/// call at a path is the same one when every event arrives in the opposite order.
#[test]
fn r04b_the_first_call_at_a_path_is_the_one_with_the_lowest_number() {
    let (mut seen, ()) = run(CallSet::Reads, |_b| {
        open_ro("/dev/null");
        let mut st: libc::stat = unsafe_zeroed();
        let dev = cstr("/dev/null");
        // SAFETY: valid pointers.
        unsafe { libc::stat(dev.as_ptr(), &mut st) };
    });
    let first = |seen: &Seen| seen.call_at("/dev/null").map(|c| c.kind);
    seen.events.sort_by_key(|e| match e {
        Event::Call(c) => c.seq,
        _ => 0,
    });
    assert_eq!(first(&seen), Some(CallKind::Open), "{:?}", seen.events);
    seen.events.reverse();
    assert_eq!(first(&seen), Some(CallKind::Open), "{:?}", seen.events);
}

/// One call of each group of the table is notified, with its kind.
#[test]
fn r04_each_row_of_the_coverage_table_is_notified() {
    let (seen, ()) = run(CallSet::Reads, |_b| {
        open_ro("/dev/null");
        let mut st: libc::stat = unsafe_zeroed();
        let dev = cstr("/dev/null");
        // SAFETY: valid pointers.
        unsafe { libc::stat(dev.as_ptr(), &mut st) };
        let dir = open_ro("/tmp");
        assert!(dir >= 0);
        let mut buf = [0u8; 512];
        // SAFETY: a buffer of the length given.
        unsafe { libc::syscall(libc::SYS_getdents64, dir, buf.as_mut_ptr(), buf.len()) };
        close(dir);
        let prog = cstr("/nonexistent/njosn-exec");
        let args = [prog.as_ptr(), std::ptr::null()];
        // SAFETY: valid C strings; the exec fails.
        unsafe { libc::execv(prog.as_ptr(), args.as_ptr()) };
        let d = cstr("/nonexistent/njosn-dir");
        // SAFETY: a valid C string; the call fails.
        unsafe { libc::mkdir(d.as_ptr(), 0o700) };
        connect_unix("/nonexistent/njosn.sock");
        let m = cstr("/nonexistent/njosn-mount");
        let none = cstr("none");
        let tmpfs = cstr("tmpfs");
        // SAFETY: valid C strings; the call fails.
        unsafe {
            libc::mount(
                none.as_ptr(),
                m.as_ptr(),
                tmpfs.as_ptr(),
                0,
                std::ptr::null(),
            )
        };
        assert_eq!(fork_wait(|| 0), 0);
    });
    let kinds = |k: CallKind| seen.calls().into_iter().filter(|c| c.kind == k).count();
    assert!(
        seen.call_at("/dev/null")
            .is_some_and(|c| c.kind == CallKind::Open),
        "open: {:?}",
        seen.events
    );
    assert!(kinds(CallKind::Stat) >= 1, "stat: {:?}", seen.events);
    assert!(
        seen.calls()
            .iter()
            .any(|c| c.kind == CallKind::List && c.path.as_deref() == Some(Path::new("/tmp"))),
        "list: {:?}",
        seen.events
    );
    assert!(
        seen.call_at("/nonexistent/njosn-exec")
            .is_some_and(|c| c.kind == CallKind::Exec)
    );
    assert!(
        seen.call_at("/nonexistent/njosn-dir")
            .is_some_and(|c| c.kind == CallKind::Change)
    );
    assert!(
        seen.calls()
            .iter()
            .any(|c| matches!(&c.addr, Some(SockAddr::Unix(p)) if p.ends_with("njosn.sock"))),
        "socket: {:?}",
        seen.events
    );
    assert!(
        seen.call_at("/nonexistent/njosn-mount")
            .is_some_and(|c| c.kind == CallKind::View)
    );
    assert!(kinds(CallKind::Process) >= 1, "process: {:?}", seen.events);
}

fn unsafe_zeroed<T>() -> T {
    // SAFETY: only used for plain C structs, for which all-zero is a valid value.
    unsafe { std::mem::zeroed() }
}

fn connect_unix(path: &str) -> i32 {
    // SAFETY: a plain socket call.
    let s = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
    assert!(s >= 0);
    let mut a: libc::sockaddr_un = unsafe_zeroed();
    a.sun_family = libc::AF_UNIX as u16;
    for (i, b) in path.bytes().enumerate() {
        a.sun_path[i] = b as _;
    }
    // SAFETY: a sockaddr_un of the length given.
    let r = unsafe {
        libc::connect(
            s,
            (&a as *const libc::sockaddr_un).cast(),
            std::mem::size_of::<libc::sockaddr_un>() as u32,
        )
    };
    close(s);
    r
}

/// `io_uring_setup` gets `ENOSYS` from the filter and gives no event (no read goes by a ring).
#[test]
fn r05_io_uring_setup_gives_enosys() {
    let (seen, (ret, err)) = run(CallSet::Reads, |_b| {
        // SAFETY: `io_uring_setup(0, NULL)`: the filter answers before the kernel looks at the arguments.
        let r = unsafe { libc::syscall(425, 0, std::ptr::null::<u8>()) };
        (r, errno())
    });
    assert_eq!((ret, err), (-1, libc::ENOSYS));
    assert!(seen.calls().iter().all(|c| c.nr != 425));
}

/// A grandchild whose parent exited has the nearest known ancestor as its parent.
#[test]
fn r13_an_orphan_gets_the_nearest_known_ancestor() {
    let (seen, (child, grandchild)) = run(CallSet::Reads, |_b| {
        let mut ends = [0i32; 2];
        // SAFETY: a two-int buffer.
        assert_eq!(
            unsafe { libc::pipe2(ends.as_mut_ptr(), libc::O_CLOEXEC) },
            0
        );
        // the grandchild makes its first call only after its parent has exited: its parent is learned from the parent's
        // fork, never from `/proc` (where the grandchild already belongs to the reaper)
        let mut go = [0i32; 2];
        // SAFETY: a two-int buffer.
        assert_eq!(unsafe { libc::pipe2(go.as_mut_ptr(), libc::O_CLOEXEC) }, 0);
        let orphan = cstr("/tmp/njosn-orphan");
        let c = raw_fork();
        assert!(c >= 0);
        if c == 0 {
            let g = raw_fork();
            if g == 0 {
                let mut one = [0u8; 1];
                // SAFETY: a buffer of the length given; the parent writes one byte when this task's parent is gone.
                unsafe { libc::read(go[0], one.as_mut_ptr().cast(), 1) };
                open_c(&orphan);
                // SAFETY: `_exit` never returns.
                unsafe { libc::_exit(0) };
            }
            let bytes = g.to_ne_bytes();
            // SAFETY: a buffer of the length given.
            unsafe { libc::write(ends[1], bytes.as_ptr().cast(), 4) };
            // SAFETY: `_exit` never returns.
            unsafe { libc::_exit(0) };
        }
        close(ends[1]);
        let mut bytes = [0u8; 4];
        // SAFETY: a buffer of the length given.
        assert_eq!(
            unsafe { libc::read(ends[0], bytes.as_mut_ptr().cast(), 4) },
            4
        );
        // the child exits (its `exit_group` is a notified call), then the grandchild may make its call
        let mut status = 0;
        // SAFETY: our own child.
        unsafe { libc::waitpid(c, &mut status, 0) };
        // SAFETY: one byte of a buffer, to the grandchild's pipe.
        assert_eq!(unsafe { libc::write(go[1], [1u8].as_ptr().cast(), 1) }, 1);
        close(go[1]);
        // the pipe ends when the grandchild has exited: its write end is the last
        let mut rest = [0u8; 1];
        // SAFETY: as above.
        assert_eq!(
            unsafe { libc::read(ends[0], rest.as_mut_ptr().cast(), 1) },
            0
        );
        close(go[0]);
        (c as u32, i32::from_ne_bytes(bytes) as u32)
    });
    let born = seen
        .events
        .iter()
        .find_map(|e| match e {
            Event::Born { task, parent } if task.tgid == grandchild => Some(parent),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no Born for the grandchild: {:?}", seen.events));
    assert_eq!(born.map(|p| p.tgid), Some(child), "{:?}", seen.events);
}

/// How the child of [`orphan`] ends after its fork.
#[derive(Clone, Copy)]
enum Death {
    /// It calls `exit_group`, and nothing else after its fork.
    Exit,
    /// It makes one more notified call, and is then killed: no `exit_group` tells its end.
    Killed,
}

const ORPHAN: &str = "/tmp/njosn-orphan";

/// A child forks a grandchild and ends by DEATH; the grandchild makes its first call (an open of [`ORPHAN`]) only after
/// the child is gone and reaped. The order in the listener is forced through GATE (two answering threads): the thread that
/// answered the child's fork waits with that call's event from before the fork until the child is gone, and the other
/// thread, which answers the child's next call, waits behind it. So whatever a thread does after an answer comes too late.
/// Gives the ids of the child and the grandchild.
fn orphan(gate: &Arc<Gate>, death: Death) -> (u32, u32) {
    let _open = OpenOnDrop(gate.clone());
    let pipe = || {
        let mut ends = [0i32; 2];
        // SAFETY: a two-int buffer.
        assert_eq!(
            unsafe { libc::pipe2(ends.as_mut_ptr(), libc::O_CLOEXEC) },
            0
        );
        ends
    };
    let (ids, held, go) = (pipe(), pipe(), pipe());
    let (freeze, next, first) = (cstr(gate.freeze), cstr("/tmp/njosn-next"), cstr(ORPHAN));
    let c = raw_fork();
    assert!(c >= 0);
    if c == 0 {
        open_c(&freeze);
        let mut one = [0u8; 1];
        // SAFETY: plain calls on this test's pipes with buffers of the length given; `_exit` never returns.
        unsafe {
            libc::read(held[0], one.as_mut_ptr().cast(), 1);
            let g = raw_fork();
            if g == 0 {
                libc::read(go[0], one.as_mut_ptr().cast(), 1);
                open_c(&first);
                libc::_exit(0);
            }
            libc::write(ids[1], g.to_ne_bytes().as_ptr().cast(), 4);
            if matches!(death, Death::Killed) {
                open_c(&next);
                libc::kill(libc::getpid(), libc::SIGKILL);
            }
            libc::_exit(0)
        }
    }
    close(ids[1]);
    // the child forks only when the gate is closed: the event of the fork is the first that waits
    while gate.open.load(Ordering::Acquire) {
        std::thread::yield_now();
    }
    let mut id = [0u8; 4];
    let mut rest = [0u8; 1];
    // SAFETY: this test's pipes, buffers of the length given, and our own child.
    unsafe {
        assert_eq!(libc::write(held[1], [1u8].as_ptr().cast(), 1), 1);
        assert_eq!(libc::read(ids[0], id.as_mut_ptr().cast(), 4), 4);
        assert_eq!(libc::waitpid(c, std::ptr::null_mut(), 0), c);
        // the child is gone: the listener goes on, then the grandchild
        gate.open.store(true, Ordering::Release);
        assert_eq!(libc::write(go[1], [1u8].as_ptr().cast(), 1), 1);
        // the pipe ends when the grandchild has exited: its write end is the last
        assert_eq!(libc::read(ids[0], rest.as_mut_ptr().cast(), 1), 0);
    }
    for fd in [ids[0], held[0], held[1], go[0], go[1]] {
        close(fd);
    }
    (c as u32, i32::from_ne_bytes(id) as u32)
}

fn orphan_gate() -> Arc<Gate> {
    Arc::new(Gate {
        open: AtomicBool::new(true),
        permits: AtomicUsize::new(0),
        freeze: "/tmp/njosn-hold-orphan",
        threads: 2,
    })
}

/// The parent that the first sight of process TGID gave.
fn born_parent(seen: &Seen, tgid: u32) -> Option<u32> {
    seen.events
        .iter()
        .find_map(|e| match e {
            Event::Born { task, parent } if task.tgid == tgid => Some(parent.map(|p| p.tgid)),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no Born for {tgid}: {:?}", seen.events))
}

/// The fork is noted before its answer: the child's next call, on another answering thread, reads its children, so the
/// grandchild keeps its parent when the child is killed after that call.
#[test]
fn r13b_a_fork_is_noted_before_the_child_can_make_its_next_call() {
    let gate = orphan_gate();
    let held = gate.clone();
    let (seen, (child, grandchild)) =
        run_gated(CallSet::Reads, gate, move |_b| orphan(&held, Death::Killed));
    assert_eq!(
        born_parent(&seen, grandchild),
        Some(child),
        "{:?}",
        seen.events
    );
}

/// The children are read before the answer to `exit_group`, while the task is blocked: after the answer the child is gone
/// and `/proc` names the reaper as the grandchild's parent.
#[test]
fn r13c_the_children_are_read_before_the_exit_is_answered() {
    let gate = orphan_gate();
    let held = gate.clone();
    let (seen, (child, grandchild)) =
        run_gated(CallSet::Reads, gate, move |_b| orphan(&held, Death::Exit));
    assert_eq!(
        born_parent(&seen, grandchild),
        Some(child),
        "{:?}",
        seen.events
    );
}

/// The orphan of a task in a subscription stays in it: its open reaches the inner supervisor, and the stream does not end
/// as complete without it.
#[test]
fn r13d_an_orphan_of_a_nested_task_stays_in_its_subscription() {
    let gate = orphan_gate();
    let held = gate.clone();
    let (itx, irx) = mpsc::channel();
    let (go_tx, go_rx) = mpsc::channel::<()>();
    // the inner supervisor is outside the traced tasks: a call of its own would take the second answering thread
    let supervisor = saman::spawn_thread("njosn-test-inner", move |b| {
        let fd = saman::recv(b, &irx).expect("the inner fd");
        let (tx, rx) = mpsc::sync_channel(4096);
        let (mut collector, events) = collect(rx);
        let listener = Listener::start(fd, Options::default(), tx).expect("start");
        go_tx.send(()).unwrap();
        let ended = listener.join();
        assert_ne!(collector.wait_blocking(), saman::tree::End::Panicked);
        let events = std::mem::take(&mut *saman::lock(&events));
        Seen { events, ended }
    })
    .unwrap();
    let (outer, grandchild) = run_gated(CallSet::Reads, gate, move |b| {
        let a = saman::spawn_thread("njosn-test-a", move |b| {
            itx.send(njosn::install(&install_opts(CallSet::Opens)).expect("inner install"))
                .unwrap();
            saman::recv(b, &go_rx).expect("the inner supervisor listens");
            orphan(&held, Death::Exit).1
        })
        .unwrap();
        saman::join(b, a).unwrap()
    });
    let inner = saman::entry(|b| saman::join(b, supervisor).unwrap()).unwrap();
    assert!(outer.call_at(ORPHAN).is_some(), "{:?}", outer.events);
    assert_eq!(
        inner.call_at(ORPHAN).map(|c| c.task.tgid),
        Some(grandchild),
        "{:?} ended {:?}\n{}",
        inner.events,
        inner.ended,
        trace_text()
    );
    assert_eq!(inner.ended.error, None);
}

/// The four orphan rows, each 200 times in one process: they are races, and one pass proves little. A row of its own for
/// each, so they load the machine at once.
const ROUNDS: usize = 200;

#[test]
fn r13e_an_orphan_keeps_its_ancestor_over_many_runs() {
    for _ in 0..ROUNDS {
        r13_an_orphan_gets_the_nearest_known_ancestor();
    }
}

#[test]
fn r13f_a_fork_is_noted_in_time_over_many_runs() {
    for _ in 0..ROUNDS {
        r13b_a_fork_is_noted_before_the_child_can_make_its_next_call();
    }
}

#[test]
fn r13g_the_children_are_read_in_time_over_many_runs() {
    for _ in 0..ROUNDS {
        r13c_the_children_are_read_before_the_exit_is_answered();
    }
}

#[test]
fn r13h_a_nested_orphan_stays_a_member_over_many_runs() {
    for _ in 0..ROUNDS {
        r13d_an_orphan_of_a_nested_task_stays_in_its_subscription();
    }
}

/// 1,000 `SIGUSR1` with `SA_RESTART` during 1,000 opens: every open is read once.
#[test]
fn r14_a_signal_storm_with_sa_restart_loses_no_read() {
    // the signals the work thread has handled (an atomic add is safe in a handler)
    static HANDLED: AtomicUsize = AtomicUsize::new(0);
    extern "C" fn handler(_: i32) {
        HANDLED.fetch_add(1, Ordering::AcqRel);
    }
    let gate = Arc::new(Gate {
        open: AtomicBool::new(true),
        permits: AtomicUsize::new(0),
        freeze: "/tmp/njosn-hold-ready-1",
        threads: 1,
    });
    let permits = gate.clone();
    let (seen, ()) = run_gated(CallSet::Opens, gate, move |b| {
        let _open = OpenOnDrop(permits.clone());
        let mut act: libc::sigaction = unsafe_zeroed();
        act.sa_sigaction = handler as extern "C" fn(i32) as usize;
        act.sa_flags = libc::SA_RESTART;
        // SAFETY: a handler that does nothing.
        assert_eq!(
            unsafe { libc::sigaction(libc::SIGUSR1, &act, std::ptr::null_mut()) },
            0
        );
        // SAFETY: the calling thread's own id.
        let tid = unsafe { libc::gettid() };
        let tgid = std::process::id() as i32;
        // One signal for each open, sent while the task waits for the listener's answer: the notification is cancelled
        // and the call restarts (`SA_RESTART`), so each open takes exactly one restart. The listener is held (see
        // `Gate`): once the setup calls are through, it waits to hand over the event of the last answered call, so
        // the task's next open is not answered before the sender signals, whatever the load. The sender gives a permit
        // after each signal, once the handler has run: the held event passes, the listener answers the restarted open
        // and then waits again at the event of that open. The permit waits for the handler because a signal only wakes
        // the task: if the listener received the open in the time before the task runs, the kernel would throw away the
        // listener's answer, restart the call, and the one open would give two events (two answers) for one permit.
        // The loops end by the open that the listener answers and by the handler, never by a clock.
        let stat_file = format!("/proc/{tgid}/task/{tid}/stat");
        // read again and again, so that the sender makes no notified call of its own (it would wait for the listener)
        let stat = open_ro(&stat_file);
        assert!(stat >= 0, "open of {stat_file}: errno {}", -stat);
        let up = Arc::new(AtomicUsize::new(0));
        let sender_up = up.clone();
        let started = Arc::new(AtomicUsize::new(0));
        let done = Arc::new(AtomicUsize::new(0));
        let sent = Arc::new(AtomicUsize::new(0));
        let (seen_started, seen_done, count, held) =
            (started.clone(), done.clone(), sent.clone(), permits.clone());
        let sender = saman::spawn_thread("njosn-test-signals", move |_b| {
            // one call of the sender's own, before the hold: the listener learns the new task (an event before the
            // answer of the next call) while every event still passes, and the sender makes no call after it
            open_ro("/tmp/njosn-hold-sender");
            sender_up.store(1, Ordering::Release);
            for i in 0..1000 {
                while seen_started.load(Ordering::Acquire) <= i {
                    std::thread::yield_now();
                }
                loop {
                    let mut text = [0u8; 256];
                    // SAFETY: a read at offset 0 of an open file into a buffer of the length given.
                    let n = unsafe { libc::pread(stat, text.as_mut_ptr().cast(), text.len(), 0) };
                    let state = usize::try_from(n)
                        .ok()
                        .and_then(|n| std::str::from_utf8(&text[..n]).ok())
                        .and_then(|s| s.rfind(')').map(|p| s[p + 1..].trim_start().chars().next()))
                        .flatten();
                    if matches!(state, Some('S' | 'D')) {
                        let before = HANDLED.load(Ordering::Acquire);
                        // SAFETY: a signal to the work thread.
                        unsafe { libc::syscall(libc::SYS_tgkill, tgid, tid, libc::SIGUSR1) };
                        count.fetch_add(1, Ordering::Release);
                        // the task is asleep in the call with no answer (the listener is held), so it runs the handler
                        // without the listener
                        while HANDLED.load(Ordering::Acquire) == before {
                            std::thread::yield_now();
                        }
                        held.permits.fetch_add(1, Ordering::AcqRel);
                        break;
                    }
                    std::thread::yield_now();
                }
                while seen_done.load(Ordering::Acquire) <= i {
                    std::thread::yield_now();
                }
            }
        })
        .unwrap();
        while up.load(Ordering::Acquire) == 0 {
            std::thread::yield_now();
        }
        // the collector closes the permits at the first of these; the listener then waits at the event of the second,
        // so the first storm open is held too
        open_ro("/tmp/njosn-hold-ready-1");
        open_ro("/tmp/njosn-hold-ready-2");
        for i in 0..1000 {
            started.store(i + 1, Ordering::Release);
            open_ro(&format!("/tmp/njosn-storm-{i}"));
            done.store(i + 1, Ordering::Release);
        }
        assert!(saman::join(b, sender).is_ok());
        // every open was signalled while its task waited for the answer (a task is asleep only in the notified call)
        let n = sent.load(Ordering::Acquire);
        assert_eq!(n, 1000, "{n} signals");
    });
    let distinct: std::collections::BTreeSet<_> = seen
        .calls()
        .into_iter()
        .filter_map(|c| c.path.as_ref())
        .filter(|p| p.to_string_lossy().starts_with("/tmp/njosn-storm-"))
        .collect();
    assert_eq!(distinct.len(), 1000, "{:?}", seen.ended);
}

/// A task that unshares its mount view is a view the recorder cannot resolve.
#[test]
fn r08_unshare_m_gives_foreign_view() {
    let (seen, code) = run(CallSet::Reads, |_b| {
        let status = cstr("/proc/self/status");
        fork_wait(|| {
            // SAFETY: a plain call.
            if unsafe { libc::unshare(libc::CLONE_NEWUSER | libc::CLONE_NEWNS) } != 0 {
                return 100 + errno().min(100);
            }
            open_c(&status);
            0
        })
    });
    assert_eq!(
        code,
        0,
        "unshare(CLONE_NEWUSER | CLONE_NEWNS) refused with errno {}",
        code - 100
    );
    assert!(
        seen.losses(LossReason::ForeignView) >= 1,
        "{:?}",
        seen.events
    );
}

/// A link on the way is an entry of its own, then the target.
#[test]
fn r09_a_symlink_in_tmp_to_a_tracked_file_gives_two_entries() {
    let (_t, root) = tree();
    let link = root.join("link");
    let at = link.to_string_lossy().into_owned();
    let (seen, ()) = run(CallSet::Opens, move |_b| {
        let fd = open_ro(&at);
        assert!(fd >= 0);
        close(fd);
    });
    let c = seen.call_at(link.to_str().unwrap()).expect("the open");
    let r: Vec<_> = c
        .resolved
        .iter()
        .map(|x| (x.path.clone(), x.link, x.exists))
        .collect();
    assert_eq!(
        r,
        vec![
            (link.clone(), true, true),
            (root.join("target.txt"), false, true)
        ]
    );
}

/// A new symlink is a `Change` of a new path.
#[test]
fn r10_a_symlink_made_under_the_tree_gives_tree_changed() {
    let (_t, root) = tree();
    let new = root.join("made");
    let at = cstr(new.to_str().unwrap());
    let (seen, ()) = run(CallSet::Reads, move |_b| {
        let t = cstr("target.txt");
        // SAFETY: valid C strings.
        assert_eq!(unsafe { libc::symlink(t.as_ptr(), at.as_ptr()) }, 0);
    });
    let c = seen
        .call_at(new.to_str().unwrap())
        .expect("the symlink call");
    assert_eq!((c.kind, c.flags), (CallKind::Change, 1), "{c:?}");
}

/// A relative path is read with its base: the working directory of the task.
#[test]
fn r15_a_container_tasks_cwd_reads_as_the_inside_path() {
    let (_t, root) = tree();
    let dir = cstr(root.to_str().unwrap());
    let (seen, ()) = run(CallSet::Opens, move |_b| {
        // SAFETY: a valid C string.
        assert_eq!(unsafe { libc::chdir(dir.as_ptr()) }, 0);
        assert!(open_ro("target.txt") >= 0);
    });
    let c = seen.call_at("target.txt").expect("the open");
    assert_eq!(c.base.as_deref(), Some(root.as_path()));
    assert_eq!(
        c.resolved.last().map(|r| r.path.clone()),
        Some(root.join("target.txt"))
    );
}

/// A link loop and a path that is too long: the call goes on (the kernel's own errno), and the loss is typed.
#[test]
fn r22_a_symlink_loop_gives_unread_path_and_continues() {
    let (_t, root) = tree();
    let looped = root.join("loop1").to_string_lossy().into_owned();
    let (seen, (e1, e2)) = run(CallSet::Opens, move |_b| {
        let a = open_ro(&looped);
        let b = open_ro(&"a".repeat(5000));
        (-a, -b)
    });
    assert_eq!((e1, e2), (libc::ELOOP, libc::ENAMETOOLONG));
    assert!(
        seen.losses(LossReason::UnreadPath) >= 2,
        "{:?}",
        seen.events
    );
    // the loop itself is the cause of one of them: the loss names its path
    assert!(
        seen.events.iter().any(|e| matches!(e, Event::Loss { loss, .. }
            if loss.reason == LossReason::UnreadPath && loss.path.as_deref() == Some(root.join("loop1").to_str().unwrap()))),
        "{:?}",
        seen.events
    );
}

/// `prctl(PR_SET_NO_NEW_PRIVS)` and a plain, unmarked filter that asks for a listener: the errno, or 0 and an fd.
fn raw_listener_install() -> i32 {
    // SAFETY: plain calls; the program is one `RET_ALLOW`.
    unsafe {
        libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0);
        let prog = [libc::sock_filter {
            code: 0x06,
            jt: 0,
            jf: 0,
            k: 0x7fff_0000,
        }];
        let fprog = libc::sock_fprog {
            len: 1,
            filter: prog.as_ptr().cast_mut(),
        };
        let r = libc::syscall(
            libc::SYS_seccomp,
            libc::SECCOMP_SET_MODE_FILTER,
            libc::SECCOMP_FILTER_FLAG_NEW_LISTENER,
            &fprog as *const libc::sock_fprog,
        );
        if r < 0 { errno() } else { 0 }
    }
}

/// A nested install gets its subtree; the outer keeps all of it.
#[test]
fn r06_a_nested_install_gets_its_subtree_and_the_outer_keeps_it() {
    trace_on();
    r06_once();
}

/// r06 fifty times in one process: its races (an answered open whose task exits first, a hello that comes with the
/// stop) came back three times in single runs (runs cd-c2, b11-c41b, c43-pre1).
#[test]
fn r06b_a_nested_install_holds_over_fifty_runs() {
    trace_on();
    for _ in 0..50 {
        trace_clear();
        r06_once();
    }
}

fn r06_once() {
    let _watch = watch();
    let (outer, inner) = saman::entry(|b| {
        let (fd_tx, fd_rx) = mpsc::channel();
        let (inner_tx, inner_rx) = mpsc::channel();
        // the inner task goes on only when its supervisor listens: the outer sends nothing before the inner's hello, and
        // ends its streams when every task is gone (the hand-off of a real inner supervisor waits the same way)
        let (go_tx, go_rx) = mpsc::channel::<()>();
        // kept until both listeners have ended (see `run_hooked`)
        let work = saman::spawn_thread("njosn-test-work", move |b| {
            let fd = njosn::install(&install_opts(CallSet::Reads)).expect("outer install");
            fd_tx.send(fd).unwrap();
            // a sibling that is outside the inner subtree
            let sibling = saman::spawn_thread("njosn-test-b", |_b| {
                open_ro("/y");
            })
            .unwrap();
            let a = saman::spawn_thread("njosn-test-a", move |b| {
                let fd = njosn::install(&install_opts(CallSet::Opens)).expect("inner install");
                inner_tx.send(fd).unwrap();
                saman::recv(b, &go_rx).expect("the inner supervisor listens");
                open_ro("/x");
            })
            .unwrap();
            assert!(saman::join(b, sibling).is_ok() && saman::join(b, a).is_ok());
        })
        .unwrap();
        let outer_fd = saman::recv(b, &fd_rx).unwrap();
        let (tx, rx) = mpsc::sync_channel(4096);
        let (mut collector, events) = collect(rx);
        let outer = Listener::start(outer_fd, Options::default(), tx).unwrap();
        let inner_fd = saman::recv(b, &inner_rx).unwrap();
        let (itx, irx) = mpsc::sync_channel(4096);
        let (mut icollector, ievents) = collect(irx);
        let inner_listener = Listener::start(inner_fd, Options::default(), itx).unwrap();
        go_tx.send(()).unwrap();
        let inner_ended = inner_listener.join();
        assert_ne!(icollector.wait_blocking(), saman::tree::End::Panicked);
        let inner = Seen {
            events: std::mem::take(&mut *saman::lock(&ievents)),
            ended: inner_ended,
        };
        let ended = outer.join();
        assert_ne!(collector.wait_blocking(), saman::tree::End::Panicked);
        let outer = Seen {
            events: std::mem::take(&mut *saman::lock(&events)),
            ended,
        };
        assert!(saman::join(b, work).is_ok());
        (outer, inner)
    })
    .unwrap();
    assert!(
        inner.call_at("/x").is_some(),
        "{:?} ended {:?}; outer {:?}\n{}",
        inner.events,
        inner.ended,
        outer.events,
        trace_text()
    );
    assert!(inner.call_at("/y").is_none(), "{:?}", inner.events);
    assert!(
        outer.call_at("/x").is_some() && outer.call_at("/y").is_some(),
        "{:?}",
        outer.events
    );
    assert_eq!(inner.ended.error, None);
}

/// R8: `openat2` with `RESOLVE_IN_ROOT` makes an absolute path relative to the descriptor, which the recorder does not
/// read: a typed loss, never a key for the wrong path.
#[test]
fn r24_openat2_in_root_is_a_typed_loss() {
    let (_t, root) = tree();
    let dir = cstr(root.to_str().unwrap());
    let (seen, ()) = run(CallSet::Opens, move |_b| {
        // SAFETY: valid C strings; `open_how` is three words (flags, mode, resolve), 24 bytes.
        unsafe {
            let d = libc::open(dir.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY);
            assert!(d >= 0);
            let how: [u64; 3] = [libc::O_RDONLY as u64, 0, 0x10];
            let p = cstr("/target.txt");
            let fd = libc::syscall(libc::SYS_openat2, d, p.as_ptr(), how.as_ptr(), 24usize);
            assert!(fd >= 0, "{}", errno());
            libc::close(fd as i32);
            libc::close(d);
        }
    });
    assert!(
        seen.losses(LossReason::UnreadPath) >= 1,
        "{:?}",
        seen.events
    );
}

/// A second install under a subscription, and an unmarked program, get `EBUSY`; the unmarked one is a typed loss.
#[test]
fn r07_a_second_install_in_a_subscription_and_an_unmarked_program_get_ebusy() {
    trace_on();
    let (seen, (second, unmarked)) = run(CallSet::Reads, |b| {
        let a = saman::spawn_thread("njosn-test-a", |_b| {
            let first = njosn::install(&install_opts(CallSet::Opens)).expect("the nested install");
            let second = njosn::install(&install_opts(CallSet::Opens))
                .err()
                .and_then(|e| e.raw_os_error());
            drop(first);
            second
        })
        .unwrap();
        let t2 = saman::spawn_thread("njosn-test-b", |_b| raw_listener_install()).unwrap();
        (saman::join(b, a).unwrap(), saman::join(b, t2).unwrap())
    });
    assert_eq!(second, Some(libc::EBUSY), "{}", trace_text());
    assert_eq!(unmarked, libc::EBUSY);
    assert_eq!(
        seen.losses(LossReason::ListenerRefused),
        1,
        "{:?}",
        seen.events
    );
}

/// An unmarked install is a typed loss also when a sibling thread holds a subscription already (c21: r07 lost the race
/// between the two threads, and the kernel's `EBUSY` came with no loss).
#[test]
fn r07b_an_unmarked_install_beside_a_subscription_is_a_typed_loss() {
    let (seen, unmarked) = run(CallSet::Reads, |b| {
        let (up_tx, up_rx) = mpsc::channel::<()>();
        let (down_tx, down_rx) = mpsc::channel::<()>();
        let a = saman::spawn_thread("njosn-test-a", move |b| {
            let first = njosn::install(&install_opts(CallSet::Opens)).expect("the nested install");
            up_tx.send(()).unwrap();
            saman::recv(b, &down_rx).expect("the go");
            drop(first);
        })
        .unwrap();
        saman::recv(b, &up_rx).expect("the subscription is held");
        let t2 = saman::spawn_thread("njosn-test-b", |_b| raw_listener_install()).unwrap();
        let unmarked = saman::join(b, t2).unwrap();
        down_tx.send(()).unwrap();
        saman::join(b, a).unwrap();
        unmarked
    });
    assert_eq!(unmarked, libc::EBUSY);
    assert_eq!(
        seen.losses(LossReason::ListenerRefused),
        1,
        "{:?}",
        seen.events
    );
}

/// R4: the end of a job waits, on the kernel's own notice, for the last traced task to go (a daemon such as the sccache
/// server goes with its container a moment after the command): `wait_gone` is false while a task lives and true when the
/// last one is gone.
#[test]
fn r23_wait_gone_waits_for_the_last_task() {
    let _watch = watch();
    saman::entry(|b| {
        let (fd_tx, fd_rx) = mpsc::channel();
        let (up_tx, up_rx) = mpsc::channel::<()>();
        let (go_tx, go_rx) = mpsc::channel::<()>();
        // kept until the listener has ended (see `run_hooked`)
        let work = saman::spawn_thread("njosn-test-work", move |b| {
            let fd = njosn::install(&install_opts(CallSet::Reads)).expect("install");
            fd_tx.send(fd).expect("the fd");
            let held = saman::spawn_thread("njosn-test-held", move |b| {
                up_tx.send(()).expect("up");
                saman::recv(b, &go_rx).expect("the go");
            })
            .unwrap();
            saman::join(b, held).unwrap();
        })
        .unwrap();
        let fd = saman::recv(b, &fd_rx).expect("the work thread installed the filter");
        let (tx, rx) = mpsc::sync_channel(4096);
        let (mut collector, _events) = collect(rx);
        let listener = Listener::start(fd, Options::default(), tx).expect("start");
        saman::recv(b, &up_rx).expect("a task is held");
        assert!(
            !listener.wait_gone(std::time::Duration::from_millis(100)),
            "a task is alive"
        );
        go_tx.send(()).expect("the go");
        assert!(
            listener.wait_gone(std::time::Duration::from_secs(20)),
            "the last task went"
        );
        listener.join();
        assert_ne!(collector.wait_blocking(), saman::tree::End::Panicked);
        assert!(saman::join(b, work).is_ok());
    })
    .unwrap();
}

/// gleipnir's hand-off order under an outer recorder: install, send the fd, listen on the received fd. The events are
/// those of no outer, and a second install is `EBUSY`. (The full proof is gleipnir's own `tests/trace.rs` in a traced
/// run.)
#[test]
fn r16_a_gleipnir_style_hand_off_is_unchanged_under_an_outer_recorder() {
    let _watch = watch();
    let (outer, inner) = saman::entry(|b| {
        let (fd_tx, fd_rx) = mpsc::channel();
        let (inner_tx, inner_rx) = mpsc::channel();
        // the task goes on only when its supervisor listens: the outer ends its streams when every task is gone, and a
        // task that ends before the supervisor's hello makes that hello fail (as in r06)
        let (go_tx, go_rx) = mpsc::channel::<()>();
        // kept until both listeners have ended (see `run_hooked`)
        let work = saman::spawn_thread("njosn-test-work", move |b| {
            let fd = njosn::install(&install_opts(CallSet::Reads)).expect("outer install");
            fd_tx.send(fd).unwrap();
            let a = saman::spawn_thread("njosn-test-a", move |b| {
                let fd =
                    njosn::install(&install_opts(CallSet::Opens)).expect("the hand-off install");
                inner_tx.send(fd).unwrap();
                saman::recv(b, &go_rx).expect("the inner supervisor listens");
                assert_eq!(
                    njosn::install(&install_opts(CallSet::Opens))
                        .err()
                        .and_then(|e| e.raw_os_error()),
                    Some(libc::EBUSY)
                );
                open_ro("/handoff");
            })
            .unwrap();
            assert!(saman::join(b, a).is_ok());
        })
        .unwrap();
        let outer_fd = saman::recv(b, &fd_rx).unwrap();
        let (tx, rx) = mpsc::sync_channel(4096);
        let (mut collector, events) = collect(rx);
        let outer = Listener::start(outer_fd, Options::default(), tx).unwrap();
        let inner_fd = saman::recv(b, &inner_rx).unwrap();
        let (itx, irx) = mpsc::sync_channel(4096);
        let (mut icollector, ievents) = collect(irx);
        let inner_listener = Listener::start(inner_fd, Options::default(), itx).unwrap();
        go_tx.send(()).unwrap();
        let inner_ended = inner_listener.join();
        assert_ne!(icollector.wait_blocking(), saman::tree::End::Panicked);
        let inner = Seen {
            events: std::mem::take(&mut *saman::lock(&ievents)),
            ended: inner_ended,
        };
        let ended = outer.join();
        assert_ne!(collector.wait_blocking(), saman::tree::End::Panicked);
        assert!(saman::join(b, work).is_ok());
        (
            Seen {
                events: std::mem::take(&mut *saman::lock(&events)),
                ended,
            },
            inner,
        )
    })
    .unwrap();
    assert!(
        inner.call_at("/handoff").is_some(),
        "{:?} ended {:?}\n{}",
        inner.events,
        inner.ended,
        trace_text()
    );
    assert!(outer.call_at("/handoff").is_some());
}

/// A `connect` to the loopback comes with the task that listens there, found while the call waits.
#[test]
fn r23_a_loopback_connect_names_the_task_that_listens() {
    let (seen, (addr, me)) = run(CallSet::Reads, |b| {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let c = eitri::socket::connect_tcp(b, addr).unwrap();
        std::hint::black_box((&l, &c));
        (addr, std::process::id())
    });
    let call = seen
        .calls()
        .into_iter()
        .find(|c| c.kind == CallKind::Socket && c.addr == Some(SockAddr::Inet(addr)))
        .expect("the connect");
    let owner = seen
        .events
        .iter()
        .find_map(|e| match e {
            Event::Owner { call: s, owner } if *s == call.seq => Some(*owner),
            _ => None,
        })
        .expect("an owner event");
    assert_eq!(owner.map(|o| o.tgid), Some(me));
}

/// The receive of one notification that the test itself answers; `EINTR` is tried again.
fn recv_notif(fd: i32) -> libc::seccomp_notif {
    let mut n: libc::seccomp_notif = unsafe_zeroed();
    loop {
        // SAFETY: an ioctl on a listener fd with a struct seccomp_notif that we own.
        let r = unsafe { libc::ioctl(fd, libc::SECCOMP_IOCTL_NOTIF_RECV as _, &mut n) };
        if r == 0 {
            return n;
        }
        assert_eq!(errno(), libc::EINTR, "the receive");
    }
}

/// Answer notification `id` with `continue`: the errno of a refused answer (`ENOENT`: the kernel removed the call).
fn send_continue(fd: i32, id: u64) -> Result<(), i32> {
    let resp = libc::seccomp_notif_resp {
        id,
        val: 0,
        error: 0,
        flags: libc::SECCOMP_USER_NOTIF_FLAG_CONTINUE as u32,
    };
    // SAFETY: an ioctl on a listener fd with a struct seccomp_notif_resp.
    let r = unsafe { libc::ioctl(fd, libc::SECCOMP_IOCTL_NOTIF_SEND as _, &resp) };
    if r == 0 { Ok(()) } else { Err(errno()) }
}

/// The state letter of a thread (`S`: an interruptible sleep, `D`: an uninterruptible or killable one).
fn task_state(b: &saman::Blocking, tgid: i32, tid: i32) -> Option<char> {
    let stat = eitri::read_string(
        b,
        Path::new(&format!("/proc/{tgid}/task/{tid}/stat")),
        1 << 12,
    )
    .ok()?;
    let at = stat.rfind(')')?;
    stat[at + 1..].trim_start().chars().next()
}

/// What a signal after the receive did to an open under a listener made with `opts`.
struct AfterSignal {
    /// The handler ran before the answer: the kernel gave up the call (it restarts, `SA_RESTART`).
    handled_before_answer: bool,
    /// The answer to the received notification.
    answer: Result<(), i32>,
    /// The handler ran in the end.
    handled: usize,
    /// The open's result: an fd, or the negated errno.
    opened: i32,
}

/// The test receives the work thread's open itself, then signals the thread (`SIGUSR1`, `SA_RESTART`), then answers.
/// With the killable wait the thread sleeps killable from the receive: the signal stays pending, and the answer goes
/// to the call. Without it the signal wakes the thread, the kernel removes the call, the handler runs and the open
/// restarts as a new notification. The wait for one of the two ends by the handler or the thread's state, never by a
/// clock. The rest of the thread's calls (the restarted open, its exit) go to njosn's listener.
fn signal_after_the_receive(opts: InstallOptions) -> AfterSignal {
    let _watch = watch();
    static HANDLED: AtomicUsize = AtomicUsize::new(0);
    extern "C" fn handler(_: i32) {
        HANDLED.fetch_add(1, Ordering::AcqRel);
    }
    saman::entry(|b| {
        let (fd_tx, fd_rx) = mpsc::channel();
        let (ptr_tx, ptr_rx) = mpsc::channel();
        let (res_tx, res_rx) = mpsc::channel();
        let work = saman::spawn_thread("njosn-test-work", move |_b| {
            let mut act: libc::sigaction = unsafe_zeroed();
            act.sa_sigaction = handler as extern "C" fn(i32) as usize;
            act.sa_flags = libc::SA_RESTART;
            // SAFETY: a handler that only adds to an atomic.
            assert_eq!(
                unsafe { libc::sigaction(libc::SIGUSR1, &act, std::ptr::null_mut()) },
                0
            );
            // a path that exists: the answer is `continue`, so the kernel then does the open
            let path = cstr("/proc/self/status");
            let fd = njosn::install(&opts).expect("install");
            fd_tx.send(fd).expect("the fd");
            ptr_tx.send(path.as_ptr() as u64).expect("the path");
            let got = open_c(&path);
            if got >= 0 {
                close(got);
            }
            res_tx.send(got).expect("the result");
        })
        .unwrap();
        let fd = saman::recv(b, &fd_rx).expect("the work thread installed the filter");
        let ptr = saman::recv(b, &ptr_rx).expect("the path's address");
        let raw = std::os::fd::AsRawFd::as_raw_fd(&fd);
        // the C library opens with `openat(AT_FDCWD, path, …)`; a call before it is answered at once
        let n = loop {
            let n = recv_notif(raw);
            if i64::from(n.data.nr) == libc::SYS_openat && n.data.args[1] == ptr {
                break n;
            }
            assert_eq!(send_continue(raw, n.id), Ok(()));
        };
        let (tgid, tid) = (std::process::id() as i32, n.pid as i32);
        let before = HANDLED.load(Ordering::Acquire);
        // SAFETY: a signal to the work thread, which waits in the received open.
        unsafe { libc::syscall(libc::SYS_tgkill, tgid, tid, libc::SIGUSR1) };
        let handled_before_answer = loop {
            if HANDLED.load(Ordering::Acquire) != before {
                break true;
            }
            if task_state(b, tgid, tid) == Some('D') {
                break false;
            }
            std::thread::yield_now();
        };
        let answer = send_continue(raw, n.id);
        let (tx, rx) = mpsc::sync_channel(4096);
        let (mut collector, _events) = collect(rx);
        let listener = Listener::start(fd, Options::default(), tx).expect("start");
        listener.join();
        assert_ne!(collector.wait_blocking(), saman::tree::End::Panicked);
        let opened = saman::recv(b, &res_rx).expect("the work thread ended with a result");
        assert!(saman::join(b, work).is_ok());
        AfterSignal {
            handled_before_answer,
            answer,
            handled: HANDLED.load(Ordering::Acquire) - before,
            opened,
        }
    })
    .unwrap()
}

/// A recorder on a kernel with the killable wait (5.19 or later): a signal after the receive does not restart the call.
/// The answer goes to the call, and the handler runs after it.
#[test]
fn r25_a_signal_after_the_receive_does_not_restart_a_recorders_call() {
    let features = njosn::probe::kernel();
    assert!(
        features.wait_killable,
        "this test needs a kernel of 5.19 or later: {features:?}"
    );
    let opts = InstallOptions::recorder(CallSet::Opens, &features);
    assert!(opts.wait_killable, "{opts:?}");
    let got = signal_after_the_receive(opts);
    assert!(
        !got.handled_before_answer,
        "the signal interrupted the received call"
    );
    assert_eq!(got.answer, Ok(()), "the answer did not reach the call");
    assert_eq!(got.handled, 1, "the handler runs once, after the answer");
    assert!(got.opened >= 0, "the open: errno {}", -got.opened);
}

/// A recorder on a kernel without the killable wait (older than 5.19) keeps the present path: a signal after the
/// receive gives up the call, the late answer finds it removed (`ENOENT`), and the open restarts and still succeeds.
#[test]
fn r25b_without_the_killable_wait_a_signal_after_the_receive_restarts_the_call() {
    let older = njosn::probe::Features {
        wait_killable: false,
        ..njosn::probe::kernel()
    };
    let opts = InstallOptions::recorder(CallSet::Opens, &older);
    assert!(!opts.wait_killable, "{opts:?}");
    let got = signal_after_the_receive(opts);
    assert!(
        got.handled_before_answer,
        "the signal waited for the answer"
    );
    assert_eq!(got.answer, Err(libc::ENOENT));
    assert_eq!(got.handled, 1);
    assert!(got.opened >= 0, "the open: errno {}", -got.opened);
}
