# Settings

drgnx reads its settings from TOML files. Every setting has a key of the form `<area>.<rest>`
(`search.battery-gpu`, `runners.jobs-overlay`, `recordings.root`), a shipped default, and a value that comes from the
first level that sets it.

## The page

`Ctrl ,` (`C-c ,` with the Emacs keys), or Settings in the card of commands, opens the settings in a tab. A second
use shows the tab that is open in that window. The page is made from the list of settings, so each setting is in it.

- **Search** finds the title, the key, the text and the value. `@modified` shows what you changed, `@overridden`
  what the chosen place sets and another wins over, `@source:machine` what comes from one place.
- **Places:** a change goes to User, Machine, Project (your own file for the project) or Shared (the file of the
  repository). A window with no project has User and Machine.
- A switch and a choice write at once. A number or a text writes at Enter; a number also writes when you leave the
  field. The control shows the new value when the hub has written it; a refusal is below the control.
- **Reset** takes the setting out of the chosen place. "Effective: ... from ..." opens the file that wins.
- The five settings of each kind of text are one row that opens.
- With no hub the page shows only the editor's own settings, and a change holds until you close drgnx.

The keys of the page, while no field has them: `/` the search, `t` the next place, `g` the next group, `r` Reset.

## The levels

Highest first, so a higher level wins over a lower one:

| Level | Where | Whose |
|---|---|---|
| override | the editor's open session (`config/settings`) | the user, for this session |
| project-local | `<config>/projects/<id>/settings.toml` | the user's own file for one project, never committed |
| project | `<repository>/.drgnx/settings.toml` | the team: committed with the repository |
| machine | `<config>/machine.toml` | this machine |
| user | `<config>/settings.toml` | the user, everywhere |
| default | shipped with drgnx | drgnx |

`<config>` is drgnx's config folder (`$XDG_CONFIG_HOME/drgnx`). A project's `<id>` is the first 16 hex digits of the
sha256 of the main checkout's real path, so every worktree of one repository shares one project-local file. The file
carries a comment, `# root = "…"`, that says which folder it is for.

### An edit applies at once

Edit any of these files while drgnx runs and the new value is in effect as soon as the system tells drgnx about the edit: no restart, no new
session. A file that does not parse keeps the values it last held, and drgnx tells you the problem in a notice.

This stays so when you remove or rename drgnx's config folder and make it again. If you rename a folder above it (for
example `~/.config`), drgnx reads the new files when the next session starts.

### Project and project-local

Both hold settings for one project. The project file is the team's: whoever clones the repository gets it, so it may
only hold what a repository is allowed to decide (the next section). The project-local file is yours: it is never in the
repository, and it is not restricted, so anything you could put in your user file you can put there for one project.

## What a repository may not set

A repository is not you. Its `.drgnx/settings.toml` may not change what an agent or a job runs, the sandbox, the
providers and their keys, the grants, a runner or a machine resource, and it may not name a path outside the project.
The hub skips such a key with one notice and tells you which. Set it in your own project-local file instead.

| Key | A repository may set it? | Why |
|---|---|---|
| `agents.profiles` | no | what an agent runs: a command and its environment |
| `agents.default` | no | picks which profile an agent runs |
| `agents.mcp` | no | what an agent runs: the servers it gets |
| `agents.routes` | no | picks which profile does a job's role |
| `agents.openrouter` | no | decides where an agent's requests, and your key, go |
| `agents.allow-unsandboxed` | no | turns the sandbox off |
| `agents.start-env-names` | no | lets an agent start with chosen environment variables |
| `agents.trace-opens` | no | what the sandbox traces |
| `agents.history` | no | reads and indexes the other CLIs' past sessions, which are yours |
| `agents.history-days` | yes | how far back history reaches |
| `agents.history-providers` | no | chooses whose sessions are read |
| `ai.providers` | no | where requests, and your keys, go |
| `ai.roles` | no | which provider answers a role |
| `ai.writing-style` | yes | picks one of the styles that exist; it adds no text ([writing style](writing-style.md)) |
| `agents.matrix` | no | the grants matrix: what an agent may do unasked. Its rows include the job and runner controls: `job.move`, `job.force` and `job.send-mode` (allowed for a manager and a worker by default, asked under the cautious preset), `job.urgent` (the manager's), and `runner.switch` and `runner.bench` (never for an agent by default). A `never` cell blocks one for a role, a named agent or a project; an `allow` cell for a role opens it (a named agent's cell only tightens) |
| `agents.away-after`, `agents.wait-refusals`, `agents.close-idle-after`, `agents.checkpoint-cap`, `agents.silent-after` | yes | pacing of the project's own agents |
| `agents.after-exit` | no | a spend guard: relaunch starts agents unasked |
| `agents.relaunch-limit` | no | a spend guard: a repository may not raise it |
| `agents.programs` | no | decides what a program of an agent may do |
| `agents.outside-manager` | no | decides whether an outside manager starts hub-run workers |
| `agents.clear-trigger`, `agents.clear-keep`, `agents.clear-at-least` | no | decide what the gateway cuts from an agent's context |
| `agents.ended-days` | yes | how long ended sessions are kept |
| `agents.net-hosts` | no | the hosts a granted network reaches |
| `agents.container-images` | no | the images a job runs in |
| `agents.repeat-limit`, `agents.no-progress-tokens` | no | a spend guard: a repository may not raise it |
| `agents.manager-context` | yes | when a manager hands over |
| `agents.model-prices` | no | the prices the budgets count with |
| `agents.browser-program` | no | a program outside the project by nature |
| `agents.browser-local-ports` | no | the local ports an agent's browser may reach |
| `agents.browser-deny-hosts` | no | the hosts an agent's browser may not reach |
| `agents.browser-max-message` | yes | a size limit on what the browser returns |
| `agents.browser-idle`, `agents.browser-once-window` | yes | pacing of the browser |
| `agents.session-memory`, `agents.browser-memory-high`, `agents.job-memory` | no | a resource limit of the machine |
| `agents.plugins` | no | what an agent runs: the plugins in its hooks |
| `agents.hook-rules` | no | what an agent runs: hook rules |
| `agents.hook-rules-off` | no | switches off your hook rules |
| `agents.hook-exempt` | yes | a project's own logs and scratch files |
| `agents.record-folders` | yes | only narrows what an agent writes in the project |
| `agents.hook-search` | no | switches the shell hook's search rules off |
| `agents.local-builds` | no | decides whether an agent may build on this machine |
| `agents.check-command` | no | a command the hook's refusals tell an agent to run |
| `agents.remote-commands` | no | names the commands the hook lets a build through |
| `agents.hook-generators` | no | names the commands whose file changes the hook reports as a generator's |
| `agents.hook-stop-decisions` | no | chooses which agents are asked for decisions at their stop |
| `runners.send` | no | sends jobs to other machines |
| `runners.heavy` | no | decides which jobs leave the machine |
| `runners.image` | no | the image a runner uses |
| `runners.weight` | no | how a job is weighed for a runner |
| `runners.project-visibility` | no | what a runner sees of a project |
| `runners.shared-overlay` | no | what a runner shares |
| `runners.job-keys` | no | the keys a job may name |
| `runners.mac-tools`, `runners.mac-toolchains` | no | what runs on a Mac runner |
| `runners.origin-key` | no | the key a runner trusts |
| `runners.jobs-overlay` | no | what a runner's jobs overlay |
| `jobs.wait-limit` | no | how long the machine's queue holds a job |
| `jobs.quiet-minutes` | no | when the machine's queue calls a running job quiet |
| `jobs.checks-shown` | no | how many ended checks the checks list shows |
| `jobs.manifests-per-key` | no | how many manifests of recorded reads the machine's job store keeps |
| `jobs.sizing` | yes | a team's choice to make the sizing rules safer (a less safe value is ignored); a retry count it sets may only be lower, and the reserve keys (`reserve-mib`, `reserve-threads`) are a machine's own: a project never sets them. The keys are in `docs/guide/jobs.md` |
| `recordings.root` | no | a folder outside the project |
| `records.adopt` | yes | a team's choice about its own record files |
| `store.group-limit`, `store.work-db-group-limit` | no | how the machine's hub stores and work.db commit |
| `work.only-user-closes` | no | decides who may close your tasks |
| `work.loop-records-need-manager` | no | decides who may write the loop's records |
| `work.integration-branches` | yes | a team's choice of the branches its merges land in |
| `work.flake-proof-runs` | yes | how many green runs prove a flake fixed |
| `workbench.seen-max-calls` | no | how many calls the hub keeps what it told an agent |
| `workbench.format-command` | no | a command the hub runs on your machine |
| `workbench.file-rules-command` | no | a command the hub runs on your machine |
| `merge.coarse-above` | yes | a team's choice of the size above which a merge is judged by lines |
| `streams.retention-days` | no | how long the hub keeps the logs of merged and closed streams |
| `streams.mirror-remote` | no | the one remote the stream mirror branches are pushed to |
| `sandbox.proxy-pinned-addresses` | no | what the sandbox's proxies reach |
| `search.model-mirror` | no | where models are downloaded from |
| `search.builtin` | yes | whether the built-in model embeds the project |
| `search.rules` | only stricter | the project's own include, ignore and no-embed lists: they join yours, and your line wins ([which rule counts](search.md#which-rule-counts)) |
| `search.off` | only stricter | a repository can put its search off; it cannot put it on when you put it off |
| `search.history-vectors` | yes | whether the commit messages of the project's history get vectors |
| `search.base` | inside the project | the checkout the search base is built from: a path inside the project only, also after its links are followed |
| `search.cache-cap` | no | a resource limit of the machine |
| `search.battery-engine`, `search.gpus`, `search.battery-gpu`, `search.no-gpu`, `search.rerank` | no | a machine's power or GPU choice (`search.rerank`: whether the local reranker, on the GPU, reorders the top 30 of a search; off until the eval says it earns its place) |
| `search.gpus-noticed` | no | what you answered |
| `search.cpu-limit`, `search.memory-limit`, `search.vram-limit`, `search.gpu-busy`, `search.engine.keep-warm`, `search.fresh-ms` | no | a resource limit of the machine |
| `search.ignore-rules` | no | whether dot paths (except `.drgnx/`, `.githooks/`, `.cargo/`) and secret files are left out of the index |
| `retention.outbox-days`, `retention.req-days`, `jobs.ended-days`, `retention.job-check-days`, `retention.disk-evictions-days`, `retention.disk-evictions-rows`, `retention.graph-event-days`, `retention.event-days`, `retention.event-rows`, `retention.step-detail-days`, `retention.step-days`, `retention.spend-days`, `retention.message-days`, `retention.answer-days` | no | what the hub's stores keep |

An editor override of one of the "no" keys is not applied at once either: the hub holds it and asks you first.

## Reading and setting from a terminal

```
drgnx settings get KEY [--project DIR] [--json]
drgnx settings set KEY VALUE --level user|machine|project|project-local [--project DIR] [--json]
```

`VALUE` is JSON (`30`, `true`, `["a", "b"]`, `"text"`); text that is not JSON is taken as a string. The hub checks it
with the setting's own decoder and refuses a value that does not fit, naming where in the value the mistake is. At the
`project` level a key from the table above that a repository may not set is refused, with its reason. The level's
file and its folder are made on the first set (a fresh install has no config folder yet).

### Why do I have this value?

`drgnx settings get KEY` answers it. It prints the value in effect, where it comes from (the level and the file),
and then every level that sets the key, the winner first, ending with the shipped default:

```
$ drgnx settings get agents.history-days --project .
agents.history-days = 30
from project <repo>/.drgnx/settings.toml:4
  project       30  (<repo>/.drgnx/settings.toml)
  user          60  (<config>/settings.toml)
  default       90  (shipped default)
```

Without `--project` only your levels (user, machine, default) count. A key a repository may not set is never listed at
`project`: the hub skips it.

## Settings worth knowing

- **`agents.programs`** (default `count`): what the hub does when a program of an agent asks for an act that only you
  do, and the editor has a place for that act. `count` lets it through and counts it (`drgnx agents hook stats`);
  `refuse` refuses it. A card is never answered by a program of an agent, and it approves no task, with either word
  (see [outside agents](outside-agents.md#commands-with--in-claude-code)). It is yours only.

- **`agents.outside-manager`** (default `true`): when it is on, an outside agent that you bound as a `manager` starts and
  steers hub-run workers with the manager tools (`agent_start` and the others; see [outside agents](outside-agents.md)).
  When it is off, those tools refuse it and say that this setting is off. It is yours only: a repository cannot set it.

- **`agents.clear-trigger`** (default `60000`), **`agents.clear-keep`** (default `4`) and **`agents.clear-at-least`**
  (default `10000`): the gateway's rule for the old tool results of a hub-run agent. From `clear-trigger` input tokens on,
  the results of all but the newest `clear-keep` tool uses go, except the results of the tools that keep theirs (`work`,
  `memory`, `hub`, `tx`; each result carries its mark). An Anthropic upstream clears them itself (and must free at least
  `clear-at-least` tokens); another upstream gets them masked by the gateway. After a clear the hub sends the agent the
  full text of a range again, not "unchanged". At 80 % of `clear-trigger` the agent is told once to write down what it learned
  (`memory op=write`) before the next clear. They are yours only: a repository cannot set them.

- **`work.loop-records-need-manager`** (default `false`): when it is on, only a manager writes the loop's records
  (`dispatch`, `work op=ruling`); a worker's call is refused. It is yours only: a repository cannot set it.

- **`work.only-user-closes`** (default `false`): when it is on, an agent's `done` on a task is only a proposal; you
  close it. Set it for every project at the `user` level, or for one project in its project-local file (a project's
  own value wins):

  ```
  drgnx graph settings only-user-closes on
  drgnx graph settings only-user-closes off --project ~/work/app
  ```

- **`work.integration-branches`** (default `["rel/0.1.0", "main"]`): the branches a merge of the merge queue lands in.
  When a repository's refs move, a queued merge whose head is in one of them is marked landed, and the tasks waiting
  for it to land are ready (`drgnx queue list` shows the queue). A plan's ledger branch counts as merged once it is
  in one of them. Each project has its own value: the hub takes the project of the repository that the merge is in. When
  that project's settings file cannot be read, or its entry of this key is refused, no merge is queued or judged until
  you repair the file; the message names the file and the line. After the repair, the waiting merges are judged at once.

- **`work.flake-proof-runs`** (default `3`): how many green runs after `drgnx flake fixed TEST COMMIT` prove a
  flake fixed. A failure before then opens it again. Each project has its own value. While the project's settings file
  cannot be read, a green run does not count, and a failure is still kept.

- **`workbench.seen-max-calls`** (default `40`): the hub keeps which ranges of code it sent under each agent key, and
  drops a range that was sent this many calls ago (or more). A `code op=read` answers the text every time, because the
  agents of one session share one key ([the workbench](workbench.md)). So an agent's read does not change with this
  value.

- **`workbench.format-command`** and **`workbench.file-rules-command`** (default none): a command line that `tx check`
  runs over the files that the agent's overlay changed, in the worktree's folder. The format command gets the file's
  text on its stdin and the file's path as its last argument; it prints the formatted text, and a changed line that
  differs from it is a problem of the verdict (`not formatted`). The rules command gets the path as its last argument;
  when it ends with a non-zero status, each line it said on its stderr is a problem (a failure with no line is one
  problem too). A command that does not start, or runs more than 30 seconds, is a problem of the verdict, never a pass. With no command, the verdict says `not set`.
  A repository's own file never sets them: they run on your machine.

- **`merge.coarse-above`** (default `8388608`, 8 MiB): the size in bytes above which two streams' merge of a file is
  judged by whole lines, not by chars. The merge then tells you so in its notice. A stream may set its own value.

- **`streams.retention-days`** (default `90`): how many days the log of a merged or closed stream is kept before the
  hub compacts it.

- **`streams.mirror-remote`** (default none): the name of a git remote of your repository. The hub keeps a branch
  `stream/<task>` for each task's stream. With no remote named here, these branches stay on your machine and nothing is
  pushed. With a name, only those branches go to that remote, and only after the repository's own `pre-commit` hook
  has passed on them. A repository's own settings file cannot set it.

- **`records.adopt`** (default `true`): whether a folder's record files (plans, specs, notes) are adopted. It is turned
  off for a folder by `records/forget-root`, which writes it to that folder's project-local file; it comes back on with
  `adopt: true` on the next import. A team may also set it in the repository.

- **`agents.after-exit`** (default `"wait"`): what a session does when its agent's process exits on its own (not
  closed, stopped or killed by the hub). `wait` keeps it as `exited`: your next message, or `agents/resume`, starts the
  agent again on the same session, and stop or kill ends it. `end` ends it. `relaunch` starts the agent again at once,
  at most **`agents.relaunch-limit`** (default `3`) times in ten minutes; past that it waits as `wait` does.
  **`agents.ended-days`** (default `7`) is how long an ended session's row is kept; older ones go at the hub's start.

- **`ui.theme`** (default `"dark"`): the editor's theme, `dark`, `light` or `high-contrast`. A change shows at once in
  every window. A name that is no theme keeps the theme you have (at the start: `dark`), and the editor's log says so.

- **`keys.profile`** (default `"vscode"`): the keys of the editor, `vscode` or `emacs` ([turn on the Emacs
  keys](typing.md#turn-on-the-emacs-keys)). A change works at once in every window. A name that is neither keeps the keys you
  have, and a notice says so.

- **`render.gpu`** (default `"auto"`): whether the editor may use the graphics card. `auto` lets it decide per change
  (an animation or a wide blur goes to the card; typing stays on the processor), `never` never wakes the card (a wide
  blur is then not drawn when it cannot keep the frame rate), `always` sends every drawn change to the card once it is
  ready. The card is made only when a change needs it and is let go 2 seconds after its last use.

- **`render.flash-damage`** (default `false`): tints each changed rectangle by what drew it: blue for the processor,
  green for the compositor (a move, a crop or a fade), the attention colour for the graphics card. For finding out why
  a frame was slow.

- **`text.antialias`** (default `"auto"`): `auto` draws text with subpixel (LCD) masks where they cannot be wrong and
  grey elsewhere; `lcd` asks for them on macOS too; `grey` never uses them. Subpixel masks need an opaque background, an
  output that is not rotated and that reports its subpixel order (or **`text.lcd-order`**, default `"auto"`: `rgb`,
  `bgr`, `vrgb` or `vbgr` for an output that says nothing), and a layer that the graphics card does not move or fade.
  The masks follow the panel's horizontal order (`rgb` or `bgr`); a panel with vertical subpixels (`vrgb`, `vbgr`)
  gets grey text.
  **`text.gamma`** (default `1.0`, 0.5 to 3.0) and **`text.stem-darkening`** (default `false`) tune how heavy text
  looks. Each change applies at once: the glyphs are drawn again in every window.

A value that you notice is a setting. These change at once, in each window:

| Key | Default | What it is |
|---|---|---|
| `editor.tab-size` | 4 | Columns of a tab, and the indent of a file that has none. A project may set its own, which its files use when the hub runs |
| `editor.line-numbers` | `true` | The numbers beside the text of a file |
| `tabs.preview` | `true` | One click shows a file in the preview tab, which the next file replaces |
| `editor.cursor.blink`, `.blink-time`, `.width` | `true`, 530, 2 | The cursor. It does not blink while the desktop asks for less motion |
| `editor.cursor.most` | 10000 | Cursors of one view |
| `editor.copy-limit` | 8 | MiB of one copy |
| `keys.chord-wait` | 2000 | ms that a chord waits for its next key |
| `ui.double-click-time`, `-distance`, `ui.drag-distance` | 500, 4, 4 | The mouse |
| `ui.left-panel.fold-below` | 800 | px of the centre below which the left panel folds |
| `notices.shown`, `notices.listed` | 3, 50 | Notices on the screen and in the list |
| `recent.projects`, `.files`, `.commands`, `.closed-tabs` | 50, 50, 20, 20 | What drgnx remembers |
| `palette.found`, `history.found` | 200, 1000 | Most results |
| `places.projects`, `places.windows` | 50, 8 | Projects, and windows of each, whose places are kept. A lower number takes the names from the disk at once |
| `compare.lines-before`, `.lines-after` | 1, 2 | Lines around a change in a comparison |
| `agents.panel.last-steps`, `.change-lines`, `.message-rows`, `.output-lines`, `.earlier`, `.last-lines` | 3, 2, 8, 200, 50, 4 | The Agents panel |

## The disk

The `disk.*` keys set how much disk drgnx keeps on each machine and what goes first when space runs short (see
[Runners](runners.md)). The hub resolves them and sends each runner its policy; the runner plans its own disk. Each key
takes its value from its own level, so a machine file that sets `disk.total` leaves a `disk.kinds.output.style` of your
user file alone.

- **Floors.** `disk.stop-floor` (default 2 % of the disk, between 2 GB and 20 GB), `disk.clean-below` (8 %) and
  `disk.clean-to` (`"+4%"`: `clean-below` plus 4 %). Floors out of order fall back to the built-in three, with a notice.
- **Budget.** `disk.total` (`"auto"`: half of a dedicated runner's disk, a quarter of a shared machine's), `disk.reserve`,
  `disk.share-copy-cap` (default 2 GB: where the file system neither clones nor overlays, a new
  output folder is a plain copy only up to this size, else it starts empty), `disk.stack-max` (default 8, and 2 or more: a
  build's result of this many parts becomes one flat folder of links, so the parts of older builds can go; a file system that
  stacks fewer lowers it), `disk.unset-floor` (default `"20%"`: the part of a kind's budget kept for projects that set no
  share), `disk.report-paths` (paths to size and show, never to remove).
- **Pace.** `disk.max-removals` and `disk.max-pass` (a removal pass stops at this many items, or after its next item when
  it is over this time; the next pass goes on), `disk.pace-io`, `disk.pace-max`, `disk.idle-delay`,
  `disk.keep-uncollected`, and `disk.check` (`"auto"`, `"events"` or a time). `disk.first-check` (default 60 s) is when a
  runner's first free-space check comes after its start; `disk.measure-budget` (5 s) bounds the time one check spends
  sizing new items (the rest wait for the next), and `disk.foreign-budget` (5 s) the time a report spends sizing
  `disk.report-paths`. A mirror (`git/`) that no job used for 14 days goes (`disk.kinds.mirror.max-age`).
- **Kinds.** `disk.kinds.<kind>.style` (`value`, `lru` or `never`), `.max`, `.max-age`, `.keep-newest`, `.keep`,
  `.min-age`, `.half-life`, `.cost-prior`, and `.share` for the kinds that stand for a budget class. The kinds are the
  ones `drgnx runner disk` lists (`artifact`, `image`, `output`, `job-folder`, `model`, `debug-run`, `shadow-repo`,
  `vector-cache`, ...). A finished job's folder goes at the end of a later job once it is older than
  `disk.kinds.job-folder.keep` (a day), also while other jobs run.
- **Backups.** The `disk.kinds.store-backup` keys set the one rotation of every backup copy drgnx keeps (the nightly
  copies of the work database, the records backups, the update's backup sets): `.keep-newest` is the newest daily copies
  (default 7), `.keep-weekly` the Sundays besides them (4), `.keep-sets` the update's sets (3) and `.max` what those sets
  may use together (5 GB, a size in bytes). The disk engine lists the backups and never removes one; the backup code does.
  An update, which runs while the hub is stopped, uses the built-in numbers. The files that `drgnx store reset` and
  `restore` replaced (`<data>/backup/replaced/`, [Store files](stores.md)) are in no rotation: you delete them.
- **Step snapshots and the vector cache.** The disk engine lists the shadow repositories of the step snapshots
  (`shadow-repo`) and Hrafn's vector caches (`vector-cache`) with their sizes and never removes one; their owners keep
  them under `agents.checkpoint-cap` and `search.cache-cap`.
- **The runner's blob store.** A runner keeps each file of its committed artifacts once, in `blobs/` under its folder
  (`blobs`): an artifact's file is a hard link of its blob, so two artifacts that hold one file hold its bytes once.
  Each byte is counted once, where its removal frees it: a file that one artifact holds (with its blob) counts under
  that artifact, a file that two artifacts or more hold counts under the `blobs` item. The store's bytes count in the
  `artifact` budget, so that budget binds, and the engine frees them by removing the artifact copies by value; it never
  removes the store itself: a blob goes when the last artifact copy that holds it goes.
- **One machine.** `disk.machine` is a table by machine name; its keys are the ones above without `disk.`, and its
  `kinds` table is `kinds.<kind>.<field>`. It wins over the global keys, for that machine only.
- **A project's share.** In your project-local file, `disk.share` (every kind) or `disk.kinds.<kind>.share` gives the
  project a child share of that kind's budget. A project whose files set none shares what is left. The kind's own key
  wins over `disk.share` at one level.

A repository's own settings file (`.drgnx/settings.toml`) may only **lower**: `max`, `max-age`, `keep-newest` and a
`style` other than `never` of a kind. A value above yours is clamped to yours, and any other `disk.*` key there is
ignored; each case is one notice that names the key and both places. No `disk.*` key can be changed by an agent.

## Retention

Every table of the hub that grows has a bound, so the files stay small and the hub's start stays fast. Each key is a
whole number of days (or rows, where the name says so) of at least 1. Each store prunes at the hub's start and once a day
(the job store once a day only, so a start soon after the last one is fast);
a row that is still needed stays whatever the key says. A repository's settings file cannot set any of them.

| Key | Default | What it bounds |
|---|---|---|
| `retention.outbox-days` | 7 | acknowledged and lost outbox rows (a pending row never goes) |
| `retention.req-days` | 7 | the kept outcomes of commands, for a replay (keep at least the clients' retry horizon) |
| `jobs.ended-days` | 7 | an ended job and its history |
| `retention.job-check-days` | 7 | ended checks (an open check never goes) |
| `retention.disk-evictions-days` | 30 | the records of removals on a runner's disk, and of what each job did on it (`drgnx jobs disk`) |
| `retention.disk-evictions-rows` | 50000 | the most of those records; the oldest go first |
| `retention.graph-event-days` | 14 | the resource graph's events (the state just before the cut is kept) |
| `retention.event-days` | 30 | events of the work log (questions, answers and decisions never go, and no event a live cursor has not read) |
| `retention.event-rows` | 100000 | the most events kept; the oldest unprotected go first |
| `retention.step-detail-days` | 90 | the detail of the steps of ended sessions |
| `retention.step-days` | 180 | the steps of ended sessions (a step a history operation names stays) |
| `retention.spend-days` | 90 | spend rows; older rows are summed into one row per day, job, task, agent, provider and model, so a budget's sum does not change |
| `retention.message-days` | 180 | sent messages; older ones are first appended to `<data>/archive/messages-YYYY-MM.jsonl` (queued and sending ones never go) |
| `retention.answer-days` | 30 | the command, the paths and the folder of an answered permission question; the answer and its time stay. A value under 30 counts as 30, because the counts of a project's rules look back over 30 days |

## Language servers

The hub runs language servers with these keys. All of them are the user's: a repository's file sets none of them.
See [Language servers](servers.md).

| Key | Default | What it says |
|---|---|---|
| `servers.here` | false | whether servers may run on this machine |
| `servers.idle-stop` | 10 | minutes without a use after which a server ends |
| `servers.restarts` | 2 | how often in 10 minutes a server that ended by itself starts again |
| `servers.wait` | 20 | seconds one question waits for a server that starts |
| `servers.each` | empty | by server id: `on`, `command` (a full path and arguments) and `memory` (MiB) |
| `servers.project-code` | empty | the project folders whose servers may run the project's own code |
