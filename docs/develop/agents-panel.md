# The list of agents (the hub's part of the Agents panel)

The Agents panel shows the agents of one project: the sessions that run, the sessions that ended, and the agents of other
programs that are connected to the hub. This page is the hub's part: what it answers, what it keeps and who writes it.
The view is not built yet.

## One owner

A row is **not kept**. `einherjar::agents_list` makes it when it is asked:

- from the session's cell when the hub holds one (the cell owns a live session's state);
- else from its row in `asession` (`runtime.db`), which a restart reads;
- from `stjorn::outside::Bound` for an agent of another program.

The bus store `agents` (a `straumr::Volatile`) only says which ids changed. Its writers are the session's cell (at its
publish, and at its end), `agents/forget`, `agents/conversation/delete` and the attach and detach of an outside agent.
There is no timer. A reader takes the store's cursor before it reads, so it misses no change.

## The wire

All of these are for the class `user` only.

| Method | What it does |
|---|---|
| `agents/rows {project?, ids?}` | `{instance, version, project?, rows, others}`. `project` is a folder. `others` counts, for each other project, the agents that need you |
| `agents/profiles {}` | the profiles, each with `installed`. No program is started |
| `agents/forget {session}` | an ended session's row leaves the list. Refused for a session that has not ended |
| `agents/conversation/list {project?, none?}` | the saved conversations, the newest first, at most 1000, with the total `count`. `none` gives those with no stored row |
| `agents/conversation/delete {sessions \| project \| all, count}` | the one end of a conversation. When the number is not `count`, nothing is deleted and the error's data is `{kind: "count-changed", count}` |
| `agents/conversation/clean {apply?, count?}` | takes the text of private files out of the conversations saved before the hub did this ([hub.md](hub.md), "Saved conversations of agents"). Without `apply` nothing is written: `{files: [{session, name?, steps, private}], count, unreadable, applied: false}`. With `apply: true`, `count` must be the number that the answer without it gave, else the error's data is `{kind: "count-changed", count}`. Each file is written with a temporary file and a rename; no file is deleted, and a file that cannot be read is left as it is. Command: `drgnx transcripts clean [--apply --count N]` |

The event is `bus/change` of the store `agents`, delta `{kind: "agents", ids}`. An id that `agents/rows {ids}` does not
answer has left the list.

### A row

`id`, `name` ("Claude", "Claude 2"), `sign` (one or two letters), `number`, `project`, `folder`, `branch?`, `task?`,
`life`, `holds`, `turn`, `working`, `since`, `doing?`, `waiting_on?`, `files`, `requests`, `queue`, `parent?`, `outside`,
`needs_you`.

- `life.state`: `starting`, `live`, `changes {swap}`, `starts-again {attempt, of}`, `closed {why}`,
  `program-ended {code, last}`, `did-not-start {why}`, `ended {reason}`.
- `holds` is sorted: first what only the user can end. `hold`: `took-over`, `budget`, `failed {kind}`, `stopped`,
  `paused {by}`, `moves {why}`, `waits-for-job`; `pausing` says the running turn stops after its step.
- `requests`: `{id, title, detail?, options: [{id, name, kind}]}`. `queue`: `{item, text}`.
- `doing` that names a secret file, or a file of the deny list, is replaced by "Reading a private file"; so is every
  `doing` when the deny list cannot be asked. A question shows its full text, also of a private file, so that the user
  knows what is allowed; it is not stored. All text goes through the redaction of secrets.
- `needs_you`: a question waits, or the budget is used up.

### Changes to other methods

- `agents/start` takes `request` and `message`. A second start with the same `request` answers the same session and
  sends `message` once, also after a restart of the hub. A `message` that no process of the session took is not lost: it
  waits in the row's `queue` with the hold `failed {kind: "not-sent"}`, also when the session has ended.
- `agents/send` takes `request`. A message whose request the session took already is not sent again. The queue keeps the
  last 64 request ids.
- `agents/stop` takes `turn`. It stops only that turn; when it does not run, it answers `false` and changes nothing.
- `agents/do` names a waiting message by `item`, not by its place.
- `agents/permission` takes the request before it records "always", and records it only when the matrix, checked again
  after the answer, still allows. The second answer gets an error with data `{kind: "already-answered", by, what}`.

## A conversation

A view of an editor **holds** a session's conversation. The hub folds the session's entries into blocks: from the
running process, else from the saved file. Nothing is kept for a session that no view holds, and nothing is kept for a
saved one: each page reads the file again.

| Method | What it does |
|---|---|
| `agents/talk/open {session, holder, last?}` | the view `holder` of this connection holds the session (and no other): `{source, epoch, blocks, earlier, later, tail}`. `last` is 100 without one, at most 200. `source.from`: `live`, `stored`, `gone` (no conversation), `unreadable {why}` |
| `agents/talk/page {session, epoch, before \| after, limit?}` | the blocks before or after one. With an old epoch: the last blocks of the current one |
| `agents/talk/block {session, epoch, block}` | the inside of a block: `steps`, `diffs` (each side cut at 256 KiB), the whole `text`, or `output`, the tool call that `agents/tool-output` reads |
| `agents/talk/close {holder}` | the view holds nothing now. The end of the connection does the same for all its views |
| `agents/talk/focus {holder}` | the user's last key or click was in this view |

The event `agent-talk {session, epoch, seq, from?, blocks, tail?, reset}` goes to the connections with a view (a
connection gets events once it has sent `subscribe`), at most
once in 50 ms for a session. The blocks from `from` on are `blocks` now. `reset: true`: the change does not fit one
event, or the epoch is new, so the view asks again. An event of an old epoch is dropped.

- A block's `id` is the number of its first entry. It does not change within an epoch. The number of an entry never
  moves: a line of the file that cannot be read is a block `lost`.
- `epoch` is 0 for a saved conversation. A new process, a step back and a turn that was taken back give a new number.
- `kind`: `you`, `explored`, `text`, `finding`, `edit`, `step`, `answered`, `subagent`, `notice`, `cut` (you went
  back to an earlier step), `lost`. A `text` over 64 KiB is cut, with `more: true`.
- What has no entry is the `tail`: the questions that wait, what the turn does now and the queue.
- A page and an event have at most 200 blocks and 1 MiB, and are cut at a whole block.

### An agent's call to the editor

`work op=ui_call` goes to one editor, and the session keeps it (`kall::Editors`). Only an editor with a view of the
session, or one that asked for its entries, counts. The first call takes the editor whose view had the user's last
focus, else the one that opened a view last. The answer holds `editor`, the id of it. When that editor closes its last
view of the session or its connection ends, a call that runs fails with `EditorGone`; it does not go to another
editor, because a command could run twice. The next call takes an editor again. A call that names a pane or a
subscription of the earlier editor is refused with `EditorGone` until the agent listed the panes (`ui.panes`).

## What a row keeps

`asession.meta` holds `label` (name, number, sign), `project`, `start_request`, `unlisted` and `deleting`. No column was
added. The label is made in the write that makes the row, so a number is not given twice: it is the lowest free number
among the listed rows of the project. A row from before labels gets one at the hub's start.

A row leaves the list by `agents/forget`, or `agents.ended-days` days after its end (at the hub's start). It is marked,
not deleted, because it names its conversation. A conversation ends only by `agents/conversation/delete`: the row is
marked `deleting`, then the transcript file goes, then the row. A crash between them goes on at the next start.

## Limits

- The numbers of a session's turns go on over a restart of the hub (its row keeps the last one).
- The memory of answered permission requests is per process.
- An outside agent has no time, no steps and no holds: the hub knows its kind, project and folder.
