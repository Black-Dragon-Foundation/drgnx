//! The hub's log (design 11): tracing as JSON lines to `<dir>/hub-YYYY-MM-DD.jsonl` (UTC days, 0600, the newest 7
//! kept), written by tracing-appender's non-blocking worker; warnings and errors also to stderr, with `<4>` / `<3>`
//! priority prefixes when `JOURNAL_STREAM` says stderr is the journal, through a worker of their own too (a stderr that
//! does not drain holds no hub thread; lines a full queue drops are counted and told, [`to_stderr`]).  The level comes from
//! `DRGNX_RATATOSKR_LOG` (a `Targets` string such as `info` or `warn,ratatoskr::conn=debug`; default `info`, Loro's crates
//! `warn`).  Never logged: the cap, keys, params.  The one other place a subscriber is set up is [`crate::init`].

use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tracing_appender::non_blocking::{ErrorCounter, NonBlocking};

/// How many daily files are kept.
pub const KEEP: usize = 7;

/// Flushes the log when dropped (at the end of `serve`): the lines stderr dropped are told first, then both queues
/// are written out (the appender's guard waits 100 ms for the file's worker at most: [`flush`] is the wait for its writes).
pub struct Guard {
    stderr: ToStderr,
    _stderr_flush: Flush,
    _file: tracing_appender::non_blocking::WorkerGuard,
}

impl Drop for Guard {
    fn drop(&mut self) {
        // no wait here (a drop takes no token): a process that ends right after its last line calls [`flush`] first
        self.stderr.send(None, b"");
    }
}

/// How long [`flush`] waits for the file's worker at most. The wait ends when the worker has written everything queued to
/// it; this only bounds a disk that does not answer.
pub const FLUSH_WITHIN: Duration = Duration::from_secs(10);

/// What the file log's producers queued and its worker wrote, in lines: [`flush`] waits until the two are equal (a line
/// the full queue dropped is neither: the appender counts those). The worker tells that it wrote through a channel of one
/// place (a full one means a waiter is already told), so a line written between the waiter's look and its wait wakes it,
/// and no write waits for the waiter.
struct Tally {
    queued: AtomicUsize,
    written: AtomicUsize,
    /// The lines the appender's queue could not take (it is lossy: a full queue drops).
    dropped: OnceLock<ErrorCounter>,
    told: SyncSender<()>,
    wake: Mutex<Receiver<()>>,
}

impl Tally {
    fn new() -> Arc<Tally> {
        let (told, wake) = sync_channel(1);
        Arc::new(Tally {
            queued: AtomicUsize::new(0),
            written: AtomicUsize::new(0),
            dropped: OnceLock::new(),
            told,
            wake: Mutex::new(wake),
        })
    }

    /// A line was queued to the worker.
    fn queue(&self) {
        self.queued.fetch_add(1, SeqCst);
    }

    /// The worker wrote a line: the waiter is told.
    fn wrote(&self) {
        self.written.fetch_add(1, SeqCst);
        // a full channel: a waiter has been told and has not looked yet
        // no `done` here: it logs, and a log line from the worker would queue another
        match self.told.try_send(()) {
            Ok(()) | Err(_) => {}
        }
    }

    /// How many lines the worker has not written yet.
    fn pending_lines(&self) -> usize {
        let dropped = self.dropped.get().map_or(0, |d| d.dropped_lines());
        self.queued
            .load(SeqCst)
            .saturating_sub(dropped)
            .saturating_sub(self.written.load(SeqCst))
    }

    /// Whether the worker has lines it has not written yet.
    fn pending(&self) -> bool {
        self.pending_lines() > 0
    }

    /// Waits until the worker has written everything queued, at most WITHIN: whether it has. A false answer is told on
    /// stderr (the log itself is what does not move).
    fn flush(&self, b: &saman::Blocking, within: Duration) -> bool {
        let end = stund::real::instant() + within;
        loop {
            if !self.pending() {
                return true;
            }
            let left = end.saturating_duration_since(stund::real::instant());
            if left.is_zero() {
                crate::err_line(&format!(
                    "annall: the log's writer did not write {} lines within {} s",
                    self.pending_lines(),
                    within.as_secs()
                ));
                return false;
            }
            // a wake (a write), or the end of the bound: the loop looks again
            // told or timed out: the loop looks at the counts again
            match saman::recv_timeout(b, &saman::lock(&self.wake), left) {
                Ok(()) | Err(_) => {}
            }
        }
    }
}

/// The producer side of the file log: each line it takes is counted before the worker has it.
#[derive(Clone)]
struct Queue(NonBlocking, Arc<Tally>);

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Queue {
    type Writer = Queue;

    fn make_writer(&'a self) -> Queue {
        self.clone()
    }
}

impl Write for Queue {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.1.queue();
        self.0.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

/// The worker side: each line written is counted, and the waiter told. The appender's worker gives a line to
/// `write_all`, once.
struct Counted<W>(W, Arc<Tally>);

impl<W: Write> Write for Counted<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.write(buf)
    }

    fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
        let written = self.0.write_all(buf);
        // a line that failed to write is over too: the waiter does not wait on a disk that refuses it
        self.1.wrote();
        written
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

/// The tally of the process's file log (the last one started).
static CURRENT: Mutex<Option<Arc<Tally>>> = Mutex::new(None);

fn current() -> Option<Arc<Tally>> {
    saman::lock(&CURRENT).clone()
}

/// Waits until every line logged so far is in the log's file, at most [`FLUSH_WITHIN`]: whether it is. Every exit path
/// of a process that logs through [`init`] or [`init_named`] calls this before the process ends (a normal end, a forced
/// end): the worker thread that writes the file does not keep the process alive.
pub fn flush(b: &saman::Blocking) -> bool {
    current().is_none_or(|t| t.flush(b, FLUSH_WITHIN))
}

/// The file log's filter: LEVEL (`DRGNX_RATATOSKR_LOG`, a `Targets` string), or by default `info` with Loro at `warn`:
/// loro-internal logs nine info lines for every block it encodes, hundreds a save.
fn targets(level: &str) -> io::Result<tracing_subscriber::filter::Targets> {
    use tracing_subscriber::filter::{LevelFilter, Targets};
    if level.is_empty() {
        Ok(Targets::new()
            .with_default(LevelFilter::INFO)
            .with_target("loro_internal", LevelFilter::WARN)
            .with_target("loro", LevelFilter::WARN))
    } else {
        level.parse::<Targets>().map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("DRGNX_RATATOSKR_LOG={level:?}: {e}"),
            )
        })
    }
}

/// Start logging into DIR (made 0700 by the caller): the hub's log, `hub-YYYY-MM-DD.jsonl`.
pub fn init(b: &saman::Blocking, dir: &Path) -> io::Result<Guard> {
    init_named(b, dir, "hub")
}

/// From now on, [`crate::err_line`]'s lines (`eline!`) go into this process's daily log as warnings, and so to stderr
/// through the log's own worker, never straight to a stderr that may not drain (a runner's `serve`, whose stderr is the
/// hub's ssh pipe). Call it once the log is up ([`init_named`]).
pub fn route_lines() {
    crate::ROUTED.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// [`init`] for another process than the hub (a runner's `serve`): its files are `<dir>/NAME-YYYY-MM-DD.jsonl`, the
/// newest [`KEEP`] kept.
pub fn init_named(b: &saman::Blocking, dir: &Path, name: &str) -> io::Result<Guard> {
    use tracing_subscriber::Layer;
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;
    let tally = Tally::new();
    let (file, guard) =
        tracing_appender::non_blocking(Counted(Daily::open(b, dir, name)?, tally.clone()));
    drop(tally.dropped.set(file.error_counter()));
    let file = Queue(file, tally.clone());
    *saman::lock(&CURRENT) = Some(tally);
    let targets = targets(&stig::var("DRGNX_RATATOSKR_LOG").unwrap_or_default())?;
    let journal = stig::var_os("JOURNAL_STREAM").is_some();
    let (stderr, stderr_flush) = to_stderr(crate::raw_err(), journal, STDERR_LINES);
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::fmt::layer()
                .json()
                .with_writer(file)
                .with_filter(targets),
        )
        .with(stderr_layer(stderr.clone()))
        .try_init()
        .map_err(|e| io::Error::other(format!("cannot start logging: {e}")))?;
    Ok(Guard {
        stderr,
        _stderr_flush: stderr_flush,
        _file: guard,
    })
}

fn today() -> String {
    let secs = stund::wall()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    stund::day(secs)
}

/// How many lines stderr's queue holds before it drops (and counts) them.
const STDERR_LINES: usize = 4096;

/// What a [`ToStderr`]'s queue flushes when dropped.
type Flush = tracing_appender::non_blocking::WorkerGuard;

/// W as the stderr of warnings and errors, each event behind a journal priority (`<3>` error, `<4>` warning) when
/// JOURNAL says it is the journal.  Written by tracing-appender's own thread: a stderr that does not drain (a pipe
/// its reader left full, a file on a disk that waits) holds no hub thread.  The queue holds LINES; a full one drops
/// lines, counted, and the next line that finds room says how many first ("N log lines dropped"), as does the hub's
/// end ([`Guard`]), so a loss is never silent.
fn to_stderr(w: impl Write + Send + 'static, journal: bool, lines: usize) -> (ToStderr, Flush) {
    let (to, flush) = tracing_appender::non_blocking::NonBlockingBuilder::default()
        .lossy(true)
        .buffered_lines_limit(lines)
        .thread_name("ratatoskr-stderr")
        .finish(w);
    let dropped = to.error_counter();
    (
        ToStderr {
            journal,
            to,
            dropped,
            told: std::sync::Arc::default(),
        },
        flush,
    )
}

/// See [`to_stderr`].
#[derive(Clone)]
struct ToStderr {
    journal: bool,
    to: tracing_appender::non_blocking::NonBlocking,
    dropped: tracing_appender::non_blocking::ErrorCounter,
    /// Of the lines dropped, the ones told.
    told: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl ToStderr {
    /// Lines the queue could not take.
    #[cfg(test)]
    fn dropped(&self) -> usize {
        self.dropped.dropped_lines()
    }

    /// Of those, the ones told.
    #[cfg(test)]
    fn told(&self) -> usize {
        self.told.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// BUF behind PREFIX, with the count of the lines dropped since the last told ahead of it (nothing when both are
    /// empty).  A notice the queue drops too is told again with the next line.
    fn send(&self, prefix: Option<&'static str>, buf: &[u8]) {
        use std::sync::atomic::Ordering::SeqCst;
        let (dropped, told) = (self.dropped.dropped_lines(), self.told.load(SeqCst));
        let telling = dropped > told
            && self
                .told
                .compare_exchange(told, dropped, SeqCst, SeqCst)
                .is_ok();
        let mut line = Vec::with_capacity(buf.len() + 64);
        if telling {
            if self.journal {
                line.extend_from_slice(b"<4>");
            }
            line.extend_from_slice(
                format!(
                    "ratatoskr: {} log lines dropped (stderr was full)\n",
                    dropped - told
                )
                .as_bytes(),
            );
        }
        if !buf.is_empty() {
            line.extend_from_slice(prefix.unwrap_or_default().as_bytes());
            line.extend_from_slice(buf);
        }
        if line.is_empty() {
            return;
        }
        crate::done(self.to.clone().write_all(&line), "log");
        if telling && self.dropped.dropped_lines() > dropped {
            self.told.fetch_sub(dropped - told, SeqCst);
        }
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for ToStderr {
    type Writer = Prefixed;

    fn make_writer(&'a self) -> Prefixed {
        Prefixed(None, self.clone())
    }

    fn make_writer_for(&'a self, meta: &tracing::Metadata<'_>) -> Prefixed {
        let prefix = self.journal.then(|| {
            if *meta.level() == tracing::Level::ERROR {
                "<3>"
            } else {
                "<4>"
            }
        });
        Prefixed(prefix, self.clone())
    }
}

/// One event's writer: its priority, then the event.
struct Prefixed(Option<&'static str>, ToStderr);

impl Write for Prefixed {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.1.send(self.0.take(), buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// stderr's layer: warnings and errors, without times or targets.
fn stderr_layer<S>(to: ToStderr) -> impl tracing_subscriber::Layer<S>
where
    S: tracing::Subscriber + for<'a> tracing_subscriber::registry::LookupSpan<'a>,
{
    use tracing_subscriber::Layer;
    tracing_subscriber::fmt::layer()
        .with_ansi(false)
        .without_time()
        .with_target(false)
        .with_writer(to)
        .with_filter(tracing_subscriber::filter::LevelFilter::WARN)
}

/// The daily file writer.
struct Daily {
    dir: PathBuf,
    /// The files' name before the day (`hub`, `serve`).
    name: String,
    day: String,
    file: File,
}

impl Daily {
    /// Today's file opened now, so a log that cannot be written stops the start.
    fn open(b: &saman::Blocking, dir: &Path, name: &str) -> io::Result<Daily> {
        let day = today();
        let file = open_day(b, dir, name, &day)?;
        prune(b, dir, name);
        Ok(Daily {
            dir: dir.to_path_buf(),
            name: name.to_string(),
            day,
            file,
        })
    }
}

fn open_day(b: &saman::Blocking, dir: &Path, name: &str, day: &str) -> io::Result<File> {
    eitri::open_append(b, &dir.join(format!("{name}-{day}.jsonl")), Some(0o600))
        .map_err(io::Error::from)
}

/// Keep the newest [`KEEP`] `NAME-YYYY-MM-DD.jsonl` (their names sort by day).
fn prune(b: &saman::Blocking, dir: &Path, name: &str) {
    let prefix = format!("{name}-");
    let mut logs: Vec<PathBuf> = eitri::fs::read_dir(b, dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| {
            let n = e.file_name();
            let n = n.to_string_lossy();
            n.len() == prefix.len() + "YYYY-MM-DD.jsonl".len()
                && n.starts_with(&prefix)
                && n.ends_with(".jsonl")
        })
        .map(|e| e.path())
        .collect();
    logs.sort();
    let extra = logs.len().saturating_sub(KEEP);
    for old in &logs[..extra] {
        crate::done(eitri::fs::remove_file(b, old), "std::fs::remove_file");
    }
}

impl Write for Daily {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let day = today();
        if day != self.day {
            // a file that cannot be opened keeps the old one in use rather than losing the line; this runs on the
            // log's own worker thread (`tracing_appender::non_blocking`), which no runtime owns: it may block
            let opened = saman::entry(|b| {
                let file = open_day(b, &self.dir, &self.name, &day)?;
                prune(b, &self.dir, &self.name);
                Ok::<_, io::Error>(file)
            });
            if let Ok(Ok(f)) = opened {
                self.file = f;
                self.day = day;
            }
        }
        self.file.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

#[cfg(any(test, feature = "test-support"))]
std::thread_local! {
    /// Where the test subscriber writes this thread's log lines, while a test captures them ([`capture`]).
    static CAPTURE: std::cell::RefCell<Option<std::sync::Arc<std::sync::Mutex<Vec<u8>>>>> =
        const { std::cell::RefCell::new(None) };
}

/// Writes to this thread's [`CAPTURE`], or nowhere.
#[cfg(any(test, feature = "test-support"))]
struct ThreadLog;

#[cfg(any(test, feature = "test-support"))]
impl io::Write for ThreadLog {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        let own = CAPTURE.with(|c| {
            if let Some(buf) = &*c.borrow() {
                saman::lock(buf).extend_from_slice(b);
                true
            } else {
                false
            }
        });
        // a thread that captures nothing of its own writes to the shared buffer, when a test asked for it
        if !own && let Some(all) = ALL.get() {
            saman::lock(all).extend_from_slice(b);
        }
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The log lines of every thread that captures nothing of its own, once [`capture_all`] was called.
#[cfg(any(test, feature = "test-support"))]
static ALL: std::sync::OnceLock<std::sync::Arc<std::sync::Mutex<Vec<u8>>>> =
    std::sync::OnceLock::new();

#[cfg(any(test, feature = "test-support"))]
fn init_test_subscriber() {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        let subscriber = tracing_subscriber::fmt()
            .json()
            .with_max_level(tracing::Level::TRACE)
            .with_thread_names(true)
            .with_writer(|| ThreadLog)
            .finish();
        tracing::subscriber::set_global_default(subscriber).expect("the only global subscriber");
    });
}

/// Tests only: capture this thread's log lines (TRACE and up, JSON).  The subscriber is the global one, for every
/// test thread: a subscriber scoped to one thread misses events whose call site another test thread hit first
/// (tracing caches each call site's interest across threads).  The hub's dispatch tests and the browser broker's
/// log test use it.
#[cfg(any(test, feature = "test-support"))]
pub fn capture() -> std::sync::Arc<std::sync::Mutex<Vec<u8>>> {
    init_test_subscriber();
    let buf = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    CAPTURE.with(|c| *c.borrow_mut() = Some(buf.clone()));
    buf
}

/// Tests only: capture the log lines of every thread that does not call [`capture`] itself (the threads that a library
/// starts for the test), in the order they were written, with the thread's name.  One buffer for the process: for a
/// test that runs alone in its process (nextest does so), to show what its helper threads logged when it fails.
#[cfg(any(test, feature = "test-support"))]
pub fn capture_all() -> std::sync::Arc<std::sync::Mutex<Vec<u8>>> {
    init_test_subscriber();
    ALL.get_or_init(|| std::sync::Arc::new(std::sync::Mutex::new(Vec::new())))
        .clone()
}

/// Tests only: a subscriber that writes every event (TRACE and up) to the writer MAKE gives, as JSON lines when JSON. A
/// test sets it for its own scope (`tracing::subscriber::with_default`, `set_default`): the one place a subscriber is
/// built outside the hub's own log.
#[cfg(any(test, feature = "test-support"))]
pub fn subscriber_to<W>(
    make: impl Fn() -> W + Send + Sync + 'static,
    json: bool,
) -> tracing::Dispatch
where
    W: io::Write + 'static,
{
    let base = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(make);
    if json {
        tracing::Dispatch::new(base.json().finish())
    } else {
        tracing::Dispatch::new(base.finish())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use tracing::instrument::WithSubscriber;
    use tracing_subscriber::layer::SubscriberExt;

    #[test]
    fn the_default_level_keeps_loros_diagnostics_out() {
        // loro-internal logs nine info lines per block it encodes (`diagnose_block`): hundreds a save
        let t = targets("").unwrap();
        let info = tracing::Level::INFO;
        assert!(!t.would_enable("loro_internal::oplog::change_store::block_encode", &info));
        assert!(!t.would_enable("loro::doc", &info));
        assert!(t.would_enable("loro_internal::oplog", &tracing::Level::WARN));
        assert!(t.would_enable("ratatoskr::conn", &info));
        // a level asked for is taken as it is
        assert!(
            targets("info")
                .unwrap()
                .would_enable("loro_internal::oplog", &info)
        );
    }

    #[test]
    fn daily_files_are_0600_and_seven_are_kept() {
        saman::entry(|b| {
            use std::os::unix::fs::PermissionsExt;
            let dir = tempfile::tempdir().unwrap();
            for d in 1..=9 {
                eitri::fs::write(
                    b,
                    dir.path().join(format!("hub-2020-01-0{d}.jsonl")),
                    "old\n",
                )
                .unwrap();
            }
            eitri::fs::write(b, dir.path().join("other.txt"), "kept").unwrap();
            let mut w = Daily::open(b, dir.path(), "hub").unwrap();
            w.write_all(b"{\"a\":1}\n").unwrap();
            w.flush().unwrap();
            let today = dir.path().join(format!("hub-{}.jsonl", w.day));
            assert_eq!(eitri::fs::read_to_string(b, &today).unwrap(), "{\"a\":1}\n");
            assert_eq!(
                eitri::fs::metadata(b, &today).unwrap().permissions().mode() & 0o777,
                0o600
            );
            let mut logs: Vec<String> = eitri::fs::read_dir(b, dir.path())
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .filter(|n| n.starts_with("hub-"))
                .collect();
            logs.sort();
            assert_eq!(logs.len(), KEEP, "{logs:?}");
            assert_eq!(logs[0], "hub-2020-01-04.jsonl", "the oldest went first");
            assert!(
                eitri::fs::present(b, dir.path().join("other.txt")),
                "only hub-*.jsonl are pruned"
            );
        })
        .unwrap();
    }

    /// A runner's `serve` (serve frame loop design, item 6): its log is `serve-<day>.jsonl`, and once its lines are
    /// routed an `eline!` lands in it, so a fault on a remote runner names its call.
    #[test]
    fn a_named_log_takes_the_routed_lines() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let guard = init_named(b, dir.path(), "serve").unwrap();
            route_lines();
            crate::eline!("sleipnir serve: the routed line");
            drop(guard);
            let file = dir.path().join(format!("serve-{}.jsonl", today()));
            let text = eitri::fs::read_to_string(b, &file).unwrap_or_default();
            assert!(
                text.contains("sleipnir serve: the routed line"),
                "{}: {text:?}",
                file.display()
            );
        })
        .unwrap();
    }

    /// A file writer that writes a line only when the test lets it: a worker that is behind.
    struct Gated {
        sink: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
        gate: std::sync::mpsc::Receiver<()>,
    }

    impl Write for Gated {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            match saman::entry(|b| saman::recv(b, &self.gate)) {
                Ok(_) | Err(_) => {}
            }
            saman::lock(&self.sink).extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// The lines logged just before a process ends are in the file once `flush` returns: it waits for the worker's writes
    /// (an event, the worker telling each), where the appender's own guard waits 100 ms at most and a process that ends
    /// after it loses the line (the hub's last line, "stop: the tree ended"). While the worker is behind the tally says
    /// lines are pending.
    #[test]
    fn flush_returns_when_the_worker_has_written_every_queued_line() {
        saman::entry(|b| {
            let tally = Tally::new();
            let sink = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let (open, gate) = std::sync::mpsc::channel();
            let (to, _worker) = tracing_appender::non_blocking(Counted(
                Gated {
                    sink: sink.clone(),
                    gate,
                },
                tally.clone(),
            ));
            drop(tally.dropped.set(to.error_counter()));
            let mut queue = Queue(to, tally.clone());
            queue.write_all(b"one\n").unwrap();
            queue.write_all(b"two\n").unwrap();
            assert_eq!(tally.pending_lines(), 2, "the worker has written none");
            assert!(tally.pending());
            open.send(()).unwrap();
            open.send(()).unwrap();
            assert!(tally.flush(b, std::time::Duration::from_secs(30)));
            assert!(!tally.pending());
            assert_eq!(&*saman::lock(&sink), b"one\ntwo\n");
        })
        .unwrap();
    }

    /// The process's file log: a line logged and then `flush` is in the file with the guard still alive (the appender's
    /// guard is what a process drops last).
    #[test]
    fn a_line_logged_before_flush_is_in_the_file() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let guard = init_named(b, dir.path(), "flushed").unwrap();
            tracing::info!("the last line before the end");
            assert!(flush(b));
            let file = dir.path().join(format!("flushed-{}.jsonl", today()));
            let text = eitri::fs::read_to_string(b, &file).unwrap_or_default();
            assert!(
                text.contains("the last line before the end"),
                "{}: {text:?}",
                file.display()
            );
            drop(guard);
        })
        .unwrap();
    }

    fn subscriber(to: &ToStderr) -> impl tracing::Subscriber + Send + Sync {
        tracing_subscriber::registry().with(stderr_layer(to.clone()))
    }

    /// stderr's warnings: a stderr nobody reads holds no hub thread, and the lines its queue could not take are told.
    #[test]
    fn a_stderr_nobody_reads_holds_no_worker_and_its_dropped_lines_are_told() {
        saman::entry(|b2| {
            let (r, w) = std::io::pipe().unwrap();
            let (to, flush) = to_stderr(w, false, 8);
            let rt = saman::Executor::new(1).unwrap();
            // far more than the pipe (64 KiB) and the queue hold, from the runtime's one worker
            let wide = "x".repeat(200);
            let warn = async move {
                for i in 0..2000 {
                    tracing::warn!("line {i} {wide}");
                }
            };
            rt.block_on(rt.spawn("log-test", warn.with_subscriber(subscriber(&to))))
                .unwrap();
            // the worker is free for the next task
            rt.block_on(rt.spawn("log-test-free", async {})).unwrap();
            assert!(to.dropped() > 0, "the queue took every line");
            // the reader comes: a later line that finds room tells the count first
            let read = saman::spawn_thread("annall:log_tests", move |_b| {
                let mut r = r;
                let mut text = String::new();
                r.read_to_string(&mut text).unwrap();
                text
            })
            .unwrap();
            skuld::wait_until("the dropped lines told", 30, || {
                tracing::subscriber::with_default(subscriber(&to), || tracing::warn!("after"));
                (to.told() == to.dropped()).then_some(())
            });
            let dropped = to.dropped();
            drop((to, rt));
            drop(flush);
            let text = saman::join(b2, read).unwrap();
            assert!(text.contains("line 0 x"), "the first lines written");
            let told: usize = text
                .lines()
                .filter_map(|l| l.strip_prefix("ratatoskr: "))
                .filter_map(|l| l.strip_suffix(" log lines dropped (stderr was full)"))
                .map(|n| n.parse::<usize>().unwrap())
                .sum();
            assert_eq!(told, dropped, "every dropped line told once");
        })
        .unwrap();
    }
}
