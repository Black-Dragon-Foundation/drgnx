# Agents outside drgnx

Claude Code, Codex, Zed's agent or any other agent that speaks MCP can join drgnx's work from its own terminal or
editor. It connects to the hub with

```sh
<checkout>/bin/drgnx coord mcp --kind KIND
```

in its MCP configuration (KIND is a short lower-case name: `claude`, `codex`, `zed`…). Started in a project folder, it
gets an identity of its own (`ext:KIND:…`) and the reporting ops of `work`: `hello`, `op=report_edit`, `op=report_test`,
`ask`, `note`, the messages and the read ops. Everything it reports shows up in the Work space.

An agent and its helpers share that connection. With Claude Code's hooks (`drgnx agents setup`), the hub gives each of
them an id of its own. `work op=agents` shows each that runs now: its name (the one `op=hello` says, else its type and a
number), its id, the agent that started it, and its outside names. The id changes nothing about what an agent may do
([develop/agent-tools.md](../develop/agent-tools.md), "Which agent makes a call").

## Letting it work on plans and records

Out of the box an outside agent reads, reports and asks; it does not change your plans, specs or decision records.
You let it by binding its kind to a role in one project:

```sh
drgnx outside bind --kind claude --root ~/src/myproject --role worker
drgnx outside list
drgnx outside unbind binding:claude-0123456789ab
```

- `--root` is any folder of the project; drgnx binds the project's top-level (for a linked worktree, its main
  repository), so the binding covers every worktree of it. Your home folder, `/` and a folder outside any git
  repository cannot be bound.
- `--role` is a column of the permissions matrix: `worker` (the usual choice), `manager` or `chat`. A chat changes no
  record of the project: it reads, reports, asks and sends messages, and every tool that changes a record refuses it
  with that reason.
- `--kind any` binds every outside agent of the project, whatever kind its bridge says (`drgnx outside bind --kind
  any --root DIR --role worker`; its id is `binding:any-…`). A binding for one kind wins over the `any` binding of the
  same project for that kind. No bridge has the kind `any`.
- A binding is yours alone: no agent can write one, and one an agent's change touched no longer counts.
- An unbind applies at the agent's next call; it does not need to restart.
- `--json` prints the answer as JSON.
- When a registered project's folder is around the repository (a folder of plans with the repository in it), the bind
  also lets the repository's agents read that folder's plans and records, and says so. It is a read grant: they write
  only to their own project, they see no other repository in the folder, and you can revoke it (`work op=grants` shows
  it).

A bound agent also gets the `work` ops `plan`, `op=plan_write`, `records`, `op=records_write`, and `decide` for
proposals. It works in its own project only, and it follows the matrix like drgnx's own agents, with limits of its own:

- Its own plans and records it changes as its role allows. Changing one it did not create (yours, or another agent's)
  asks you first: a card in the Work space ("ext:claude:… wants plans/write on plan:…"), and nothing is written until
  you answer. Your yes lets that exact call through once: the agent is told, makes the same call again within the
  card's window (10 minutes by default, `agents-browser-once-window`) and it lands. A call with other arguments is
  another change and asks again; so does the same call after the window or after it went through once. Your no
  refuses that call for the same window, so a no given by mistake is undone by waiting: after the window the
  agent's retry makes a new card you can answer again.
- Marking a task done, approving a record, pushing, merging, starting or steering agents, spending, changing a setting
  and the debugger's probes are an Ask for it at most (a card), whatever the matrix says for its role: an Allow in any
  layer reads as an Ask, and a Never stays a Never. Only the acceptance level and the rows no agent gets stay Never.
  It claims a task of the tracker with `work op=task_claim` with no card, and `work op=task_complete` puts
  the task into review: you close it. `work op=job_claim` is for a job's task (`JOB#N`): it asks, like any change to a
  task it did not make, and is refused while a task of the same wave that is claimed or dispatched owns a path it owns.
- A commit through the hub (`tx commit`) of a CI or build file, a cargo configuration (`.cargo/config.toml`), a toolchain
  file (`rust-toolchain.toml`, `rust-toolchain`), the job pack or a preset (`.drgnx/jobs.toml`,
  `.drgnx/presets/NAME.toml`) asks `code.ci-config`, a card under Balanced (see
  [the workbench](workbench.md), "What the hub does not write for an agent").
- Every tier also has one tool that the bridge answers itself, from the hub's control socket: `hub`, with the ops `status` (each
  beat's age and state, the queue, the sessions, the open files) and `stacks` (one dump of the hub's threads, with
  its path). They answer when the hub is stalled or restarting. Both only read.
- The entry that `agents setup` writes (Claude, opencode, Zed) has `--tier full`; an agent that you configure by hand
  has the tier you give it.
- A bridge started with `--tier core|process|full` serves fewer or more tools (`process` is the default): `core` is
  the reads, notes, reports and task tools, `process` adds the plans, records, queue, memory and the process loop, and
  `full` adds the debugger's seven ops (`debug op=read`, `debug op=probe`, `debug op=fork`, `debug op=live`,
  `debug op=hypothesis`, `debug op=fix`, `debug op=start`) and the two record-conflict tools. A debugger call goes through the matrix as the agent's `ext:` id: a
  read is as the matrix says for its role, a probe, a fork or a live step is an Ask at most (a card). A debugger call
changes no record of the project, so a chat may make one too (the partner agent of your own debug session); the
matrix's `debug.*` cells decide. The debugger's
  tools follow the same rule as a hub session's: a `full` bridge gets them only when its project has something to debug
  (a `.vscode/launch.json` in its folder or a folder above, a live debug session or a recorded run). If the project
  begins to debug while the bridge is connected, the hub adds them and tells the client (`tools/list_changed`). A client
  that does not read that message gets them when its bridge connects again. The conflict tools need no condition.
- Some tools of the agents drgnx runs stay theirs, each for a reason: the job tools (`job_start` and the other three: a
  job ends the agent's turn and wakes the session with its result, and runs in the session's own worktree; an outside
  agent has its shell and `drgnx jobs`), `report_submit` (it ends a job's task: report with `work op=report_edit` and
  `work op=report_test`), `procedure_get` (the rule pack of a job), `extensions_suggest` (its card goes when the suggesting
  session ends), `huddle_reply` and `comment_reply` (the hub can tell a huddle or a comment only to a session it
  runs), the manager tools and the pair tools (they work through a hub session's children and its editor port).
  The tool table below names them (tier `hub`), and a test keeps a hub session's list equal to an outside agent's
  `full` list plus these.
- It never changes a setting by itself. Its `work op=setting_change` makes a card ("ext:claude:… asks to set fill-column to
  100") with the setting, the old and new value, the scope and its reason; nothing changes until you answer with
  `drgnx card settle CARD once` (the change goes to the editor as the agent's, which you can undo) or `refuse`.
  Every change asks again: no grant of yours lets one through without a card. Security settings (the deny-list) are
  refused outright, with no card.
- Only an agent you bound as `manager` records your decisions (`work op=decide` with `origin: needs-user` and your
  words quoted as a source); they stay proposed until you accept them, and each becomes a file under
  `docs/decisions/<repo>/` that search finds.
- It never runs drgnx jobs: you start those, and drgnx's own agents run them.
- Its decisions are always proposals, and each names where it comes from.
- It reads the merge queue with `queue op=read`; only an agent you bound as `manager` changes it with `queue op=write` (add
  a merge of a repository, its home folder's unless it names `repo`; order, gating, ready with a green run on the
  merge's head, refuse with a reason). You see and change the same queue with
  `drgnx queue list|add [--repo DIR]|order|refuse`. A merge queued again after it landed is a new one; a merge
  whose branch is gone, whose target is not one of `work.integration-branches`, or that waits a day after its gate
  is refused, with the reason shown. These branches are the ones of the merge's own project, so a team's settings file in
  that repository counts; when it cannot be read, the merge is not added and the answer says why. drgnx marks a merge landed itself when its head is in one of
  `work.integration-branches`, and a task waiting for it (`work op=task_link args={src, kind: "blocks", dst, wait: "landed"}`) becomes ready;
  the manager and the waiting task's assignee are told. No agent is started by it.
- It keeps its lane of a plan with `lane op=write` (its branch, worktree and base; its current task, next step, last run
  and waits) and reads the lanes with `lane op=read`: `lane op=read plan=PLAN` lists them, `lane op=read lane=LANE` answers
  the lane's resume brief, everything an agent picking the lane up needs first. drgnx keeps each lane's head and
  uncommitted count current itself. You see the same with `drgnx lane list|brief`.
- It reads the flake register with `lane op=flake`: the tests that failed where their branch changed nothing. You own
  and fix them with `drgnx flake own|fixed`, or end one with `drgnx flake wontfix TEST REASON`. A fix is
  proved only by passing runs whose tree has the fix commit.
- `work op=graph_overlap start=A end=B` forecasts where two plans, lanes or branches (`branch:NAME`, with `path` the
  repository) will collide: the paths both touch, now or in tasks to come, each `trivial` or a `conflict`.
- An adopted plan or spec file is a mirror of its records: drgnx's own agents get their file write refused with the
  tools to use (`work op=task_update`, `work op=plan_write`, `work op=records_write`). An outside agent's shell command that changes a mirror
  is held with its bytes (its harness hook claims the file before the command and releases it after), so the file is
  never rendered over until you answer.
- Every change it makes is its own entry in the history, so `drgnx graph revert --tx N` undoes it.

An agent can ask what the grants you made let it do: its tool `work op=grants` lists the active grants that apply to it (its
kind's, any outside agent's, its project's) and no one else's; `drgnx graph grants show WHO` shows you the same set for
an agent (`--project P` and `--profile NAME` add the project and profile it works under).

Lists the agent reads (`work op=task_find`, `task_ready`, `task_mine` and the `work op=graph_*` ops) come back as a one-line header ("3 tasks (rows
in the structured result)") and the rows in the tool's structured result, so each row costs the agent's context once.
Resource links to the entities are sent only when the agent asks for them with `links: true`.

When a bound tool is refused, the answer says why and what to do instead; an unbound agent is told the
`drgnx outside bind` command to ask you for.

### The tool table

Each tool of the hub has one row: its tier (`core`, `process` and `full` each add to the one before; `hub` is a tool
only drgnx's own sessions get) and who may call it for an effect. The role is read again at every call, before the
tool runs, and the permissions matrix still decides after that: a role never lets through what the matrix refuses.
The role changes what a call may do. It changes which tools the agent sees in one case: the manager's nine tools (the
`hub` rows with the rule `manager` below) are listed to a bridge bound as a manager while the setting
`agents.outside-manager` is on, and to no other bridge.

The agent does not see one tool per row. The bridge lists a few tools that take `{op, args}`: `code`, `work`, `memory`
and `tools` (and the bridge's own `hub`, with the ops `status`, `stacks` and `help`). `work op=plan_write` runs the row of that name; an op of
a higher tier than the bridge's is refused with its tier. The rare tools (`queue`, `lane`, `debug` and `conflict`) are
not listed at first: `tools op=load args={tool: "queue"}` lists one, and the server tells the client that the tool list
changed. `op=help` of each tool (`work`, `memory`, `code`, `change`, `tx`, `hub` and the rare ones) lists its ops,
whether each reads or writes, and its arguments with their types; `*` marks a required one. `op=help args={op}` of
the same tool gives that one op's line. `tools op=help args={tool, op}` shows one op's full argument schema. The first
column below is the body's name; the agent names the row as `tool op=OP`.

`code`, `change` and `tx` are loaded at the start of a session: the list marks them `anthropic/alwaysLoad`, so Claude
Code does not search for them first. To turn that off, set `alwaysLoad` to `false` on the server's entry in the
agent's settings. A `limit` over the maximum of an op of `code` gives the maximum, and the answer says so.

A tool that only reads says so in the list (`readOnlyHint`). A refusal or a failure is a tool error, with its code, the
argument's path when it is about one, and the message in `_meta["dev.drgnx/error"]`. A key that an op does not take is
refused with the keys that it takes. The code says what the agent does next:

| Code | Do this |
|---|---|
| `invalid-arguments` | repair the arguments, then call again |
| `not-found` | what you named does not exist: look it up again |
| `conflict` | it changed meanwhile: read it again, then decide |
| `needs-user` | ask the user for what the message names |
| `retry` | call again after what the message names |
| `refused` | do not repeat the call; the message says what to do instead |
| `failed` | a fault of the hub, which logged it |

An op that only reads gives no `conflict`.

- `-`: it only reads; every caller that has the tool may call it.
- `any`: every caller, an unbound one too (a report, a question, a message).
- `bound`: an agent you bound, in any role.
- `bound, not chat`: an agent you bound as `worker` or `manager`.
- `manager`: an agent you bound as `manager` only.

The setting `work.loop-records-need-manager` (default off) makes the rows `dispatch` and `work op=ruling` the manager's:
with it on, a worker's call is refused and names the manager's bind command. Each row is one op of a served tool
(`work`, `memory`, `queue`, `lane`, `debug`, `conflict`); a bridge of a lower tier that calls an op of a higher tier
gets an error that names the op and its tier.

<!-- tool table -->
| Tool | Tier | Writes | Why |
|---|---|---|---|
| `code` | core | - | op `search`: ranked answers from the index |
| `code` | core | - | op `files`: file names ranked for words |
| `code` | core | - | op `symbols`: where a name is defined |
| `code` | core | - | op `outline`: a file's definitions |
| `code` | core | - | op `read`: a range of a file, with its handle; what the session was sent before is not sent again |
| `code` | core | - | op `map`: the project's map |
| `code` | core | - | op `usages`: where a name is used |
| `code` | core | - | op `commits`: the project's history |
| `code` | core | - | op `commit`: one commit |
| `code` | core | - | op `index`: the indexes and their state |
| `code` | core | - | op `status`: one index's state and what lags |
| `code` | core | - | op `why`: why a file is or is not indexed |
| `code` | core | - | op `at`: the definition around a line |
| `code` | core | - | op `bases`: the bases of the branch scope |
| `code` | core | - | op `searches`: the recent and saved searches |
| `code` | core | - | op `type`: the type of a name |
| `change` | core | bound, not chat | op `edit`: changes by handle go into the caller's overlay, never to the disk; a chat changes no file |
| `change` | core | bound, not chat | op `patch`: a patch becomes changes by handle in the overlay; a chat changes no file |
| `change` | core | bound, not chat | op `replace`: replaces in the named places in the caller's overlay; a chat changes no file |
| `change` | core | bound, not chat | op `rename`: renames a definition and its proven uses in the caller's overlay; a chat changes no file |
| `change` | core | bound, not chat | op `imports`: adds, removes and prunes `use` items in the caller's overlay; a chat changes no file |
| `change` | core | bound, not chat | op `signature`: edits a function's parameters and its proven calls in the caller's overlay; a chat changes no file. `move`, and `add` before another parameter, change the order in which the arguments are evaluated; the answer names each removed argument that can do something |
| `change` | core | bound, not chat | op `move`: moves an item to another file of its crate, with its imports and proven uses; a chat changes no file |
| `tx` | core | - | op `check`: the parse errors and other problems, and the token; no compiler; the overlay is not changed. `paths`: only these files. The agents of one session share one overlay, so each passes its own files |
| `tx` | core | bound, not chat | op `commit`: writes the files of the token to the disk; the other files stay in the overlay |
| `tx` | core | bound, not chat | op `discard`: ends the caller's overlay and drops its texts; with `paths`, only these files |
| `tx` | core | bound, not chat | op `rebase`: applies the overlay again on the disk's text now |
| `tx` | core | - | op `status`: the overlay's state and files |
| `hello` | core | - | registers the caller and reads its brief |
| `list_agents` | core | - | every agent sees who works |
| `read_inbox` | core | - | the caller's own messages |
| `ack` | core | - | marks the caller's own inbox only |
| `read_decisions` | core | - | the decisions that touch the work |
| `task_status` | core | - | a task's state |
| `work_status` | core | - | the plans and their progress |
| `task_read` | core | - | the tracker's tasks: op `task_get` |
| `task_read` | core | - | the tracker's tasks: op `task_find` |
| `task_read` | core | - | the tracker's tasks: op `task_ready` |
| `task_read` | core | - | the tracker's tasks: op `task_mine` |
| `graph_read` | core | - | the work graph: op `graph_neighbors` |
| `graph_read` | core | - | the work graph: op `graph_path` |
| `graph_read` | core | - | the work graph: op `graph_history` |
| `graph_read` | core | - | the work graph: op `graph_who_touched` |
| `graph_read` | core | - | the work graph: op `graph_overlap` |
| `my_grants` | core | - | the caller's own grants |
| `settings_get` | core | - | the settings in force |
| `report_edit` | core | any | a claim about the caller's own work; the rate guard limits it |
| `report_test` | core | any | a claim about the caller's own run; the rate guard limits it |
| `ask_user` | core | any | asking changes no record |
| `send_message` | core | any | telling changes no record |
| `escalate` | core | any | telling changes no record |
| `note_add` | core | any | a note is the caller's own words |
| `access_request` | core | any | asks the user for a grant: a card, never a change |
| `settings_change` | core | bound | always a card; the deny-list is refused outright |
| `ui_call` | core | bound | read and run the editor's UI |
| `task_write` | core | bound, not chat | a task change is graph.change: op `task_create` |
| `task_write` | core | bound, not chat | a task change is graph.change: op `task_update` |
| `task_write` | core | bound, not chat | a task change is graph.change: op `task_claim` |
| `task_write` | core | bound, not chat | a task change is graph.change: op `task_heartbeat` |
| `task_write` | core | bound, not chat | a task change is graph.change: op `task_release` |
| `task_write` | core | bound, not chat | a task change is graph.change: op `task_handoff` |
| `task_write` | core | bound, not chat | a task change is graph.change: op `task_reassign` |
| `task_write` | core | bound, not chat | a task change is graph.change: op `task_split` |
| `task_write` | core | bound, not chat | a task change is graph.change: op `task_complete` |
| `task_write` | core | bound, not chat | a task change is graph.change: op `task_link` |
| `task_write` | core | bound, not chat | a task change is graph.change: op `task_unlink` |
| `task_write` | core | bound, not chat | a task change is graph.change: op `task_label` |
| `task_write` | core | bound, not chat | a task change is graph.change: op `task_move` |
| `claim_task` | core | bound, not chat | graph.change, and the claim overlap check |
| `update_task` | core | bound, not chat | graph.change |
| `complete_task` | core | bound, not chat | task.done is an ask at most: a card |
| `record_decision` | core | bound, not chat | a proposal; only a manager records the user's words |
| `plan_read` | process | - | the plans of the caller's project |
| `plan_write` | process | bound, not chat | graph.change; another's plan is an ask |
| `records_read` | process | - | the records of the caller's project |
| `records_write` | process | bound, not chat | graph.change; another's record is an ask |
| `queue_read` | process | - | the merge queue is shared work state |
| `queue_write` | process | manager | the queue's order is the manager's |
| `lane_read` | process | - | resume briefs |
| `lane_write` | process | bound, not chat | a lane is the caller's own branch state |
| `flake_read` | process | - | the flake register |
| `memory_write` | process | bound, not chat | a record of the project's memory |
| `memory_forget` | process | bound, not chat | a record of the project's memory |
| `memory_read` | process | - | recall |
| `recap_write` | process | bound, not chat | a record of the project's memory |
| `dead_end_add` | process | bound, not chat | a record of the project's memory |
| `entity_write` | process | bound, not chat | a record of the project's memory |
| `memory_recall` | process | - | recall in layers |
| `research_recall` | process | - | recall in layers |
| `why` | process | - | why a record is what it is |
| `source_add` | process | bound, not chat | a record of the project's research |
| `research_write` | process | bound, not chat | a record of the project's research |
| `finding_add` | process | bound, not chat | a record of the project's research |
| `work_next` | process | - | the next step of the loop |
| `dispatch` | process | bound, not chat | the loop as records; a stage moves only through its owner |
| `impl_report` | process | bound, not chat | the loop as records |
| `review_finding_add` | process | bound, not chat | the loop as records |
| `review_done` | process | bound, not chat | the loop as records |
| `ruling_add` | process | bound, not chat | the loop as records |
| `debug_read` | full | - | listed only where there is something to debug |
| `debug_probe` | full | bound | an ask at most: a card |
| `debug_fork` | full | bound | an ask at most: a card |
| `debug_live` | full | bound | an ask at most: a card |
| `debug_hypothesis` | full | bound | an ask at most: a card |
| `debug_fix` | full | bound | an ask at most: a card |
| `debug_start` | full | bound | an ask at most: a card |
| `record_conflict_read` | full | - | a conflicted record's two texts |
| `record_conflict_resolve` | full | bound, not chat | graph.change on another's record is an ask |
| `job_start` | hub | any | a job ends the session's turn and wakes it with the result |
| `job_result` | hub | any | a job of a hub session |
| `job_log` | hub | any | a job of a hub session |
| `job_stop` | hub | any | a job of a hub session |
| `report_submit` | hub | any | it ends a job's task |
| `procedure_get` | hub | - | the rule pack frozen with a job |
| `extensions_suggest` | hub | any | its card ends with the suggesting session |
| `huddle_reply` | hub | any | the hub opens huddles between sessions it runs |
| `comment_reply` | hub | any | the hub steers a comment to the session that wrote the record |
| `agent_start` | hub | manager | a bound manager owns hub-run workers (setting agents.outside-manager) |
| `agent_message` | hub | manager | a bound manager owns hub-run workers (setting agents.outside-manager) |
| `agent_pause` | hub | manager | a bound manager owns hub-run workers (setting agents.outside-manager) |
| `agent_stop` | hub | manager | a bound manager owns hub-run workers (setting agents.outside-manager) |
| `agent_move` | hub | manager | a bound manager owns hub-run workers (setting agents.outside-manager) |
| `report_read` | hub | manager | a bound manager reads its workers' reports (setting agents.outside-manager) |
| `transcript_slice` | hub | manager | a bound manager reads its workers' transcripts (setting agents.outside-manager) |
| `trial_merge` | hub | manager | merges go to the manager's own branch (setting agents.outside-manager) |
| `merge` | hub | manager | merges go to the manager's own branch (setting agents.outside-manager) |
| `read_file` | hub | - | a pair chat reads through its session's editor port |
| `edit_file` | hub | any | a pair chat writes through its session's editor port |
| `write_file` | hub | any | a pair chat writes through its session's editor port |
<!-- end tool table -->

## An outside manager

An agent you bound as `manager` can start and steer hub-run workers with the manager tools (`agent_start`,
`agent_message`, `agent_pause`, `agent_stop`, `agent_move`, `report_read`, `transcript_slice`, `trial_merge` and
`merge`). It is on by default; the setting `agents.outside-manager` (yours only) turns it off. The nine tools are listed
only to a bridge bound as a manager while the setting is on; when you change the binding's role or the setting, the
bridge is told that its tool list changed. A call of one of them from another bridge is refused: "… is for an outside
agent bound as a manager, while the setting agents.outside-manager is on".

- The workers' parent is the binding, not the agent's process. Their merges go to the branch `job/` and the binding id
  with `:` changed to `-`, never to `main`.
- When the manager's process ends (or is gone when the hub starts), its workers stop: the hub stops a worker whose
  parent is a binding when no live agent process of that kind serves it. A worker of a hub manager session is not
  stopped by this.
- `agents.start` is an ask at most for an outside agent: the first `agent_start` makes a card, and the call that follows
  your answer starts the worker.
- What the workers spend comes out of the project's budget, not out of a session's.
- The hub cannot start an outside agent's turn, so there is no wake. What changed since the manager's last look (reports,
  cards, job ends, task changes) is in the answer of `work op=inbox`, once, when the manager asks.

## Answering and closing from a terminal

What an agent asks, and the closing of work, is yours; these commands do it without the editor. Each one calls the
hub's own method, so the checks are the hub's. `--json` prints the answer as JSON; exit 0 means it did what you asked.

```sh
drgnx card list --open                 # what waits for you: questions, access requests, changes
drgnx card settle 12 allow             # answer card 12 (the choices are the card's own)
drgnx decision accept 3                # accept decision 3, which an agent only proposed: it becomes current
drgnx message send agent:s-3 "go on"   # write to an agent as yourself
drgnx message reply 41 "use the new API"   # answer a question message: it goes to the asker
drgnx task list --status open --label docs   # tracker tasks by words (--query), status, assignee, labels, project; --cursor N for the next page
drgnx task ready --project aa          # the tasks nothing blocks and nobody holds, by priority then age
drgnx task show task:aa-00001 [--history]   # one task: its fields, links and notes (and every version)
drgnx task status task:aa-00001 done   # set a task's status (a status the tracker knows)
drgnx task approve task:aa-00001 plan  # approve a task's spec or plan: only you can; the task moves on by itself
drgnx plan status plan:aa-00002 3 done # set a task of a plan; done also ticks its steps in the file
drgnx records status                   # the record files and their conflicts
drgnx records conflict spec:aa-00004   # a conflicted record: the file's text and the graph's
drgnx records resolve spec:aa-00004 --keep file   # keep the file's text (or `graph`: write the graph's back)
drgnx records adopt docs/plans/x.md --dry-run   # adopt a plan, spec or decision as a mirror of its records (once)
drgnx records mirrors                  # the mirrors and their states: edit them by hand; agents change the records by tools
drgnx records release --agent ID       # end every claim an agent's session still holds (its hook does this at the end)
drgnx graph settings only-user-closes on          # "only I close my tasks" (no argument shows it)
```

- Write grants: with none, an outside agent has exactly the rights above. You can give one more, as narrow as you like:
  who (`agent:ID`, `kind:claude`, `any-outside`), where (a project, `plan:ID` or `task:ID` and everything under it), what
  (`create`, `update.title|body|acceptance|priority|labels`, `status.<status>` with `status.done` its own right,
  `note`, `link`, `split`, `claim`) and until when. `parked` is yours alone and cannot be granted. Every change is a
  user entry in the history, and an outside agent can never make or edit one.

  ```sh
  drgnx graph grants grant --who kind:claude --where plan:aa-00002 --what note --what status.done --until 7d
  drgnx graph grants edit grant:xxxxxxxx --what note,claim --until none   # new operations; `none` removes the expiry
  drgnx graph grants list [--who W] [--json]      drgnx graph grants revoke grant:xxxxxxxx
  drgnx graph grants show ext:claude:4242-ab      # the active grants that apply to one agent
  ```

  A revoke or an expiry takes effect on the agent's next write. While "only I close my tasks" is on, `status.done`
  grants do nothing (the agent proposes the close, as before). Outside agents read their own grants.
- A card settles once; settling one that is not open says so and exits 1. An agent's change card (it wants to write a
  record that is not its own, or a file that a rule guards) is answered here too: only `allow` lets the change through,
  and every other word, `yes` also, refuses it. After `allow` the agent makes the same call again, within the card's
  time.
- A task that comes from a plan file (imported or scanned) changes only through `plan status`, which writes the file's
  ticks as well; `task status` tells you which file it comes from.
- A task changed by someone since `task status` read it is refused with a conflict: run it again.
- A task of the process loop rests in its brainstorm, spec or plan stage until you approve: `task approve ID spec`
  lets a design task go from brainstorm through spec to its plan, and `task approve ID plan` lets it go to its build.
  The stages that the hub's own runs decide (a bugfix's debug, a final review) move on by themselves when the run is
  recorded. No agent can approve: the call is refused also when a program that an agent started makes it, so run it in
  your own terminal ([commands with `!`](#commands-with--in-claude-code)).
- `task approve PLAN plan`, with a plan's id, approves each open step of the plan as its text is now. A step that is
  added or changed later needs your yes again. A task that only holds other tasks, with no test of its own, ends when
  they are done.
- `graph forget` retires what files that moved or were deleted still hold in the store (see `docs/develop/records.md`).

## Commands with ! in Claude Code

When you type a command with `!` in Claude Code, drgnx sees a command that Claude Code started: it cannot see who
typed it. So the command is a program of the agent, as each command that the agent runs is. `drgnx status` says what a
command is for the hub.

- `! drgnx card settle …` and `! drgnx task approve …` are refused. So are the answers to the questions of a session
  and the reading and changing of a project's rules. Type the command in a terminal of your own, or use the editor.
- A terminal of drgnx that an agent typed into is that agent's from then on. A card is not answered from it: use the
  editor, or a new terminal.
- The commands of each day work as before: `drgnx jobs check`, `green` and `log`, `drgnx task`, `drgnx card list`,
  and the hooks.
- drgnx counts the other acts that only you do, when a program of an agent asks for them: `drgnx agents hook stats`
  shows them. With `agents.programs = "refuse"` it refuses those that have a place in the editor.

## Known limits

- drgnx tells a program of an agent by its parents. A program that leaves them (a double fork, `systemd-run`, a
  `tmux` server that ran before) is another program of your account to drgnx. The sandbox of drgnx closes this; a
  check inside drgnx cannot.
- An outside agent is a plain process of yours, and so is a session of drgnx that runs with
  `agents.allow-unsandboxed`: what such an agent may do is decided by its own permission settings, not by the class that
  the hub gives its connection.
- The card names the tool and the record, not the whole change; read the record (or ask the agent) before you say
  yes. A yes is used up by the retry even when the write is then refused for another reason (marking a task done,
  say).
- The binding counts only for a bridge that runs in the folder it names: on Linux and macOS drgnx reads the bridge
  process's working directory and compares it with that folder (symlinks resolved), at the connection and at every
  call, so a bridge started elsewhere, or one that moved, gets no rights and is told both folders. On other systems
  the folder is taken as the bridge names it. The kind (`--kind`) is the bridge's word: drgnx cannot check it, so a
  program running as you could start a bridge as another kind in a bound folder.
- "Its own" records are those made under the same binding: by any outside agent that acts under that binding, whatever
  its process, session or kind. A new Claude Code session counts as the same agent as yesterday's, and a record of
  yours, of a drgnx agent or of an agent under another binding is another's. Messages, reports and history keep each
  process's own `ext:` identity. An agent whose id is its pid alone (the system gave no start time) owns nothing.
- Two MCP connections from one agent process share one identity; the folder of the latest one counts.
