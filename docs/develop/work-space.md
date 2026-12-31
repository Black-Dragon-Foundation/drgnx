# The Work space: how the map is built

> Switched off in the ratatoskr split (Wave 0b): the map, trail and schedule row builders are reference code (`crates/hub/holl/src/work/REPLACED.md`) until the Living Document UI replaces them.

The Work space's map shows every live piece of a workspace's agent work in eight fixed layers: you asked, specs, plans,
tasks, agents, branches, files and machines ("Runs on"). `Kind::Task` is layer 4 and `Model::task_state` gives its
`TaskState` (needs you, running, done, not started); a machine's jobs are `Item.chips`, each linking to its agent.
In the layout a task sits over its first agent in the block's sub-row, a task with no agent as a chip of its block. This page is for contributors. It describes the parts behind the map, from the
hub's facts to the drawing.

## The map core: `vegvisir`

`crates/hub/vegvisir` is a pure crate: no I/O, no clock, no threads, and no dependency beyond `serde`. The hub
turns each of its sources into a typed `vegvisir::Event` and steps a `vegvisir::Core` with it. The core keeps the
map's model and each view's state, and returns effects for the hub to send.

```rust
let mut core = vegvisir::Core::new();
let effects = core.step(vegvisir::Event::Session(fact));   // Vec<Effect>
let chain = core.model().chain(&vegvisir::ItemId("agent:S1".into()));
```

### Events

| Event | Source | Meaning |
|---|---|---|
| `Graph(GraphFact)` | Urdr | an ask, spec, plan or task record, or an `asked` or `derives` link; idempotent, so an import that runs again changes nothing. A task no plan holds is read under a "No plan" plan item (`plan:no-plan`), never skipped. The model doc gives each task node a `task_state` field |
| `Session(SessionFact)` | hub sessions | a session's (or a Claude Code subagent's, `SID/TOOLID`) snapshot: state, task, branch, worktree, recorded base, machine, spend; it replaces the last one |
| `Step(StepFact)` | timeline steps | a closed step: its class and a conclusion recorded there; the latest by step number wins |
| `Changed { worktree, base, files }` | the edit history | a worktree's changed files (`REPO/PATH` → `(plus, minus)`), measured against `base`, untracked files included |
| `Presence(PresenceFact)` | the presence model | one file's entries now: who reads or edits it |
| `Machines(Vec<MachineFact>)` | the machine registry | every machine, whole |
| `Card(CardFact)` | part 1's cards | a needs-you card opened, changed or settled; a clash card names two agents |
| `Refs(Vec<RefFact>)` | git | every branch's base branch and merge state, whole |
| `Tick { minute }` | the hub clock | time fields are minutes, so one delta a minute |
| `View(ViewOp)` | the editor | a view opened, changed (filters, width, collapsed layers), shown, hidden or closed |

Each source sends the latest value per key (a session, a worktree, a file, a card), and the model keeps only that.
So the model is the same whatever order the sources' events interleave in.

### The model

Everything the map shows is **derived** from the facts after each event:

- **Items and their ids.** `ask:KEY`, `spec:ID`, `plan:ID`, `agent:SID` (a subagent is `agent:SID/TOOLID`),
  `branch:REPO/NAME`, `file:REPO/PATH`, `machine:NAME`. The prefix fixes the kind, and the kind fixes the layer.
- **Edges exist only while both ends do.** A link that arrives before its items waits in the facts. No edge ever
  dangles.
- **What is live.** An agent is live unless it finished and either its branch merged or its task is done. A branch is
  live while a live agent is on it, or a live branch was cut from it. A file is live while a live branch changes it or
  a live agent reads or edits it. Plans, specs and asks are live while a live agent is under them, and plans and
  specs also while a live ask links them. What a view shows is its `Show` (`vegvisir::Show`: Active, Completed, All) read by `vegvisir::shown(item, filters, now)`: an item is `done` (a done task; a spec, plan or ask with nothing live and nothing waiting under it; an agent, branch or file that is not live) and `ready` (a spec, plan or task nothing has worked on yet). Active shows live, ready and recently touched items (`touched` is the latest change of the item or what is under it, within `Filters.recent_days`), Completed the done ones, All both with the done ones faded; `group` puts an Active row in "In progress" (live or needs you) or "Ready". List mode is `vegvisir::list` (`entries`: spec › plan › task rows, a task with its agent, machine and chips; `chain_gutter`; `list_next`, `list_prev`, `list_parent`); `ViewState.mode` (`MapMode`, List by default) and `list_collapsed` are the view's, and the hub draws the entries on the kit (`work/map/list.rs`): the tree row, a task's status dot, a plan's progress bar, chips, the state's word, the agent's mark and the machine; the right-hand pieces start at a stop, so the fit cuts a long title there with an ellipsis (its `help-echo` has the whole title); Active's groups have section headers, a row on the selected chain has a gutter edge. The top bar has the Active · Completed · All and List · Graph switches and a Filter button; the strip's needs-you chips are the kit's warn chips with a key hint.
- **Blocks.** An agent's block is its task's plan; a subagent sits in its parent's block. A branch takes its first
  agent's block (by start order). A branch that is only a base takes the block of the first branch cut from it.
- **The chain** of an item is everything reachable from it along "came from" edges up and "touches" edges down
  (came from, edits, reads, runs on). `Chain.gaps` names the layers above it with nothing on the chain, so the side
  panel can say "no spec recorded".
- **Overlaps.** Two live agents on different branches whose changes touch the same file. Each branch's changed set
  is its worktree's `Changed`, used only when its `base` is the base recorded for that worktree, plus the edits in
  flight from the presence model. Untracked new files count, even at `+0 −0`. A subagent and its parent, or two
  siblings, editing the same file overlap within their one branch. An open clash card is an overlap with `clash`
  set. Both sides of every overlap carry the ⚠ flag, and every shared file is marked `shared`.
- **Needs-you** is the open cards, and each item a card is about is flagged.

Inside the model, ids are interned to numbers, and the derivation runs once per event over them. The public reads
(`items`, `item`, `edges`, `overlaps`, `needs_you`, `chain`) are keyed by `ItemId` and sorted, so two runs that
reach the same facts compare equal.

### Effects

| Effect | When |
|---|---|
| `Delta { view, delta }` | a fact changed what a **shown** view shows: the ids changed and removed (removed: gone, or finished without "show finished"), and whether the edges, the structure (an item came, went, or changed block or parent) or the needs-you strip changed; a **hidden** view gets none |
| `Relayout { view }` | the user opened, changed or showed the view: lay it out and draw it anew |

Live events never return `Relayout`: the hub's coalescing decides when accumulated structural changes reflow
(design §11.3). Deltas carry ids only; the hub reads the items from `Core::model()`.

### Tests

- `tests/orders.rs` runs the core in every order of a scenario's sources with `skuld::every_order` (graph records
  and an import again, three sessions with steps, an end, a subagent, a late changed set, presence, a ref move that
  merges a branch, machines, the clock, a card opened and settled, a shown and a hidden view). After every event it
  checks: no dangling edge, overlaps symmetric, chains equal to a breadth-first search over the edge list, a hidden
  view gets no delta, an item's layer never changes, and live events never relayout. Every order must reach the same
  final model.
- The same file holds the rules on single scenarios: the chain's gaps, an untracked file counting, overlaps measured
  against each base and not `main`, siblings in one worktree, a finished agent leaving when its branch merges.
- `tests/timing.rs` holds the budget, `core_step_within_50_us` (p95 over the 30-agent fixture's live traffic), run
  by the timing lane on the optimized build.

## The layout

`vegvisir::layout::layout(model, view_state, prev) -> Layout` lays one view out. It runs in the hub when the
structure changes (the user's filters, a collapse, a resize, a reflow), never per frame. It works in **units of
4 px** (the look's grid) and never in font metrics: every card and chip has a fixed width per kind and form, and the
editor truncates labels to it by pixel width. `ViewState.width_units` is the drawing width, without the 84 px layer
labels' margin; a 1000 px tile is 226 units (1000 − 84 − 12 px of padding).

### Sizes (comfortable density)

| Thing | Units | px |
|---|---|---|
| rich agent card | 54 × 25 (5 lines) | 216 × 100 |
| compact agent card | 42 × 10 (2 lines) | 168 × 40 |
| chip row (asks, specs, plans, branches, files, machines) | 7 high | 28 |
| chip widths: ask, spec, plan, branch, file, machine | 58, 44, 54, 42, 52, 36 | 232 … 144 |
| gap between cards | 3 | 12 |
| band between rows | 8 | 32 |
| band between an agent sub-row and its branches' sub-row | 3 | 12 |
| gap between blocks | 6 | 24 |
| a collapsed layer's row | 5 | 20 |

The look's 19 px card lines round to 20 px on the grid. Compact and roomy densities scale these (`Metrics::of`). The
chips are as wide as the mockup's text needs in the UI font (an ask holds "fix deferred testing rows", a plan its title
and its "3/6"), at most 58 units, so two fit at the narrowest width the map fits (120 units); a branch is at most as
wide as a compact agent card (42), since a branch sits under its agent and the sub-row packs at the card's pitch. Four
rich cards and their gaps fit a 1000 px tile in one row.

### The steps

1. **The layer is the kind's.** Rows go: you asked, specs, plans, then the agents and branches by block line, then
   files and machines.
2. **Blocks by plan.** Agents and branches sit in one block per plan, in plan order, with "No plan" last. Inside a
   block, agents wrap into sub-rows, and each agent sub-row is followed by its branches' sub-row, each branch under
   its agent. So plan → agent → branch edges stay short. Whole blocks wrap into block lines. A block's agents go
   compact rather than take a second sub-row, except agents that need you or are on the focused chain. Subagents are
   compact and follow their parent. A branch that is only a base sits after its block's branches.
3. **Order.** Inside a block, agents keep the previous layout's order (a new one goes at the end), else their start
   order. Plans keep plan order. Specs, asks, files and machines are ordered by their targets, then adjacent swaps
   that cut crossings by more than the stability penalty (1).
4. **x.** A plan's target is its block's centre; a spec's, an ask's, a file's or a machine's is the mean centre of
   what it links to. An item keeps its previous target while the new one stays within 32 units of it (hysteresis),
   so a new card does not shift the others. The target kept is the one before it is pulled inside the width, so a
   card held against the right edge returns to its old place when what moved it goes. Overlaps resolve left to right
   with the gaps, then back from the right edge.
5. **Lanes.** An edge longer than one row takes a lane in each row it crosses, a 2 px segment at a free slot of the
   nearest gap. A gap of `g` units holds `g − 1` lanes (`floor((gap − 4 px) / 4 px)`: 2 in a 12 px gap). Edges from
   one source (a plan to its agents, an ask to what it led to) or to one target (agents to a machine, branches to a
   file or to the branch they were cut from) share one lane, a trunk. The row's right end is a gap like the others,
   so a full row's lanes spread into its slack; cards never move for a lane. A row with no free slot left bundles the edge into a **port** on its target
   ("↑ N"; the side panel names the parents).
6. **Bands.** The band above each row holds its curves (12 px under an agent sub-row, where only its branches'
   short edges run; 32 px elsewhere): from a card's bottom centre to a lane, lane to lane, a lane
   to a card's top centre. Same-row arcs (overlaps, "based on", a manager) go in the band above their row.
   `crossings` counts crossing curve pairs per band. "Runs on" and "based on" edges are drawn on the focused chain
   only: a machine's chip shows its load and a branch's caption its base, and the side panel names both.
7. **Fits.** The map fits at 120 units (480 px) or wider, with no lane overflow (no port) and every card inside the
   width. Otherwise `fits` is false and the editor shows the outline form. **The height is not part of the rule:**
   the map scrolls vertically (the 30-agent fixture is about 1750 px tall at 1000 px wide), the needs-you strip
   stays pinned as the header line, and navigation scrolls the selection into view. The view wave builds the
   scrolling.

Filters: `focus` keeps the item's chain, with the bases its branches were cut from, and draws its reads, slots and
bases; `overlaps` keeps the flagged agents and branches, what
they came from, every file they edit and the machines they run on, and draws read-versus-edit lines; `finished`
brings back what is not live. Otherwise a file is a node only while it is shared (an overlap). A collapsed layer is
one thin row; edges through it join the items on either side.

### Layout tests

`tests/layout.rs` checks properties over generated workspaces (`proptest`, 128 cases each): no two cards overlap,
layers never move, blocks and siblings are contiguous, the same input gives the same output, adding an agent leaves
the blocks before it in place and moves the blocks after it only as a whole, removing it again restores the
previous layout, the width is respected, every long edge has a lane in every row it crosses or a port, and no lane
leaves its gap or shares a slot with another bundle. Single cases pin the rules: runs-on and based-on edges only on
the focused chain, a block compacting before its second sub-row, and the fit rule (width and lanes, never the
height). Three goldens (`tests/golden/`) hold the prototype's data at
226 units and the 30-agent fixture at 226 and 576 units (2400 px); `UPDATE_VEGVISIR_GOLDEN=1` rewrites them, and
refuses one whose crossings are above the golden it replaces (`UPDATE_VEGVISIR_GOLDEN=metrics` does not: a card or chip
width moved on purpose; the 2026-11-13 widths moved the 1000 px golden from 393 to 412 crossings and the two larger ones
down, 169 to 157 and 129 to 126). `tests/timing.rs` holds `layout_200_items_within_2_ms`.

### The 30-agent fixture

`test/fixtures/work-space/thirty.json` is one description of a busy workspace: 6 asks, 3 specs, 4 plans with their
tasks, 26 sessions and 4 subagents, 30 branches over three repositories (26 agents' branches and 4 bases), 120 edited
files with three shared ones, an untracked empty file, two subagents editing one file, three machines (one reported
by `machines/report`), four cards (one a clash). `test/fixtures/work-space/prototype.json` is the brainstorm
prototype's own data. `vegvisir::fixture::thirty()` and `prototype()` (feature `fixture`, tests only) turn a
description into the events a hub would feed.

What the hub derives from mock agents' files, edits and prompts (plans, specs, shared files, machines) is what the
map shows; the description's cards and machines are not injected.

### The rows (`vegvisir::render`)

The map's rows are built in the hub (`docs/develop/hub.md`, "Rows") from a layout, the items and edges it shows, the
view's env and a `rodd::fit::Measure`; no I/O, no clock (a job chip's elapsed time takes `Scene::now`).
`render::Index::of` sorts once per layout (each row's items by x, the rows by y with each band above its row, each
layer's first row, each layer's count); `render::rows` only reads it. One row per text line:

- `row:LAYER:BLOCK-LINE:SUB:LINE`: a layout row's line N (five for a rich agent row, two for a compact one, else one),
  its height the row's px over its lines, minus one. The layer's name starts its first row's first line (a collapsed
  layer's: "Name · count"), fitted to the margin less 8 px. Each card's line is a stop at the card's left, its text
  fitted to the card's width less 10 px, and a stop at its right; the card's box face (`drgnx-card-*`) is a run under
  the text's own faces, and `drgnx-work-id` names the item over the text and the right stop.
- `band:LAYER:BLOCK-LINE:SUB`: the band above that row, as high as the band: each 192 px tile (at the scale) that a
  curve or a port chip crosses is an image at its column, else the row is blank.

Every layout row's (LAYER, BLOCK-LINE, SUB) is its own, so no two rows share a key: a row a live arrival adds at the
bottom (`layout::place_live`) takes the next block line of its layer. The editor's row store refuses a key twice.
- Lanes: each line of a card row carries the row's lanes as images among its cards, by column; lanes at one x are one
  image (the widest stroke's: the chain's when one is on it) whose words name them all, so an image never takes the
  gap and pushes the next card right.
- `strip` (`render::strip`, the header line): a chip with its jump key per needs-you entry (the cards, then the agents
  that need you with no card), the first nine and `+N`, then a stop that puts the machines' load at the view's right
  edge.

Edge strokes are a width or a dash per kind, never colour alone (design §5.2 as amended): came from 1 px solid; edits
2 px solid, neutral off the chain; reads 1.5 px dotted in the agent's colour; runs on 1 px dash-dot; based on 1 px short
dashes; overlap 2 px dashed in the warning colour; read versus edit 1 px dotted. The selection's
chain (`Scene::chain`) draws in the accent, an edit on it in its agent's colour, one px wider and on top. The SVG comes
from `rodd::svg` in palette roles only (`edge`, `edit`, `accent`, `warn`, `chip-bg`, `chip-fg`, `agent-1..6`);
an image's id is its content hash and the env epoch, so the same strokes are the same image across draws (sent once)
and a theme change draws them all again.
- On a terminal, a layout that does not fit, or the user's `O`: `notice` (the layout did not fit), then
  `outline:ID:LINE` per agent in plan order (its line, why, touches and conclusion, each within the columns), or
  `outline-none`.

The rows of the fixture frame equal the golden rows in `tests/render.rs` under a fixed 8 px advance, recorded from the
editor's own drawing before the hub took it over. Selection, dimming and search
are the model's classes in Sjá, put over the rows by `drgnx-work-id`. The runner icons are the default
glyphs of `drgnx-face-glyphs`.

### Keys and the native view model (`vegvisir::nav`)

The editor answers the map's keys from a replica of the map's model (Sjá), never from the hub. The hub
sends, with each shown item, where each arrow goes from it; `vegvisir::nav` computes those links over the frame (the
items a view shows, their places in its layout, and the chain edges among them), with the rules the editor's own
navigation had:

- `left`/`right`: the neighbours along the item's layer in reading order (by top, then left), stopping at its ends.
- `up`: the nearest (least vertical, then horizontal distance from the card's centre, then id) of what it came from
  above it; when none of those has a place (a missing level, or a collapsed layer), the nearest of its ancestors on the
  lowest layer above. `down`: the nearest of what it touches below it.
- `then`: where the selection goes when the item goes: the last of everything it came from, by layer then id.
- The lists the walking keys follow: `outline` (the agents by plan rank, start order, id), `team` (the outline with each
  agent's subagents after it, in start order), `needs-you` (each strip entry's first shown item: the cards by id, then
  the agents that need you with no card).

The replica's chain is checked against the hub's: `work::map::tests::chain_golden_matches_vegvisir` writes
`test/fixtures/work-space/model-thirty.json` (the map's model of the 30-agent fixture at 1600 px and
`vegvisir::Model::chain` of every item; `UPDATE_VEGVISIR_GOLDEN=1`); a client's replica must class exactly that chain.

An item without a place has no arrows. `tests/nav.rs` checks every link of the 30-agent fixture at 1600 px against
`tests/golden/nav-thirty-1600.json`, recorded once from the editor's navigation (now frozen) over the frame in
`tests/golden/nav-thirty-1600-frame.json`; `UPDATE_VEGVISIR_GOLDEN=1` writes the frame again and, since the editor's
navigation is gone, the links from this crate (a layout metric moved); a frame that moved fails until they are written.

## The hub's facts

The hub's code for the Work space lives in `crates/hub/holl/src/work/`. The pure parts take no clock and
no I/O, so tests run them in every order or directly.

### Worktree bases

`work::bases` records, in `worktree_base` (written by the hub as `("hub", System)`, never by an agent), where each
worktree the hub makes branched from: its repository, the branch, the commit, and a tree of the new worktree.

- `HubGit` (`runner/git.rs`) tells a sink after it makes a tree (`with_bases`); the server's sink writes the row.
  `bases::row_for` finds the branch by git in the trusted repository: the branch the base names, or the one local
  branch that points at the commit, or, among several, the run's own `job/<run>` for a tree `job/<run>-<task>`. It never
  defaults to `main`, and when it cannot tell the branch is empty.
- The tree is `timeline::snapshot::take_base`: the worktree as it is when made, kept as `refs/drgnx/base/<hash>` in its
  shadow repository (a prune leaves it). The edited-file counts no longer read it: they come from the edit history (below).
- A session in a folder the hub made no tree for (a docs agent in the org folder) gets a row at its start, from the
  folder's head (`bases::session_started`); folders under `<state>/hub/runs` record their own.
- `bases::ancestry_of(rows, roots)` and `bases::ancestry(front, workspace)` answer "based on" pairs of
  `BranchRef {repo, branch}` for the workspace's roots, computed from the rows when asked.

### Edited files, counts and hunks

`work::edits` answers three user methods from the streams (`streams::work`): the files of the branch's trunk and its
open forks against the branch's base commit's text. The agent's folder is never asked.

- `work/files {session} -> {files: [{path, plus, minus, untracked, read_at?}]}`: per changed file the lines added and
  removed (`streams::work::branch_edits`); `untracked` is a file the base commit lacks. A session in a tree it shares
  with you (`streams::work::shared`: the streams hold text that is not its own, e.g. your checkout with your
  uncommitted and untracked files) counts only its own takes instead (`streams::work::own_edits`: the text now against
  the text with its takes taken back), so your changes are never its edits. No branch yet: an empty list.
  `read_at` is not filled yet. Text files only: binary, large, generated and lock files are whole-file versions the
  document store does not hold, so they are not listed.
- `work/hunks {session, path} -> {diff}`: the unified diff of one path, base text to current (`streams::work::branch_edits`'s text),
  empty when it changed nothing. In a shared tree, the diff of its own takes (`streams::work::own_diff`): your lines
  are context only. Proved by the conformance row `edit-history/agent-edits-never-list-your-changes`.
- `work/file-at {session, path, seq} -> {bytes, seq}`: the file's bytes (base64) after the session's newest record at or
  before step `seq` (`streams::work::file_at`, which reads the takes' cause); a file the session never touched is the base
  commit's. `seq` is that record's step, 0 before the session's first. A missing path or a path leaving the worktree is
  `invalid-params`.

Only sessions the hub holds are served. `edits::changed(front, session)` gives the same counts to the map's `Changed`
fact, after every step that took a snapshot (`Map::edited`, from the step-close path). The buffer view's gutter
(`changed_lines`) and the three-way projection (`base_of`) still read the step snapshots.

### Live specs

`work::specs` stores a spec an agent's edit step wrote: a Markdown file under `docs/specs/` (a path tail from
`DEFAULT_DIRS`) is read after the step is written, its title is the first `# ` heading (the file's name if none), and
it goes in through `graph/put-parsed` as `spec:<path>`, as a scanned spec does, and links `asked` to the writer's
current ask (below). A spec written by a shell command is not seen here (the scan finds it).

### Asks

`work::asks` links the work a session does to the user's words behind it: an `ask` entity (`{text, at, by: user,
channel, session, message_id?}`) and `asked` links from it to specs, plans, tasks and sessions, written by the hub as
`("hub", System)` (`norn::write::work::{new_ask, link_asked}`).

- **The current ask** of a session is its latest user message, from the moment its turn's prompt goes to the agent,
  until the next one. A steer is current from its delivery. Every spec, plan or task the session writes, in that turn
  or any later one (a turn the hub woke on a job, a batched wake), and every agent it starts, links to it. A worker
  inherits its starter's current ask at its start: the manager that started it (`parent`), or the session whose
  transaction made its plan run (`job.tx`). The channel is `manager` for a manager, `brainstorm` for a session with a
  design document, else `chat`. The turn's first step is out before that moment (the snapshot of the tree comes
  between, and the turn's user entry step is closed by then too), so a test waits for the agent's answer, not for a
  step; a test-hooks hub started with
  `RATATOSKR_TEST_ASK_DELAY_MS=N` waits there until N ms after the moment just before the turn's row is written, which
  makes a test that waits too early fail every time. On the test clock, an advance made once the row says `sent` ends it.
- **Lazily made:** the ask entity is made at its first link, so a message that leads to no work leaves nothing. Writes
  the hub did not see a session make (an import, the scan, the user's own) get no ask.
- `AskCore` is pure (`step(AskEv) -> Vec<AskOut>`, events `UserMessage`, `SteerDelivered`, `GraphWrite`, `AgentStart`,
  `SessionGone`). The shell, `work::asks::run` (task `asks:run`), takes its inputs in order on one channel: a session's
  turn sends the user message just before its prompt, `agents/start` the start, `agents/stop` and `agents/kill` the end.
  Before each input it reads the spec, plan and task versions written since the last look from the store's `tx` log
  (the entity scan runs only when a session wrote), so a write is always seen before the message after it. Its first
  look only sets the mark (`work::asks::start`); `serve` awaits it before the hub accepts a connection, so no conclusion
  or write a session makes falls behind the mark (a test-hooks hub started with `RATATOSKR_TEST_ASKS_MARK_DELAY_MS=N`
  takes the mark N ms late, as a loaded machine once did).
- A session's tool call answers only after its writes are linked: every tool on a session's socket is wrapped
  (`sessions::AfterTool`) to call `verk::Hub::after_tool`, which waits for the shell to read the log. A live
  spec (`work::specs`) goes in as the scan, so its write is sent to the shell directly.
- Current asks are kept in memory and **rebuilt when a session is resumed after a hub restart**. `load_cell` tells the
  shell `Restoring` before the session's cell is listed (its socket already serves), and the launch (`attempt`) tells
  `Restore`; what the session writes meanwhile waits in the core's `held`, and its tool call's flush waits too, so it
  answers once its writes are linked to the restored ask. Every launch tells `Restoring` too, before its first attempt
  (`run_launch`), whatever door started it: a send or a wake to an exited session, a retry. A launch that fails tells
  `NoRestore`: the held writes stay unlinked and the flushes answer
  (`work/a-write-while-its-session-resumes-waits-for-its-ask`, `work/a-write-while-a-fresh-started-session-resumes-waits-for-its-ask`,
  `work/a-write-while-a-send-resumes-an-exited-session-waits-for-its-ask`). The hub's log (debug) names the event that
  ended a restore without its ask, and a restore it ignored.
  A session with a user message in its transcript takes the last one without an `origin` as its ask; the shell adopts the
  `ask` entity an earlier hub made for exactly that message (the same `message_id`, else the same text, of the session's
  newest ask), so a restart, a second restart or a crash in the middle never makes a second ask. A session with none
  (a worker) takes the ask that dispatched it: the newest ask an `asked` link joins to `session:ID`, from data, with no
  notice. With neither, its writes link to one ask that says "Ask before a hub restart: not recorded" (made at its first
  write, the same entity at the next restart): never a guess. A message that reaches a session first is its ask instead.
- Tests: `work::asks::tests` (`every_order_links_every_write`, pattern A over a manager, its worker, a chat and the
  ends; the rest pattern D) and conformance `work/a-managers-later-turns-link-to-the-ask` (pattern B), `work/an-ask-survives-a-hub-restart`, `work/a-workers-ask-survives-a-hub-restart` and `work/a-session-with-no-recorded-ask-gets-one-line-after-a-restart`.

### Conclusions

`work::conclusions` stamps each conclusion (a `work op=decide` decision, a `work op=note` finding) with the timeline step
it was recorded in, and computes the steps it rests on. `work/conclusions {session}` answers them.

- **The stamp.** The step is the session's tool step of that MCP call; the agent's own `step` argument is ignored (not
  kept). The MCP call and the ACP `tool_call` arrive in either order, so `StampCore` (pure; events `McpCall`,
  `ToolStep`, `StepClosed`, `TurnEnd`) pairs them per session and tool, first with first, and stamps once the step is
  written. A call with no tool step by its turn's end is "step unknown" (`step` absent): an adapter that reports no
  MCP calls, or the fenced `drgnx-conclusion` block (origin `from-text`), which has no call at all.
- **Where the events come from.** A session's reader sends `ToolStep` when a tool step of `work op=decide` or
  `work op=note` begins (Claude `mcp__drgnx__…`, Codex `drgnx.…`, by tool name, else title);
  its step writer sends `StepClosed` with the step's id once the row is written, and `TurnEnd` after the turn's last
  step. The asks shell (above) reads the decisions and findings a session's transaction made from the log at the end
  of every tool call and sends `McpCall`: before the call answers, so before the agent can report the step complete.
  The hub writes the stamp as `("hub", System)` (`norn::write::work::stamp_step`, `data.step`).
- **The links** (`links(c, prev, steps)`, computed, never inferred): each `{path, lines}` source matches the
  session's latest read step of that path, up to the conclusion, whose lines overlap (a read with no end covers the
  rest of the file; paths match when one is the other's tail at a `/`); each `{url}` its latest fetch (`named`). The
  reads, searches, pages and thoughts after the previous conclusion are `since_last`. A source no step matches is
  kept in `unmatched` ("named, not read in this session"). A conclusion whose step is unknown is placed by its time.
- `work/conclusions {session} -> {conclusions: [{n, id, kind, text, sources, step?, at, origin, links: {named,
  since_last, unmatched}}]}` (user connections), in the order they were recorded, numbered from 1.
- Tests: `work::conclusions::tests` (`both_arrival_orders_stamp_the_same_step`, pattern A over two sessions; the
  rest pattern D) and norn's `the_agents_step_argument_is_ignored` (D).

### Subagents

`work::subagents` groups a Claude Code session's subagents under it. Each nested update of a subagent carries
`_meta.claudeCode.parentToolUseId`, the id of the parent's `Task` tool call; the hub keeps it beside the entries
(`tool_meta`) and on each of the subagent's steps (`step_detail.parent_tool`, `detail.parent_tool` on `agent-step` and
`timeline/get`).

- `group(session, calls) -> Vec<Child {parent_session, parent_tool, name, description, steps}>` (pure): one child per
  `Task` call that has nested calls, named by the call's `rawInput.subagent_type` (else `subagent`) and described by
  its `description`, its steps the nested calls in order. `Child::item_id()` is `agent:SID/TOOLID`, the map's
  `Kind::Subagent` item; it shares the parent's worktree and its spend is the parent's. `Session::subagents()` groups a
  live session's tool calls.
- Without a parent id (another adapter, or none sent) there is no child: the steps stay the parent's, and the trail
  says "subagent steps not separated". The hub does not advertise `capabilities.subagents` (that form makes child
  sessions the hub did not start).
- Tests: `work::subagents::tests` (pattern D) and conformance `work/claude-subagent-is-a-child` (pattern B; the mock's
  `provider:task`).

### Presence

`work::presence` is the hub's presence model; its contract is in `docs/develop/hub.md`, "The presence model".

- `Presence` is pure: `apply(PresenceEv) -> Vec<PresenceOut>` (events `Step {session, step, at, files}` and
  `SessionEnd`; outs `Changed {file}`, every file whose "now" may read differently, including the file a session's
  latest entry left), `now(file, at)`, `files_under(root, at)`, `rebuild(steps, details)`.
- The session's step writer feeds it after each step is written, before `agent-step` goes out: the files of the step's
  detail (`touches_of_detail`) and, for a shell step (ACP kind `execute` or Claude's `Bash`), of its command
  (`touches_of_step`: `shell_read::parse` and `resolve` with the session's folder as the only root, off the async
  threads). `Live` holds the model, the subscriptions by connection and the files waiting for the next flush.
- Tests: `work::presence::tests` (`every_order_same_now_set`, pattern A over two sessions, a third that only listed a
  file long ago and an end, checking after every event that each file whose "now" changed was named; the rest
  pattern D) and conformance `work/presence-goes-only-to-subscribers`, `work/presence-coalesces-per-file` (pattern B,
  virtual clock).

### Machines

`work::machines` keeps the list `machines/list` answers, and is the owner of the store `machines` on the change bus
(docs/develop/bus.md): a change of the list is a `bus/change` naming the machines (types in
`runstav/src/methods/work.rs`).

- `Registry` is pure: `report(r, now)`, `expire(now) -> names`, `set_local(pool)`, `list()`, `read()`; `local` is always first
  and never expires. `Machines` holds one behind a lock in `Core`.
- The map hears the list with each runner's fact (`MachineFact.runner`: trust, state, jobs, icon, cost; `slots` and
  `used` are the runner's cores and jobs), from `Registry::map_facts` (`feed_map`, on every change of the runners, every
  report and every sweep; the model drops a list that did not change). A runner's state and jobs are read from the
  queue at that moment. The machine item's fields carry `runner`, and the strip's chips carry `cost` when there is one.
- A session's running or waiting job (`SessionFact.job`: id, name, machine, state, start, time box in minutes, names of
  the keys sent, from the job tracker, the job row and the key audit) is fed by the same sweep (`Map::jobs`); the
  session's `machine` is the job's machine, so the "runs on" edge points at the runner. The agent item carries `job`;
  the card turns it into `job · MACHINE · M:SS/Nm`, and the side panel of a machine lists the jobs on it; a client
  reads a job's log with `exec/log`.
- Huddles on the map: the hub makes each open huddle a needs-you card of every map, `huddle: CLASH` about its two
  agents (on the strip and in the `needs-you` list; docs/develop/hub.md, the Work map's model). On an agent whose
  card overlaps another (the model's `overlaps` field), a client starts a
  huddle with that agent through `agents/huddle/start` (a choice by label when there are several). A `conflict`
  gutter range of an agent in an open huddle reads "huddle open" on hover and opens the thread.
- `machines/report` takes user connections only (`classes: [User]`, in `test/conformance/class-matrix.json`); a report
  for `local`, a ttl outside 0..86400, more than 256 slots or a slot without id and kind is `invalid-params`.
- The local pool is read from the job runner (`exec::Runner::slot_counts`, the queue's `local_slots`): one `local-N`
  slot per job this machine takes at once (an admission by count: the count; live: the `shared` role's threads,
  the usable CPUs less the user's four; never fewer than the queue's jobs running here), the busy ones held by `job`
  (the pool does not say which job). The hub refreshes it, and drops expired reports, on every
  `machines/report` and `machines/list`, and every 2 s (`work::machines::run`, which waits on the clock only, a task named
  `machines:run` on the hub's clock, so `__test_advance` moves it). A change of the list is one `bus/change` of `machines`, and only
  when it changed. The start seeds the local slots (`work::machines::seed`, before anything is served). The jobs service
  can still be starting then: the list has one slot that says so, until the pool's first answer. That answer is the
  list's first state and not a change, so a quiet hub sends none; but a client that read the list before it
  (`Registry::read`, from `machines/list`) hears one change. A jobs service that goes away later, or comes back, is a
  change.
- The CLI is `drgnx machines report --machine M --ttl S [--json FILE|-]` (`machines_cli`): exit 0, 1 on a hub
  error, 2 on bad arguments. jobq calls it; its side is jobq's plan.
- Tests: `registry::*` (pattern D), `machines_cli::parses_and_reports` (D), conformance
  `work/machines-report-from-a-user`, `work/machines-report-from-an-agent-is-refused`,
  `work/machines-expire-after-ttl` and `work/machines-changed-only-on-a-change` (virtual clock) and
  `cli/machines-report` (the CLI as a child, exit read).

### Shell reads

Layer 1 of "reads through shell commands" (the files a command names; labelled "from the command") is
`work::shell_read`.

- `parse(cmd) -> Parsed` reads the text of a shell step and sorts the words that name files into `reads`, `writes`,
  `listed` (a directory listing or a recursive search without a path: `ls`, `find`, `fd`, `tree`, `rg foo`), `scripts`
  (`./x.sh`, `python y.py`, `source z`) and `cds`. It is table-driven over the heads `cat head tail less more wc cut
  sort diff jq grep rg ag ack sed awk find fd ls tree tee` and the interpreters and shells. It understands pipes,
  `&& || ; &`, redirections (`< f` read, `> f` `>> f` `&> f` write, `2>&1` nothing), quotes, `cd X &&` prefixes,
  leading `VAR=x`, `env`, `time`, `timeout`, `nice` and a `bash -c '…'` string parsed once.
- What it cannot know is left out and named in `skipped`, never guessed: `$(…)`, backticks, variables, `xargs` and
  `find -exec` input, a `bash -c` inside a `bash -c`, a heredoc, a subshell, `for`/`case`, a `cd` to an unknown place.
- `resolve(parsed, cwd, roots, glob_cap) -> Resolved` places the words: `~`, the `cd`s in order, simple globs (`*` `?`
  `[…]`, at most `glob_cap` matches per step, 200 in the hub; a glob over the cap, with no match, or with braces or
  `**` goes to `patterns`). Paths are made canonical (symlinks followed, `..` applied, also for a file that does not
  exist yet) and **only paths under the roots are kept**: a `..`, a symlink or a `cd` that leaves the workspace is
  dropped. A read of something missing is not a read, and a read of a directory is a listing.
- Tests: `work::shell_read::tests` (class `det`, pattern D, with a property test over the corpus and random words),
  the corpus in `crates/hub/starf/src/work/shell_read/corpus.txt`, and the timing row `shell_parse_within_200_us`
  (`tests/work_timing.rs`, listed in `test/timing-rust.txt`, 200 µs at p95).

Layer 2 (the files a command's processes opened; labelled "seen open") is Gleipnir's tracer
([sandbox.md](sandbox.md#seeing-the-files-a-shell-step-opens)) and the hub's supervisor, `work::trace`:

- **Who is traced** (`TraceMode::of`, at the session's start): the setting `agents.trace-opens` lists providers, `("claude")`
  by default. Claude Code is traced per step: its spec gets `trace: per_step` and `CLAUDE_CODE_SHELL_PREFIX` (the
  wrapper); Codex, when listed, over its whole tree (`trace: tree`). Not listed, or on macOS, the session
  is `Off` with a label. The socket is `trace.sock` in the session dir (`runstav::paths::SESSION_TRACE_SOCKET`),
  served from before the spawn (`Traces::open`) until the session ends (`Traces::end`). A test hub's unsandboxed
  launch links the hub binary as `gleipnir-trace` in the session dir and sets the same variables.
- **Offers** (`shell.rs`, off the async threads): a per-step offer is skipped when another shell step is open (a hook
  or a status line through the prefix); when no step is open yet (the hub may not have read the tool call) it is
  traced as given. A command whose head is on the skip list (`SKIP_HEADS`: the design's list plus `emacs`, `nidhogg`,
  every `bin/drgnx` subcommand; `go` only to build or test) or on the worktree's learned list is skipped and its step
  labelled "opens not traced for this build". A whole-tree offer is traced with the CLI's own thread group ignored
  (its peer pid).
- **Opens** come from Gleipnir's channel: a system or toolchain path is dropped at once, a read of a missing file is a
  failed probe (dropped, and remembered for the step); the rest goes into the pure `Core` as `Opened`. The budget is
  checked on each: the answering thread's time plus 6 µs per notification against max(5 %, 50 ms) of the step so far,
  at most 250 ms (`over_budget`). Over it, reading stops for the rest of the step (`Listener::set_reading(false)`),
  what it saw is dropped, the step is labelled, and its heads join the worktree's learned list (in memory).
- **`Core`** (pure) ties traces to steps: a step's close takes the oldest trace whose command matches its own (as
  given, or inside what the CLI wrapped around it, `command_matches`), and the step goes out once both its close and
  its listener's end have come, in either order. In whole-tree mode an open goes to the shell step open when it
  arrives (one per session as the hub sees it), and an open while N run is labelled "one of N parallel commands".
- **What goes out** (`touches`): each path by its true name, under the session's folder (as layer 1's), never under
  the system's or the home's toolchain and cache dirs, not git-ignored (`git check-ignore`, cached per path); a write
  is looked at now, at its step's close. The files go to the presence model as `opened` on the step, and the files
  that changed there go on to the Work map as `Presence` facts, like any other read (when they land after the step's
  close, they reach the map then); a label goes to the step's detail (origin `opened`, the label as `title`) when the
  step has no detail of its own, and so does an `Off` session's label on each of its shell steps.
- **Not kept:** a step's opens are not stored (like layer 1's, they come back only with the session's next steps after
  a restart); the learned skip list is lost with the hub; whole-tree mode has no budget of its own (it is opt-in).
- Tests: `work::trace::tests` (pattern A: a step's close before or after its listener's last notifications; pattern
  D: the rules through a fake probe, the budget, the skip list, the labels), and the rows
  `trace/claude-bash-reads-are-seen-open` (the mock's `provider:bash` through the wrapper),
  `trace/a-file-seen-open-shows-on-the-map` (a read only the tracer sees, counted on the agent's card) and
  `trace/macos-says-not-traced` (`DRGNX_TEST_TRACE_PLATFORM=macos`, test hubs only), in the sandbox container. The
  first two need the tracer, which is Linux's alone (macOS has none to offer: no seccomp notification), so they
  require `linux` and a macOS run lists them as skipped; the third is what macOS shows instead.

## The editor's side

The hub builds the Work map's rows and its model and answers every key's effect ("The rows (`vegvisir::render`)" and
"Keys and the native view model (`vegvisir::nav`)", above); a client only subscribes (`work/map/subscribe`, `work/map/set`,
`work/map/close`) and draws what comes. The native editor's pages are lane V of the classic views plan
(`docs/specs/drgnx/2026-12-21-classic-views-v1.md`): the Work place and its Detail (V3), the work graph page over the
wire model `work/map` (V4, hub row H1), the Board (V5), the Timeline and the Research Trail (V6), the Review page (V7)
and the Flow page (V8). This page describes the hub's side only; a native page's own rules are written with its code.

## The tasks view in the native editor

`app/src/work/`. It does not use the Work map's rows: it reads the outline of a project (`tasks/outline`) and draws it
itself. The design is `spec:rec-aa232f789b33-12cc5f9a0c03`.

| Module | Owns |
|---|---|
| `feed` | the one copy of the outline of the open project; its one writer. One read is on its way at a time; the bus names that come meanwhile become one read; an older answer is dropped; after a failed read it waits for the next change |
| `state` | pure functions of the outline and the agents that ask: a row's state, the strongest state below a parent, the order, the lines, the filter, the columns |
| `page` | the models' shapes and the layout |
| `mod` | what each surface holds (open branches, selection, filter, the field that asks, what can be taken back) and the acts |

The project's id comes with the rows of the Agents panel. Acts go to `tasks/write` (`create`, `set`, `move`, `note`,
`reassign`); nothing shows before the hub wrote it. An act is taken back by the opposite act, and only while what it
wrote is still there. The panel is one surface for all windows; each tab has its own. A tab of Work comes back after a
restart with what was kept of it: the board or the list, the selected task, the open branches. When the task that it
showed is gone, or the folder of its project, it shows the board and says so.

Not built yet: a menu of types, drag, several tasks at once, lanes, *New agent* for a task, the width rule for the
depth of the tree.

## Changes by task

`work/changes.rs` groups what the agents changed by the task each worked on: task, then file, then hunk, with a last group, "Your edits and others", for what no task owns (`group`; `by_task` reads each live session's edited files and their diffs from the edit history; `hunks_of` reads a diff's hunks). A hunk's agent is its session's, and its `reason` stays empty ("no reason recorded") until the history records the cause of an agent write. `view/changes.rs` builds the `changes` view's rows in that order as plain text; each hunk row carries the `drgnx-action` it offers (open the file at the hunk) and a `drgnx-hunk` property naming the path, op, index and agent for comment and revert. The Changes place that shows the view comes with the layout A shell.

`changes/set` takes a `filter` (`{task}` or `{agent}`): the view keeps only that task's groups, or that agent's, until another filter; an empty id shows every group again. An agent may be named by its session id (Work's selection) or its name.
## Comments on a paragraph

`view/doc_comments.rs` is the view `doc-comments/RECORD` (`doc-comments/subscribe`, `set`, `close`): a kit card for each thread of `work/comments::threads` (the paragraph quoted, "paragraph removed" with the quote kept when its anchor is gone, the comment and its replies, "No agent is writing it" in the needs-you card when it was steered to nobody, Reply and Resolve buttons carrying `drgnx-action`). A client adds a comment with `comments/add`, the paragraph as the quote (never a cancel; the hub steers the writer).

## Budgets on List rows and the start step

A List row's meter is the kit's `row` meter (`work/map/list.rs`), its state word after it, and over it the property `drgnx-work-meter` (item, unit, limit). A client sets a limit with `budget/set` on the row's scope, keeping its other units; an empty value removes that unit's limit. The strip's pace and plan-budget chips are kit chips, warn-toned when the week runs out or the budget is nearing. Detail has a Budget section from the model's binding budget, and `work/map/budget_detail.rs` holds the pure sentences (a line for each unit never summed, "Counts toward" with the binding scope, "Set to p90" only when p90 is over the limit) and the start step (`forecast/start`: the budget fields prefilled with the p90 rounded up in the plan's unit, the week warning, the prior chip).

## The review screen

`view/review_screen.rs` builds the screen of one change under review, as the kind `review-screen` (the Review preset fills it). `review-screen/subscribe` takes a view and either `session` (the code an agent changed against its branch's base: the hunks of `work/changes`, each with the reason its provenance records) or `doc` (a spec or plan against its last reviewed base, `from`: a git blob id; the document as the last commit has it when none is given). The rows come in this order: **what changed** (a file row, its hunks and their lines), **the effect on tasks** (`review/effects`: one line per task, the kit's `StatusDot` with its word, "not started" being `Idle`, then the effect sentence), **the reason** per hunk ("No reason recorded" when there is none), then the actions: Accept, Request changes, and a note that merges and pushes go through their cards. Hunks carry `drgnx-review-hunk` (path, index, hash, session) and the buttons `drgnx-action`. A client accepts a hunk with `review/mark` under the path `PATH#INDEX` and its own hash, marks it pending and steers the agent through `agents/send`, and sends a note through `agents/send` (queued, never a cancel); the native Review page is lane V's V7. The whole-file accept of the review view marks every hunk of the file, then the file. Request changes and the hunk marks need an agent session; a document's screen shows the change and its effects, and has no agent to steer yet.

## The Agents side

`view/agents_side.rs` is the Agents side's model: one `Card` per session (its mark, task, provider, state line, progress and one button: Answer for what needs you, Review for edits ready, Open otherwise), needs-you first, then running, then the rest by last activity; "Earlier" holds the five newest past sessions and an `All ›` row. A card is a few rows keyed `card:SESSION:N`, so one session's change patches only its card's rows. `agents_on(entries, path)` is the sessions working on a path, for the chip "an agent is working here". The rows are plain text until the kit draws the cards. `agents/side/subscribe`, `agents/side/set` (refresh) and `agents/side/close` serve the view: the live sessions come from the hub's table (a later start counts as more recent), the "Earlier" ones from the past-sessions index of Claude Code and Codex, and every session's emit patches the cards that changed.

## Proposals in the viewed file

The hub's `agents/buffer/watch` frame (and its deltas) carries `proposals` beside `agents` and `gutter`: for each live session working in its own worktree (not paired: a paired agent's writes are in the buffer itself), the hunks of its diff of that file against its base, each `{session, op, index, start_line, end_line, text, reason}` (`editor/proposals.rs`; `op` and `reason` stay empty until the edit history records the cause of an agent write). A client accepts a proposal with `review/mark accepted` (which reaches the user's checkout through the merge) and reverts it with `history/revert/hunk` in the agent's worktree; a proposal is drawn after its last line as a diff block (the file, `+N`, the agent's session and reason, the added lines, Accept and Revert).

