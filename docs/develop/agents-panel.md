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

The event is `bus/change` of the store `agents`, delta `{kind: "agents", ids}`. An id that `agents/rows {ids}` does not
answer has left the list.

### A row

`id`, `name` ("Claude", "Claude 2"), `sign` (one or two letters), `number`, `project`, `folder`, `branch?`, `task?`,
`life`, `holds`, `turn`, `working`, `since`, `doing?`, `waiting_on?`, `files`, `requests`, `queue`, `parent?`, `outside`,
`needs_you`.

- `life.state`: `starting`, `live`, `changes {swap}`, `starts-again {attempt, of}`, `closed {why}`,
  `program-ended {code, last}`, `did-not-start {why}`, `ended {reason}`.
- `holds` is sorted: first what only the user can end. `hold`: `took-over`, `budget {limits}`, `failed {kind}`,
  `stopped`, `paused {by}`, `moves {why}`, `waits-for-job`; `pausing` says the running turn stops after its step.
- `limits` of the hold `budget`: `{card, scope, unit, limit, spent}` for each limit that is used up, as it is now.
  `unit` is the kind of the limit (`usd`, `usd-est`, `tokens`, `count`, `limit-share`). `budget/raise {card, seen,
  limit, resume}` raises only that one; `seen` is the row's `limit`. The list is empty until the card is made, and
  when the limit of something above the agent has no card of its own.
- `requests`: `{id, title, kind?, detail?, options: [{id, name, kind}]}`. `kind` of a request is the kind of its act, in
  the agent's word (`execute`, `edit`, …). `queue`: `{item, text}`.
- A title, a detail or `doing` that names a secret file, or a file of the deny list, is replaced
  ("Reading a private file", "Uses a private file"). Other text goes through the redaction of secrets.
- `needs_you`: a question waits, or the budget is used up.

### Changes to other methods

- `agents/start` takes `request` and `message`. A second start with the same `request` answers the same session and
  sends `message` once, also after a restart of the hub. A `message` that no process of the session took is not lost: it
  waits in the row's `queue` with the hold `failed {kind: "not-sent"}`, also when the session has ended.
- `agents/send` takes `request`. A message whose request the session took already is not sent again. The queue keeps the
  last 64 request ids.
- `agents/stop` takes `turn`. It stops only that turn; when it does not run, it answers `false` and changes nothing.
- `agents/do` names a waiting message by `item`, not by its place.
- `agents/permission` takes the request before it records "always". The second answer gets an error with data
  `{kind: "already-answered", by, what}`.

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
