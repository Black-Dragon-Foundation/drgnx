//! annall (*annáll*, annals): logging, and the one way to print (docs/develop/standards/logging.md).
//!
//! [`init`] sends `tracing`'s events to a JSON file, `<stig::state()>/log/drgnx.log`, one object per line. Code logs
//! through `tracing`'s macros; an error through [`log_error`] (its kind, sentence, detail and whole source chain, as
//! `Debug`, which `hulda::Secret` redacts); a value that implements `hulda::Redact` through [`redact`]. A command line
//! prints only through [`cli_out`] and [`cli_err`]: `println!` and the rest are denied everywhere else.

use std::io::Write;

pub mod daily;

/// The log file's name, under `<state>/log/`.
pub const LOG_FILE: &str = "drgnx.log";

/// Where the log's lines go.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Sink {
    /// `<state>/log/drgnx.log`.
    #[default]
    File,
    /// This process's stderr: for a child whose stderr the hub keeps in a log of its own (a terminal worker).
    Stderr,
}

/// How the log is set up.
#[derive(Debug, Clone)]
pub struct LogConfig {
    /// The least severe level written.
    pub level: tracing::Level,
    pub sink: Sink,
}

impl Default for LogConfig {
    fn default() -> LogConfig {
        LogConfig {
            level: tracing::Level::INFO,
            sink: Sink::File,
        }
    }
}

/// Keeps the log's writer thread; dropping it flushes what is queued.
pub struct Guard {
    _worker: tracing_appender::non_blocking::WorkerGuard,
}

/// Logging to `<state>/log/drgnx.log` (or stderr, by `cfg.sink`), for the rest of the process. A second call is a [`villa::Kind::Conflict`].
pub fn init(b: &saman::Blocking, cfg: LogConfig) -> villa::Result<Guard> {
    let (writer, worker) = match cfg.sink {
        Sink::File => {
            let dir = stig::state().join("log");
            eitri::fs::create_dir_all(b, &dir).map_err(|e| {
                villa::Error::from(e)
                    .with_detail(format!("creating the log folder {}", dir.display()))
            })?;
            tracing_appender::non_blocking(tracing_appender::rolling::never(&dir, LOG_FILE))
        }
        Sink::Stderr => tracing_appender::non_blocking(std::io::stderr()),
    };
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_max_level(cfg.level)
        .with_writer(writer)
        .finish();
    tracing::subscriber::set_global_default(subscriber)
        .map_err(|e| villa::Error::conflict("Logging is already set up.").with_source(e))?;
    Ok(Guard { _worker: worker })
}

/// The end of a process that started the log ([`daily::init`], [`daily::init_named`], [`init`]), with exit code CODE: the
/// lines logged so far are written first ([`daily::flush`]), then the process exits. The one door out: a bare
/// `std::process::exit` loses the lines still queued, and the standards refuse it in a crate that starts the log.
pub fn end(b: &saman::Blocking, code: i32) -> ! {
    daily::flush(b);
    std::process::exit(code)
}

/// [`end`] for a `main` that returns its code: the lines logged so far are written first, then CODE is the process's.
pub fn ended(b: &saman::Blocking, code: u8) -> std::process::ExitCode {
    daily::flush(b);
    std::process::ExitCode::from(code)
}

/// A command's warnings on stderr as plain lines (no time, target or colour), for a command whose stdout is a wire (an
/// MCP bridge) and whose stderr its host keeps. Whether it took effect: a subscriber already set is kept (false).
pub fn init_cli_warnings() -> bool {
    tracing_subscriber::fmt()
        .with_ansi(false)
        .without_time()
        .with_target(false)
        .with_writer(raw_err)
        .with_max_level(tracing::Level::WARN)
        .try_init()
        .is_ok()
}

/// One error event for E: its kind, its sentence, and everything `Debug` shows (detail and source chain).
pub fn log_error(e: &villa::Error) {
    tracing::error!(kind = e.kind().wire(), error = ?e, "{e}");
}

/// A field value for a `tracing` event that prints V's redacted form: `tracing::info!(token = annall::redact(&t))`.
pub fn redact<T: hulda::Redact + ?Sized>(v: &T) -> tracing::field::DisplayValue<String> {
    tracing::field::display(v.redacted())
}

/// Points this process's stderr and stdout at `/dev/null`, for a program that lets its terminal go: what it and the
/// programs it then starts write goes nowhere, and none of them meets a closed pipe.
#[cfg(unix)]
pub fn detach_output() -> villa::Result<()> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    // SAFETY: open(2) of a NUL-terminated literal.
    let fd = unsafe { libc::open(c"/dev/null".as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    // SAFETY: open just made the descriptor; nothing else owns it.
    let null = unsafe { OwnedFd::from_raw_fd(fd) };
    // stderr first: whoever reads stdout takes its end as the sign that both are gone
    for target in [libc::STDERR_FILENO, libc::STDOUT_FILENO] {
        // SAFETY: dup2 of an open descriptor onto a standard one.
        if unsafe { libc::dup2(null.as_raw_fd(), target) } < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
    }
    Ok(())
}

/// How the standard library's formatted panic messages start: fixed words, so they say what kind of panic it was
/// without quoting a value.
const PANIC_KINDS: [&str; 9] = [
    "attempt to ",
    "begin <= end",
    "byte index",
    "start byte index",
    "end byte index",
    "index out of bounds",
    "range start index",
    "range end index",
    "called `Result::unwrap()`",
];

/// From now on a panic is also one error event in the log, with its place and what kind it was; then what ran at a
/// panic before runs. For a program that lets its terminal go ([`detach_output`]): its log is where a panic stays.
///
/// The message of a `panic!` with no value in it is logged whole. Any other is formatted, that of `expect` too, and
/// can quote a value, a file's text too (a slice out of a string's bounds quotes the string): only its kind is logged
/// ([`PANIC_KINDS`]).
pub fn log_panics() {
    let before = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic| {
        let payload = panic.payload();
        let text = match payload.downcast_ref::<&str>() {
            Some(written) => *written,
            None => payload
                .downcast_ref::<String>()
                .and_then(|s| PANIC_KINDS.into_iter().find(|k| s.starts_with(k)))
                .unwrap_or("a formatted message"),
        };
        let at = panic
            .location()
            .map(ToString::to_string)
            .unwrap_or_default();
        tracing::error!(at, "a panic: {text}");
        before(panic);
    }));
}

/// LINE and a newline on stdout: a command's output.
pub fn cli_out(line: &str) -> villa::Result<()> {
    writeln!(std::io::stdout().lock(), "{line}").map_err(villa::Error::from)
}

/// The process's stdout as a writer, for a command whose output is bytes and not lines (a wire protocol's frames, a
/// key on a pipe): what is written arrives as it is, with nothing added.
pub fn raw_out() -> impl std::io::Write + Send {
    std::io::stdout()
}

/// The process's stderr as a writer: for a diagnostic that is not a line (a prompt waiting for the answer, a log sink
/// handed a writer): what is written arrives as it is, with nothing added.
pub fn raw_err() -> std::io::Stderr {
    std::io::stderr()
}

/// LINE and a newline on stderr: a command's diagnostics.
pub fn cli_err(line: &str) -> villa::Result<()> {
    writeln!(std::io::stderr().lock(), "{line}").map_err(villa::Error::from)
}

/// Whether R succeeded, for a result the caller means to go on past (a best-effort cleanup, a note for a human, a line
/// to a terminal that may be gone). A failure is logged at debug as WHAT that failed, so it is never silent. The error's
/// type is any: a closed channel's carries the message it could not send, which has no business in a log.
pub fn done<T, E>(r: Result<T, E>, what: &str) -> bool {
    let ok = r.is_ok();
    if !ok {
        tracing::debug!(what, "went on past a failure");
    }
    ok
}

/// Whether [`err_line`]'s lines go into the process's log ([`daily::route_lines`]).
static ROUTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// [`cli_err`] for a line that has nobody to tell when it cannot be written (the pipe is closed): the failure is logged
/// at debug and the caller goes on. Once [`daily::route_lines`] is called, the line is a warning in the process's log
/// instead (whose worker also writes it to stderr), so a stderr that does not drain holds no thread. On a thread in a
/// test's log scope (`saman::log_scope`, which `test-support` turns on), the line goes to that scope: it is the stderr of
/// the work the scope stands for (the in-process runner's `serve.err`), never the process's own.
pub fn err_line(line: &str) {
    #[cfg(feature = "test-support")]
    if saman::in_log_scope() {
        tracing::warn!("{line}");
        return;
    }
    if ROUTED.load(std::sync::atomic::Ordering::SeqCst) {
        tracing::warn!("{line}");
        return;
    }
    done(cli_err(line), "a line to stderr");
}

/// [`cli_out`] for a line that has nobody to tell when it cannot be written: the failure is logged at debug and the
/// caller goes on.
pub fn out_line(line: &str) {
    done(cli_out(line), "a line to stdout");
}

/// TEXT on stdout as it is (no newline added), flushed; a stdout that is gone is logged at debug and the caller goes on.
pub fn out_text(text: &str) {
    let mut out = raw_out();
    done(
        out.write_all(text.as_bytes()).and_then(|()| out.flush()),
        "text to stdout",
    );
}

/// `eline!("…{x}")`: a formatted line on stderr, as [`err_line`].
#[macro_export]
macro_rules! eline {
    ($($arg:tt)*) => { $crate::err_line(&format!($($arg)*)) };
}

/// `oline!("…{x}")`: a formatted line on stdout, as [`out_line`].
#[macro_export]
macro_rules! oline {
    ($($arg:tt)*) => { $crate::out_line(&format!($($arg)*)) };
}

/// test-pattern: a panic is caught while the process's log is captured ([`daily::capture`]).
#[cfg(test)]
mod tests {
    #[test]
    fn a_panic_goes_to_the_log_with_its_text_and_place() {
        let log = super::daily::capture();
        super::log_panics();
        assert!(std::panic::catch_unwind(|| panic!("the raster is gone")).is_err());
        let text = String::from_utf8_lossy(&saman::lock(&log)).into_owned();
        assert!(
            text.contains("the raster is gone") && text.contains("annall/src/lib.rs:"),
            "{text}"
        );
    }

    #[test]
    fn a_formatted_panic_keeps_its_kind_and_place_and_not_the_text() {
        let log = super::daily::capture();
        super::log_panics();
        let line = String::from("a é secret");
        // byte 3 is inside the é: the message quotes the whole line
        assert!(std::panic::catch_unwind(|| line.split_at(3).0.len()).is_err());
        let text = String::from_utf8_lossy(&saman::lock(&log)).into_owned();
        // the place is the one in the standard library: `split_at` hands on no caller
        assert!(
            !text.contains("secret") && text.contains("byte index") && text.contains("str/mod.rs:"),
            "{text}"
        );
    }
}
