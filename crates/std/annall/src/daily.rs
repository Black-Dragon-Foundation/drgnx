//! The hub's log (design 11): tracing as JSON lines to `<dir>/hub-YYYY-MM-DD.jsonl` (UTC days, 0600, the newest 7
//! kept), written by tracing-appender's non-blocking worker; warnings and errors also to stderr, with `<4>` / `<3>`
//! priority prefixes when `JOURNAL_STREAM` says stderr is the journal, through a worker of their own too (a stderr that
//! does not drain holds no hub thread; lines a full queue drops are counted and told, [`to_stderr`]).  The level comes from
//! `DRGNX_RATATOSKR_LOG` (a `Targets` string such as `info` or `warn,ratatoskr::conn=debug`; default `info`, Loro's crates
//! `warn`).  Never logged: the cap, keys, params.  The one other place a subscriber is set up is [`crate::init`].

use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// How many daily files are kept.
pub const KEEP: usize = 7;

/// Flushes the log when dropped (at the end of `serve`): the lines stderr dropped are told first, then both queues
/// are written out.
pub struct Guard {
    stderr: ToStderr,
    _stderr_flush: Flush,
    _file: tracing_appender::non_blocking::WorkerGuard,
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.stderr.send(None, b"");
    }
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
    let (file, guard) = tracing_appender::non_blocking(Daily::open(b, dir, name)?);
    let targets = targets(&std::env::var("DRGNX_RATATOSKR_LOG").unwrap_or_default())?;
    let journal = std::env::var_os("JOURNAL_STREAM").is_some();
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
        CAPTURE.with(|c| {
            if let Some(buf) = &*c.borrow() {
                saman::lock(buf).extend_from_slice(b);
            }
        });
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Tests only: capture this thread's log lines (TRACE and up, JSON).  The subscriber is the global one, for every
/// test thread: a subscriber scoped to one thread misses events whose call site another test thread hit first
/// (tracing caches each call site's interest across threads).  The hub's dispatch tests and the browser broker's
/// log test use it.
#[cfg(any(test, feature = "test-support"))]
pub fn capture() -> std::sync::Arc<std::sync::Mutex<Vec<u8>>> {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        let subscriber = tracing_subscriber::fmt()
            .json()
            .with_max_level(tracing::Level::TRACE)
            .with_writer(|| ThreadLog)
            .finish();
        tracing::subscriber::set_global_default(subscriber).expect("the only global subscriber");
    });
    let buf = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    CAPTURE.with(|c| *c.borrow_mut() = Some(buf.clone()));
    buf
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
