# drgnx documentation

drgnx is a native code editor written in Rust, with agents at the centre of the work, by the Black Dragon
Foundation.

**Status: early, and you can use it on Linux on x64.** The editor, its agents, languages, debugger, Source Control and
terminal work there. The editor for macOS comes before version 1. The [README](../README.md#what-does-not-work-yet) says
what does not work yet, and [how to build and install drgnx](../README.md#getting-started).

Each cross-cutting concern (errors, processes, logging, paths, files, settings, commands, keys, prompts, concurrency, the
UI kit, notices, resource budgets, scale and zoom, accessibility, the test harness and others) has one owning crate with one
API, and a lint that rejects any other way: [the standards](develop/standards/README.md).

## Goals

1. **Agents at the centre.** Agents use the same commands as people, with their own cursors, history and review, in
   a sandbox, with any model.
2. **Huge projects and huge files.** Opening, searching and editing stay fast in very large repositories and in
   multi-gigabyte files.
3. **A multi-window workbench.** One project across several windows and displays, layouts you arrange and keep, zoom
   at every level.
4. **Extensible to the core.** Every feature is a command you can find, inspect, redefine and bind live, through one
   extension API: WebAssembly components for packages, Luau for configuration and quick extensions.
5. **Light on resources.** A fast cold start, no work when idle, a small memory footprint: measured against budgets on
   every change.

## How the code is organised

The [interactive architecture map](architecture/map.html) shows the whole system. Click a box to go inside it, down to
the crates.

One Cargo workspace:

| Path | What it holds |
|---|---|
| `crates/core` | text and models: the row and patch format (`rodd`), the line model (`hlidskjalf`), the editor's text (`vefr`, [develop/text.md](develop/text.md)), the event record and the editor's journal (`skra`, [develop/streams.md](develop/streams.md)), and the log of what was copied and cut (`skra::pieces`, [develop/clipboard.md](develop/clipboard.md)) |
| `crates/ui` | drawing and the native shell: the compositor library (`glitnir`; its per-frame choice of compositor, CPU or GPU: [develop/render-plan.md](develop/render-plan.md)), the transient GPU path (`logi`), the Wayland and macOS shell (`skel`), the view model (`sja`), the reactive engine (`tafl`, [develop/engine.md](develop/engine.md)), the workbench model (`smidja`), documents and views (`skjal`, [develop/documents.md](develop/documents.md)), the UI's documents over models (`mynd`, [develop/ui.md](develop/ui.md)), the accessibility tree (`greidi`), a recording test compositor (`recorder`) |
| `crates/hub` | the hub (`ratatoskr`) and its services: the sandbox (`gleipnir`), code search (`hrafn`), the model gateway (`bifrost`), the MCP server (`mimir`), the ACP client (`hermod`), the runners (`sleipnir`), storage (`urdr`), and the rest |
| `crates/ext` | the extension API (WIT) and its hosts, in development |
| `crates/std` | the standards: errors (`villa`), logging (`annall`), paths (`stig`), the test sandbox (`raun`), concurrency (`saman`), secrets (`hulda`), resource budgets (`vag`); the table and the rules are in [`develop/standards/`](develop/standards/README.md) |
| `app/` | the editor binary |
| `xtask/` | repository tasks |

The kit's components: [the dock](kit/dock.md) (`smidja`). The workbench's one store: [develop/workbench.md](develop/workbench.md). How the editor opens as it was left, and why one editor runs: [develop/restore.md](develop/restore.md).

[Markdown as a page](guide/markdown.md). The tasks of a project in the editor: [Work](guide/work.md). The requests that wait for an answer:
[Cards](guide/cards.md). The editor's one reader of Markdown: [develop/markdown.md](develop/markdown.md). How a writing style reaches each agent: [`develop/writing-style.md`](develop/writing-style.md). Developer notes for the hub's crates are in [`develop/`](develop/runtime.md), carried over from the earlier drgnx;
some of them still describe that version's Emacs side, and they are revised as the new editor replaces it.

The Agents panel, the hub's part and the editor's: [develop/agents-panel.md](develop/agents-panel.md). The review of an
agent's changes and undo, the hub's part and the editor's: [develop/review.md](develop/review.md).

User guides: [extensions](guide/extensions.md) (languages and debuggers: install, update, add by address); [Source Control](guide/source-control.md); [the terminal](guide/terminal.md); [debugging](guide/debugging.md); [questions about the code](guide/code.md); [completion](guide/completion.md); [language servers](guide/servers.md); [settings](guide/settings.md); [review an agent's work](guide/review.md); [debug on a runner](guide/debug-on-a-runner.md), [agents outside drgnx](guide/outside-agents.md) (Claude Code, Codex… joining the work, and binding them
to a role); [Codex](guide/codex.md) (a gateway profile or your own sign-in, and which one a job may use; the pinned
codex-acp: [develop/agent-tools.md](develop/agent-tools.md)); [Kimi Code](guide/kimi.md) (a profile on your own Kimi Code sign-in, for your own chats only); [Antigravity CLI](guide/antigravity.md) (`agy acp` as an agent: profile, sign-in, modes, what drgnx shows); [the agent workbench](guide/workbench.md) (one session for each outside agent process, joined to its hooks); [your agent's tools](guide/agents.md) (`drgnx agents setup`, and the hook that points an agent from
grep to drgnx's search); [the Agents panel](guide/agents-panel.md) (start an agent, what each one does and waits for, its questions, stop, take over and end, earlier conversations); [Claude Code](guide/claude-code.md) (its sign-in and its program); [search](guide/search.md) (the engine per GPU, the download and its total, your CPU, memory and GPU limits);
[writing style](guide/writing-style.md) (`ai.writing-style`: one style of prose for every agent, and your own style files);
[memory and research](guide/memory.md) (what agents remember as records, candidates you confirm, `drgnx memory`);
[store files](guide/stores.md) (updates, backups, a refused file, `drgnx store reset` and `restore`);
[installing and updating](guide/update.md) (`drgnx update`, `update --back`, `store plan`, what is kept);
[when the hub stops answering](guide/hub-stops-answering.md) (`drgnx debug stacks`);
[runners](guide/runners.md) (the machines that run jobs, and how each keeps its disk); [jobs](guide/jobs.md) (`drgnx jobs`: checks, why a job waits, logs); [job packs](guide/job-packs.md)
(`.drgnx/jobs.toml`: a project's builds and tests as data); [zoom](guide/zoom.md) (the four levels, the commands, several displays, `ui.zoom`);
[folding and colour](guide/folding.md) (`fold.toggle`, `fold.all`, `fold.none`, `view.highlight-above`; how it works: [develop/display.md](develop/display.md));
[the window](guide/window.md) (the title row; move it, change its size);
[projects](guide/projects.md) (`drgnx PATH`, `project.list`, `project.open`, `file.open`, the recent list);
[the search field](guide/palette.md) (files, commands, the groups File, Edit and View, the keys of the start page);
[the menus](guide/menus.md) (a right click, `Shift+F10`: what each place has);
[remembered places](guide/remembered-places.md) (what comes back after a restart, `start.show`, `tab.open-closed`, `places.forget`);
[tiles](guide/tiles.md) (split, move, swap, resize, full size, the letters, a second window);
[the Explorer](guide/explorer.md) (rows, git marks, the filter, "Changed", what a missing listing says);
[read a file](guide/reading-files.md) (open, scroll, go to a line, what a pane with no text says);
[type in a file](guide/typing.md) (the keys, undo, save, what is not saved and how it is kept);
[the Clipboard](guide/clipboard.md) (what you copied, cut and deleted: find it, paste it, delete it, pause it);
[large files](guide/large-files.md) (what opens at once, what reads again);
[the history of your files](guide/history.md) (delete a text at every place that has it; what to leave out of a backup);
[how the history is kept](develop/history.md) (undo after a restart, what is kept and for how long);
[the text pane](develop/text-pane.md) (what a file's tab shows: who reads the file, who owns what, colours);
[customising the window](guide/customising.md) (the title row, tabs, status bar and notices as Luau parts you may override; `chrome.reset`, `--default-chrome`; how it works: [develop/workbench.md](develop/workbench.md));
[drgnx's folders](guide/folders.md) (config, state, cache, data and runtime, the profile, and the GPU driver's cache).

## Licences

- The editor and the hub: GPL-3.0-or-later (`LICENSE-GPL`).
- Hosted server parts: AGPL-3.0-or-later (`LICENSE-AGPL`).
- The libraries and the extension SDK: Apache-2.0 (`LICENSE-APACHE`).

Every crate is GPL-3.0-or-later today; a library moves to Apache-2.0 once an audit confirms it is entirely our own
code. Adapted third-party code is listed in `THIRD_PARTY.md`.

## Contributing

Open an issue before a large change. Every contributor signs the contributor licence agreement (`CLA.md`) once, by a
comment on their first pull request. `CONTRIBUTING.md` covers building, the rules for a change and signing.

## Sponsoring

Sponsorship pays for the time to build drgnx and the machines its tests run on:
[GitHub Sponsors](https://github.com/sponsors/Black-Dragon-Foundation) or
[Buy Me a Coffee](https://buymeacoffee.com/upmanyu).
Grant programmes can read `funding.json` (FLOSS/fund format).

## drgnx classic

The earlier drgnx, a workbench-first framework for GNU Emacs, is no longer developed. Its last state is the tag
`classic-final`.
