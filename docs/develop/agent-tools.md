# The hub's agent tools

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
