# njosn: the one seccomp reader

`njosn` (Old Norse *njósn*, "watching"; `crates/hub/njosn`) reads what a tree of tasks does through a seccomp user
notification. It only records and never decides: every notified call is answered "continue", and the kernel then applies
Landlock and the deny-list to it as it would untraced. It is the only crate that makes, serves or answers a listener
([the standard](standards/seccomp-listener.md)). Two users: gleipnir's shell tracer ([sandbox.md](sandbox.md)) and the
runner's recorder ([sleipnir.md](sleipnir.md)).

## The filter

`program(arch, CallSet)` builds the classic-BPF program and `install(&InstallOptions)` installs it on the calling thread
after `no_new_privs`, with `SECCOMP_FILTER_FLAG_NEW_LISTENER`. It returns the listener fd, close-on-exec.

- `CallSet::Opens` is gleipnir's set: the open calls, the process calls without `exit` and `exit_group`, and the
  nesting call. A listener that is gone answers every notified call with `ENOSYS`; a task whose exit is notified then
  dies by a signal, so a hand-off that fails could not end with its exit code.
- `CallSet::Reads` is the recorder's set: every group of the table below, and `io_uring_setup`, which gets `ENOSYS`
  (a ring reads files with no call that a filter sees).
- Classic BPF sees only the register arguments. A call that needs a pointer's contents is read by the listener.
- A call of another architecture (`int 0x80`, a call with the x32 bit) is notified, never allowed unseen. The listener
  answers "continue" and reports `Loss(ForeignAbi)`.
- Each program holds two no-op compares, the marker `0x6e6a6f73` and the marker's version, so an outer listener knows
  a njosn program (see "Nesting").

## The call table

One table (`table.rs`) gives each call its group, its number on x86_64 and aarch64, the arguments to read, and the
condition when only some forms count (a `clone` that is not a thread, `newfstatat` with a path, `prctl` with
`PR_SET_CHILD_SUBREAPER`).

| Group | Calls |
|---|---|
| Open | `open`, `openat`, `openat2`, `creat`, `open_by_handle_at` |
| Stat | `stat`, `lstat`, `newfstatat`, `statx`, `access`, `faccessat*`, `readlink*`, `getxattr` forms, `statfs`, `inotify_add_watch` |
| List | `getdents`, `getdents64` |
| Exec | `execve`, `execveat` |
| Change | `mkdir*`, `mknod*`, `symlink*`, `link*`, `rename*`, `unlink*`, `rmdir`, `truncate`, `chmod*`, `chown*`, `utimensat`, `setxattr` forms |
| Socket | `connect`, `bind`, `sendto`, `sendmsg` |
| View | `mount`, `umount2`, `pivot_root`, `chroot`, `open_tree`, `fsopen`, `fspick`, `move_mount`, `mount_setattr`, `setns`, `unshare` |
| Process | `fork`, `vfork`, `clone`, `clone3`, `exit`, `exit_group`, `prctl(PR_SET_CHILD_SUBREAPER)` |
| Nesting | `seccomp` |

## The listener

`Listener::start(fd, Options, sink)` starts two answering threads on one fd (one at a time takes the receive). Per
notification a thread does the receive, then between two `NOTIF_ID_VALID` checks the reads and the live resolution of
the paths, then the answer, then the events. A call that goes away before the answer is counted as `aborted`. An answer or a `NOTIF_ID_VALID` check that a
signal cuts gives `EINTR` (the kernel takes the listener's lock with `mutex_lock_interruptible`, `kernel/seccomp.c`);
it is made again, because `EINTR` says nothing about the task.

**A listener that dies.** When the listener's fd closes, the kernel answers each notified call with `ENOSYS`. glibc
ends a thread with a loop around the `exit` call (`nptl/pthread_create.c`), so under `CallSet::Reads` a thread that
ends after that uses one core and never ends. Such a tree cannot run correctly any more: every open fails too. The
runner therefore ends a traced job when its recorder dies (docs/develop/sleipnir.md, "The recorder").

- **Reading.** A string, an `argv` or a socket address is read with `process_vm_readv` on the task's tid, one page at a
  time, never across a page that may be unmapped, at most 4096 bytes for a path. No `/proc/<pid>/mem` file is cached
  (a task that execs shares its memory object with its parent until the exec; a cached file reads the wrong memory).
- **Tasks.** `tasks.rs` keeps one table of tasks, each by its `TaskId { tid, tgid, start }` and a pidfd. A tid that came
  back has a new start time, so it is a new task. A first sight gives `Born` with the nearest known ancestor (never
  `None` while one is known). A call that makes a task is noted before its answer, and the next notification of that task
  reads `/proc/<tgid>/task/*/children`; an `exit_group` reads them always, also before its answer, while the task is
  blocked and the children are still its own. So a task whose parent went has a known ancestor, and in a subscription
  it stays a member. A fork that goes away before its answer takes its notes back. The read is in the measured answer
  time. Not covered: a parent that is killed after its fork and before its next notification, a child that a sibling
  thread makes between the read and the exit, and `CallSet::Opens` alone, which does not notify `exit_group`. An `execve`
  is noted before its answer and confirmed at the next notification from `/proc/<tid>/exe`, which gives the `Exec`.
  `Gone` is given when a task ends.
- **Resolution** (`resolve.rs`). A path is resolved when it is read, in the task's own root (`/proc/<tid>/root`, so a
  container task's paths are inside paths): each symbolic link on the way is one `Resolved { link: true }` entry, then
  the end. A missing last component names the nearest existing parent's child. A loop (more than 40 links) or a path
  longer than `PATH_MAX` is `Loss(UnreadPath)`, and the call goes on to the kernel's own `ELOOP` or `ENAMETOOLONG`.
- **Views.** A task that unshared or entered another mount view (`unshare`, `setns`, `mount`, `pivot_root`) is watched:
  at each later notification its mount namespace is compared with the first task's, and a difference gives
  `Loss(ForeignView)` (its paths cannot be resolved in the recorder's view). The watch is noted before the call is
  answered, because the task's next call may come on the other answering thread at once; a call that fails costs only
  the later checks. A task that is no more in the table cannot be watched: that is the same loss. Not covered: a change
  of the root (`chroot`) by one thread or process that shares it with others (`CLONE_FS`), and a `mount` in the first
  task's own namespace, which changes the files and not the identity of the view.
- **The sink** is bounded; a full queue blocks the answering thread, so the answer has been sent already. A sink nobody
  reads turns the reading off. `Ended` counts the notifications by kind, `aborted`, `losses`, `ignored`, `unread` and
  the answer time in a histogram (bounds 1 µs, 2 µs, 4 µs … 1.05 s).
- **Pids** are in the supervisor's pid namespace. A notification with pid 0 (a task the supervisor cannot see) gives
  `Loss(PidInvisible)`.
- **Paths the helper cannot place.** A path that goes on through `cwd`, `root` or `fd/N` of `/proc/self`,
  `/proc/<pid>`, or through `/dev/fd/N` (or a standard descriptor), is `Loss(UnreadPath)`: the helper is not in the task's
  pid namespace, so the link's target is not found. `openat2` with `RESOLVE_IN_ROOT` is the same loss (an absolute path
  is then relative to the descriptor). A folder that the helper may not search (`EACCES`) is that loss, not an absent
  path. The loss of a relative path that did not resolve names it joined to its base (the working directory or the
  dirfd's target), so the reducer can place it by its text; with no base it names the relative text. The numbers of a call's events are taken before the call goes on, so the call that came first has the lower
  number whatever answering thread sends first; the reducer reads the calls in that order.
- **More rows.** `chdir` (an existence read), and the calls of newer kernels (`getxattrat`, `listxattrat`, `setxattrat`,
  `removexattrat`, `file_getattr`, `file_setattr`, `open_tree_attr`) are in the table. A kernel `#!` or `PT_INTERP` read
  has no notified call: the interpreter is a tracked file only through the image or the tree, as for any program.
- **The last task.** `Listener::wait_gone(within)` is one `poll` on the listener fd: the kernel sets `POLLHUP` when no
  traced task is left. `exit` and `exit_group` stay notified (a task's end attributes its orphans). The recorder uses it
  at the end of a job, so a long-lived task (a cache server) does not lose the recording. `njosn::SOURCES` holds the
  sources that decide what a recording says; `sleipnir` hashes them into the recorder's version.

## Mount classes and the write log

`MountTable` maps the inside paths of a recorded job to a class by the longest mount prefix: `Tree`, `GitDir`,
`Output`, `Artifact`, `Scratch`, `Kernel`, `Probe`; a path under no mount is an escape. `Probe` is a place that a tool
looks in and finds nothing (the preset's `probe-roots`): the stat of an absent path is no input, a file that exists there
is an escape. A path that starts at `/proc`, `/sys` or `/dev` is not walked (the helper is outside the task's pid
namespace, where `/proc/self` cannot be read); the folder `/` is a step of every walk, so a stat or an open of it is no
input, and only its listing is an escape. `WriteLog` keeps which unit (or the stage)
made each path or abstract socket name, so a read by another unit is `Loss(CrossUnit)`. Both are plain data: the
reducer in `sleipnir` uses them.

## Nesting

A task can have one listener above it. A recorder runs a program that has its own listener (gleipnir's tracer), so the
outer listener forwards: it notifies `seccomp(SECCOMP_SET_MODE_FILTER, NEW_LISTENER, …)`.

- If the program has the marker, the flags are only `NEW_LISTENER`, `WAIT_KILLABLE_RECV` and `RESTART_BEFORE_RECV`,
  `no_new_privs` is set and the task is in no subscription, the outer answers with `ADDFD` and `SEND` of one end of a
  socket pair. The inner `Listener::start` sees a socket fd and reads frames from it; no second kernel filter exists.
- Any other call is continued, and the kernel gives `EBUSY`, as with any listener above the task. A program without the
  marker also gives `Loss(ListenerRefused)`.
- The frames are JSON lines: `Hello { calls }` (with `SCM_CREDENTIALS`), `Event`, `Overflow` once on a full queue,
  `End { complete }`. A stream that ends before `End` gives `EndError::OuterGone`. The outer never waits for the inner:
  each subscription has a bounded queue. A subscription gets the events of its subtree and its own set of calls.
- One difference from a real nested listener: when the inner supervisor ends, its tasks get no `ENOSYS`, because the
  outer filter stays.

How it is built (`nest.rs`, `forward.rs`):

- **One owner.** `nest::Tree` holds every subscription's state (pending, installed, ending, ended) and which task is in
  which one. `Tree::apply` is its one writer: it takes an input, decides and commits, and says what to do. It does no
  I/O. It lives in the task table, under the table's one lock. The answering threads read and answer around it, and the
  result of an `ADDFD` comes back to it as an input.
- **Membership.** A task is a member from its first sight, taken from its parent's record by tid and start time (a
  reused tid is another task). A call that makes a task is noted before the answer, so the new task is covered by what
  covered its parent at that call. A child that a parent was seen to have, and that made no call yet, counts as a
  member from then on.
- **The end.** A stream ends (`End { complete: true }`) when its install is answered and no member is left and no
  answered call of a member is still waiting for its events. A listener that is stopped ends every stream with
  `complete: false`; the kernel's hangup ends them as complete as the tree knows.
- **The tree decides where each event goes, when it decides the step.** No event asks the tree for its stream when it
  goes out. A call's notification gets `Output::Call { to, counted }`: every event of that call goes to stream `to`,
  and a counted call holds the stream's end until its events are out. Every call of a subscription is counted, also
  while its install is pending: the `ADDFD` with `SEND` wakes the task before the tree has its result, so the task's
  next call and its exit may come first (r06). An answered call's events go out after the
  answer, so its task may exit on another answering thread first; they still go to `to` (a task that is gone is in no
  stream). The task table gives each event that it makes (a `Born`, a `Gone`, a loss of a first sight) with its stream
  (`tasks::Routed`), read in the same step under the table's lock: a `Gone` gets its task's stream before the tree is
  told that the task ended, so the end frame comes after the `Gone` of the last member.
- **One install per task.** A second install of a task that is in a subscription gets `EBUSY`, whichever thread asks
  first. One install runs at a time, from its decision to the result of its answer (the install gate), so a restarted install call (a signal) is decided afresh after the result of the removed one, and a task that the answer woke never sees an install that is half done. An install whose `ADDFD` fails is answered with the
  error (and `Loss(ListenerRefused)`), and only that subscription goes: the listener goes on.
- **Pumps.** Each subscription has one pump thread, a bounded queue, a non-blocking socket and its own stop. The pump
  applies the `Hello` (call set, pid hiding) when it writes a frame. The end of the listener asks each pump to stop and
  joins it, so an inner supervisor that does not read never holds it. A pump tells the tree when it read the `Hello`
  (`Input::Hello`) and when its thread ended (`Input::PumpEnded`), whatever ended it. Neither decides an end: the pump
  reads the `Hello` when its thread runs, which may be after the stream's end. Only the tree's outputs close a queue
  (the end frame, a dropped install). A member of a stream whose pump ended stays a member: its second install gets
  `EBUSY`.
- **The stop ends only a wait.** A pump reads its socket before it waits, and once more after a wait that the stop
  ended; it writes the same way. So a `Hello`, or room for a frame, that is there when the stop comes is still used,
  whether the pump thread first runs after the stop or its wait sees both at once.
- **An inner supervisor must start before its tasks end.** A stream whose `Hello` is not in its socket when the outer
  ends is closed with its queued events unsent, and the inner reads `OuterGone`. At the end, what the socket takes
  without waiting is written.
- **Known limits.** A member that is killed with no notified `exit_group` keeps its stream open until the kernel's
  hangup. A task made before the install, whose parent was not seen make it, is matched by order of the parent's
  calls. A new thread takes the note of what covered the thread that made it; when two threads of one process made tasks and nobody can tell whose the new thread is, it is a member of the candidates' subscription (a record too wide only widens a stream; one too narrow could miss a call). A thread whose creator was never seen joins the subscription of any thread of its process. When the candidates are in more than one subscription, the thread is put in the lowest-numbered one and every one of them is marked: its stream ends with `End { complete: false }`, which the recorder reads as "key the whole tree".

## Loopback owners

`loopback_owner(b, tid, addr)` finds the task that listens on a loopback address, from `/proc/<tid>/net/{tcp,tcp6,udp,
udp6}` and the descriptors of the tasks. After a loopback `connect` the listener finds the owner at once (the net tables
are gone after the job) and emits `Event::Owner { call, owner }`. The reducer uses it to see data that passes between units.

## The shim and the probe

`record::record_main` is the shim (`drgnx-njosn record [--sock PATH] [--nonce N] -- CMD`). It connects to the helper's
socket, installs the filter (`CallSet::Reads`, the features of `probe::kernel`), and sends `Hello { nonce, fd }` with a
raw `write` (std's socket write is a `send`, which the filter notifies). It reads one line; after `ready` it execs CMD.
If the connect fails or the kernel refuses the filter, CMD runs untraced. A failed connect is never silent: the shim
writes one line to stderr, `drgnx-njosn: no recorder: errno=N: words` (`record::no_recorder_line`), and at the end the
helper reads `N` back from the stage's log (`record::no_recorder_errno`), so the recording's outcome is
`Untraced(NoConnect(N))` (13 is SELinux: the container's type may not connect to the helper's socket). If the helper does not take the fd, the shim
exits with 125. An exec failure is 127.

**The socket's SELinux label.** On a runner with SELinux enforcing, a container (`container_t`) may not `connect` to a
socket that the helper made with its own type (`unconfined_service_t`): the shim got `EACCES` (live run, 2026-12-18).
The helper therefore writes `system_u:system_r:container_t:s0` to the `sockcreate` attribute of the thread that binds
`njosn.sock`, just before the `bind`, and clears it right after (`helper::label::with_socket_label`; one writer, the
thread of `Recorder::start`). The type has one source, `podman::trace::CONTAINER_TYPE`: the traced container gets it
as `--security-opt=label=type:container_t`, and the socket's label is built from the same constant. Where the label
cannot be set (no SELinux, or the write is refused) the socket is made as before and the helper logs a line.
Isolation does not come from the label: a container with other categories (`s0:c101,c201`) connects to a socket
labelled `s0:c100,c200` as well, so the level would add nothing. It comes from the mount: a job reaches only the
sockets that its own podman line mounts, and the nonce in the shim's hello is checked by the helper.

`probe::kernel()` tests the features with real calls on its own process (`pidfd_getfd`, `SECCOMP_GET_NOTIF_SIZES`) and
reads the kernel release for the ones that have no test; `Features::access` means that the notification sizes answer.

**A recorder's flags come from the probe.** `InstallOptions::recorder(calls, &features)` is the one place where a
recorder's filter flags are chosen; the shim and `gleipnir::trace` both use it. Where the kernel has
`SECCOMP_FILTER_FLAG_WAIT_KILLABLE_RECV` (5.19 or later) it is on: from the receive to the answer the task sleeps
killable, so a signal waits for the answer and a received call is never restarted (a fatal signal still ends the
task). On an older kernel a signal after the receive gives up the call; it comes again as a new notification, and the
old one fails `NOTIF_ID_VALID` and counts as `aborted`. The flag also means that a supervisor that stops answering holds
its tasks against every signal but `SIGKILL`. `tests/red.rs` r25 and r25b show both paths on a real kernel.
`Listener::tasks_alive` tells, by `POLLHUP` on the listener fd, whether a traced task is left.

## Tests

`tests/red.rs` runs real tasks under the filter (the test thread installs it on itself, so each task it makes is
covered). A test keeps the handle of a thread that installed a filter until the listener on its fd has started:
glibc's `pthread_detach` of a thread that is already in its end waits for that end, and only the listener lets it
happen (`r05b` forces that order). `tests/conformance.rs` is the owner's side of the standard; the scanner rule is tested in
`xtask/tests/standards.rs`. The tests need a kernel with seccomp user notification; `r08` also needs user namespaces.
