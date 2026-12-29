# Concurrency

**The rule.** Threads, tasks and locks go through `saman`: `saman::lock` for a `std::sync::Mutex`, one
`saman::Executor` for background work, `saman::Cancel` for cancellation, and `saman::ui::UiQueue::post` to get back to
the UI thread. UI code never blocks.

**Doing it right.**

```rust
let task = executor.spawn("index-project", async move { index(root, cancel.child()).await });
// dropping `task` cancels it; awaiting it gives its output or a villa error (cancelled, or internal on a panic)
ui.post(|cx| show_results(cx));          // from any task or thread
let mut guard = saman::lock(&state);     // also after a holder panicked
```

- A thread that must be an OS thread (a blocking read of a descriptor, a test's second thread) is started with
  `saman::spawn_thread(name, f)`, which names it and returns the `JoinHandle` (or an `unavailable` error);
  `saman::spawn_thread_with_stack(name, Some(bytes), f)` gives it a stack of its own size.
- `Task` cancels on drop. `task.detach("why")` lets one run on, and must say why.
- `saman::spawn_blocking(name, f)` runs F on a blocking thread. Its caller is inside a wait for that thread until it
  has the result: `saman::wait::set` gives the hook that is told (the hub's test clock installs one, so a barrier
  waits for every blocking thread's answer; see `docs/develop/hub.md`, "The sequencer and the barrier").
- `saman::block_in_place(f)` runs F on this thread from sync code in a task on a multi-thread runtime (the runtime moves
  the worker's other work to a new thread). `saman::wait::set_leave` gives the hook it tells first: this thread may not be
  a worker after it (the hub's test clock stops counting it). The hub's own code does not call it: work that blocks goes
  through a blocking class (below).
- A cancel only asks: the task's future, and what it holds, is dropped later on the runtime. Code that needs what the
  task held (a connection, a permit) calls `task.abort()` and then awaits the task, which returns once the future is
  gone. The hub's `clock::Spawned::stop()` does both.
- **The clock.** Every starter (`spawn_thread`, `spawn_thread_with_stack`, `spawn_blocking` and so every class,
  `spawn`, `Executor::spawn`, `Handle::spawn`, `apart`) carries the caller's own clock, `stund::local_provider()` (the
  scope's, else the thread's: a test's `stund::Manual`), to the work it starts: as the thread's clock, or as the task's
  scope. The installed clock (`stund::install`) is not carried; every thread reads it anyway. The thread clock's guard
  gives a reused thread (a blocking pool's) its own clock back after the work. No starter's caller sets a clock by
  hand, and in a release build nothing is carried.
- **The log scope** (feature `log-scope`, which only dev-dependencies turn on: a product build has no scoped path).
  `saman::log_scope(dispatch)` is the one way to set it: a test's own `tracing` dispatcher for this thread, while its
  guard lives. The same starters carry it as they carry the clock: a thread or a blocking thread gets it for the work
  (its guard gives a reused thread its scope from before back), and a task gets it as its own at each poll. With no
  scope set nothing is carried, and every thread and task logs to the global dispatcher; a default set by hand
  (`tracing::dispatcher::set_default`) is never carried. `annall::err_line` on a thread in a scope
  (`saman::in_log_scope`) writes its line to the scope, as the stderr of the work it stands for. The user is the
  in-process runner's double (`leidangr::runners::here`), whose `serve` and every thread and task it starts write their
  lines to `<runner root>/serve.err`, as a runner process's stderr goes to its own pipe, and not to the hub's stderr.
- `Cancel::child()` is cancelled with its parent; work checks `cancelled().await` at its awaits.
- The UI loop runs posted closures with `UiLoop::run_pending`, never waiting, each under the `Watchdog`: over 8 ms is
  a warning, over 100 ms an error event with the handler's name.
- `lock` recovers a poisoned mutex: the next caller sees what the panicking holder left, and the editor keeps going.
- `lock` on a runtime worker records the line that asked for the lock while it waits (`saman::stall::lock_wait`), and the
  stall watchdog's line prints it with the time of the wait. Only a caller that must wait pays for the record; a free lock
  costs one compare-exchange, as `Mutex::lock` does. The thread that holds the lock is not recorded: that would be a write
  at every lock.

**Blocking classes** (`saman::blocking`). Work that blocks a thread (git, a file walk, SQLite, a long computation) runs
through a `Class`, never on a runtime worker: `saman::blocking::GIT.run("task-name", move || …).await`.

- A class has its own threads (permits) and a bound on the callers that wait for one. The statics are `GIT` (4 threads,
  256 may wait), `FS` (8, 1024), `PROC` (8, 1024), `SQLITE` (4, 256) and `CPU` (the cores less one, at least one; 256). These are start
  values: change them from measured numbers (`status` and the stacks dump show each class's `running`, `waiting` and
  `refused`).
- A full class does not take the threads of another: a flood of git calls leaves the file class free.
- A caller past the bound is refused at once with `villa::Kind::Unavailable` naming the class, so a flood cannot queue
  without limit. A caller that waits is a task: its worker runs other tasks, and the wait is counted in `waiting`.
- The call runs F through `saman::spawn_blocking`, so the test clock's wait hook holds as for any blocking thread. F must
  be `Send + 'static`: give it owned copies of what it reads (a loader that holds `Arc`s, not a `&self`).
- Pick the class by what F waits for: git runs and repository reads, `GIT`; walks, reads and appends, `FS`; opening a
  store and reads that are not a store thread's, `SQLITE`; the start of a child (fork and exec: the caller waits until the
  child reaches `exec`, which a loaded machine delays by seconds), `PROC`, which `draugr::spawn` and `spawn_with` use,
  so no async worker waits for a child; 8 threads because each wait is short, and the 1024 queue holds a burst of
  starts; a computation, `CPU`. A store thread of `urdr` is its own
  thread and needs no class.

**A crew** (`saman::crew::Crew`). One short computation that is cut into parts, whose caller waits for it on a thread of its
own (the raster and the bands of a picture): `Crew::shared().each(threads, parts, |part| …)`.

- The parts and the closure may borrow from the caller: the call returns only when no other thread is in the closure, also
  after a panic. The one `unsafe` of this is in `crew.rs`.
- The caller takes parts too, so a call never waits for a thread to come, and a slow thread costs one part. Make more parts
  than threads.
- The threads are made when a call first asks for that many, and they stay. Between the calls they sleep on a condition:
  no spin, no timer. Several callers share them; the oldest call gets a helper first.
- The helpers have the priority of the thread that made them, never a lower one: the caller waits for the last part, so it
  would wait for the least important thread of the machine. To take less of the machine, ask for fewer threads.
- A part that panics ends the call: the parts that nobody has are dropped, and the answer is `crew::Panicked`.
- A call blocks its thread: never on the UI thread or on a runtime's worker. Work that can be `'static` and that a task waits
  for goes to `blocking::CPU`.

**The `&Blocking` token** (`saman::Blocking`). A call that blocks its thread on a disk or a child process takes a
`&saman::Blocking` as its first argument. The compiler then refuses a blocking call from code that has no token, and an
async task has none:

- Only saman makes a token. It gives one to the closure of `spawn_thread`, `spawn_thread_with_stack`,
  `spawn_blocking`, `block_in_place` and `Class::run` (`move |b| …`), and `saman::entry(|b| …)` gives one to a thread
  that no runtime owns (a `main`, a test). `entry` on a runtime worker is an `Internal` error, never a token.
- The token is neither `Send` nor `Sync`: a spawned future cannot hold it across an `.await`
  (`crates/std/saman/tests/ui/token_across_await.rs`), and a call without it does not compile
  (`crates/hub/draugr/tests/ui/no_token.rs`).
- The helpers that take it: every function of `eitri::fs`; `eitri::{open_path, read_regular, remove_beneath,
  exchange}`; `eitri::socket`'s binds and connects (and `stofn::socket::bind_socket`); `saman::join`, `saman::recv` and `saman::recv_timeout`;
  `draugr::run` and `run_with_input`; `stofn::proc::Command::output` and `status`;
  `laekr::streams::Service::call_sync`; `norn::project::run_blocking`; and norn's `Door::*_blocking`.
- Each helper has an async form for a task: the same name with `_async` (`eitri::fs::write_async`,
  `draugr::run_async`, `Command::output_async`), or the async method the `_blocking` or `_sync` one wraps
  (`Door::identify`, `Service::call`). The `eitri` forms run on the `FS` class; `draugr` and `stofn` await the child on
  the caller's runtime, and no thread waits. The sync forms that need async work (`draugr::run`, so every
  `Command::status` and `output`, and the `Door::*_blocking` methods) run it through `saman::apart`.
- **No runtime under a token** (`no-runtime-under-token`, enforced outside saman). A function that takes
  `&saman::Blocking` never calls `block_on`, `block_on_current` or `block_on_paused`: under a caller that is inside a
  `block_on` (a blocking class's work, a test body) a runtime started on the same thread panics ("Cannot start a runtime
  from within a runtime"). Its async work goes through `saman::apart(b, "name", fut)`, the only allowed form: FUT runs on
  a thread and a current-thread runtime of its own, with the caller's clock carried, and may borrow from the caller.
  `apart` starts a thread and a runtime for each call, so it is for a step that already costs a process or a socket
  (draugr's run, norn's door), never for a hot path. A function that holds a pool of its own (a command's, a job's, a
  static one, a test helper's) drives it with `Executor::drive`, which enters no runtime on the thread; so does a body
  whose token steps sit between its awaits (form 5), which `apart` cannot take (the token does not cross threads). A
  `move` closure is not checked: it runs elsewhere (a thread's body, a hook a store thread calls). `eitri::fs::append_async` takes the bytes too: the open, the writes and
  the sync all run on `FS` (the sync `append` gives the open file).
- A function that calls a helper takes the token too: pass it down, never make a new one. A sync function that an async
  caller needs runs through a blocking class (`saman::blocking::FS.run("why", move |b| f(b, …)).await`).
- A function at the argument limit (clippy's `too_many_arguments`) carries the token in its context: the struct of
  what it works on gets a `b: &'a saman::Blocking` field (sleipnir's `admit::Here`, `guard::Means`,
  `outputs::TrimPass`). Where no such context exists, group the arguments that belong together into one named struct
  whose name says what the group is (`streams::views::HunkAt`, `queue::place::Offer`). A tuple is not a context; use
  a named struct. Never raise the limit or add an `allow`.
- A test body that mixes awaits and token steps (form 5) is `saman::entry(|b| saman::Executor::new(n).unwrap().drive(async
  move { … }))`. `drive` enters the pool's handle (spawn, timers and sockets work) and polls the body on the test's own
  thread, which the pool does not take. Never `block_on` there: it makes the thread the runtime's, and a token step that
  starts a runtime of its own (`draugr::run`, so every `Command::status` and `output`) then panics. A token step never
  runs inside a task that the body spawns.
- **The blocking `std` calls are banned outside their owner** (clippy `disallowed-methods`, in the generated
  `clippy.toml` of every crate but the owner, so a call with no token does not compile): the `std::fs` reads, removes,
  folders, status calls and `File::open` (owner `eitri`, [files](files.md)); `UnixListener::bind`,
  `UnixStream::connect` and `TcpStream::connect` (owner `eitri`, [sockets](sockets.md)); and, owner `saman`,
  `JoinHandle::join` (`saman::join(b, handle)`), `mpsc::Receiver::recv` (`saman::recv(b, &rx)`) and `recv_timeout`
  (`saman::recv_timeout(b, &rx, within)`). The test that every crate bans each path:
  `crates/hub/eitri/tests/blocking_ban.rs`. `cargo xtask fix paths,blocking` rewrites the calls.
- A read of `/proc` never waits on a disk and needs no token (`eitri::read_under_string(Path::new("/proc"), …)`).
- `cargo xtask fix blocking` rewrites the call sites (docs/develop/standards/README.md, "The fixer").
- A token that no blocking step uses is taken away (the rule `unblock`, run as `cargo xtask fix blocking,unblock`): a
  function that takes `&saman::Blocking` and never uses it loses the parameter, and its callers lose the argument, up
  the call graph to a fixed point. A token named `_b` stays: the name says that the function waits (a trait method
  or a callback shape that others fix). The scanner rule `blocking-without-token` (state.md) is the other direction:
  a hub function that calls a blocking primitive has a token in scope. The owner crates of the primitives (`eitri` for
  files, `draugr` for processes, in their non-`pub` functions) are exempt.
- A `Drop` has no token. A guard that holds a resource that needs the disk (a folder to remove, a socket file) has an
  explicit end that takes the token (`end(self, b)`, and an `end_async` that runs it on `FS`), and its drop only calls
  `saman::unwinding(|b| …)`: the token exists there only while the thread unwinds from a panic, else the closure does not
  run (an unended guard reports). A folder that a test makes is a `tempfile::TempDir`, whose drop is the owner's.
- `saman::tree::Tree::blocking` gives its `stop` closure the token of the thread it runs on (`move |b| …`).
- With the feature `test-util`, `saman::recv_held(&rx)` waits with no token: only for a test of the stall watchdog that
  holds a runtime worker in sync work on purpose (`eykt`'s). A product never calls it.

**Owner threads.** State that a thread must own (a store connection, a queue) gets one owner thread and a mailbox,
`saman::owner::Mailbox` (the pattern of urdr's writer):

- `mailbox.ask(|reply| Msg::X { .., reply }).await` takes a permit, sends and awaits the reply. The mailbox is bounded
  by its permits, so a full one makes an ask wait. An `ask` made on the owner thread is an error in every build, never a
  wait for itself.
- `mailbox.send(msg).await` takes a permit and has no reply (a flood of log positions); `mailbox.tell(msg)` takes none:
  for `Drop` and for messages that must not wait. A tell after the thread ended is dropped, with a debug line.
- The thread calls `inbox.batch(max)`: one blocking take, then only what is already queued. There is no timed wait, so a
  test fills the mailbox first and the batch is the same each run.
- A job the owner runs gets the OWNER thread's token, never the caller's: the job type takes `&saman::Blocking` first
  (`laekr::streams`' `Job = Box<dyn FnOnce(&saman::Blocking, &mut Store) + Send>`, so `Service::call(|b, st| …)`;
  the hang record thread's sink `FnMut(&saman::Blocking, Out)`). The same holds for a callback that runs on a blocking
  thread (einherjar's pair-write `Record`: `FnOnce(&saman::Blocking, &Path, &[u8])`).
- Each message carries the wait hook's guard from its send (`saman::wait`); `Batch::holds` gives them back, and the
  owner drops them when the work the batch causes is done, so a test clock's barrier waits for all of it.
- `OwnerReport` (atomics: phase, since, depth, oldest wait, last batch, batch count) is what `debug stacks` reads. Its
  times are on `stund`'s clock (real in a release build, a test's virtual clock in a test), and `ReportNow::age_ms` is the
  phase's age now. The owner thread reads the clock its maker reads: `spawn_thread` carries it (below, "The clock").
- A panic in a batch is the owner's to handle (`catch_unwind` around the batch): the asker gets an error, and the owner
  rebuilds its state from its store; `saman` gives the loop no rule for that.
- **The end of a thread's owner** (`saman::owner::ThreadEnd`): one pattern for every type that owns an OS thread.
  `ThreadEnd::start(name, ask, body)` runs the body on a thread; the guard made at its start sets the end signal when the
  body returns or unwinds (a state of the guard, never an `is_finished` poll). `ask()` only asks, and the ask must reach
  the thread whatever its queue holds (a flag with a wake, a sender that is dropped, a place of the channel that is
  reserved at the start): the end asks once and then waits for the signal. `end(&mut self, bound)`
  asks, waits for the signal at most `bound`, and joins only after it; a thread that is late ends as `End::Stuck` and is
  left (named by `live_threads()`), never joined. A second `end` gives the same answer. In a stop tree, `Tree::thread(spec,
  thread)` asks at the stop and awaits the signal on a task: no pool thread and no extra thread waits. `Drop` only
  reports ("dropped without its end") and asks; it never joins. `Tree::blocking` (a closure that asks and joins, for an
  owner that cannot give a `ThreadEnd`) runs on a thread of its own, so a stop that does not return holds no runtime's
  drop (a runtime's drop waits for every task on its blocking pool). `ThreadEnd::detach` lets a test's helper thread go,
  and `wait_blocking` waits for a thread that ends by itself. `ThreadEnd::stopper()` gives what the forced end of the
  process needs, with no handle: `ask()`, and `wait_ended(b, bound)`, which waits for the same signal at most `bound`. The
  signal's lock is held only to set or read the flag, so a stuck thread cannot hold the wait past its bound
  (`Spec::forced` puts a stopper in the stop tree). The scanner rule `concurrency/join-in-drop` refuses a
  zero-argument `.join()` or a `.blocking_send(..)` in the body of an `impl Drop`: a type with a thread gives an explicit
  `end` and a `Drop` that only reports.
- **No token made in a drop** (`concurrency/no-token-in-drop`, enforced outside saman). The body of an `impl Drop`
  never calls `saman::entry`, `Blocking::new` or `Blocking::test`, a `block_on` (`block_on`, `block_on_current`,
  `block_on_paused`, as a function or a method) or `JoinHandle::join`: a drop runs on any thread, a runtime worker
  included, and its blocking step is a stall (a session's network once removed a socket file in its drop). A guard that
  holds a resource has an explicit end that takes the token (`fn end(self, b: &saman::Blocking)`, or an async one), and
  its drop reports a guard that was not ended. `saman::unwinding(|b| …) -> Option<T>` is the one form a drop may call:
  it runs F with a token only while the thread unwinds from a panic (`std::thread::panicking()`), else it gives `None`.
  So a guard cleans up after a failed test or row, and a normal drop that finds the guard unended panics
  (`if saman::unwinding(Self::clean).is_none() { panic!("… dropped without its end") }`). The rule reads the
  `impl Drop` item and the call paths through the file's `use` aliases; it has no list of sites.
- **No lazy open** (`concurrency/no-lazy-open`, enforced outside saman). The closure of a `get_or_init`,
  `get_or_try_init`, `LazyLock::new`, `LazyCell::new` or `Lazy::new` opens nothing named in `[concurrency.opens]` of
  `standards.toml` (a store, a file, a socket, a child: `urdr::open_store`, `urdr::open_readonly`, `urdr::Store::spawn`,
  `rusqlite::Connection::open*`, `eitri::open_*` and `create_*`, `stofn::bind_socket*`, `draugr::spawn*`). An open on
  the first request's path puts its latency and its failure into that request, and two first users race. The owner
  opens at its start, before it serves (as `Writer::spawn` waits for its ready signal): a resource that may be absent is
  an `Option` that the owner's start fills, or the owner's `Open` message, sent once at start. The table names APIs
  (the last segment may end in `*`), never call sites; a lazy cell of a pure value (a regex, a table) is fine.
- **No guard across a token call** (`concurrency/no-guard-across-token`, enforced outside saman). A `saman::lock`
  guard that is alive while a call takes the token (a wait, a file read, a process, a `recv`) holds every other taker
  of the lock behind that step. In one block, after `let g = saman::lock(..)` and before `drop(g)` or the block's end,
  no call passes the token (`b`, `&b`, a parameter of type `&saman::Blocking`, a closure's `b`). A closure is not
  entered. A `drop(g)` ends the guard (not inside an `if` or a `match`, where it may not run), and `g = saman::lock(..)`
  takes it again. A guard that is a temporary of the call (`saman::lock(&m).fill(b)`) lives to the end of the
  statement and counts too. A helper that gives back a `MutexGuard` (a method such as `SeqSpace::lock()`, found by its
  return type in any file of the crate) makes a guard as `saman::lock` does; `stdin().lock()` is a stream's lock and is
  not one. The fix is at the cause: end the guard first (an inner block, or `drop`), run the step, take the lock again.
  A step that must run one at a time and holds no data (a flush, an open, a write of one file) takes a turn of a
  `saman::Serial` (`enter(b)`), and the data it reads and writes sits behind short locks of its own.
  A step that must stay atomic with its data (a journal's rotation with its appends, a listing with its snapshot, a
  refresh with its cache) is the same form in three parts: the turn, a short lock to look at the state, the disk step
  with no lock, a short lock to change the state. Where a lock cannot cover two changes that must go together, they are
  one short hold (`Journal::rotate` ends a segment and switches to the next in one). The data lock is never the order
  of steps; the turn is. Examples: `skra::Journal`, `hrafn::files::Listing`, `safn::Cache::refresh_shared`,
  `skjal::edit_in` (an owner that keeps documents behind its lock gives a `Slot`; `mynd::DocStore` and the tests'
  surfaces do).
- **Beats** (`saman::beat`): a loop that must never stall (the hub's accept loop, the control thread, the runners queue's
  owner, the runtime's canary tasks) owns a `Beat`: atomics only (idle, busy or dead; a label; a progress counter; the
  time of the last change). The loop sets it busy with a label before work and idle after, and bumps the counter. The
  owner's `DeadOnPanic` guard sets it dead when the thread panics. A reader (the hub's control thread) holds `Weak`
  beats, takes no lock and waits for nothing. The `Mailbox` owner has one (`OwnerReport::beat`), so a stuck tick shows.
  A store thread of `urdr` (and its graph writer) has one too (`Store::beat`, `Writer::beat`): busy with the label
  `request` while a request or a batch runs, with a 5 s budget. A thread does not know its place in the hub; the code
  that opens a store gives its class at the open (`Store::spawn_on(…, Health::Service)` for `runtime.db`), and the
  store's beat exists before the open and is busy with the label `open` during it, so a slow open at the hub's start
  (a slow disk, a schema step) is `degraded`, not a hub with no beat. Stores opened another way say so after the open
  with `beat.set_health(Health::Service)` (`work.db`, `jobs.db`).
  Every beat has one `Health` (`Beat::new` takes it): `Process` (the control thread, the accept loop, the canaries: a
  stall means the hub is stuck, so the ping is held and the hang is counted), `Service` (a store, the runners queue's
  owner, a supervised child or link: a stall gives one dump, one warning, one notice and `degraded` in `status`, then
  `Recovered` when it moves, and never holds the ping, counts a hang or forces an end) or `Shown` (only shown in
  `status`). One owner has one `Beat`. A call that takes as long as the disk takes (a `COMMIT`, a
  `VACUUM`, the checkpoint: the labels `commit` and `maintain`) is `beat.slow(label)`: a `Slow` beat is never a stall,
  however old; `status` shows it with its label and age. A request that does its own work stays busy, and its budget is
  the rule. Nothing waits inside the work.db writer's transaction for another thread, a file or git: the close rule
  ("only the user closes tasks") is asked before the write (`Coord::closes_for_task`) and goes into it as a value.
- **What the stall judge says of a worker asleep in the disk's wait** (`saman::stall::judge`): it reads the thread's
  `/proc/self/task/TID/syscall` (a hardened process opens it before it is hardened: `stall::keep_kernel_files`; a call that
  is not known is judged by the load of the disk). A worker in a file call (`openat`, `read`, `statx`, … named by `stall::file_call`) is the
  hub's own file call made on a worker: held, the call named, whatever the disk's pressure, and a test fails. A worker
  in no call at all (`-1 SP PC`) waits for a page of a mapped file. It is the machine's cache (`Late`) when the page of
  its PC is not mapped (`/proc/self/pagemap`, bit 63 only, `stall::pc_present`): it waits to run code it has not run, a
  page of the binary read from the disk, whatever else the hub maps (a hub always maps its stores). Else it is `Late` only
  when its PC is in the hub's binary or a library and `/proc/self/maps` shows no data file that the process maps; a
  mapped store or index is read by the hub's own code, so it is `Held` and names the files (and so is a PC in no code, or
  maps that cannot be read). A pagemap that cannot be read gives no answer, never a guess. The stall file's line keeps the
  judge's reason (`eykt::stall::stall_head`). No call of the hub's makes the first kind, and the standards make the first kind hard to write: a crate marked `clean` has no
  raw `std::fs`, and `eitri`'s calls take a `&Blocking` that a worker cannot get (`saman::entry` refuses on a runtime
  thread).
- No hub task runs a tool, or writes or reads a file, on a worker. The machine's toolchain stamp
  (`leidangr::exec::env_stamp`: `rustc` and `cargo` `--version`, no editor) is read at each use and never kept, so a
  toolchain that changes under a running hub gives a new stamp at once: a task of the hub reads it with
  `env_stamp_ready().await` (a blocking thread). A store handle (`urdr::Store`) dropped off a runtime thread waits for
  its thread; on a runtime thread the owner calls `shutdown` on a blocking class before it opens the file again. A record mirror's render (`stjorn::records::mirror`) writes its swap file,
  swaps it in and reads what it displaced on a blocking class, one call per step. A session's `gateway.sock` is bound and
  served outside the session table's lock (`Sessions::gateway_socket`, one bind for each session).

**The control plane** (`saman::plane`, prevention B, 2026-12-21). A thread that answers the runners and the user (the
hub's queue owner `runners-queue`, `serve`'s loop `serve-loop`) marks itself with `saman::plane::enter(NAME)` for the
time it answers. The owner crates' primitives that wait ask `saman::plane::check(WHAT)` first: `draugr::run` and its
kin, `eitri::fs::remove_dir_all`, `eitri::tree_blocks` (and `_links`, `_once`), the atomic writes `eitri::replace_file` (and `_mode`,
`replace_via`: each syncs, and a sync waits behind every other write of the disk; desktop 2026-12-22, a `result.json`
write on `serve`'s loop stood still 52 s behind a pool release and the link was lost), and `stund::sleep_blocking`
through a hook that the first
`enter` installs (`stund::on_blocking_wait`: stund can not depend on saman). An async owner, the registry's turn of a
runner (`runners-registry`), is marked in each of its polls (`saman::plane::marked`): its ssh dial is async and waits
off the thread, so it passes; a blocking call in a turn does not. On a marked thread the check panics under raun's sandbox
(`saman::plane::strict`) and says one warning per call site elsewhere. The work goes to a blocking class or a file
thread (`Blocking::off`, the queue's `file_effect`, `serve`'s calls), which runs unmarked. The static half is the rule
`no-blocking-on-plane` over `standards.toml [control_plane]`: a file in `entries` calls none of `apis` but in a closure
given to one of `classes`. The tests that prove each thread answers while slow work stands still:
`queue::tests::findings::a_slow_disk_pass_holds_no_message_of_the_queue`,
`registry::tests::pause::a_pause_answers_while_another_runners_dial_stands_still` and
`sync::outputs::lock_hold_tests::a_borrow_probes_and_mounts_with_the_partition_lock_free` and
`serve::platform_tests::parallel_record::the_end_of_an_attempt_writes_its_result_file_off_the_loop` (a call that a test
drives by hand runs its work under `saman::plane::off`, so only the loop's own part meets the check).

**The work meter** (`saman::plane::spend`, `saman::plane::turn_spent`, prevention D). Work that grows with data calls
`spend(n)`: one unit per entry of eitri's directory reads (`tree_blocks`, `remove_tree`, `fs::read_dir`), one per row
of the job store's memory that the owner reads (`live_arcs`, `jobs` and their kin), and the steps of a unit key's walk
(forseti counts them in `passkey::Steps`, with no saman; `unitcache::metered` spends them). Only a marked thread counts,
and only in a debug build. `turn_spent()` gives the count since the last read and clears it: the runner model's scale
check reads it per owner turn and fails a turn whose units grow with the size of the fixture.

**Supervision** (`saman::supervise`). A child process the hub keeps (the local runner, the embedding engine, the embed
worker, a pack's parse worker) has one state, `ChildState` (`Starting`, `Running { pid }`, `Backoff { until, restarts,
how }`, `Down { reason }`), and one writer, the pure `transition(state, event, policy, history, now)`. The rules are
OTP's:

- A `Policy` says what an end means (`restart`), when the child counts as running (`start`) and how many handled ends in
  a row put it down (`handled_in_a_row`).
- `restart`: `Permanent` is started again after every end. `Transient`: only after a crash; a normal end (the engine that
  stops after its idle time) is `Down { Stopped }`, counts nothing, and the owner starts it again at its next request.
  `Temporary`: never started again by the supervisor.
- `start`: `OnSpawn` (a child with no hello) runs when its owner starts it. `Hello { within }` runs only at its hello,
  with its process id; the owner ends it when none comes in `within`. `pid` is `None` when the owner did not report a
  process id; it does not say that there is no process.
- The end of a process is typed (`How`), and `Backoff` and `Down { Intensity }` keep the last one.
- The restart intensity is 3 restarts in 60 s (`INTENSITY`, `WINDOW`). The next crash puts the child `Down { Intensity }`:
  it stays down until the hub restarts, with one WARN and one notice (`set_notice_sink`; the hub sends it as a `notice`
  event). A restart waits 1 s, 2 s, then 4 s (at most 8 s).
- An end that the owner handled (it removed the cause: `handled_end`) does not count for the intensity, and waits as each
  other restart. The third handled end in a row (`HANDLED_IN_A_ROW`) with no `progress()` between is `Down { Handled }`,
  however far apart they are.
- An owner may refuse its child (`refuse`, with a reason of its own type): `Down { Refused }` until the hub restarts.
- `Supervised` owns one child's state, its restart history and its `Service` `Beat` (label `starting`, `running`,
  `backoff` or `down`). It starts no process: the caller starts and ends it (through `draugr`). A child that runs all the
  time uses `Supervised::run(start)`, which starts it again after a crash. A child that starts on demand (the engine, the
  embed worker, the parse workers) tells its `Supervised` with `started()` and `ended(normal)`, ignores the backoff (it
  has its own inner one: each restart counts once), and asks `refusal()` before a start.
- Nothing is persisted: every child is `Starting` at the hub's start.

**Stop tree** (`saman::tree`). Every owner of a task, thread, store or child process is one entry of a `Tree`, with a
`Spec` (name, `Kind`) and a stop function that returns an `End`. `Kind::Task`, `Thread` and `Child` wait 5 s; `Kind::Store`
has no limit and logs a note every 5 s, and only `abandon` (the user's second signal) cuts it. The stop runs in reverse
start order (`Mode::InOrder`) or all at once (`Mode::Together`, for a sub-tree). `End` is `Stopped`, `Finished`, `Failed`,
`Panicked`, `Stuck`, `Kept` (an owner that stays on purpose, with its reason in code) or `Abandoned`. A strict tree
panics at drop with a live owner; an `add` after the stop logs an error and asks the owner to stop at once.
`eykt::clock::spawn_in(tree, name, fut)` spawns a task into a tree; `eykt::clock::Shots` is the one owner for a kind of
one-shot tasks; a `Shots` with no tree (`Shots::unowned`) belongs to an owner that is itself in the tree and calls its
`stop` (the runners' tasks, a socket's connections), and ends its tasks when the last handle drops. A part with its own
tasks or threads (a search project, the embed worker, the streams watcher) has a `stop` or `close` that the tree's entry
for the part calls: the part ends them, and joins its threads (a blocking read polls a stop flag with a short timeout).
`saman::live_threads()` lists the named threads that still run. No other stop path exists: a new owner goes into the
tree. The runners' queue ends only through `Queue::end` (its owner thread holds the queue, so a last-handle `Drop`
cannot end it).

**A lock across an await.** No guard lives across an `.await`, in any crate, with no allowlist. Clippy's
`await_holding_lock` and `await_holding_refcell_ref` cover the `std::sync` guards and `RefCell` borrows. Clippy's
`await_holding_invalid_type` (deny) covers the types of `[concurrency.await_holding]` in `standards.toml`:
`tokio::sync::MutexGuard`, `OwnedMutexGuard`, `RwLockReadGuard`, `RwLockWriteGuard`, `OwnedRwLockReadGuard` and
`OwnedRwLockWriteGuard`. The table is written into the `clippy.toml` of the root and of every clean crate (`cargo xtask
standards --write`), the owner's too. A guard held across an await has one owner instead: an actor that owns the state, an
ordered writer, or a short `std` lock taken after the await with no await inside it. A `tokio::sync::Mutex<()>` that only
makes async operations take turns is such a guard: the turns belong to an owner that runs the operations, and a new type
that hands out the same wait as a guard (a semaphore permit, a ticket) is the same lock under another name.

`saman::ordered::Ordered` is that owner for async work. It is one task that awaits each submitted `'static` job to its
end, one at a time (`owner.run(async move { … }).await` gives the job's output). The state that the turns protect lives
in the job's owner (an `Arc` that the job holds), never beside a lock. `Ordered::in_tree(tree, name)` puts it in the stop
tree. A part made where no runtime runs makes `Ordered::new(name)` (not started) and its own start calls
`Ordered::start(tree)` once; a job before the start gets an `Unavailable` error, and an owner whose task ended (the
stop, a panic in a job, its runtime's end) stays ended: a job gets a `Cancelled` error, and nothing starts it again.
A method that takes turns is
`async fn op(self: &Arc<Self>, …)`: it clones the `Arc`, moves its arguments into the job, and runs the body as
`self.turns.run(async move { me.op_inner(…).await }).await`. Its rules:
- **A caller that is dropped.** A job that was queued runs to its end, so no state is left half done. Work that must
  stop early takes a `saman::Cancel` that the job checks at its awaits.
- **The stop.** The job that runs finishes, and every job still queued ends: its caller gets a `Cancelled` error, never a
  hang. A `run` after the stop gets the same error. A panic in a job ends the owner the same way.
- **Whose owner.** An owner of the hub starts in the hub's stop tree, and the hub's trees are strict: a tree dropped
  with a live owner panics, so a test rig that makes a part starts its owners and ends them (`f.end().await`, or the
  part's own end). A part that is itself an owner (the runner, a search project) keeps its own strict tree, starts its
  `Ordered` in it and ends the tree in its own end. A part's drop only asks (`Ordered::stop`, which never waits): the
  owner says so with `Spec::asked`, so a tree dropped after the ask is no leak. The test barrier counts every job of
  every `Ordered` (`saman::ordered::pending`). A test rig that builds one part alone runs its owner's start on its runtime (`Settings::start_turns`,
  `Mirrors::start`), once for each runtime: an owner whose runtime ended stays ended.

**Enforced by:** clippy's `disallowed-methods` on `std::thread::spawn`, `std::thread::Builder::spawn`, `tokio::spawn`,
`tokio::task::spawn`, `tokio::task::spawn_blocking`, `tokio::runtime::Builder::new_*` and `std::sync::Mutex::lock`, clippy's `await-holding-invalid-types` (above), and
the scan rule `no-blocking-recv-on-ui` (`.recv()`, `.recv_timeout()` and `blocking_*` calls in crates marked `ui`; an
awaited `recv()` is fine). Owner: `saman`, with `stund` as co-owner: `saman` reads `stund`'s clock, so `stund` cannot use `saman` (it would be a cycle); its test clock locks a `std::sync::Mutex` itself and recovers a poisoned one the same way. (`co_owners` in `standards.toml`.) Conformance: `crates/std/saman/tests/conformance.rs`.

**Why.** A poisoned lock unwrapped turns one bug into a panic on every later call; a task nobody owns runs on after its
reason is gone; a blocking call on the UI thread freezes the window.
