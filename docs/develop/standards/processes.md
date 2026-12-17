# Processes

**The rule.** A child process is started by `draugr::spawn` (or `spawn_pinned` for a sandboxed one), never by
`std::process::Command` or `tokio::process::Command`.

**Doing it right.**

```rust
let mut child = draugr::spawn(draugr::Spec {
    program: "/usr/bin/git".into(),
    args: vec!["status".into()],
    env: draugr::env::build(&["PATH", "LANG"], &[], &[]),
    cwd: Some(repo.into()),
    stdin_null: true,
    pass_fds: vec![],
    new_session: false,
}).await?;
let status = child.wait_deadline(Duration::from_secs(30)).await?;
```

- **A start never forks the hub.** A `fork()` write-locks the hub's memory map for the copy of its page tables and
  holds every allocator lock, so the hub's other threads stand still (measured: a hub of 250 MB, 63 to 451 ms). On
  Linux draugr calls `posix_spawn` itself (glibc runs it with `clone(CLONE_VM | CLONE_VFORK)`: no copy of the map), and
  no code of ours runs in the child: the session is `POSIX_SPAWN_SETSID` (or the group `SETPGROUP`), the signals
  `SETSIGDEF` (SIGPIPE, SIGINT, SIGQUIT) and `SETSIGMASK` (empty), the descriptors `adddup2` from close-on-exec copies
  and then `addclosefrom_np`, the directory `addchdir_np`. A controlling terminal is the session leader's open of the
  terminal with no `O_NOCTTY`, so no `TIOCSCTTY`. The parent never holds a descriptor without close-on-exec, so no other
  start can inherit one. A niceness is the start thread's: on Linux it is a per-thread value that a child inherits from
  the creating thread, so one spawner thread is kept for each value in use, and the child never runs at the hub's
  niceness. The child's exit is awaited on its pidfd (`AsyncFd`); a failed `exec` is the start's error.
  The exceptions fork: `Opts::deny_syscall` (a seccomp filter in the child; only a test harness uses it), `spawn_std`
  (it returns a `std::process::Child`, which cannot be made from a pid; a new blocking caller uses `spawn_direct`) and
  systems other than Linux. The callers of `spawn_std` that are not tests, and the process each runs in:
  - `stofn::proc::Command::spawn` and `spawn_piped`, so every `stofn::git` call and every other `Command` spawn with
    pipes. In the hub (`ratatoskr`): `git_actions/blob.rs` (a changed file's text and paths, for the stream and merged
    views: a hot path while a view is open). In the runner `serve`:
    `sleipnir` sync (`sync/slot.rs`, `sync/bundle.rs`: once for each job's tree). In a CLI: `kvedja` `update/host.rs`
    and `skyggna` `record/share.rs`. The conformance harness and its mocks also use it (test harness).
  - `kvedja::supervise::detach` (the hub started detached, with no launchd domain) and `recording_cli/hub.rs` (a
    recorded hub): the CLI process (`ratatoskr ensure`, `ratatoskr record`), once for each start of a hub. No hub path.
  - `sleipnir::linux::jobexec` (the job helper and the job's command, two starts for each attempt) and
    `sleipnir::darwin` (`attempt`, `jobexec`, `brew`): the `sleipnir job-exec` process, which is the process a job's
    unit runs, and the macOS runner `serve`; once for each attempt, never the hub.
  - `gleipnir-escape` `run.rs` (`drive`): the `ratatoskr sandbox` test harness (a test harness).
  - `skra` `tests/log.rs`, `sleipnir` `jobwait.rs` and `tests/support`, `kvedja` `supervise.rs` tests, the ratatoskr
    `browser_real` and `sandbox_inner` tests: tests.
  The hub path that matters is the git of `ratatoskr` (`git_actions/blob.rs`): the move of `stofn::proc::Command` to
  `spawn_direct` is the open item of "a start never forks the hub".
- Every wait of a start has a deadline (`START_DEADLINE`, 90 s): the start thread's queue and the start, the spawner
  thread's queue, the registration of the group. A missed deadline is an error that names the program.
- `spawn` and `spawn_with` start the child on a thread of saman's `PROC` blocking class, never on the runtime's worker:
  the start waits until the child reaches `exec`, which a loaded machine can delay by seconds. `PROC` has 8 threads
  because each wait is short, and its queue of 1024 holds a burst of starts. A caller that stops waiting leaves no child
  (the group of one already started is ended). `spawn_now` takes the `&Blocking` token, so it runs on a blocking thread
  already. A child dropped before its wait is reaped by a task of its runtime.
- The environment is explicit: the child gets exactly `env`, built from the names you allow.
- The child leads its own process group. `wait_deadline` kills the whole group (grandchildren too) once the deadline
  passes on the installed clock; `kill_group` and `reap` end a group by hand.
- Only descriptors 0–2 and the `pass_fds` reach the child; stderr is kept as a bounded tail.
- `Opts::deny_syscall` runs the child under an outer seccomp filter that refuses one syscall with `EPERM`: only for a
  harness that tests what a sandbox does when the system refuses a call it needs. `Opts::inherit_group` leaves the child
  in the parent's process group, for a harness that tests a helper which must make its own session (a group leader
  cannot).
- `draugr::limit_cores()` sets the calling process's soft core-dump limit to one byte (`RLIMIT_CORE`), and its children
  inherit it. A test that makes a worker crash on purpose calls it first: where `core_pattern` is a pipe, the dump of a
  process with a model in memory takes seconds, and the pipe ignores a limit of 0. Never for the hub.

- `draugr::exit::ends` and `ready` are the end of a process as an event for a thread that blocks (the twins of the async `ended`) (a pidfd on Linux, a `kqueue` on
  macOS): `ends(pid, within)` and `ready(fds, within)`. A wait on a process never looks at it on an interval; `within`
  is the caller's own bound, one wait. `stofn::proc::wait_within` waits so for a child of `stofn::proc::Command::spawn`.
  `StderrTail::ended` is the child's stderr tail once its reader has ended (the reader tells it, no look on a clock).

**Enforced by:** clippy's `disallowed-methods` on `std::process::Command::new` and `tokio::process::Command::new`.
Owner: `draugr`, over `hlaup` (the fork lock and exec; its own tests start raw children to prove ETXTBSY), declared as `co_owners` in `standards.toml`. `draugr` lives in `crates/hub/draugr` until it moves into `crates/std`. Conformance:
`crates/hub/draugr/tests/conformance.rs`.

**Why.** A child that inherits the editor's environment leaks tokens; one without a group outlives its parent; one
with no deadline hangs the caller. One spawner gets all three right once.
