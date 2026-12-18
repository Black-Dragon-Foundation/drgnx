//! The live recorder (docs/develop/sleipnir.md, "The recorder"): it binds the attempt's socket, takes the shim's listener
//! fd (`pidfd_getfd`), serves it with njosn's answering threads, writes the events to `reads.jsonl` through a bounded queue
//! and, at the end, reduces them ([`super::reduce`]) to one [`Recorded`]. The state of the recording is
//! [`super::record::Recording`], changed only by [`Shared::apply`] (the one writer).
//!
//! No timer except one: the shim's hello must come within [`HELLO_WITHIN`] of its connect, because a peer that vanished
//! after `connect` sends nothing and no event says so.

use std::io::{self, BufRead, BufReader, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use forseti::recorded::{Loss, LossReason, NoTraceReason, Outcome, Recorded};
use njosn::{Event, Listener, Options, TaskId};
use regex::Regex;

use super::record::{RecEvent, Recording, Scope, outcome, transition, waiting};
use super::reduce::reduce;
use crate::linux::jobexec::RecordSpec;

/// The attempt's socket, where the shim connects (mounted at `SOCK_INSIDE`).
pub const SOCK: &str = "njosn.sock";
/// The events, one JSON line each.
pub const READS: &str = "reads.jsonl";
/// The stage's log in the attempt's folder: the shim's report of a connect that failed is in it.
const STAGE_LOG: &str = "log";
/// The most of the stage's log that the end reads for that report (a longer log keeps the reason `NoHandoff`).
const STAGE_LOG_CAP: u64 = 64 << 20;
/// How long a shim that has connected may take to say hello (a one-shot bound: a peer can vanish with no notice).
const HELLO_WITHIN: Duration = Duration::from_secs(10);
/// The queue between the answering threads and the writer: a full queue blocks the answering thread, which has its
/// answer already.
const QUEUE: usize = 8192;
/// How long the end of a job waits for the last traced task to go (a one-shot bound on a task that never ends).
const LAST_TASK_WAIT: Duration = Duration::from_secs(3);

/// A pipe whose write end is closed to wake the accept thread.
struct Wake {
    r: OwnedFd,
    w: Mutex<Option<OwnedFd>>,
}

impl Wake {
    fn new() -> io::Result<Wake> {
        let mut ends = [0 as RawFd; 2];
        // SAFETY: a two-int buffer.
        if unsafe { libc::pipe2(ends.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: two fresh fds that we own.
        let (r, w) = unsafe { (OwnedFd::from_raw_fd(ends[0]), OwnedFd::from_raw_fd(ends[1])) };
        Ok(Wake {
            r,
            w: Mutex::new(Some(w)),
        })
    }

    fn ask(&self) {
        drop(saman::lock(&self.w).take());
    }
}

struct Shared {
    spec: RecordSpec,
    dir: PathBuf,
    state: Mutex<Recording>,
    listener: Mutex<Option<Listener>>,
    writer: Mutex<Option<saman::owner::ThreadEnd>>,
    /// The task of the build step, while it runs.
    step: Mutex<Option<TaskId>>,
    build_step: Option<Regex>,
}

impl Shared {
    /// The one writer of the recording.
    fn apply(&self, e: RecEvent) {
        let mut g = saman::lock(&self.state);
        let now = std::mem::replace(&mut *g, waiting(0));
        *g = transition(now, e);
    }

    /// What the writer thread sees of each event: the scope, and the losses of the recorder itself.
    fn observe(&self, e: &Event) {
        match e {
            Event::Exec { task, argv, .. } => {
                let joined = argv
                    .iter()
                    .map(|a| a.to_string_lossy())
                    .collect::<Vec<_>>()
                    .join(" ");
                let mut step = saman::lock(&self.step);
                if step.is_none()
                    && self
                        .build_step
                        .as_ref()
                        .is_some_and(|re| re.is_match(&joined))
                {
                    *step = Some(*task);
                    drop(step);
                    self.apply(RecEvent::ScopeChanged(Scope::Build));
                }
            }
            Event::Gone { task } => {
                let mut step = saman::lock(&self.step);
                if *step == Some(*task) {
                    *step = None;
                    drop(step);
                    self.apply(RecEvent::ScopeChanged(Scope::Run));
                }
            }
            // a loss of a task is the reducer's (its unit's or the stage's); one with no task is the recorder's own
            Event::Loss { task: None, loss } => self.apply(RecEvent::Loss(loss.clone())),
            _ => {}
        }
    }
}

/// Writes each event of RX as a JSON line to PATH, until RX ends. After a write error it goes on draining (so the answering
/// threads never block on a full queue) and gives the first error at the end. OBSERVE sees every event first.
pub fn write_events(
    b: &saman::Blocking,
    rx: &Receiver<Event>,
    path: &Path,
    mut observe: impl FnMut(&Event),
) -> io::Result<u64> {
    let file = eitri::open_append(b, path, Some(0o600)).map_err(io::Error::from);
    let (mut out, mut failed) = match file {
        Ok(f) => (Some(io::BufWriter::new(f)), None),
        Err(e) => (None, Some(e)),
    };
    let mut n = 0u64;
    while let Ok(e) = saman::recv(b, rx) {
        observe(&e);
        let Some(w) = out.as_mut().filter(|_| failed.is_none()) else {
            continue;
        };
        let wrote = serde_json::to_writer(&mut *w, &e)
            .map_err(io::Error::from)
            .and_then(|()| w.write_all(b"\n"));
        match wrote {
            Ok(()) => n += 1,
            Err(e) => failed = Some(e),
        }
    }
    if let Some(mut w) = out
        && failed.is_none()
        && let Err(e) = w.flush()
    {
        failed = Some(e);
    }
    match failed {
        Some(e) => Err(e),
        None => Ok(n),
    }
}

/// The shim's hello, then its listener fd out of its process (`pidfd_getfd`).
fn take(stream: &std::os::unix::net::UnixStream, nonce: u64) -> io::Result<OwnedFd> {
    stream.set_read_timeout(Some(HELLO_WITHIN))?;
    let mut line = String::new();
    BufReader::new(io::Read::take(stream, 4096)).read_line(&mut line)?;
    let hello: njosn::record::Hello = serde_json::from_str(line.trim()).map_err(io::Error::from)?;
    if hello.nonce != nonce {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "not this attempt's shim",
        ));
    }
    let fd = hello
        .fd
        .ok_or_else(|| io::Error::new(io::ErrorKind::Unsupported, "the shim has no listener"))?;
    let cred = rustix::net::sockopt::socket_peercred(stream).map_err(io::Error::from)?;
    let pidfd = rustix::process::pidfd_open(cred.pid, rustix::process::PidfdFlags::empty())
        .map_err(io::Error::from)?;
    // SAFETY: pidfd_getfd of a number the shim named in its own process; a negative result is an error.
    let got = unsafe { libc::syscall(libc::SYS_pidfd_getfd, pidfd.as_raw_fd(), fd, 0) };
    if got < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a new fd that only we own.
    Ok(unsafe { OwnedFd::from_raw_fd(got as RawFd) })
}

/// A running recorder.
pub struct Recorder {
    shared: Arc<Shared>,
    wake: Arc<Wake>,
    accept: saman::owner::ThreadEnd,
}

impl Recorder {
    /// Binds `DIR/njosn.sock` and waits for the shim in a thread of its own.
    pub fn start(b: &saman::Blocking, dir: &Path, spec: RecordSpec) -> io::Result<Recorder> {
        let sock = dir.join(SOCK);
        // the one writer of the socket's label: this thread, around the bind. With the container's type on the socket the
        // container may connect to it (SELinux refused the helper's own type); where that cannot be set (no SELinux) the
        // socket is made as it was, and the line says so
        let (listener, label) = super::label::with_socket_label(
            b,
            &super::label::sockcreate_path(),
            &crate::linux::podman::trace::socket_label(),
            || eitri::socket::listen_unix(b, &sock),
        );
        if let Some(e) = label {
            tracing::info!(error = %e, "the helper's socket keeps its own SELinux label: the label was not set");
        }
        let listener: UnixListener = listener?;
        // the container's user is not the runner's: the socket is open to connect
        rustix::fs::chmod(&sock, rustix::fs::Mode::from_bits_truncate(0o666))
            .map_err(io::Error::from)?;
        let wake = Arc::new(Wake::new()?);
        let shared = Arc::new(Shared {
            build_step: Regex::new(&spec.trace.tables.build_step)
                .ok()
                .filter(|_| !spec.trace.tables.build_step.is_empty()),
            state: Mutex::new(waiting(spec.nonce)),
            dir: dir.to_path_buf(),
            spec,
            listener: Mutex::new(None),
            writer: Mutex::new(None),
            step: Mutex::new(None),
        });
        let (ask, run) = (wake.clone(), (shared.clone(), wake.clone()));
        let accept = saman::owner::ThreadEnd::start(
            "njosn-accept",
            move || ask.ask(),
            move |_b| serve(&run.0, &run.1, &listener),
        )
        .map_err(io::Error::other)?;
        Ok(Recorder {
            shared,
            wake,
            accept,
        })
    }

    /// Ends the recording and reduces it. Called when the job has ended: the traced tasks are gone by then, so the
    /// listener has ended by itself and the recording is complete; one that is still served is stopped, and says so.
    pub fn finish(mut self, b: &saman::Blocking) -> Recorded {
        let s = self.shared.clone();
        let listener = saman::lock(&s.listener).take();
        // The job has ended, but a task of the traced tree can outlive its command (a cache server that the build started
        // stays up on purpose). Its calls up to now are in the recording: wait for the kernel's notice that none is
        // left, one poll that its last exit wakes. The deadline bounds a task that never ends; there is no event for
        // "it will never end", so a one-shot bound is the only way. Then the end is a stop, and says so.
        if let Some(l) = &listener {
            l.wait_gone(LAST_TASK_WAIT);
        }
        // the kernel says whether a traced task is left (`POLLHUP` when none is): only then is the end a stop
        if listener.as_ref().is_none_or(Listener::tasks_alive) {
            s.apply(RecEvent::Stop);
        }
        let ended = listener.map(|mut l| {
            l.stop();
            l.join()
        });
        let writer = saman::lock(&s.writer).take();
        if let Some(mut w) = writer {
            w.wait_blocking();
        }
        self.wake.ask();
        self.accept.wait_blocking();
        let state = std::mem::replace(&mut *saman::lock(&s.state), waiting(0));
        let state = outcome(&state)
            .cloned()
            .unwrap_or(Outcome::Untraced(NoTraceReason::NoHandoff));
        conclude(b, &s.spec, &s.dir, state, ended)
    }
}

/// The accept loop: one poll on the socket and the wake pipe, no timer.
fn serve(s: &Arc<Shared>, wake: &Wake, listener: &UnixListener) {
    loop {
        let mut fds = [
            libc::pollfd {
                fd: listener.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: wake.r.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // SAFETY: two valid pollfds.
        if unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) } < 0 {
            if io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return;
        }
        if fds[1].revents != 0 {
            return;
        }
        let Ok((mut stream, _)) = listener.accept() else {
            continue;
        };
        // one shim per attempt: a second connection finds the recording taken
        if !matches!(&*saman::lock(&s.state), Recording::Waiting { .. }) {
            drop(stream.write_all(b"no\n"));
            continue;
        }
        let nonce = match &*saman::lock(&s.state) {
            Recording::Waiting { nonce } => *nonce,
            _ => continue,
        };
        match take(&stream, nonce).and_then(|fd| begin(s, fd)) {
            Ok(()) => drop(stream.write_all(b"ready\n")),
            Err(e) => {
                tracing::debug!(error = %e, "the shim's listener was not taken");
                s.apply(RecEvent::NoHandoff);
                drop(stream.write_all(b"no\n"));
            }
        }
    }
}

/// Starts the answering threads on FD and the writer of the events.
fn begin(s: &Arc<Shared>, fd: OwnedFd) -> io::Result<()> {
    let (tx, rx) = mpsc::sync_channel(QUEUE);
    let opts = Options {
        sync_wakeup: true,
        ..Options::default()
    };
    let listener = Listener::start(fd, opts, tx)?;
    *saman::lock(&s.listener) = Some(listener);
    let me = s.clone();
    let path = s.dir.join(READS);
    let writer = saman::owner::ThreadEnd::start(
        "njosn-writer",
        || (),
        move |b| {
            let wrote = write_events(b, &rx, &path, |e| me.observe(e));
            match wrote {
                Err(e) => {
                    tracing::debug!(error = %e, "the recording's file");
                    me.apply(RecEvent::WriterError);
                }
                // every traced task is gone and the queue is empty: the end
                Ok(_) => me.apply(RecEvent::ListenerHup),
            }
        },
    )
    .map_err(io::Error::other)?;
    *saman::lock(&s.writer) = Some(writer);
    s.apply(RecEvent::FdTaken);
    Ok(())
}

/// The events of DIR's file, and how many lines could not be read.
fn events_of(b: &saman::Blocking, path: &Path) -> io::Result<(Vec<Event>, u64)> {
    let f = eitri::fs::open(b, path)?;
    let mut bad = 0;
    let mut out = vec![];
    for l in BufReader::new(f).lines() {
        match l.ok().and_then(|l| serde_json::from_str::<Event>(&l).ok()) {
            Some(e) => out.push(e),
            None => bad += 1,
        }
    }
    Ok((out, bad))
}

/// The recording with nothing in it: why it has none.
pub fn empty(outcome: Outcome) -> Recorded {
    Recorded {
        outcome,
        stage_wide: vec![],
        units: Default::default(),
        compile: Default::default(),
        facts: Default::default(),
        counts: Default::default(),
        aborted: 0,
        answer_ns: vec![],
    }
}

/// The state's outcome and the reducer's, as one.
fn merge(state: Outcome, reduced: Outcome, extra: Vec<Loss>) -> Outcome {
    let mut all: Vec<Loss> = extra;
    match state {
        Outcome::Untraced(r) => return Outcome::Untraced(r),
        Outcome::Incomplete(l) => all.extend(l),
        Outcome::Complete => {}
    }
    if let Outcome::Incomplete(l) = reduced {
        all.extend(l);
    }
    all.sort();
    all.dedup();
    if all.is_empty() {
        Outcome::Complete
    } else {
        Outcome::Incomplete(all)
    }
}

/// The finished recording: what the state says, what the events say and what the listener counted.
pub fn conclude(
    b: &saman::Blocking,
    spec: &RecordSpec,
    dir: &Path,
    state: Outcome,
    ended: Option<njosn::Ended>,
) -> Recorded {
    if let Outcome::Untraced(reason) = state {
        // nobody came: if the shim wrote why it could not connect, the stage's log (in the attempt's folder) says it
        let reason = match reason {
            NoTraceReason::NoHandoff => eitri::read_string(b, &dir.join(STAGE_LOG), STAGE_LOG_CAP)
                .ok()
                .and_then(|log| njosn::record::no_recorder_errno(&log))
                .map_or(reason, NoTraceReason::NoConnect),
            other => other,
        };
        return empty(Outcome::Untraced(reason));
    }
    let tree = Path::new(crate::linux::podman::WORK);
    let (tables, mut losses) = super::tables::load(b, spec, tree);
    let (events, bad) = match events_of(b, &dir.join(READS)) {
        Ok(x) => x,
        Err(_) => (vec![], 1),
    };
    if bad > 0 {
        losses.push(Loss {
            reason: LossReason::Writer,
            path: None,
        });
    }
    // Calls that went on unread (reading off) and a listener that ended with an error are reads that were not seen: a typed
    // loss, not only a count (audit L1)
    if ended
        .as_ref()
        .is_some_and(|e| e.unread > 0 || e.error.is_some())
    {
        losses.push(Loss {
            reason: LossReason::Writer,
            path: None,
        });
    }
    let mut rec = reduce(events.into_iter(), &tables);
    rec.outcome = merge(state, rec.outcome, losses);
    rec.facts = super::facts::collect(b, &spec.trace.facts);
    // the recorder's version is part of every key, whatever facts the pack names (audit F4)
    rec.facts.insert(
        super::facts::RECORDER_KEY.to_string(),
        super::facts::recorder_version(),
    );
    if let Some(e) = ended {
        rec.aborted = e.aborted;
        rec.counts.insert("notifications".into(), e.notifications);
        rec.counts.insert("losses".into(), e.losses);
        rec.answer_ns = e.answer_ns.buckets;
    }
    rec
}

#[cfg(test)]
mod tests {
    mod rk;
}
