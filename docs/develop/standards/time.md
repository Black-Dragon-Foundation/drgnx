# Time

**The rule.** Code reads time and waits through `stund`: `now()`, `sleep(d)`, `timeout(d, f)`. Never
`std::time::Instant::now`, `SystemTime::now`, `std::thread::sleep`, `tokio::time::sleep`, `timeout`, `interval` or
`tokio::time::Instant::now`, and never a std or tokio instant as a type.

**Doing it right.**

```rust
let start = stund::now();
match stund::timeout(Duration::from_secs(5), reply).await {
    Ok(r) => r,
    Err(stund::Elapsed) => return Err(villa::Error::timeout("The server did not answer.")),
}
```

- **No clock decides a result.** When a wait runs out ([`stund::Elapsed`]), the only truth is "we stopped waiting"; the
  thing waited for may still be running, may have finished, may be slow because the machine is loaded. So the expiry
  gives one of four things and no other: the timeout error (`villa::Error::timeout`, a sentence that says we gave up
  waiting, never that the thing failed), the same `Elapsed` passed up, another wait, or a retry. It is never turned into
  `not_found`, `unavailable`, `io`, a `false`, a `None`, an `Ok` default, a state change (job failed, runner lost, file
  absent) or a verdict about a peer. Liveness (is the hub up, did the worker die, is the job still running) comes only
  from a beat (`saman::Beat`, read through `hub op=status` and `debug stacks`: `Idle`, `Busy`, `Slow`, `Dead`, each with its
  age) or from the process's exit; a caller that needs an answer after an expiry reads that, and a `Slow` beat is not a
  dead one. A test that fails because a reply was late is wrong too: tests move the virtual clock, they never judge
  by wall time.
- Code with no executor (a polling loop, a test's thread) uses `stund::Instant` (`now()`, `elapsed()`, `+`/`-` with a
  `Duration`, `checked_duration_since`) and `stund::sleep_blocking(d)`, which read and wait on the same installed
  clock, so no code names `std::time::Instant` or `std::thread::sleep`. A calloop or smithay API that wants a
  `std::time::Instant` is given a duration from `stund::Instant` instead (`Timer::from_duration`).
- With no clock installed these are tokio's. A test's `raun::Sandbox` installs a virtual clock; every timer then waits
  on virtual time that `sb.advance(d)` moves, so no test depends on how fast the machine is.
- Waiting for something outside the clock (a child's exit, a socket) is an event wait and stays real.
- **A window for something outside the process counts the time the waiter ran** (a child's output, a hub's answer, a
  test's condition: `stund::within(window, f)`, `stund::Budget` for a loop that looks and sleeps). The host may freeze the
  whole process (a paused VM, a stopped container, a laptop's sleep) and a plain deadline then passes with no work done.
  A `Budget` looks at the waiter every step; a look that comes more than two steps late counts as one step, and a
  stretch the thing waited for was busy in a way that is not its answer (a hub blocked on its disk) is not charged at all.
  `hub::Deadline` excuses at most two windows of the hub's disk time (`hub::DISK_WINDOWS`); past them the disk time is
  charged, so a hub with a thread that stays in `D` fails the wait with a text that names its disk, and never hangs it.
  A stretch it spent ready to run and not run is credited (`Budget::look_credited`): `hub::Deadline` reads the run-queue
  delay of the hub's busiest thread from `/proc/PID/task/*/schedstat` and does not charge that much of the stretch, so a
  hub kept off the CPU by a loaded host is not read as slow; a hub that is hung earns no credit, as it does not want to run.
  The window looks at every process the wait depends on (`hub::watched`: the hub, the child of a connection such as a
  bridge, each process the row spawned or runs), not the hub alone: a bridge that a loaded host has only just started is
  not read as a hub that did not answer.
  The programs that the hub started (an agent, a tool, and what these started) are in it too (`Deadline::of_hub`), read
  again at each look: `agents/start` answers with what the agent said, so a hub is idle while its agent's process waits
  on a disk that stands still. The same two windows bound it, and the failure says it apart ("N ms a program that it
  started waited on its disk"). A child that runs the hub's own program is a service: its disk time is charged, because
  it works for many callers, and a hub that hangs must not hide behind it.
  A wait the host never runs, or never charges, ends at six windows of wall time ([`stund::Budget::OUTER`]) and says it
  (`stund::Over::HostStalled`: "the host did not run the wait for N s"), so nobody reads it as a slow answer. Under a
  virtual clock a window is plain virtual time. `domr`'s waits (`hub::Deadline`), `draugr::run`'s deadline and
  `skuld::wait_until` use it; a new wait for something outside the process does too, and widens no timeout.
- **A wrapper keeps its future once.** `timeout` (stund's, `stund::real`'s, the hub's `eykt::clock::timeout` and
  `real_timeout`) puts F on the heap once, and `scope` keeps it in place. A wrapper written as an `async fn` that takes F
  by value keeps the argument and each branch's copy of it, and a debug build gives each copy room again in every
  caller's frame: three copies of a 24 KB future overflowed the small stack a hub request is served on. A new wrapper of a
  generic future in these crates is a plain `fn` that returns the future.
- `stund::real` is the system's clock whatever is installed (`instant()` and its type `stund::real::Instant`, `wall()`,
  `sleep()`, `sleep_blocking()`, `timeout()`, `interval()`): only for what must not follow a virtual clock, such as a
  virtual clock's own starting point, a limit on a process outside, or a test's guard on a real wait.
- **One clock, and its types.** The hub's instant is `stund::Instant` (`eykt::clock::now()` returns it; the virtual clock
  is installed behind it), the system's is `stund::real::Instant`. A `std::time::Instant`, `tokio::time::Instant`,
  `tokio::time::Interval` or `tokio::time::Sleep` is named only in `stund`: a field, a parameter or a return of one is a
  finding. `tokio::time::pause` and `advance` (a test that moves tokio's own time) are not.
- **A stored time is one of three things:** a `stund::Instant` held alone (an origin, a last-seen), a `stund::Deadline`
  (when something in flight is given up, or a hold ends) or a `stund::Pace` (when something last happened: a throttle's
  or a debounce's gap, a run's start). None is a cache; a map or a list of anything else that holds a time, or a local
  wrapper of `Instant`, is the `no-ttl` finding (docs/develop/standards/state.md).

**Dates and spans as text.** `stund` also owns the conversions, so no crate writes its own:
- `stund::rfc3339(secs)` is epoch seconds as `2026-11-06T00:00:00Z` (UTC, whole seconds), and
  `stund::parse_rfc3339(s)` reads it back: a fraction is dropped, a `+hh:mm`/`-hh:mm` offset is applied, no zone is UTC.
  A date with no time, a field out of range and a time before the epoch are `None`. A day file's name is the first ten
  characters of `rfc3339(day * 86_400)`.
- **One duration syntax:** one or more `NUMBER UNIT` pairs written together, with the units `ms`, `s`, `m`, `h` and `d`:
  `250ms`, `45s`, `5m`, `2h`, `3d`, `1h30m`, `1d2h3m4s5ms`. A number is whole digits; no space, sign or fraction.
  `stund::parse_duration(s)` reads it (`None` for anything else, or more than a `Duration` holds), and
  `stund::format_duration(d)` prints it largest unit first, skipping zeros (`1m30s`, `0s` for none), to the
  millisecond. The two are inverses on whole milliseconds (a proptest holds them to it).

**The calendar** (`stund::calendar`, always built; the clock behind it is the default feature `runtime`, so a crate that
must not link tokio takes `stund` with `default-features = false`). Days and civil dates are `stund::civil_from_days(days)`
and `stund::days_from_civil(y, m, d)` (proleptic Gregorian, days since 1970-01-01), and the text forms are above. A leap
year, a month's length or a weekday is worked out from those two, never written again in another crate.
`stund::local(secs)` is the civil day and the minute of it in the time zone of this machine: what a user reads.

**Enforced by:** clippy's `disallowed-methods` on the calls above and `disallowed-types` on the instants (xtask's test
`a_tokio_or_std_instant_is_refused_and_stunds_are_not` shows it), the scan rule `no-timeout-verdict` (the result of an awaited `timeout(..)` or `real_timeout(..)`, or of a channel's
`recv_timeout(..)` (a condition variable's `wait_timeout` is not one: its `Err` is a poisoned lock; `Err(Disconnected)` is
the other end's own end and is liveness), that is read in place
and turned into another error, a flag (`.is_ok()`, `.ok()`, `.unwrap_or*`) or an absent value; the `Err` arm of a match
or `if let` that gives `Err(Error::not_found(..))`, `false`, `None`, `Some(..)` or `Ok(..)`; xtask's test
`an_expired_wait_is_never_an_answer` shows it), and the scan rule `no-calendar-math` (a function
named `civil_from_days`, `days_from_civil`, `is_leap`, `is_leap_year`, `leap_year`, `days_in_month`, `rfc3339`,
`parse_rfc3339` or `format_rfc3339` outside `stund`; xtask's test `calendar_arithmetic_is_stunds` shows it rejected).
Owner: `stund` (in `crates/hub/stund`; its move into `crates/std` and its approved name, `stund`, come with the crate
renames). Conformance: `crates/hub/stund/tests/conformance.rs`.

**Why.** A timer on real time makes a test slow and flaky and lets it pass on a fast machine only. One time source
lets tests run timers to the instant.
