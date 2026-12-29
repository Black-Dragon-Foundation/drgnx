# When the hub stops answering

If `drgnx status` or any other command hangs or times out, the hub may be stuck. Do not kill it first. Ask it for its
state, then decide.

## Ask the hub for its state

The hub has a control socket that a thread of its own serves. It answers when the rest of the hub is stuck.
`drgnx status` asks it first: when a core part of the hub has stopped, the command prints the parts and exits
with 1. When only a service of the hub stands still (a database, the runners queue, a child process), the hub goes on:
`status` lists it as `degraded` until it moves again, the hub writes one dump and shows one notice, and a restart is
not forced. `drgnx restart` and `drgnx stop` use the control socket first too. If the hub stalls, systemd restarts it after 60
seconds without a sign of life, and writes the dump first; after three such restarts in one hour the hub only dumps and
tells. An outside agent can call the MCP tool `hub` with `op` `status` or `stacks` the same way. A stop that does not end in
10 seconds is forced: the stores drain for at most 5 seconds and the hub's process groups end.

Run:

```
drgnx debug stacks
```

The command asks the control socket for the dump. If the socket does not answer, it finds the running hub, checks that
the process is the one that holds the hub lock, and sends it the signal `SIGUSR2`. The hub handles that signal on a thread of its own. It does not use its socket, so it works when the socket
does not answer. In under 15 seconds the command prints the file that holds the answer:

```
hub pid 4242: its state is in <log folder>/stacks-<time>.txt
```

(Through the control socket the line reads `the hub's state is in <path>`.)

The file is plain text. Read it, and send it with a bug report: it holds no secret.

If the command prints that no new file came, the hub does not run a thread of its own for the signal (a hub from before
this command, or one that is stopped by the system). Then stop it with `drgnx stop`, or as the last step, with
`kill` on the pid in the hub lock.

## Ask the hub for its memory

```
drgnx debug memory
```

The command shows what the hub, the search process and the runners' service hold: the memory that is each one's own
(with its part in swap and its peak), what its allocator has given out, the large owners by name, with their sizes, and
what the allocator holds free ("at most": not all of it can go back to the system). `--json` gives the same as JSON.
The report holds names and sizes only. While the allocator is asked, a process whose memory is in swap can stop for a
moment.

`drgnx doctor` shows the same processes' own memory, the part in swap and the three largest owners. It does not ask the
allocator, so it never stops a process.

## What the file holds

- **Threads**: every thread of the hub, with its name, its state and the kernel call it waits in. A thread that waits
  in a lock call for a long time is the first thing to look at.
- **Accept loop**: when the hub last accepted a connection, and how many connections it serves now. A loop that has
  not accepted for a long time while clients wait points at a stuck loop.
- **Runners queue: owner thread**: what the one thread that owns the queue does now: it is idle (waits for a message),
  handles the messages of a batch, or runs a tick, and for how long it has done that. The part also gives how many
  messages wait, how long the first of the last batch waited, how long that batch took, and how many batches the thread
  took. A tick that lasts for seconds is why the queue's answers are late; the hub's other answers do not wait for it.
- **Runners queue frames**: the last 64 frames the queue handled, each with the runner it came from. A key frame shows
  as `key (not shown)`.
- **Runtime workers**: each worker thread that is inside a task now, with the task's name and how long it has been
  there. A worker that stays in one task for seconds is what stops the hub from answering.
- **Tasks**: each async task and where it waits. A task that shows `no frames` waits on something the dump cannot
  see. This part is only in Linux builds. A part that does not answer in 2
  seconds is named "no answer within N ms", and the other parts are still written.

## When the hub stays stalled on macOS

launchd has no watchdog. A hub that runs under it (`--supervisor launchd`) and stays stalled for 60 seconds ends
itself with exit code 75, so launchd starts it again. It does this once for each stall. It does not do it when the hub
has reached its hang limit (the same count that stops the restarts under systemd): it then only writes the file and
tells you.

## A part of the hub that is down

The hub keeps some programs as children: the runner of your own machine, the search engine, the embedding worker and
the parse workers. If one of them stops by itself, the hub starts it again after a short wait. If it stops 4 times
inside 60 seconds, the hub gives up on it until the hub restarts. You see one notice, `child-down:NAME`, and one line
in the hub's log. Search then answers with the reason, and the runner `local` takes no jobs. Run `drgnx restart` to
give the child its restarts again. A search engine that stops after its idle time is not a crash and does not count.

Some texts can stop the search engine each time. When one request stops it twice, search cuts the request to find the
text, records it and does not send it again; these stops do not count above. The hub gives up on the engine after 6 such
requests in a row with no answer between them.

## Notes

- The file is in the hub's log folder. Old files stay until you remove them.
- In the task list, `gave no answer` marks a task that did not run while the file was written. In a hub that stopped
  answering, the tasks that hold it are among them.
- `polled; where it waits is not known` means that the task runs, and that the disk was too slow to give the hub the data
  it needs to say where the task waits. Run `drgnx debug stacks` again: the second file usually has it.
- On macOS the hub writes every part but the task list, which says `task dump: not built in`.
