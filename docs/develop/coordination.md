# Agent coordination: the store, the tools, delivery

User docs: [Agents → Working together](../guide/agents.md#working-together). The hub and its socket:
[hub.md](hub.md).

Several agents on one project share what they decide, not only what they edit. The problem drgnx solves first is
**stale beliefs**: one agent changes the picture (a decision, a moved file, a feature dropped) and the others keep
working from the old one. So the shared state is explicit, versioned, and **enforced**.

## The store (`work.db`)

The tables below are those of schema 6, the shape the compat views keep for the readers ([The writer](#the-writer-runtimecratesnorn-runtimecratesurdr)
has the schema 7 mapping). Only the hub writes them. The operations keep the names they had (`claim`, `heartbeat`, `release-stale`, `decisions-since`, …):
each name below is the rule, which `norn::write::{tasks,decisions,messages,cards,agents,
review,event,prune}` implements.

No client reads these tables: what is shown of coordination comes from the hub.

Schema 6 (Ratatoskr): every `data` column (`node`, `job`, `jtask`, `card`, `event`) is JSON text, checked by the
database (`check (data is null or json_valid(data))`), written and read through the record schemas of
`norn`. A null value leaves its
key out, so a missing key and a null are the same. Three facts that used to be matched in printed text are columns now:
`event.turn` (1 for a turn's `start` and `stop`), `message.answers` (the id of the question message it answers) and
`card.ref` (an `ask` card's question event). No SQL matches printed text.
`meta` `compat-read` is `6`: the level a reader understands.

**No migration.** There is one schema (`norn::schema`); a `work.db` of another schema is deleted and made again by
the hub, and its records are imported again from the docs ([store.md](store.md#one-schema-no-migrations-before-launch)).

| Table | What |
|---|---|
| `job` | id, title, plan, repo, status (`proposed` `running` `paused` `stopped` `done`), created, data (the proposal, budget, review notes: JSON) |
| `jtask` | id (`JOB#N`), job, n, title, role, status, agent, lease_until |
| `jdep` | task → the task it depends on |
| `decision` | n, kind (`build` `wait` `wont-build` `replaces`), subject, task, paths, reason, author, status (`current` `proposed` `replaced`), replaces, at, ver |
| `message` | id, job, sender, recipient, text, state (`queued` `delivered` `read` `acted` `held`), reason, at, delivered, read, acted, answers (schema 6) |
| `card` | id, job, task, kind, title, data (JSON: the waiting session, the request, …), state (`open` `settled`), at, settled_at, choice (schema 4), ref (schema 6) |
| `event` | id, at, agent, job, task, kind (`drgnx-coord-event-kinds`), summary (one line, at most 200 characters), data (JSON), turn (schema 6) — what happened, oldest first (schema 5) |
| `agent` | id, kind, name, cwd, worktree, branch, base, plan, task, pid, started, seen — who works, and where (schema 5) |
| `review_mark` | agent, path, state (`accepted` `pending`), hash, at — the user's review marks on an agent's changes (schema 5) |
| `meta` | `log-version` (the decision log's version), `seen:AGENT` (the version an agent last read) |

- **Tasks:** statuses `pending ready claimed running needs-input in-review done failed dropped`. A task without
  dependencies starts `ready`, the rest `pending`; `done` makes a task whose dependencies are all done `ready`.
- **Claims are leases:** `drgnx-coord-claim` runs in one `begin immediate` transaction (two processes woken at the
  same instant over 30 tasks: each task goes to exactly one); a claim lasts `drgnx-coord-lease-minutes` (15),
  renewed by `drgnx-coord-heartbeat`; `drgnx-coord-release-stale` frees silent ones (the hub runs it every minute
  and sends `lease-released`; it renews the claims of its own live agents first). A task waiting on the user
  (`needs-input`, `in-review`) keeps its claim. Only the holder changes a task's status.
- **The decision log:** one version, raised by every decision (a decision's `ver` is the version of its last
  change, so a later `replaces` shows up in `drgnx-coord-decisions-since`) and belongs to a job. The user's decisions
  are current and always win; an agent's are current inside its own claimed task — and it may replace only its own
  decision in that task — otherwise **proposed** (for the reviewer and the user). An agent is not left behind by its
  own decision; one agent records at most `drgnx-coord-decision-rate` (6) a minute.
- **Freshness is enforced:** every write — claim, status, decision, message — takes the version its author last read
  (`seen`). Behind: nothing is written, and the answer is `(:held t :version V :changes DECISIONS)` with every change
  since. A `seen` ahead of the log is an error ("seen_version … is from the future"), never a pass: nothing was read at
  a version that does not exist yet.
- **Messages:** states only move forward. A reply (the recipient writing back to the sender) marks what it answers
  `acted`. Limits against chatty loops: an agent's undelivered queue holds `drgnx-coord-queue-limit` (20); one
  agent sends another at most `drgnx-coord-pair-rate` (6) a minute. Beyond either a message is `held` with its
  reason (`queue full`, `too many between these two`); the user's own editor, which sends with no sender, counts as the sender
  `user` for both that limit and the replies it makes. Escalations to `user` are never held as a full queue.

### Reading work.db

Clients do not open work.db: they read through the hub's methods ("Who opens work.db" below). A newer schema is
read when its `meta` `compat-read` is at most the level a reader understands.

### Events, the registry and review marks

- **Events:** `drgnx-coord-event-add` (`:agent :job :task :kind :summary :data :at`) and `drgnx-coord-events` (`:since :agent
  :job :task :kinds :limit`, oldest first, ids after `:since`: a viewer keeps the last id and asks for what is newer;
  indexed by `at`, `(agent, id)`, `(job, id)` and `(kind, id)`). The writers above add their event in the **same
  transaction** as the change, so the two are there together or not at all: claim (`claim`, only when the task
  was `ready`: a holder's renewal writes nothing), release-stale (`release`), set-status and force-status (`status`),
  decide (`decision`), send (`message`; to `user`, `question` when asked with `:question`, as `work op=ask` does, or —
  from drgnx's own agents, never from an `ext:` one — with a text starting `[escalation]`), card-create and
  card-settle (`card`; an `ask` card is a `question`, see below), card-set (`card`, when its state changes: a reopened
  card shows) and job-set (`job`, when its status changes). A held write (behind the log) or a refused claim writes
  nothing. `edit`, `test`, `start`, `stop`, `review`, `accept`, `revert`, `answer` and `comment` are written by their
  own sources through `drgnx-coord-event-add` — for the hub's sessions and jobs (turns, edits, permissions, verdicts,
  merges), the hub ([hub.md](hub.md#events)).
- **What `data` may hold:** small data — a plist of strings, numbers, `t`, nested plists and lists of those, and
  the enum symbols of `drgnx-records-event-data`; anything else (a buffer, a function, a hash table, a symbol no
  schema covers) is an error. It is stored as JSON; over 4096 characters only `{"truncated":true,"size":N}` is kept.
  It is parsed back by the schema; `read` is never called. A key given twice keeps its first value. An `edit` event
  carries a path, a hash and line counts — never file contents or environment values.
- **Questions:** one model for everything that waits on the user. A `question` event is a message to `user` that asks
  (`drgnx-coord-send` with `:question` — `work op=ask` — or an escalation, a text starting `[escalation]`, from drgnx's own
  agents: an agent outside drgnx (`ext:…`) asks only through `work op=ask`, so its messages are never questions, whatever
  they say; data `(:message ID …)`) or an `ask` card (data `(:card ID)`). An `answer` event closes
  it: its `data` holds `(:question EVENT-ID)`. Settling an `ask` card writes that answer itself (by `user`);
  the questions with no answer are the open ones.
- **Retention:** `drgnx-coord-events-prune` (`:before`, seconds since the epoch; default
  `drgnx-coord-event-retention-days`, 30, ago) forgets older events except `question`, `answer` and `decision`.
  `drgnx-coord-events-prune-daily` runs it at most once in 24 hours (stamp in `meta` as `event-pruned`) and never
  signals (a locked database waits for the next call, any other error is a message): meant for a periodic tick. On
  every call it also holds the log to `drgnx-coord-event-max-rows` (100,000), the oldest going first (questions,
  answers and decisions apart), so a busy day is bounded before the next prune. Event ids are `autoincrement`: an id is
  never given twice, even after the newest rows were pruned.
- **Busy database:** the hub's writer is `work.db`'s only writer; a busy one (another process holds the file's write
  lock) is an error to the caller (`internal` "work.db is busy; retry"): claims, cards, messages, decisions and events
  then did not happen, and say so. Telemetry (an agent's `seen`, the edit and test events) answers `{}` or
  `{"ok": false, "busy": …}` instead: losing a heartbeat or an edit note must not fail the work it describes. A bad kind
  or bad `data` still fails.
- **Registry:** the `agent` table (`write::agents`): an id is required; what is not given is kept, and when the agent
  started; `clear` lists fields to set to NULL; `seen` stamps an agent alive now and returns the stamp.
- **Review marks:** `review/mark` writes one (agent, path, state, hash); each is (path, `:state`, `:hash`, `:at`). Accepting or reverting is a review layer only:
  nothing in the files changes.

## The writer (`crates/hub/norn`, `crates/hub/urdr`)

Ratatoskr writes the coordination tables through `norn`, on schema 7, and is their only writer
(`crates/hub/norn/tests/parity.rs` keeps the frozen results of the writers it replaced as the
conformance data). Rules:

- **One writer, the graph writer.** `norn::store::CoordDb` is a thin wrapper over `urdr::graph::WriterHandle`: every
  `CoordDb::write(meta, f)` is one request of the graph writer (group commit, a savepoint of its own, answered after
  `COMMIT`; a failed `COMMIT` that left the transaction open is rolled back, so the one writer never stays stuck in
  it; [store.md](store.md#the-writer-task-1)). The writer's opening rule (`norn::schema::open_rule`) makes a
  missing file, and a file of another schema again ([store.md](store.md#one-schema-no-migrations-before-launch)); the
  hub hands its writer to `CoordDb::with_graph`, `CoordDb::spawn` (tests) starts one of its own beside the path.
  `CoordDb::end` stops that one and joins it, so its lease is free when it returns (every clone's next write is
  refused), and `CoordDb::register` ends it with a stop tree (a test's front does). Nothing here opens a second write
  connection.
- **Every write has an author.** The writer inserts the request's `tx` row first, from the `TxMeta` the caller gives
  `write`; the author is never an argument:
  - a coordination tool: the session's identity (`Identity::tx_meta`): class `agent` (a session drgnx runs) or `ext`
    (an outside agent), actor `agent:SID` / `ext:KIND:PID-HASH`, its session, profile and job, tool `mcp:<name>`;
  - an editor method (`cards/settle`, `messages/*`, `events/add`, `review/mark`) from the user's connection: actor
    `user`, class `user`, tool `proto:<method>`; a seam method (`coord/*`) and a service connection's write actor
    `hub`, class `system` (`holl/src/coord.rs`, `tx_meta`);
  - the gateway's `spend` rows and the rate card of a held report: actor `hub`, class `system`.

  The rows of the kept tables a write made (`event`, `message`, `card`, `review_mark`, `agent`, `job`; `spend` from
  Task 12b) carry that tx in their `tx` column (a later update of the row moves it), so excise blanks the right ones
  (see "Excise" below).
- **Writers take the transaction.** Each `norn::write::*` writer takes `&mut WTx` (`urdr::graph::Tx`), runs its SQL
  through `tx.sql()` and the entity and link primitives with `&mut tx`; readers take the read connection (`&Tx`,
  a plain `Connection`) and read the kept tables and the compat views. `CoordDb::read` runs on a reader thread of
  the file's read lane, outside any transaction.
- **Hub keys are `meta`.** `write::meta` (`log-version`, `seen:AGENT`, `held:AGENT`, `rate-told:AGENT`,
  `event-pruned`) reads and writes the `meta` table, through the class guard (`setting:` keys are the user's). Since
  schema 23 `meta` is the one table of the keys and the schema number (`kv` and the read-only view are gone).
- **Decisions are entities.** `decide` writes an entity of kind `decision` (`id decision:N`, `title` the subject,
  `status`, `body` the reason, `data {n, kind, task?, paths?, author, at, ver, job?}`), `N` one past the highest
  number so far, a `supersedes` link to the decision it `replaces` (when that number exists; else the number stays in
  `data.replaces`), and bumps the `log-version` counter in the same transaction (call 4: `seen:*` keys keep working).
  A replacing current decision marks the old one `replaced` (a new version) and gives it the new `ver`. Rates and
  the HELD rules are unchanged. The readers read the `decision` view.
- **Job tasks are entities.** `job_create` makes `task:JOB#N` (`data {job, n, role}`, status `ready` or `pending`)
  and a `blocks` link from each dependency to the task that waits on it (a dependency the job does not have is left
  out). `claim` sets status `claimed`, assignee and `lease_holder` to the agent, `lease_until` and **bumps
  `lease_epoch`** (a renewal by the holder is a claim again: the epoch moves); `force_status`, `set_status`,
  `heartbeat`, `renew` and `release_stale` update the entity (a version in `entity_hist`, `field_tx` naming the tx);
  a released task keeps its epoch and has no holder. The readers read the `jtask` and `jdep` views. A job task's
  `project` is the tx's project (none from the front's methods or the tools yet: Task 13/14 give the tracker's
  tools theirs).
- **Not ready.** While the graph writer is not ready (the opening rule failed or waits) a
  write is `NotReady` with the opening rule's text, and a read too. There is no read-only mode for a newer schema: a
  file of another schema is made again.
- **Follows the file.** The hub's 2 s schema tick calls the writer's `tick`: the writer runs its rule again while not
  ready and opens a replaced file (R-T14-2). The reads follow the file on their own: they run on the file's read lane
  (`urdr::Reopen`), which opens at the first read and again when the file's `(dev, inode)` changed, checked on each
  read. A read or write that finds the store not open asks the writer to look once
  itself first, so a `work.db` made or migrated after the hub started is used by the next call, the front's methods
  and the coordination tools alike, not 2 s later.
- **Excise.** `write::CoordBlanker` (`write::blankers()`, added to every `urdr::graph::excise::excise` call) blanks
  the copies the kept tables hold: an `event`'s summary and data written by an excised tx or about an excised task
  (`event.task`); a `message`'s text by `message.tx` (a coalesced notice is found by whichever tx last updated it) or
  `message.entity`; a `card`'s title and data by `card.tx`, `card.entity` or `data.task`. The marker is the excise's
  `[excised TX]`, the data `{"excised": TX}`.
- **Events and meta.** `write::event`: the summary is one line of at most 200 characters
  (`runstav::text::one_line`), data over 4096 characters is stored as `{"truncated": true, "size": N}`, `turn` is 1
  for a `start`/`stop` whose data has `turn: true`, and the kind is one of the 18 of `EventKind`. `task` is the tracker's own (one per operation, written by `tracker::run`, never through
  `events/add`); every `event` row goes through `write::event::event` (`urdr/tests/one_write_path.rs` checks it).
  `write::meta` keeps `log-version`, `seen:AGENT` and `held:AGENT`.
- **Messages, cards, review marks and agents.** `write::messages` (`send`, `mark`, `message_prompt`, `notice`),
  `write::cards`, `write::review` and `write::agents` implement the rules below: `send`
  is held by the log version (an answer with the versions, never a write; a version from the future is an error),
  holds a message for a full queue (20, never for `user`) or a chatty pair (6 a minute), closes what the other side
  sent, and writes its `question` or `message` event in the same transaction; `mark` goes forward only and never from
  `held`; a card is settled once and an `ask` card is a `question` event whose settling is an `answer`; a review
  mark takes an optional event of its own; `agent_register` keeps what is not given and `clear` nulls named fields.
  Every writer takes the caller's clock (`now`). The typed readers are in `read::{messages,cards,review,agents}`.
  `Held` carries the versions only: the caller adds `changes` from the decision reader.
- **Jobs, tasks, decisions, pruning.** `write::jobs` (`job_create`, `job_set`), `write::tasks` (`claim`,
  `set_status`, `force_status`, `heartbeat`, `renew`, `release_stale`; the lease is 15 minutes, only `claimed` and
  `running` claims go stale, so `needs-input` and `in-review` keep theirs), `write::decisions` (`held_check`,
  `decide`: the version check, 6 decisions a minute per agent, `current` versus `proposed`, `replaces`, the author's
  own `seen`) and `write::prune` (30 days and 100,000 rows; questions, answers and decisions are kept; the
  `event-pruned` meta key) keep their rules. Each takes the time as an argument. The readers are
  `read::{jobs,tasks,decisions}`.
- **Parity.** `test/fixtures/coord-parity/CASE.input.json` (`setup`, `clock`, `calls`, optionally `tables`, the tables
  to compare besides `event` and `meta`) and `CASE.expect.json` (results and tables) are frozen: the writers
  that produced them are gone, and the files are edited by hand only when a rule changes on purpose.
  `norn/tests/parity.rs` replays each input against the Rust writers with the same clock, on a schema-7 database: a
  schema-6 file made from `test/fixtures/work-db-6.sql` and the case's `setup`, opened by the graph writer's opening
  rule, every call one write of it, the tables compared **through the compat views and the kept tables** (the new `tx`
  and `entity` columns and the migration's `meta` keys left out; `every_write_has_one_tx_row` looks at the first). A
  call with `"now": T` sees T at every clock read; a refused call is `{"signal": MESSAGE}`.
  `test/fixtures/work-db-6.sql` is the schema every Rust test starts from.

### Who writes what

work.db has one writer: the hub (Ratatoskr). Every write below is a transaction of its graph writer, and who made it
(the `tx` row's actor and class) comes from the connection, never from a param (`coord::tx_meta`):

| Writes | Through | Who calls | `tx` actor |
|---|---|---|---|
| a card settled, a message sent or marked, an event, a review mark and its event | the front's `cards/settle`, `messages/send`, `messages/mark`, `events/add`, `review/mark` (`holl/src/coord.rs` on `norn::write`) | the editor (a user connection) | `user` |
| jobs, tasks, leases, decisions, agents, cards, held counts, the daily prune | the hub's own runner and timers on `norn::write` (no wire method) | the hub itself | `hub` (class `system`) |
| what the coordination tools write | `verk` on the same `CoordDb` (`Front.tools`) | agents, through the MCP hosting | `agent:SID` (or the outside agent's `ext:…`) |

A service connection's write is the hub's (`hub`, class `system`); an agent socket's is its session's. No other
process writes these tables: an editor, the CLI and any client reach them only through the hub's methods.

The front's methods take the operations' keywords as params (`messages/send` `{recipient, text, job?, seen?, answers?,
question?}`; a `sender` is refused from every caller, `invalid-params` with path `sender`: a message's sender is its
connection's) and answer the results typed: `messages/send` is `{ok, id, state}` or `{held, version, changes}`
(the decisions after `seen`, newest first, as `decisions_since` reads them). Each is one transaction; each committed one is counted in `status`'s `store.writes`, sends its new events to subscribers and wakes
delivery.

### Who opens work.db

The hub (Ratatoskr) makes work.db (or makes it again, when it has another schema) before it serves; from then on its writer
thread is the file's one writer. No client opens it read-write: the editor, the CLI and the tests read schema 7
through the hub's methods and the compat views, and write through the hub's calls only.

### The editor writes through the hub

A client writes nothing to `work.db`; its writes are hub calls (asynchronous: a path the user did not wait on never
waits). The review view makes these:

| Where | Call |
|---|---|
| a message to an agent (steer, resume) | `agents/send` |
| accepting a file in the review view (`a`) | one `review/mark` with its `accept` event |
| rejecting a hunk in the review view (`D`) | `review/mark` `pending`, and an `agents/send` naming the hunk |

An error is said once as "drgnx hub: TEXT". The editor sends no `coord/notify` after a send: the front notifies
itself after a write. Reads stay on the read-only path.

## The tracker (`crates/hub/norn/src/tracker`)

Tasks agents share, besides a job's tasks. `tracker::op(tx, caller, TaskOp)` runs one op in the caller's tx (the
`work` ops `task_create` to `task_label` and `tasks/write` call it through `tracker::op_or_roll_back`) and adds one `event` of kind `task`
(`summary` "OP ID: TITLE", the title after the op; `data {op, id, ver[, parts]}`). The answer is `Done {id, title, ver,
lease, parts}`, `Conflict {id, ver, changed_since, next}`, `LeaseLost {by, how, tx, note, next}` or `Proposed
{card}`; a refusal is `WriteError::Refused` with what to do instead, and rolls the request back. A conflict or a lost
lease writes nothing: `op_or_roll_back` keeps its answer aside and rolls the request back, so not even a tx row
commits, and the caller answers with the kept answer.

- **A tracker task** is an entity of kind `task`, origin `recorded`, id `task:<pp>-<10 base36>` (`pp`: the first two
  letters of its project's first alias; a record made before 0.1.0's ten digits keeps its five, and no code reads
  the length), in its creator's project (a caller without a project makes none, the user
  included: `tasks/write` passes the project), with `data {labels?, acceptance?, type?, tracker_tools?, lease_end?}`.
  `data.type` (can be shared) is a free word of 1 to 32 characters, with the secret check: the project's spelling of it
  wins, an empty one takes it away, and no gate reads it (the kind of work is `data.kind`). The
  ops: `create` (optionally under a `parent`), `update` (title, body, priority, acceptance, status), `claim`,
  `heartbeat`, `release`, `handoff`, `reassign`, `split`, `complete`, `link`, `unlink`, `label`, `move` and, user
  only, `set` and `tools` (`data.tracker_tools`, on job tasks too). `create` and `update` also take `type`.
- **One parent.** A task has no parent or one. A `parent_of` link to a task that has another parent is refused with
  that parent's id, and one that would close a circle with the path. No walk has a limit of depth; a circle or a second
  parent that a store holds already ends each walk, and the oldest link counts, for grants too.
- **`move {moves: [{id, parent?, from?}]}`** (agents: `work op=task_move {ids, parent}`) puts 1 to 500 tasks, each
  with all below it, under another parent or at the top, all or nothing. Refused: a circle, a closed parent, another
  project, a plan as the new parent or a direct part of a plan (`work op=plan_write` changes a plan), and `from` that is not
  the parent now (the refusal names who moved it). The answer names the parent each task had and, after a move of the
  user's, the grants that reach more tasks now.
- **`set {items: [{id, ver, type?, priority?, add?, remove?, title?, body?, acceptance?, status?}]}`** writes fields of
  1 to 500 tasks, all or nothing. A field is a conflict only when this field changed since `ver` (a heartbeat changes
  none); `status` also when who has the task changed. The answer `set_conflict` names each field, its value and who.
- **Open parts.** An agent (inside or outside) does not close, complete, drop or replace a task with an open part, by
  no door; the refusal names the parts.
- **An agent sees where its task is:** `work op=task_get` gives `above` (the parents, the top first, at most 20 and the
  number of the others, those it may not read counted too), `below` (done and all of the parts with no part of their
  own) and each `type`; titles and types stand in the frame for untrusted text with their own authors. The brief of a
  session names the parents of each of its tasks.
- **What an agent may change:** a tracker task of its own project. A task out of its scope, missing or retired is
  "no such task" (never "forbidden"); one a read grant shows is refused as another project's. A parsed entity (a
  plan's or a board's task, origin `parsed`) is the file's: "this comes from FILE; add a note or a task that relates
  to it", for the user too, since the next scan would overwrite it. A job's task (`data.job`) answers "use
  work op=job_claim, work op=job_update or work op=job_complete".
- **Versions:** `update`, `reassign` and `split` take the `ver` the caller read; a stale one answers `Conflict` with
  each field changed since (its value, who, their class, the tx). `label` (add and remove, never a whole list),
  `link`, `unlink` and the lease ops need none, so concurrent label adds lose nothing.
- **Links** follow `norn::kinds`. `blocks` and `parent_of` change what is ready, so both ends must be in the
  caller's project (writes into another project are not grantable), neither parsed nor a job's; `relates` and
  `duplicates` may point into a project a grant shows. A `blocks` link that would close a cycle is refused with the
  path (`A → B → C → A`).
- **Ready is computed**, never stored (`tracker::ready`): an open task, or a claimed one whose lease ran out, with no
  live lease, no open `blocks` into it and no open `parent_of` part. `split` makes the parts (`split_from` the
  original; project, labels and priority inherited) and either adds `parent_of` (`children`, the default: the
  original waits for its parts) or drops the original with `duplicates` links (`replace`).
- **The user's tasks** (made in a user-class tx): an agent adds notes, links, labels and the priority freely; the
  title, body and acceptance change only under an `edit-user-tasks` grant (`norn::grants`), never `dropped`.
  Without the grant an agent sets only `in-review`, and `complete` gives `in-review`; with it `done` is done, unless
  **only I close my tasks** (`meta` `setting:only-user-closes`, `1`) is on: then `done` is a `close` card (`card` kind
  `close`, `entity` the task, `data {task, ver, by, note}`, merged while one is open) and a notice to the user, and
  the task is unchanged, so it unblocks nothing. An agent's own task goes `in-review` on `complete`.
  A grant reaches the tasks under its parent, so only the user puts a task there: a `parent_of` link or unlink of
any other caller is refused when it makes a live `task-write` grant reach a task that it did not reach before
(`norn::grants::branch_reach`), also a task deeper in the linked branch.

A `task-write` grant (`norn::grants::may_write_task`) lifts these rules per operation: `update.title|body|acceptance`,
  `status.dropped`, `status.done` (and so `complete` gives `done`, also on an agent's own task); it is also the only
  way to write a task of another project (`note`, `claim`, `split`, `link`, `update.*` on its project, plan or task).
  `status.done` grants do nothing while only-I-close is on. `plans/write` consults the same grant for `done` before
  it asks the matrix's `task.done` (`runner/effects.rs`). `parked` is never grantable.
- **Secrets:** a title, body, acceptance, label or note that looks like a credential (`runstav::secrets`) is
  refused with the rule's name.

### The lifecycles (`crates/hub/norn/src/lifecycle`)

Every entity with a lifecycle (task, merge, lane, flake, grant, card) has one state type, one store and one writer:
`<kind>::transition(tx, id, event, caller)`, checked against the kind's exit table and the caller's class, in the
caller's tx. The store is the row: its `status` (a card's `state` column) is the state's word and `data.state` its
typed fields; nothing else holds the state, and a row no state reads is reported by name and refused for writes
(`Refused::Corrupt`), never read as a fallback. Every open state has a stored bound or waits only on the user: the
hub fires the bounds at its start and every minute (`lifecycle::on_start`: task leases and waits, a gating or ready
merge's 24 h, a fixed flake's 14 days of no proving run, a grant's expiry; an expired grant is stored, then
retired; the server calls it once before it serves and then on its 60 s tick). A refusal is typed (`Refused`), so a door can say it.

- **Tasks:** `open`, `claimed`, `running`, `in-review`, `needs-input {card}`, `waiting {on, until}`, `done`,
  `accepted`, `dropped {why}`, `parked` (the user's), `superseded {by}`. Every change of state clears the lease. A
  closed task opens again only by the user's reopen. `**Status:** blocked — REASON` maps to a wait: on a task or a
  merge it is `waiting`, on the user `needs-input`; one that names neither is refused. Readiness is one function
  over the `blocks` links. A piece of a record file that was imported but not adopted is read-only
  (`Refused::ImportedNotAdopted`, naming `records adopt`).
- **Births.** A task comes out of none by one door, `task::born` (the exit `none → create → open`), and nothing else
  makes a task row: the tracker's create and split, `plans/write`'s new tasks, a report's follow-up
  (`BirthFrom::Tracker`) and the importer's pieces (`BirthFrom::File`, [records.md](records.md), "Births"). A task
  is born `open`; one under a closed parent is refused (`Refused::ParentClosed`); its `parent_of` is the link
  writer's (`tracker::ops::link_birth`, `ends` with `Why::Birth`, which admits a parsed end only for a part born in
  the same tx). `task::create` adds the `create` event row for the doors whose op writes none. A plan is made, retitled
  and given its tasks' word by `norn::plan::write` only (`Create`, `Title`, `Status`), and `norn::plan::by_file` says which plan a file is.
  `skuld`'s `task_births` check holds the rule in norn, stjorn and ratatoskr; the export's restore (`urdr`) is a copy
  of rows, not a birth, and outside it.
- **Cards:** `open`, `settled {choice, follow_up}` and `withdrawn {why}`. A settle whose follow-up runs after its tx
  (a settings card's allowed change; a job card's action) settles `pending`, and the result is its own event: done,
  or failed with why, which waits on the user again (settle it again, or withdraw it). An ask, an acceptance level,
  a proposed close and an access card are settled by the user only (the user's connection; never the hub's own tx or
  an agent). `card_set` changes a card's title and data and
  never its state.
- Merges, lanes and flakes: [records.md](records.md), "Overlap, lanes and flakes" and "Wait points and the merge
  queue". Grants: [store.md](store.md), "Scope and grants".

Each kind has a property test over random events with restarts (`lifecycle/tests.rs`): every non-terminal state has
a reason, everything ends or waits only on the user with a bound, stop works from every state, and a restart changes
nothing twice.

### Leases

`claim` takes a ready task (or one whose lease ran out): status `claimed`, assignee and holder the caller, 15
minutes, **epoch + 1**, a `works_on` link from the caller's `session:SID`. The answer's `lease` is the epoch, and
`heartbeat`, `release`, `handoff` and `complete` must give it back: the fence passes only when the caller holds the
lease, the epoch matches and it has not run out. Otherwise the op answers `LeaseLost` and writes nothing: `how`
`reassign` (with the reassigner and the note), `reclaimed` (someone claimed after it ran out; a holder that claimed
again after reconnecting has a new epoch too, and the old one is dead) or `expired`. The epoch that ended is kept in
`data.lease_end`. `reassign` needs a note and the task's `ver` and is anyone's in the project: no holder, epoch + 1,
status `open`, assignee `to`. `release` and `handoff` (a note required, to an agent, the user or nobody) set
`open` and keep the epoch. While another holds a live lease, nobody else changes the status. Closing a task clears
its lease. Notes are entities of kind `note` with an `about` link to the task.

### Notices

The agents a change affects get a `message` in the change's tx (`norn::write::notices`): sender `tracker`,
recipient the actor (`agent:SID`, `ext:…`), `entity` the task's `n`, `text` JSON `{kind: "task-changed", task,
title, fields, by, tx, notes, says, changes}`. Told: the task's assignee and holder before and after the change, the
maker on `complete`, the assignee of a task a closed blocker (or a removed `blocks`) made ready (`says` "now
ready"), the old holder of a lost lease ("lease lost"), and the user only of a close proposal. Never the caller.
While a notice is queued, the next one about the same task merges into it (fields, notes and says joined,
`changes` counted). Notes appear by id only, so excising a note leaves no copy. `tracker::notices::notices_unread`
counts them for an actor; the tool calls the hub's `notify()` after `COMMIT`.

## The tools (`crates/hub/norn/src/tools`)

The coordination tools are an MCP server (stdio through the bridge, protocol 2025-06-18: initialize, ping,
tools/list, tools/call) that runs inside the hub on `mimir`; there is no server process per agent.
A tool's errors are `isError` results.

### How an agent reaches the tools

Every agent session the hub starts gets the coordination tools in ACP's `mcpServers` as Ratatoskr's bridge:
`<data>/bin/drgnx mcp-bridge --socket PATH`, with an empty environment. An agent under bwrap does not see the data
folder, so its command is `/run/gleipnir/helper`: the hub's own program, which bwrap always binds read-only
(`agents::session::bridge_program`). PATH is the `mcp.sock` of a session the
hub minted for it (`mcp/session`, called by the hub's own session start just before `session/new` or `session/load`):
the socket is the identity, and it names the session's **id** (`s-…` — a name like "claude · drgnx" repeats across hubs
and editors), its job and task. A session's end closes the socket (`mcp/session-close`). When the
session cannot be made the agent starts without the coordination tools and says why in its transcript. An agent
outside drgnx runs `drgnx mcp-bridge --outside --kind KIND` (`drgnx coord mcp --kind KIND` execs it) and gets an
identity of its own (below). Messages are addressed to a session's id (or its name).

| Tool | Does |
|---|---|
| `work op=agents` | the job's agents and their tasks: the hub's sessions of the job (`agents/list`, when a hub runs), else the job's tasks that have an agent |
| `work op=send {to, text, seen_version}` | queue a message (never interrupts); `to` must be `user`, an agent of the job's tasks or a session the hub runs (any job's; id or name — a name is stored as the session's id), else the tool errors and nothing is written |
| `work op=inbox` | unread messages (they become read) |
| `ack {id}` | acted on (only a message addressed to the caller); the hub is told only when the state moved |
| `work op=decisions {since}` | the log since a version, and the current version (recorded as the agent's `seen`, written only when it moved) |
| `work op=decide {kind, subject, task?, paths?, reason, replaces?, seen_version}` | current inside its own task, else proposed |
| `work op=job_claim`, `work op=job_update`, `work op=job_complete` `{task, …, seen_version}` | the lease and the status; `work op=job_update` takes `running`, `needs-input`, `in-review` (and `failed` outside a job), nothing else |
| `work op=task_status {job?}` | the job's tasks |
| `work op=status` | the work tracker's plans, paged: `{plans: [{id, title, path, status, counts, steps, estimate_days?, actual_days?, forecast_days?, critical_path?}], next_cursor?}` (the last four from the tasks' estimates and actuals: [records.md](records.md), "Estimates and actuals"; `path` the plan's view file, `status` its own;
`counts` its tasks by status, `{done, in_review, blocked, waiting, running, open, all}`: `done` every closed task
(done, accepted, dropped, superseded), `waiting` also needs-input and parked; `steps` as `[done, all]`; `status`, `limit` 1-50 (20), `cursor`, `path_prefix`; default the plans not done) |
| `escalate {subject, text, seen_version}` | a message to `user`, queued (the Work space's What needs you shows it) |

A held write answers `HELD: the decision log moved on — read these changes, then retry with seen_version N.` and
the changes as JSON. After a write the hub wakes delivery at once.

### Reports, and agents outside drgnx

Every agent — drgnx's own and agents outside it (Claude Code in a terminal or Zed, Codex, gry workers, subagents) —
reports what it does with four more tools. Their events feed the Work space:

| Tool | Does |
|---|---|
| `hello {name?, cwd?, branch?, plan?, task?}` | registers the agent (an `agent` row): kind, name, cwd, worktree (`git rev-parse --show-toplevel` of the cwd), branch (given, else the cwd's), plan, task, pid. `base` is `git rev-parse HEAD` of the cwd at its first hello, kept by later ones (taken again only when the agent shows up in another worktree). A first hello writes a `start` event. Answers `{agent, version, cwd, worktree, base}` (the identity and the decision log's version), and a `note` when the identity is a fallback |
| `work op=report_edit {paths, summary?, claim?, tool?}` | an `edit` event, data `{root, paths: [RELATIVE…], more?: N, claim?: true, tool?}`; `tool` is what made the edit (`edit`, `write`, `shell`, `script`, `formatter`, `generator`). The hub then links the reporter's lane (the one its agent holds, whose worktree holds the root), and the task the lane works on, to each file: `touched` → `file:<path relative to the lane's worktree>` (made in the lane's project when new; a file touched again gets a new link, so `work op=graph_who_touched` lists the newest edit first, a lane's agent from its `data.agent`). The org's edit hook reports the same through `records/edited` ([records.md](records.md), "Edit provenance"). With `claim: true` the paths are views a command changed: the view watcher does not apply that change within 120 s ([records.md](records.md), "Who edits a view"). `paths` is best an array of strings. A string takes one path per line; only a string with no newline is split on commas (so a name with a comma needs the array or lines). At most 1,000 paths; more are refused before any is looked at. Each must lie inside the agent's worktree (else its cwd), or the whole report is refused and nothing is written |
| `work op=report_test {command, passed?, failed?, summary?}` | a `test` event, data `{command, passed?, failed?}`. The counts must be whole numbers, 0 or more. With no summary, the summary is `N passed, M failed: COMMAND` |
| `work op=ask {question, options?, task?}` | a message to `user` starting `[escalation]`, sent as a question, so its event is a `question` and it is open until answered. Options are an array of strings (best; `items` declared) or one per line, at most 20; an option holding a `\|` (the separator drgnx writes them with) is refused. Any line of the question starting `Options:` is dropped: that line is drgnx's to write. For one of drgnx's agents, a task it holds (`task`, else its session's) goes to `needs-input`. The answer comes back as a message (`work op=inbox`) |

**Edit tools.** The MCP server serves no edit tool (the three stream tools are gone): an agent's
edit goes through its own editor tools or the stream methods (`streams/text`, `streams/edit`). The writer is the agent's session id (kind `outside` for an `ext:` id, else `agent`; machine `hub`) and the events carry
the stream's task. A path must be one the task declared (exact name, `*` inside one name, or a trailing `/` for a
folder); an absolute name or one with `..` names nothing. A refusal is a `refused` error saying what is declared. A write
made on the disk outside these tools is restored, with a notice and a hook note ([streams.md](streams.md), "Worktrees
and the disk").

**Identity.**
The identity comes from the connection ([The tools in Ratatoskr](#the-tools-in-ratatoskr-runtimecratesnornsrctools)),
never from an argument or an environment variable:
- **drgnx's own agents** (sandboxed or not) are the session whose `mcp.sock` they connected to: its id (`s-XXXXXXXX`),
  job and task. Nothing inside the sandbox names the agent, so no agent can claim to be another. The id is never `user`
  (in any case, spaces around it ignored): the hub gives `user`'s messages to agents as the user's, so that identity
  refuses every tool (`"user" is the user`). And it is a plain ASCII id — letters, digits and `. _ : -`, not starting
  with one of those four, at most 64 characters — else every tool is refused (`not a plain id`): a newline or `]`
  would break out of the hub's header, and a lookalike of `user` (a no-break or zero-width space, a Cyrillic `ѕ`) would
  read as the user.
- **A job agent's row is the hub's.** The runner registers it (kind `job`: cwd and worktree the task folder, branch,
  base). For an agent with such a row, `hello` changes nothing of it, runs no git and answers the hub's cwd, worktree
  and base; `work op=report_edit` resolves paths against that row; the Work space keeps showing the task folder's edits.
- **Agents outside drgnx** connect through `drgnx mcp-bridge --outside --kind KIND` (KIND a short lower-case name:
  `claude`, `codex`, `zed`…) and speak as `ext:KIND:PID-HASH`. PID is the agent's process: the bridge's parent. HASH is
  6 hex digits of a SHA-1 of that process's start time, to the second, so a pid used again by another process later is
  another agent. Both are read when the bridge attaches (`mcp/attach`).
- **Fallbacks**, each said in `hello`'s `note`:
  - no start time: `ext:KIND:PID`;
  - no parent (none, or `1`): the bridge is refused.
- The identity lives only as long as the connection.
- **No tool takes an identity:** every tool refuses an `agent`, `from`, `sender`, `as`, `identity`, `session` or `sid`
  argument (a session's socket speaks only for its own session: `docs/develop/pair-routing.md`, "The door is per
  session").
  `hello`'s `name` is a label the user sees, never who the agent is.

**What an outside agent may write:** unbound, only its own events and messages, within the report limit. Bound by
the user (below), also plans, specs and decision records in its project, as the matrix allows.
- A bound agent may call `work op=job_claim`, `work op=job_update` and `work op=job_complete` (`job::outside_task_gate`): each asks the
  matrix's `graph.change` on a task it did not make (`work op=job_complete` asks `task.done`), so an Allow reads as an Ask (a
  card). `work op=job_claim` first asks `write::process::claim_overlap`, the check a dispatch asks: a task of the same wave
  that is claimed or dispatched, and owns a path the task owns, refuses the claim. `report_submit` answers
  `report_submit ends a drgnx job's task: …`. Jobs are started by the user and run by drgnx's own agents.
- Unbound, `work op=job_claim`, `work op=job_update`, `work op=job_complete`, `work op=plan`, `work op=plan_write`, `work op=records`, `work op=records_write` and
  `work op=decide` answer `T needs the user's
  binding for KIND agents in this folder (drgnx outside bind --kind KIND --root DIR --role worker); until then
  report with work op=report_edit and work op=note` (`norn::identity::outside_refusal`; DIR is the bridge's folder).
- `escalate` answers `ask the user with work op=ask`.
- `work op=send` counts against the same limit as the reports.
- A `task` that names a job's task (`JOB#N`) is refused in `hello` and `work op=ask`.
- Its events and messages carry no job and no task, even when `DRGNX_JOB` or `DRGNX_TASK` leaked into its
  environment. `work op=agents` and recipient lookup ignore a leaked job too.

**Binding an outside agent** (`norn::bindings`, `stjorn/src/outside.rs`). An outside agent's rights come
only from the user's binding: `drgnx outside bind --kind KIND --root DIR --role manager|worker|chat` (the
methods `outside/bind`, `outside/unbind`, `outside/bindings`, user class only; their handlers refuse any other
caller too, because the tools' `Hub::exec` checks no registry class). DIR is resolved to its project's top-level (a
linked worktree's main repository, `norn::project::resolve`); `/`, the home folder and a folder in no repository are
refused. A binding is a graph entity of kind `binding`, id `binding:KIND-<12 hex of sha1 of the root>`, data `{kind,
root, role}`; the guard keeps the kind the user's, and `bindings::binding_for` counts it only when every tx that wrote
it (created, updated, each field) is of class `user`, so a write slipped past the guard is ignored. The kind `any`
(`--kind any`, id `binding:any-…`) binds every outside agent of the project, whatever kind its bridge says; a binding
of the bridge's own kind wins over it, and no bridge has the kind `any` (`Identity::outside` refuses it).
- **Attach.** `mcp/attach` resolves the bridge's folder to its project and reads the role (`outside::attach`). A
  bridge in a project goes into the hub's `Bound` table (by id, each bridge with its guard's ticket; its guard leaves
  when the connection ends). A bound bridge is served the plan and record tools as well
  (`Sessions::outside_list_at`); the role read here only picks that list, and the bridge's `--tier core|process|full`
  (`mcp/attach`'s `tier`, `process` when left out; `verk::tools_for_tier`) picks its size.
- **One list for sessions and outside agents.** A caller of a tool is one string, the actor: a session's `sid` or an
  outside agent's `ext:` id (`tools::plan::actor`). The hub side resolves it with `outside::who_for` (a session's columns,
  or an outside agent's binding read now with the caps) and `manager::gate_in`; `debug::agent::tool` and the
  record-conflict door (`records::tool_call`) take both. `verk::session_tools(sets, role)` is the one list a hub
  session is served (`Sessions::caller_for` makes the caller it is served from). A hub session's role has one record,
  its `asession` row (`chat`, `worker` or `manager`; a chat in a project and a plain chat alike are `chat`): the start
  writes the row before the launch opens the socket, each bind reads the role from it (`Sessions::recorded_who`), and
  each tool call's role check (`verk::Hub::session_role`) reads it again, so a call before the launch is done, or while
  a restored session resumes, is judged by the record; `agents/role` changes the row, and the socket keeps no copy.
  In the agents' table the one view of the row is the session's cell (`SessionCell::record`, written from the row a
  launch reads); `Session::role` and `Agents::who` read it, and `record_role`, the one writer of a role change, writes
  the row and then that view in the same call, so a role change is seen at once, with no rotation to carry it. The
  unit test
  `a_session_list_is_the_outside_full_list_plus_the_hub_only_tools` keeps it equal to `tools_for_tier(Full)` plus
  `HUB_ONLY_TOOLS` and the role's own tools, so a new tool is placed on purpose. The full tier adds the debugger's seven
  tools and the conflict tools (`OUTSIDE_FULL_TOOLS`). The debugger's seven (`OUTSIDE_DEBUG_TOOLS`) follow the hub
  sessions' rule: a `full` bridge gets them only when `Sessions::debug_wanted` holds for its home folder
  (`verk::outside_tools_at(tier, debug)`). What a caller is served has one owner, `verk::surface`:
  `Surface::of(&Caller)` is a pure function of the caller's state (kind, tier, role, tracker, debug, loaded rare tools)
  and the table, computed at each request and never stored. `Surface::resolve` answers a call with its body or a
  `Refusal` (one type, one text, one wire shape: a tool result with `isError`), `facade::render` makes the tool list
  from it, and the read-only wire method `tools/surface` and the conformance matcher `$surface:NAME` read the same
  function. The bridge is served through `mimir::serve_dynamic` and holds a seat in `Sessions`' table of live bridges
  (`Sessions::outside_watch`), whose state is a `watch` channel of its `Caller`; `Sessions::debug_seen` gives a seat
  whose folder begins to debug the debugger, and its client is told `tools/list_changed`. A tool is never taken back
  mid-connection.
  A success of a served tool carries a mark in `result._meta["drgnx/result"]`: `disposable` (`code`, `change`, `tools`:
  the same call gives the answer again) or `keep` (`work`, `memory`, `hub`, `tx`: the answer is the state of the work). The
  mark is a constant of the tool (`verk::table::result_mark`, `ToolRow::result`, put on by `facade::marked`), no state.
  The gateway (`bifrost`) and a client read it to choose which old results to clear.
- **The folder is checked** (`outside::folder_check`): the bridge process (the connection's peer pid) must work in
  the folder its hello named, both as truenames (symlinks resolved). The hub reads that process's working directory
  (`peer::cwd_of`: `/proc/PID/cwd` on Linux and Android, `proc_pidinfo(PROC_PIDVNODEPATHINFO)` on macOS). A mismatch
  at attach gives no role; at a later call it refuses with both folders named (`this outside agent's bridge works in
  A, not in B, the folder its hello named: …`). Where the system has no such read (`Unsupported`) the claimed folder
  is kept. So `mcp-bridge --cwd DIR` binds only when DIR is the bridge's own folder. The kind stays the bridge's claim.
- **Every call reads the binding again** (`outside::actor_for`): an `ext:` id no attached bridge holds, whose bridge
  left its folder, or whose binding is gone, is refused (`this outside agent is not bound here`, or the folder
  refusal), never taken for a worker. An unbind reaches a live bridge at its next call.
- **Who it is to the matrix** (`outside::who_for`): its role's column and the agent column `ext:KIND`, its project,
  no plan, and whether it acts on its own record ([The matrix in the hub](#the-matrix-in-the-hub-drgnx-ratatoskrsrcmatrix_gaters)).
- **What it reaches:** through the tools' `exec` only `plans/get`, `plans/write`, `records/read` and
  `records/write` (`outside::outside_methods()`, composed from per-area slices: today `OUTSIDE_RECORD_METHODS`, and
  the tool names likewise from `verk::outside_tool_names()`; an area adds a slice and one line to each
  composing function; any other method answers `M is not open to an outside agent`). Its
  scope is its project (`outside::scope_of`): records of that project, records of no project whose file lies under its
  root, and records of no project it wrote itself. The scope is checked before the matrix, so a record outside it
  makes no card.
- **Its writes** are txs with actor its `ext:KIND:PID-HASH`, class `ext`, session the same id (`coord::tx_meta`), so
  `graph revert --tx` undoes them. Ownership is per binding, not per process: a record is "own" when the actor of its
  `created_tx` is an `ext:KIND:PID-HASH` whose binding for the caller's root, read now, is the caller's binding
  (`outside::own_record`, `outside::ownership_of`), so another process or kind under the same binding changes it with no
  card; the user's, a drgnx agent's and another binding's records ask. The per-process id stays in messages, reports
  and history.
- **`work op=decide`** of a bound agent takes no `task`, must name its sources and an origin of `from-brief` or
  `needs-user`, replaces only a decision it recorded itself, and asks the matrix's `graph.change` on its own record
  (`Hub::gate`); its decision is always proposed. `needs-user` (a decision the user made) is the manager's alone (a
  bound `manager`; anyone else is refused, nothing written) and quotes the user's words among its sources
  (`{"said": "…"}`, at most 2,000 bytes). Decisions are rendered as views under the org folder's
  `docs/decisions/<repo>/NNNN-<slug>.md` ([records.md](records.md), "Decisions as views").
- **`work op=setting_change`** of an outside agent is always a card the user answers (work tracking §5.11): the change is
  checked as an agent's (the deny-list and the security settings first, refused with no card; then the scope), but no
  grant covers it except the "Allow once" grant its own card makes (`options::may_write_keyed`: a grant without a card
  never counts for class `ext`). The card's data says `class: ext`, the setting, its value, the value it has now
  (`old`, null when the store never set it), the scope and the agent's reason, and offers `once` or `refuse`; `session`
  is refused at the settle, so no grant outlives the card. `once` proposes the change to the editor as the agent's
  (actor and session its `ext:…` id, class `ext`), as any agent's allowed change is; `refuse` changes nothing. The
  agent hears either in its inbox.
- A creator whose id is its pid alone (`ext:KIND:PID`, no start time) made no own record, so a later process given
  that pid inherits nothing; `outside/bind` refuses a binding entity another writer made (it would never count).
- Two bridges of one process share an id: the latest attach still connected is the one the table answers (its folder
  and its process are the ones checked).

**Text.**
- Questions and message texts (`work op=ask`, `work op=send`, `escalate`'s subject and text) are trimmed and cut to
  2,000 characters; the answer of `work op=ask` and `work op=send` then has `cut`: how many characters were left out.
- Control characters (C0 controls, DEL, the C1 controls U+0080–U+009F and the BiDi controls U+061C, U+200E–U+200F,
  U+202A–U+202E, U+2066–U+2069) become spaces, except newline and tab.
- Event summaries, names, branches and plans lose newlines and tabs too: one line, at most 200 characters (a name
  at 80).

**Paths.** The root comes from the connection, never from an argument: the git worktree of the folder the session
started in (an outside bridge's `--cwd`), else that folder. A git toplevel that is
the home folder itself (a repository of dotfiles) counts as no worktree: the folder is taken, so projects under `~`
work. `hello`'s `cwd` must lie inside it; a later hello without a `cwd` keeps the registered one.

`work op=report_edit` is refused outright when the root is a file system root, the home folder (`$HOME`) or a folder above
it. That is a server started in the wrong place, and the answer says to start it in the project folder. `hello`
still registers.

A reported path is refused when it:
- is blank or has a control character (above);
- has a `..` component;
- is a remote (TRAMP) name such as `/ssh:host:…` or `/sudo::…`, or any absolute name whose first component holds
  a `:` (refused before any file handler runs, so nothing connects);
- has a real path (symlinks resolved) outside the root.

The two sides are compared as truenames, ignoring case on macOS and Windows. An event keeps the first paths whose
data, as the JSON the store keeps, fits its 4,096 characters (and at most 100 paths); the rest are counted as `more`, so an edit event is never `:truncated`.

**Limits.**
- `guard::REPORT_RATE` (20): the reports (`hello`, `work op=report_edit`, `work op=report_test`, `work op=ask`, and an outside
  agent's `work op=send`) one agent may make in a minute.
  - They are counted in the hub's memory.
  - Over the limit a report is **held**: nothing is written, not even the `seen` stamp.
  - The answer starts `HELD: more than 20 reports a minute`.
- The first held report tells the user with a `rate` card (`Dismiss`; data `{agent, rate}`), at most once an hour
  per agent.
  - The store remembers this (`rate-told:AGENT` in `meta`), for a hub started again.
  - Best effort: a busy store tells nobody, and the answer still says HELD.
- Edit and test events are telemetry (best effort): a busy store answers
  `{"ok": false, "busy": …}` and the agent goes on.

**Never prompts, never blocks.** git runs as a process of its own. It gets `GIT_TERMINAL_PROMPT=0`, its stdin is
closed at once, and it has no terminal. It is killed after 3 seconds, and its answer is then nothing. No tool asks
anything.

**The command** an outside agent's MCP config holds is `<checkout>/bin/drgnx coord mcp --kind KIND` (stdio), which
execs `drgnx mcp-bridge --outside --kind KIND`.

### The tools in Ratatoskr (`crates/hub/norn/src/tools`)

Ratatoskr serves the same tools in its own process, on `mimir`, one `Coord` per hub (the store, the hub, the report
limit, the clock). The rules, the
answers (JSON in a fixed key order; an empty list is `null`) and the error texts of each tool are frozen in
`test/fixtures/coord-parity/tools-*.json`, which `tests/tools.rs` replays. `report.rs` has `hello`, `work op=report_edit`, `work op=report_test`, `work op=ask` and
`work op=agents`; `job.rs` and `read.rs` have the rest. The hub's `Front` holds the one `Coord` (`Front.tools`, on the
front's writer) and the list (`Front.tool_list`, `verk::tools()`); its `Hub` (`coord::ToolHub`) answers
`sessions()` from the front's own session table, at once, and `notify()` with the front's `events`, the record views
and delivery.

**Who an agent is.** A call's context is `(Arc<Coord>, Identity)`, and the identity comes from the connection, never
from an argument or an environment variable (`DRGNX_AGENT` is never read):
- `Identity::Session {agent, job, task, home}`: a session's own `mcp.sock` (hub.md, "Sessions and their sockets"). Its
  job and task are what `DRGNX_JOB` and `DRGNX_TASK` were; `home` is the folder the session started in.
- `Identity::Outside {id, kind, home, role}`: an outside bridge; `role` is the user's binding as `mcp/attach` read it
  (`None`: unbound; `with_role`, `outside_role`), and the hub reads the binding again at every call that needs it.
  `Identity::outside(KIND, PID, START, HOME)` makes
  `ext:KIND:PID-HASH` from the bridge's peer process: PID the agent's process, HASH 6 hex
  of sha1 over its start time to the second (`ext:KIND:PID` without one; `hello` then says so in `note`). An outside
  agent has no job and no task. With no `home` (a bridge that named no folder), `hello` and `work op=report_edit` answer "No
  folder is known for you".
- `Identity::None`: reads only; a write answers "This server has no agent identity …".

**The guard.** Every tool is a `CoordTool` wrapped by `guard::guarded`, so none can skip it:
- the identity is checked on every call: `user` in any case, or an id that is not plain, refuses every tool;
- an argument named `agent`, `from`, `sender`, `as`, `identity`, `session` or `sid` is refused twice: by the tool's check (`agent:
  tools never take an identity`, a tool error with its path, before the typed check that would also refuse it as an
  unknown key) and again in the call, with the text (`No tool takes `agent': you are …`).

**The report limit** (`guard::REPORT_RATE`, 20 a minute per identity) counts in the hub's memory across all of an
agent's connections; a held report writes nothing. The `rate` card and the store's `rate-told:ID` stamp are written in
one transaction, at most once an hour per identity, also across a hub restart. A failed write tells nobody.

**git** (`hello`'s worktree, base and branch; `work op=report_edit`'s root): the root-owned git of `draugr::git` with its
overrides (no fsmonitor, no hook, no pager, no `ext::`, `--no-optional-locks`), in a minimal environment
(`PATH`, `HOME`, the locale, `TMPDIR`), stdin closed, killed after 3 s (manager's call 10). The worktree is looked up
on each call.

**Writes by `job.rs`** (`work op=send`, `work op=decide`, `work op=job_claim`, `work op=job_update`, `work op=job_complete`,
`escalate`) are one transaction each: the writer, then the agent's `held:ID` count (a held write adds one, any other
write clears it), then `coord/notify`. A write made from an old `seen_version` is held, nothing written, and the answer
is `HELD: …` with the decisions since (`changes`, newest first). A recipient is `user`, an agent of the caller's job,
or a hub session named by id or name (asked last); an outside agent's `work op=send` counts as a report.
`read.rs` has `work op=inbox` (its rows are as they were read, then marked `read`), `ack`, `work op=decisions` (the caller's
`seen:ID` is written only when it changed), `work op=task_status` and `work op=status`: the work tracker's plans from the `node`
and `edge` tables, read-only, sorted by path, with the counts of `drgnx-work-counts`; a page holds 20 plans by default
(`limit` up to 50, `cursor` `o:N`), the plans not done unless `status` says otherwise (a status word or `all`), and a plan
without a path or title has `null` there. The size of `tools/list` is
measured by `tools_schema::the_tool_list_fits_the_budget` against the 24,000-byte (about 6k-token) budget for the 16
tools and 36,000 bytes (about 9k tokens) for the 21 with the tracker set.

**The tracker and graph tools** (`tools/tracker.rs`, `tools/graph.rs`; storage §6.1, §6.4) are `RichTool`s behind the
same guard: `verk::tools_for(ToolSets { tracker })` lists 22 tools, or the 16 above with `tracker: false`.
- **The caller** comes from the identity (`Caller::from_identity`) with the project of its folder, resolved once and
  kept in `Coord::projects()`. Writes register a new project; reads use only one the store knows. It is never an
  argument.
- **Answers** are text plus `structuredContent` (`Authored` text: `{text, by, class, tx, project, trust}`), a
  `resource_link` (`drgnx://entity/ID`) per entity named only when the call has `links: true`, and `_meta["dev.drgnx/notices"] = n`, with a last text line
  `notices: n (work op=inbox)` only when n > 0. Lists hold 50 rows and a `next_cursor` (`o:N`). The rows of a list or
  graph answer (`work op=task_find`, `task_ready` and `task_mine`; `work op=graph_neighbors`, `graph_path`, `graph_history` and `graph_who_touched`) are only in
  `structuredContent`, where every text field carries its `trust`; the text is the header ("3 tasks (rows in the
  structured result)", with `; more: cursor o:50` on a full page), so an outside agent's context holds each row once
  (Claude Code hands `structuredContent` to the model, checked 2026-11-23). These tools declare an `outputSchema`, which
  `mimir` needs to send `structuredContent` at all. `work op=task_get` and the write answers keep their one task in the
  text, and untrusted text there, the caller's own included, is fenced.
- The `work` task ops that write and `work op=note` take an optional `req`; a repeat returns the first answer. A caller without a project
  (a folder that is no git repository) writes nothing: `work op=task_create` and `work op=note` are refused ("you have no
  project"). `work op=access` makes (or
  finds) one open `access` card per session and target and answers `{requested: card}` for a known project and an
  unknown one alike. `work op=grants` (no arguments; `tools/graph.rs`) answers the caller's own active grants,
  `{grants: [{id, who, what, access, ops, names, expires}]}`: `norn::grants::list` for the caller, so a grant applies
  when its `who` is the caller's agent id, kind, session, project or profile (or any outside agent) and never another
  agent's. The user's `graph grants show WHO [--project P] [--profile NAME]` reads the same set for an actor.
- `extensions_suggest` (`tools/extensions.rs`) makes or joins the one open `extension` card of a catalog id
  (`Hub::extension_fact`); its title is built from the hub's facts, the agent's `why` only a quote in `data.why`
  (`[{session, text}]`, cleaned and cut to 280 characters); at most 3 a session. Each change goes to the editors as a
  `card` event (`Hub::card_event`); `Sessions::end` calls `session_ended`, which drops the session's quotes and
  withdraws a card left with none.
- `procedure_get` (`tools/procedure.rs`, every agent's): the session's job's rule-pack procedure by `name`, or the
  names there are; the text is the pack's as the job's approval froze it (`orchestration.md`, "The rule pack").
- `hello` keeps its first text item and adds a second one and `structuredContent.brief`; `work op=decide` takes
  `about: [id]`.
- `work op=task_find` takes `kind` (`task`, the default, `plan`, `spec`, `decision` or `run`; a spec or decision of no project
  shows as a stub to an agent: `work op=records` reads it in full) and ranks by words (FTS) and says `vectors: "behind N"` while entities in the caller's scope (its
  project and the projects granted to it) lack a vector; the vector half
  waits for the embedder (Task 12b).
- **A task's text.** `work op=task_get` gives the task's body and its acceptance: a task was asked for by its id, so its
  text is the answer. `detail: false` leaves them out, `detail: true` adds the links. In a list the bodies come only with
  `detail: true`.
- **Notes read back.** `work op=task_get` with `include: ["notes"]` lists the notes about the task that the caller may
  read in full, each note by its own scope: an agent's note about a hub-imported task (no project, a stub to the
  agent) is there, another project's note is not. `work op=task_get` of a note's id (`note:…`) answers
  `{note: {id, kind, about, body}}`, the body whole and fenced like any other text; a note the caller may not read is
  "no such task".
- **A long text is never cut.** A body, an acceptance or a note has at most 32,000 characters (`norn::tracker::TEXT_MAX`).
  A longer one is refused with its size and the limit, and nothing is written. The reason of a change of state has at most
  8,000 (`REASON_MAX`); the note that it comes from has the whole text.

**Rules that hold on purpose:**
- an identity's error texts name the agent's id instead of `DRGNX_AGENT`;
- a missing or ill-typed argument is a tool error with its path (contract Task 10, amended), before the tool runs;
- `work op=ask`'s message and its task's `needs-input` commit in one transaction, and so do `hello`'s registration and its
  `start` event.

**The debugger's tools** (`tools/debug.rs`): `debug op=read`, `debug op=probe`, `debug op=fork`, `debug op=live`,
`debug op=hypothesis` and `debug op=fix` are in the list of a session whose project debugs (`ToolSets { debug }`): its folder
or one above has `.vscode/launch.json`, or the hub has a live debug session or a recorded run there. A project that
starts debugging gives them to its running sessions at once (`Debug::on_state` → `Sessions::debug_seen`, which
changes the session's `Caller`, and its connections make the tools again through `mimir::serve_dynamic`: the agent gets `notifications/tools/list_changed`); they stay until the
session ends, so an agent mid-investigation never loses one between two calls. They take no identity: the session's
is passed to the hub's `Hub::debug`, which gates each call by the matrix's `debug.*` rows ([debugging.md](debugging.md#debugging-with-an-agent-spec-195)).

### Plugin abilities (`stjorn/src/abilities.rs`)

Abilities are served apart from the hub's own tools: `Sessions` binds `plugins.sock` (`SESSION_PLUGINS_SOCKET`) in the
session's directory when the session opens with an approved, enabled plugin that has an ability and its columns are
known (`Sessions::recorded_who` reads them from the session's `asession` row, which the start writes before the
launch opens the socket), and `bridge()` adds the `drgnx-plugins` entry beside `drgnx-search`.
A connection's tool list is made when it connects (`abilities::offered`): the abilities of `Plugins::abilities_for` the
session's project, none when the `plugin.abilities` cell is Never; the tools of a plugin set are kept by its hashes.
`mimir::Tool::name`/`description` return `&str`, so a name made at run time (`PLUGIN_ABILITY`) is served.

A call (`AbilityTool::call`): still enabled, arguments against the manifest schema (`brokkr::schema`), the `before-tool`
hooks (`hook_points::at_hub_server`, server `drgnx-plugins`; a changed argument is checked against the schema again),
the matrix row `plugin.abilities` on the arguments that will run, then `Host::call_ability` with the session's
`HubIo`. An Ask waits on its card through `Plugins::wait_card`, woken by `Front` when a card is settled, and the card
is withdrawn when the call's future is dropped (MCP cancellation or the connection closing). The session snapshot's
`plugins_changed` is `Sessions::plugins_flag`, refreshed by `Sessions::plugins_refresh` after every plugin approval,
switch or listing.

## What this does not protect against

The same Unix user is no security boundary. Any process running as the user can get round the coordination
server's checks. That includes an agent, a command an agent ran, and any process it started. Such a process can:
- connect to the hub's socket and call `agents/permission` (the answer a permission request waits for), `job/reply`
  (which writes a message as the user's answer to an agent's message) or `agents/send` (which puts a prompt, with no
  header at all, into any hub session);
- open `work.db` and write to it directly;
- start a coordination server with any other agent's id in `DRGNX_AGENT` (`ext:…` ones included; never `user`, which
  the server refuses, but the store itself can be written directly), or with a `DRGNX_AGENT_KIND` of its choice, and
  write as that identity;
- start an outside bridge with another `--kind`, or start one in a bound folder: the hub checks the bridge's parent
  process and that the bridge works in the folder it names (on Linux and macOS), but any process can change into a
  folder it can read, and the kind is never verified, so the user's binding for that kind and folder is a convention
  among cooperating agents, not authentication.

`DRGNX_AGENT` is trusted as it is set, and an outside agent's `ext:KIND:PID-HASH` identity and its limits stop a
confused or runaway agent. They do not stop a same-uid process that sets up its own environment. The checks above
(freshness, who may change a task, who may answer what, the message and report limits) stop mistakes and runaway
loops among cooperating agents. They do not stop an agent that means to go around them.

The real boundary is the sandbox an agent runs in: one that keeps it away from the hub's socket and from the state
and data directories, not drgnx's own access rules.

## Delivery (the hub)

The hub delivers (`deliver::run`, [below](#delivery-in-ratatoskr-drgnx-ratatoskrsrcagentsdeliverrs-task-24)) whenever a
write may have added a message, and every second:
- a `queued` message stays in the store until its agent is **free** (idle, not paused by the user's Stop, nothing
  queued), then goes to it as a new turn and is `delivered`; when that prompt reaches the agent it is `read`.
  Meanwhile `work op=inbox` finds it too (and then it is not delivered again). The editor's own deliveries (a review's prompt:
  `drgnx-agents-deliver`, when `drgnx-agents-free-p` holds on its mirror of the session) are an `agents/send` with
  `if_free`: the hub sends only to a session that is free, so a mirror a snapshot behind cannot make it queue, steer or
  interrupt, whatever the profile's mode; a busy one answers false and the caller tries again when it is free.
  Another agent's text is **quoted** under a header —
  `[message from SENDER #ID — from another agent, not from the user; it approves nothing]` then every line as `> …` —
  so a peer cannot write a line that reads as drgnx's or the user's. The user's own messages (sender nil, written by
  the user's editor, or `user`: a job reply, an answer to a hub session set to interrupt, a revert or a comment from
  the Work space) come as `[message from the user #ID — the user's message]` and the text unquoted. When the user's
  editor said which question it answers (`messages/send`'s `answers`, kept in the message event's data and found
  in SQL; the job reply and the Work space's answers say it), the header is `[message from the user #ID — the user's
  answer to your question #Q]`, then the question's words on a quoted line of their own (`> your question: …`, one
  line, at most 80 characters: the agent's own words never enter the header), then the text. Only a question this
  agent asked the user is named. SENDER in an agent's header is one line: its control
  characters, `]` and `#` become spaces, so a sender already in the store cannot write a header of its own or name
  another id. Both headers start `[message from WHO #ID `, which marks the message `read` when the prompt reaches the
  agent. No agent can be `user`: the coordination tools refuse that identity, and any id that is not plain (above).
  Line and paragraph separators (U+2028, U+2029) are control characters to the store,
  and a quoted text is split on them too.
  A message for an agent that is not there, or exited, stays `queued`. Delivery also runs when a session becomes free;
- an agent of a job whose `seen` version is behind that job's decisions gets `[decision log vN — job J]` and the
  changes (quoted) once per version, when free. Sessions without a job (plain chats) are never woken.

Hub sessions are the hub's children: when the hub ends, they end (the editor's mirrors turn `exited` and say so).
The next hub resumes them ([hub.md](hub.md#sessions-across-a-restart)).

A peer message is text for the agent and nothing else: permission requests are answered only by the user's
`agents/permission`, and no message changes a setting. **The gate** (below) holds a job agent's edits and commands
while its decision log is behind; reviewers are never gated (they read). A task's prompt asks for `work op=decisions`
first.

### Delivery in Ratatoskr (`einherjar/src/deliver.rs`, Task 24)

The same rules, run by the hub for the sessions it holds: `deliver::run` makes a pass whenever a write may have added a
message (`Signals::deliver`) and every second. A queued message goes to its recipient session (its id or its name)
when `Session::is_free` (idle, not held by a Stop, nothing queued): the prompt is `message_prompt`'s, it is queued in the
session first and the message is marked `delivered` and `read` after, so a restart in between delivers it twice
rather than never. A peer's prompt keeps its header (`Origin::Peer`'s own framing is skipped for text that starts `[message from `).
An agent of a job whose `seen` is behind the log gets the `[decision log vN — job J]` notice once per version
when free. **The gate** (`deliver::gate`, called at the permission seam before the matrix): an `edit`, `delete`, `move`
or `execute` request of a job agent behind the log is refused (its `reject_once`), and once per version the notice
plus "Your last tool call was refused because you had not read these." goes to the front of its queue (hermod cannot
inject into a running turn, so it is read at the next turn). Reading is never held; sessions without a job never are.

**Take-back:** `messages/retract {id}` (user only) sets a `queued` message to `retracted`, and answers
`{retracted: true, status: "retracted"}`; once it is `delivered`, `read` or `acted` (or `held`) it answers
`{retracted: false, status}`; an unknown id is `invalid-params`. A retracted message is never delivered.

## Jobs

The plan runner runs in the hub (user docs: [jobs.md](../guide/jobs.md); the rules, below). It reads a plan (snapshot
and SHA-1 in the job's data) and makes the job and its tasks (a plan that numbers a task twice is refused); approving
adds the job's worktree, and the hub's tick repeats the runner's step for every running job: tasks whose agent is not
live are released, `in-review` tasks get a reviewer once their agent's turn is over (idle, free or held by a Stop) or
the agent is gone — the agent is then ended; a task with no commits on its branch gets a `review` card, "finished with
no commits", instead — ready tasks get agents (a worktree made by a git process of its own: the task shows `starting`
meanwhile, counts against the job's agent limit, and a worktree that cannot be made is an `agent` card; then a session
with the job and task, the task prompt given once the session is free), and a job whose tasks are all done is done, and
every session of it still running ends (a clash reviewer too, even one the user is discussing with: the clash is moot
by then). Prompts of sessions that ended before they were free are dropped.

A session's events drive it: a reviewer's verdict is the last non-empty line of its last answer, starting `VERDICT:`
(Markdown emphasis round it ignored); a permission request of a job agent goes by the job's policy (allowed but with no
`allow_once` option: a card); a provider at its limit makes the task fall back to the next profile of its route, and a
reviewer's review starts again on the next profile of the `review` route (a `review` card when none is left; a clash
reviewer is left alone); a reached budget pauses the job and makes its `budget` card (`runner/fallback.rs`).

`work op=job_complete` from an agent of a job puts the task `in-review`, not `done`, and `work op=job_update` there takes only
`running`, `needs-input` and `in-review`; the reviewer's verdict decides. The merge is a git process of its own and the
task shows `checking` while the gates look, then `merging`. The mark is set before the merge's task starts, so a
`job/stop` from then on waits for it and the merge reads the job's status after it; a `BusyMark` clears it however
the task ends, a panic too (unit test `a_mark_whose_work_panicked_is_cleared`). One merge at a time in a job's worktree (two at once fail on its HEAD, `cannot lock
ref`), so a task whose review passes while another merges waits, `queued` (stopping the job empties the queue); a merge
that fails with no unmerged files is no conflict: it goes once more after what merges then, and fails again into a
`merge-failed` card titled `merge failed: <git output>` (Merge again, Drop, Open — no agent is sent to resolve a
conflict). A card is a `card` row — one open per task and kind, acted on once through `job/card` (settled first, so a
second action is refused; reopened if the action fails) — plus a message from `drgnx` to `user` with the job and task
(one line, `acted` once settled), the task `needs-input`, and a `card` event (job, task, kind, title); a card for an
agent's pending request records it in the job's data (the session, and the status to go back to — `in-review` for a
reviewer's, and for an agent of a task already in review whose turn went on), so an answer, or the agent's end, puts
the task back; the job's data also keeps, per task, how often its agent ended and was nudged (cleared on review and on
retry) and when a task in review began to wait for its agent's turn to end (after 600 seconds, a `stalled` card), so a
hub restart does not reset them; `fallback` events carry job, task, agent, from, to, why, and the successor's handover
names the decision log's version. `bin/drgnx job` (`drgnx job`, `job_cli.rs`: one call each, text from `format_job`
or the answer with `--json`) and the Plan Job commands use the hub's `job/*` methods (`--budget` must be a number, else
exit 2). A proposal with a budget lists in its data the profiles of its routes whose gateway chain has a provider
without a `price`, and warns (the proposal card, `warnings` in the summary): the gateway cannot count what they spend.
A notification to the hub (`coord/notify`) carries no id and gets no answer: the sender has hung up by then.

### Plan runs in the hub (`stjorn/src/runner`)

The hub serves `job/{propose,start-task,approve,order,block,unblock,stop,status}` itself, with
the job summary shapes the Work space and `bin/drgnx job` read, and `job/{card,reply,
dismiss,reassign,resume}` and the review hand-off below. `job/resume` refuses a job with no job worktree (a rejected
proposal).

- **State:** a job is a `job` row, its tasks `jtask` rows, plus the JSON in `job.data`: `plan`, `hash`, `repo`, `tasks`
  (the plan's text per task), `routes`, `estimate`, `budget`, `gate`, and by task id `blocked`, `profiles`, `bases`,
  `exits`, `notes`, and the run `order`. Nothing else lives in memory except "a worktree is being made" (`starting`,
  shown as the task's status). A hub restart loses nothing.
- **Propose:** a plan file (an absolute path, or a `plan` entity id: the graph's plan becomes the job, see "Plans, reports and decisions") is read like
  `drgnx-job-read-plan` (`# title`, `**Repo:**`, `### Task N: title`, `**Role:**`, `**Depends:**`, `**Won't build:**`
  lines become decisions); duplicates, missing dependencies and cycles are refused; the job starts `proposed` with
  one `proposal` card and a message (three writes). `auto` approves at once; `job/start-task` proposes task N and the
  tasks it needs. The estimate counts 150k in and 15k out per task, at the price the user configured for the profile's gateway
  provider; a profile without one (a subscription) is listed as unpriced.
- **Approve, stop:** approve settles the proposal card and sets `running` (and the budget); stop rejects it, ends the
  job's sessions (worktrees stay) and sets `stopped`.
- **The step** (every 2 s, and at once after an approval or an unblock; `runner::tick`): a task whose agent is gone is
  `ready` again (the third time it raises an `agent` card); ready tasks that are not blocked get workers in the run
  order, up to 3 at a time; cards of finished tasks resolve; the job is `done` when every task is done or dropped.
  **No git runs on the step**: a ready task is marked `starting` and a task of its own makes the worktree through
  `RunGit::task_worktree` (async, with a deadline), then starts the session (role `worker`, the task's profile, its
  lock and sandbox as any worker's), claims the task for it, registers the agent and sends the task prompt. A failure
  raises the task's `agent` card. The server sets `HubGit` with `Runs::set_git`; `BasicGit` (plain worktrees, no merge gate) is only the default of a bare `Runs`.
- **May the agent have the task?** The hub asks the user's deny list before the worker starts and again before its prompt
  (`brief::Asked`): `Yes`; `No` (the list keeps the task out, the deny file has a problem, or the task has no brief), which
  ends a started worker and makes the `agent` card; `NotNow`, when the look at the list or a read of the store failed, or
  when another list came in force while the brief was made. That is no refusal: no card, no kill, a line in the hub's log
  with the words of what failed, and the start asks again after the runner's next step or the next word of the deny list
  (`runner::waits::Steps`, `SharedDeny::words`). The task shows `starting` meanwhile. A stop of the job, a block, or the end
  of the worker ends the wait. A task's reviewer and a manager's worker start in the same way. Tests:
  `a_start_that_cannot_be_judged_now_waits_and_its_worker_lives`, `a_question_that_cannot_be_asked_is_no_word_of_the_list`, `a_brief_that_a_list_moved_under_is_asked_again_on_the_lists_word`.
- **A prompt that waits for the list.** A queued text of the hub is judged again as it leaves the queue. While the list
  cannot be asked (a look gave no answer, or the store cannot be read), the turn waits: nothing is sent, no card is
  made and no session ends, and the conversation says why. One question is asked again at once; after that the turn
  waits for a word of the list (`SharedDeny::words`: another list, or a look that has an answer again). A Stop takes the
  prompt back. The looks run on the hub's own pool, so no look ends with a short runtime of whoever asked first. Tests:
  `a_look_that_fails_once_at_the_turn_holds_nothing_back`,
  `a_prompt_waits_while_the_list_cannot_be_asked_and_goes_at_its_word`,
  `a_look_outlives_the_short_runtime_of_its_first_question`.
- **Order, block:** `job/order` moves a task among the open tasks; `job/block` keeps a task from getting an agent
  (reason: one line, control and bidi characters replaced, 500 characters); `job/unblock` lets it run again.
- **Hooks:** `Runs::set_hooks` takes the `Hooks` (`runner::review::PlanHooks`, set by the server), called after each
  running job's step (and clash scan), when clashes were carded and when a job stops. They keep only what is cheap to
  lose in memory (the reviewer of a task, the gate card a merge waits on, which turns were read); the rest is in the
  job's data (`fails`, `nudged`, `passed`, `waiting`, `review-restarts`, `merge-tries`) and the cards.

#### Review, merge, fallback, budget (Task 16b)

- **Review hand-off.** A task that calls `work op=job_complete` is `in-review`. Once its worker's turn is over (the worker
  ends; a turn that goes on 10 minutes after it is a `stalled` card) a task of its own looks at the task's changes in
  the trusted repository (`RunGit::prepare` writes a snapshot task's `<task folder>.bundle`, then `diffs`): none is a
  `review` card ("finished with no commits"); `clash::before_review` may hold the review (a new against-decision clash
  is carded and its reviewer started, `clash::start_reviewers`; an open clash card about the task holds it too).
  Then a session of the first profile of the `review` route (any provider; role worker, the task's tree, no claim)
  gets "[drgnx review ID] title ... VERDICT: pass, or VERDICT: fail: what to change". The verdict is the last
  non-empty line of the agent's last message without Markdown marks (`review::verdict`). **Pass:** the task is marked
  `passed` and merges. **Fail:** the reasons are the task's `notes`, the task is `ready` for a new worker (whose prompt
  carries them); the third failure is a `review` card. **No verdict:** a `review` card. A reviewer that is lost (the job
  stopped, the hub restarted) is started again, three times.
- **Merge.** One merge at a time per job, in a task of its own (the task shows `merging`). The job's branch is checked
  out in `<runs root>/<job>/_job`, made by one caller at a time (`review::branch_tree`; the manager's merges too: two
  `worktree add`s at once had the loser remove the winner's folder, leaving it registered but missing), and made again
  after a `worktree prune` when git still lists it but its folder is gone. The reviewer's pass is written as `accepted` review marks for every changed file at
  its current diff hash (unless the job's gate is `review+accept`: then only the user's marks count and the task waits).
  `RunGit::merge_gate` answers: `Allow` merges exactly the checked tip (`merge_into`: `merge --no-ff`); `Never` is a
  `review` card; `Ask(card)` (CI or build files changed) waits for the matrix card: answered yes, the next tick
  re-checks it (`MatrixGate::recheck`), clears the branch (`clear_gate`) and merges. A conflict is aborted and is a
  `merge-conflict` card; a failure without one is retried once, then a `merge-failed` card. Merged: the task is `done`
  (its dependents start), its worker session counts as finished for the checkpoint cap.
- **Stalled nudge, needs-input.** A worker whose turn ended with the task open (and is not paused by a budget) gets
  one reminder, then a `stalled` card. A task `needs-input` without a card of ours remembers who waits (`waiting`);
  when that agent is gone the task goes back to `running`.
- **Fallback.** A worker whose turn failed with a provider limit (a 429, rate limit, overloaded, quota, too many
  requests) goes to the next profile of its role's route in the same tree, with a handover (its last commit and last
  words); a `fallback` event says so; with none left, a `fallback` card. A reviewer at its limit starts again on the
  next profile of the `review` route, else a `review` card.
- **Budget pause.** The job's USD budget (`job/approve`) is a `usd` limit on its plan scope (`budget/set` can limit
  any scope below it). A limit reached below a plan run pauses the sessions below it (Task 20), sets the job `paused`
  and makes the job's `budget` card (the job's card replaces the unscoped one). `job/resume` (a new USD budget
  optional) sets it `running`, settles the card and lets the held sessions go on.
- **Cards.** `job/card {card, action, arg}` runs one of the card kind's actions once (`approve`, `reject`, `retry`,
  `merge`/`accept` = merge as it is, `review`, `drop`, `resume`, `stop`, a clash's `accept`, `pick-a`, `pick-b`;
  `open`, `edits` and `discuss` leave the card open). A clash pick records the user's decision (`contradiction`,
  `proposed`, `against-decision`); reviewers of clash cards answer `RECOMMEND: A|B|neither: why`, kept on the card.
  `job/reply`, `job/dismiss` answer or acknowledge a job's message; `job/reassign` sets a task's profile and gives it
  a new agent. Not here: answering an agent's permission request from its card (the agent's request is answered in
  its transcript).
- **Clash lines.** `RunGit::diffs` gives each changed path its diff hash and its changed line ranges (`git diff -U0`);
  two tasks in review that change one file make an `overlap` clash.

### Jobs as tools, waking instead of polling (Ratatoskr)

`norn/src/tools/jobs.rs` has the four job tools. They reach `exec/*` through `verk::Hub::exec` as the calling
session (`ToolHub::exec` in `coord.rs` calls `agent_core::serve` with an agent caller carrying the session id; the hub's
own `Front` is bound once it is in its `Arc`). `job_result` and `job_log` of a running job of the caller are refused and
counted (`Hub::wait_refused` → `Session::refuse_wait`); the permission gate refuses `execute` tool calls that wait
(`session::is_wait_loop`) while the session has a job running, and at `agents-wait-refusals` the turn is cancelled
by the hub's own Stop. The hub is the one owner of that limit: the Agents panel says that the session waits for
its job, the job's end lifts the Stop and prompts the session, and the supervisor has no rule for refused waits.

The runner keeps the running jobs by starter (`exec::Live`) and sends `JobEvent`s (`Queued`, `Admitted`, `Done`) on a
broadcast channel. A session whose turn ends while `Live` has a job of its own goes to `waiting` and a `job-wait` step
instead of `idle`; a prompt or a hub wake takes it out of `waiting` like out of `idle`. `agents::wake::run` (spawned by
the server) turns `Done` into `Hub::wake`, which resumes a session closed on a job first (`session::resume_closed`: the
recorded row, `session/resume` or `session/load`, transcript and queue read back) and prompts it with `Origin::Hub`; a
queued hub prompt un-pauses the queue after a cancel. `Queued` and `Admitted` open and close the starter's
`machine-queue` step (`Hooks.slots`, 4; `DRGNX_TEST_JOB_SLOTS` in test-hooks builds). `agents-close-idle-after` closes
an idle session with a timer in the session itself.

A session the hub starts gets `mcpServers: [{name: "drgnx", command: ratatoskr, args: [mcp-bridge, --socket, PATH]}]` in
`session/new` (and `resume`/`load`): `agents::session::bridge` mints the socket with `Sessions::open` (owner: the hub),
reuses a live one, and `agents/stop` and `agents/kill` close it. Test builds run a session's jobs unsandboxed when
`DRGNX_TEST_PLAIN_JOBS` is set (the conformance container has no sandbox helper).

### Plans, reports and decisions (`runner/effects.rs`, `norn/src/tools/{plan,reports}.rs`)

- **A plan in the graph** is a `plan` entity; its tasks are `task` entities under it (`parent_of`) with
  `data.{number, model, interfaces, steps, role, profile, body}`; a task waits on the tasks that `block` it.
  `plans/get` (and the `work op=plan` tool) returns the tasks with status, deps, steps, their reports and the latest report's interfaces;
  `plans/write` (`work op=plan_write`) creates or changes a plan, its tasks (by number), steps and `blocks` in one
  transaction and is refused when `base_version` is behind. A task written with the `id` of a task that exists makes
  that task the step: it keeps its id, text, notes and links, and no second task is made. A task of another project, a
  closed task and a step of another plan are refused. A new plan with `path` takes such steps and the mutations table
  after its file is made; they are not in the file.

  **The yes to a plan** (`tasks/approve` with the plan's id and `gate: plan`) gives `plan_approved` to each open step
  the plan has then, with a digest of its text (title, body without status lines and ticks, interfaces, steps, its
  mutations). A step that is added later has no yes; a step whose text changed does not leave its plan, build or final
  review until the user says yes again (`norn::lifecycle::stage`). A task that has child tasks and no red row of its
  own ends when they have: from its build it goes to finish once no child is open and one is done. The hub refuses
  `tasks/approve` from a process that an agent started. An agent's write needs the matrix's `graph.change`
  (the worker column; an Ask makes a card and the write is refused until it is settled); a task written `done` also
  needs `task.done` (never for a worker). An agent reaches its own project's plans, reports and tasks only (its
  session's project: the plan run's, else the one its folder is in): `plans/get`, `plans/write`, `reports/get` and the
  manager's `report_read` refuse another project's records, and a new plan lands in the agent's project (naming
  another is refused; `path` names a new plan's view file under `docs/plans/<repo>/`, which an agent's new plan needs, see
  `records.md`, "Writing specs and decisions"); a record of no project, such as a job's tasks, belongs to its job: only that job's sessions and their manager reach it (else the session that wrote it). `job/propose` takes the
  entity id too: the plan's tasks (numbers must start with digits), roles and dependencies become the job. A task's
  `body` is its section of the brief, before its steps and interfaces; a task's `profile` is the profile it runs on
  (the job's `data.profiles` entry for it, as a reassignment would be; none: its role's route). A plan an agent
  wrote can name it, so `job/propose` runs the check `job/reassign` and Say run (`review::profile_refusal`: a
  profile the settings do not have, or Codex: its lock is proven for chats and workers, but a job's agent on a runner is still refused until that path has its own proof) on every task's profile and refuses the
  proposal with `task N: …`; a task on another profile than its role's route is in the proposal's `warnings` as
  `task N runs on P, not the ROLE route's Q`, so the user reads it before the OK. Its `model` is only
  the forecast's hint when no profile is named: beside a profile, the profile runs its own model, and when that
  differs the proposal's `warnings` say `task N: model X ignored, profile P runs Y`.
- **Imported plans** get the same shape: `graph import-records` puts each `### Task N:` piece under the plan's head
  (`parent_of`), with `data.{number, role, model, interfaces, steps}`, `**Depends:** Task M` as `blocks` links and the
  `**Repo:**` line as the head's `data.repo`; so `work op=plan` and `job/propose` on the head's entity id work.
- **`report_submit`** (and the fallback block) files, in one transaction: a `report` entity linked `report_of` to the
  task, whose `data` holds `tip, commits, checks, decisions, differences, interfaces, followups, unrecorded` (so
  `report.data.interfaces` is what briefs and `work op=plan` read); a ledger `note` about the task; each follow-up as
  a `task` linked `discovered_from` (area `deferred`: a `todo` linked `relates`); decisions listed but never
  recorded in `unrecorded`; and the task `in-review`. Prose fields are at most 2000 characters; unknown keys are
  refused. An agent without drgnx's tools ends its last message with a fenced `drgnx-report` block of the same
  schema; the hub validates it when the turn ends and files it as that session (once: not for a task already in
  review or done). `reports/get` reads them back.
- **Decisions and commits.** `work op=decide` takes `origin` (`from-brief`, `own`, `needs-user`) and keeps it, with
  the session, in the decision. Its `step` argument is ignored: the hub stamps the timeline step of the call itself
  (`work::conclusions`, `docs/develop/work-space.md`, "Conclusions"). After each shell step of a plan-run session the hub lists the new
  non-merge commits of its tree beyond `job/<job>` (git in a blocking task) and links each new commit
  (`commit:<sha>`) `implements` to every decision that session recorded and no commit implements yet.
  `decisions/effects` returns a decision's commits and the later commits whose changed lines (`git diff-tree -U0`,
  old side) overlap the lines the decision's commits wrote; line numbers are not followed through the commits in
  between, and the result says `computed`. Each linked commit records the run's store beside its task tree
  (`<run>.git`, `data.store`); history is read there when it exists, so the effects survive the tree's removal, and
  otherwise in the recorded repository while no sandboxed agent has worked in it. A session with no job task (a chat)
  links too: its commits start at the first `step.head` it recorded (a hint, skipped when git does not know it).
  `runner::effects::dependents` follows the effects to a fixed point (decision, its commits, later commits that
  touch their lines, those commits' decisions), also `computed`.
- **Accepting.** `decisions::accept` is the one exit of a `proposed` decision (an outside manager's, or an agent's
  outside its own task): it becomes `current`, the decision it replaces becomes `replaced`, the log version moves and one
  event says so. It is the user's act; no tool of an agent calls it. The door is the wire method `decisions/accept`
  (class `user`; `stjorn::runner::effects::decision_accept`, which refuses a decision that is not proposed with
  `invalid-params`) and the CLI `drgnx decision accept N`.
- **Withdrawing.** `decisions::withdraw` sets a decision `withdrawn` and `notes::withdraw` a finding; both move the
  decision log's version and write one event, so `held_check` holds every reader at its next write and
  `decisions_since` reports the decision. A note with no status is live. `work::conclusions::after(session, seq)`
  lists the session's live conclusions recorded after a step: those whose stamped step has a later `seq`; one
  without a stamp counts when a decision's log version is above the step's `log_version`, or a finding was recorded
  after the step started.

## Clashes (`runner/clash.rs`)

Fixed rules, in the hub (its tick, and after `coord/notify`); a model's judgment only inside the reviewer:

| Rule | When | Result |
|---|---|---|
| `contradiction` | a `build` and a `wont-build` of one subject (lower case, spaces collapsed) among a job's current or proposed decisions | the user's side, if one is, wins at once (one user `replaces` of the other, however many of the user's decisions it contradicts — no card); agents' → a `clash` card |
| `proposed` | an agent's decision outside its own task (one in a contradiction has that card only) | a `clash` card: record it, or leave it out |
| `against-decision` | a task in review whose branch (`git diff job/ID...job/ID-N`) changes what a current won't-build's `paths` cover (a directory, a file, a `*` glob) | a `clash` card about the task; its review waits |
| `stale` | an agent whose last two coordination writes were held (`held:AGENT` in `meta`, kept by the MCP server) | a `stalled` card |
| `overlap` | a task in review that changes files another open task changes, unless every such file is predicted to merge cleanly | an `overlap` card, advisory (dismiss): the review goes on |
| `conflict` | two live sessions' changes to a file are predicted to conflict when they merge ("Predicted conflicts", below) | one `clash` card per pair of sessions, advisory: no reviewer, no review waits; it opens a huddle ("Huddles", below) |

Each clash is carded once (its key in the job's data, `clashes`); a card's data has the rule, the sides (label,
text, decision, agent, task), the subject and a size: `long` for work against a decision, a diff over
`LONG_LINES` (200) lines, or a subject that clashed before, else `short`.

A clash card gets a **reviewer** (role `review`, or `review-long` for a long clash when it has a route) in the job's
worktree under the review policy: `[drgnx clash CARD]`, both sides with their reasons (a long review also the last
4000 characters each side's agent said), answered with a last line `RECOMMEND: A`, `B` or `neither: why`
(onto the card's data as `{side, why}`; an answer with no `RECOMMEND:` line sets `no-recommendation`, and the card's
data names its reviewer's session as `reviewer`, for its transcript). The card
offers **Accept** only when the recommendation has a side. It stays for **Discuss** (the user's
text, quoted, goes to it; a gone one is started again with it) and ends when the card is settled, or when the job is
done (even mid-discussion). A clash without a
recommendation whose reviewer is gone gets one more (at most two per hub run). The user's choice is a decision of
the user's — a `replaces` of the other side for a contradiction; the proposal recorded (or replaced) for a proposed
decision; for work against a decision, the task back to an agent told which files to revert (A), or the decision
replaced and the review going on (B) — and the log's delivery tells every agent of the job.

In the hub the rules are `runner::clash` (`crates/hub/stjorn/src/runner/clash.rs`), pure functions over
the run's state: `scan(&RunState, &[Decision], &DiffIndex) -> Vec<Clash>` returns the clashes whose key is not in
`RunState::carded` (the runner remembers each key it cards); `user_wins(&[Decision])` lists the agent decisions a
user's decision replaces at once (no card). `DiffIndex` is task id → path → `FileDiff { hash, ranges }`, built from
`HubGit::diff_hashes`; the against-decision and overlap rules look at tasks `in-review`, overlap at any open task.
The runner's hooks: `before_review(run, decisions, diffs, task) -> ReviewGate { clashes, wait }` (the review waits
for a new against-decision clash or an open clash card about the task) and `ReviewerHook::start(clash, long)` via
`start_reviewers` (not for `stale`, `overlap` and `conflict`). A stale card's key includes the held count, so the runner
clears the count after carding. A session whose wheel the user holds ("Take the wheel", below) is never stale.

### Predicted conflicts (`runner/predict.rs`)

When an edit step closes on a file P in session A's worktree, the hub checks P against every other live session B
whose worktree is a different checkout of the same repository (the same project in norn's table: `norn::project::Door::known`), as a hub
job, at most once per (A, B, P) per 30 s of the hub's clock (`predict::EVERY`). The three texts are the merge base of
the two trees' base commits (`worktree_base.base_commit`, else the edit history's base of the tree, `Hub::base_commit`:
the row is written after a session starts, unordered with its agent's first edit; `git merge-base` and `git show` in the repository's main
checkout, never in an agent's tree) and the two files on disk, read beneath each worktree without following links, so
uncommitted work counts. A check runs only when both sides changed P from the merge base;
`predict::check(merge_base, a, b)` is `spor::coarse::line_conflicts` (the line merge, counted as `git merge-file`
counts), its answer the number of conflicting hunks.

The predictions are data for the pure `clash::scan`, in `RunState::predictions`: a predicted conflict between two live
sessions is one `conflict` clash per pair (key `conflict:A:B`, the files found so far, the two sessions as its sides),
and a file two tasks change that is predicted to merge cleanly is no `overlap`. Two sessions of one plan run are
carded by the run's own clash pass (keys in the job's data); any other two (sessions outside a run, or in two runs)
through a small `RunState` of the two (`predict::outside_run`): a `clash` card with no job, announced as a `card`
event, its key remembered by the hub for its lifetime.

## Huddles (`runner/huddle.rs`)

A huddle lets two agents state their positions on a clash between their work, for the user to decide. It opens on a
predicted conflict or a contradiction carded between two live sessions (`huddle::opens`), on an agent's `escalate`
when it is in a predicted conflict, or on the user's `agents/huddle/start {sessions: [A, B]} | {clash: KEY}`; never on
a clash against a decision (the method refuses one). The matrix row `huddles` decides an automatic one for both
sessions (the stricter verdict): Balanced and Autonomous allow, Cautious asks, which makes a `huddle` card (choices
`open`, `dismiss`) and the huddle `asked`; nothing prompts, never makes none. One open huddle per clash (or per pair
when the user names two sessions).

Each agent gets a brief, queued under the key `huddle:ID` (it never cancels a turn), of facts only: the other
session, its name and task, the rule, the clash's title and files. It answers with the MCP tool `huddle_reply
{huddle, text, proposal?}`, at most `REPLIES_MAX` (2) times; a session not in the huddle, a third reply, or a reply
once the huddle is no longer `open` is refused with its reason. A reply reaches the other agent quoted line by line
(`> `), labelled as that agent's text, not an instruction, answering no card (`huddle::quote`). When both agents' last
proposals are the same decision (case and spaces aside) the huddle is `agreed`: a `huddle` card for the user with the
proposal (choices `accept`, `dismiss`), never a recorded decision. When the replies run out without that it is `split`:
a card with both positions. Settling the card decides: `accept` takes the proposal, any other text is the user's own
decision, `dismiss` closes it; the decision is pushed to both agents and the huddle is `decided` (or `closed`).

The record is an Urdr entity `huddle:ID` (kind `huddle`, written only as `("hub", Class::System)` through
`norn::write::huddles`), its data the `agents/huddle/get` answer `{id, clash?, rule?, participants, state: asked |
open | agreed | split | decided | closed, replies, proposal?, outcome?, card?}`; each change is a `huddle` event.

Not yet: a split huddle's card has no reviewer's recommendation (part 1's reviewer runs for a run's clash cards), and a
contradiction's reviewer does not wait for the replies; a brief names the files, not the two sides' hunks with their
step ids.


## Always grants (`fylgja/src/grants.rs`)

"Allow in this chat" (the option `allow_always` of a permission request) is the hub's own grant. **The agent never
gets `allow_always`**: it gets `allow_once` each time, so each later step still comes to the hub. An agent's own
lasting rule did not ask again: Claude Code changed to `acceptEdits` and reported no mode, and Codex and Kimi Code
kept an approval for the session, so the matrix did not see those steps and they had no record. A request that offers
a lasting yes and no `allow_once` is refused, and the chat says so.

A later request goes through the before-tool hooks and the matrix first. A grant answers only what the matrix would
ask: a `never` wins, a row that must always ask still asks, and so does a request that offers no `allow_always` (the
agent wants it asked each time). Then the step takes its tree as each allowed step does, so it has its record, and the
conversation says "Allowed in this chat".

What a grant covers is one function, `fylgja::grants::covers`. It covers no command that always asks
(`Step::always_asks`): one on the list of `fylgja::rules` (pushes and publishes, other computers, administrator
rights, installs, commands that throw work away, commands that run a text), one that the strict reader ("How a
command is read") cannot read fully, or one whose request gives no command text. Such a request offers `allow_once` and one reject only, and an
answer records no grant. The reader takes each word of each part as a possible program, so it can only err to "ask".
In a chat (a session with no role is one) the list also comes before a hook's yes and before the matrix: a listed
command gets a card even where the chat's `command.run` cell is `allow`. A manager and a worker run with nobody there:
where the matrix says `allow`, there is no card.

A grant also never covers a change of a file on the pair door's list (`einherjar/src/pair.rs`, `never_written`: `.git`,
`.drgnx`, the agents' configuration, a CI or build file, a credential name), by its name or by where its links lead,
nor of a path that leads out of the session's folder. That card offers `allow_once` and one reject only.

- a grant given on a change of a file (`edit`, `delete`, `move`) covers each later change of files inside the
  session's folder by the agent's edit tools (every path of the call is inside it, with no `..`);
- else the same request only: the kind and a hash of the command's whole text, or of the title and the input.

A session's ledger holds each grant (`always:<session>:<key>`), and each is an Urdr record of kind `always`, written
only as `("hub", Class::System)` (`norn::write::always`). A restart of the hub reads them back. The end of the session,
and the delete of its conversation, retire them: a session that goes on later has none, and a new session or a fork
never had them. Of an agent's lasting options the user sees one, named "Allow in this chat"; its other ones (a command
prefix) promise more than the hub does and are left out. `agents/grants {id}` lists a session's grants, revoked ones
too. `agents/grants/revoke {id, grant}` marks one revoked, at once, and answers `{grant, agent_rule: "cleared",
restart: false}`: the agent has no rule of its own. From then on a step that it covered is held for the user even
where the matrix allows, until a grant is given again. Revoking a grant twice, or one the session never had, is
`invalid-params`. Rows: `always/*`.

## How a command is read (`fylgja::rules`)

There is one strict reader (`rules/read.rs`). It gives the parts of a command and the `cd` in front. The list that
always asks, the rows of the matrix and the rules of a project all use it. It accepts only: plain words of printable
ASCII; words in quotes with nothing special inside (in quotes, a character that does not show is not readable);
`&&`, `||`, `;`, `|` and a new line; `2>&1`, `>/dev/null` and `2>/dev/null`; `cd FOLDER &&` as the first part;
`timeout N`, `time` and `nice` with no option in front of a part; and `RUST_LOG`, `RUST_BACKTRACE`, `CI` and
`NO_COLOR` in front. All other text is not readable. A `*` is read only in a word for a file, with a name or a folder
in front, of a program whose words are files.

## Rules of a project

**At a request** (`einherjar/src/session/ruled.rs`). A rule answers only when the matrix would ask. In front of it
stay: a Never, the hooks and the push gate, the list that always asks, a row that must always ask, a request with no
lasting yes, and a session with no sandbox. The hub checks the rules again just before the answer goes to the agent. A
card that waits goes through the same order when the user adds a rule; a card that another request waits on stays.

- A command is read from the raw input of the call. An unknown key, a key that asks for more rights, and a command
  that is not a text ask.
- The folder is the one that the agent reports. Else it is the folder of the session; after a command that entered a
  folder or that drgnx could not read, only a command that begins with `cd` to a full path gets a rule.
- A rule keeps its reach (a chat reads the project; a worker writes its own copy) and answers a session with the same
  reach or less.
- A rule keeps the hash of the file behind the command (the make files; the npm entries and `.npmrc`; a script or a
  program of the project). A changed file asks. A make file with an `include` gets no rule.
- A rule for files covers the changes of a file, a folder or the project, with both paths of a move. It never covers
  a file that starts programs, a private file, `.git` or the folders of an agent.
- A yes of a rule is an entry `answered` by `rule` with the ids of the rules and their words (`named`). The hub puts
  the words on the entry of the call too (`ruled`), found by the id of the call, and the answer then has no block of
  its own: the conversation says "your rule" on the step's line. A read, a search and a subagent's step have no line
  of their own, so their answer keeps its block. (`fylgja::rules`)

**The card** (`einherjar/src/rules/card.rs`, `agents/rules/card`). The hub derives what the card says from the question
that waits, with the reader and the check that answer later: each rule with its words and what can change in plain
words ("any package"), or the places of a change; for a command, what the sandbox of the session holds and whether it
runs code of the project (the table says so of its program, or a file of the project says what it does); why no rule
is possible; and an earlier yes that does not answer
this time (another copy, or a file behind the rule that changed). Only the user reads it. The yes is `agents/rules/add`
with `writes`, as the card says that an agent with its own copy is in the rule. Each offer also has a command that it
runs too and one that still asks: the hub makes candidates and keeps only those that the same reader confirms
(`einherjar/src/rules/list.rs`).

**The answers** (`einherjar/src/rules/past.rs`). The rows of the matrix cards are the only history: nothing else is
stored. `norn::read::cards::answers` gives the answered rows of a project that still hold their command; a row
that a rule answered is not one. `Past` parts them to the checkout and gives the card's counts, the proposal that
leaves out a denied command, and the list's group of commands allowed again and again. A row is emptied
(`norn::lifecycle::card`) after `retention.answer-days` (30 or more), when its conversation is deleted, and by
`agents/rules/forget` (user only, never for a program of an agent). A card with private text
(`stjorn/src/matrix_gate.rs`: the word check, or the file judge of the caller) keeps no command, so it counts for
nothing. A yes on the card of a job lets one start of the same request through, within the once window
(`norn::write::cards::matrix_yes_spend`); a start that a later card refuses gives its yes back. The hub holds the command of such a card in memory, from the question to the answer; only the user's own
connection reads it, and after a restart the card can only be denied.

**The list** (`app/src/rules/`, the page `Allowed without a question`). `agents/rules/list` gives each rule in words
with the same examples, the files behind it that changed, what it can do and what it can be changed to.
`agents/rules/add` with `replace` puts a new rule in the place of another in one transaction (the hub derives it from
the old one, so the files behind it must be as at that yes). `agents/rules/restore` gives a removed rule again, only
unchanged and only while its checkout and the files behind it stand. A program with no subcommand (`git`, `cargo`,
`go`, `npm`) gets no rule; the answer of `try` then names the kinds that can.

A rule allows a kind of step that the user can read in one line. It is not a text pattern: it has fixed words and
holes with a type, and there is no `*`.

- **The table** (`rules/table.rs`) names the programs that drgnx knows, their subcommands and their plain flags. A
  flag is plain only in the spelling that stands there. A program that is not in the table gets a rule for only the
  exact same words; a flag of a known program that is not plain gets no rule (`npm test -- WORDS` gets one for the
  same words). The git rows answer only in a folder that the user trusted.
- **A path** (`rules/path.rs`) is each word that can name a file, also the part after `=` and after the first `:`.
  Its true name is inside the checkout, no link leads out, and it is not private (`norn::deny::why_private`). `git
  add` of a folder that holds a private file asks.
- **A rule** (`rules/rule.rs`) is the exact words, the words with any file of the project in one place, or forms of
  the table. It stores the flags and the kinds of holes as they were at the user's yes, so a longer table does not
  make it wider. A proposal has a file hole only after three commands that differ in one word, never for the program
  and never for a program that runs files. A command that the user denied is never inside a proposal.
- **The store** is a grant of the project in `work.db` (`norn/src/grants/rules.rs`): access `rule`, its data the
  rule, the checkout and the time. Only the user writes one. The hub moves its status and nothing else, and no
  settled card makes one. A form that this version does not know is no rule. While the store cannot be read there is
  no rule. Only the user reads them: `graph/grants` leaves rules out for an agent.
- **The checkout** (`rules/stored.rs`, `einherjar/src/rules.rs`): a rule is bound to the true path of the checkout
  where the user said yes and to the device and inode of its `.git`, and its project is the grant's. A linked
  worktree counts as the main checkout only when the main checkout's record names it back. A tree that the hub made
  counts by the hub's record of its source (`worktree_base`). A clone, a copy, a moved folder, a nested repository
  and a submodule ask.
- **The methods** (user only): `agents/rules/propose` and `agents/rules/try` say what a command is to the rules
  (they store nothing); `agents/rules/add` stores the rules that the hub derives from the command, never a rule
  that a caller sends; `agents/rules/list`, `agents/rules/remove`, `agents/rules/restore` and `agents/rules/forget`.
  A program of an agent that connects as the user gets `not-allowed` for `add`, `list`, `remove`, `restore` and
  `forget`, as for `tasks/approve`:
  The hub's gate refuses them by the origin of the connection
  ([hub.md](hub.md#what-a-program-of-an-agent-may-do)). It does not catch a program that hides its parent.

## The hub's own tools at the permission seam (`einherjar/src/session/hub_call.rs`)

An agent's program asks before it calls a tool of the hub's MCP server `drgnx`, and its request has only the tool's name
and input: no kind, no file, no change. `hub_call::shape` is the one reader of such a call. It gives the request and
the transcript's entry the standard form (kind, title, `locations`, a `diff` content), and the matrix, the card, the
grant, the steps and the history read that form.

Trust: the reader is on only in a session of a program with the hub's lock (Claude Code with `strictMcpConfig`, so the
only MCP servers it uses are the ones the hub gave it) to which the hub gave a server `drgnx`. The names per program are
one small table (`NAMES`); they move into the agent's extension later. A call with a kind of the program's own (a shell
command is `execute`), a tool of another server, a tool that the reader does not know or an input with an unknown key
keeps its form and is as strict as before.

In a chat in a project:

- `read_file` and the reading ops (`Writes::None` in `verk::table`) are served with no card, unless `code.read` or
  `chat.project-read` is never. The tools' own gates still hold.
- `edit_file` and `write_file` are decided by `chat.project-edit`, not `code.edit`. Each yes (the card, a grant, the
  matrix) lets exactly that write through the pair door one time (`Door::allow_once`), which also the end of the turn,
  Pair off and the wheel take back. The door's checks stay: read first, the listed files, outside the project, a never
  cell.
- an op of `change` or `tx` that the server refuses to a chat (`Writes::BoundNotChat`) goes on to the server, whose
  refusal names `edit_file` and `write_file`. Another op that writes records is not read and stays as strict as before.

A refusal by the hub is an `error` entry with `by: "hub"`: a conversation shows it as a notice of its own and not as
an agent that stopped.

## Take the wheel (`einherjar/src/wheel.rs`)

The user can stop an agent after its step, work in its place and give the wheel back with what they changed. User
connections only (`agents/wheel/take`, `agents/wheel/give`, and `agents/pause`; an agent's own connection gets
`not-allowed`). ACP has no pause: `session/cancel` ends the turn, so the take is part 1's pause after the tool call
and the UI says "stops after its current step", never "pauses".

1. **Take** (`agents/wheel/take {id}`): the turn running is cancelled once its tool call in flight completes, and no
   turn starts until the give (prompts sent or delivered meanwhile wait in the queue). The snapshot says
   `paused: true` and `held_by: "user"` at once. A second take changes nothing.
2. **Held:** when that turn has ended (the tool call completed, the cancel answered) — at once when no turn ran — the
   hub records the boundary and then sends `agent-wheel {id, state: held}`: in the edit history, the typing still
   waiting for its record is settled into one (`step boundary`) and the newest record is kept (`history::Hub::boundary`);
   for the files the history does not track, a step snapshot of the worktree (`refs/drgnx/s/<sid>/wheel` in its shadow
   repository). It is taken at held, never at the take: the tool call in flight then may still write. From then the session's fence refuses every write (`Fence::check`, through
   `Fence::held(session)`, the one test the pair door calls too), so nothing of the agent's lands under the user's
   edits.
3. **Give** (`agents/wheel/give {id}`): refused until held ("it stops after its current step"). A session in a
   worktree of its own (a worker, a manager) first sends `wheel-save {req, id, worktree}`; the editor saves its
   buffers there, never asking, and answers `agents/wheel/saved {req, unsaved: [path]}`. A file left unsaved refuses
   the give with its name, and the wheel stays held. No editor connected is nothing unsaved. A connected editor is
   waited for with no limit: the give stays open until it answers or its connection ends (then the give is refused:
   nobody knows whether the files are saved). Silence never counts as saved. To stop waiting for an editor that hangs,
   take the wheel again (`agents/wheel/take`): the open give is refused and the wheel stays held; a second give also
   replaces the first one. Every event subscriber is asked, so a client that follows events and never answers holds the
   give open the same way. A chat gets no `wheel-save`: its worktree is the user's checkout, so the give saves nothing
   there.
4. **What the agent is sent:** for each file the editor tracks in the worktree (a registered buffer: its document holds
   the user's unsaved typing), the edit history's diff since the boundary (`history::Hub::changes_since`), so an agent
   change made before it is never in it; a file whose text has a secret inside (`stig::secret::content`, over the whole
   text before and after) is only named, `# not shown: P: it has a secret inside (a key or a token)`; for every other file, the worktree's diff against the snapshot at held. As
   the first prompt, a user message keyed `wheel:edits` and headed "Edits by you
   while you held the wheel": the unified diff up to 200 lines, else only its `diff --git` and `@@` lines with "Read
   these files again before you change them". Nothing changed (a chat's give reads only the edit history: its
   worktree is the user's checkout) sends "Continue." keyed `wheel:resumed` ("resumed by you"). The messages queued while held follow in order,
   and `agent-wheel {id, state: free}` goes out.
5. **It lasts:** the hold survives an editor's disconnect and a hub restart (the `Wheel` hold of the session's row,
   `asession` in runtime.db, with the snapshot's tree and the boundary's record); the hub never gives the wheel back on its own. While held the supervisor's rules
   (`silent`, `repeat`, …) and the plan run's `stale` rule pass the session by.

The order logic is pure (`wheel::{take, turn_ended, give}` over the wheel and the session's turn core, under the
session's lock) and is tested in every order of the take, the give, the tool call's end, the agent's answer and a
delivery (`agents::wheel::tests`); the rows are `test/conformance/wheel/*` and the restart is `tests/wheel.rs`
(`--features test-hooks`: its agent is `ratatoskr-mock`, which only a test-hooks hub launches).

## The permissions matrix

`norn::matrix` (`crates/hub/norn/src/matrix/`) is the policy on the wire's vocabulary
(`runstav::methods::matrix`). Rows are the 45 `Action`s (ids such as `agents.start`, `push.main`); columns are
roles (manager, worker, chat), named agents and providers; a cell is `Allow`, `Ask` or `Never` with an optional
limit (`amount` in a `Unit`).

- **Presets:** `preset(Cautious | Balanced | Autonomous)` builds a layer with every action in the three role columns.
  Balanced is the design mockup's table. `JobContainer` is Allow for managers and workers under Balanced and
  Autonomous, Ask under Cautious, Never for chat. A cell has one limit, so Balanced `spend` carries the dollar cap
  (manager $40, worker $10, chat $2); the weekly-limit share is the gateway's budget check, not the cell. The
  browser rows (after `network`): `browser` is Ask in Cautious, Allow for managers and workers in Balanced (Ask for
  chat) and Allow everywhere in Autonomous; `browser.web` is Allow only in Autonomous, Ask otherwise;
  `browser.private` is Ask in every column of every preset. The job and runner controls (after `job.keys`; the user's
  own connection never reaches the gate, an agent's session does, through `holl::runners::controls::gate_control`):
  `job.move` (`jobs move`), `job.force` (`jobs start --force`) and `job.send-mode` (`jobs project send`) are Allow for
  managers and workers under Balanced and Autonomous, Ask under Cautious, Never for chat; `job.urgent` (the `urgent`
  priority of a check, by the request or a stage word; `exec/bump` stays the user's connection's) is Allow for the manager under Balanced and Autonomous, Never for every
  other column and for every column under Cautious, which is what the fixed check of decision D4 said; `runner.switch`
  (this machine's switches) and `runner.bench` (`runner bench` and `unbench`) are Never in every column of every preset,
  as the fixed "user only" checks were. The user changes any of them with the `agents.matrix` setting (a role's cell allows or
  blocks one; a named agent's or a provider's cell only tightens, as for every row). The job's record (`Placement::moved_by`, `forced_by`) and one WARN line of the hub name who
  did it: `user`, or `agent NAME (session SID)`.
- **What is judged:** a permission request is judged with what was reported of the same call (`Session::judged_call`,
  one place for the matrix, the push gate, the grants, the hooks and the card's values): Kimi Code sends no kind and
  no input, DeepSeek Harness the call's id only. Where the two disagree the stricter kind counts, and two different
  commands are both judged. A step of no known kind (`other`, a kind of a later version, none) is judged as a command,
  and in a chat it asks. A report that comes after the request changes nothing: the request was judged with what was
  there.
- **Commands:** `command.run` is a command that is not a plain read (`classify`, `einherjar/src/session/permission.rs`;
  pushes and commits keep their rows). The row comes from the strict reader (`fylgja::rules::row`), so each spelling
  of a commit (`git -C . commit`) and of a push is one, also in a text that is not read. A plain read
  (`fylgja::rules::is_plain_read`) is a command of the table of the plain flags that runs no code of the project; git
  only in a folder that the user trusted. Every preset says Ask for a chat. For a manager and a worker the cell is
  never wider than `code.edit`: `effective` takes the tighter of the two, and a delegation that names `code.edit` only
  gives the same commands (`commands_with_edits`). A session's `exec/start` is still checked as `code.edit`.
- **Combination:** `effective(layers, who)` applies the layers in order (preset, user overrides, project, plan; a
  later layer replaces a cell), then takes the most restrictive of the columns that match the session: `Never >
  Ask > Allow`. A provider or agent column can tighten a role, never widen it. At the same verdict a limit beats
  none and the smaller limit wins; limits in different units do not compare, so the cell becomes Ask with no limit.
  `unsandboxed`, `user.private` and `accept-level.change` are Never whatever a layer says (`always_never`); an action without a cell is
  Never. `browser.private` is capped at Ask (`always_ask`): after the merge an Allow there becomes Ask with its limit
  kept, whichever layer or column said Allow; a Never stays Never.
- **Deciding:** `decide(effective, action, amount)` is the cell's verdict; over the cell's limit it is Ask if
  `spend.over` is not Never, else Never. It applies both caps itself, so a row capped at Ask answers Ask for an
  Allow cell whatever `Effective` it is handed.
- **Narrowing:** `narrow(parent, asked)` returns `asked` only if no cell is wider than the parent's: a verdict at
  least as restrictive and, where the parent has a limit, a limit in the same unit that is no greater (a child with
  no limit, or in another unit, is wider). Otherwise `Widening { action }` names the first offender.
- **Time presets:** `active(base, time_presets, away, minute)` picks the first `Away` preset while the user is away,
  else the first `Between(from, to)` holding at that minute of day (wrapping past midnight), else the base.
- **Acceptance** (the editing model's levels: off, auto when green, full auto). Two rows, both decided here and
  consumed by the stream acceptance code:
  - `stream.accept` (accept a stream's events onto a real branch): Ask for a manager, Never for a worker and a chat,
    at every preset. A user layer may change it like any row.
  - `accept-level.change` (change a task's or an agent's acceptance level): only the user changes a level, so it is
    in `always_never` and Never for every agent column whatever a layer says. An agent asks instead:
    `norn::write::cards::accept_level_card(tx, task, asked_by, level, now)` makes an open `accept-level` card (data
    `{asked_by, level, task}`, ids and the level only; the same open question is the same card). It refuses a level
    other than `off`, `auto-when-green` or `full-auto`, a task or asker that is not a plain id, an agent asking in
    another's name (an agent's or outside agent's tx must name its own actor) and a user's tx. `card_settle` and
    `card_set` refuse any tx but the user's on such a card (the class is the tx's, from the connection), so neither
    an agent, an outside agent nor the hub can answer it. `card_create` refuses the `accept-level` kind, so every such
    card was made by `accept_level_card`. One agent has at most `OPEN_ASKS` (8) open asks; one more is refused until
    the user answers. `card_withdraw` on such a card is the user's, the hub's (the asker's session ended) or the
    asker's own; another agent's or outside agent's tx is refused. The hub's tx may name any agent as the asker (it
    relays the agent it serves). The card changes nothing by itself.
  - Both rows are in `OUTSIDE_NEVER`: an outside agent never accepts and never changes a level.
- **The UI's agent API** (two rows; the tool `work op=ui_call`, `ratatoskr::ui_agent`, [the agent API](ui.md)):
  - `ui.read` gates `ui.panes`, `ui.read`, `ui.subscribe`, `ui.poll` and `ui.unsubscribe`: Ask in every column under
    Cautious; Allow for a manager and a worker (Ask for chat) under Balanced; Allow everywhere under Autonomous.
  - `ui.run` gates `ui.commands` and `ui.run`, the commands of an object that the agent may run: Never under Cautious;
    Ask for a manager and a worker under Balanced; Allow for them under Autonomous; Never for a chat. It is in
    `OUTSIDE_ASK_AT_MOST`: an outside agent gets at most an Ask.
  - A call that the row allows reaches the editor with the grant `*` (every command the editor offers for the object);
    one that it does not is refused with the matrix's reason, or waits on its card.

Tests: `cargo test -p norn matrix` (the Balanced table cell by cell, the browser rows in every preset, the Ask cap
in every layer, combination, overrides, narrowing as a property test and for the browser rows, units, time presets).

### The matrix in the hub (`stjorn/src/matrix_gate.rs`)

`MatrixGate::check(tx, who, action, ctx, now)` is the one door: it builds the layers (the active preset, the
`agents-matrix` setting decoded by `settings/matrix.rs`, the project's layer, the plan's) and answers `Allow`,
`Ask(card)` or `Never(why)`. The preset in force is read at every call, so a switch (or `presence/set`) applies from
the next action. An Ask writes one `matrix` card (`norn::write::cards::matrix_card`); the same open question is the
same card, and `decide` announces it with the `card` event every card sends (`id`, `kind` `matrix`, `title`). The
card's title and data come from the hub's `Facts` (command, paths, diff hash) and ids, never from
agent text. `recheck(card)` runs at execution: a matrix that now says Never refuses whatever the user answered; a
declined card refuses; an open one is still a question. A project's and a plan's override is the `matrix` field of
its entity's data and counts only when the user's tx wrote that field: urdr keeps each top-level data key's writer in
`field_tx` as `data.<key>`, and the gate reads `data.matrix` (an agent's write of the field, or of another data key,
never decides it). `ActionCtx::of_session` fills a session's project and plan from the runner's scope table (a plan
run's, or the one `open_as` derives from the task a session starts on).

**Agents with no lock can only chat.** A session that drgnx holds no lock for, and a session the gate knows nothing
of, gets the chat's cells whatever its role says. The start of a session is the one writer of that fact: it says it
to the gate (`set_cap`) before it reads any cell, and records it in the session's row (`asession.enforced`, which holds
whether the lock is held). A hub that did not start a session reads the row at its own start, before it serves
(`manager::restore_locks`), so a job's socket, a settled card and a queued step of that session are judged as before. A
manager's worker gets its delegation back with it; with no delegation to read it stays chat only. A session with no
row, or a row that says no lock, can only chat until its next start. A worker that ended keeps its delegation with its
session record: an open card, a job or a merge of it is judged by the same cells as before its end, also after a restart
of the hub.

**Grant records (the browser rows).** A matrix card is otherwise one answer to one question, so a retry after a yes
would make a new card. For `browser`, `browser.web` and `browser.private` the user's yes is a `grant` entity of
access `matrix` (`norn::grants::create_matrix`; [store.md](store.md), "Grants"), with a scope: once (the session,
`expires` now + `agents-browser-once-window`), the session (no expiry) or the plan (`who: {plan: ID}`, every session
of that plan). When the verdict is Ask, `check` and `recheck` read the active grants for the session or its plan
(`matrix_grants_for`) and answer Allow, with no card, when one covers the hub's facts: for `browser` any grant; for
`browser.web` one with no host or with `facts.host`; for `browser.private` one whose target is exactly
`facts.target` (the web proxy matches CIDR and all-private grants itself). `Facts.host` and `Facts.target` are the
web proxy's, never an agent's. A Never verdict ignores every grant, and `browser.private` stays capped at Ask, so its
grants are the only way it is ever allowed. `recheck` reads the card's own facts back from its data.

**Browser cards.** The card of a browser row lists its answers in its data (`choices: [{id, label}]`, also in the
`card` event with `body`), with `once_window` (the setting's seconds when the card was made). Its title is the hub's
(`matrix_gate::card_title`): the session id and, for `browser.web`, the first host; for `browser.private` the target,
`Facts.addr` (the pinned address) and the class of `Facts.class` (the web policy's `Class` in snake case).
- The ids: `once`, `session`, `plan` (only when the card's ctx has a plan) and `refuse`. A `browser.private` card whose
  target is a LAN or ULA literal (`cidr_of`) adds `session/cidr`, `plan/cidr`, `session/all-private` and
  `plan/all-private`. A name, `host.drgnx.internal`, CGNAT and link-local get the one target only.
- `cards/settle` on such a card (`graph::settle_browser`): `allow` is read as `once` and `deny` as `refuse`; any id
  the card does not list is `invalid-params` at `choice`, and the card stays open. An allow writes the grant in the
  same user tx (`who` from the scope; `expires` now + `once_window` for once; for `browser.web` a once names the
  card's `facts.host`, the others no host; for `browser.private` the target is `facts.target`, `Cidr {the /24 or
  /64, the target's port}` or `"all_private"`, in `gleipnir::net::policy::PrivateTarget`'s wire form). `refuse`
  writes no grant and sets `refused: true` in the card's data, which the web proxy reads so the session gets no more
  cards. The session gets a message either way.
- `recheck` of a settled browser card allows while the grant it wrote (`grant.card`) is live, so a once ends with its
  window.
- `Facts.target` is that wire form for one target, `{"host_port": "H:P"}` with the name or literal as asked, so a
  grant for exactly that target matches it by equal JSON.

`effective_for(conn, who, ctx, now)` is what a session may do now; the permission seam, the brief and the launch
plan all call it. A worker a manager started gets `meet` (the cellwise tighter) of its own cells from every layer, its
`Delegation` and the manager's own cells read again at that moment. `delegate` records the delegation (no wider than
the manager's own, `narrow`) before the worker starts; a move copies it to the new session id before the new session
starts; `restore_delegation` reads it back (`runtime.db`, with the manager's columns, project and plan); the session's
end drops it. The grant lives in the hub, not as a `grant` entity (the guard makes grants the user's). A session's
Ask holds the agent's request under the card's id: `agents/permission` settles the card, `cards/settle` (from the
Work space) releases the request, and either way `recheck` decides. A manager's Ask carries the call's facts (the tool
and its arguments, with their hash), and the manager's pending answer is keyed on them. The weekly-share check on a
subscription is the budget gate's (Task 20), not the matrix's.
Methods: `matrix/get`, `matrix/check` (no card), `presence/set`.

**Outside agents.** A ctx whose session is `ext:…` (`matrix_gate::is_outside`; only `outside::who_for` builds one,
from an attached, bound bridge) is an outside agent's. `effective_for` gives it:
- with no role (unbound): Never at every action, whatever any layer says;
- else its role's and its kind's (`ext:KIND`) cells from every layer, as for a session (an agent column only
  tightens), then `norn::matrix::outside_effective`: every row of `OUTSIDE_NEVER` (task done, the pushes and merge,
  starting or steering agents, spending, containers and keys, machines, `settings.change`, the job and runner controls,
  the two rows no one gets, and the two acceptance rows) is Never, and on a record it did not create (`ActionCtx.own_record` false) each row of `OUTSIDE_ASK_AT_MOST`
  (`graph.change`) is at most Ask. `matrix/get` shows both lists as `outside: {never, ask_at_most}`, read from these
  same constants.
No delegation is ever read for it. An Ask's card keeps `own_record` in its data, and `recheck` reads it back, so the
cap holds at execution. The plan and record writes check the scope first, then `graph.change` (`effects::may_change`
with the write's own-record answer), then `task.done` for a status of done or an approval (Never for an outside
agent).

**An outside agent's change, asked and answered.** Its `graph.change` carries the call itself (`ActionCtx.change`,
`norn::grants::Change`: the method — `plans/write`, `records/write` or `work op=decide` —, the record id or a new
record's path, and the SHA-1 of the call's arguments as JSON). Its card's data holds `change` and `once_window`, and
its title is `ID wants METHOD on RECORD`; so another call is another card.
- `cards/settle` `allow` on such a card (`graph::settle_change`, the user's tx: the guard refuses a grant from anyone
  else) writes a change grant (`grants::create_matrix_change`: access `matrix`, `who` the agent's session, `what`
  `{matrix: "graph.change", change}`, `card`, `expires` now + `once_window`) and messages the agent to make the same
  call again. Any other choice writes no grant and messages it that the call is refused.
- `check` with the verdict Ask looks for a live change grant of the session naming the same change whose card is not
  spent (`matrix_gate::change_grant`); it spends the card in the same tx (`cards::matrix_card_spend` sets
  `data.spent` to the tx) and allows. A second call, another change, or one after the window makes a new card.
- Before a new card, `check` looks for a settled card with the same data (less `once_window`) the user did not allow
  whose `settled_at` + its `once_window` is still ahead (`cards::matrix_card_declined`): the call is then Never (`the
  user refused this change (card N)`), with no card. A no lasts that window, as a yes does; after it the same call
  makes a new card (the way back from a mistaken no).
- Only the user's `cards/settle` answers such a card (the method is user-class; `settle_with` refuses any other
  caller too, so no agent can refuse another's change).
- A Never verdict (a cap, a cell) is decided before any grant, so a yes never opens one. The card is spent when the
  gate allows, even when a later check of the same write (`task.done`) refuses it.

### Plan runs: git, the merge gate, trial merges (`stjorn/src/runner/git.rs`)

`HubGit` is the hub's `RunGit`. Every git call is async with a deadline and none runs on the runner's tick.

- **Trees.** Worktree mode: `git worktree add -b job/<run>-<task>` under `<root>/<run>/<task>`. Snapshot mode (the
  product's): one bare seed per run and base (`<root>/<run>.seed-<base>.git`), which fetches the base commit only, copied
  (reflink where the filesystem can) into the task's `.git`; the task's work comes back as a bundle (`<task>.bundle`).
  A task's tree holds the history of its base and nothing else of the user's repository: no other branch, tag, stash,
  reflog, remote or loose object, since its agent reads all of its `.git`. A base given by a branch name keeps that one
  name. One seed or store operation at a time (a run's tasks start together). A manager worker's tree that is made again
  after a restart reads its base in the run's store (`<root>/<run>.git`, all branches, the hub's alone), fetched first,
  with the tree's objects lent to it; no git runs in the tree. Whether a snapshot tree's
  branch is there and where its tip is are read from its ref files (`.git/refs/heads/…`, `.git/packed-refs`), which
  the agent writes, as `eitri::read_regular` reads (`runner::git::agent_text`): no link followed below the task folder,
  a FIFO or device refused without blocking, 64 MiB at most; anything else counts as no ref.
- **The gate reads the trusted repository only** (never a task folder). A snapshot bundle is first imported: `git bundle verify`, `fetch` with
  `fetch.fsckObjects`/`transfer.fsckObjects`, a branch that descends from the task's base, and the ref written
  compare-and-swap. The changed set is `git diff --raw -z` of base..tip; each path's diff hash covers its mode, blob ids
  and status, so a mark made before the tip moved does not count.
- **Verdicts.** Paths under the lock's protected list (`.claude`, `.codex`, `.gemini`, `.envrc`, `.git/hooks`,
  `mise.toml`) are refused (`Never`). Files not all accepted against the current diff hash wait (`Never` with the
  count). `.github/`, `Makefile*`, `build.rs`, `*.sh`, a cargo configuration (`.cargo/config.toml`, `.cargo/config`,
  at any depth, and a `.cargo` folder or link), a toolchain file (`rust-toolchain.toml`, `rust-toolchain`, at any
  depth), the job pack and the project's presets
  (`vordr::jobs::holds_commands`) ask as `code.ci-config` (a card under Balanced): one judge,
  `runner::git::is_ci_or_build`, for this gate, `tx commit` and a paired chat. Otherwise
  `Allow`. The tip checked is remembered; `HubGit::merge` merges exactly that tip with `merge --no-ff` and refuses a
  branch that moved since the check; a conflict is aborted and listed.
- **Trial merges** (`trial_merge`) merge the branches in order into a scratch worktree (hooks off) and list the
  conflicting paths; the scratch worktree is removed.
- **Touched-folder ledger.** `op` rows (`kind = 'touched'`) in `runtime.db` record the folders a sandboxed agent worked
  in. Plain git is refused there (`folder_git`, `write_bundle`) and runs only inside the sandbox; the rows survive a restart.

## Tests

The store, the tools, delivery and the runner are tested in Rust and by the conformance rows against a real hub
(`test/conformance/{coord,mcp,messages,delivery,agents,…}`, [runtime.md](runtime.md)). The mock agent's `coord TOOL JSON` prompt calls a tool of the server it was given;
`[drgnx task ID]` does a task, `[drgnx review ID]` reviews one (`MOCK_ACP_VERDICT=fail`), `MOCK_ACP_RATE_LIMIT` answers
every prompt with a 429.

The Rust tools: `crates/hub/norn/tests/tools.rs` (identity names refused on every tool, `user` never an
identity, no identity reads only, outside agents kept off the job tools, the report limit and its card, path rules,
`hello`'s cwd, a planted git hook and fsmonitor that never run, and the frozen cases replayed)
and the unit tests of `verk::{identity, guard, report}`.
