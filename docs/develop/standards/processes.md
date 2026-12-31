# Processes

**The rule.** A child process is started by `draugr` (`spawn`, or `spawn_direct` for a caller that blocks), never by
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
  and then `addclosefrom_np` above the highest target and an `addclose` for each descriptor below it that is open without
  close-on-exec and is no target (so no descriptor of the parent reaches the program), the directory `addchdir_np`. A controlling terminal is the session leader's open of the
  terminal with no `O_NOCTTY`, so no `TIOCSCTTY`. The parent never holds a descriptor without close-on-exec, so no other
  start can inherit one. A niceness is the start thread's: on Linux it is a per-thread value that a child inherits from
  the creating thread, so one spawner thread is kept for each value in use, and the child never runs at the hub's
  niceness. The child's exit is awaited on its pidfd (`AsyncFd`); a failed `exec` is the start's error.
  **No path forks on Linux, in the hub or outside it.** Every caller starts a child with `spawn`, `spawn_with`,
  `spawn_pinned` (an async caller) or `spawn_direct` (a caller that blocks; it gives a `draugr::StdChild` with the std
  pipes and `id`, `wait`, `try_wait`, `kill` and `wait_with_output`). `stofn::proc::Command::spawn` and `spawn_piped` are
  `spawn_direct`, so the git of the hub's views (`git_actions/blob.rs`), the runner `serve`'s sync, the job-exec
  process, the CLIs and the test harnesses all start without a fork. The only starts that fork are `Opts::deny_syscall`
  (a seccomp filter in the child; only a test harness uses it), systems other than Linux (macOS and the like, which
  have no `posix_spawn` start of ours yet) and Linux on musl (it has no `posix_spawn_file_actions_addclosefrom_np`, so
  the runner bundle's static `sleipnir` starts its children with the fork, which closes the descriptors in the child).
- Every wait of a start has a deadline (`START_DEADLINE`, 90 s): the start thread's queue and the start, the spawner
  thread's queue, the registration of the group. A missed deadline is an error that names the program.
- **Every start runs on one long-lived thread, `draugr-spawner`** (`draugr-nice<N>` for a niceness), also `spawn_now`
  and `spawn_direct`, which wait for it. Two reasons. A start waits until the child reaches `exec`, which a loaded
  machine can delay by seconds, so it is never on a runtime's worker. And a parent-death signal (bwrap's
  `--die-with-parent`, `PR_SET_PDEATHSIG`) fires when the thread that started the child ends: a runtime ends an idle
  thread of its pool after 10 s, so a child started there was killed 10 s later. No caller has to choose. A caller
  that stops waiting leaves no child (the group of one already started is ended, at any point until the `Child` comes
  back: `Unowned` holds it until then). A child dropped before its wait is reaped by a task of its runtime.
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
