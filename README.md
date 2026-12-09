<p align="center"><img src="docs/assets/logo-256.png" width="128" alt="The drgnx dragon"></p>

# drgnx

**A native code editor, written in Rust, with agents at the centre of the work.** By the Black Dragon Foundation.

> **Status: early. drgnx is not an editor you can use yet.** The hub that runs agents, jobs and code search works
> today, and we use it every day to build drgnx itself. The editor (the text core, the view and the window) is in
> development now. Watch the repository to follow along.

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

The hub, `ratatoskr`, is one background service for each user. These parts of it work now:

- **Agents.** Agent CLIs such as Claude Code, Codex and Zed's agent connect to the hub through MCP and use its
  search, jobs and work tracking. The hub can also run an agent itself in a sandbox, through the Agent Client Protocol
  (Antigravity today). See [agents](docs/guide/agents.md), [outside agents](docs/guide/outside-agents.md) and
  [Antigravity](docs/guide/antigravity.md).
- **Jobs and runners.** Builds, tests and other jobs run on this machine or on other machines through runners, with a
  queue, limits, logs and disk budgets. See [jobs](docs/guide/jobs.md), [runners](docs/guide/runners.md) and
  [job packs](docs/guide/job-packs.md).
- **Code search.** One engine finds exact text, symbols and meaning in large repositories, with embeddings on the GPU
  (CUDA, ROCm, Metal or Vulkan). See [search](docs/guide/search.md).
- **Work tracking and memory.** Tasks, plans, notes and memory are records in the hub, which people and agents read
  and change through the same tools. See [memory](docs/guide/memory.md).
- **Stores and updates.** Each store has one owner and versioned schema steps; `ratatoskr update` installs a new hub
  and can go back. See [stores](docs/guide/stores.md) and [installing and updating](docs/guide/update.md).

**In development now:** the text core (edit history, documents and multi-writer edit streams), the native window with
its text stack, and the Living Document UI on top of them.

## Roadmap

1. **The editor.** The text core, the native window and the Living Document UI become an editor you can use every
   day, on Linux (x64 and arm64) and then macOS.
2. **Extensions.** One extension API for everything: WebAssembly components for packages, and Luau for configuration
   and quick extensions. You can find, inspect and redefine every command while the editor runs. Every extension runs
   in a sandbox, and its bindings are generated, never written by hand.
3. **Setups: sharing agent harnesses and editor setups.** One setup format in TOML, of two kinds: an editor setup
   (keys, settings, extensions, the look) and an agent harness setup (agents, models, tools, skills, hooks), plus
   bundles of both. A setup is a git repository pinned by commit, so you get exactly what its author tested. A signed
   index helps you find setups, a trust card shows what a setup can do before you install it, and everything a setup
   runs stays in the sandbox. We host nothing: setups live where their authors keep them.
4. **A workbench for AI models** (after the first release). One system to train, fine-tune, debug and deploy AI
   models, the same on your own machine as on a cluster, with tools that let you look inside a model while it runs.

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
| `docs/` | documentation ([start here](docs/index.md)) |

## Licences

drgnx follows the model of editors such as Zed:

- the editor and the hub: **GPL-3.0-or-later** ([LICENSE-GPL](LICENSE-GPL));
- hosted server parts: **AGPL-3.0-or-later** ([LICENSE-AGPL](LICENSE-AGPL));
- the libraries and the extension SDK: **Apache-2.0** ([LICENSE-APACHE](LICENSE-APACHE)), so extensions and other
  projects can use them under any licence.

Today every crate is GPL-3.0-or-later. A library moves to Apache-2.0 once an audit confirms it is entirely our own
code. Code and data adapted from other projects are listed in [THIRD_PARTY.md](THIRD_PARTY.md).

## Support drgnx

drgnx is built in the open, and your support pays for the test machines, the GPUs and the time to ship it.

<a href="https://buymeacoffee.com/upmanyu"><img src="https://img.shields.io/badge/Buy%20me%20a%20coffee-FFDD00?style=for-the-badge&logo=buy-me-a-coffee&logoColor=black" alt="Buy me a coffee"></a>

## Contributing

Contributions are welcome; please open an issue before a large change. Every contributor signs our
[contributor licence agreement](CLA.md) once, through a comment on their first pull request. See
[CONTRIBUTING.md](CONTRIBUTING.md) for how to build, the rules for a change, and how signing works. Security issues:
[SECURITY.md](SECURITY.md).
