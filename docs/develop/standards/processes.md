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

- `spawn` and `spawn_with` do the fork and exec on a thread of saman's `PROC` blocking class, never on the runtime's
  worker: std waits until the child reaches `exec`, which a loaded machine can delay by seconds. `PROC` has 8 threads
  because each wait is short, and its queue of 1024 holds a burst of starts. A caller that stops waiting leaves no child
  (the group of one already started is ended). `spawn_now` takes the `&Blocking` token, so it runs on a blocking thread
  already.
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
