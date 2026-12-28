# Logging

**The rule.** Code reports through `tracing`, which `annall::init` sends to a JSON file under the state directory. A
command line prints only through `annall::cli_out` and `annall::cli_err`. Nothing else writes to stdout or stderr.

**Doing it right.**

```rust
let _log = annall::init(annall::LogConfig::default())?;   // once, in main; keep the guard
tracing::info!(files = n, "project indexed");
annall::log_error(&err);                                   // kind, sentence, detail and source chain
tracing::info!(token = annall::redact(&secret), "signed in");
annall::cli_out("3 files changed")?;                       // a command's output
annall::raw_out().write_all(&frame)?;                      // a command's output that is bytes, not lines
annall::raw_err().write_all(b"Proceed? [y/N] ")?;          // a diagnostic that is not a line (a prompt), or a log sink's writer
```

- A line with nobody to tell when it cannot be written (the pipe is closed) is `annall::err_line(line)` or
  `annall::out_line(line)`; `annall::eline!("…{x}")` and `annall::oline!` format first, and `annall::out_text(text)` is
  stdout as it is, flushed. A failed write is logged at debug and the caller goes on. `annall::done(result, what)` is the
  same for any result the caller means to go on past: it says whether it succeeded and logs the failure at debug.
- The log is `<stig::state()>/log/drgnx.log`, one JSON object per line. Dropping the guard flushes it.
- A child whose stderr the hub keeps in a log of its own (the terminal worker) logs with `LogConfig { sink: Sink::Stderr, .. }`:
  the same JSON lines, on stderr instead of the state log.
- Fields are structured (`files = n`), not formatted into the message.
- A value that holds a secret goes through `annall::redact` (data-hygiene).
- A panic goes into the log through `annall::log_panics`: its place and its kind. The message of a `panic!` with no value
  in it is logged whole; any other (that of `expect` too) is not, since it can quote a user's text.

**The hub's log** is `annall::daily` (the hub's own process; `crates/std/annall/src/daily.rs`): daily JSON files
`hub-YYYY-MM-DD.jsonl` under the state folder (mode 0600, the newest `daily::KEEP` = 7 kept), and a stderr layer for
warnings and errors that carries a journal priority (`<3>`, `<4>`) and counts the lines its queue dropped and says so.
`daily::init(dir)` starts it and returns a guard that flushes both queues. The `mcp-bridge` prints warnings on stderr
through `annall::init_cli_warnings()`. No other crate builds or installs a subscriber.

**The last lines before the end.** The file is written by a thread of its own, which does not keep the process alive,
and the appender's guard waits 100 ms for it at most. So a process that starts the log ends through one door:
`annall::end(b, code)` (it flushes, then exits) or, for a `main` that returns its code, `annall::ended(b, code)` (it
flushes, then gives the `ExitCode`). A bare `std::process::exit` in a crate that starts the log (a code file that calls
`annall::init`, `annall::daily::init` or `init_named`) is refused by the scan rule `no-bare-exit`. The hub's normal end
calls `annall::daily::flush(b)` itself; the guard's drop cannot flush, it takes no token. `flush` waits for an event: the worker counts each line it writes and tells the waiter, and
the wait ends when every line queued has been written (a line the lossy queue dropped is not waited for). Its bound
(`daily::FLUSH_WITHIN`, 10 s) holds only a disk that does not answer; it returns false and says so on stderr. Never a
sleep before `process::exit`.

**For a test**, `annall::daily::capture()` (feature `test-support`) returns this thread's log lines, and
`annall::daily::subscriber_to(make_writer, json)` a subscriber that writes every event to a writer of the test's, to set
for the test's own scope (`tracing::subscriber::with_default`).

**Enforced by:** clippy's `print_stdout`, `print_stderr` and `dbg_macro` (denied for every clean crate), clippy's
`disallowed-methods` on `std::io::stdout` and `std::io::stderr`, and the scan rules `no-print` (`println!`, `print!`,
`eprintln!`, `eprint!`, `dbg!`) and `no-subscriber-init` (a path into `tracing_subscriber`, or
`tracing::subscriber::set_global_default`, outside annall; xtask's test `a_subscriber_is_set_up_only_by_annall`) and `no-bare-exit` (`std::process::exit` in a
crate that starts the log; test `a_crate_that_starts_the_log_ends_only_through_annall`). Owner: `annall`. Conformance: `crates/std/annall/tests/conformance.rs`; xtask's test
`cli_out_is_the_only_printer` shows a `println!` rejected.

**Why.** A print goes nowhere in a GUI process and into the middle of a protocol in a server one; an unstructured line
can't be searched. One sink, one format, and secrets redacted on the way.
