# The hub's agent tools

Two things are on this page: which agent outside drgnx makes a call, and the programs that the hub runs for some
agents.

## Which agent makes a call

An agent CLI and its helpers share one process and one MCP bridge, so the bridge's identity (`ext:KIND:PID-HASH`) does
not say which of them calls. Each agent has one id that the hub makes. Nothing uses the id as a key yet: no call is
refused and no permission depends on it.

**The mark.** Claude Code numbers each tool call. Before the call, the hook `pre-mcp` sends `agents/hook-call` with the
number, the session id, the helper's `agent_id` and `agent_type`, and its parent processes. The MCP request carries the
same number in `_meta` (`claudecode/toolUseId`), which `mimir` gives to the hub's `Provider::before`. The hub keeps a
mark in memory for the bridge (`holl::agent_marks`: taken once, at most 256 for a bridge, no timer, dropped with the
bridge). The hook has one deadline of 100 ms for connect, handshake and answer together; it prints nothing and ends
with 0 also after an error.

**Who calls** (`agent_marks::caller_of`): the mark's helper, or the main agent, or unknown. Each doubt is unknown: a
number that two agents used, no mark from a session whose hooks are known to run, a main agent of another type than its
session started with. An unknown caller makes no record.

**The record** is the entity `session:ID` in `work.db`, the one kind of record that drgnx's own agents have too. One
writer, `norn::write::agent_ids::agent_seen_as`, makes or finds it in one transaction. Its outside names are aliases:
the process with its start time, and the session id (marked `shared` when another agent used it too). A process joins
only when it is the live process now. A resumed session joins only by the newest session id, not shared, when the old
process has ended and no live agent process is among the parents. Each doubt, and each condition that cannot be read,
makes a new id. The hub's row of the agent process (`agent_session` in `runtime.db`) holds pointers to the ids only.
The `hello` name is the agent's name; else it is its type and a number. A resume that joins writes a status event
with the agent and its unwritten files.

A resume never joins a record that has a process with no start time. `agents/id-check` reads the records and names
each fault (`hook stats` shows it). One limit of this step: a task claim by a helper links to the record of its main
agent; no second record is made.

**The counts.** The hub writes one line for each call to `<state>/hub/agents-marks.jsonl` (`joined`, `no-number`,
`no-mark`, `no-hooks`, `late`, `type-mismatch`). The hook's log holds what became of each mark and how long sending it
took. `drgnx agents hook stats` shows both.

## The pinned programs

Some agents need a program that drgnx does not build in Rust: codex-acp (Codex's ACP adapter) and DeepSeek Harness. The
hub runs them from pins in `etc/agents/tools/`, each checked against a digest, never from what is on your `PATH`.

| File | What it pins |
|---|---|
| `codex-acp/package.json`, `codex-acp/package-lock.json` | `@agentclientprotocol/codex-acp` at one version, and every package it needs (npm lockfile v3: an `integrity` per package, the `@openai/codex` binary for each platform) |
| `node.toml` | one Node LTS release: for each platform (`linux-x64`, `linux-arm64`, `darwin-arm64`, `darwin-x64`) its tarball and that file's SHA-256 |
| `dsh/pin.toml` | DeepSeek Harness from the foundation's fork: the repository, the branch of drgnx's outside plugin (`drgnx/dsh-*`), the commit and its tree, and the pnpm (version and `integrity`) its lockfile needs |

`las`'s test `every_hub_tool_pin_names_a_version_and_a_digest` keeps every pin complete.

## How they are made

`etc/agents/tools/fetch.sh` makes them, and three artifacts of drgnx's pack (`.drgnx/jobs.toml`) run it:

- `agents-codex-acp` (a fetch; `nodejs.org`, `registry.npmjs.org`): Node, checked by its SHA-256, and `npm ci
  --ignore-scripts` of the lockfile (npm checks each package's integrity; no install script runs).
- `agents-dsh-src` (a fetch; `nodejs.org`, `github.com`, `registry.npmjs.org`): Node; the fork at the pinned commit,
  whose tree must be the pinned tree; pnpm, checked by its `integrity`; and `pnpm fetch` of the lockfile into a store.
- `agents-dsh` (a command; no network): `pnpm install --offline --frozen-lockfile` from that store, then
  `pnpm run build:artifacts`.

A wrong digest stops the fetch and leaves nothing. To move a pin, change the version and every digest of it in one
commit: the commit and the tree of `dsh/pin.toml`; the version and the four SHA-256 of `node.toml` (from the release's
`SHASUMS256.txt`); for codex-acp, `package.json` and a new `npm install --package-lock-only` lockfile.

## Codex on the gateway

A gateway Codex profile ([guide/codex.md](../guide/codex.md)) runs with `CODEX_HOME` at the hub-owned home
`<state>/agents/codex` (`las::CODEX_HUB_HOME`) and `NO_BROWSER=1`. At the start the hub signs it in through codex-acp's
`gateway` method ([hub.md](hub.md), "Session start"), and the gateway forwards its `POST /v1/responses`
([runtime.md](runtime.md), "bifrost").

Each of the hub's MCP servers of the session (`drgnx`, `drgnx-search`, `drgnx-plugins`) is one complete table of the
managed file `/etc/codex/config.toml` (`las::LockAt::mcp`, `codex_managed`): its stdio transport (`command`, `args`)
and the prompt mode of its tools (`default_tools_approval_mode = "prompt"`). The hub knows the transport when it builds
the session (`bridge`), so the definition is in one place. Codex checks every config layer on its own, and a table with
no transport is "invalid transport" in any layer, so there is never a partial table. codex-acp 2.13 skips a requested
server whose name the Codex config already defines (`createSessionConfig`), so Codex runs the managed entry and the
lock sets no `DISABLE_MCP_CONFIG_FILTERING`. `CODEX_CONFIG` holds no `mcp_servers`.
