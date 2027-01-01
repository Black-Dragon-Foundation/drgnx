<p align="center"><img src="docs/assets/banner.jpg" width="100%" alt="The drgnx dragon, wings spread"></p>

# drgnx

**A native code editor, written in Rust, with agents at the centre of the work.** No Electron was harmed, because none
was used. By the Black Dragon Foundation.

<p align="center"><a href="https://github.com/sponsors/Black-Dragon-Foundation"><b>♥ Sponsor drgnx on GitHub</b></a></p>
<p align="center"><a href="https://buymeacoffee.com/upmanyu"><img src="docs/assets/buy-me-a-beer.gif" width="220" alt="Buy me a beer"></a></p>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/editor-agents-dark.png">
  <img src="docs/assets/editor-agents-light.png" alt="The window of drgnx. The Explorer is at the left, a Rust file in the middle. At the right is the list of agents: one asks a question, two work, one is done. Under the list are the last steps of the selected agent and a field to write to it.">
</picture>

> **Status: early, and you can use it.** drgnx is an editor for Linux on x64 now, and we use it every day to build drgnx
> itself. It has no package yet: you [build it from source](#getting-started). The editor for macOS comes before
> version 1. [What does not work yet](#what-does-not-work-yet) is a list on this page, not a surprise after the install.

## Contents

- [Your editor should not be a web browser](#your-editor-should-not-be-a-web-browser)
- [Goals](#goals)
- [What works today](#what-works-today)
- [What does not work yet](#what-does-not-work-yet)
- [Architecture](#architecture)
- [Crates](#crates)
- [Getting started](#getting-started)
- [Roadmap](#roadmap)
- [What is in this repository](#what-is-in-this-repository)
- [Licences](#licences)
- [Support drgnx](#support-drgnx)
- [Contributing](#contributing)
- [Security](#security)

## Your editor should not be a web browser

Somebody looked at a blinking cursor and thought: "This needs Chromium."

VS Code is an [Electron application](https://code.visualstudio.com/blogs/2022/11/28/vscode-sandbox). It is a web page
that brings its own web browser, so that it can show you a text file. Then came the age of AI, and with it a wave of
brave new code editors. Many of them have the same secret recipe:

1. Fork VS Code.
2. Add a chat panel.
3. Change the icon.
4. Announce the future of programming.

We looked for step 5, where somebody writes an editor. We did not find it.

A fork gets everything for free, the ceiling too. It has the same browser inside, the same process model and the same
memory appetite. The agent sits in a side panel, like a guest who may talk but must not touch the furniture. It searches
with `grep`, it builds wherever it stands, and it forgets everything when the session ends.

drgnx takes the unfashionable way: we write the editor.

| | The usual recipe | drgnx |
|---|---|---|
| Foundation | A web browser in a trench coat | Native Rust, from the text core to the pixels |
| Browser engines included | One for each app. Collect them all | Zero. You have a browser already |
| JavaScript runtime | Naturally | No. A language is a few files of text, and the parts of the window are Luau |
| The agent | A chat panel with ambitions | A user of the editor, with its own commands, history and sandbox |
| Search for the agent | `grep`, and hope | One engine for exact text, symbols and meaning, on your GPU |
| Builds and tests | Your laptop, and its fan | Your own machines, with a queue, limits and a memory |
| "Why is it slow?" | Restart it | `drgnx jobs why J` gives the reason |

To be fair: VS Code is a very successful program, and other people write native editors too. Some of our code comes
from Zed, and we say thank you in [THIRD_PARTY.md](THIRD_PARTY.md). Our quarrel is with the idea that a text
editor needs a browser, and that a fork with a chat panel is a new editor.

### It looks after your text

An editor has one job before all others: the text that you typed is still there tomorrow.

- **Undo has no bedtime.** It goes on after a save, a close and a restart. Your changes stay on your computer for 90 days,
  and the History shows each one, with those of your agents.
- **Undo knows who wrote what.** It takes back your own changes. What an agent did in the same file stays.
- **It opens as you left it.** The tiles, the tabs, the cursors, the folds, the text that you did not save, and the
  message that you did not send.
- **It never saves over a surprise.** When another program changed the file, the save is refused and says so. Your text
  stays in the window.
- **Nothing that you delete is gone at once.** The Clipboard has what you copied and cut, and what you deleted.
- **Except when you want it gone.** "Delete a text" finds a text at every place where drgnx keeps it. A private file
  has no history at all.

### Your machines are the build farm

You own computers. They are bored. A **runner** is any machine that you reach through SSH: the desktop under your
table, a server, a Mac. drgnx sends your builds and tests there and leaves your laptop alone.

- **Type while it builds.** A check freezes your worktree once. Every stage runs on that copy, whatever you break
  meanwhile.
- **The fastest build is the one that does not run.** A recent pass on the same tree is reused. If another check already
  runs the same stage, yours joins it.
- **It learns.** The runner knows from earlier runs how much memory a job needs, and it fills the machine with that
  knowledge. You do not have to guess a number in a YAML file.
- **It is polite.** If memory gets short, it can pause a less important job, move its memory to swap and let it go on
  later. It does not simply shoot the largest process and call that scheduling.
- **It explains itself.** `drgnx jobs why J` says what a job waits for, and what that waits for. "Pending" is not
  an answer.
- **It cleans its room.** A runner removes only what drgnx made there, and nothing that is in use.
- **It works for any project.** The pack in `.drgnx/jobs.toml` names no language and no tool. Every command in it is
  yours.

We run this on ourselves: more than 17,000 tests, on one desktop under a table. No cloud bill, no minutes to buy, no
spinner with a motivational quote.

### Search that does not lie

Most code search has two moods: fast and out of date, or correct and tomorrow. Hrafn, our search, has one engine for
exact text, regular expressions, symbols and meaning.

- **It knows your mess.** It reads the git state before it answers. Your uncommitted changes and your worktree are in
  the answer.
- **It is exact, or it says that it lags.** It names the reason, and the files where it knows them. We think that a tool
  that says "I do not know yet" is worth ten that smile and guess.
- **Your GPU does the work.** The vectors come from an engine on your own graphics card: CUDA, ROCm, Metal or Vulkan. It
  never sneaks onto your CPU unless you say so.
- **It keeps your secrets.** A file on your deny-list is in no answer. If that list is broken, the search stops and
  tells you. It does not shrug and show everything.
- **Agents use the same engine.** One `symbols` call answers what took several greps. Your agent spends its tokens on
  the work, not on reading your whole repository aloud.

### Agents with a job, not a chat window

- **They ask, you answer.** A question of an agent shows the whole command, or the changed lines. You allow it once, in
  this chat, or in this project, and the card says what a rule covers before you say yes.
- **Every change has a way back.** The review shows what an agent changed, file by file. You keep a change or take the old
  text back: one change, a file, a step, or all of its work. Your own changes in the same file stay.
- **A real sandbox.** The operating system enforces it: bwrap, Landlock and seccomp on Linux, Seatbelt on macOS. "Please
  do not delete my home folder" is not a security model.
- **A memory that you control.** An agent can propose what it learned. It counts only after you confirm it.
- **Your choice of agent.** Claude Code, Codex, Kimi Code, opencode and others run in the panel. An agent in a terminal
  can use the same tools.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/editor-review-dark.png">
  <img src="docs/assets/editor-review-light.png" alt="The review of an agent's changes. The files stand at the left, and those to look at first are at the top. At the right are the changed lines of one file, with the buttons Keep and Undo at each change.">
</picture>

### What we do not brag about yet

- **Speed.** Numbers come on named hardware, beside the other editors, and measured in the same way. Until then, a claim
  would be marketing, and there is enough of that in this business.
- **Code edits for agents:** one call that changes many places in many files, checked before it is written. It is built,
  and we test it on ourselves first.

### How we build it

- **Records** for tasks, plans, notes and memory, which people and agents read and change through the same tools.
- **Standards from the first day.** Each cross-cutting concern (errors, time, files, processes, settings, commands)
  has one owning crate, and a lint rejects every other way.
- **drgnx builds drgnx.** Its agents write here, its runners test here, and its search answers here. When it annoys
  somebody, that somebody is us.

## Goals

1. **Agents at the centre.** Agents work in the editor as people do: through the same commands, with their own
   cursors, history and review, in a sandbox, with any model.
2. **Huge projects and huge files.** Opening, searching and editing stay fast in very large repositories and in files
   of gigabytes.
3. **A multi-window workbench.** One project across several windows and displays, with layouts you arrange and keep,
   and zoom at every level.
4. **Extensible to the core.** Every feature is a command you can find, inspect, redefine and bind, live, through
   one extension API: WebAssembly components for packages and Luau for configuration and quick extensions.
5. **Light on resources.** A fast cold start, no work when idle, and a small memory footprint, measured on every
   change against set budgets.

## What works today

drgnx has two halves. The **editor** is the window. The **hub** is one background service for each user: agents, jobs,
search, records and stores live in it, so they go on when you close the window. Each section below names where to start
and the guide page that has the details. The keys are those of VS Code; [the Emacs keys](docs/guide/typing.md#turn-on-the-emacs-keys)
are one command away.

### The editor

```sh
drgnx ~/src/myproject      # open a folder
drgnx notes.md             # open a file
```

- **Text:** several cursors, find and replace, folds, comment lines, words and lines to move and copy. See [type in a
  file](docs/guide/typing.md).
- **Tiles and windows:** split, stack, swap and resize tiles, and save an arrangement. Drag a tab to a side of a tile, and
  a mark shows the tile that you get. Drag it to another window of the project, and it goes there. The windows of one
  project share the text that you did not save. See [tiles](docs/guide/tiles.md) and [zoom](docs/guide/zoom.md).
- **Keyboard:** `F6` goes from part to part of the window, and the tiles and the panels have their own keys.
- **Find your way:** the [Explorer](docs/guide/explorer.md), and one [search field](docs/guide/palette.md) for files and all
  commands (`Ctrl P`). Every command is in it, with its key.
- **Large files:** a file above 64 MB shows its first lines at once. The editor maps it, and does not read it into
  memory. See [large files](docs/guide/large-files.md).
- **Markdown as a page:** the page stands beside the text and moves with it. It gets nothing from the network. See
  [Markdown](docs/guide/markdown.md).
- **History and Clipboard:** see [the history of your files](docs/guide/history.md) and [the
  Clipboard](docs/guide/clipboard.md).

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/editor-tiles-dark.png">
  <img src="docs/assets/editor-tiles-light.png" alt="Two tiles beside each other, each with its own tabs. A tab is held over the right half of the first tile. This half is marked and says: Drop: a new tile at the right.">
</picture>

### Languages and debuggers

The editor itself knows no language. Rust, Python, TypeScript, Markdown and 46 others are extensions. When a project has
files of a language that you do not have, drgnx asks once for all of them. Nothing is downloaded before your yes.

- **Extensions** in the command palette shows what is there, what each one can reach, and whether we signed it. The signed
  list and a guide for authors are in
  [drgnx-extensions](https://github.com/Black-Dragon-Foundation/drgnx-extensions). See
  [extensions](docs/guide/extensions.md).
- An extension of somebody else comes by its address. drgnx shows a card before anything is installed, and keeps the
  parser of a stranger out of the editor.
- **Language servers** give completion, definitions, uses, types, errors, fixes and formatting. You install the program of a
  server yourself, and no server starts before you allow it: `drgnx servers allow`. See [language
  servers](docs/guide/servers.md) and [questions about the code](docs/guide/code.md).
- **Run and Debug** (`Ctrl Shift D`) works with the debug adapters of 11 languages and with your `launch.json`:
  breakpoints, conditions, steps, variables, watches, and the values beside the lines. A breakpoint can stand before one
  call of a line, or wait for another breakpoint. A probe records a value and does not stop the program. You can look at
  the memory, the machine code, and the objects as cards with lines between them. See [debugging](docs/guide/debugging.md).

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/editor-debug-dark.png">
  <img src="docs/assets/editor-debug-light.png" alt="A program that stopped at a breakpoint. The line has a band, and the values of its variables stand at its end. At the left are the variables, a watch, the call stack and the breakpoints.">
</picture>

### Agents in the editor

Press `Ctrl L` for the Agents panel and `Ctrl Shift A` for a new agent. The list says what each agent does, and those that
need you stand first. Open a conversation in a tab, write to an agent while it works, take over its folder, give it back.
`Ctrl Alt B` hides the panel, and the agents go on.

"Earlier conversations" has those of other days, also those of Claude Code and Codex. You can search their text, and "Go on"
starts the agent again with all that was said. It works in a copy, so the original stays as it is. A Claude Code session
that runs in a terminal is in the list too.

drgnx installs no agent and signs in to none: you use the program and the sign-in that you have. See [the Agents
panel](docs/guide/agents-panel.md), [review and undo](docs/guide/review.md) and [Claude Code](docs/guide/claude-code.md).

### Source Control, terminal and Work

- **Source Control** (`Ctrl Shift G`): stage, commit, change the branch, publish and sync. See [Source
  Control](docs/guide/source-control.md).
- **Terminal** (`` Ctrl+` ``): a real terminal in a tile. Its program goes on when you close the window. See
  [terminal](docs/guide/terminal.md).
- **Work** (`Ctrl Shift J`): the tasks of the project as a tree or a board. They are the same tasks that your agents
  use. See [Work](docs/guide/work.md).

### Text from a model on your own computer

drgnx can offer the text that follows your cursor. It is off until you turn it on, and the page of the settings shows the
model, its licence, its size and its host before anything is downloaded. The model runs on your graphics card. The text of
your files stays on your computer. See [completion](docs/guide/completion.md#ai-text).

### Agents and MCP

An agent CLI outside the editor, such as Claude Code, opencode or Zed's agent, finds code with drgnx's search in place of
`grep`.
One `symbols` call answers a question that took several greps, and `outline` lists the sections of a file in one turn.
The hub serves its tools to an agent CLI through MCP: search, jobs, work tracking and memory.

One command gives an agent CLI the search tools, the rules for using them and a hook that enforces the rules:

```sh
drgnx agents setup [--kind claude|opencode|zed] [--project DIR | --user] [--check] [--remove] [--yes]
```

Setup shows each file it will change and asks first. A second run changes nothing. It touches only drgnx's own
entries, so your own servers, hooks and text stay as they are. `drgnx doctor` says whether the kit of each
CLI is current.

An agent that runs in its own terminal or editor can also join the hub's work. It connects with `drgnx coord mcp
--kind KIND` and reports what it does. You can let it work on plans and records by binding its kind to a role in one
project:

```sh
drgnx outside bind --kind claude --root ~/src/myproject --role worker
drgnx outside list
```

A binding is yours alone: no agent can write one. A change to a record that the agent did not make asks you first.
See [your agent's tools](docs/guide/agents.md) and [agents outside drgnx](docs/guide/outside-agents.md). For how one
style of prose reaches every agent, see [writing style](docs/guide/writing-style.md).

### The sandbox and ACP agents

The hub can also run an agent itself, in a sandbox, through the Agent Client Protocol (ACP). The sandbox
(`gleipnir`) enforces its rules with the layers of the operating system: bwrap, Landlock and seccomp on Linux, and
Seatbelt on macOS. The network is closed except for the hosts a profile names.

Antigravity (`agy acp`) runs this way today. A profile is a few lines of TOML:

```toml
[profiles.agy]
provider = "agy"
command = ["agy", "acp"]
```

You sign in yourself, outside drgnx. The hub never signs in for you. drgnx shows every field the agent sends:
messages, thoughts, plans and tool calls. A `codex` profile can use drgnx's gateway or your own sign-in, and a Kimi
Code profile uses your own Kimi Code sign-in for your own chats. See [Antigravity](docs/guide/antigravity.md),
[Codex](docs/guide/codex.md) and [Kimi Code](docs/guide/kimi.md).

### Jobs, runners and job packs

A job is a build, a test or another command that the hub runs for a project. A **runner** is a machine that runs
jobs: your desktop, a cloud machine or a Mac. Your own machine runs light jobs too. The hub keeps every job in one
store, so a restart reads back what waited and what ran.

```sh
drgnx runner add HOST --trust mine     # add a machine
drgnx runner list                      # see the machines and their state
drgnx jobs                         # live jobs and machines
drgnx jobs check WORKTREE [STAGE...]
drgnx jobs why J                   # what job J waits for
drgnx jobs log J -f                # follow the log of J
```

A check freezes your worktree once. Every stage runs on that snapshot, whatever you edit meanwhile. A stage that
another check already runs on the same tree is joined, and a recent pass on the same tree is reused. Each runner keeps
its own disk in order: it removes only what drgnx made there, and it never removes anything in use.

A project says how it builds and tests in a **job pack**: the file `.drgnx/jobs.toml` in the repository. The pack
names no language and no tool. Everything it runs is a command you wrote. A stage reads its rows with a parser
(`exit`, `regex:PATTERN`, `tap` or `junit`). See [jobs](docs/guide/jobs.md), [runners](docs/guide/runners.md) and
[job packs](docs/guide/job-packs.md).

### Code search with GPU embeddings

Hrafn is drgnx's search. One engine finds exact text, symbols and meaning in large repositories. It makes its vectors
on your GPU (CUDA, ROCm, Metal or Vulkan) with a llama.cpp engine that it runs itself. It never indexes on the CPU
unless you say so.

Every answer is exact, or it says that it lags. Before an answer, Hrafn reads the git state of the project and of
your worktree and brings the index up to it. An agent that works in a git worktree passes `worktree` to a search tool
and gets the answer for that worktree, with its uncommitted changes. The tools are `search`, `files`, `symbols`,
`outline`, `map`, `usages` and more. Symbols come from the extension of the language; a markdown file's headings are
definitions without one. See [search](docs/guide/search.md) and [your agent's tools](docs/guide/agents.md).

### Private files

A file with the name of a secret, such as `.env`, and each file on your deny list is private. No search answer has its
text, its history is not kept, and a chat that reads it gets nothing. On Linux the programs that a chat starts cannot open
it. The guide also says [what stays open](docs/guide/agents.md#private-files), such as the history of git.

### Work tracking and memory

Tasks, plans, notes and memory are records in the hub. People and agents read and change them through the same
tools. An agent can save a memory, recall memories for a question, record a dead end, and write a research with
numbered sources. A rule needs your own words, and only you can forget or replace a rule.

When you correct an agent, it proposes what lasts as a candidate. A candidate is never recalled until you confirm it:

```sh
drgnx memory candidates
drgnx memory confirm ID
drgnx memory forget ID "why"
drgnx memory check
```

A memory file or a research file in your project is a mirror of the records. drgnx writes it from the records, and a
hand edit of it is held, not applied. You can still read it, search it and commit it. See [memory and
research](docs/guide/memory.md).

### Stores and updates

drgnx keeps its data in a few SQLite files: your records and notes, your edit histories, the hub's runtime state, the
jobs, and your decisions. Each store has one owner and versioned schema steps. The hub never changes a store file
without a backup first, and it never deletes your only copy of anything.

One command installs a new build of the hub and moves its stores to it. It keeps the build that ran before, so you can
go back:

```sh
drgnx store plan         # look first: what the new build would do to each store
drgnx update             # install a new build
drgnx update --back      # return to the build that ran before
drgnx doctor             # list files that were moved, made again or refused
```

If the check after an update fails, the update rolls back by itself. See [store files](docs/guide/stores.md) and
[installing and updating](docs/guide/update.md). If a command hangs, the hub may be stuck: see [when the hub stops
answering](docs/guide/hub-stops-answering.md).

### Settings

`Ctrl ,` opens the settings as a page with a search. Below it are TOML files. Each setting has a key such as `search.battery-gpu`, a shipped default, and
a value that comes from the first level that sets it. The levels, from highest to lowest, are: override, project-local,
project, machine, user and default. An edit applies at once, with no restart.

```sh
drgnx settings set jobs.wait-limit 7200 --level user
```

A repository is not you. The `.drgnx/settings.toml` file that comes with a repository cannot change what an agent or a
job runs, the sandbox, the providers and their keys, or a runner. The hub skips such a key and tells you. Set it in
your own project-local file instead. See [settings](docs/guide/settings.md) and [drgnx's folders](docs/guide/folders.md).

## What does not work yet

- **macOS.** The editor does not run on a Mac yet. A Mac can be a runner for your builds and tests. The editor for macOS
  comes before version 1.
- **Windows.** There is no Windows version in version 1.
- **Packages.** There is no download, no Flatpak and no package of a distribution. You build drgnx from source.
- **Ready parsers.** The signed list has them for Linux on x64. On another computer, `drgnx packs install NAME`
  builds the parser of a language there; it needs git, the network and a C compiler.
- **Antigravity and DeepSeek only chat.** drgnx has no proof yet that their programs ask before each change. So they cannot
  change your files.
- **Merges.** Source Control shows a file in conflict and marks it as resolved. It has no view with the two sides.
- **Language servers and agents** are programs that you install yourself.
- **Extensions of the editor itself.** Today an extension is a language with its tools, and the parts of the window can be
  replaced by [your own Luau](docs/guide/customising.md). The programming interface for more is in development.

## Architecture

The hub is the centre of the system. Every other part, whether an editor window, an agent CLI or a runner, talks to
the hub.

<a href="https://black-dragon-foundation.github.io/drgnx/architecture/map.html">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/architecture-dark.png">
    <img src="docs/assets/architecture-light.png" alt="The programs of drgnx: the editor and the command line talk to the hub. The hub starts helper processes and agents, sends jobs to runners over SSH, keeps its data in SQLite, and forwards model calls to the providers.">
  </picture>
</a>

**[Open the interactive map](https://black-dragon-foundation.github.io/drgnx/architecture/map.html)**: click a box to
go inside it, from the whole system down to the crates. A box with a dashed border is still in
development. The large frame around a group is always dashed: it only shows what belongs together.

- **The hub** (`drgnx hub`) is one service for each user. It serves the hub protocol, and it serves the same tools to
  agents through an MCP server.
- **Its services** are crates. The sandbox, the ACP client, the job scheduler, the runners, code search, the model
  gateway, the MCP server and the storage layer each have their own.
- **One owner for each store.** Every entity with a life cycle (a job, a task, a session) has one store that is its
  only truth, and one writer that changes it in one transaction. A rendered document is a view of records, not a second
  ledger. There are no caches by default. A cache is allowed only if a measurement shows that the store is too slow,
  and then it is keyed by version or written through, so it can never be stale.
- **The standards crates** (`crates/std`) own the cross-cutting concerns: errors, logging, paths, time, files,
  processes, concurrency, secrets, settings, commands, keys, prompts, notices, scale and zoom, UI tokens, resource
  budgets and the test harness. A scanner (`cargo xtask standards`) and the lints reject any other way. See [the
  standards](docs/develop/standards/README.md).
- **The editor** draws everything itself: the text (`vefr`), the event record and journal (`skra`), the document
  (`skjal`), the workbench model (`smidja`), the reactive engine (`tafl`), the text stack (`stafr`) and the compositor
  (`glitnir`). It talks to the hub through a client (`erindi`), and it does not wait for the hub to open a
  file.
- **The extension API** is in development. It is defined once, in WIT. Both hosts, Luau and WebAssembly components, are
  generated from that definition, so there are no hand-written bindings.

For the hub's design, see the [hub developer notes](docs/develop/hub.md). Some developer pages still describe an
earlier version of drgnx. The code is the final source of truth.

## Crates

All crate names are Old Norse, in ASCII and lower case. This table lists the main crates by folder. Each crate's
`Cargo.toml` has the full description.

**`crates/core`: text and models**

| Crate | Role |
|---|---|
| `vefr` | The editor's text: a rope, mapped huge files, edit stamps and anchors that resolve across versions |
| `skra` | The event record: the stream event format, the append-only segment log and the editor's per-document journal |
| `hlidskjalf` | The line model of a buffer: line index, marks, folds and hidden lines |
| `rodd` | The format of view rows and patches that the hub builds |
| `erindi` | The editor's async client of the hub: deadlines, redial with backoff and the change bus |

**`crates/ui`: drawing, the native shell, views and the UI kit**

| Crate | Role |
|---|---|
| `glitnir` | The compositor library |
| `stafr` | The text stack: font discovery, shaping, rasterising and colour glyphs |
| `tafl` | The reactive engine: state and formula cells, with early cutoff |
| `skjal` | The document: a text buffer with its journal, per-pane views and per-writer cursors |
| `skuggsja` | The display layers of a buffer: folds, tabs, wrap and highlighting |
| `smidja` | The workbench model: regions, groups, tabs, focus, folds and layouts |
| `mynd` | The UI's documents over models: the UI builder, typed commands, layout and display items |
| `sja` | The model of a view that the hub feeds, and the wire patch that carries it |
| `greidi` | The accessibility tree, one AccessKit tree for each window |
| `logi` | The transient GPU path, a wgpu device made only while an effect needs it |

**`crates/hub`: the hub and its services**

| Crate | Role |
|---|---|
| `holl` | The hub: drgnx's agent runtime and the server of the hub protocol |
| `ratatoskr` | The crate of the program `drgnx` (commands and hub), and the tests that run it |
| `runstav` | The hub protocol's contract: wire types, strict lines and HMAC proofs |
| `gleipnir` | The sandbox: a spec and the bwrap, Landlock, seccomp and Seatbelt layers that enforce it |
| `njosn` | The one seccomp reader: the listener, the call table, the task table, live path resolution and nesting |
| `einherjar` | The agent sessions: each session's ACP connection, turns, steps, rewind and fork |
| `hermod` | An ACP client: stamped updates, message ids and fork at a message |
| `mimir` | A tools-only MCP server |
| `bifrost` | The model gateway: admission, tokens, chain fallback, budget and spend |
| `hrafn` | Code search: the code store, the file list and the chunker |
| `hrafn-embed` | Hrafn's model table, model cache checks and built-in embedder |
| `muninn` | The hub's memory: Hrafn in the hub, with its tiers, sources and engine |
| `hlid` | The hub's model gateway: providers, keys in memory, registrations and spend |
| `laekr` | The hub's edit history: the streams service, the undo of agents' work and the git actions |
| `leidangr` | Jobs and runners: the execution layer, the queue over every machine and the runners |
| `forseti` | The scheduler core: the job model, priority, admission, the memory cap and placement |
| `hofr` | The protocol between the hub and its runners: the frames, their wire and its version |
| `jord` | The host layer: the machine probe, the slices and units, the podman argv and a job's mounts |
| `sleipnir` | The runner: `serve`, the job's executor, its inputs and outputs, the caches and the disk guard |
| `urdr` | A small SQLite store: one owning thread, migrations as data, and the generic graph store |
| `norn` | The writer of the coordination tables in `work.db`, and the coordination tools |
| `straumr` | The change bus: versioned changes per store, bounded rings and cursors |
| `hattr` | The hub's settings: the settings files and the shipped defaults |
| `kvedja` | The command-line client of the hub |
| `vaka` | The hub's watch: the control thread, the watchdog, the forced end and the dump of the hub's state |
| `draugr`, `eitri`, `eykt`, `stund` | The hub's process control, file access, clock and time source |
| `skald` | Extensions: their files, the signed list, and what is installed |
| `spegill` | The hub's mirror: recording a run and replaying it |
| `skyggna` | The hub's debugger, over the Debug Adapter Protocol |
| `tulkr` | The hub's client of language servers |
| `bok`, `brokkr`, `kanna` | Jupyter notebooks, the plugin host and the agent's browser |

**`crates/ext`: the extension API and its hosts**

| Crate | Role |
|---|---|
| `mal` | The WIT package `drgnx:api`, the one definition that both hosts are generated from |
| `mal-gen` | The binding generator: WIT in, Rust out, for Luau and for the WebAssembly host |
| `sattr` | The extension API: the hosts for `drgnx:api`, Luau and WebAssembly components |

**`crates/std`: the standards**

| Crate | Role |
|---|---|
| `villa` | The one error type: a kind, the user's sentence, a detail and a source |
| `annall` | Logging and the one way to print |
| `stig` | The editor's directories: XDG, with the profile as a subfolder |
| `saman` | Concurrency: one executor, tasks that cancel on drop and cancellation tokens |
| `hulda` | Secrets that never print |
| `skipan` | Settings: one typed schema and a stack of levels, with live reload |
| `bod` | Commands: one registry with arguments, docs and exposure to the palette, keys and agents |
| `heiti` | The command line: one table for each program drives the parser, the help and the completion |
| `lykill` | Keys: one engine for chords, contexts and profiles, read from TOML files |
| `spurn` | Prompts: one non-blocking ask API |
| `tidindi` | Notices: one list of what wants attention |
| `kvardi` | Scale and zoom: logical and physical units and four zoom levels |
| `styri` | Control loops: a pure step, a decision with its reason, a band with two levels |
| `mot` | The UI kit's token table: colours and metrics as tokens, and a live theme switch |
| `raun` | The test harness: a sandbox with a temporary home folder and a virtual clock |
| `vag` | Measures the editor against its resource budgets |

## Getting started

drgnx runs on Linux on x64 with Wayland. There is no package yet, so the first step is a build.

### What the build needs

- Rust 1.95 or newer, with the target for the static programs that go to your runners:
  `rustup target add x86_64-unknown-linux-musl`.
- [Zig](https://ziglang.org), for the engine of the terminal and the C code of those static programs.
- The development packages of the system's Wayland client library and libxkbcommon: `wayland-devel` and
  `libxkbcommon-devel` on Fedora, or `libwayland-dev` and `libxkbcommon-dev` on Debian and Ubuntu.

### Build it and install it

In a clean checkout of this repository:

```sh
crates/hub/ghostty-vt-sys/fetch.sh                   # once: the pinned source of the terminal engine
bash xtask/runner-bundle.sh --install target/install # the editor, the hub and the programs for runners
target/install/bin/drgnx update --from target/install --force --runners later
```

`--force` is there because your computer has no record that this commit passed its tests. The update puts the build in your
data folder and links `drgnx` into `~/.local/bin`. If that folder is not in your `PATH`, it prints the line to add. Then
open a project:

```sh
drgnx ~/src/myproject
```

### Update it

Take the new commit, build it with the same three commands, and look first if you like:

```sh
drgnx store plan      # writes nothing: what would change in your data
drgnx update --back   # go back to the build that ran before
```

The update keeps the previous build and a backup of every store it changed. If the new hub does not start, the update
puts the old build back. With runners, `drgnx update` alone builds the commit of your checkout on them and installs it.
See [installing and updating](docs/guide/update.md).

### Work on drgnx

drgnx is one Cargo workspace:

```sh
cargo check --workspace
cargo test --workspace
```

A debug build carries no debug information for dependencies (`[profile.dev.package."*"] debug = false` in `Cargo.toml`), so a
debugger cannot step into their code. To step into one, set `debug = true` for it in a local `[profile.dev.package.NAME]`.

### Connect an agent CLI over MCP

Run the setup command in the folder of your project, or with `--user` for every folder:

```sh
drgnx agents setup --kind claude
```

This writes the one MCP server `drgnx` (with the tools `code`, `work`, `memory` and others), the rules and the hook for
the agent CLI.
Use `--kind opencode` or `--kind zed` for those CLIs. Check the result with `drgnx doctor` or with
`drgnx agents setup --check`. To take drgnx's entries out again, use `--remove`. For an agent that you start
yourself, put `drgnx coord mcp --kind KIND` in its MCP configuration. See [your agent's
tools](docs/guide/agents.md) and [agents outside drgnx](docs/guide/outside-agents.md).

## Roadmap

1. **The editor on macOS, and packages.** The same editor on a Mac, and a download in place of a build.
2. **More from extensions.** Languages and debuggers are extensions today. Next is one programming interface for the rest:
   WebAssembly components for packages, and Luau for configuration and quick extensions. You can find, inspect and
   redefine every command while the editor runs. Every extension runs in a sandbox, and its bindings are generated, never
   written by hand.
3. **Setups: sharing agent harnesses and editor setups.** One setup format in TOML, of two kinds: an editor setup
   (keys, settings, extensions, the look) and an agent harness setup (agents, models, tools, skills, hooks), plus
   bundles of both. A setup is a git repository pinned by commit, so you get exactly what its author tested. A signed
   index helps you find setups, a trust card shows what a setup can do before you install it, and everything a setup
   runs stays in the sandbox. We host nothing: setups live where their authors keep them.
4. **A workbench for AI models** (after the first release). One system to train, fine-tune, debug and deploy AI
   models, the same on your own machine as on a cluster, with tools that let you look inside a model while it runs.

Items 1 to 4 are plans. They are not features that you can use today.

## What is in this repository

One Cargo workspace:

| Path | What it holds |
|---|---|
| `crates/core` | text and models |
| `crates/ui` | drawing, the native shell, views and the UI kit |
| `crates/hub` | the hub and its services: agents, sandboxing, jobs and runners, code search, the model gateway, the MCP server |
| `crates/ext` | the extension API and its hosts |
| `crates/std` | the standards every crate uses: errors, output, time, files, processes, concurrency, secrets, settings, keys, commands and more |
| `app/` | the editor binary |
| `packs/` | the extensions of drgnx, one folder for each language |
| `xtask/` | repository tasks, such as the standards scanner |
| `docs/` | documentation ([start here](docs/index.md)) |

The user guide is in `docs/guide/`. The developer notes are in `docs/develop/`.

## Licences

drgnx follows the model of editors such as Zed:

- the editor and the hub: **GPL-3.0-or-later** ([LICENSE-GPL](LICENSE-GPL));
- hosted server parts: **AGPL-3.0-or-later** ([LICENSE-AGPL](LICENSE-AGPL));
- the libraries and the extension SDK: **Apache-2.0** ([LICENSE-APACHE](LICENSE-APACHE)), so extensions and other
  projects can use them under any licence.

Today every crate is GPL-3.0-or-later. A library moves to Apache-2.0 once an audit confirms it is entirely our own
code. Code and data adapted from other projects are listed in [THIRD_PARTY.md](THIRD_PARTY.md).

## Support drgnx

drgnx is built in the open, and your support pays for the test machines, the GPUs and the time to ship it. If drgnx
is useful to you:

- [Sponsor the Black Dragon Foundation](https://github.com/sponsors/Black-Dragon-Foundation) on GitHub Sponsors.
- Or [buy the author a beer](https://buymeacoffee.com/upmanyu).

## Contributing

Contributions are welcome; please open an issue before a large change. Every contributor signs our
[contributor licence agreement](CLA.md) once, through a comment on their first pull request. See
[CONTRIBUTING.md](CONTRIBUTING.md) for how to build, the rules for a change, and how signing works.

The main rules for a change:

- Tests and documentation come with the change.
- Use the workspace's standards. A change never adds a second way to do what a standard owns.
- Do not put secrets, keys, personal paths or machine names in a commit. The pre-commit hook refuses them. Enable it
  with `git config core.hooksPath .githooks`.
- Code adapted from another project carries an `Adapted-from:` line and an entry in `THIRD_PARTY.md`.

## Security

Report security issues privately, as [SECURITY.md](SECURITY.md) describes. Do not use a public issue.
