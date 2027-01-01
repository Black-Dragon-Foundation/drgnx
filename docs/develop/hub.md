# The hub and the gateway

User docs: [Agents → The hub and the gateway](../guide/agents.md#the-hub-and-the-gateway).

## Crates of the hub

The hub is split into the crates below (plan: the ratatoskr split). A crate depends only on the crates above it
in this table, and `standards.toml` (`[[layer]]`) fails a back-edge, a dev-dependency back-edge too. `holl`
re-exports each moved module under its old path (`holl::fsio`, `crate::soft`), so callers did not change. What
is in `holl` is the server, the front and the method handlers that take it, the command lines, the
sessions' MCP sockets and the tests that build a front; its `lib.rs` lists
them. Above it is the package `ratatoskr`: the binary `ratatoskr`, and the tests, benches and examples, which name
`holl`. It has no library. The log targets that come from a module path are `holl::…`. The crates below `holl` reach the front through the `Host` traits of `skyggna`, `stjorn`, `starf` and `einherjar` and
their ports, which `holl::Front` implements (`front/hosts.rs`). The hub's jobs are one of those ports
(`stjorn::host::Jobs`: a job's row, end, meta and evidence, a session's running jobs, the ends as `JobEnds`), so
`starf` and `einherjar` name no type of the job runner (`leidangr`); `einherjar`'s host gives a session's launch the
runner's unit helpers (`SessionUnits`).

**The shape of a connection.** A crate of the hub reads the hub through one trait, `Host`, in its `host.rs`. `Front` implements each of these traits
in `front/hosts.rs`. A port is a call that goes up the layer order: the crate defines the trait and gets it from a
method of its `Host` (`Agents`, `History`, `Jobs`, `Mcp`, `Timeline`).

- Each `Host` extends one of the two bases of `hattr::host`, directly or through the `Host` below it. It does not declare
  their methods again. A port does not extend a base.
  - `Reader` (`reads`, `bus`, `broadcast`) is for a part that can also run in a service: the search. It has no settings
    object, only [settings by name](#settings-by-name).
  - `Base` is `Reader` and `settings`, the hub's settings object. It is for a part that lives in the hub's process only.
- For a `Host` and for a port:
  - The trait is in a `host.rs`.
  - A method gives an owned value or an `Arc`, never a guard.
  - A return type names its types: no tuple, also not inside `Option`, `Vec` or `Result`.
  - A future is `hattr::host::Boxed`.
  - A key is a `hulda::Secret`.
- For a part that another service owns, the method is narrow: it gives what the caller needs, not the service.
- A crate may give a reference to its own part that the hub holds (`stjorn`: `fn queue(&self) -> &Queue`). The crate
  owns the type and the hub only keeps it.

```rust
pub trait Host: hattr::host::Base {
    fn provider_base(&self, id: &str) -> Option<String>;
}
```

`cargo xtask standards` checks the traits that `front/hosts.rs` and `einherjar`'s `port.rs` implement (rule
`host-port`, the `[ports]` files of `standards.toml`). `verk::Hub` (implemented in `holl`'s `coord.rs`) is a
connection too, but not a `Host`: the rule does not check it.

| Crate | What | Depends on |
|---|---|---|
| `stofn` | the standards shims (`fsio`, `proc`), `shell_env`, `arm!` (a dispatcher arm's future on the heap), the wire error helpers, `Origin` and `HoldSource`, `Caller` and `peer_allowed`, a socket peer's process (`peer`), a socket only its owner may connect to (`socket`), a checkout's git folders (`gitdirs`), the running executable's path (`exe`), a debug session's port blocks (`ports`), the archive unpacker (`unpack`), what a caller may see and ask by class (`shape`); nothing that needs a clock | `annall`, `draugr`, `eitri`, `runstav`, `saman`, `stig`, `villa` |
| `verk` | the coordination tools on `mimir` (the 16 tools, the `work` and `memory` facades, the memory and research ops, the tool lists per tier, the `Hub` port the hub implements); it owns no store: every write goes through `norn`'s writers, and who calls is `norn::identity::Identity`. No crate on the runner side depends on it (`[[layer]]`), so a change in a tool rebuilds only the tools' users | `draugr`, `eitri`, `mimir`, `norn`, `runstav`, `saman`, `schemars`, `stig`, `stund`, `urdr`, `villa`, `vordr` |
| `eykt` | the clock (virtual in a test build, one per process; every crate reaches it as `eykt::clock`), the stall watchdog, stage timestamps, the ordered disk writer (`disk`), the step snapshots (`snapshot`); the project of a folder is `norn::project::folder`, beside its door | `eitri`, `gleipnir`, `saman`, `stofn`, `stund`, `urdr`, `villa` |
| `vaka` | the hub's watch over itself, which works while the runtime does not: the control thread with its own socket, the watchdog, the hang count and the forced end (`control`), the dump of the hub's own state (`stacks`). It names no service: the server gives it the runners queue as a port (`host::QueueDump`, implemented in `front/hosts.rs`) and the stores' readers as a closure; the socket's client is `kvedja::control` | `annall`, `draugr`, `eitri`, `eykt`, `runstav`, `saman`, `stig`, `stofn`, `stund`, `urdr`, `villa` |
| `vitni` | the hub's log (`log`: JSON lines, the stderr layer, `rfc3339`, `parse_rfc3339`), `runtime.db` (`runtime_db`: its schema as data and its opener) and the key-value calls on it (`kv`: `kv_get`, `kv_set`, `kv_del`), and the writer of work.db (`coord`: `Writer`, what a write wakes, `Signals`, the `tx` row of a write, `tx_meta`, and a writer's error as a method answers it, `fail`; the hub reaches it as `coord`, whose broadcaster and housekeeping stay in `holl`) | `eitri`, `eykt`, `mimir`, `norn`, `runstav`, `saman`, `stofn`, `tokio`, `urdr`, `villa` |
| `hattr` | the settings the hub reads itself (`settings.toml` and the shipped defaults as data, the runtime settings, their checks and fallbacks, the per-scope overrides, the container caps, an agent profile by name and its gateway chain), the settings by name for a part that can run in a service (`reads`) and the bases of the hub's connections (`host`) | `eitri`, `eykt`, `forseti`, `hrafn`, `jord`, `norn`, `runstav`, `saman`, `stofn`, `straumr`, `urdr`, `villa`, `vitni` |
| `kall` | the hub's call to the editors: a client's outbox (`conn::Outbox` and its pure core), the editors the agents' settings tools ask (`settings::agents::Editors`), where an event goes (`debug::{Sink, Delivery}`), `event_line`, and what the agents' entries look like on the wire to an editor (`agents::{wire, markdown, tool_output, attention}`) | `eykt`, `runstav`, `saman`, `stofn`, `villa` |
| `safn` | the Extensions view's catalog: the sources, the cache, the ranking, the language packs and the installed plugins as rows (`extensions` less its methods) | `runstav`, `skald`, `villa` |
| `spegill` | recording a run and replaying one (`DRGNX_RECORD`, `DRGNX_REPLAY`: the gateway's tap, the agents' line taps, the MCP calls, the worktree's changes; the replayer and the provider substitution); the hub passes in its build's commit; `recording_cli` stays in `holl` | `bifrost`, `draugr`, `eykt`, `hattr`, `hermod`, `mimir`, `runstav`, `saman`, `stofn`, `stund`, `villa`, `vitni` |
| `las` | the provider locks (`LaunchPlan`, `Enforced`, the files each agent CLI reads, the paths a session may not change, the hooked kinds); the hub reaches it as `agents::lock` | `eykt`, `forseti`, `gleipnir`, `hattr`, `hermod`, `norn`, `runstav`, `stig`, `stofn` |
| `kanna` | the agent's browser: where to find one (`resolve`), `browser install | list` (`install`), the host in the sandbox (`host`), the CDP broker (`broker`, which acts on the gate's decision, `stofn::gate::Gate`), what no grant opens (`nevers`); `browser::check` stays in `holl`, `browser::web` is `einherjar`'s | `bifrost`, `eitri`, `eykt`, `gleipnir`, `hattr`, `heimdall`, `hlaup`, `jord`, `mimir`, `runstav`, `saman`, `stig`, `stofn`, `stund`, `villa` |
| `dromi` | Gleipnir as the hub uses it (`sandbox`: the closed paths, the helper, the spawn, the tier check `detect`, a session's jail and the browser's layer, `sandbox check` and `sandbox run`), the settings files a job's sandbox pins (`sandbox_settings`), the Network cell (`NetCell`), a resumed session's grant (`Grant`, `checked_file`), a session's scratch dir and the launch of an agent CLI or a job in its jail (`launch`, was `agents::launch`; the hub reaches it under that path) | `annall`, `draugr`, `eitri`, `eykt`, `gleipnir`, `hattr`, `kanna`, `las`, `minni`, `norn`, `runstav`, `saman`, `spegill`, `stig`, `stofn`, `villa` |
| `bok` | the Jupyter notebooks: the open notebooks and their events (`hub`, `book`), a kernel's process, sockets and connection file (`kernel`, `session`, `spec`, `wire`), the outputs, the tails and the kernel log; the hub reaches it as `notebook`, and the `notebook/*` methods (`notebook::rpc`) stay in `holl` | `draugr`, `eitri`, `eykt`, `hrafn`, `kall`, `las`, `saman`, `stig`, `stofn`, `villa`, `vitni` |
| `muninn` | the hub's memory: Hrafn in the hub (`search`: where models live, the consents and the download, the engine and the embed worker, the vector caches, each project's index with its tiers, sources and gates, the battery rule), the entity embedder and its chain (`embed`, `chain`, `embed_direct`), the vector server (`embed_serve`), `search eval` (`eval_cli`) and the parse worker (`parse_worker`); the hub reaches it under those paths. The search service asks the hub through `host::Host`, and the hub asks the search through `index::Index` ([The hub and its search](#the-hub-and-its-search)). The method handlers (`search::methods`, `search::Hub`) and the hash of a file's lines (`workbench`) are here too; the MCP backend (`holl::search_mcp`), `search_cli` and `embed serve's call to the running hub (`embed_serve::run`) stay in `holl`, (the embedder's rows through the gateway are `hlid`'s `gateway::embed_tests`) | `annall`, `bifrost`, `draugr`, `dromi`, `eitri`, `eykt`, `gleipnir`, `hattr`, `hefill`, `hrafn`, `hrafn-embed`, `hulda`, `norn`, `runstav`, `saman`, `skald`, `stig`, `stofn`, `urdr`, `villa`, `vitni` |
| `skyggna` | the debugger: the debug sessions over DAP (`session`, the hub's `Debug`), the adapters, launch.json and how an adapter is reached (`adapters`, `launch`, `launchers`), breakpoints, recorded runs, forks, bisects, heap graphs, inline values, the run files' keys, and the editor's marks (`marks`, was `editor::marks`); and the method handlers (`wire`, `agent`, `bisect_wire`, `fork_wire`, `heap_wire`, `origin_wire`, `runs_wire`). The hub reaches it as `debug`. Its `host::Host` is what the handlers ask the hub for: the matrix's answer to an agent's call, the editors' feed, `runInTerminal`'s terminals, a bisect's sealed jobs (it has no other way to start a program for a bisect) and the edit history (`host::History`); the hub's side is `holl/src/debug_hub.rs` | `annall`, `dromi`, `draugr`, `eitri`, `eykt`, `gleipnir`, `hattr`, `hrafn`, `kall`, `kanna`, `las`, `norn`, `rodd`, `runstav`, `saman`, `skald`, `stig`, `stofn`, `stund`, `urdr`, `villa`, `vitni`, `vor` |
| `tulkr` | the client of language servers: JSON-RPC to one server over its stdio (`client`: every wait of a caller has a limit and the reader never waits for the writer; a request that its caller drops is cancelled; with an `Owner` it also answers the server's `workspace/configuration` and capability registrations, refuses `workspace/applyEdit`, and hands its notices to one reader, `notices`, with limits in number and in bytes), the ready rule as data and the status it gives (`ready`), places in the server's encoding (`place`) and the mock server of the tests (`mock`, feature `test-hooks`). It knows nothing of any language and starts no program. `skyggna`'s `lsp_command` is its caller, `holl` re-exports it as `servers` | `eykt`, `saman`, `stund`, `villa`, `annall`, `vor` |
| `straumr` | the change bus (data-flow design §3, §8): a `Change` per commit `(store, instance_id, version, cause, delta)`, a bounded ring per store (by count and bytes, deltas joined per entity before any is dropped), a `Subscription` of cursors that resumes from them or gets one typed `Resync` (`behind`, `instance_changed`) naming the snapshot to pull, the cause rule (a change waits until its cause is applied, and resyncs on overflow), and lag and resync metrics. An owner publishes from its `transition`, after its commit, and never waits for a subscriber. The stores' versions, kept outcomes of `(actor, req)` commands and outbox are urdr's (`urdr::version`, `urdr::req`, `urdr::outbox`), in runtime.db and history.db | `saman`, `serde`, `tokio` |
| `leidangr` | the jobs and the runners: the execution layer (`exec`: a job's unit, container, network, keys, packages, progress, log, summary and its end, `ends`: the wake text and the evidence of a job), the queue over every machine, the runners' link, sync, the returned changes, keys, the clouds (`runners`); the hub reaches it as `exec` and `runners`. Ports keep it below the hub: the hub's work graph, event feed, sessions' store and project table (`Hooks.{work, events, sessions, projects}`), `Hooks.cards` (`hostgrants::CardHub`: the loop that follows a job's proxy is here; the hub decides, posts the card and reads the grants) and `Hooks.history` (`ReturnedHistory`: a runner's returned changes as one version of the edit history). Its method handlers (`exec::methods`, `exec::check`, `runners::{methods, jobs, controls}`) reach the hub only through `host::Host` (which `holl::Front` implements); `holl` keeps what composes them: the runner's opening, the registry's making and first links, the sealed jobs' start, `log_watch` and `hostcards` (the hub's half of the host-port cards): each row asks for one answer (the worktree of a call, the matrix's verdict, one setting of the closed `HandlerSetting` list, the send mode judged and written in one call), a hub that does not answer is an error that no handler takes for a yes, and the handle of an ended call is refused. The job keys are the hub's object (`Host::job_keys`, `Hooks.keys`): the queue reads them and records where they went | `aws-sigv4`, `bifrost`, `draugr`, `dromi`, `eitri`, `eykt`, `ferja`, `forseti`, `gleipnir`, `hattr`, `hlaup`, `hofr`, `jord`, `kanna`, `las`, `mimir`, `norn`, `openssh`, `runstav`, `saman`, `sleipnir`, `stig`, `stofn`, `stund`, `urdr`, `villa`, `vitni`, `vordr` |
| `hofr` | the protocol between the hub and its runners: the frames, their wire (`FrameReader`, `FrameWriter`) and `PROTO_VERSION`; pure, no file, process, thread or clock ([sleipnir.md](sleipnir.md#the-protocol)) | `forseti` |
| `jord` | the host layer: what the hub and the runners ask of the machine they are on (`linux`: the probe, the slices and units, the pressure files, the network, the one podman argv, the mounts a job gets; `darwin`: the same questions on a Mac and an attempt's process there), with no pool, slot or attempt in it: a caller gives it paths and plain values ([sleipnir.md](sleipnir.md#the-machine-probe-linuxprobe)) | `annall`, `draugr`, `eitri`, `forseti`, `gleipnir` (feature `runner`), `hofr`, `njosn`, `saman`, `stig`, `stund`, `villa` |
| `stjorn` | the control layer: plan runs (`runner`: jobs, their git and merge gate, clashes, reviews, huddles, predictions, fallbacks), orchestration (`orch`), the records importer and their views (`records`), the graph's stores and backups (`graph`, `store`, `backup_timer`, `history_backup`: the edit histories' nightly copies), forecasts, budgets and the subscriptions' pace (`forecast`, `budget`, `budget_detail`), planning with the user (`say`), briefs (`brief`), the manager role (`manager`), the supervisor (`supervisor`), the permissions matrix (`matrix_gate`), outside agents (`outside`), the hook points, plugins and abilities (`hook_points`, `plugins`, `abilities`), worktree bases (`bases`), the checkout a file is in (`checkout`) and the proxy's pinned names (`pins`); the hub reaches each under its old path. Its code takes a `host::Host` (the hub's parts at or below it) and reaches what is above it through ports: `Agents` and `AgentSession` (the sessions), `Timeline`, `History` (a merge's record, the base commits predictions read), and the closure `records::Views::set_reanchor` (the comments' re-anchoring); `holl::Front` implements them (`front/hosts.rs`). The tests that build a front stay in `holl` beside the re-exports (`runner`, `runner::{effects, huddle, predict}`, `records::{disk, write}`, `forecast`, `budget`, `say`, `brief`, `matrix_gate`, `outside`, `abilities`); feature `test-support` gives them `records::fixture` | `brokkr`, `dromi`, `eitri`, `eykt`, `forseti`, `gleipnir`, `hattr`, `hrafn`, `kall`, `kanna`, `las`, `mimir`, `norn`, `runstav`, `saga`, `saman`, `spegill`, `stig`, `stofn`, `urdr`, `verk`, `villa`, `vitni`, `vordr` |
| `starf` | the work facts: the asks behind each step (`work::asks`), paragraph comments (`work::comments`), the conclusions' steps (`work::conclusions`), a step's detail and the lines an edit names (`work::detail`, `work::edit_lines`), the machines (`work::machines`), presence (`work::presence`), the files a shell command names and those its processes opened (`work::shell_read`, `work::trace`), specs and subagents (`work::specs`, `work::subagents`), the effects of a change on the tasks (`work::task_effects`), and the timeline of every session's steps with what a revert cannot undo (`timeline`, `timeline::effects`); the hub reaches each under its old path. Its code takes a `host::Host` (stjorn's, plus `timelines`, `machines`, `asks`, `stamps`, `presence`, `traces` and `me`), and reaches the sessions and the edit history through stjorn's ports (`AgentSession::{is_free, steps_written, open_shell_command, conclusion_recorded}`, `Agents::recorded`, `History::{newest_write, edited_files}`); `holl::Front` implements them. What reads the edit history stays in `holl` (`work::{changes, edits, target}`, `timeline::snapshot`), with the tests that build a front (`timeline::effects`, `work::comments`); feature `test-support` gives them `timeline::Snap::for_test` | `eykt`, `gleipnir`, `hattr`, `kall`, `norn`, `runstav`, `saga`, `saman`, `stig`, `stjorn`, `stofn`, `urdr`, `vegvisir`, `verk`, `villa`, `vitni` |
| `fylgja` | what goes with every agent session and outlives it: other CLIs' past sessions, found, read read-only and indexed (`past`), who an agent is on screen (`identity`), the folders the user trusted (`trust`), the mode and model switches inside the lock and the facts behind the panel's chips (`config`, `explain`), a session's Always ledger (`grants`), its prompt queue (`queue`) and its transcript on disk (`transcript`); the hub reaches each under `agents::`. It takes no front: the `agents/history/*` methods are `einherjar`'s (`past`; the rows that build a front are `holl`'s `agents/past_tests.rs`; feature `test-support` gives them `past::fixture`) | `eykt`, `hattr`, `las`, `minni`, `runstav`, `saman`, `stjorn`, `stofn`, `urdr`, `villa` |
| `hefill` | the agent workbench's core, with no front (docs/guide/workbench.md): the agent session (`session`: one agent process, named by its bridge identity `ext:KIND:PID-HASH`, which joins the agent CLI's hook sessions to its bridge by the agent's process and ends with that process; one state type, one `transition`, the `agent_session` table of `runtime.db` made by that file's step 13; `handle`, `ledger`, `read` (pure: a range's handle, the parts of a read judged against what the session was sent, the text of an answer) and `seen`, the seen ledger's store, made by step 14) | `serde`, `serde_json`, `sha2`, `similar`, `urdr`, `villa` |
| `einherjar` | the agent sessions: the hub's session table (`Hub`), each session's ACP connection, launch, turns and their pure core, steps, wheel, rows and panel (`session`, `wheel`), the rewind and the fork (`rewind`), the hand-off summary (`handoff`), the delivery of messages and the wake at a job's end (`deliver`, `wake`), the provider proxy (`net`), the probe (`probe`), the `before_tool` tool (`before_tool_tool`), the pair door (`pair`), the follow feed (`follow`, was `editor::follow`), the other CLIs' past sessions' `agents/history/*` methods and their index's watch (`past`; a resume reads only a regular file under its CLI's own root, by its real path) and each browser session's web proxy (`web`, was `browser::web`); the hub reaches each under its old path. Its code takes a `host::Host` (starf's, plus `agent_hub`, `mcp`, `pair`, `follows`, `shell_env`, `provider_key_envs`, the past sessions' index and the disks its scan waits on, the hub cell the hooks reach the hub through, the gateway's registrations, the history's watch and pending reverts) and reaches what stays above it through ports: `host::Mcp` (the sessions' MCP sockets, `sessions::Sessions`) and `history::{EditHistory, TreeHistory}` (a step's claim, its anchor, a hold's boundary and changes, an agent's write recorded; `history::wire::Histories`). A session is stjorn's `AgentSession` here (`port`). The tests that build a front stay in `holl` beside the re-exports (`agents::{session, handoff, rewind, wake}`, `browser::web`); feature `test-support` gives them the unsandboxed test launch | `dromi`, `draugr`, `eitri`, `eykt`, `fylgja`, `gleipnir`, `hattr`, `hermod`, `kall`, `kanna`, `las`, `mimir`, `norn`, `rodd`, `runstav`, `saman`, `spegill`, `starf`, `stig`, `stjorn`, `stofn`, `urdr`, `verk`, `villa`, `vitni` |
| `hlid` | the hub's model gateway: the provider table, the keys in memory, the registrations, the listeners and the spend. It is above `stjorn` and `muninn` and names no crate above itself; it asks the hub through `host::Host` (its gate, whether a session is live, a session's `gateway.sock`, a clear of its tool results, its input count), which the front implements in `front/hosts.rs`. The front serves the `gateway/*` methods and `holl` re-exports it as `gateway` | `annall`, `bifrost`, `draugr`, `eykt`, `hattr`, `hulda`, `muninn`, `norn`, `runstav`, `saman`, `spegill`, `stjorn`, `stofn`, `urdr`, `verk`, `villa`, `vitni` |
| `laekr` | the hub's edit history: the streams service, the undo of agents' work and the git actions. It is above `einherjar` (an undo stops, prompts and rewinds sessions); no crate below names it. Its code takes a `host::Host` (einherjar's, plus the streams, the reverts, the disks, the seen ledger, the deny list and the editor's unsaved texts) | `einherjar`, `hattr`, `muninn`, `runstav`, `stjorn`, `straumr`, `urdr` |
| `kvedja` | the command-line client of the hub (Task 6 of the CLI registry plan moves it in steps): the one hub per data dir (`lock`), the blocking client (`client`), the control socket's client and the bridge's two local tools (`control::{client, mcp}`), `ensure` and `stop` (`supervise`), the file the idle watch looks at (`idle`), the MCP search tools and their `Backend` trait (`mcp`; the hub's `HubBackend` stays in `holl::search_mcp`), the numbers `version` prints (`version`; the build id is `holl`'s, passed in), `update`, and the command files (`agents_cli`, `agents_kit`, `agents_run`, `door_cli`, `embed_serve::run`, `graph_cli`, `job_cli`, `jobs_log`, `machines_cli`, `outside_cli`, `packs_cli`, `plugins_cli`, `recording_cli`, `runner_cli`, `search_cli`, `settings_cli`, `setups_cli`, `stacks_cli`, `jobs_cli`, `store_cli`), the token benchmark (`eval`, `drgnx eval tokens`), `bridge` (`mcp-bridge`) and the command line (`cli`, with `run`: `kvedja::run_client` runs every command it owns and gives the hub-side ones back to the binary: `serve`, `status`, `doctor`, `restart`, the sandbox helpers, Hrafn's workers and the test-hooks mocks); `holl` re-exports each under its old path | `annall`, `draugr`, `eitri`, `eykt`, `hattr`, `hlaup`, `hofr`, `jord`, `kanna`, `leidangr`, `mimir`, `muninn`, `norn`, `runstav`, `skald`, `spurn`, `stig`, `stjorn`, `stofn`, `stund`, `urdr`, `verk`, `villa`, `vitni` |
| `holl` | the hub itself (server, front, connections, sessions, the list of the [open projects](#open-projects) and every method handler that takes the front; its build script stamps the build id): above every hub crate and below the binary `ratatoskr`. Feature `test-hooks` turns on the test-only surfaces | every hub crate above |

## Settings by name

A part of the hub that can run in a service reads each setting by its name, so the same code runs in the hub and in the
service.

- `hattr::reads::Reads` is where the values come from. The hub's settings (`hattr::Settings`) implement it, and the view of
  a service (`hattr::View`) too.
- The part has one file with its settings, written with `hattr::reads!` (the search: `muninn/src/search/reads.rs`). A line
  gives the constant, its type, the name of the setting and its field of `hattr::RuntimeValues`. A name that is no
  runtime setting does not build.
- The same lines make `NAMES`. This is the list of settings that the service of the part declares and gets. A test of
  `muninn` finds a setting that is read on another way.
- The type, the default and the checks of a setting are in `hattr` only. A setting that cannot be read is an error, never
  a default.

```rust
hattr::reads! {
    RERANK: bool = "search.rerank", search_rerank;
}
let rerank = RERANK.get(&*host.reads())?;
```

`get_for` gives the value for one project, and none when the project never sent its settings.

## Open projects

`holl::projects::OpenProjects` is the state type of the projects that the hub has open: one entry for each project id,
and one writer, `transition`. The front holds it (`holl::front::opens`), and each change is one change of the bus store
`projects`, which names the projects whose entry changed. The search asks for each step through one port method
(`muninn::host::Host::project_moved`): before it opens a project, and at each open, failure and close. A refusal stops
the open. The parts below the hub read the list through the port `stjorn::host::Projects`.

| State | Carries | Leaves by |
|---|---|---|
| `Opening` | why (asked for, or again and for what), the epoch, whether the index process was told | open, failed, a reason to open again, a delete, a stop |
| `Open` | the epoch | a reason to open again, a delete, a stop, the end of the index process |
| `Closing` | why (deleted, the hub stops, or again), the epoch that ends | the end of the close |
| `Closed` | why (deleted, the hub stopped, the open failed and how, it failed and can be tried again, the index process is down) | somebody asks for it, or a change of the settings while it is held and its index did not open |

- **An epoch** is the number of one opening. A report names its epoch, so a late one is refused and changes nothing.
- **A holder** is an agent's session or an editor, with the checkout it needs. The entry has the holders beside its state,
  in every state: a session and an editor hold only once, so a project that closed (its open failed, it ended the index
  process, its index was deleted) and opens later follows the checkout of each holder that lives. A checkout is followed
  while the project is open and the checkout has a holder. A hold does not open a project, and the last release does not
  close it. The end of a connection and the end of a session release what they hold.
- **A settings file that cannot be read** fails the opening of its project. Nobody asks for that project again, so the
  hub tries each held project that did not open for its index again at each change of the settings. The repaired file is
  then followed: a waiting merge lands. One that nobody holds stays closed, as one that can be tried again.
- **An opening that nobody waits for** (`Asker::Nobody`, `ProjectMove::OpensUnasked`). An agent's hook asks before each tool
  call whether the index can answer (`Index::can_answer`). On a "no" for a project that has an index and is not open, the
  search opens it for the questions that follow; without that, an agent that uses grep would never get the search after a
  start of the hub. The list lets one opening begin, however many agents ask. It refuses a project whose index did not open,
  with the reason, until the settings change, a question that waits for its answer asks for the project, or the hub starts
  again. The search itself refuses a repository without an index, an index that the user stopped, and a folder that the
  deny list refuses. A project that is open stays open until the hub stops or its index is deleted.
- **A question before a tool call runs no git** (`agents/can-answer`; the hook waits 100 ms). The checkout of a path,
  the main checkout of a worktree and whether the repository points back to it come from git's own files
  (`muninn::search::checkout`), read at each question, so nothing is kept that could go stale. An open project is found
  by its main checkout, with no identify. Whether a project inside the agent's folder is indexed comes from the open
  projects (`Index::indexed`), with no store read; a search that cannot say it, and a checkout that the files do not show
  (a `.git` that is a link, a `core.worktree`, a config with an include or one that is not UTF-8), give "no", and the
  hook allows. Whoever writes a folder writes its `.git` file, so a checkout is known only when the git folder says
  that the folder is its tree (it points back, or `core.worktree` names it). The `code`, `change` and `tx` tools ask
  `git worktree list` where the files of a repository do not say; so `--separate-git-dir` and the like still work.
- **Each other question of a hook is as cheap.** A hook asks several things before one tool call, each within 100 ms.
  - `search/why {held: true}` reads the rows of the open index, in the view of the checkout it names (a worktree's
    own once it is seeded, the base's until then): no rule, no git. A project that is not open holds nothing.
  - `search/list {counts: false}` gives the roots and counts no store's rows or bytes.
  - `settings/get` identifies a folder with git once. After that it compares the `.git` entry that the folder is under
    (its file and its birth time) with the one of that time, so another repository in the folder is identified again.
    Identify runs five git processes, one of them a walk of the history. An answer that git had no part in (`git_error`)
    is not kept.
  - `agents/hook-call` is the hook's mark of which agent makes a drgnx call, kept in memory until the call takes it
  ([agent-tools.md](agent-tools.md), "Which agent makes a call").
- `agents/id-check` is a read: the faults of the records of outside agents, for `drgnx agents hook stats`.
- `agents/hook-session` has the search open the project of the session's folder, as an unanswered
    `Index::can_answer` does.
  A ratatoskr test counts the git processes of a whole `pre-edit` call: none.
- **A hold of a project whose opening never began** (the user's deny file is broken when the hub starts, and the sessions
  resume) makes its entry first: `Closed`, with the reason that the open failed. The project's id comes from its
  repository, not from its index. When the file is repaired and the project is asked for, the opening follows the held
  checkout. A folder without an id cannot be held.
- **The followers** wake on the bus store `projects`, read the list and follow each new epoch, so a project that closed
  and opened again (a change of the deny list, a new engine, a new base) is followed as before. There are two: the
  merge queue's ref watcher (`stjorn::refs::follow`), and the task that brings each held checkout into the watcher of
  its project (`laekr::streams::tap::follow`). `streams/open` and the start of a session hold the checkout, and
  `streams/open` answers when it is followed. The index follows its own watcher inside the project.
- **The hub's stop** closes the list first: nothing opens after it, and then each open project closes.
- **A project that ends the index process.** An opening that was sent when the process ended is a suspect, and is sent
  again alone. A second end closes only that project, until the user asks for its index. `search/index` goes to the
  process, which says with the opening that the user asked by name (`ProjectMove::Opens`). When the process is given up
  (`IndexDown`), the projects closed that way since the last one that opened are no longer blamed.
- **A restart.** The hub starts with an empty list. An end of the index process opens again what was open.

## The hub and its search

The search is a process of its own, the service `index` ([Services](#services)). It has the indexes, the vectors, the engine,
the vector server and `search.db`. The hub and the search ask each other in questions. Each question and each answer is a
value: no call gives a handle of a database, a lock or a shared object, and each answer is awaited. A test of `muninn`
reads the two traits and refuses any other call.

| Direction | Trait | Implemented by | Over the link by |
|---|---|---|---|
| the search asks the hub | `muninn::host::Host` | the front (`holl/src/front/hosts.rs`) | `muninn::far::FarHost`, in the process |
| the hub asks its search | `muninn::index::Index` | `muninn::index::Here`, in the process | `muninn::far::FarIndex`, in the hub |

- **The two sides.** `muninn::process::Process` is the whole search in its process: it takes the lines of the hub and
  knows no socket. `holl/src/front/index/linked.rs` joins it to the link, declares what it gets (`muninn::search::needs`)
  and answers its questions with the front.
- **The lines that come first** are the settings, the user's deny list (`index/deny`) and the secrets, in this order. The
  search opens `search.db` when it has the settings, and answers nothing before it has the deny list. A later line of
  these that it cannot read ends the process: it would go on with what the user has changed. For each question the search
  asks the hub for a look at the user's deny file (`index/deny-look`; [store.md](store.md), "The look at the files").
- **The projects.** The hub's list says which projects are open ([Open projects](#open-projects)). A task of the hub
  (`linked::follow`) has each new process open the projects of the list. When the search is down, each project is closed
  with that reason, and it opens again after `services/restart`.
- **A project that ends the process** while it opens is a suspect, and the next process is told to open it alone. When that
  one ends too, the project is closed (`EndedIndex`) and the end is a handled one: `Handler::ended` of the hub's side says
  true, and the supervisor does not count it for "too often". Three handled ends in a row are `down`; a project that reaches
  `Open` sets that count to 0 (`Services::progress`). At that `down` the projects of the row are closed as "the search is
  down", and open again with the others.
- **A question during a restart** is `unavailable` at once. For an agent the hub is the client: `for_an_agent`
  (`holl/src/front/index.rs`) waits until the service runs, on the bus store `services` and for at most 40 s, and asks once
  more; a second loss is an error, and a row that writes and had reached the search is not sent again. A command waits
  before it asks (`kvedja::client::Client::call_of_command`).
- **Settings and answers.** An answer can overtake an event on the link. The answer of the question for a project's settings
  (`Host::settings_of`) thus names the generation of the settings that it is about, and the search waits until it has that
  generation: for at most 10 s, and until the link ends. Both are errors.
- **The bus.** The search publishes its stores to the hub, and follows two of the hub's: the streams and the records. The
  pressure of its disks crosses under a name of its own (`disk-pressure/index:<disk>`), so it does not write the hub's.
- **`search/read` and `search/bypass-deny`** are the hub's own rows. They work while the search has no process.

- **One file has the search:** `holl/src/front/index.rs`. The rows of the wire and the agents' tools go through its
  `serve`, and every other part of the hub asks `front.search`. A test of `holl` refuses the search's own names in any
  other file.
- **A step of a project** (`project_moved`) counts from its call, whether the answer is awaited or not. A drop cannot
  wait, and the steps of one project keep the order of their calls.
- **Which project a folder is in** (`WhichProject`) has an error of its own, `Unknown`, which never means "in no
  project". While it is unknown, a project does not open on another base than `search.base` names, and the index of a
  folder that the deny list refuses is not deleted.
- **The gateway** answers one question for the servers that embed, the vector providers and their stamp.
- **Texts that are not on disk** go to the search once: a question tells the hashes of the texts that it has, and the
  answer has the text of each other path (`muninn::host::texts`). The search keeps the texts of the last answers by their
  hash, 16 MiB at most (`muninn/src/search/held.rs`). It drops them all when the deny list changes, and the ones of a
  project when it ends. Which texts a path has is asked for each question, so a kept text can be missing and never old. A
  text that is larger than the limit is searched as every other one, but not kept: each answer has it again.
- **The entity embedder stays in the hub**, beside `work.db`. It asks the search for the vectors of a local model by the
  model's name (`Index::embed`); another model is an error, never vectors under the wrong name.
- **`search/read` is the hub's** (`holl/src/front/index/read.rs`): it judges a read by the seen ledger in `runtime.db` and
  holds no line back as sent, because a session and its subagents ask under one key. With `fold` (the `code` tool sends
  it unless the call says `full: true`), a range over `hefill::fold::FOLD_BYTES` is folded by `hefill::fold::shape`
  from the file's definitions, parsed in the hub: signatures and one line for each long body, with no handle. It asks
  the search only where a symbol is defined.
- **The text of the `code` tool's answers** is made in `kvedja::mcp` (and `kvedja/src/mcp/short.rs`): handles only
  with `handles: true`; an outline's fields as counts; footers only when the view lags or the vectors are not current.
  The user's `drgnx search` prints the long forms (`render`, `render_outline`, and so on).

## The hub and its jobs

The jobs are a process of their own, the service `runners` ([Services](#services)); a person reads "the jobs service". It
has the queue, `jobs.db`, the job folders, the links to the runners, the local runner and the disk engine. The hub keeps
the sessions, `work.db`, `runtime.db`, the edit histories, the job keys and each decision about what an agent may do. A
crash or a kill of one of the two does not end the other's work.

| Direction | What | In the code |
|---|---|---|
| a client asks the jobs | the rows of `exec/*`, `jobs/*` and `runners/*`; the hub's own are `runners/keys` and `runners/keys-held` | `served_by` in the registry; the handlers are `leidangr::rows` |
| the hub asks the jobs | what its other parts need of a job (start a sealed one, stop, read, "is a job busy in this folder") | `stjorn::host::Jobs`, by `holl::runners_jobs` |
| the jobs ask the hub | what the hub decides or stores | `leidangr::host::Host`, by `holl::runners_service`; the hub's side is `holl::runners_port` |

The names of the calls and events, and the type of each line, are once in `leidangr/src/port.rs`, for both sides.

- **The lines that come first** are the settings that the service declares, the environment that a job starts with, and
  the names of the job keys. The service opens its queue when it has what the queue reads, so no job starts on a default
  that the user has changed.
- **A gate is asked, never told.** The hub forwards a row as it came and does not read its params. The handler in the
  service asks the hub to judge (`Host::judge` and its like) and names the call by its handle. The hub finds the caller in
  its own record of the calls that are open on this link (`runners_port::Calls`); it takes no caller from the service. A
  handle that is unknown or has ended is refused. No answer means no: the action does not occur, and the caller gets the
  reason.
- **No answer is never "no job".** The hub's call has a bound of 60 s (`runners_port::CALL_WITHIN`); the calls that work on
  a machine (`runners/add`, `check`, `upgrade`, `probe-host`, `remove`) have none. A call that was lost is `unavailable`,
  and `data.sent` says whether it can have run. A reader that decides takes the careful side: a merge gate waits as if a
  job were busy (`runners_port::busy_in`), and a session counts as one that waits on a job (`LiveJobs::has_jobs`).
  This is so while the service starts, or starts again. When the service is down for good, or says that its runner is down
  (its job store does not open), no end of a job will come: then a session counts as free, and the messages that wait for
  it are delivered. Only the delivery of messages reads it so. An update still takes jobs that are not known as busy.
- **No answer of the port grows with the store.** The link refuses a line over 16 MiB (`runstav::line::MAX_HUB_LINE`),
  and the job store holds thousands of ended jobs. So no call gives every job. The hub asks for the jobs that wait or run
  (`jobs-port/job-live`), and the sweep that looks for an ended job with no wake asks for ids and sessions in pages
  (`jobs-port/job-ended`), then reads one job by its id.
- **The record of an ended job comes from `jobs.db`.** A list of all reads the ended jobs' records in pages of 200, and a
  read of one job reads its record, both on the store's reader threads, so they wait for no write and hold none. An end
  that is not committed yet comes from the owner's memory.
- **A hub that refuses the runner records** (its `work.db` is one that it does not take) is no end of the jobs service:
  the service answers, keeps its queue closed and runs no job. Its calls are refused with the reason, `status` shows it
  as `runners`/`down`, and each next call of the hub tries to open the queue again, with no timer.
- **A start that was lost.** The hub's own start of a sealed job has a request id. When the link ends before the answer,
  the hub asks once more on the next link with the same id, and the job store gives the first outcome
  (`RunnerJobs::start_sealed`). A client's start has no such id, so it is not sent again: the client says that the outcome
  is not known.
- **What the hub follows** is the set of the live jobs of the sessions (`holl::live_jobs`), and the ends. The service is
  the one writer. A new link brings the whole set first. While there is no link the last set stays and says that it is
  old. An answer of the service carries the generation of the set that it saw, and the hub gives the answer on when it
  has that generation, so an answer never speaks of a job that the hub does not know.
- **What must not be lost** stays in the outbox of `jobs.db` until the hub has answered for it: the end of a job's
  record in the work graph, the end of a job as evidence (`job::owed`, below), and [the end of a check](#runners-keys).
  The hub takes the same end two times with one effect.
- **An owed end.** The batch that ends a job also writes that its end is owed (`end-owed` in the outbox), and the hub's word
  (`jobs-port/job-settled`) removes it. The question if a tree is busy reads the live jobs and the owed ends in one look at the
  store, so there is no moment, and no restart, in which a job neither runs nor is owed. A reader that may have missed an end
  asks which ends are owed (`jobs-port/owed-ends`).
- **A read that fails is no answer.** "The store cannot be read" is an error to the caller, never "no such job". A job whose
  end met such an error is tried again at the next end of a job or the next question about a tree; until then `status` has a
  `job-end` row that names it (unit tests `exec::tests::owed_ends`).
- **The hub's files** are the hub's to remove. The disk engine in the service plans over them by four questions
  (`runners_port::disk`). A question with no answer is "not known": nothing of the hub's is removed, and the disk row says
  so.
- **The store of the runners' records** is `work.db`, so the service reads and writes a record by calls
  (`runners_service::Records`). A runner's applied changes go into the edit history of the project in the same way,
  before the files are written.

**When the jobs service ends**, by a crash, a kill or `drgnx services restart runners`, the hub starts it again
([Services](#services)), and its start is the same as after a restart of the hub:

| Job | While the service is away | At its next start |
|---|---|---|
| on a runner, the local one too | it goes on in its unit | the link comes up, the runner's `hello-ok` lists the attempt, and it goes on |
| on a runner that lost it, when the service ended before the job went back to the queue | it waits | it goes back to the queue; a job that selects rows first reads the rows that the lost attempt's log shows |
| in the queue | it waits | it waits again, from `jobs.db`; `jobs why` says that the jobs service restarted |
| here, plain or sealed; a server; a container with no network and no key | it goes on; its wrapper writes the log and the exit | adopted, with its time box and its progress guard |
| a session's | the same; its network is the proxy in the hub | adopted |
| here, a container with a network | it goes on until it needs its relay | ended `infra`, with the reason |
| here, with keys | nobody reads its output, and the values went with the service | ended `infra`, with the reason |

An end of that kind tells the user that the work can be half done, and nothing starts it again by itself. A job whose
start was not recorded never ran: its wrapper waits for a word that comes after the record is on the disk. A normal stop
of the hub asks the service first (`link/prepare-stop`), which ends the networked jobs, with their reason, before the link
ends.

**The supervisor never ends a job.** It ends the process groups that the service named as its children, and a job is
never named. The service has an `oom_score_adj` of 500; a job gets the hub's value back.

**Where to look.** `services/list` has the state and the reason. The service has a control socket of its own
(`hub-HASH.runners.ctl.sock`), its log and its dumps are in `hub/service/runners`, and the hub's `status` and dump ask it
([Debug](#debug-the-hubs-own-state-ratatoskr-debug-stacks)).

**Rows.** `jobs/the-jobs-service-starts-again-and-its-jobs-go-on` and
`jobs/a-jobs-service-that-stays-down-is-said-and-the-hub-goes-on` (conformance);
`control::status_and_the_dump_say_how_the_queue_of_the_jobs_service_is` in `ratatoskr/tests`.

## AI text

`complete/text` (`holl/src/complete_text.rs`) gives the editor text for the user's cursor from a model server on this
machine. The caller names the place; the hub builds the question, so no caller can send a private text:

- the file's privacy word comes first (`Denied`, `Ignored` and `NotKnown` are private), then a look for secrets in all
  that the question can hold. Each of them ends the call with `off` and no byte to a model;
- the text is the user's own unsaved text, else the saved file;
- only a server on this machine is asked (`muninn::infill::on_this_machine`), by the role `complete`.

The beginning of a question starts at a multiple of 32 lines, so the server's read of it stays while the user types.
At a new place the question is short (`first_tokens`); the full one is read behind it for the keys that follow. A
newer question of the connection, or `complete/cancel`, drops the request, and the server stops.

For a llama.cpp server the full question also holds pieces of other files (`input_extra`): the heads of at most 6
definitions of names near the cursor, from the index, and at most 4 changed parts of the user's other unsaved files.
The hub looks for them when the place changes. Each piece passes the same privacy word and look for secrets as the
file at the cursor; a piece that does not pass is left out. Other server kinds get the file at the cursor only.

The answer is one JSON value with the whole text. There is no stream in this version.

A role that names the `llama` provider with no URL is drgnx's own engine. The hub asks its search for the port
(`search/text-engine`): the search starts a second `llama-server` of the same build with the text model
(`hrafn_embed::TEXT_MODEL`), with `--cache-ram 0`, and ends it after its idle time. `search/text-model` says its name, licence, source host, the bytes that a download fetches now, whether it is
here and why the last download failed; with `seen` (a percent) it waits for the next percent of a running download.
It also says `here` (the bytes of a download that did not end) and `runs` (`card`, `cpu` or `nothing`).
`search/model-download-stop` ends the running download; what came stays, and the next download goes on from it.
`search/model-download` of the
model's id has its own consent and install row; it never starts the vectors engine, and no question downloads.
The two engines share the GPU. The text engine starts only in the memory that is free; a vectors engine that has not
the memory for its whole context at a start ends the text engine first (`EngineSpec::make_room`).

## Language servers

`tulkr` holds the hub's client of a language server and the service over it (`tulkr::service`). The service names no
server: a pack's `[[servers]]` table holds what it must know (docs/develop/packs.md), and `tulkr::host::Host` is its
one port to the hub (`holl::front::hosts`).

- **One owner for each server.** The key is the worktree and the server id. `tulkr::server::table` gives each key one
  actor, and only that actor changes its state.
- **The states are a pure step** (`tulkr::server::state`, a loop of `docs/develop/standards/control-loops.md`): each
  refusal and each stop has a typed reason, and leaves by the event that changes the fact. Settings and the deny list
  announce their changes; nothing polls them.
- **One turn at a time** for each server: it first gets the view of the caller (the documents with unsaved text), then
  the question. A person's question ends an agent's turn; the document sync is never cut.
- **The documents.** A file with no unsaved text is read again only when its length or its time of writing changed, and
  of the files that no view lies over only the last 32 asked about stay open (`view::KEPT`). A document is noted as the
  server has it when its step is queued, so what a stopped call did not send is sent by the next one.
- **What a server says by itself** about a file is kept while the server has that text: it goes when the text changes,
  and with the document, the file and the server. So the hub never gives a report of an old text as one of the new text.
  While a server that offers no answer has said nothing of the text of now, the answer says `pending`, and the window
  keeps the marks that it has: they move with the text until the next answer. A report that names no version is of the
  newest text that was sent. Such a report can be one that was on its way when the text changed, so after a change an
  agent is not given it. The answer about a file's problems has those of the server's answer and those that it sent,
  each once; a server that offers no answer is not asked, and its silence is no pass for an agent. Changes are told to
  the windows at most five times a second. A server that stops because it is idle keeps its reports, so that no window
  starts it again.
- **The newest question wins**, for one connection: a completion, hover, signature or references question ends the older
  one of its kind, at the server too.
- **The process** runs in the full sandbox with no network and, on Linux, in its own scope with a hard memory limit.
  Its peak, read from the scope, is what the next start of that server is taken to need.

## Processes

**Freed memory.** The hub and its services live long and have many threads, and glibc keeps freed memory in an arena
for each thread group. `draugr::heap` holds the two answers: a process of `serve` or `service` takes at most two arenas
from its start, and the free pages go back (`malloc_trim`, about 10 ms) at three events: in the search, after an index
merge that took steps and after a project closed; in the jobs service, once, after the load of the job store and before
it serves. No timer. Measured with 20,001 vectors (2026-12-25): 147 MiB at rest before,
96 with two arenas, 40 after a trim; the index and a question took the same time. Another system says `unavailable`.

- **The clients** (the editor, the `ratatoskr` CLI, the MCP bridge): everything they need to talk to a hub is the
  wire's types and proofs in `runstav` ([The client](#the-client)). The hub is the Rust binary; no client runs any of it.
- **The hub's environment.** One hub runs per drgnx data directory, started as
  [below](#starting-stopping-and-restarting-ratatoskr) (a user unit, a launchd job or a self-detached process), and
  it outlives the client that started it. It gets the starting client's drgnx and XDG directories as its environment
  and never a provider key (the start unsets every provider's key variable). Keys come over the
  socket instead (`gateway/keys`, below). Its `PATH` is the starting client's, until a client that read the user's
  login shell (at start and on a reload of the shell environment) finds `PATH`
  changed and sends `env/set`. The hub also reads the login shell itself (`holl/src/login_env.rs`,
  `stofn::user_env::set_from_login`): when it starts, and again when `agents/profiles` is asked, in the background, as
  `$SHELL -l -i` in the home folder. Only the `PATH` of what it reads goes into the same overlay, so a hub that no editor
  tells has the user's `PATH`; no other variable is taken, because a secret can have any name and nobody asked for the
  read. `agents/profiles` says that the first read is on its way (`reading`), or why the
  last one gave nothing (`unread`). The front serves `env/set` itself (`stofn/src/shell_env.rs`): the variables
  are an overlay in the hub's memory (`ShellEnv`), and every process the hub starts next (agent sessions, jobs, podman,
  git for plan runs) takes its environment from the process's with the overlay applied, so `PATH` is the login
  shell's directories, then the hub's own that the shell's do not name. The hub's own environment is never changed.
  A name that looks like a secret (`KEY`, `TOKEN`, `SECRET`, `PASSWORD`, `PASSPHRASE`, `CREDENTIAL`), is a
  provider's key variable, or is one the hub's own path rules read (`PATH_RULE_NAMES`: `HOME`, `TMPDIR`, `TMP`,
  `TEMP`, `XDG_RUNTIME_DIR`, `XDG_DATA_HOME`, `XDG_CONFIG_HOME`, `XDG_STATE_HOME`, `DRGNX_DATA_DIR`,
  `DRGNX_CONFIG_DIR`, `DRGNX_DIR`, `DRGNX_SYSTEM_ROOT` (the folder the browser lookup finds system programs under;
  only a test sets it, through `ShellEnv::isolated`), `SSH_AUTH_SOCK`, `DBUS_SESSION_BUS_ADDRESS`; the sockets, scratch folders and
  sandbox context are computed from them, so a shell's value must not move them) is left out of the answer's `applied`
  list; it is not an error. The editor does not send them either. The overlay is in memory only,
  so the editor sends it again at every connect (once the subscription has
  proved itself), also to a hub that restarted. The hub is never restarted for that: a restart would end its durable
  sessions. Rust ignores SIGPIPE in its own processes, so a write to a connection an agent closed is an error and never
  the hub's end.
  **Which browser the machine has** has one owner, `kanna::resolve::resolve(values, env, shell)`: it searches the `PATH`
  of the `ShellEnv` it is given. The hub's session start and its `browser/check` give the hub's `ShellEnv` (the login
  shell's directories first). `doctor` and `browser list` run in a command-line process, which has no overlay, so they
  ask the running hub: `browser/found` (user class, `writes: false`) answers `{found, fix}` from the same lookup over the
  hub's `ShellEnv` and starts nothing. They print that answer and say `from: "the hub"` (doctor: `browser.from`; `browser
  list --json`: `from`; the text form says `answered by: the hub`). A hub that runs and gives no answer (too slow, or a
  refusal) is a `fix` that says so, never a guess from the command's `PATH`. Only when no hub runs do they look in the
  process's own `PATH` (`ShellEnv::default()`), and the output says `no hub: from this shell's PATH`.
- **Ratatoskr** (binary `ratatoskr`, package `crates/hub/ratatoskr`; its code is `crates/hub/holl`;
  [runtime.md](runtime.md)), the hub: the only
  server, the only writer of `work.db` and the owner of every agent session and job.
  `drgnx serve [--foreground] [--parent-pid PID] [--supervisor none|self|launchd]`,
  `ensure`, `stop`, `status`, `doctor --json`, `restart` ([below](#starting-stopping-and-restarting-ratatoskr)) and
  `drgnx version [--json]`
  (`{version, commit, proto: 1, records: 2, sqlite, test_hooks}`; the commit is the binary's stamp, `kvedja::stamp`:
  a fixed block of bytes that the install writes after the build with `version --stamp`, else `unknown`). The binary answers to any name (`rtsk` is a symlink to it): argv[0] is never consulted. Exit codes:
  **0** asked to stop, **1** cannot start, **2** usage, **3** another hub serves, **75** restart requested.
  `main` builds the tokio runtime by hand (multi-thread, 2 workers), after the command line is
  read and before anything else (the commands that only talk to a hub never build one). Start order:
  1. The SQLite floor: below 3.51.3 it exits 1.
  2. The socket's directory, `<state>/hub` and `<state>/hub/log` are made private (`private_dir`), then logging
     starts.
  3. The lock (below).
  4. Only while holding the lock: a stale socket is removed, the cap is written (0600, a temporary file and a
     rename), and the socket is bound and made 0600.
  5. `<state>/hub/runtime.db` is opened through urdr (0600, WAL, `synchronous=NORMAL`: a commit makes no flush, and the
     store's sync thread checkpoints the WAL; reads run on read-only connections of reader threads, so no read waits for
     a write, a commit or a flush of the owner thread; the same holds for `decisions.db` and `work.db`; schema 2: the `proc` table the
     orphan reaper fills, and `msession`, the session sockets of
     [Sessions and their sockets](#sessions-and-their-sockets)). The schema manager (`urdr::schema`, one door for every
      store file) opens it: a start never changes the schema of a source or live store, and it never makes one again. A
      runtime.db with another schema, older or newer, or one that cannot be read, is refused (`doctor` names it). Only
      `drgnx update`, in a copy in a new folder, moves it forward or makes it again, and `drgnx store reset` makes it
      again.
     The runners' tables were here until an older step 12 moved them to `<state>/hub/jobs.db` (0600, WAL,
     `synchronous=NORMAL`; `leidangr::jobs_db` owns its schema, which the schema manager makes at number 1 when the
     file is not there). The chain of runtime.db starts at 12 since then: a runtime.db below 12 is a live store below its
     base, so the manager backs it up and makes it again (the queue of such an old file is not carried over). See
     [stores](../guide/stores.md).
     `jobs.db` is opened right after it, on a store thread of its own: the queue's commits never wait for the
     sessions' and the gateway's. The wait for a file another connection holds (5 s) is `stund`'s clock; a held file
     ends the start with a typed `Busy` (the store named), and no retry follows.
     `search.db` is the store of the search's process, which opens it on a store thread of its own: Hrafn's kept decisions
     (the consents, the install rows and the server pins). It is a source store: an update moves it forward and never makes
     it again, so the rebuild of `runtime.db` above does not take these rows. The hub opens it only here, and only when
     `runtime.db`'s `kv` has rows of an older hub: it moves them in and closes it before the process starts.
     `decisions.db` is opened with it, on a store thread of its own: what the user decided in the hub (the editor's
     settings sets, the budgets, the plugin approvals). It is a source store too, so a rebuild of `runtime.db` does not
     take these rows either. Each owner moves in, once, what an older hub kept in `runtime.db` (the `settings-override:*`
     and `budgets` keys of `kv`, the approval columns of the `plugin` table).
  6. The process groups `runtime.db` recorded are reaped ([The reaper](#the-reaper): a crashed run's, or the backend
     child an older hub ran).
  7. The session sockets whose owners still run are bound again. No backend child is
     started: the hub serves every method itself ([The registry](#the-registry-protocol-v1)).

  It stops on SIGTERM, on SIGINT, or one second after the `--parent-pid` process is gone (`kill(pid, 0)`; the last
  `--parent-pid` counts; real time, also under `--test-clock`). It stops accepting, ends its own sessions, then removes the socket and the cap while the
  lock is still held. It then closes every connection, after what is queued for each is written (at most 1 s for all
  of them), and the outside bridges' connections `mcp/attach` handed to MCP, so its clients see the end before the hub
  waits on anything that can hang. Last, it stops its store
  threads (runtime.db's, jobs.db's, decisions.db's and work.db's writer), and with them the threads of the
  read connections that no one else ends: work.db's coordination reader and the past sessions' index (history.db): each is
  asked to end and joined, never dropped (a drop is an error line in the hub log). Each writes what is queued to it first: no queued write is dropped
  unless the user ends the wait (a second signal, below), and the wait has no time limit. Every 5 s while a thread is still stopping, the log names it as an error, with how many
  requests it still has queued, and for runtime.db's the request it runs now (where it was asked from, how long it has
  run). A second SIGTERM or SIGINT during that wait ends the hub at once, and the log says
  which thread's queued writes were abandoned at the user's request; one that came before the wait began (while the
  hub ended its sessions or closed its connections) does not. Then the hub exits 0. The log is tracing JSON, one object per line, in `<state>/hub/log/hub-YYYY-MM-DD.jsonl` (UTC days, 0600,
  the newest 7 kept, written by tracing-appender's non-blocking worker). Warnings and errors also go to stderr, behind
  `<4>` / `<3>` when `JOURNAL_STREAM` is set (the journal under systemd). `DRGNX_RATATOSKR_LOG` takes a `Targets`
  string (`info`, the default, with Loro's crates `loro_internal` and `loro` at `warn`: loro-internal logs nine info
  lines for every block it encodes; `warn,holl::conn=debug`; a string given is taken as it is). The cap, keys and params are never logged. The
  stall watchdog (`stall.rs`) watches the runtime's two async workers: a task beats every 50 ms, and a plain thread
  warns `the runtime stalled` when a beat is later than the threshold or a named task's poll has run that long, with
  every poll in progress (thread, task name, how long) and, on Linux, each worker's kernel state, wait channel and
  syscall from `/proc`; a worker that waits for a lock (`saman::lock`) also shows the line that asked for it and how long
  it waits (`waits 397 ms for the lock asked for at FILE:LINE`). `DRGNX_RATATOSKR_STALL_MS` sets the threshold; without it the watchdog runs at 250 ms in a
  `test-hooks` build (conformance, the perf and UI runs) and is off in the installed hub, whose idle wakeups it would
  multiply; it is always off on the virtual clock. `DRGNX_RATATOSKR_STALL_FILE` also appends each report to that
  file. The watchdog stops as the server's run returns, before the runtime shuts down (whose end stops the heartbeat:
  it was reported as a stall that never ended). Each stall, its end and each told lateness of the machine also go to
  the hub's stall ring (`holl::stalls`, its last 64 rows): its one writer is the watchdog's thread, through the
  sink `eykt::stall::Sink`; `stalls/list` answers the rows, the newest first (owner: the task of the longest-held poll;
  state `going`, `ended`, `hub_stopped` or `told`), and each change names its rows on the bus store `stalls`. The ring
  is memory: a new hub starts it empty, and the hub's stop ends a stall still going. A file read or written on a task's path never runs on a worker, since a slow disk (or a stderr nobody reads)
  would hold it: a session's files are written in order by `disk::Ordered` on the blocking pool (a failed write is
  logged), a resume reads the session's meta, transcript, queue and wheel there, a folder an agent works in is looked
  at there, an MCP session's owner is looked up in `/proc` and its sockets and directory removed there, and stderr's warnings go through a queue of their own that drops lines when full and says how many. The
  tests make the file a FIFO nobody reads (`attach_tests.rs`, `log_tests.rs`). The
  cargo feature `test-hooks` (off in the binary `xtask/runner-bundle.sh --install` builds) holds the test-only surfaces: the `__test_flood`
  method, `__test_matrix_ask {action, who, session?, plan?, facts?}` (the matrix gate asked as the hub's own callers
  ask it, answered `{gate, card?, why?}`: the browser card rows raise their cards with it), `--embed-idle-ms N` (the entity embedder's quiet time before a round, 60 s otherwise: a
  scenario that waits for a round sets it short), `--test-clock`, `__test_advance`, `--test-sequencer` and
  `__test_barrier` ([Test hooks](#test-hooks)), `--test-hold-store` (at the hub's end runtime.db's thread is held by a
  job until the hub gets SIGUSR1, with one write queued behind it, so a test sees the end close its connections first
  and then write that queue, or a second SIGTERM abandon it; only SIGUSR1 releases the job, never the runtime's end),
  `--test-hold-stop` (the hub's end waits for SIGUSR2 before it marks its lock stopping, and logs `stopping: held before
  the mark` once it waits: a stop that does not end, by an event and never by a wall delay),
  and `--agent-socket SID[:JOB]`, which is refused without `--foreground`. `DRGNX_HUB_PARENT_PID` does what `--parent-pid` does when the flag is absent, so a hub a test starts through `ensure` ends with the test.
- **The gateway** (the crate `hlid`, forwarding by `bifrost`) runs inside the hub: never in the
  editor's process, so streaming cannot touch the keystroke budget. Besides the 127.0.0.1 port it listens on **per-session
  Unix sockets** (`gateway.sock` in the session's private directory beside `mcp.sock` and `hub.sock`, for agents in a
  sandbox without the host's loopback). Same path allowlist and token check as the port; the socket is mode 0600 and a
  stale file at its path is replaced. Closing a session's socket cuts the connections on it, with their upstream
  requests, and removes the file. Upstream requests are made by the hub's own HTTP client over rustls, so the provider's
  key and the request body are in no process's argv ([Forwarding](#forwarding)).

### Starting, stopping and restarting Ratatoskr

`drgnx ensure [--timeout SECS]` (default 5) pings; when nothing answers it starts a hub and waits for `ping`. For the
started hub the timeout is a bound on the hub's SILENCE, not on the total time: the hub logs `start: begin WHAT` and
`start: WHAT` for each start phase (`Phases` in `holl/src/server.rs`), and `kvedja::start_wait::await_progress`
fails only when the hub's start log shows no new line for the timeout (the error names the last line). It reads the
newest `<state>/hub/log/*.jsonl` (a day roll is followed) from the size the files had when the hub was spawned, so
lines of an older start never count. A write to the log wakes the wait (`OsWake::with_log`). There is no stall credit:
a phase that is silent for the whole bound fails the wait.

Every wait here (for an update, for a lock, for the last hub's unit, for the started hub, for a stopping hub) names what
it waits for (`kvedja::supervise::For`) and wakes on that thing's own event through `kvedja::supervise::Wake`:

| Waits for | Event |
|---|---|
| the end of a process (the hub that holds the lock, the child that was started) | its pidfd |
| the hub's files | a file made in the folder of the socket; a write into the lock's file (a new holder's pid, the `stopping` mark) or its close by the last program that holds it (Linux); a write to the hub's log |
| the end of the hub's systemd unit | the user manager's `UnitRemoved` signal (`kvedja::unit_end`), after which the name is free. It is asked for on the user's bus: `$XDG_RUNTIME_DIR/bus`, then `DBUS_SESSION_BUS_ADDRESS`, which can name another bus. The manager's own socket (`systemd/private`) is not used: systemd calls it internal, and zbus refuses its signals (their sender is not a unique name). A dead address or a bus with no user manager on it is passed over, and the first one has nearly all of the time (5 s at most), as a manager can be busy. Nothing stops or signals the unit: the name can already be another client's hub |

**The rule:** the event is heard before the look that the wait follows (`Wake::arm`) and for the whole wait, so what comes
between the look and the wait is kept; a watch that is set later makes the caller look again first. The end of a unit is
asked for only when `systemd-run` met the unit, and then `systemd-run` runs once more before the wait. A wait that no event
can end is an error at once, never a sleep to the deadline: a lock that cannot be read (`stop` then says that it does not
know whether the hub stopped, and exits 1).

One wait has no event of its own: a unit that exists where no bus of the user's answers. `systemd-run` can still work there
(it takes the manager's own socket), so the start is not refused: it says which buses failed and why, waits on the hub's
files until the deadline, runs `systemd-run` once more there, and names the failed buses in its error.

A lock whose pid names no process here is no proof that its hub ended: a hub that has just taken the lock has not written
its pid yet, and a hub in another container has a pid of its own. `ensure` waits for the hub's files then, and names the
pid when the time is up. `stop` calls a hub ended only when the lock's pid and start time named a running process before
the hub was asked, that process is gone, and no hub answers on the main or the control socket.

Two looks stay at a pace of 100 ms, because a lock (`flock`) that is let go
raises no event for another process: the update's lock and gate after the update's process has ended, and the update's own
wait for the hub's lock. A Mac's kqueue does not tell of a close, so there a hub's lock whose pid names no process has the
same pace.

On a machine where no hub has run yet, `ensure`
makes the socket's folder and the log's folder first (mode 0700, as the hub does): a folder that is not there has no
watch. The timeout is the one deadline (for the lock and update
waits the total time, for the started hub the silence): the command's own bound, which no event says, and its error names
what was waited for. Where the OS has neither pidfd nor inotify, the wait is a short bound.

Each wait says what it was for, how often it woke and how it ended, in one line (`ensure wait: +SECONDS s to +SECONDS s
…`); the newest lines are kept. When `ensure` succeeds the lines go to the
hub's log (`note` on [the control socket](#the-control-plane): the log has one writer), and `drgnx update` shows them when
the start of the new hub failed or took 5 s or more.

A hub that has stopped serving but still writes its store (its lock marked `stopping`, below) is waited for
first, within the same timeout: no second hub opens that store until the first has ended, and one that was killed
meanwhile released its lock with its death, so the start goes on at once. Ended means its process is gone, not only its
lock: a hub lets go of the lock before its process exits, and a start in between met its systemd unit still there. Only a
lock that nobody holds lets `ensure` start a hub: a hub that holds it and answers is the one it uses, and one that holds
it without an answer is waited out within the timeout and then named (exit 1), never a
reason for a second start. The lock itself is the guard: a hub that cannot take it exits 3. It prints the socket path and exits **0**;
**1** when it could not start one (the reason, from the hub's log when the wait timed out, and the log's directory; `a
hub is ending here (pid N)` when the stopping hub was still writing at the timeout). How the hub is started:

| Where | How | Restarted |
|---|---|---|
| Linux with a user systemd (the manager's `systemd` directory in `XDG_RUNTIME_DIR`) | `systemd-run --user --unit=ratatoskr-HASH --collect -p Restart=on-failure -p RestartForceExitStatus=75 -p "RestartPreventExitStatus=1 2 3" -p KillMode=mixed --setenv=NAME… drgnx serve`; "unit already exists" counts as success only when a hub answers a ping (two `ensure`s racing both then ping). Any other unit that exists is the last hub's, still ending, whatever its `ActiveState` says: `stop` answers when the old hub lets go of its lock, but its process and unit (and the `ssh` master of a runner link in it) end later, and the unit reads `active` until then. `ensure` waits for the end of the unit and runs `systemd-run` again, within its timeout. When the unit stays, the error names what `systemd-run` said and the unit's state | on a crash and on 75; never on 1, 2, 3 (`Restart=on-failure` alone restarts every non-zero exit until the start limit) |
| macOS with a `gui/UID` domain | `<state>/hub/launchd.plist` (0600; label `org.blackdragonfoundation.drgnx-hub-HASH`; `KeepAlive {SuccessfulExit: false}`, `ProcessType Background`; `serve --supervisor launchd`), then `launchctl bootstrap gui/UID <plist>`, or `kickstart` when `launchctl print gui/UID/LABEL` finds it loaded (a second `bootstrap` fails); a loaded label whose plist text changed (a new `SSH_AUTH_SOCK`) gets `bootout`, then `bootstrap`, since `kickstart` would keep the old arguments and environment until logout. No domain (an SSH session): the self-detach row, with a line on stderr saying why | on a crash and on 75; `serve --supervisor launchd` maps exits 1, 2 and 3 to 0 after logging the real code, because launchd restarts on every non-zero exit |
| none (`RATATOSKR_SUPERVISOR=none`, containers, no user manager) | the binary starts itself: `serve --supervisor self` in a session of its own (`setsid`), stdio on `/dev/null`; every descriptor from 3 up is close-on-exec in the child, whatever the caller left inheritable | no: a `restart` re-executes the binary instead |

A hub that re-executes itself for a restart sets `RATATOSKR_RESTARTED=1` for the new image, which then tries the lock
again for up to a second (20 × 50 ms) if it finds it held: the exec lets go of the predecessor's descriptor an instant
before the image takes it, and an `ensure` landing in that instant could take it first (the loser exits 3, one hub
serves). A start without it never waits.

Only variable *names* go to a supervisor (`--setenv=NAME`, the plist's environment from the same names), each only
when set: `DRGNX_DATA_DIR DRGNX_CONFIG_DIR XDG_RUNTIME_DIR XDG_STATE_HOME XDG_DATA_HOME XDG_CONFIG_HOME XDG_CACHE_HOME
HOME TMPDIR TMP TEMP DRGNX_DIR DRGNX_RATATOSKR_LOG` (`DRGNX_DIR`, the checkout, is a path the sandbox closes to agents)
and the names the hub's agents use (`SSH_AUTH_SOCK`, the proxy and CA variables, `CLAUDE_CONFIG_DIR`, `TERM COLORTERM
DISPLAY WAYLAND_DISPLAY`). Without `TMPDIR` and `HOME` a long
socket path would resolve differently under systemd or launchd than in the editor. No value, and no provider key, is ever
in a command line. `systemd-run` and `launchctl` are the root-owned programs at fixed paths, never found through
`PATH`.

### Stopping a hub

`drgnx stop [--timeout SECS]` (default 15) signals nothing unless the lock is
really held:

- **Ratatoskr's lock** (a file): `flock(LOCK_SH|LOCK_NB)` is tried first (shared: two looks at once are not taken for a holder). If it succeeds nobody holds the lock (a stale
  file naming a live, reused pid, say): it prints `not running` and exits 0 without a signal. If it fails the hub is
  asked to `shutdown` as a user client, and `stop` waits for the hub to have stopped and prints `stopped Ratatoskr (pid
  N)`. **Stopped** means the hub serves no more: its socket is removed, its connections are closed and its lock file
  says `PID START stopping` (`Lock::mark_stopping`). The lock itself stays held while the store's threads write what is
  queued to them (no queued write is dropped, however long that takes; a second SIGTERM abandons it), and the process
  ends when they are done, so `stop`'s timeout bounds what its caller sees, never the store's last writes. Each stage
  of the end is logged with the milliseconds since the stop began (`stopping: the sessions ended`, `… the debug
  sessions ended`, `… the networked jobs ended`, `… the connections closed`, `… the store's threads ended`). Only when it is not released does it signal, and then only **the process listening on the hub's socket**,
  never one a lock's text or a command line names (`peer.rs`, `lock::signal_target`): it connects to the socket
  through the checked directory and asks the system who accepted. On Linux that is a pidfd (`SO_PEERPIDFD`, else
  `pidfd_open` of the `SO_PEERCRED` pid), so the SIGTERM (`pidfd_send_signal`) reaches that process even if its pid is
  reused meanwhile; on macOS `LOCAL_PEERPID` and `kill`. The listener's uid must be the user's, its pid the one the lock
  names and its start time the recorded one; else `stop` prints "the hub did not stop and WHY; signal it yourself: pid
  N" and exits 1 having signalled nothing. Then it waits again and prints `stopped Ratatoskr (pid N, by SIGTERM)`. A
  process that forges its `argv[0]` (or a lock rewritten to name it) is never signalled. Nothing here reads
  `/proc/PID/exe` or `/proc/PID/cmdline`: the hub is not dumpable (below), so those are not readable without
  `CAP_SYS_PTRACE` anyway. Other systems (Android included, where no hub runs) refuse to signal.
- **Before any of it**, the socket's directory must pass the client check below (a real directory of the user's,
  not a link, no access for others), and the lock and the cap are read through that checked directory, without
  following a link, only when they are the user's. Else `stop`, `ensure` and `status` print the refusal (`… belongs to
  another user`, `… is open to other users (mode 755; it must be 700)`) and exit 1, having read and signalled
  nothing. A directory that is not there is no hub.

**The hub is not dumpable** (`server::harden`, before it binds or reads a key): `PR_SET_DUMPABLE 0` on Linux and
Android, `PT_DENY_ATTACH` on macOS. Keys live in its memory (next sections), and this keeps another process of the
user's (an agent outside a sandbox, a debugger it starts) from reading that memory with `ptrace` or
`/proc/PID/mem`, and keeps the hub from writing a core file. It does not stop root or a process with
`CAP_SYS_PTRACE`. Its children start dumpable again (an exec resets it); the hub's listening sockets are never passed
to one (close-on-exec, and `draugr::spawn` checks in debug builds that none of them is among a child's descriptors).
It fails closed (design §6.2): when hardening fails — on macOS a hub started under a debugger or tracer, whose
`PT_DENY_ATTACH` is refused; on another platform always — the hub still serves, but takes no key. `gateway/keys` and a
`gateway/register` that carries keys are `not-allowed` at `keys` ("this hub cannot protect keys: WHY") and nothing is
taken; `status`'s `gateway.keys_refused` says WHY, and so do `drgnx doctor --json` (`gateway.keys_refused`) and
the text of `drgnx status` and `drgnx doctor` (a line "keys: refused, this hub cannot protect keys: WHY"). The
editor keeps its keys for the next hand-over; start the hub outside the debugger (`drgnx hub restart`).

### Status, doctor and restart

`drgnx status [--json]` is `status` as a user client (with `"running": true` added with `--json`); with no hub it
prints `{"running": false}` and exits 1. `drgnx doctor --json` prints `{binary: {path, commit, test_hooks},
running: {commit, pid}?, gateway: {port, registrations, providers, keys_held, warnings, keys_refused?}?, socket_dir:
{path, mode, ok}, sqlite, job_agents, exe_mode, container_net, tei}` (`tei` is `{version, checked, source, verdicts: [{device, support, reason, command}]}`: whether TEI, an optional provider drgnx never installs, runs on each device,
`search/tei_support.rs`; the text's `TEI on …` lines) (`container_net`, the text's `networked container jobs:` line,
says whether container jobs can run here: refused first for a confined `user_u` login, `jord::linux::confined`,
then without podman, then by `podman info`'s checks; `gateway` is the running hub's: the providers named in `keys_held`, never a key;
`keys_refused` only from a hub that could not be hardened, above). `exe_mode` (the text's `files run after writing:` line) says how a file the hub writes or copies and then runs is kept from ETXTBSY: `private-table` (the writing on a thread with its own file table), `lock` (where `unshare` is refused, as Docker's default seccomp profile does: a process-wide lock held shared by each write and exclusively by each spawn through draugr; a raw spawn elsewhere is outside it) or `direct` (not Linux). `drgnx restart` calls `restart`. `status.degraded` (and `doctor --json`'s `degraded`) is `[{part, kind, why}]`: each part
that is down, or reduced and still answers, read from the part's own state when asked (`runners`: `down`, the job store did
not open or it ended while the hub ran, `disk`, the job store's writes wait for a saturated disk, and `settings`, the
last settings that came to the jobs service do not read, so it goes on with the ones before;
`runners/local`: `jobs-off`, the user's pause keeps every job off it, and `account-taken`, another runner has this account; `search/embed`: `cpu-fallback`); a part that works has no row. A `search/query` answer carries `notices:
[{kind, detail}]` (`no-model`, `embed-down`, `rerank`, `cpu-fallback`, `deny-list`); `jobs/list` and `jobs/status` are an error, not an empty list,
when the job store cannot be read or the runners are down. `status.deny_list` (and `doctor --json`'s `deny_list`, a line of its text) is
the state of the user's deny-list for the search, only while the file has a problem: `{state: "stopped"|"bypassed", problem, mark, holds}`.

**A recorded or replayed run.** `DRGNX_RECORD=DIR` or `DRGNX_REPLAY=DIR` in `serve`'s environment makes this run a
recording or a replay ([recordings.md](recordings.md)); both at once, or a replay of what is not a recording this hub
reads, exits 1 at start. `status` then has `recording: {mode: "record" | "replay", dir}`, and the log says it once.
Recording, the gateway's tap writes each attempt and every gateway token is scrubbed from what is written; replaying,
`ratatoskr-mock llm --replay DIR` is started beside the hub (`--parent` it) and every provider's base is `/p/ID` on it,
keyless.

**`restart`** (user class) answers `true`, then the hub stops as for `shutdown` and exits **75**. Under `--supervisor self`, where nothing would start it again, it releases
its socket and cap and executes the binary again with the same arguments instead (the pid stays; the lock descriptor is
close-on-exec, so the new image takes the lock at the exec).

**Restart-when-idle.** At start the hub resolves its executable's path once (Linux `readlink /proc/self/exe`, which
at start names the file on disk; macOS `_NSGetExecutablePath` and `realpath`) and records that path's device, inode
and mtime. Every 2 s it `stat`s **that path**, never `/proc/self/exe`: the link follows the running inode, which a
rename-replace (an update) leaves alone, so it would never change. A changed stamp runs `<path> version --json` with a
5 s deadline; only an answer with another `commit` or another `build_id` counts (`build_id` is the stamp's, written by
the install, else the unix second build.rs ran, which it does again whenever a source file of the crate changes, so a
rebuild that says the same commit — `unknown`, a binary nobody stamped — is another build; a file with
no `build_id` is from before it and counts as another build too), and a missing, half-written or failing file is logged
and looked at again at the next tick (the same commit and build id under a new stamp, a touch or a re-install of the same
build, becomes the baseline). Once another build is confirmed, the `notice` event
`{source: "hub", level: "warning", key: "restart-when-idle", life: "condition", text: "drgnx was updated; the hub
restarts when its N running turns finish", command: "hub-restart-now"}` is sent (again when N changes), and the hub
exits 75 the first time nothing is busy: **idle** is none of the hub's own sessions running a turn (an idle chat does
not count) and none with a closed step still to be written (`Session::steps_pending`: handed to the step writer, its
row not yet in the `step` table), so a busy hub is never restarted and a restart never loses a turn's last anchors. A
shutdown the user starts is unchanged: it does not wait.

### Supervised children (`saman::supervise`)

The processes the hub keeps run under one supervisor, with OTP's rules (the page `standards/concurrency.md`,
"Supervision"): a child has a policy, and 3 restarts inside 60 s is the most. The next crash puts it down until the hub
restarts, with one WARN in the log and one `notice` event
`{source: "hub", level: "warn", key: "child-down:NAME", life: "condition"}`.

| Child | Policy | Started | Ends on purpose |
|---|---|---|---|
| the local runner (`sleipnir serve`, beat `local-runner`), a child of the jobs service | permanent | at that service's start, again after each end (1 s, 2 s, 4 s) | never |
| the embedding engine (`llama-server`, beat `search-engine`) | transient | by the next request | the idle stop (`keep-warm = on-demand`), `close`, a failed self-check |
| the embed worker (beat `embed-worker`) | transient | by the next request | its idle exit, `close`, a change of its mode |
| a pack's parse worker (beat `hrafn-parse`) | transient | by the next file | `stop` |

- **The local runner is a process.** `runners::here` starts the installed `sleipnir serve` with the flags of
  `Config::to_args` (`--root`, `--prefix local`, `--hub-id`, `--name local`, `--light`) in a process group of its own, with an environment of the allow-list only. Its stdin and
  stdout are the control channel of the runner's session; the jobs service, whose child it is, holds no runner thread, no
  `serve-link`, `serve-telemetry` or `serve-history` thread, and no GPU-probe library. After an end the supervisor starts it on a new
  session of the runner `local` (`Queue::set_session`); attempts run on in their units and come back through its
  `hello-ok`. A `serve` that is refused since another runner has the account (exit status 3) is no crash: the run
  goes on without a process, `status` has `runners/local: account-taken`, and the next one starts at the service's next
  start or at `runner resume local` (`Queue::local_asked`). When the service ends, the child's stdin closes, and `serve` ends with the link. There is this one path:
  `Hooks.doubles.platform` and the
  thread of `serve` on a double of the OS (`runners::here::double`) exist in test builds only (`test`, the `test-support`
  feature).
- **The engine, the embed worker and the parse worker start on demand.** Their owners tell their `Supervised` with
  `started` and `ended(normal)`, and keep their own retry (a request sent again once, a refusal's wait): each restart
  counts once. A crash is a start that fails, a process that dies in a request or a worker that closes its pipe. An end
  on purpose counts nothing, so an engine that stops after its idle time any number of times is never down. A child that
  is down answers its requests with the supervisor's reason (it names the 60 s window), and starts nothing.
- **Nothing is persisted.** Every child is `Starting` at the hub's start; a hub restart gives each its restarts again.

### Services

A service is a part of the hub that runs as a process of its own: `drgnx service NAME DIR SOCKET STORES`, started by the
hub (`holl::services`). `STORES` is the folder number of each store, as the hub read it at its start
([One owner of the paths](standards/store.md#one-owner-of-the-paths)); without it the process does not start. There are two: the search (`index`, [The hub and its search](#the-hub-and-its-search)) and the jobs
(`runners`, [The hub and its jobs](#the-hub-and-its-jobs)). In a test build, `DRGNX_TEST_PROBE=NAME` runs a probe in the
place of that service, and `DRGNX_TEST_STORE_NUMBERS` gives the hub and the commands the numbers of the stores.

- **The link.** The hub and the service have the two ends of a socket pair; the service's end is its descriptor 3. It
  carries one JSON value per line (`runstav::service`), with the line limit of the wire and at most 256 calls in flight
  each way. No client sees these lines. The `Debug` text of a line shows its id and size, never its params or result,
  which can hold a key; a line that cannot be read is reported by its size and column only, and ends the link.
- **The order.** Requests and events reach the other side in one queue, in the order that they were sent, so a call
  sees what was sent before it when the handler applies an event in `Handler::event` itself. An answer does not go into
  that queue: it goes to its caller at once, and can overtake an event that was sent before it. An answer that depends on
  state carries the generation or version of that state, and its reader waits for it, with a bound. A side that owns the
  queue can instead take what is queued when the answer arrives, which holds all that was sent before it.
- **The start.** The service says `link/hello` with its build, its name and the bus stores that it follows. A service
  of another build is `down`. Then the hub sends the lines that come first, its feeds (the settings, then what else the
  service must hold at each change) before all others, and each of them must be answered before the service is
  `running`. No client call goes to a service before that. While it starts, `services/list` gives the step (`hello`,
  `first-lines`) and since when; a call is answered `unavailable` at once, and stop and restart work.
- **The process.** It gets `PATH`, the variables of the hub's folders, `LANG`, `LC_*`, `TMPDIR`, `DRGNX_PROFILE`,
  `DRGNX_CONFIG_DIR`, `DRGNX_DATA_DIR`, `DRGNX_RATATOSKR_LOG`, `DRGNX_RATATOSKR_STALL_MS` and
  `DRGNX_RATATOSKR_STALL_FILE`, and what the service declares (`holl::services::Needs`), a closed list in its code
  beside its registration. It gets no other variable of the hub. `DIR` holds its own daily log and its hang records. It has its own runtime, the hub's stall watchdog
  and a control socket beside `SOCKET` with the hub's forced end, so a service that stalls ends and is started again; it
  closes its link and ends on `SIGTERM` or `SIGINT`.
- **The settings.** A service has no settings files and no store of them. `link/settings` carries the data of a
  `hattr::View` with the settings that the service declares and no other; a read of another name is an error. The view
  gives the same reads as the hub's `Settings` (`effective`, `project_value`, and `providers` for a service that
  declares `ai.providers`) and has no writer. A settings file that the hub refused crosses as a fixed text, not as its
  parse error, which can quote a line with a secret; a read of a project whose refused file can say another value is an
  error. The hub sends each newer generation to a running service: when the change happens, and always before a call
  that is made after it.
- **Secrets.** A variable that can hold a secret (a proxy URL can hold a password) does not cross in the environment.
  A service names it in `Needs.secrets`, and the hub sends those that are set as `link/secrets`, one of the feeds. The
  service gets them as `hulda::Secret` values (`Handler::secrets`); the text of a line of the link shows no value.
  Each service makes its process not dumpable, as the hub does (`server::harden`), before it says hello, and the hub
  sends no secret before the hello. So no other process of the user reads the memory or the environment of a service.
  A service whose process cannot be hardened does not start, and says why on its error output.
- **Its children.** The service names the process groups of its own children to the hub (`link/groups`), at each
  change and before it answers the call that started one. The answer can reach its caller before the hub has taken the
  names from its queue. The hub's one writer of the process rows records them
  under `service:NAME`, and the supervisor ends them when the service's run ends, before it launches the next one. A
  group that cannot be ended puts the service `down`. A job's process is never named: it outlives its service. A child
  that was started just before the service was killed can be unrecorded, as a child of a killed hub can.
- **Memory.** The service raises its `oom_score_adj` to 500 (it never lowers it), so the kernel ends it before the hub;
  each child that it starts gets the hub's value back (`draugr::oom`). Linux only.
- **The stop.** Before the hub ends the link on its own stop or on a restart, it sends no more calls, asks the service
  `link/prepare-stop` (`Handler::prepare_stop`) and waits for the answer for at most 5 s. Then it takes each event that
  is queued at that moment, so what the service said before its answer (its groups too) is not lost. It takes nothing
  that comes later: a service that sends without a pause cannot hold the hub's stop.
- **A call.** A row of the registry that a service serves is not decoded by the hub: after the checks of class and
  protocol, the client's params cross as they came (`dispatch`, step 3). No code of the hub may read the params of such a
  row; a test holds this. The connection does not wait for the answer.
  The answer says which params the service did not take (`ignored`). When the client goes, the hub waits no longer
  for its calls: a call that only reads ends in the service too (`link/gone` names it) and gives its place in the 256
  back. One that may write runs to its end and keeps its place until the service answers it. A line over the limit of
  the wire is not sent: the call answers `too-large`.
  A forwarded call names no project: the service reads `project` from the params itself, so each row of a service that
  works for one project has that param.
- **Calls into the hub.** A call of the service (other than `link/register`) goes to the handler that the service's
  `Spec` names, in the order of the lines. The hub tells that handler when the service is `running` (`linked`), and once
  for each run with a link when that link has ended, before the next process starts (`ended`). The service's own
  handler is told the same (`Handler::ended`) before its calls in flight are dropped.
- **`unavailable`.** A service that is not `running` answers `unavailable` with `data.sent: false`. A link that ends with
  a call in flight gives `data.sent: true`: the call may have run. A link that has ended gives no more answers. The CLI's
  client keeps it as an `unavailable` error, not a wrong command, and the editor's client keeps `data` (`erindi::sent`).
- **The bus.** A service registers each store that it owns (`link/register`) and sends its changes as `bus/change`
  events; the hub publishes only the changes of registered stores. A service that starts again registers a new instance,
  so each subscriber gets a `bus/resync`.
- **State.** Each service is `starting`, `running`, `backoff` or `down` under `saman::supervise` (permanent; 30 s for the
  hello, and only for it: a service opens its stores while the first lines wait, with no time limit). `services/list`
  gives the states, and the bus store `services` announces each change.
- **A handled end.** The hub's side of a service can remove the cause of an end, for example a project that ends the
  process each time it opens. Its `Handler::ended` then answers true, and that end is no crash for the supervisor: only
  the third handled end in a row puts the service `down`. `Services::progress` says that the process did useful work,
  and starts that count again.
- **Restart.** `drgnx services restart NAME` (`services/restart`, the user's only) ends the process and starts
  another, from any state. It is the way out of `down`: the count of ends starts again. The notice of a service that is
  down names this command.
- **The end.** The hub closes the link, gives the process 1 s, then kills its process group.

### Debug: the hub's memory (`drgnx debug memory`)

The control socket's method `memory` (`vaka::control`) answers what the process that is asked holds: `pid`,
`private` (its anonymous memory in RAM and in swap), `swap`, `peak` (the most that was resident), `in_use` (what
glibc's allocator has given out; null with another allocator), `free` (what it holds free in its arenas), `owners`
(the large owners by name, each with its bytes; null when the owner's lock was busy), `not_named` (`in_use` less the
owners) and `outside` (`private` less `in_use`: what the allocator keeps free, the threads' stacks and the maps made
without it). `free` is an upper bound of what could go back: a trim does not lower it. The allocator cannot say who
asked for a byte, so what no owner names stays visible as `not_named`. The report holds names and sizes only, and it
stays on the machine.

Each process has one list of owners (`draugr::heap::Owners`, in the control plane's `Published`). An owner joins it
with `owner(name, count)` and leaves it when the value drops. `count` runs only
when somebody asks: nothing counts on a timer. It adds up lengths, or reads a count that the holders of the bytes
keep (`draugr::heap::Tally`). The names:

| Process | Owner | What it holds |
|---|---|---|
| all | `sqlite` | SQLite's own number for all the connections of the process |
| hub | `bus` | the changes that the bus keeps for late readers |
| hub | `edit streams` | the events and engines of the streams in memory |
| index | `search graph` | the cached graphs |
| index | `search overlays` | unsaved texts and their vectors |
| index | `search signs` | the sign bits of the vectors |
| index | `search snapshots` | the file lists of the open projects and their worktrees |
| runners | `artifact lists` | the packed artifact lists of ended jobs |
| runners | `artifact rows` | the artifact table that the service holds in memory |
| runners | `job queue` | the file listings of the unit jobs that have not ended |
| runners | `job records` | what stays of ended jobs: their packed records and their facts |

Each service and the hub itself trim their allocator at the end of a call when their private memory grew by 64 MiB
since the last trim (`draugr::heap::trim_if_grown`): a large work gives its pages back at its own end, and a small
call reads one status file. In the hub a call is a request of a connection, after its answer is queued, or a call of
one of its tools (MCP). There is no timer: an idle hub does nothing.

The grammars have no owner: a grammar is a library that the system maps from its file, so it is not in `in_use`.

The method is counted on a thread of its own (`hub-memory`), one report at a time (a second one is refused as `busy`):
it takes the lock of each arena, and an owner may wait for its own lock, so it must never hold the control thread.
That lock holds every thread that needs memory while the allocator reads its free blocks, and with a heap in swap that
can take a quarter of a second. So `memory-own` answers `pid`, `private`, `swap`, `peak` and `owners` without a
question to the allocator; `drgnx doctor` asks it, and shows for each process its own memory, the part in swap and
the three largest owners.

`drgnx debug memory [--json]` asks the hub, the search process (`hub-HASH.index.ctl.sock`) and the jobs service
(`hub-HASH.runners.ctl.sock`). A process that does not answer has its reason in its place, and the command exits with 1
when the hub did not answer. It works on an installed build, with no restart.

### Debug: the hub's own state (`drgnx debug stacks`)

A hub that has stopped answering cannot say why through its socket, so it can write its state on request.
`drgnx debug stacks` finds the hub's pid (the lock holder), checks its start time, and sends it `SIGUSR2` (a pidfd
on Linux, so the pid cannot be another process by then). The hub handles the signal on a thread of its own (`hub-stacks`,
`vaka::stacks`) that reads a self-pipe, so the dump never waits for the socket, the accept loop or the runtime. The
dump is one text file, `stacks-<time>.txt` in the hub's log folder, written atomically through `eitri`; the command
waits 15 s for a new file and prints its path. Each part runs on a thread of its own with a shared 2 s limit: a part
that does not answer is named ("no answer within N ms"), and the other parts are written. A part has one thread at most:
when its thread from an earlier dump is still at work (a stall's dump, a moment before the user's), the dump asks the
other parts first and then waits for that thread to end, inside the same 2 s. One that does not end is named ("its thread
from an earlier dump has not ended"). Parts:
- every thread of the process (`/proc/self/task`: name, state, kernel wait channel, and the system call it is in: its
  number and, for a file call, its name, never its arguments or an address);
- the accept loops: the time of the last accept and the connections being served (both the main socket's loop and the
  agent sockets' loops count each connection through `stacks::counted`, from its accept until its serving ends);
- the queue's owner thread (`Queue::owner_report`, atomics, so it answers while the thread works): its phase (idle,
  handling a batch's messages, running a tick) and its age, the mailbox's depth, how long the first message of the last
  batch waited, how long that batch took, and the batches taken. The times are on the hub's clock (`stund`'s, which a
  test's virtual clock replaces): the thread reads the clock its maker read, so a test moves them by advancing it;
- the last 64 frames the queue handled (the runner and the frame; a key's value is never in the ring);
- the runtime workers: each thread that is inside a task's poll now, with the task's name and the time in that poll
  (`saman::stall::holders`), the longest first. A worker stuck in a poll shows here;
- the runtime's tasks: each named task and where it waits (`saman::Handle::task_dump`, see below).

**The jobs service in the dump.** The runners queue is in the jobs service's process, so the hub's dump has a part for it
(`crates/hub/holl/src/runners_port/stacks.rs`). The part asks the service's control socket, `hub-HASH.runners.ctl.sock`,
for its `status`: the pid, the messages that wait for the queue's owner, the writer of `jobs.db`, and the parts that stand
still. A thread with no runtime answers it, so the answer comes while the service's runtime is stuck, and it needs no
link. When the user asked for the dump, the service makes one of itself too, and the part names its file; a stall of the
hub asks for none. Each of the two questions has a bound of 800 ms, which is inside the 2 s of a part. A service that is
down or hangs is one line, and the other parts are written.

**Each task says itself where it waits, so the dump makes no stall.** tokio's own dump (`Handle::dump`) stops all the
workers at a barrier and walks the frames under the one lock of the `backtrace` crate. A reader of frame names holds the
same lock for seconds, so the diagnosis of a stall was a stall. `saman::stall::dump` stops no worker:
- Each named task (`saman::stall::Named`: the clock's spawns and `eykt::stall::spawn`) is in a list with its waker. The
  dump leaves a question for each and wakes it once. At that poll the task runs its future under tokio's `trace_with`,
  which gives raw return addresses at each of tokio's waits, and then runs it again for real. So a dump costs each task
  one poll. (A task whose future gives its parts wakers of their own, such as a `FuturesUnordered`, can get one more.) An
  idle hub does nothing for the dump: no timer, no wake.
- The worker takes no lock that another thread holds for long: the walk is `backtrace::trace_unsynchronized`, which takes
  none on glibc 2.35 and later (`dump::walks_without_a_lock`; on an older one the dump is not made and says so). The
  names are read on the dump's own threads, for at most 500 ms. A frame with no name by then, or in a build with no
  symbols (the installed one is stripped), is written as `FILE+0xOFFSET`: the same build with its symbols names it.
- The worker does not wait for the disk to walk. A walk looks each frame up in the program's unwind tables
  (`.eh_frame_hdr` and `.eh_frame`), which are pages of its file: when they were not in memory, each worker stood still
  while the kernel read them. So each dump first has them read by a thread of its own (`hub-stacks-tables`), and asks the
  tasks for a walk only when that ended within 500 ms. If not, a task is polled once with no walk and is listed as
  `polled; where it waits is not known (…)`; the reader goes on, and the next dump finds the pages in memory. Nothing is
  read while nobody asks for a dump (the user, or the stall check).
- What the tables cost: about 25 MB in the installed build. They are clean pages of the program's file, so the hub, the
  search and the runners' service share one copy, the kernel can drop it at any time, and no process's own memory (`debug
  memory`) grows. Only the resident size of the process that made a dump shows them.
- A task that is not polled within 500 ms is listed as `gave no answer`, with its name: its worker is held, or every worker
  is. So the dump is made during a stall too, and it names the tasks that hold the workers.
- A task with no name is not in the list. The first line counts them (`tasks without a name: N`).
- tokio gives a frame only where a poll reaches one of its own waits (its timers, sockets, channels and locks). A task that
  waits on any other future says `no frames (…)`.

The dump needs no excuse in the stall check, and there is none: a canary that is late during a dump is judged like any
other.

**A late runtime is judged from evidence, and it is never silent.** On a loaded machine or disk the hub's threads can
wait for a few hundred ms (or, in a stalled host, 30 s) with nothing wrong in the hub's code. `saman::stall::judge` reads
the polls held past the threshold and the evidence of the late time, and says one of four things:
- `Held`: the hub's code held a worker (a named poll past the threshold, a blocking job that holds the pool, or a worker
  that ran on the CPU for half the lateness with no load on the machine). A lock wait whose owner is not known is a hold
  too. A test fails on it.
- `Late`: the machine's. A worker waited on a run queue for half the lateness (`schedstat`), or the container was
  throttled (`cpu.stat`), or the CPU pressure is 20 or more or the disk pressure 10 or more (`some avg10`, from the hub's
  own cgroup first and `/proc/pressure` only when its file is missing: in a container the host's file is the host's), or
  every held worker sleeps in the kernel (`D`) while the disk pressure is over its bound. A held worker in a futex
  wait counts as one of them when another held worker sleeps in the disk's wait: it waits for a lock whose holder waits
  for the disk. Two futex waits, or a futex wait beside a worker that runs, or a quiet disk, stay `Held`. The evidence
  is on the stall line; there is no `stalled:` line.
- `Unexplained`: late with no held poll, no machine cause and no worker on the CPU. A test fails on it; the hub warns and
  logs the evidence.
- `Quiet`.
Evidence that cannot be read (an OS with no source) reads `Late` as not proven: a warning, never a fail. Linux reads the
kernel's files. Two of them (a thread's `syscall` and the process's `pagemap`) cannot be opened by a process that is not
dumpable, so `server::harden` opens them just before it makes the hub or a service so (`saman::stall::keep_kernel_files`:
read only, close-on-exec). A thread that starts later has none, and its call reads `not known`. macOS reads `getrusage` and `host_statistics` through `eykt::stall::macos` (no wait to run, no throttle,
no disk pressure there). `saman::stall::judge::Episode` counts the looks: a stall is two failing looks in a row. The
canaries' beats read `slow` for what is not `Held` (`judge::reads_slow`) until the lateness has lasted the unit's
`WatchdogSec` (60 s): then the beat reads as it stands, and the ping stops. So a load of the machine holds no ping, and a
runtime dead for a minute for no reason the evidence shows is restarted. The sync call that waits is still a defect of its
owner: the line names the task. A worker in a lock's `futex` wait is a stall too, also when the lock's holder waits on the
disk: the rule reads the held worker, never the holder. So a lock that workers read is never held across a file
operation, on any thread (the session table: `Sessions::unbind_all`, run by the stop on the main thread, which the
watchdog does not see, removes its sockets after the table's look).

No secret is in the dump: frames are named by their `loggable` form, `Key` frames are "key (not shown)" and the hub's
keys never reach a part (tested: `vaka::stacks::tests::the_dump_is_one_file_with_every_part_and_no_secret`).

**The task list needs an unstable cfg.** tokio's `runtime::dump::trace_with` is behind `--cfg tokio_unstable` (and its
`taskdump` feature, which `saman` turns on for Linux). `.cargo/config.toml` sets `--cfg tokio_unstable` for every Linux
target, so each Linux build carries it; macOS builds are unchanged and the dump says `task dump: not built in`. `saman`
is the only crate that calls it (`saman::stall::dump`); no other unstable tokio API is used, and none may be added
without a note here. A `RUSTFLAGS` in the environment replaces the config's flags, and the build then has no task list
(the other parts still work).

### Ratatoskr's children (`draugr`)

`crates/hub/draugr` is how the Rust runtime starts and ends processes.

- **Environment:** `env::build(allow, allow_prefixes, set)` copies only the allowed names (and names starting with
  an allowed prefix) from the runtime's environment, then applies `set`. The child starts from an empty environment
  plus that list, so a provider key the runtime holds never reaches it unless a caller names it.
- **Spawning:** every child leads its own process group, gets SIGPIPE, SIGINT and SIGQUIT at their defaults before `exec` (as std does; a
  user's `yes | head` must end by the signal, not print "Broken pipe"), has stdin
  `/dev/null` unless the caller wants a pipe, and stdout and stderr piped. The last 8000 characters of stderr are
  kept (`Child::stderr_tail`; `Child::stderr` is a `StderrTail` handle to the same text that outlives a move of the
  child, so a caller can read it from another thread while a task waits for the exit). `Child::wait` reports the exit
  status once; later calls return nothing. A start never forks the hub: on Linux draugr calls `posix_spawn` itself and
  awaits the exit on a pidfd (the only starts that fork are `deny_syscall`, systems other than Linux and Linux on musl; see
  "Processes" in the standards), and every wait of a start has a deadline (`START_DEADLINE`). There is no `PR_SET_PDEATHSIG`: it fires when the forking *thread* exits,
  and tokio's threads come and go. Every child starts from one long-lived thread instead (`draugr-spawner`):
  bwrap's `--die-with-parent` and the inner helper's parent-death signal would otherwise fire when a pool thread
  retires. hermod's `Conn::spawn` (every agent session and `agents/probe`) always uses it, and `Conn::stderr` gives the
  hub the agent's stderr before the agent speaks, for `gleipnir::read_status`.
- **Start times:** `start_time(pid)` is field 22 of `/proc/PID/stat` on Linux (clock ticks since boot, read after
  the last `)` of the command name) and `proc_pidinfo`'s start in microseconds on macOS (asked with arg 1, so a zombie
  is found and reads as one, as `/proc` shows it on Linux; with 0 it is ESRCH). `boot_id()` is Linux's
  `/proc/sys/kernel/random/boot_id` and macOS's `kern.bootsessionuuid` (the pid of a job is checked against the boot it started in).
  Whether a recorded process still runs is `running_start_time(pid) == Some(its start time)`: a reused pid does not, and
  neither does a zombie, whose `start_time` still reads the same.
- **The process rows:** `runtime.db`'s `proc` table is the record of the process groups of the hub's children, kept by one
  writer (`holl::proc_record`). `draugr::groups` is the one place that knows the live groups (`register` at a
  spawn, `forget` when `Child::wait` saw the end) and raises a change count on each move. The writer task takes the count
  at start (after the reap below, before the hub spawns a child of its own), reads `groups::live()` once, and from then
  on writes the difference in one transaction per change: `insert` for a group with no row, `delete` for a row whose
  group is gone (the key is the pair pid and start time, never the pid alone). The count is a counter, not a queue: a
  spawn never waits for the writer and no change is lost, and a held write shows as the writer's beat (`proc-record`,
  `Busy`, label `write`) for the control thread. A failed write is logged and tried again at the next change. The
  writer is owned by the hub's `run` (`Recorder`): the stop path ends it (one last diff, awaited) just before
  `runtime.db`'s thread stops, after every child of the hub has ended, so a clean stop leaves no row of an ended child;
  a start that ends early drops it, which ends it too. At a forced end the rows stay, and the next start reaps them.
  **One owner per process** (`draugr::groups::Owner`, set through `Opts::owner` at the spawn and kept in the row's
  `purpose`): a `child` row (`Owner::Hub`) is a process of the hub's own work; it must not outlive the hub, so the stop
  waits for it, the forced end ends it, and the next start reaps it. A job's process (`Owner::JobStore`, `leidangr`
  spawns it so) has no row: it outlives the hub on purpose, and `jobs.db` is its one store (`Job.proc`: pid, start time,
  pgid, boot id; store batch 6d). The stop does not wait for it and the forced end leaves it. At the next start the job
  store's restart asks the kernel about each job's process (`job::adopt`: its pid with its start time, in this boot):
  one that lives is adopted (`exec` `reattach` watches it again), one that does not ends with its typed reason
  (`How::ProcessLost(ProcessGone | Rebooted)`), and a pid that is another process's now is never signalled. runtime.db's
  schema step 15 deleted the `job` rows an older hub wrote. The terminal worker (`spawn_direct`) is not recorded: it outlives the hub by design. **The window left open:** a hub killed
  between a child's spawn and its row's commit leaves that one child unrecorded.
- **The orphan reaper:** at start Ratatoskr reaps the process rows (pid, start time, pgid, boot id) a crashed run
  left in `runtime.db` (written as above, or by an older hub's backend). For each row, in this order:
  1. any of the four is NULL → skipped, nothing signalled (a crash between a row's insert and its update leaves
     one, and `kill(-0)` would be our own group);
  2. pgid ≤ 1, our own group, our session leader's group, or our own pid → refused;
  3. another boot → skipped;
  4. the leader is alive, not a zombie, and has the recorded start time → the group is killed;
  5. the leader is alive with another start time → left alone (the pid was reused, and so may the group id be);
  6. the leader is gone but `kill(-pgid, 0)` still finds the group → the group is killed: POSIX does not reuse a
     process-group id while the group exists, so it is still the one recorded (the orphan case the reaper is for);
  7. otherwise gone.

  Killing a group is SIGTERM, SIGKILL after 2 s, then a wait for `kill(-pgid, 0)` to fail with ESRCH (at most 5 s
  more; a group that outlives that is reported as failed). `kill_group` stops one group the same way, with rule 2's
  refusals. Every signal, the `0` probes included, goes through a `Signaller`; the tests of the guards use a spy
  that sends nothing, so a broken guard turns a test red instead of signalling `-1`.

  **At the hub's stop** the rows' writer follows the hub's own children (not a job's process) for 1 s. A child still
  live after that gets `kill_group` (SIGTERM, SIGKILL after 1 s) for all such children at once, so the drain is 2 s at
  most, whatever a child does with SIGTERM, and well inside a 5 s bound on the whole stop. The log names each such child
  (pid and command line).

  **The window left open:** the recorded group died, the leader's pid was then reused by a process that made its
  own group (pgid = that pid) and exited while members of its group lived on, all between the crash and the next
  start. Rule 6 would then kill that unrelated group. It needs a pid reuse plus a leader that exits before its
  children within that interval; a start-time check cannot catch it, because the group's leader is gone.

## Installing and updating

User page: `docs/guide/update.md`. Code: `crates/hub/holl/src/update/`.

- **Layout** (`update::swap::Layout`, under the data folder): `versions/<commit>-<build_id>/{bin/, bundle/<arch>/,
  manifest.json}`, the links `current` and `previous`, `bin/drgnx -> ../current/bin/drgnx`, `backup/pre-<commit>/`
  `update.lock`, and `update.gate` (`update::gate`: the update holds it exclusive for its run, and a client's `ensure`
  holds it shared from its first look until it returns, so no hub start falls in an update's window). A lock is believed only in a private folder
  (`paths::trusted_dir`), so the update and `ensure` make the data folder 0700 first (`Layout::make_private`, by
  `paths::private_dir`). An unreadable lock is `Updating::Unread`, never "no update", and `supervise::pass_update` has
  a wait between any two of its looks. A backup set belongs to one update (`update::sets`): the set of an earlier
  update to the same commit moves to `backup/pre-<commit>.<n>/` first, and the file `from` in a set names the version that
  was current. A swap renames a new link over `current` (and the old target over `previous`); nothing else changes
  an install.
- **Manifest** (`update::manifest::Manifest`): the commit, build id, hub and runner protocol, record count, each store's
  schema number, and a sha256 per file. `drgnx version --manifest DIR` writes it; `xtask/runner-bundle.sh --install`
  builds a whole install folder (the hub, the editor with its icons, the runner bundles) and calls it.
  `Manifest::verify` fails on one changed byte.
- **The bundle is the hub's own.** `runners::methods::bundles()` follows the `current` link to the version's `bundle/`.
  When that manifest names another commit or runner protocol than the running hub (`own_bundle_reason`),
  `Cfg.bundle_foreign` is set: the registry logs an error once, copies nothing, and the stale row says to run
  `drgnx update`. A runner whose `hello-ok` names another runner protocol is `RunnerState::OldProtocol`
  (`WaitReason::OldProtocol`): it stays linked, gets no job and no health check.
- **The engine** (`update::run`) takes a `Host` (every effect: the green record, the build, the new binary's `store plan`
  and `store apply`, the hub's status and lock, stop and start, the check, the runners, the terminal, time). The real one
  is `update::host::RealHost`; the tests play it with real temp files. Steps: Lock, Choose, Build, Stage, Plan, Warn,
  WaitIdle, Stop, Backup, Swap, Start, Check, (RollBack), Runners, Clean, Report. Every step before Stop leaves the
  install unchanged. Exit codes: 2 refused, 3 another update runs, 4 not idle in time, 5 space or backup problem, 6
  rolled back.
- **`store apply`** is run by the new binary after the backup and before the swap, so the migration is the new build's
  own code. `HubStatus.busy` lists the sessions in a turn, for the idle wait.
- **The hub's lock** is held by the update itself from the moment the stopped hub lets it go (`Host::hold_lock`) to
  the next `start`: across the backup, the apply, the swap and a restore, so no `ensure` starts a hub meanwhile.
  `lock::hold` takes it, for the update and for the `store` commands: it makes the lock's folder first (a new machine, or
  one that started again, has none), and its error says which of three things is wrong: a hub holds the lock (the update
  waits up to 60 s for that one only), the folder cannot be made, or the lock file cannot be opened. The
  update gives the held lock to `store apply` as an inherited descriptor (`--held-lock-fd N`, hidden; the number is
  3). The child takes no lock and lets none go; it refuses when that descriptor is not the open hub lock file
  (same device and inode as the lock path), when nothing holds the lock, or when the descriptor's open file is not the
  one that holds it (`lock::inherited`). A user's own `store apply` takes the lock itself.
- **A store that is in use** (`update::guard::in_use`) stops an update, `--back` and a roll back. The lock depends on the
  shell's runtime folder, a store's lease (`FILE.writer`, `urdr::lease_holder`) does not. The leases are asked, not held:
  a program that opens a store after the question is not seen.
- **The idle watch** (`idle::watch_path`) watches the stable path when it resolves to the running executable, so a swap
  of `current` is seen as a change of the binary.
- **Clean** (`update::clean`): keeps `current`, `previous` and 3 more versions, 3 backup sets, and drops the oldest set
  while the sets use more than 5 GiB; a one-time debris sweep is marked by `.debris-cleaned`.

## Test hooks

Built only with the `test-hooks` feature; a release build has none of them.

`__test_origin {"origin": "editor" | "other" | "program"}` says where the connection that sends it comes from
([The origin of a connection](#the-origin-of-a-connection)); with no word the system says it again, and the answer is
the words for it. A test answers
cards from a test program, below the agents that it attaches.

### The hub clock

Every timer of the hub and every reading of its time go through `holl/src/clock.rs`: `clock::now()` (a
`tokio::time::Instant`), `wall()` and `wall_secs()` (the time of day), `sleep`, `timeout`, `interval` (a late tick
moves the next ones), and `spawn(origin, future)`, which names a task (`"module:what"`). In a release build each is
tokio's or std's, inlined. `real_now()` is real time on every clock, for a blocking thread's limit on something outside
the hub (a podman pull); `real_interval(period)` ticks on real time on every clock, for watching something outside
the hub (the `--parent-pid` process). The session's update throttle (`EMIT_EVERY`, 50 ms), its Stop timers (`STOP_ANSWER`, the
close when idle), a move's wait, a connection's `STUCK_AFTER` and flush, and a job's time box and stop all read it,
and so does every other timer: the hub's tick loops (sessions, delivery, schema, runner, supervisor, manager, idle),
the debounces, the paced reads, the accept back-off, the sandbox probe's limits and the stored timestamps. A `Delay`
interval is the only kind (a late tick moves the next ones). A wait for something another of the hub's tasks reports
waits for that report, never polls the clock: `exec/stop` waits for the job's end event (at most 5 s on the clock), so
on the test clock it answers once the end is recorded, with no advance. A task that sleeps on the clock, or writes to a client
(the gateway's events, `request` and `gateway/need-keys`, for one), is started with `clock::spawn`, so its origin is
named.

The test `tests/hub_reads_its_clock.rs` (`no_raw_time_outside_the_clock`) keeps it so: it scans `src/` for a raw
`Instant::now`, `SystemTime::now`, `tokio::time::{sleep,timeout,interval}`, `MissedTickBehavior` or
`set_missed_tick_behavior` outside `clock.rs` (inline `#[cfg(test)]` code and `tests.rs` files excluded) and names each
file:line. Its `no_raw_spawn_outside_the_clock` counts each file's raw `tokio::spawn` against a list, `RAW_SPAWNS`,
with a reason per entry: the tasks that never write to a client (the gateway's listeners, the accept loops and the
connections, whose writes are serving steps), and those that do and are not on the clock yet (a session's run and
turns, a job's start and wake, a plan task's start). A new raw spawn, or one that goes, changes the count and fails
it. Its `no_raw_blocking_outside_the_clock` does the same for `spawn_blocking` against `RAW_BLOCKINGS`: a hub task's
blocking call is `clock::blocking`, a real wait a test's barrier sees. The blocking command-line code (`client`, `supervise`, `doctor`) has no virtual clock; its deadlines read
`clock::real_now()`.

**`serve --test-clock`** installs a virtual clock before any task starts. It stands still, whatever real time passes,
until a client sends **`__test_advance {"ms": N}`**, answered with `{"now_ms", "woken", "origins", "busy", "unnamed"}`; a hub on
the real clock refuses it (`not-allowed`, "the hub runs on the real clock"). tokio's own clock is never paused: the
runtime stays multi-thread, and a paused tokio clock jumps ahead whenever the runtime is idle.

A service has its own process, so it has its own clock: the real one, unless **`DRGNX_TEST_SERVICE_CLOCK=NAME`** in the
hub's environment names it. Then **`__test_advance {"service": NAME, "ms": N}`** moves the clock of that process and not
the hub's, and has the same answer. The service first ends what it does, because it has no barrier of its own. Only a
service that declares the variable gets it (`runners` does).

An advance moves the clock to each due deadline in order. Sleepers due at one instant wake in the order they began to
wait, one at a time. When none is left due, the clock moves to the target in the same hold of its lock as that look, so a
wait that a task outside the advance makes at that time is never lost: it either was in the queue and fired, or it sees
its deadline passed. After each wake it waits until the woken task, and every task that one spawned, is parked or has
ended. A task is parked between polls with no wake pending: every wake it was given, by the clock or by anything else
(a channel, a socket), seen by a poll that began after it. What it then waits on does not matter, so a loop that sleeps
and then waits for its next signal on a channel is parked once its poll ends. A wake tokio holds back (a `yield_now`'s,
a spent budget's: deferred until the worker runs out of work) is not seen on the task, so the advance also waits until
no clock task runs and no runtime worker has polled a clock task since it last parked (the runtime's park hook): a
worker parks only once it holds no deferred wake, and only the worker that polled a task can hold that task's deferred
wake. A worker that runs or blocks in a task outside the clock holds none and does not hold an advance. Parks and unparks
themselves do not count: the worker that runs a settle parks between its looks, and its wakes unpark the others (that
held a barrier for 12 s in a full run). A thread that blocks in place (`saman::block_in_place`) may give its core to a
new thread and never be a worker again, so it leaves the count first (`saman::wait::set_leave`). Before moving the clock it waits until
every task spawned since has run once, so a timer it started is in the queue. It then answers:

- `woken`: the sleepers it woke.
- `origins`: the origin of each task it woke, once each, sorted. The idle-minute test (`tests/idle_minute.rs`) reads it:
  a hub with no client work lives one virtual minute, and every origin that wakes is in one of two tables there. `ALLOWED`
  holds a timer that no event can replace, with its class (`deadline`, `user-schedule`, `peer-may-vanish`) and why. `DEBT`
  holds a tick that an event can replace and that a plan still owns; an entry that no longer wakes fails the test, so the
  list only shrinks. The minute starts after the start's tail: the test advances second by second from the first
  `__test_barrier` until a second wakes only what the tables name (the start's one-shots, a quiet period after its own
  writes, are over; a tail longer than 10 s fails), then waits until the local runner's loop rests (`__test_runner_rest`:
  its threads are not on the test clock; `sleipnir.md`, "Rest"), then takes the barrier again. From there every wake counts, the first
  second's too. The jobs service lives the same minute on its own clock, second by second beside the hub, and has its own
  two tables (`SERVICE_ALLOWED`, `SERVICE_DEBT`). The minute also sends no frame and writes no file (the logs excepted).
  A process the hub spawns in that minute is not seen by the test: the scanner's `no-poll` and
  `blocking-without-token` rules cover that side.
- `busy`: the origins of tasks still running after 5 s of real time: still polled, or woken again and again. The
  advance names them and goes on, never hangs. The 5 s are the hub's own time: the lateness that the stall watchdog
  judged to be the machine's (`late, held by the machine`: a disk that reads a page of the hub's code for seconds,
  `eykt::stall::machine_held`) is added to the limit. A task that runs 5 s with no such hold is named as before.
- `unnamed`: woken sleepers in a task not started by `clock::spawn`. The advance cannot wait for those, so a test
  that sees `unnamed > 0` is not deterministic there.

**Its limit:** the clock covers this crate only. The timers inside `draugr` (a kill's grace, `STOP_GRACE`), `hermod`
(the ACP timeouts), `bifrost` and `urdr` run on real time. A path through one of them (a Stop that ends the agent's
process, for one) is not decided by the test's advances: it needs a pure core tested in every order, or a test that
waits for the child's own announcement.

### The sequencer and the barrier

**`serve --test-sequencer`** (it means `--test-clock` too) serves requests from every connection one at a time, in
the order of the top-level **`"__seq": N`** the client stamped on each line (the delivery gate stamps every line it
sends, counting across its connections in the order it wrote them). The stamp is taken off before the line is served.

- Before it serves, the sequencer reads every connection's socket to `WouldBlock`. A Unix-socket write is in the
  peer's queue when it returns, so a lower N the client wrote earlier has been read by then. The read is read(2)
  itself: tokio's `try_read` answers `WouldBlock` without reading until its reactor has seen the socket readable, which
  let a line above a gap go out before the lower N already waiting in another socket (macOS CI). A connection is known to
  the sequencer before its challenge is written, so no line can come from one it does not know.
- The lowest N is served when it follows the last N served. Above a gap it waits while some connection holds part of
  a line, where the missing N may be, and until one more full drain, begun after it was read, has ended: the sockets
  are read one after another, so a lower N the client wrote just before it may sit in a socket read earlier in the
  same drain. The sequencer drains again at once for that. Once neither holds (the missing N went to a connection
  that read EOF or failed), it is served: a lost N never stalls the others.
- Lines without `__seq` (another process's) are served after the stamped ones, in the order they were read.
- A connection's own task serves its lines when the sequencer hands them over, so its session stays its own. Its
  writes are serving steps: its challenge, its answers and what its requests broadcast go out at once.
- **Every other write is held:** a turn's events, a timer's, a background loop's. It is keyed by (virtual ms, the
  task's origin from `clock::spawn`, the task's spawn ordinal, the task's own count), so two tasks of one origin (two
  jobs' watchers) release in the order they were spawned, and released in key order at `__test_advance` (once the
  woken tasks have parked, before its answer) and at `__test_barrier`. A write from a task without an origin is held
  too, and counted. The lines between the hub and its services are never held: no client reads them.
- `mcp/attach` works: nothing after it is read as lines until it is served.
- **The hub's end never drops a held write.** When the hub ends (`shutdown`, `restart`, restart-when-idle, a signal,
  its parent gone), the step being served finishes and nothing more is served. What is still held is released in key
  order, and every connection's queue is written before the connections close. Restart-when-idle needs this: one idle
  tick sends the update notice (held) and, with nothing busy, ends the hub. The client's delivery gate still holds the
  lines and the end behind them, so the test still decides when its client sees them. Each of these waits is bounded
  by 5 s of real time, since the virtual clock stands still; one that runs out is logged.
- **A stop whose end never comes fails loudly.** `exec/stop` waits up to 5 s on the hub's clock for the job's end to
  be recorded. On the virtual clock that wait could never end (the clock stands still while the stop is served, and the
  advance that would move it is queued behind it), so it is bounded by 5 s of real time as well, and one that runs out
  answers `internal` "job ID: its end did not come within 5 s of real time of the stop".

**`__test_barrier {"waiting_ok": [origins]}`** (the list is optional), which the sequencer serves itself when it is the
lowest pending line:

1. Every connection's socket is read to `WouldBlock` or EOF, and every line read is served.
2. The hub settles, up to 5 s of real time: every task started by `clock::spawn` is parked (no wake pending, not in a
   poll, the workers quiet as for an advance) and outside any **real wait**, and nothing outside the tasks is in
   flight. Tasks whose origin `waiting_ok`
   lists are not waited for. So a task another task wakes through a channel (a job's end waking its session, an event
   bifrost put on `gateway:events`) has run before the barrier goes on. A real wait is a wait on something outside the
   clock that ends by itself:
   - `clock::real(f)`: a DNS lookup or connect, a download, the embed worker's answer, and every blocking call of the
     hub's tasks (`clock::blocking`, the one door to `spawn_blocking`; `tests/hub_reads_its_clock.rs` counts the raw
     ones against a list).
   - a store thread's answer (runtime.db, work.db's writer and read pools): urdr marks the waiting task itself
     (`urdr::wait`, with its `test-hooks`).
   - a look at the deny list: its thread is of a task that all questions share, so the question marks itself
     (`saman::wait::begin`).
   - a blocking thread's answer: `saman::spawn_blocking` marks the task that calls it until it has the result
     (`saman::wait`, the same hook, which the virtual clock installs). `clock::blocking` uses it, and so do the crates
     below eykt that cannot call `clock` (norn's project door runs git on one). Without this mark, a barrier ended while
     the conflict predictor's project lookup still ran git, and a loaded machine made a clash card come after the row
     read the cards.
   - `clock::real_long(f)`: a job's watcher (`exec:watch`), from the child's start to its recorded end.
   - outside the tasks, `gateway:requests`: the gateway's requests from their send until their `request` (and
     `budget`) event is on the channel, so a client that read its whole answer sees the event before the marker.
   The first two end by themselves, however long a loaded machine makes them (a commit's fsync can take seconds), so
   the barrier waits for them with no limit of its own (`clock::settle_barrier`), and the 5 s count again from the
   end of the last one. One that never ends is a hang: the barrier does not answer, and the asker's own deadline
   fails the test (the gate's block limit, "the hub did not answer the gate"). The 5 s stay for a
   job's watcher, `gateway:requests` and tasks still running. The limit is checked after every look, however the wait
   before it ended, so wakes that never stop (the settle's own worker parks between its looks) never hold a settle or
   an advance past it. When it passes with no task of the clock to name while a runtime worker that polled a clock task
   never parked (it went on into a blocking call or a task outside the clock), `busy` names
   `runtime workers that do not park` (`clock::WORKERS_BUSY`). A settle that still runs after 500 ms says in the
   hub's log (debug), every 500 ms, which condition holds it: what is in flight outside, the unrun, unsettled and
   running tasks, the real waits, and the workers. `__test_real_wait {ms?}` (test-hooks) starts a task
   `test:real-wait` inside a blocking wait of MS ms, or one that never ends without MS: the gate's tests use it.
3. The tasks spawned since then are run once (an advance of 0 ms), and the held writes are released.
4. `{"event": "__test_marker", "data": {"marker": M}}` is written on every live connection. M counts from 1 per hub.
5. The answer: `{"marker": M, "unnamed": n, "busy": [origins], "waiting": [origins], "sites": [sites]}`. `n` counts the writes from
   tasks without an origin since the last barrier. The gate fails a test when n > 0, since such writes are released
   here and not by the test's own advance. `busy` names tasks still running after 5 s. `waiting` names the tasks
   still inside a real wait (and `gateway:requests` while requests are in flight): the allowed ones, and the
   watchers still inside after the 5 s. The gate fails a test on any its list of allowed waits does not name, since what they
   write later is not ordered by the test. `sites` says where each of those waits began and for how long, as
   `"ORIGIN at FILE:LINE for N ms"`: the line of the `clock::blocking`, `clock::real` or `clock::real_long` call (they
   are `#[track_caller]`), or for a store thread's answer the urdr line that waits. The gate's failure prints them, so
   a rare red names its line.

An advance waits for a woken task's `clock::real` waits too (it is not parked inside one, whatever clock timer it also
holds), but not for a `clock::real_long` one: the advance may be what ends it (a job's time box). A job's kill after
its time box is a `clock::real` wait, so an advance past the time box answers after the job's end. A wait the code does
not mark, on something outside the hub that has not answered yet (a raw thread, a raw-spawned task's work), is still
not seen: a barrier there answers as if the task were parked.

**In-process tests** (a crate test that runs the hub's tasks itself, as `tests/search_index.rs` does with a project's
tier 2) call `clock::install_virtual()`, `clock::advance(d)` and `clock::barrier()`, the barrier's steps 2 and 3, which
answers the origins still waiting or busy (none when it held). No gate with a deadline asks for this barrier, so after
20 s of real time it panics and names each real wait that did not end. A test of the runners' queue that feeds its links
from a task uses `Queue::feed_links`, which also takes the owner's output: an output that nobody takes keeps the wait
marks of its messages. Advances and barriers wait for the runtime's workers to park, which only
a runtime built with `clock::worker_parks` and `clock::worker_unparks` as its park hooks reports: on a plain
`#[tokio::test]` runtime every advance runs out its 5 s of real time instead. The clock is the process's, so these
tests share one such runtime and run one at a time. The hub's own unit tests never install it (it panics there): they
share one process under libtest (the macOS job runs the test binaries as they are), and a process clock standing
still stops every other test's timeouts and sleeps. A unit test takes a clock of its own with `clock::on_virtual(f)`,
a two-worker runtime with the park hooks whose threads alone read it.

**`__test_services_run`** (test-hooks) answers `true` once the process of each service runs. The sequencer holds the
`bus/change` events of the store `services` until a serving step, so a client cannot wait on them: the conformance
harness asks this when it starts a hub with `--test-sequencer`.

A hub without the sequencer refuses `__test_barrier` (`not-allowed`). A release build has none of these: `__test_advance`
and `__test_barrier` are unknown methods (`no-method`), `__seq` is dropped and listed in the answer's `ignored`, and
`serve --test-clock` or `--test-sequencer` is a usage error (exit 2).

**Its limit:** a run is deterministic only where the hub's output follows from the order of its input and its clock.
Two tasks racing inside one handler, or a turn driven by an agent's real I/O, are not ordered by it. Those need a
pure core tested in every order.

### A harness's write into a live store

**`__test_sql {"store": name, "sql": [statement, ...]}`** is the write of a conformance case into a store while its hub
runs. The store's own writer makes it, in one transaction, so no outside connection writes a live store. `work.db`
writes through the graph's writer and answers `{store, version}`, where the version is the transaction's `tx` id.
`search.db` writes in the search's process, through its store's writer, and answers `{store}`. Any other store is refused (`invalid-params`). The
harness has two more doors in `urdr`: `urdr::seed` makes a new file only (a path that exists is `Error::Exists`), and
`urdr::seed_into` writes an existing file between a stop and a start, under the file's writer lease (a live store is
`Error::Leased`). The harness picks the door from the case: a hub that runs and holds the file, a file that exists, or
no file.

### The fault drill of the flush

A disk that does not finish a flush must stop no request, read, commit or control answer: only a store's sync thread
waits for the disk (`urdr::sync`). The drill holds that wait on purpose. **`__test_hold_fsync {"on": bool, "ask": bool}`**
sets the hold of the hub's `urdr::disk::Disks` (the one value every store of the hub opens on): while `on` is true, every
sync thread of those stores waits before its next checkpoint, as a held flush makes it wait. With `"ask": true` each
open sync thread is asked for a checkpoint now, so each one waits in the hold at once. With neither key nothing changes.
The answer is `{asked, held}`: the sync threads asked, and the ones that wait in the hold now. The hold belongs to the
`Disks` value, not to the process, so two test hubs in one process hold apart (`Disks::hold_sync`, `held_syncs`). With
`"service": "runners"` the hub sends the same params to the jobs service, and all is about the stores of that process:
only it has `jobs.db` open.

`tests/drill_fsync.rs` puts every sync thread of both processes in the hold, sees each one held, then asks: the control
socket's `ping` and `status` answer; the main socket's `ping`, `status`, `jobs/status`, a settings write and the start of
a job (a write of `jobs.db`) answer; the bridge's `hub op=status` answers; the control `status` says no stall and no
degraded store. After each answer the row sees every flush still held: that order is the proof, and no time is. An answer
that is late leaves the evidence of that moment in the row's output:
`/proc/pressure` of the CPU, the disk and memory, and the name, the state and the kernel's wait of each thread of the hub
and of its services (`Hub::watched`). The limit of the drill: the flushes of `eitri::sync` are outside every request and
control path by the rule `no-fsync-outside-owner`, and the drill does not hold them.

## The control socket

The socket is `$XDG_RUNTIME_DIR/drgnx/hub-HASH.sock` (HASH: the first 8 hex digits of the SHA-1 of the data
dir), else `<state>/hub/hub-HASH.sock`; a path over 103 bytes (macOS's limit, the closing NUL included in 104; Linux
allows 107) — a deep state dir — moves to `drgnx-hub-UID/` in the first of `$TMPDIR`, `$TMP`, `$TEMP`, else `/tmp`
(`runstav::paths`, [runtime.md](runtime.md)). The bytes are counted as the system sees the name (macOS decomposes
"é" into 3 bytes).
Its directory is mode 0700 (made so from the start, with any parents it needs) and must be the user's own directory
— never a link, which would be followed. Every client checks the same before it pings, connects or sends anything
(`runstav::paths::trusted_dir`: `ping`, user connections and the lock's holder, so `ensure`, `stop`, `status`,
`doctor` and `restart`): the directory a real directory (not a link) of the user's with no access for others, and
the socket the user's. Otherwise it refuses ("… is open to other users") and never hands over keys — on the `/tmp`
fallback another local user could have made the directory first. It opens the directory without following a link and
reads the cap and the lock through it. A missing directory is no hub (`ensure` then starts one, which makes the
directory private itself). One JSON object per line: requests `{"id", "method",
"params"}`, answers and events. Every method, its classes, its params and its result are in [The
registry](#the-registry-protocol-v1), generated from the Rust definitions.

Errors: `{"id", "error": {"message"}}`. A line that is not JSON is answered with an error too when its `"id"` can be
read (otherwise it is dropped); a line over 1 MiB closes its connection. A client that reads slowly is queued, never waited for; one that stopped reading is dropped
(see "Lines out" below). A broadcast queues its event for every subscriber before it writes to any, so a newer event
never reaches one before an older. A dropped client connects again and shows the hub's sessions as ended meanwhile.
Snapshots and transcript entries travel as **JSON objects** ("Records 2" below). Events: from the gateway `request` (job, task, agent, provider, model, status, input, output, cost), `fallback`
(agent, from, to, why), `budget` (job, spent, budget); from jobs `card` (id, job, task, kind, title), `job` (id: its status, tasks or open cards changed) and `fallback` (job, task,
agent, from, to, why); from sessions `agent` (id, seq, session — the snapshot) and
`agent-entries` (id, seq, entries: [[index, Entry]…], the entries new or changed since the last time — entries change
in place: chunks appended, tool calls updated), at most one of each per session per 50 ms; `events` (below).

**Who gets what.** `agent` goes to every subscribed connection, and carries no tool call's `rawInput` (a permission
request's tool call included). A connection gets a session's snapshots at once (at most one per 50 ms) only while it
shows the session (it subscribed to its entries); for every other session it gets at most 30 snapshots a second on the
hub's clock, and when that is reached only the latest state of each session waits for the next second. The snapshot's
`turns` counts the turns the hub process started for the session, so an editor that saw it rise with no `busy` in
between knows whole turns went by (a turn can be shorter than the update throttle). `agent-entries` goes only to the connections that called `agents/entries/subscribe`
for that session (the answer is the change number to continue from; the connection's subscriptions end with it, and
`agents/entries/unsubscribe` ends one), and its tool entries have no `rawInput` either (a string `url` of the input
stays as `url`). An editor that needs a tool call's input asks `agents/tool-input` (at most 256 KiB of its JSON text;
a larger one comes back cut, as a string, with `truncated`). The hub keeps the whole input. A tool entry's `content`
text over 64 KiB goes in an event as its first and last 32 KiB with `outputBytes`, the whole size; the hub itself keeps
the first and last 8 MiB of an output past 16 MiB. `agents/tool-output {id, tool_call, from, to}` answers
`{text, total_bytes, truncated}`: bytes `from..to` (cut at character boundaries, so the next `from` is `from` plus
`text`'s length), at most 256 KiB; `truncated` says the answer holds less than was asked. A range that starts in
output the hub did not keep gets the kept head and tail with a line saying how many bytes are gone. An agent message
entry in an event carries `blocks`, `[{block, kind, spans: [{text, style}]}]`, the first time and for a connection
that has just subscribed, then `patch`, the blocks that are new or changed (same shape; only the last block of the
text is parsed again as it streams); `kind` is `paragraph`, `heading`, `code`, `quote`, `list`, `rule`, `table` or
`html`, `style` is `text` or space-joined `emph`, `strong`, `strike`, `link`, `code`, `h1`..`h6`. `text` stays as it
was. `agents/pause` cancels a
busy session's turn once the tool call running now completes, and holds its queue. A mirror (below) subscribes while a
transcript of its session is shown and fetches the transcript then; a session nobody shows has its turns told by the
snapshots' `status` and `turns`. `agents/get` still returns whole entries, `rawInput` included: it is one editor
asking for one session on demand, not a broadcast.

**Mirrors:** the editor keeps one mirror per hub session, filled from these events; an action on a mirror goes to the
hub (never waiting). A new client fetches each transcript once (`agents/get`, which answers the session's change number `seq`) and keeps
the events that arrive meanwhile, then applies only those numbered after it — events and answers come on different
connections, so their order is not given; a snapshot (`agent`) or entries numbered at or before what a mirror has are
skipped, so an older snapshot never overwrites a newer one. A record that cannot be read (a session snapshot, a
transcript entry), or that is not a list (a number, a string), is skipped with a message; it never stops the records
after it.

One hub per socket: a second finds the first answering `ping`, or holding the lock, and exits with status 3 (a hub
too busy to answer a ping keeps its socket); a hub that cannot start for any other reason exits with status 1. A hub
removes its socket when it stops, and only if the lock is still its own. The unit runner sets `DRGNX_NO_HUB_START=1`:
a test never starts a hub that would outlive the suite unless it unsets it (the hub's own tests do, and stop what
they start). With starting off, a hub that takes the connection but does not answer the ping probe within its second
(a busy one: thirty agents streaming) still counts as running, so `ensure` does not fail on a hub that is there. It
also sets `DRGNX_HUB_PARENT_PID` to its own pid, which a hub inherits: a hub whose parent is gone exits at once (its
pidfd of the parent), so an interrupted run leaves none behind.

**Ratatoskr's socket** (`crates/hub/ratatoskr`: `lock.rs`, `conn.rs`, `server.rs`):
- **The lock is a file**, `hub-HASH.sock.lock`, under an exclusive `flock` held for the hub's life. The kernel drops
  the lock with the process, so a crashed Ratatoskr leaves no stale lock. The file holds `"PID START_TIME\n"` for
  display (Linux `/proc/PID/stat` field 22; macOS `proc_pidinfo`, microseconds) and stays after a stop. A lock that is
  held makes `serve` exit 3 ("another hub serves here"). Dropping the lock, and a probe that took it, unlock with
  `LOCK_UN` before the close: a child another thread forked shares the open file until its exec, and a close alone
  would leave the lock held through that copy.
- **A directory (or another kind of file) at the lock's path** is an error, never taken over: `serve` and `ratatoskr
  doctor` say `PATH is not a hub lock file`, and the one command to run (`rm -r PATH`). The path is left as it was.
- **Peer credentials:** on accept, before any line, the peer's uid is read (`SO_PEERCRED` on Linux, `getpeereid` on
  macOS, through tokio's `peer_cred`). A peer of another uid (root included) is closed at once and logged with its
  pid and uid (`conn::peer_allowed`).
- **The first line on a connection is the hub's challenge** `{"event":"challenge","data":{"nonce"}}`, on the main
  socket and on every agent socket ([hello and versions](#hello-and-versions)). Every line then goes through the
  dispatcher ([Errors](#errors)).
- **Lines in:** the 1 MiB codec (`runstav::line::codec`). A codec error (a line too long, not UTF-8) closes the
  connection. A line that fails `parse_strict` is answered `invalid-params` (with its `path`) when its id reads, and
  is otherwise dropped and logged. On EOF a partial line is dropped and what is queued is still written, then the
  connection closes. Other connections are not touched.
- **Lines out** go through a writer task per connection with its own queue. Queueing never waits. A client is dropped
  (logged) when more than 16 MiB is queued for it (the line being written included), or when one write makes no
  progress for 10 s, so a stopped reader never stalls another client. An answer over 16 MiB is replaced by `internal`
  "answer over 16 MiB", and an event over 16 MiB is not sent (logged). A client that left (its socket refuses a write)
  gets nothing more written, but the lines it sent before it left are still read and served, up to its end of file: a
  CLI that sends `exec/stop` as it exits, behind calls whose answers it no longer reads, still has its job stopped.

### One connection

The queue and the choice between reading and stopping are a pure core, `crates/hub/kall/src/pure.rs` (`ConnCore`). It has no I/O,
clock or threads. The shell (`kall`'s `Outbox`, and in `conn.rs` the writer task, the reader, the sequencer's path)
does the I/O and feeds every event through `ConnCore::step`:

- `Push {len}`, `Close`, `ClientEof`, `ReadError`, `LineRead`, `Written {len}`, `WriteRefused`, `WriteStuck`,
  `Attach`.
- The core answers with effects: queue or refuse the line, drop the queue, log the first close, serve or skip the
  line read, pop the line written.
- The shell asks it `reading()` (read the socket, or stop: the reader's `select!` is this choice), `closed()`,
  `writing()` (the writer goes on, or ends), `queued_bytes()` and `whole()` (the write half is handed on to
  `mcp/attach`).

A refused write (the client left) drops the queue, but reading goes on to the client's end of file. A close, a read
error, a malformed line, a stuck write or a queue over 16 MiB stops both.

`kall/src/pure/tests.rs` runs the core in every order of the hub `[Push×3, Close]`, the writer `[Written×2,
WriteRefused]` and a client `[LineRead×3, ClientEof]` (skuld, exhaustive: 5,280 orders). The third push leaves a line
for the refused write to be writing. It also runs the over-limit close in every order, and 500 random orders of four
sources of six. The edges those orders take as given are the shell's, each
tested over a socket pair in `conn/tests.rs`:

- a line is reported written only after its push, in order;
- the client's EOF is the last read event;
- the writer reports at most one of a refused and a stuck write, then ends.

The client in these tests leaves with a `shutdown`, never by closing its end alone: a child another test of the same
binary is spawning holds a copy of every descriptor from its fork to its exec, so a close ends the stream only once
that copy is gone too. `a_drain_reads_what_the_socket_holds_before_the_reactor_saw_it` holds such a copy throughout.

### hello and versions

Ratatoskr's `hello` (protocol v1, `crates/hub/holl/src/hello.rs`) closes SB-T12-6: a hello line is
worth nothing on another connection, because each connection's challenge differs.

1. On accept the hub sends `{"event":"challenge","data":{"nonce":HUB_NONCE}}`, 32 lowercase hex from 16 random bytes.
2. The client sends `hello` `{proto, nonce, drgnx_version?, schema?, records?, client?, proof?, cwd?, session?}`.
   An editor's `session` names its editor session: its terminals draw on that connection again ([the
   terminal](terminal.md), "Lifetime"). `proof` is
   `HMAC-SHA256(cap, "drgnx-hub client " + HUB_NONCE + " " + nonce)` as 64 lowercase hex, keyed with the cap file's 64
   hex characters.
3. The hub compares the decoded digests in constant time:
   - a valid proof makes a main-socket connection `user`; an agent socket's connection stays `agent`;
   - a wrong proof is `not-allowed` ("refused a hello with a wrong proof" in the log, counted with the refusals), and
     the class does not change;
   - no proof leaves the class as it is (`service` on the main socket).
4. The reply is `{proto: 1, proto_min: 1, drgnx_version, schema, records: 2, class, methods, runtime: {version,
   commit}, proof?}`. `drgnx_version` is the build commit, `schema` is work.db's `meta.schema` (Ratatoskr makes
   the file, or makes it again when it has another schema, before it serves: always 20), and `methods` names every method of the registry. `proof` is the hub's own, `HMAC-SHA256(cap,
   "drgnx-hub hub " + nonce + " " + HUB_NONCE)`. It is sent only after a valid client proof.

A connection answers one `hello`: a second one is `proto` "hello was already answered on this connection", whatever
it holds, and changes nothing. A hello refused for its params (`invalid-params`) does not count as that one. A wrong
proof does. The protocol a user connection's hello said is kept: when it is newer than the hub's, every call on it but
`hello` is `proto` ("this hub speaks protocol 1, the connection's hello said N: restart the hub (drgnx hub stop)").

**Agent sockets.** With the `test-hooks` feature, `serve --foreground --agent-socket SID[:JOB]` binds `hub.sock` in
the session's own directory, `<socket dir>/s/SID/` (`runstav::paths::session_dir`; `<tmp>/drgnx-hub-UID/s/SID/` when
its longest socket, `gateway.sock`, would be over 103 bytes). `s/` and `s/SID/` are made private (0700, the user's,
never a link) and checked with `trusted_dir`, the socket is 0600, and the session dir goes at the stop. A connection
there is `agent` class, bound to SID and JOB: its calls carry them (`Caller {class, sid, job, conn_id}`). A sandbox
is given `s/SID` alone. The per-session sockets of later phases (`mcp.sock`, `search.sock`, `gateway.sock`) go in
the same directory.

**The store at start.** Before it serves anything the hub opens `<data>/work.db` with the graph writer and
`norn::schema::open_rule` ([store.md](store.md#one-schema-no-migrations-before-launch)), and waits for its answer: a
missing file is made at the one schema (`norn::schema::SCHEMA`, 20), and a file of any other schema is deleted and made
again (no copy; a new `instance` and a `reset` note in `kv`, which `status.store` and the doctor say), so the first
request sees the current schema. The records are imported again from the docs. The coordination writer
(`norn::store::CoordDb`) and the coordination tools' graph store run on the same file.

**work.db's store thread.** The graph writer is a `urdr::Store` on the hub's `Disks` (beat `urdr-store`, health class
`Service`; [store standard](standards/store.md#the-store-thread)). Its group limit is the setting
`store.work-db-group-limit`, read once at start. The hub has no schema tick for it: a schema folder event calls
`WriterHandle::open_again()` only while work.db is not open, and a refused open runs again at the next write's group.

**`work.db` reads.** The front reads work.db on the file's read lane (`urdr::Reopen`, made in `serve`: the same lane as the coordination
store's and the tools'), which opens at the first read and again when another file stands at the path, and the hub knows no read-only mode: the file has the schema, or the schema manager has
refused it (a source store that a rebuild would empty, at hub start: `status.store.not_ready` and `doctor` say so and name
`drgnx store reset work.db`), or it has made it again after a backup (`status.store.rebuilt`).
`status.store.unplaced` counts, by kind, the records that no fact places in a project ([records](records.md), "The
project of a record").

**No way back.** There is no pre-migration copy and no `store restore-pre7` or `store migrate-check`: before launch a
store is disposable, and `graph/backup` (the daily copies) is the only copy.

**`drgnx methods --json|--markdown`** prints the registry from the code: its JSON, or its method table (see
[The registry](#the-registry-protocol-v1)).

### Errors

An error is `{"id", "error": {"code", "message", "path"?, "data"?}}`: one shape, as JSON-RPC 2.0's error object. `path`
says where in the params; `data` is what a client can act on. Code builds
it with `runstav::wire::Error::new(code, message)`, then `.with_path(..)` and `.with_data(..)`; no site fills the struct
by hand. Every line goes through the dispatcher (`dispatch::prelude`) before any method runs, in the contract's order:

| Step | Refusal | When |
|---|---|---|
| (line) | `invalid-params` (with `path` when it is known) | not a JSON object, a duplicate key at any depth, nesting deeper than 64, no `method`. Answered when the line's `id` reads, else dropped and logged |
| 1 | `no-method` | the method is not in the registry |
| 2 | `not-allowed` | the connection's class may not call it. A `service` connection calling a `user` method gets "METHOD needs the user's capability (an editor or CLI of an older drgnx: update it)" |
| 3 | `proto` | a call (not `hello`) on a user connection whose hello said a newer protocol |
| 4 | `invalid-params` with `path` | the typed decode failed. Keys the method does not know are dropped and listed in the answer's `ignored`, and so is a top-level key besides `id`, `method` and `params` (by its name) |
| 5 | `schema` | the method writes while the hub is read-only: "work.db is schema N, newer than this hub's 7: update drgnx" |
| 6 | `internal` | the handler failed |

### Line limits and `too-large`

The limit of a line the hub sends has one definition, `runstav::line::MAX_HUB_LINE` (16 MiB); every reader of hub lines
imports it (the CLI client, the MCP bridges, the hub's own senders), and a test (`xtask` `hub_line_limit`) fails when a
hub crate defines a line limit of its own. A client's line to the hub is at most `MAX_CLIENT_LINE` (1 MiB). A soft target,
`REPLY_BUDGET` (1 MiB), is for a page or a byte range, so the envelope and its JSON escapes stay far under the hard limit.

- An answer over `MAX_HUB_LINE` is never sent cut. It is the error `too-large` on the request's id:
  `{"id", "error": {"code": "too-large", "message", "data": {"method", "bytes", "limit", "narrow": [..]}}}`. `narrow`
  names the params of the method that ask for less (`limit`, `top`, `cursor`, `n`, `max_bytes`, ... read from the method's
  own params); the message says so. `bytes` is the answer's size; where the hub refused the answer before it wrote it,
  it is at least that many bytes. The hub first adds up the answer's strings and keys (one step per node, never per
  byte): when that lower bound is over the limit, the answer is refused with no serialization, and `bytes` is the bound.
  An answer whose bound is over 1 MiB is serialized and measured on a blocking thread, never on the connection's
  worker (`front::answer_line_off`); a smaller one as it is.
- An event over `MAX_HUB_LINE` is sent as the event `too-large` with `{event, bytes, limit}`, so a subscriber reads again
  what the event announced (the bus: from the version it has). It is no longer dropped with a log line only.
- A client that meets a line over the limit (a hub of another version) reads it to its end and turns it into the same
  `too-large` answer (on the id read from the line's first bytes) or event; the connection goes on. A reader never hands a
  cut line to a JSON parser (`runstav::line::read_hub_line`).
- The MCP bridge answers a hub line over its limit on its id (a tool error that says `too-large` for a `tools/call`,
  `-32603` otherwise); it no longer drops the connection and the calls in flight. It also keeps each tool text it gives
  an agent to `AGENT_TEXT_BUDGET` (40,000 characters): a longer text is cut, a line says how to ask for less, and a last
  `more:` line (the next page's cursor) is kept.
- `exec/log` stays inside `REPLY_BUDGET` after JSON escaping: a read whose line would be longer is made again for half as
  many bytes (or lines), and `next_at` or `next` says where the next read starts.

### Reply size

Every method has a size class in the registry (`size:` in `method!`, printed by `drgnx methods --json` as
`"size": {"class": ...}`), so a result never grows without a bound:

| Class | Meaning |
|---|---|
| `small` | No list of the result grows. Every array of the result type has `maxItems` (`runstav::types::Capped`). |
| `paged` `{default, max}` | A list that grows: `limit` and `cursor` in the params, the page and `next` (and `remaining`) in the result. |
| `ranged` `{default_bytes}` | Byte content (a log, a file): the params give the start and `max_bytes` (or `tail_bytes`), at most `REPLY_BUDGET`; the result says where the next read starts. |
| `handle` | Bulk (artifacts, dumps): the result names a file and its size; the client reads it itself. |
| `live` | A subscription: the data comes as events, each inside the budget. |

- **One paging form** (`runstav::page`). `limit` is cut down to the method's maximum (not refused); `next` missing is the
  end of the list. A page stops at `limit` rows or at half of `REPLY_BUDGET` in JSON, so it can be shorter than `limit`
  and still have `next`; it holds at least one row. `remaining` is how many rows follow, where the store can count them.
- **The cursor is opaque** (`runstav::types::Cursor`: lower-case hex). It holds the last sort key of the page and a hash of
  the method's other params, so a cursor sent with other params, or one that this hub did not give, is `invalid-params`
  at `cursor`; so is a cursor whose row is gone (ask again from the first page). A client never builds or reads one.
- **A cap never shows as an error.** The cap of a list is `maxItems` in the schema of its type (`Capped<T, N>`, or
  `#[schemars(length(max = N))]` on a `Vec`). One walker (`runstav::cap`) enforces every cap, and every value the hub
  sends to a connection passes it: an answer through `holl::front::answer_line` (`kall::cut_result`) and an event
  through `kall::event_line` (`kall::cut_event`); a scan (`xtask` `hub_cap_walker`) fails when another place serializes
  `wire::Answer` or `wire::Event`. A list over its cap is cut, and the envelope says so: `{"id", "result", "truncated":
  [{"path": ".sessions[].queue", "left": 3}]}` (`path`: `[]` is each item, `.*` each value of a map; `left` is exact).
  An event has `truncated` too. A cut also writes one warning in the hub's log (method or event, path, count), because a
  cut means that a cap or a size class is wrong: the lists that grow page, and the others are small by nature.
  `Capped::new` cuts a list where a handler knows its count and returns that count.
- **How a type sets its caps.** A result type that holds lists carries `#[schemars(transform = crate::cap::lists_256)]`
  (or `lists_1000`): each list property of the type that has no cap of its own gets that cap (256 by default). A field
  that needs another cap says it itself, `#[schemars(length(max = N))]` (an inner list: `inner(length(max = N))`), and
  keeps it. A list whose real size can pass 256 is not capped by the default: it pages (`paged`), or its field has its
  own, larger cap that the request bounds (a count in the params with `#[schemars(range(max = N))]`).
- A top-k method (`search/query`, `search/symbols`, `search/commits`, `search/files`) is `small`: the schema's `maximum`
  of its count (`k` or `n`) is at most the cap of the list it fills, so a request that the schema allows is never cut.
- `events/since` reads the event log from an id on, so its cursor is `since` and `last`, not the shared page: it is `small`,
  `limit` is at most 1000 (the cap of `events`), and `more: true` says that the log goes on after `last` (read again
  with `since` = `last`). The page fills by bytes (`page::fill_json`): it ends at `limit` rows or at half of
  `REPLY_BUDGET`, whichever comes first, keeps at least one row, and says `more: true` when it ended early, so a page of
  large rows is shorter, never `too-large`.
- **The lists of the store-backed methods page** (the walker's cap of 256 is the last resort, not the way to read them).
  Besides `limit` and `cursor`, the shapes are:
  - **One list**: `page_vec` names a row by its key (an id), so a row that goes away between two pages moves no other
    row (`graph/history` by version, `memory/read` list by id, `notebook/log` by `seq`, `plans/get` tasks by number,
    `reports/get` by id, `work/conclusions` by number, `streams/list` by id, `job/status` by id, `debug/runs/list` by id).
    `page_offset` names a row by its place, for a list that only grows at its end, or whose key could be longer than a
    cursor holds: `graph/sql` (the query runs again for each page), `agents/get` entries, `streams/events`, `work/files`,
    `agents/history/search`, `git/branches`, `memory/read` check, `streams/journal` `taken`.
  - **Several lists, one cursor** (`page::Multi`): the cursor holds the last key of each list, a list that ended on an
    earlier page is empty on the next, `remaining` is the exact count over all lists. `graph/entity` (links, notes,
    history), `records/status` (views, skipped), `records/read` (sections, links), `streams/status` (writers, conflicts,
    coarse, takes), `jobs/status` (jobs, waiters; the machines are whole on every page, at most 256).
  - **Hunks across files** (`history/compare`, `history/hunks`, `history/op/hunks`, `history/branch-hunks`, blame): the
    hunks are one list by place; a page is regrouped by file (`group_runs`), so a file can come on two pages.
  - `git/blame` computes the whole blame once (it stays cached) and a page is a window of lines: `lines_from` (1-based),
    the page's own `commits` (renumbered, only those the page names) and agent ranges clipped to the page, `next`,
    `remaining`; default 10000 lines, at most 50000.
  - `runners/telemetry/range` pages by time: `limit` is the points of a series (default 1024, at most 4096) and `cursor`
    is the start of the next window. A window past the points, the 1000 markers or half of `REPLY_BUDGET` ends early with
    `next`, never silently. With a `step_ms` the window is cut before the runner is asked. The runner is told the room of a page
    (`room_bytes`) and its `points`, and where it stopped is the next page's start; the cursor also has the place in the
    runner's day files (`place`), so the next page does not read them from the start. `missing` names the days that it could not
    read.
  - `search/usages` takes `limit` and the shared cursor (key `[epoch, offset]`; a cursor of an older epoch is refused).
    With `names`, the answer has only `by_name` (each group has its own `defined` and `usages`).
  - `streams/events` returns the store's `version` on each page; while `next` is there the client has not read every event
    up to it, so it takes `version` from the last page only. `streams/text` is `ranged`: `from_byte` and `max_bytes`
    (default 64 KiB) give a byte range that starts and ends at a character, with `bytes` (the whole size) and
    `next_byte`.
  - `history/revert/preview` stores the whole card, not a page of it, in the revert row (`Planned`, beside the plan:
    one owner, never worked out again). The first call returns page 1 and the `preview_id`; `{preview_id, cursor, limit}`
    reads the next pages from the stored card (`Multi` over `files`, `overlaps`, `non_overlapping_files`, `blocked`,
    `skipped`; `limit` default 50, at most 200). The card ends, with no timer, when the revert that uses it starts, when a
    newer preview of the same session replaces it, or when the session ends; after that `preview_id` is `stale`
    (`invalid-params` at `preview_id`), for a page and for an apply.
  - **Write results with a capped list carry its total** (the walker's cap of 256 still cuts the list, and `truncated`
    says so): `history/take` and `history/redo` (`written_total`, `skipped_total`: the revert record `op`, read with
    `history/op/hunks`, holds every path), `graph/revert` and `graph/proposed` (`entities_total`, `links_total`,
    `blocked_total`: the store's tx holds every entity and link; read each entity's versions with `graph/history`).
  - **Small by nature** (bounded by their input, with a documented field cap): `graph/neighbors` and `graph/path` (the walk
    has its own budget: at most 200 nodes and 1000 links, `truncated: "cap"` when it cut), `graph/record` (`ids`, one for
    each commit of the request, at most 1000), `jobs/history` (one line for each machine, at most 256), `job/status` for
    one job (each list has the cap of its plan, 1000), `streams/journal` `docs` (one for each path asked, at most 256).
- **The control socket** (`runstav::control`, `hub-HASH.ctl.sock`) has text rows and no schemas, so the walker does not
  cut its answers. Its bound is the line: `answer_line` answers a result whose line passes `MAX_HUB_LINE` as the refusal
  `too-large` (with the size), and never sends it.
- Registry tests (`runstav::size_check`) check this for every method: each result array has `maxItems` unless its method
  pages it; a paged method has `limit`, `cursor` and `next`; a ranged one has `max_bytes` or `tail_bytes` inside the budget;
  the count of a top-k method fits its list.
- `too-large` (above) is the answer of last resort for a method that cannot be narrowed.

A notification (no `id`) is dispatched the same way and never answered. Every refusal (steps 1–5, and a handler's own,
such as a wrong proof or a second hello) is logged at info ("refused a call") and counted. `status.refusals` is
`{count, last}`, the last 20 newest first, each `{at, method, code, class, path?}`. The log line and the entry carry
only those: never the params or the message, since a decode error's message can quote a value (a key, a prompt).

**Served by the front:** `hello`, `ping` `{pid}`, `status`, `subscribe` (the connection gets the broadcast events
from now on), `shutdown` (answers `true`, then the hub stops as on SIGTERM), `restart`, `events/since`,
`coord/notify` and the front's writes (next section). `status` is `{pid, socket, started, proto, proto_min, records,
drgnx_version, schema, read_only?, store, runtime, refusals, job_agents: "every session runs in the job sandbox; where
it cannot, none starts"}`. `events/since` reads work.db's `event` table: `{since,
last, events: [{id, at, agent, job, task, kind, summary, data?}]}`, after `since` (0), at most `limit` (200, at most
1000), `data` the parsed JSON object; the page also ends at half of `REPLY_BUDGET` with `more: true`. `last` is the newest id answered, or `since` when there is none. `status` also
says `gateway: {port?, registrations, requests,
errors, fallbacks, bytes_in, bytes_out, providers, keys_held, keys_refused?, warnings}`, the front's own gateway
([Registrations](#registrations)): `registrations` counts the agents' and editors' (the token the hub's own embedders
use is not one), `providers` is how many the table has, `keys_held` the providers whose key the hub
holds (never a key), `keys_refused` why it takes none (only when it could not be hardened), `errors` the requests answered with no status or one of 400 and up. The front also serves the
gateway's methods, `gateway/{register,unregister,keys,set-budget}` and `spend`, the settings' (`config/settings`,
`config/changed`) and `env/set`; the rest, next section.

## The control plane

The hub has a second socket, `hub-HASH.ctl.sock` (mode 0600, in the private folder), served by one thread of its own
(`hub-control`, `crates/hub/vaka/src/control/`). It uses `poll` and no runtime, so it answers while every worker of
the main runtime is blocked. It takes at most 8 clients, and one request line of at most 4 KiB from each. A client has 2 s
to send its line; one that is late keeps its place until another client needs it, because a loaded machine can hold a
command between its connect and its line. It checks the peer's uid. There is no `hello`. The table is the contract
(`runstav::control`); the main socket never serves these methods, and the registry lists the main socket's methods only.

The rows (eight control methods and the two bridge tool ops: name, params, result and what each does) are `ROWS` in `crates/hub/runstav/src/control.rs`: the code is the source, and no copy is kept in this page.

**Beats.** Each owner (the accept loop, the runners queue, the control thread, two canary tasks on the runtime's
workers) has a `saman::beat::Beat`: atomics only, an idle, busy or dead state, a label and a progress counter. A beat
has one `Health`: `Process` when its owner stopping means the hub is stuck, `Service` for a part that can stand still
while the hub lives (a store, the runners queue's owner, a child, a link), `Shown` for a beat that only `status`
shows. The control thread looks at the beats every 100 ms (`control::watch::Watch`, a pure function of the beats and
the clock). A `Process` beat that is busy and does not move for its budget, or is dead, is a stall. A `Service` beat in
the same state has an episode of its own per name: one dump (the process episode owns it when both stall), one warning,
one notice (`hub-stall:<name>`) and `degraded` in `status` (the control thread keeps the list); it holds no ping,
counts no hang and never forces an end, and `Recovered` takes the name off the list when the beat moves or its owner
ends. A beat that is `slow` (a store thread inside a `COMMIT`, the work.db writer in its start's `VACUUM` or the checkpoint) is never a stall,
however old: `status` shows it with its label and age. One stall gives one stack dump, one warning and one notice
(`hub-stall`), and one stall record, `<hub dir>/last-stall.txt` (the time, the dump's path and the beats as `status`
shows them), written by the record thread before systemd acts. A gap of more than 5 s between two looks (the machine
slept) judges nothing.

**systemd.** The user unit is `Type=notify` with `WatchdogSec=60` and `TimeoutStartSec=60`. The hub sends `READY=1`
after the main bind, `WATCHDOG=1` every 30 s, and `STOPPING=1` and `EXTEND_TIMEOUT_USEC` while it stops. While a stall
lasts the pings stop, so systemd restarts the hub. The hang is counted in `<hub dir>/hang-restarts`; with three in an
hour the hub only dumps and tells, and keeps pinging. A stall that ends before systemd acts takes its count back. A
restart asked by the user clears the count. The control thread keeps the list in memory and reads the file once, at
start; the file is written behind by the record thread (`hub-control-record`), so a slow disk never stops the pings.

**The forced end.** A stop that is asked for and not done in 10 s ends the hub: the store threads get 5 s to drain
(`urdr::Stopper`: all are asked first, then each one's end signal is waited for, 5 s for all together), the live process groups of the hub's own children (`Owner::Hub`; a job's process outlives the hub and is left) are ended, and the process exits 75 on a restart and 0
on a stop. A panic of the control thread exits 70.

**The bridge's own tool.** `drgnx mcp-bridge --outside` adds the tool `hub` (ops `status` and `stacks`, the control
plane's tool rows above) to every `tools/list` answer and answers its calls itself (`mimir::bridge::Local`), also while
the hub is away.

**The queue in `status`.** `runners_queue` (the messages that wait for the queue's owner) and `jobs_writer` (how far the
writer of `jobs.db` is behind) are read from the queue's own counters at the question, in the process that is asked. They
are null in a process that has no queue: null is not 0. When the hub says null, the bridge's `hub op=status` asks the
control socket of the jobs service second, with a bound of its own (2 s), and adds the answer as `jobs_service`; with no
answer that is `{"no_answer": REASON}`, and the rest of the status is as it is.

## Every method is the hub's

Ratatoskr serves every method of the registry itself: there is no second process behind it, so nothing is
forwarded and no backend child is started. `Front::line` (`crates/hub/holl/src/front.rs`) routes the
decoded params with one `match` over `Params` that has no catch-all arm: the front's own methods (above), then the
agent core's, the store's and the coordination writes, each listed by name. A method added to the registry without a
handler does not compile, and `runstav::registry::tests::every_method_is_served` checks that every method has a
`Params` variant of its own and every variant a method. A part that is handed params it does not serve answers
`internal` "METHOD reached no handler" (a routing mistake, logged as an error; `front::tests::every_method_reaches_its_handler`
calls every method that takes empty params).

**A dispatcher's stack.** A request may be served inside its connection's task, under every dispatcher on the way
(the front's, the agent core's, the search, debug, graph and coordination servers). In a debug build each `.await` in a
`match` gets a stack slot of its own for its future, and the slots of all the arms add up. So every arm that awaits
is an `arm!` (`stofn::arm`): its future is made on the heap in a frame that is gone before it runs. An arm's
future is at most `stofn::arm::ARM_MAX` (48 KiB): a larger one does not build, and the error names the arm ("in this
macro invocation"). A step that would make an arm larger is boxed inside it (`jobs/green` boxes the check it may
start). `front::tests::every_method_is_served_within_a_small_stack` serves every method with empty params on a 512 KiB
stack.

**The agent core** (agent system part 1): `agents/*` and `job/*`, and every method the agent core adds (`exec/*`,
`matrix/*`, `presence/set`, `messages/retract`, `plans/*`, `brief/*`, `reports/get`, `decisions/effects`, `decisions/accept`,
`timeline/get`, `budget/*`, `pace/get`, `records/*`), go to `src/agent_core.rs`, which calls the module that serves
each.

**By class** (`shape.rs`): `agents/list` for a `service` connection is `{sessions: [{id, name, job, task}]}`, for an
`agent` the same for its own job's sessions (and its own); an agent's `spend` reads its own job (`job` defaults to it,
another is `not-allowed`). `gateway/keys` and `gateway/register`'s keys come from user connections only (the class
check). `spend` is summed from work.db's `spend` rows (`norn::read::spend`), all zero while there is no work.db.
Provider keys are never logged and never serialised. They are not wiped from memory: on their way in they pass
through the request line, its parsed JSON and a plain string before the secret type holds them (review M12), so this
is no claim of zeroisation.

**The front's writes.** The front writes work.db's coordination and job tables itself, through norn's writer
(`crates/hub/holl/src/coord.rs`; [coordination.md](coordination.md#who-writes-what)): the editor's
`cards/settle`, `messages/send`, `messages/mark`, `events/add` and `review/mark`. Each is
decoded by the registry, written in one transaction and answered typed. A work.db that is not ready (the opening rule failed) is `internal` with the
opening rule's text (the writer looks at the file once more first); a busy one `internal` "work.db is busy; retry" (a
`best_effort` event answers `{}`); a writer's refusal (a `seen` from the future, a review
state) `invalid-params` with its text. `coord/notify`, from any
class, wakes the `events` broadcast. `status` says `store: {schema, writer: ready | not-ready,
writes, instance?, reset?, failed?, wal_bytes?, last_backup?, backup_ok?}`: the
writer's state from its opening rule's last answer, the transactions the front's methods committed since start, the
file's instance, the note of the last reset ("schema A to B"), why the opening rule failed, the WAL's size
(`last_backup` and `backup_ok` come with the daily backups). `graph/backup` and the nightly timer copy `work.db`
only: the edit history is the streams' log, which the streams' own store keeps.

`messages/send`'s `sender` is refused from every connection (`invalid-params` at `sender`): a message's sender is
its connection's, and the hub is work.db's one writer (coordination.md, "Who writes what").

### The user's doors (`door_cli`)

What the editor did and an outside agent may never do has a terminal door each, in `crates/hub/holl/src/door_cli.rs`
(and `graph forget` in `graph_cli.rs`): a user client of the running hub that calls the method itself, never a second
implementation. `card list|settle` (`graph/sql` over the `card` table; `cards/settle`), `message send|reply`
(`messages/send`; a reply reads the question's sender from `message` and sends with `answers`), `task list|ready|show`
(the readers: `tasks/find`, `tasks/ready`, `graph/entity` with its links and notes), `task status ID STATUS`
(`graph/entity` for the version, then `tasks/write update`), `task approve ID spec|plan` (`tasks/approve`: the gate
through the task's stage, then `stage::settle` moves it on from brainstorm, spec and plan) and
`plan status PLAN TASK STATUS` (`plans/get`, then
`plans/write` with `base_version`; `done` sends every step ticked so the file and the graph agree). The CLI checks only
the shape of a status word; the tracker's `STATUSES` is the one set and the hub names it when it refuses a word. A task
of an imported or scanned plan file is read-only to `tasks/write` (`norn::tracker::is_parsed`: the file's view owns its
status, "this comes from FILE"). `plans/write` writes an adopted plan's tasks through the task lifecycle
(`norn::tracker::ops::write_plan_task`: the status as its event, `blocked` as the plan's `blocked — REASON`), its
`blocks` through the tracker's link writer (`ops::write_plan_blocks`: kept links stay, a cycle is refused, the notices
go out), and refuses a plan or task of a file only imported until it is adopted. The outside bridge serves `plans/get|write` and
`records/read|write` only (`outside::outside_methods()`); the test `outside::tests` pins that `cards/settle`, `messages/send`,
`tasks/write`, `graph/put-parsed|grants|settings|excise|revert` and `job/approve` are refused to it.

### The reaper

`runtime.db`'s `proc` table records process groups by pid, start time, group and boot id. The hubs before phase 7
wrote a row (purpose `backend`) for the backend child they ran; this hub writes none. At start, before
anything is served, Ratatoskr reaps every recorded row with `draugr`'s rules (above: a row with a NULL pid, group,
start time or boot id is skipped and never signalled; a pid whose start time or boot differs is left alone) and then
deletes them all, so the backend child an older or crashed hub left is killed with its group when the new binary starts.
The window left open is the reused leader ("The window left open", above): the recorded group died and its leader's
pid went to another process's group before the next start.

## The client

The clients are Rust: the editor, the `ratatoskr` CLI and the MCP bridge. They share the wire's types and the proofs
(`runstav::proof`, `runstav::methods::hub`). There is one protocol and no `legacy` hub.

**A new connection** proves itself before any call goes:
1. The hub sends its challenge (a nonce, `challenge` event) as the first line on accept.
2. The client sends **`hello`** (`HelloParams`): `proto`, a fresh `nonce`, `drgnx_version` (the commit of its binary,
   when known), `schema` (the work.db schema its code knows), `records`, `client` (`editor`, `cli`, `mcp-bridge`, …) and
   `proof`: `HMAC-SHA256(cap, "drgnx-hub client " + HUB_NONCE + " " + nonce)`, the cap read from `hub-HASH.cap` beside
   the socket (`Cap::read`: at most 256 bytes, exactly 64 lowercase hex). A client without the proof stays `service`
   class. Calls made meanwhile wait in the client's queue, in order.
3. **The answer** (`HelloReply`): the hub's `proof` is `HMAC-SHA256(cap, "drgnx-hub hub " + nonce + " " + HUB_NONCE)`,
   given only after a valid client proof. The client compares it in constant time; a missing or wrong proof closes the
   connection, and no key is ever sent over it.

**Keys go only to a hub that proved itself**: on a connection whose hub did not prove itself, `gateway/keys` is never
written and `gateway/register` goes without its `keys`.

**Skew.** The reply carries `proto`, `proto_min`, `drgnx_version`, `schema`, `records` and the method list. A client
whose `proto` is below the hub's `proto_min`, or above the hub's `proto`, is incompatible (the connection is closed and
the user is told). A different `drgnx_version`, `records` or an older work.db `schema` is a skew the hub's caller
answers with `restart-when-idle` ("Starting the hub, and Hub: Restart Now" below); a client restarts nothing by itself.

**Probes.** A probe sends a raw `ping` and reads lines until one is not an event, so the challenge is skipped. It sends
no hello: a probe is `service` class, which `ping` allows. The conformance harness (`crates/hub/conformance`) plays
both sides of this handshake, including a hub that lies (a wrong proof, no proof).

## Events

The hub turns what happens into rows of the store's event log ([coordination.md](coordination.md), `event`), written
in the same transaction as the change they record:

- **Sessions** (`einherjar/src/session.rs`): `start` when the hub starts one (`started NAME`, in the `agents/start`
  transaction); the agent's own reports through the coordination tools (`start`, `edit` with its paths, `test` with
  counts: `verk::report`); a permission it asks (`question`) and its answer (`answer`, by `user` or, when the
  turn was cancelled or the agent ended, by `drgnx`).
- **Jobs** (the plan runner, `runner/review.rs`): a reviewer's verdict (`review`, `pass` or `fail`, the reasons in the
  summary) and a merge into the job's branch (`status`).
- **Cards, decisions and tasks** (`norn::write::{cards,decisions}`, `norn::tracker`): `card`, `question`, `answer`,
  `decision` and `task` rows.
- **Budgets** (`budget.rs`): the `budget` event (`BudgetEvent`: `scope`, `spent`, `remaining`, `state` one of `ok`,
  `nearing` from 80 % of the binding limit, `reached`, `none`, and `burn_per_hour`) goes to every subscriber once a
  second for each scope whose spend moved (bursts coalesce, the last value wins; ancestors count). The burn is a
  per-hour rate over the last hour from an in-memory ring (empty before ten minutes of spend; lost on restart). A
  cost an agent reports is a number or `{"amount", "currency"}`: `budget::cost_amount` reads both, everywhere.
  `budget/raise {card, seen, limit, resume}` (`budget::raise`) reads the card's `data.scope`, `data.unit` and
  `data.sessions` (as `reached_limit` wrote them). In one write it settles the card with choice `raise` and
  `data.raised`, and `Budgets::raise` changes the limit of that unit from `seen` to `limit`; the scope's other units
  stay, and the two dollar limits of a joint scope are one. When the limit is not `seen` now, or the card is settled,
  nothing changes and the error's data is `{kind: "limit-changed", limit}`: two clicks raise once. What still holds
  a session is `Budgets::holder_of_session`: the nearest scope on its chain whose own limit its spend has reached. A
  free session of the card has the budget's pause of its running turn dropped (`Agents::drop_pending`) and the
  budget's hold on its queue lifted by its owner (`Agents::lift_budget`); with `resume` the wheel's no-change give
  ("Continue.", key `wheel:resumed`) goes first (a pause cancels the turn, so a lift alone would leave it idle), and
  another source's hold (the user's wheel, a Stop) still holds it; a job's card then resumes the job through
  `fallback::resume`, unless a scope above its run still holds it. `fallback::resume` skips every session a holder still holds.
- **Retention:** every store that grows has a bound that is a setting (`retention.*`, `jobs.ended-days`;
  `docs/guide/settings.md`, "Retention"). The hub's retention task (`holl::retention`) runs at its first look and
  then once a day, and each store is pruned by its owner in one transaction with one INFO line:
  - `work.db` (`norn::write::retention`, through the graph writer): `event` by age and by rows (a question, an answer and a
    decision never; no event after what the `events` feed has read); `step_detail` and `step` of sessions with no open step
    (a step that a `history_op` or `undone_by` names stays); `spend` older than its days is summed into `spend_day` (schema
    21, one row for each day, job, task, agent, provider and model; a day that has a row is added to) and removed; the
    budget readers add `spend_day` to `spend`, so no sum and no count of requests changes; `message` older than
    its days that is not `queued` or `sending` is appended to `<state>/hub/archive/messages-YYYY-MM.jsonl` first.
  - `runtime.db`: `outbox` (acknowledged and lost rows; a pending one never) and `req` (`vitni::retention`).
  - `jobs.db`: the queue's owner runs `leidangr::runners::job::retention` once a day, over the hub's starts (`meta`,
    `retained_at`: when the last whole run began, written with its last step). A start runs it at the first tick only when
    that time is a day old, is later than the clock, or is not there (a run that was cut off writes none): ended jobs,
    `outbox`, `req`, ended `job_check` rows (never an open one, nor one whose end is still to be told),
    and `disk_evictions` by age and rows in one transaction. `graph_event` (the state before the cut stays) is pruned
    in steps of 10,000 rows, each a transaction of its own (`graph::Prune`, `Queue::graph_prune_in`): the next step is
    sent after the commit of the one before, so the writer takes other work between two steps, and a stop waits for one
    step at most. A prune that did not end is right as it stands, and the next run does the rest.
  - `streams.db`: `outbox` and `req` (`spor::Store::retain`) on the streams owner thread.

  The old `write::prune` (30 days, 100,000 rows) stays for its parity test only. The highest event id removed is kept in
  `kv.event-floor`: `events/since` answers `resync: true` to a cursor below it (the client reads the log again).

Subscribers get them as `events` (`:since ID :last ID :events [{id, at, agent, job, task, kind, summary, data}…]`,
`data` a JSON object parsed from the store's column, absent when there is none). Event ids are never reused
(`autoincrement`), so a pruned log never sends an id twice. A new hub starts after the last event there is; a client
catching up asks `events/since`. The front sends `events` (`coord.rs`, `broadcast_events`): from the newest row at
its start, woken by each transaction its writer commits, by `coord/notify` and by its 2 s schema tick; at most 200
rows an event and one event each 0.25 s. The editor's status bar shows the `test` events with
counts (lane V and the shell rows own it); the hub client knows nothing of the status bar.

## Session start: lock, sandbox and matrix

A Claude session never reads the project's own settings (`las::project_settings`): with the SDK their `env` and
helper commands run with no trust question. At each start the hub writes `claude-project/.claude/` into the session's
folder (read-only in the sandbox), with `settings.json` of the keys it takes, links to the project's commands,
skills and output styles, and a copy of its agents whose front matter the hub writes new with `AGENT_FIELDS` only
(an agent's `permissionMode`, hooks and tool servers are its own rights; the other three have no such field that the
managed settings do not refuse). It gives it as `projectConfigRoot` with `settingSources` `user` and `project`. The
plan's default is `user` alone, so a path that makes no root reads nothing of the project; when the root cannot be
made, the session does not start. The text of a `CLAUDE.local.md` that `git ls-files` (the hub's safe call) says is
not tracked goes with the writing style; with no answer it does not. The wrapper of shell steps stands also in the
option `settings.env`, above the settings files. At `initialize` every program is refused that does not call itself
`@agentclientprotocol/claude-agent-acp` 0.93.0 or later, and every one when the profile or the plan sets
`CLAUDE_CODE_EXECUTABLE` (`las::project_settings::no_settings_root_reader`). The probe with the real program is `crates/hub/einherjar/src/claude_real.rs` (ignored tests).

A session starts in this order (`einherjar/src/session.rs`): the matrix's cells for the session's columns, `lock::plan` (Claude's
managed settings plus the deny/ask rules of the user's and the worktree's settings, Codex's `CODEX_CONFIG` and
`INITIAL_AGENT_MODE=read-only`, Kimi Code's and DeepSeek Harness's hub-owned homes), then
the lock's parts that depend on the session's subscribed `before-tool` kinds and folder (`with_hook_asks`: Claude's
managed ask rules; `with_locks`: Codex's untrusted worktree and managed hook, Kimi Code's
ask rules, DeepSeek Harness's `--patch` overlay; `with_gateway_env`), a refusal of a session that would run a
subscribed kind unhooked (`lock::hooked`, `lock::unhooked_refusal`: an agent with no lock, or an Antigravity CLI whose lock is not proven), a refusal of a
job's session on a Codex profile that is not a gateway one (`lock::job_login_refusal`: a job never runs on the user's
ChatGPT sign-in), a refusal of a worker or manager whose
lock is not enforced, in every preset (such an agent is **chat only**: the start of each session says to the gate
whether drgnx holds its lock, before it reads the cells, and for a session with no lock, or one that nothing was said
of, the gate's last step is a meet with `norn::matrix::chat_only`, so no preset, rule, delegation or earlier yes opens
anything but reading, the model's network and its spend), a refusal of a chat in a project whose `chat.project-read`
cell is never (the message names the row; it is not started without the project instead), `launch::spawn` (`spawn_plain` for a chat in its own scratch
directory, `spawn_chat` for a chat in a project: the project read-only, its scratch directory the only writable path;
test builds spawn the mock unsandboxed), the sandbox status pipe read (`gleipnir::read_status`), the ACP
handshake (a gateway Codex session's `initialize` says `auth._meta.gateway`, and the hub then calls `authenticate` with
codex-acp's `gateway` method: the session's gateway URL with `/v1`, its own token as `Authorization`, `providerName`
`drgnx`; an agent that offers no `gateway` method is refused, naming its version), `lock::verify` (a lock that does not hold kills the session; Codex's, proven or not, holds only when the
mode `session/new`'s answer reports, `hermod::Conn::reported_mode`, is `read-only`; Kimi Code's, only when the reported mode is not `plan`,
`lock::kimi_mode_refused`). A running session's `current_mode_update` to a mode its lock refuses (Kimi Code's `plan`,
`lock::refused_mode_switch`) ends it the same way. Every permission request then goes through
`MatrixGate::check` with the session's id (so a manager's delegation applies): allowed answers at once, never
refuses at once, an ask waits for the user; a session's `exec/start` is checked as `code.edit` the same way. For the
browser rows an ask that the user's matrix grant for the session or its plan already covers is allowed with no card
([coordination.md](coordination.md), "Grant records").

**The lock's files** (`LaunchPlan::ro_files`, `sandbox::lock_files`): one in the session dir (`lock/dsh-overlay.yml`) is written there, and the agent reads that dir and never writes it on every target; one at a
fixed path (`/etc/codex/requirements.toml`, `/etc/codex/config.toml`, Kimi Code's `config.toml` in its home) is
written to the session's scratch and bound read-only at that path, which only the full tier can do: elsewhere the
launch is refused (`Rule::Setup`). The user's own `/etc` is never touched. Kimi Code's, DeepSeek Harness's and a
gateway Codex's hub-owned homes (`<state>/agents/kimi-code`, `<state>/agents/dsh`, `<state>/agents/codex`) lie in the
closed state folder: `sandbox::context` opens exactly those three inside it (`open_inside_closed`), never
`<state>/agents` or a sibling, and the lock's files in a home are the read-only copies bound over empty files there.
**A hub-owned home's root is per session** (`las::home_root`, `HomeRoot::PerSession`): on the full tier the session's
scratch `home` (0700) is bound read-write over the home first, then each shared entry of `las::login_entries` is bound
at its own path inside it (read-write; the lock's read-only files read-only; an `Own` entry from the session's
`login/NAME`). What a CLI writes at its root (a `projects.json`, a lock file, a cache) goes with the session, and the
next session never sees it. DeepSeek Harness's `profiles` is not shared (it writes `profiles/acp/cordis.yml` at each
start); a gateway Codex shares nothing (its `log` and `sessions` may hold the session's gateway token). The reduced tier
and macOS cannot bind: such a launch is refused, "this CLI needs the full sandbox tier". A gateway plan's `gateway_url_env` names the
variables that get the relay's URL beside `ANTHROPIC_BASE_URL` (Kimi Code's, DeepSeek Harness's).
**Kimi Code on the user's own sign-in** (`login = "user"`, `las::kimi_user_login`; the mirror of the Codex user-login
profile) has its own hub-owned home, `<state>/agents/kimi-code-user` (`las::KIMI_USER_HOME`, per session like the others),
and is for chats only: `las::job_login_refusal` refuses it for a job. Its `credentials` entry is `LoginUse::User`:
`dromi` binds the user's `~/.kimi-code/credentials` read-write there (Kimi Code refreshes its token in place), and refuses
the launch (`Rule::Setup`) when that folder is missing. Nothing else of the user's `~/.kimi-code` is visible.
`LaunchPlan` writes the home's `config.toml` from drgnx's own rules plus `las::kimi_user_tables`: the user's
`default_model`, the providers with an `oauth` table (no `api_key`, no `env`) and their models, nothing else (no hooks, no
other provider). `einherjar::net::provider_hosts` adds `las::KIMI_LOGIN_HOSTS` (`api.kimi.com`, `auth.kimi.com`) for such
a profile. drgnx never signs Kimi Code in. Conformance: `locks/kimi-user-login-hides-the-users-home`.

**The `before_tool` tool** (`einherjar/src/before_tool_tool.rs`): a Codex session whose hooks subscribe to a kind other than
`drgnx` is marked before its MCP session opens (`Sessions::mark_before_tool`), and its socket serves `before_tool
{tool_name, tool_input, tool_use_id}` beside the coordination tools, outside the hook wrapper they share. Codex's
managed PreToolUse hook (an `mcp_tool` handler in the lock's `/etc/codex/config.toml`) calls it before each tool: it
runs `hook_points::before_tool` at `At::Adapter` (no `change`) with the kind of Codex's tool name (its shell `execute`,
`apply_patch` `edit`, …) and answers `{}`, or a deny in the hook's shape (`hookSpecificOutput.permissionDecision`),
never an `allow` (Codex's approvals still decide). A hub tool's name is answered `{}` without running anything (it is
hooked at its server), and the seam records nothing for `mcp__drgnx__before_tool`, so it never hooks itself. Codex
fails the hook open on a timeout, so the snapshot lists those kinds under `hooked.by_adapter` with that note.

## Sessions across a restart

The hub keeps each live session as a row of `runtime.db`'s `asession` table ([Sessions](#sessions)). A hub that
starts, once it serves, makes each row that has not ended a cell again (`Hub::resume_all`, `session::SessionCell`): the
row through the restart rules (`life::restart`) and written, the cell in the hub's table. A session whose process ran
(starting, live, waiting on a job, resuming) is launched again (ACP `session/resume`, else `session/load`) under its
own id and name (messages and spend follow them): the agent replays the history into the transcript and the session
is idle; an editor that reconnects fetches it again (`agents/get`). A closed or exited one stays down: its cell has no
process, `agents/list` shows it from its record and row, and a door brings it back (a send, a wake of a closed one,
`agents/resume`: one launch, however many ask at once; a stop or kill ends it). The hub serves while they come back,
one after the other: a client that lists at once sees each as its row says, and each launch that lands follows as an
`agent` event (a test-hooks hub started with `RATATOSKR_TEST_RESUME_INSERT_DELAY_MS=N` ends each launch N ms
after its row has landed, before the agent is read;
`RATATOSKR_TEST_START_RUN_DELAY_MS=N` does the same to a first start). A launch that fails is retried on its cell at its backoff (1 s, 4 s, 16 s); after
the last try, or at once when its profile is gone, the session is `LaunchFailed`: its cell stays, its snapshot is
`exited` with the reason in `stderr`, and the user's send or `agents/resume` launches it again (a stop ends it). What
was in flight is gone: a turn that was running, a pending permission or edit.

A start puts its session's cell in the table before it writes the first row (`session::open_with`). The pass above
runs while the hub serves, so it can read that row while the start's agent still launches: it finds the cell and leaves
the session to its start. Two launches of one session must not exist: their two cells write one row, and the loser's
end can write `Exited` over a session that runs, which the next hub then does not bring back.

A session's live state has one owner, its row in `asession`; the cell in the hub's table is made from it by one
function (`session::load_cell`), at the start and whenever a door finds no cell for a session whose row has not ended
(`Hub::cell`), and the process serving it is the cell's field. Every prompt, from every caller (`agents/send`,
`Hub::send` and `Hub::prompt`, a peer's, a manager's, the hub's own), goes through the cell's one door
(`SessionCell::prompt`, as `life::Event::Prompt`): a process that runs takes it; with none, the row keeps it and the
session is resumed for it (the user's prompt from closed, exited or `LaunchFailed`; any other only from closed, and to
an exited session it is refused).

**A process's events carry its epoch** (`life::Event::Proc {epoch, ev}`: its answer to a prompt, a tool call's end, its
prompt on its way; its exit is checked the same way). The row takes one only while it runs that epoch (`Live`); any other is dropped before it changes the row or its version. So the cut-off turn's late `cancelled` answer
after a rewind, which arrives with the row `Detached` (it keeps the old epoch), changes nothing and holds no queue, and
the core keeps no list of abandoned turns.

**What a session waits on is derived, never stored** (`life::waiting_on`; there is no `Waiting` state in the row and no
`Waiting` status in the core). In this order: a hold on the queue is the user's (`Held`); else a job the session
started that runs now (read from the exec registry, `Session::has_jobs`) is waited on (`Job`: the snapshot's status
`waiting`, with the job ids in `waiting_on`); else the next message. A turn that ends with a job running arms the close
(`Timer::CloseIdle {turn}`, `agents.close-idle-after`); when it is due the process closes if no turn has run since and a
job still runs. A session waiting on a job is not free for a delivery.

**One derivation, one publisher.** The snapshot's status, its `waiting_on`, the process's `status` and the processless
cell's all come from `life::waiting_on` and `life::status_of` over the row, the core and the running jobs. A hold only a
job's result lifts (the hub's own Stop of a turn that waited on it, `Hold::lifted_by_wake`) waits on the job while one
runs; any other hold is the user's. What editors are told is the cell's job, not a transition: the cell's publisher looks
again at every change of the session's life or of what its snapshot shows, sends the pair at most once per 50 ms (the first change of a burst
arms one publish, which tells the rest), never moves the row's version, and works with a process (`Session::emit`) or without one (the cell's snapshot), so a close, an
exit or a job's end is told too. A first start that fails releases the session's MCP socket (`open_with`'s error path). A job's start or end reaches the
cell from the job store's publish point: every commit sends the store's version (`Store::publish_to`, `Live::changes`), and
`wake::watch` tells the cells of the sessions whose running jobs it moved (the change bus replaces this one door); the
session keeps no job-wait state of its own.

**One turn core per session, across launches** (the cell owns it, `SessionCell::core`; each process's `State` shares
it). The queue, the holds and the turn live there and only there. With no process (closed, exited, detached, a launch
under way) the same core takes what reaches it and starts nothing (`TurnCore::no_process`); a launch resets only its
per-process fields (`TurnCore::launched`). The stored row's `turn`, `holds` and `queue` are a write-through copy:
`life::transition` ends with `Row::keep(core)`, and the commit seals the row from the core the same way
(`SessionCell::sealed`). So there is no core made from the row at a launch, no parked core, and no step that asks to
copy the core into the row (the old `Persist` event is gone). Lock order: the hub's table, the cell's row, the
process's `State`, the core; the process slot and the cell's record are leaves (under the slot only the host's handle
and two clean-up counts are taken). What the hub calls in other crates under these locks does not come back into the
row, the state or the core.

**The process slot has one writer.** `SessionCell::step` holds the row's lock, applies the event and then moves the
slot as the row says (`slot_after`): the slot holds the process of launch E exactly while the row is `Live{E}`. So a
launch lands its process in the slot in the step that makes the row `Live`, and a session that is closed, exited,
detached or ended has no process to find: a door acts on the cell's row and core, and `agents/*` answers from the row.
Every event that can change the session's life goes through this step; a process's own `State` lock takes turn events
only (the type has no other method). The user's and the hub's events go through the process in the slot, whatever
handle the caller holds; a process's own stay with it. After the launch's row has landed, the launch asks whether its
process is still in the slot (`serves`): if a kill, a stop or a swap took it, the launch ends and starts nothing.

**A process that leaves is cleaned up by the step's caller.** The step hands it back (`Leaving`), counted by the hub
before the slot is empty, and the caller runs its lists. The process tells the open views what changed last. The
session's next launch waits until those lists have ended (`SessionCell::left`; the log says when that takes long): the transcript it reads is written,
and what ends by the session's id (asks, presence) cannot reach the new process.

**A clean-up is never cut.** `Leaving::clean_up` runs the lists in a task of its own, and the caller waits for it. A
caller that is cut (the hub's stop ends the task that ran a kill, for example when an outside manager's process ends
and its workers stop) leaves the lists to run to their end. The hub counts the clean-ups that run, and `Hub::shutdown`
waits for them: a session whose process has left its cell is no longer in the list of processes, but its network
(`SessionNet`) still has to end.

**One end path.** A session ends through the cell: `SessionCell::end_by` applies the Stop, Kill or lock-broken event
(through the process when one serves it), writes the row, and `SessionEnd` runs one list (`SessionCell::end_bound`:
identity, delegation, budget scope, pair hold, the session's rows, the MCP socket, the cell leaving the table). A
process's own list (`ProcessGone`) runs before it when there is one; there is no second copy of the end list on the
process.

**One launch path.** Every `life::Effect::Launch` (a door's, a restart's, a retry's, an exit's relaunch, a swap's) is run
by `SessionCell::run_launch(epoch)`; its callers only apply an event. How the launch gets its conversation, `life::How`
(`Resume` the recorded one, `Fresh(first)` a new one told `first`, `Fork` a rewind's), is kept in `Life::Resuming`, so a
retry keeps it (a restart resumes the recorded conversation: it is not stored). A resume whose conversation cannot be
restored is not a second launch inside the first: the attempt fails with `LaunchFail::Unrestorable`, a `LaunchFailed`
step turns the row's `how` into `Fresh(notice)` under a new epoch, and the next attempt launches at once. An attempt
touches only what it made; the MCP socket is the session's. The user sees the same: a failed resume keeps the socket and
the queued messages, and starts a new conversation told what happened.

**The core changes only through the step.** A process reads the core (`State::core()` has no write access) and changes
it only by an event through `life::transition`: its own doings stamped with its epoch (`Event::Proc`: answers, tool
calls, permission requests, the emit timer, a Stop's deadline), the user's by `Event::Turn` and `Event::Wheel` (take,
give, the held wheel's base). So a late answer of an old process, a stale Stop deadline or a stale permission request
changes nothing, and a hold set by the user stays across a rewind while a revert's or a move's goes with the
conversation it was about (`Reattach`).

**Everything kept across a restart (Task 24).** The hub starts in this order: the jobs a hub before this one left running
are watched again (`exec::ensure_open`; a session's wake would otherwise wait for its first `exec/*` call), the plan
runner's tick pauses (`Runs::set_recovering`: a task whose worker is not back yet is not a dead one), the sessions
resume, the tick goes on from the store with the same workers, and the wakes still on file are delivered.

- **A resumed session is launched exactly as a new one**: `session/resume` and `session/load` carry the same
  `_meta` options (`hermod::Conn::resume_session`/`load_session` take `meta`), so a resumed Claude session has its lock
  (`managedSettings`) as before. `restart/resumed-session-gets-the-options`. Its `permissions.ask` always holds
  what `acceptEdits` lets through (`las::CLAUDE_ALWAYS_ASK`), because a subagent sets its own mode. A redirect
  (`> file`) is no command of such a rule. `agents/a-subagents-own-mode-does-not-skip-the-hub`.
- **A session that waited on a job still waits** (status `waiting`, the `job-wait` step, idle close as before) when
  its job is still running.
- **If the agent can neither resume nor load**: a fresh session on the same transcript, told so by a hub prompt (`RESTART_NOTICE`, followed by the
  summary handoff when there is one). A manager is restarted from the graph (`restart_manager_from_graph`): a new
  session told its digest and open decisions, its conversation not restored. What it is told goes at the front of the
  queue kept on disk (`TurnCore::resume`), which stays as it was, so the agent reads it first and then the prompts
  that waited (a rotated manager's brief included). Its cost, `usd-est`, counts from zero in the new conversation.
- **A job's end wakes once.** `runtime.db` table `wake` (migration 7; its `state` column gone at 21): a row when the
  end is announced, delivered to the session's cell (`Hub::wake`: the `Wake` event, keyed `wake:JOB`), and deleted in
  the transaction that writes the session's row holding the prompt (`session::store::write`). A session that holds
  the key already (its row's queue, its process's queue or transcript) does not take it twice. After the sessions'
  cells are back (`agents::wake::recover`) every row still on file is delivered, one of a job that is gone is dropped,
  and a finished job of a session with no row and no such prompt (the hub died between its result and the row; a
  session with no process is looked up in its transcript on disk) is woken.
- **A message is `sending` before its prompt is queued**; at the next start (`deliver::recover`) a `sending` one whose
  prompt the session holds is marked `read`, else it is `queued` again: delivered once across a crash. The delivery
  marks it `delivered` and `read` only while it is still `sending`; a message whose prompt was queued behind a turn
  and discarded by the user's kill (`agents/kill`, or `agents/stop` with no turn running) goes back to `queued`
  (`deliver::put_back`), so its recipient's next session gets it.
- **A queued message stays in the store** and is delivered after the sessions are back
  ([coordination.md](coordination.md#delivery-the-hub)); a prompt queued in a session is read back from its row
  (`asession` in runtime.db, "Sessions across a restart").

## Rewind and fork

A step of an agent is a point its conversation can go back to (`einherjar/src/rewind.rs`). How much of the conversation comes
back is its **restore level** (`runstav::methods::history::RestoreLevel`, `message` / `turn` / `summary`):
`rewind::expected_level` gives Claude with `sessionCapabilities.fork` `message`, Codex with it `turn`, and anything
else (Antigravity CLI, an agent without the capability) `summary`.

- **The cut** (`rewind::point_for`, pure). Message: the last `step.message_id` at or before the step; the steps of one
  assistant message share it. A subagent's step (part 2's `step_detail.parent_tool`) rounds down to the message before
  the one that holds its `Task` call, so the fork never lands inside a call with no result. Turn: the end of the last
  turn that completed at or before the step, cut at that turn's last message, because a Codex fork point is inclusive
  and cannot be a turn in progress. A turn's end is its last step: once a turn ends every step of it carries its
  `turn_id` (the step writer's anchors), so a step inside an ended turn rounds down too. The steps a cut drops are
  `retained`: a labelled summary carries them, so the revert needs the user's message (`needs_message`). No id found (or the first turn still running): `summary`, carrying every step up to
  the one asked for. Only the step's own conversation counts: a step an earlier revert abandoned (`step.undone_by`)
  is no cut point, ends no turn and is in no summary, since the new conversation never held it and may reuse its turn
  ids (Codex's restart after a fork). The steps after a step that is not abandoned stay its conversation's, abandoned
  or not, because a revert marks them before it rewinds; an abandoned step's conversation is the steps its revert
  abandoned with it and the ones before them that no revert abandoned.
- **The attach** (`session::Attach`: `New`, `Resume(acp)`, `Fork { source, at, level }`). A fork always runs in a
  fresh process: `launch` spawns the agent in its sandbox as for a new session, then sends `session/fork` with the
  session's `mcpServers` (its drgnx tools) and the lock's `_meta`, and verifies the lock afterwards exactly as after
  `session/new` (a lock that does not hold kills it). An agent without the fork capability, or a fork the agent
  refuses (its transcript is gone, the message is unknown), gets a new conversation on the same process instead:
  `Launched.level` is then `summary`, with the reason logged and returned, and the session is alive.
- **The rewind** (`rewind::rewind_conversation(hub, front, target, first)`, `Target { sid, seq }`) keeps the hub
  session: its id, `asession` row, budget, task, queue and workers. It starts from the row, not a live session, so it
  runs at start-up too; a session with no row (a finished one) is `session-gone`. It forks the conversation the
  step ran in (`step.acp`), so a second rewind to a point before the first forks the older conversation. A live
  session gets the turn core's `Detach` (below), then is closed as a rotation closes it (`close_for_swap`: transcript
  and queue kept on disk); the row's `how` is a fork (`life::Event::Launching`) and `SessionCell::run_launch` launches it with `Attach::Fork` and writes the row's `acp` only once that
  launch has landed, so a failed launch leaves the row resumable. The new conversation then gets `Reattach` with what
  it is told first. Steps go on with the session's `seq` and name their conversation; the budget counts the new
  conversation's spend from its first reading (`spend_total_in` names `self.acp`).
- **What it is told first** (`rewind::first_text`): at Message or Turn level, the user's message alone, or nothing
  (no turn starts). When a summary must be delivered (Summary level, or steps a cut dropped), it is the labelled
  summary of the session's facts cut at the step (`handoff::summary(.., up_to)`: its steps up to that `seq` in the
  step's own conversation, by the cut's own filter (`rewind::same_line`, so no step an earlier revert abandoned), the
  head recorded there, and the decisions stamped in those steps; an unstamped decision unless its version is after
  the step's `log_version`) joined with the user's message, which is then required: without one the rewind is refused
  (`needs-message`) before anything changes. A fork that lands at Summary though it was planned higher is told the
  summary and the message; with no message the summary waits, held, at the front of the queue.
- **The fork** (`rewind::fork_conversation`): a new session in another directory, from the step, while the source
  keeps running. The same provider forks the step's conversation at the cut; another provider gets a new
  conversation told the labelled summary. A finished source is read from its `session:<sid>` entity (profile, cwd).
  The new session is linked `forked_from` its source with `{seq, level}`, and the user's message is its first prompt.
- **The turn core across the swap** (`TurnEvent::Detach`, `TurnEvent::Reattach { told }`): `Detach` cancels a
  running turn (`CancelTurn`) and cuts it off, so its later `PromptDone`/`PromptFailed` change nothing (they are the
  old process's events: the row is `Detached` and drops them, see "A process's events carry its epoch"); a prompt whose `Sending` had not answered `Prompt` goes back to the queue's front; no turn starts
  while detached, a `Send` queues and a Stop holds the queue. `Reattach` puts `told` ahead of the queue, as
  `TurnCore::resume` does, then starts the next prompt unless the queue is held. The core decides; the rewind only
  sends the two events.

## Revert to here

A revert takes an agent's work back to one of its steps: the files, the decisions and the conversation as one record.

**Switched off.** The hub refuses `history/revert/preview`, `history/revert/apply`, `history/revert/hunk`,
`history/take` and `history/redo` at `method` with the reason (`undo::old_undo_refusal`), as each could write an old
text over a file. No file and no conversation is taken back by them; the user's files stay as they are. An agent's
changes are undone by the review and the undo card (`review/undo`, `undo/start`; [The review of an agent's changes,
and undo](review.md)). A hub with `test-hooks` serves the old methods again when `DRGNX_TEST_OLD_UNDO` is set, for
the tests of this code. The text below says what they do when served. A revert that a crash cut short is still
finished at start-up.

- **The methods** (`history::revert`, user only). `history/revert/preview {session, seq} | {decision}` answers the
  card: the files, the overlaps, the files merged with the user's later edits (`non_overlapping_files`), what the
  revert cannot undo, the level, `needs_message` (the rewind tells the conversation a summary: at Summary level, or
  for steps the cut leaves out, as at a subagent's step; apply then refuses without a message before anything
  changes), `blocked`, the paths left out, the conversation (`restored`, or
  `not-restored` with a label: a finished worker's is "conversation not restored: the agent has finished") and
  `fork` (offered beside Apply for a finished worker or a blocked revert). The preview is kept by the hub's one
  revert owner (`undo::revert`: the plan and the whole card in the revert row), and is taken once on apply. Its lists
  page: `{preview_id, cursor, limit}` reads the next page from the stored card (see "Reply size"). The card ends with the
  revert that uses it, a newer preview of the session, or the session's end.
  `history/revert/apply {preview_id, mode, choices, message}` answers `Applied {op, session, level,
  commit, skipped, conversation, kept_patches, undone}` and broadcasts `history/applied {op, paths, worktree}`.
  Refusals start with their reason: `stale` (the files or the session moved since the preview, or no such
  preview), `blocked`, `needs-message`, `not-revertible` (no checkpoint: older than the history; an agent's call),
  `busy` (a revert of the tree runs).
- **The user's work is never lost.** Each path the checkpoint and the files now differ in is the agent's alone when
  it equals the agent's newest checkpoint (restored from the step's checkpoint), else the user's: a text file whose
  edits do not meet the agent's is merged (`spor::coarse::merge_clean`: base the agent's last version, ours the user's,
  theirs the step's) and the user's edit stays; where they meet it is an overlap, and its choice decides: keep the
  user's (the default, also for a missing choice; listed `edited-later`), take the reverted file, or an edited text.
  A text file the project's streams hold as it is now is decided by the stream instead: `Store::undo_preview` over the
  takes the session caused after the end of the step whose checkpoint is used gives the text with the agent's events
  taken back and everyone else's kept, so an edit the user made between two agent steps (which the agent's later
  checkpoint holds) stays; a hunk where the two meet is an overlap as above.
  `roll-back-mine` writes every path back. Either way the files as they were are kept as a tree under
  `refs/drgnx/undone/<op>` of the shadow repository (`Applied.undone`).
- **The record** is one take of the project's stream, by the user's writer and caused by the revert (it names the
  session and the step `undo`). A revert is the user's act: what the revert is about to write at each path (the
  checkpoint's file, link or nothing, or the merged or edited text) is taken into the stream first as the user's
  events. So the stream holds the files as the revert leaves them, and a later revert of them is decided by the stream
  again. A revert a restart found running in the streams' store is finished at start-up, before the sessions resume
  (`undo::revert::finish_pending`), from the files on.
- **Each file is written by the safe write** (`docs/develop/standards/files.md`), against the text that the revert
  read. A file that another program changed after that is not written: it is kept as it is, the other files are
  finished, the hub's log names the path and the reason, and `history/applied` lists it in `skipped`.

- **What it cannot undo** (`timeline::effects::of(front, target)` → `RevertEffects`, labelled `computed`), each from a
  hub record after the step began, listed first on the card: the session's commits a remote already has (remote
  tracking refs that contain them, read in the trusted store), messages it sent that their recipient has `read` or
  `acted` on, its decisions after the step that another decision depends on (`decisions/effects`' computed
  dependents), the tasks it filed and the settings it changed (txs of the session; a setting through
  `mcp:settings_change`), its commits already merged into its job's `job/<job>` branch, what the steps after it spent
  (cost by unit and tokens), and its jobs that run or wait, each once, from the job layer's view of the job store
  (`exec::Live::places`; no reading of its own): `ID (queued)` while the store holds it unplaced, `ID (on RUNNER)`, or
  `ID (here)`.
- **When it must become a fork** (`timeline::effects::blocked(front, dependents, sid)` → `[Blocked {decision, commit,
  session, branch}]`): a dependent commit of another session that the integration branch already holds (`git
  merge-base --is-ancestor` in the commit's trusted store; the branch is the session's `job/<job>`, or for a session
  with no job the branch its repository's `HEAD` names). The session's own dependents never block: the revert takes
  them too.
- **Writing into an agent's tree** (`history::tree`, `timeline::snapshot`). `tree::restorable(rel, extra)` refuses
  the lock's `NEVER_RESTORED` (`PROTECTED_RO`: `.claude`, `.codex`, `.gemini`, `.envrc`, `.git/hooks`,
  `mise.toml`; the same list a runner's returned patch is refused by) at any depth, any `.git` component, and the
  secret files a snapshot leaves out (`snapshot::excludes`, with the settings' extra paths), component by component
  (case-folded on macOS). `snapshot::restore_into(root, source, target, tree, only, extra)` makes a tree equal to a
  checkpoint: what it holds now is written as a tree into the source's shadow repository, `snapshot::changed`
  (`diff-tree -r -z --raw`, both sides' git modes) lists what differs, and each path is written by mode through
  `eitri`: `100644`/`100755` with `write_regular` and the mode, `120000` with `symlink_beneath` (the target as
  bytes), a path the checkpoint lacks with `remove_beneath`; a gitlink (`160000`) and a refused path are skipped and
  listed. Nothing is chmodded through a path. `snapshot::tree_at(root, worktree, sid, seq)` is the nearest snapshot
  at or below a step.
- **The forward commit** (`tree::commit_in_sandbox(front, sid, cwd, paths, subject)`), as `git commit --only` but
  quiet about a path neither side has (a deletion committed before a crash, a file never added): HEAD is read into
  the commit's own index (`GIT_INDEX_FILE=.git/drgnx-commit-index`), the paths updated there (`update-index --add
  --remove`), the index compared with HEAD (`diff-index --cached --quiet`: equal is nothing to commit), committed
  (`commit --no-verify`, `core.hooksPath=/dev/null`, no signing), and the same paths updated in the worktree's own
  index; what the agent staged besides them stays staged. In a folder a sandboxed agent worked in
  (`RunGit::is_touched`) each run is a Gleipnir one-shot of the session's worktree shape
  (`launch::worktree_launch`: the folder writable, the protected paths and the git folder's hooks and config
  read-only, the provider's relay only), and the placeholders that launch made to pin absent protected files
  (`.envrc`, `mise.toml`) are removed when it ends (`sandbox::remove_stubs_since`: only the ones after the mark it
  took, so the session's own stubs stay bound); elsewhere with plain git. The commit is read from the ref files after
  (`snapshot::head_of`), since the sandboxed run keeps no stdout; nothing to commit is `Ok(None)`, so a retry after a
  crash is quiet. A failure is reported and the files stand; in a linked worktree the sandboxed commit cannot reach
  the common folder and fails.
- **The order** (`history::revert_core`, pure): after the shell's check, `Quiet` (the session detached from its
  turn core, its jobs stopped), `Rescan` (a record new since the preview is `stale`), `Record` (the history record and
  the pending record: durable from here), `Files` (each path announced to the origin core as the hub's write before
  it is written: the checkpoint's blob, or the blob of the merged or edited text hashed as the watcher hashes what it
  reads, so the watcher's event about it is no outside edit), `Graph`, `Conversation` (a finished worker has
  none: said once, and skipped), `Commit`, `Clear`, then `history/applied` and the manager told: a worker's manager
  (its row's `parent`) gets a message from the hub naming the worker, the step, the conversation and the commit. A
  failure before
  `Record` reattaches the session and refuses; a conversation that cannot be restored is said and the commit follows;
  a failed commit is reported and the record cleared. A crash forgets the revert; the next start finishes it from the
  pending record (`Files` on, each step idempotent). A message or a Stop sent meanwhile is the turn core's (queued or
  held until the reattach); the cancelled turn's answer changes nothing; a runner's patch returned meanwhile is kept
  on its job, never applied: the returned-patch path asks `history::revert::patch_returned(b, front, sid, job)` first (on the take-back's blocking thread),
  which is true while the session's revert runs, and the job is listed in `Applied.kept_patches`. Every order of these
  is tested with skuld, composed with the turn and origin cores; the steps on a live session of the mock agent, a
  hub stopped after a step and a second one finishing, are tested with a park hook (test builds only).
- **A fork's tree** (`tree::fork_tree(front, source, new_sid)`): `RunGit::task_worktree(repo, "fork-<sid8>", new_sid,
  base)`, where `repo` is the worktree's recorded repository (`worktree_base`) or the source's own untouched folder,
  and `base` the step's head when that commit verifies there (a snapshot task's branch, named by its `.git/HEAD`, is
  brought into the repository through its bundle first, `RunGit::import`: verified, fsck'd, written
  compare-and-swap), else the worktree's recorded `base_commit`; the
  checkpoint (`step.snapshot`, else `tree_at`) is then written over it with `restore_into` and the folder marked
  touched.

## Fork from here

A fork starts a second agent from one of a session's steps, in its own tree, while the source runs on
(`history::branches`, user only, a direct act of the user's: no task, no job, no `job/propose`, no approval card, no
budget chain; the forecast line the user saw is the editor's).

- **`history/fork {session, seq, message, profile?}`** answers `Forked {id, branch, source_branch, path, level}`. In
  order: the tree (`tree::fork_tree`, above), then the fork's history branch, then the conversation
  (`rewind::fork_conversation` with the new session id the tree was named for, told the user's `message`, which is
  required). The branch is named for the fork's tree (`wt/<id>`), so the tree's later changes land on it; it holds
  the source tree's documents as they were at the step: `History::fork` at the record the step anchors
  (`step.history_op`), else the newest record the session caused by the step's end. A step whose record holds none of
  the source's documents (the history has none of its files yet) starts the branch from its base. Either way there
  is one `fork` record. The project's history is opened on a blocking thread (`branches::trees`: its sqlite store,
  which a busy disk can stall for seconds, never on an async worker; a test-hooks hub with
  `RATATOSKR_TEST_HISTORY_OFF_RUNTIME` refuses it there). A conversation that cannot start removes the tree again and
  freezes the branch. A Codex fork
  marks its new tree untrusted, as every Codex launch marks its folder (`projects."<cwd>".trust_level`).
- **`history/fork/drop {id}`** (a session linked `forked_from` another): its agent stopped, its tree removed (only a
  tree the hub made for this fork, `fork-<sid8>`: `git worktree remove --force` and `worktree prune` in the trusted
  repository the fork was made from, never git in the tree, then what is left with `remove_dir_all`, which follows no
  link), its history branch frozen. The branch is kept for compare and expires 90 days later as a frozen worktree does
  (`History::expire`); its git branch stays.
- **`history/compare {worktree, a, b}`** (two branch names, from `Forked`, of the worktree's repository): the hunks B has that A does not, per file, each
  with who wrote B's text (the peer's author), the record and the session and step that record names
  (`History::compare`). A branch that the repository has no history of is `no such branch`.
- **`history/take {from, worktree, hunks}`**: whole hunks of branch FROM (a hunk's `theirs_start`/`theirs_end` from
  compare) into the worktree's branch as the user's new text, one `merge` record whose provenance is the source
  element ids (`History::take`; part of a hunk is refused and nothing changes), then the files written through
  `eitri`, each announced to the origin core first. A file whose disk differs from what its history holds is refused
  (`stale`), so the user's unsaved or unrecorded work is never overwritten; a protected path is refused.
- **`history/redo {session, op}`**: the revert OP put back. Each path the revert changed (the step's checkpoint
  against `refs/drgnx/undone/<op>`) goes back to the files as the revert found them when the user has not touched it
  since, is merged with the user's later edit where they do not meet (`merge3`: base the checkpoint's, ours the
  user's, theirs the undone), and is left, listed `edited-later`, where they meet. One `redo` record naming the
  revert, by the user's peer and holding what the redo writes as the user's operations on the documents (as a
  revert's record does), one forward commit (`tree::commit_in_sandbox`), `history/applied`, and the agent told by a message from the
  hub: its conversation is not restored.
- The methods are tested on live sessions of the mock agent in a real repository: an agent's writes recorded as the
  session handler records them (`Hub::on_agent_write`), stamped at the steps' own times.

## One hunk of a record

What Reject on one agent hunk calls, a worktree agent's or a paired chat's (whose writes land in the user's buffers,
as the peer `agent:<session>` on the user's branch). Both user only; `streams/views.rs` over the take's hunks (`spor::Store::take_hunks`).
`history/revert/hunk` is switched off for now ("Revert to here", above); `history/op/hunks` is served.

- **`history/op/hunks {worktree, op? | session?}`**: the hunks of record OP, or of every `edits` record of SESSION's
  agent on the worktree's branch, each `{op, path, index, start_line, end_line, text, deleted, state, undone_by}`:
  lines 1-based in the text now, `text` the record's text still there, `deleted` what it removed, `state` `live`,
  `partly-undone` or `undone`, and `undone_by` the records that took its text away or put back what it deleted, each
  with its author (the user's `C-/` of an agent's write is `{"kind": "user"}`: "undone by you"). Settling typing is
  written into its records first.
- **`history/revert/hunk {worktree, op, path, hunk}`**: hunk HUNK of record OP reverted as the user's operations,
  keeping what the user typed since. `state`:
  - `applied`: no editor buffer tracks the file, so the hub applied it, wrote one `revert` record (parent OP, OP's
    cause) and the file through `eitri`, announced to the origin core first, then `history/applied`. A file whose
    disk differs from its history is refused (`stale`), as `history/take` is.
  - `in-buffer`: an editor buffer tracks the file, so the hub changes nothing (it never writes behind an open buffer)
    and answers `buffer_id`, `version` (the SHA-256 of the text the edits apply to)
    and `edits` (the changes, in order, with the origin `revert:<op>`). The editor applies them when its
    buffer hashes to `version`; its journal then records them as the user's events in one take naming OP.
  - `conflict`: the text the hunk deleted has no place to go back to (a neighbour it sat between is gone, or other
    text now sits beside it outside the agent's own text): `conflict {start_line, end_line, users, reverted}`,
    nothing changed.
  - `undone`: nothing to do; `undone_by` names who did.

## The store

The front serves the store (`work.db`, at `norn::store::SCHEMA`) itself: `graph/*` (reads and walks, history, revert, excise, grants,
proposed txs, read-only SQL, export, import, backup, settings, the personal-notes opt-ins) and `tasks/*` (the tracker
for the editor), all class `user`. `cards/settle` of an `access` card makes a grant (or refuses) and of a `close`
card closes the task (or rejects), in the settle's tx. `mcp/session` takes the session's `profile` and its tool sets (`tools: {tracker}`), and
the session socket lists 21 tools, or 16 without the tracker tools (the task's setting first, then the profile's, else
on). Each method's shape: [store.md](store.md#the-stores-methods-task-15b).

## Settings history

The front also records the history of your settings (unified settings design §12; the code is
`crates/hub/norn/src/write/options.rs`, served from `stjorn/src/graph.rs`). The settings files stay the
truth: the hub never writes one, and nothing it records applies a value.

- **`settings/record {changes: [{id, value, file, line?}], tool, req, reverts?}` → `{tx}`** (user class). The editor sends it after each write of a settings file, and after it reads
  a file another program changed. One call is one transaction of the editor's (`user`), whatever it holds:
  - `id` is an option id (`option:global:<var>`, `option:private/<project>:…`, `option:shared/<project>:…`;
    [store.md](store.md#settings-history-and-grants-urdr-task-10b)); a malformed one is `invalid-params` at
    `changes[N].id`;
  - `value` is the value as JSON, or `null` when the setting was removed (its entity's `data` then has no `value`);
    `file` and `line` say where it is. A value that looks like a secret (`runstav::secrets::looks_like_secret`, the
    rules of `test/fixtures/secret-cases.json`) is never stored: its version has no `value` and `redacted: true`, so
    the history shows that the setting changed, never the secret;
  - `tool` is the tx's tool and tells the doors apart: `ui:settings` (Settings), `migrate:settings` (the move from the old files), `default:settings` (a shipped default saved), `file:<name>` (a change drgnx did
    not make: a hand edit, a pull, another program); anything else is
    `invalid-params`;
  - `req` keys the call (a hash of the file's stamp): a repeat answers the first `{tx}` and writes nothing. It is
    kept as `settings <req>`, apart from the user's other keyed writes;
  - `reverts` names the tx an undo takes back (it must exist);
  - the tx's `project` is the ids' project: every id of one call names the same project (global ids and `root-`
    folders: none), which the store must know; otherwise the call is `invalid-params` and writes nothing.
- **A repository's `.drgnx/settings.toml`** comes in through `graph/put-parsed` instead, as a `file` source of the
  scan (`scan:<root>`, class `system`, tool `scan`): its shared settings become parsed entities of the repository's
  project. A global or private id there, an option of any other file, or `data` beyond `value`, `file` and `line`
  refuses the source. Workspace trust still decides what the file's values do.

### Agents change settings

The tools `work op=setting` and `work op=setting_change` (`crates/hub/norn/src/tools/settings.rs`; design §13) are every
agent's. The hub never writes a settings file: it asks the editor, through two events to the subscribers (every
subscriber is a user's connection; none is no editor; `crates/hub/kall/src/editors.rs`), and the editor
answers with two methods.

- **`work op=setting_change {scope, name, value, reason}`**: `scope` is `global`, `private` or `shared`; the id is
  `option:global:<name>` or the session's project's `option:private/<project>:<name>` / `option:shared/…`
  (`norn::options::option_id`: a plain variable, never a dir or mode section). The checks, in order: `value` read as
  one JSON value (data, never evaluated; a refusal names `value`), and, for one of the hub's own settings, decoded by
  that setting's decoder (`Hub::check_value`: the refusal says where in the value), a secret in the value or the reason refused, the tool's own
  deny-list check (`norn::options::deny`), then the store's rule for kind `option` (`norn::options::may_write`:
  outside agents never; an active `options` grant of the scope whose `names` match; the deny-list again). Under a
  grant the change is a **proposed** tx of the agent's (tool `mcp:settings_change`, the reason as its `note`), the
  store's guard checking it once more, then the event (to one editor, the first subscribed) **`settings/proposed {tx, scope, name, value, root, agent,
  reason}`** (`root`: the session's folder); the tool waits up to 5 s for **`settings/confirm {tx, ok, error?}`** →
  `{state: accepted | reverted | blocked}` (user class; only a proposed tx of `mcp:settings_change`): `ok` accepts
  the tx, else it is reverted (`blocked`, nothing written, when a later change of the setting came first). The agent
  gets a message either way and its answer is `{changed: TX}`, `{refused: TX, error}`, or `{pending: TX}` (no editor,
  or no answer in time). Without a grant: an `access` card whose `data.setting` holds the request and whose choices
  are `once`, `session` and `refuse` (an open card of the same session and change is the same card); the tool answers
  `{card: N}`.
- **The card** (`cards/settle`, `stjorn/src/graph.rs`): `once` and `session` (the user's only: the backend's
  connection only refuses) check the request again and make, in the settle's tx, an `options` grant of the card's one
  setting for its session (`session`: a day; `once`: 60 s, revoked as soon as the change is proposed, and bound to the
  card: it covers only the tx whose request key is `settings-card:CARD`, the hub's proposal of the card's value, so
  the agent's own next `work op=setting_change` gets a card of its own); then the change is proposed as above without
  waiting (the editor that settled the card answers it). A name holding `*` is refused
  (a grant would read it as a glob).
- **`work op=setting {scope, names?}`**: an `options` grant of the scope or a `read` grant covering it (`*`; its own
  project for `private` and `shared`; `norn::options::may_read`). The event **`settings/explain {req, scope, names?,
  root?}`**, and the editor's **`settings/explained {req, settings: [object]}`** → `true` when the tool still waits
  (2 s). Without an editor the hub's own runtime settings (`settings.toml`, the shipped defaults, the global overrides)
  with `complete: false` and `note`. A string that looks like a secret is `[redacted]` in either answer.
- `graph/grants` makes options grants: `access: "options"`, `what` `options:global` or `options:project`, `names?`
  (1 to 64 globs, `*` only); a grant's view carries its `names`.

## Records 2

What crosses the socket is JSON shaped by the record schemas of `runstav`; no side prints host-language data to a peer.

- A `Snapshot` is a session record (`status`, `via`, `mode` are strings of closed lists), an `Entry` is a transcript
  record (its `text` joined by the hub).
- `agents/list` answers `{sessions: [Snapshot]}`, `agents/get` `{session, entries, seq}` (the cell answers it: a session whose process is gone, by an exit, a close, or a
  stop or kill before its cell leaves the table, answers its snapshot with `exit`, `closed` or `ended` and no entries;
  `no session` only for a session the hub does not hold); the events `agent`
  `{id, seq, session}` (a session's last one carries `ended: {reason, why?}`: `user-stop`, `user-kill`, `lock-broken`,
  `agent-exit`, `resume-failed`, `profile-gone` or `unreadable`) and `agent-entries` `{id, seq, entries: [[index, Entry]]}`.
- `events` and `events/since` rows carry `data` as an object (the store's column, parsed), or no `data`.
- The editor's mirror decodes the records into typed values, and a record that does not decode (an unknown type, a
  wrong shape) is skipped with one message.
- `env/set` takes `{env: [{name, value}]}` only (see the method table).

## The registry (protocol v1)

Every method of the hub protocol is one Rust definition in `crates/hub/runstav/src/methods/` (`hub.rs`,
`gateway.rs`, `agents.rs`, `jobs.rs`, `coord.rs`, `mcp.rs`): its name, the classes that may call it, its params type, its result
type, whether it writes work.db, the `Params` variant its params decode to (`variant`; one per method, and every
method's is served: [Every method is the hub's](#every-method-is-the-hubs)), and a line of doc. `runstav::registry::registry()` lists them sorted by name and
`find(NAME)` looks one up. Each method's `decode` is the typed decode the dispatcher runs: a value that does not fit
is `invalid-params` with its `path` (a missing key is named too: `{}` for `job/stop` is refused at `id`), and unknown
keys are dropped and listed in `ignored`. Its `check_result` decodes a result into the result type and encodes it
again: strict, so a key the registry does not know is an error with its path, and a `null` where a list belongs comes
out `[]` (A-17). `PROTO` is 1, `PROTO_MIN` 1, `RECORDS` 2 and `SCHEMA` 6.

The registry in code is the one source, and no copy of it is kept in git. `drgnx methods --json` prints
`{proto, proto_min, records, schema, methods: [{name, classes, writes, doc, params, result}], events: [{name, doc, data}]}`
(`registry::methods_json_text()`; each schema JSON Schema 2020-12 with the named types under `$defs`, keys sorted), and
`drgnx methods --markdown` prints the table of methods (`registry::markdown_table()`): its class column, its params
and result and its `writes` flag. The conformance runner reads the registry from the code too. In the table
`{a: T, b?: T}` is an object with `a` required and `b` optional (absent or `null`), `[T]` a list, `A | B` either, and
a capitalised name a named type (below) or, in results, a record (`JobSummary`, `Snapshot`, `Entry`, `EventRow`,
`HubStatus`, `HelloReply`: their fields are in `drgnx methods --json`). A params schema never holds an unconstrained value (`any`); a
result may (a transcript entry's ACP fields, a job's tasks).

The `notebook/*` methods and the events they come with (`notebook-tail`, `notebook-status`, `notebook-input-request`) are described in `notebooks.md`. The hub refuses them all now (`no-method`): drgnx offers no notebook.

The table of methods: `drgnx methods --markdown`.

The Changes view's rows are the kit's (`view/changes.rs`, built per display class): a task is a section header with its file count, the agent's mark and name and a running status dot with its word; a file is a tree row (`+N −M`) that opens it; a hunk is a diff block (`c:hunk:T:F:H/0` head with Open, Comment and Revert, `/h0` the `@@` row, `/h0/0` the reason in the agent's words or "no reason recorded"), every row carrying `drgnx-hunk`.

### Classes

A connection's class is what it proved. `test/conformance/class-matrix.json` is a hand-written copy of every
method's classes (a test checks that it and the registry agree; the conformance row `class/matrix` calls every
method from every class).

| Class | Who | What proves it |
|---|---|---|
| `user` | the editor, the CLI | a `hello` whose `proof` is HMAC-SHA256 with the cap of `"drgnx-hub client " + hub nonce + " " + nonce`: it read the cap file beside the socket |
| `agent` | a sandboxed job agent and the servers the hub starts for it | the socket it came in on (the session's own): its session is bound to the connection |
| `service` | outside agents' coordination bridges, probes, anything without a proof | nothing (the default) |

| Classes | Methods |
|---|---|
| user, agent, service | `hello`, `ping`, `status`, `coord/notify` (users too: SB-T12-4), `agents/list`, `spend` |
| user | `browser/check`, `restart`, `shutdown`, `subscribe`, `events/since`, `env/set`, `config/settings`, `config/settings-confirm`, `config/style`, `config/changed`, `gateway/register`, `gateway/unregister`, `gateway/keys`, `gateway/set-budget`, `gateway/editor-token`, `gateway/keys-held`, `agents/{start,get,send,stop,kill,permission,do}`, `job/{propose,start-task,reassign,block,unblock,order,approve,stop,resume,card,reply,dismiss,status}`, the editor's writes `cards/settle`, `messages/{send,mark}`, `events/add`, `review/mark`, the seam's `coord/{job-create,job-set,task-status,leases,decide,agent,card-create,card-set,held,prune}`, and `mcp/{session,session-close,search-attach}` |
| service | `mcp/attach` (an outside agent's bridge: [Sessions and their sockets](#sessions-and-their-sockets)) |

Everything that answers, approves, starts, stops, configures or reads a transcript is `user` only. What the other
classes see of the shared methods: `agents/list` gives a `service` the `{id, name, job, task}` of every session and an
`agent` the same of its own job's; `spend` of an `agent` is its own job's. The methods that write work.db (`writes`,
refused with `schema` while the hub is read-only) are
`agents/{start,send,stop,kill,permission,do}`, every `job/…` but `job/status`, and the front's writes (the editor's
five and the seam's ten `coord/…`, all but `coord/notify`).

### Types

The named input types (`crates/hub/runstav/src/types.rs`): each validates as it decodes, and a value that does
not fit is refused with its path, never rewritten. Lengths count characters, as JSON Schema's `maxLength` does; each
type's schema carries the same `pattern` and `maxLength`.

| Type | Rule |
|---|---|
| `Id` | `^[A-Za-z0-9][A-Za-z0-9._:+-]*$`, at most 128 |
| `AbsPath` | `^/[^/:\0]*(/[^\0]*)?$`, at most 4096: absolute, no NUL, and no `:` in the first component, so a TRAMP name (`/ssh:host:/x`) is refused |
| `PlanId` | `plan:` and a name, no control characters, at most 4352 (the scan's plan entity id) |
| `PlanRef` | an `AbsPath` (the plan's file, imported first) or a `PlanId`: anything else, a TRAMP name included, is refused |
| `EnvName` | `^[A-Za-z_][A-Za-z0-9_]*$`, at most 128 |
| `Prompt` | at most 1 MiB (1048576 characters) |
| `Text` | at most 64 KiB (65536 characters) |
| `Nonce` | `^[0-9a-f]{32}$` |
| `Hex64` | `^[0-9a-f]{64}$` |
| `TaskRef` | no control characters, 1 to 512 |
| `AgentName` | no control characters, at most 256 |
| `SessionId` | `^[A-Za-z0-9_-]+$`, at most 64: a session directory's name (`mcp/session`) |
| `AgentKind` | `^[a-z0-9][a-z0-9_-]*$`, at most 32: an outside agent's kind (`mcp/attach`) |
| `CardAction` | `^[a-z][a-z-]*$`, at most 32 |
| `RequestId` | a natural number, or a string of at most 128 |
| `Usd` | a number in 0..=1000000 |
| `Delta` | an integer in -1000..=1000 (`job/order`) |
| `StringOrNumber` | a string of at most 4096, or a number (`job/card`'s `arg`) |
| `Status` | a job's, task's or card's state: `^[a-z][a-z-]*$`, at most 32 |
| `JsonObject` | a JSON object of at most 64 KiB (65536 bytes as JSON): a stored `data` |
| `ProviderKeys` | an object `Id` → key, at most 32 keys of at most 4096 each; kept secret (no `Debug`), never serialised: it goes to the gateway's memory |
| `Bounded<T, MAX>` | a string or list of at most MAX: every bound of the contract (`env/set`'s list: 16, a value 32768; a chain: 16 steps of `[provider, model-or-null]`; a profile: 128) |

`env/set`'s value for `PATH`, `MANPATH` and `INFOPATH` must be a `:`-separated list of absolute directories (no
empty, relative, `~` or remote entry; SB-T12-7): another is refused at `env[N].value`. Whether each directory exists
is the backend's check.

### Event types

`runstav::events::events()` (`src/events.rs`), each with the type of its `data`, decoded and encoded again as a
result is (`event(NAME).check`):

| Event | From | Data |
|---|---|---|
| `agent` | sessions | `{id, seq, session: Snapshot}` |
| `agent-entries` | sessions | `{id, seq, entries: [[index, Entry]]}` |
| `agents-attention` | sessions (derived from their snapshots: `agents::attention`) | `{at_work, items: [{kind: "permission", session, id, text, job}]}`: how many sessions run a turn or wait on a permission, and one item per pending permission with the text the editor shows; sent to every subscriber when either changes (not per chunk), and to a connection that subscribes while one is non-empty |
| `events` | the event log (the front's writer: [Events](#events)) | `{since, last, events: [{id, at, agent, job, task, kind, summary, data?}]}` |
| `lease-released` | no one now (in the registry for clients that read it) | `{task, agent, job}` |
| `fallback` | the gateway (the front), jobs (the backend) | `{agent, from, to, why}`, from a job with `job` and `task` too |
| `card` | jobs | `{id, job, task, kind, title}` |
| `job` | jobs | `{id, status}`: its status, tasks or open cards changed; `status` is the job's status then |
| `budget` | the gateway | `{job, spent, budget}` |
| `request` | the gateway | `{job, task, agent, provider, model, status, input, output, cost}` |
| `gateway/need-keys` | the gateway | `{providers: [Id]}`: a request needed these providers' keys, which the hub does not hold (at most once a minute each; a subscriber that connects later gets the pending ones after its `subscribe` answer) |
| `gateway/keys-changed` | the gateway | `{providers: [Id]}`: the ids whose key the hub holds, sent when that set changes (`gateway/keys`, a registration's `keys`); never a key ([The editor's token](#the-editors-token)) |
| `challenge` | the front, on accept | `{nonce}` |
| `notice` | the front | tidindi's `Notice`: `{source, level, key?, life, title?, text, command?, actions?: [{id, label?}], clear?}` |
| `settings/proposed` | the front (`work op=setting_change`) | `{tx, scope, name, value, root?, agent, reason}`: the editor checks it, writes the file, answers `settings/confirm` ([Agents change settings](#agents-change-settings)) |
| `settings/explain` | the front (`work op=setting`) | `{req, scope, names?, root?}`: the editor answers `settings/explained` with the same `req` |
| `ui-call` | the front (`work op=ui_call`) | `{req, agent, grants, command, args}`: an agent's call of the UI's agent API (`ui.panes`, `ui.read`, `ui.commands`, `ui.run`, `ui.subscribe`, `ui.poll`, `ui.unsubscribe`; [the agent API](ui.md)); after the matrix's `ui.read` or `ui.run` row allowed it, it goes to the session's editor ([the list of agents](agents-panel.md), "An agent's call to the editor"; none: the tool says no editor is attached), which answers `ui/answered` with the same `req`; only that connection's answer counts |
| `agent-step` | sessions (the front) | `{session, step: Step}`: a step opened or closed, with its class, the hub's stamps and its anchors; a tool step names its tool call (`call`, the transcript tool entry's `id`), which the editor files the step's hook rows under |
| `exec-done` | jobs (the front) | `{id, session?, status, exit?, summary: {exit?, failing, lines, log}}` |
| `exec-progress` | jobs (the front) | `{id, file, plan}` or `{id, file, step}`: a `--progress` job's plan or step file changed ([Jobs](#jobs-exec), "Progress") |
| `agent-presence` | the presence model (to the connections that asked) | `{file, rel?, repo?, entries: [{session, file, mode, line?, line_end?, col?, source, step, at, live?, tool_call?}]}`: who is in the file now (running tool calls included), at most once per file per 100 ms ("The presence model") |
| `agent-buffer` | the buffer views (to the view's connection only) | `{view, version, base, doc_version?, approximate?, agents: [{session, ordinal?, handle?, mode, line?, line_end?, col?, source, live?, projected?, step_title?, plan_entry?}], gutter: [{session, kind, start, end, projected?, help}]}`: a watched buffer's frame, at most once per view per 50 ms ("The buffer view") |
| `agent-follow` | the follow feed (to the view's connection only) | `{view, session, file?, worktree, line?, col?, mode: listed \| read \| pending \| write \| edit, step_title?, plan_entry?, why_source: plan_entry \| step_title, changed?}`: where the followed session is now, at most once per 200 ms ("The follow feed") |
| `supervisor` | the supervisor | `{rule, session?, exec?, task?, card?, text}` |
| `mirror-state` | records (the mirrors' worker, `records/resolve`, `records/release`, `records/saved`) | `{path, state: rendering \| clean \| applying \| held \| detached, reason?}`: a mirror moved, one per move; `reason` says why a held one waits (`agent-wrote`, `parse`, `piece-conflict`, `looks-like-checkout`, `needs-confirm`, `read-only`, `blocked`); the file is never committed |
| `records-notice` | records | `{root, files, backup?}`: a project's record files were adopted (once per file); none is rewritten before |
| `agent-wheel` | sessions | `{id, state: held \| free}`: the user's hold on a session's wheel; `held` once the turn the take stopped has ended and its step snapshot is taken (coordination.md, "Take the wheel") |
| `wheel-save` | sessions (a give) | `{req, id, worktree}`: the editor saves its buffers in the session's worktree and answers `agents/wheel/saved {req, unsaved}` |
| `pair-apply` | the pair door (to the editor that has the file) | `{write, session, ordinal, file, version?, floor?, edits: [{kind: replace, old, new} \| {kind: lines, line, delete, text}], ttl_ms}`: applied whole or refused whole, answered by `pair/answer` ([Pair mode](#pair-mode)) |
| `pair-read` | the pair door | `{req, file}`: the editor answers `pair/read-answer` with the buffer's text and version |
| `pair-reconcile` | the pair door | `{write, file}`: no answer in `ttl_ms` plus a margin; the editor answers `pair/answer` from what it applied |
| `pair-drop` | the pair door (to each editor holding the session's writes) | `{session, reason: pair-off \| held \| never}`: drop the session's queued writes, each answered `dropped` with the reason |

The hub sends every event it lists but one: `lease-released` is in the registry for the clients that read it, and
nothing sends it now (`runstav/src/events.rs`). `card` is sent (`holl/src/coord.rs`, `stjorn/src/matrix_gate.rs`).

## Pair mode

A chat in a project edits your checkout only through the hub's door (`einherjar/src/pair/`; user guide:
[pair-mode.md](../guide/pair-mode.md); per agent: [pair-routing.md](pair-routing.md)). The sandbox still binds the
checkout read-only for it.

- **Its tools.** Every chat in a project gets `read_file {path}`, `edit_file {path, old, new}` and `write_file {path,
  content}` on its `mcp.sock` (`verk::pair`, through `Hub::pair_read` / `Hub::pair_write`); a Claude chat also
  starts with `disallowedTools` = `Edit`, `Write`, `MultiEdit`, `NotebookEdit` (`lock::LaunchPlan::with_project_chat`;
  its `Read` stays). A chat's ACP `fs/read_text_file` and `fs/write_text_file` inside the project go to the same door,
  on a task of their own so the session's reader loop never waits on an editor; every other session keeps the fence.
  The door never writes the disk behind an open file. An `fs/write_text_file` that does not go to the door writes the
  disk also when an editor has the file open, and the editor takes the new text; it is refused, with the reason, when
  the editor's journal holds text of that file that is not saved (or the hub cannot tell).
- **The gates.** `pair::gate`: `chat.project-edit` decides (never: refused; ask: the Pair toggle is the user's;
  allow: paired from the start), never the chat's `code.edit`; `chat.project-read` too; an absolute path inside the
  checkout, links resolved, never `.git/`, the protected agent-config paths, a CI or build file or a credential file.
  `pair::read_gate` (every hub-served read): `chat.project-read`, inside the checkout, never a credential file.
  Before it, each read of a file's text for an agent (`read_file`, `fs/read_text_file`, of a project chat and of every
  other session) asks `norn::deny::why_private`: a file with the name of a secret, or of the user's deny list, is
  refused, also through a link. It is the rule of `files/private`, without git. While the deny list cannot be read,
  nothing is read.
- **Many names of one question** (a list of files, an index pass, a scan) ask `norn::deny::Sieve` first. It reads a
  folder once for the question and says only "the check allows this path", for a plain file whose name no entry of the
  list means; for all else the reader asks the check. A file that becomes a link after the folder was read is still
  named, and its text is not read: each read of the search follows no link.
- **A second name** (a hard link) of a listed file is denied by the check: a file with more than one name is compared by
  device and inode with the listed files, which a question finds once. A sieve for text looks before the file is opened,
  so a program that can write the folder can put a second name there in between.
- **A write** goes to the editor as `pair-apply` with a relative `ttl_ms` (2000) the editor counts from its arrival.
  `edit_file` travels as it is (the editor needs one match at apply time); `write_file` of an existing file needs a
  read the editor served to that session (`read_file`, `fs/read_text_file`), and is diffed into line hunks against it
  at its version; a new file needs none. One file's writes go one at a time, in order (`pair::writes::FileQueue`).
- **The verdict is the editor's** (`pair/answer {write, result: applied | refused | dropped, version?, reason?, lines?,
  saved?, not_saved?}`), from the connection the write went to. At `ttl_ms` plus a second with no answer the hub sends
  `pair-reconcile`, which the editor answers from what it applied; the hub's timer never refuses. An editor that goes
  away leaves a write in flight unknown ("read it with read_file to see"), never refused.
- **Refusals** that need a re-read name `read_file`. Two refusals of one file within 60 s add "wait for the user or ask
  them", and the session's snapshot carries `waiting {file, lines?}` until a write of that file applies.
- **The open set** (`pair::open_set`): the editor tells the hub which files it has open, `pair/open {file, kind:
  normal | large | remote}` and `pair/closed {file}`, and sends its full set (`pair/open-set {files: [{file, kind}]}`)
  at its module's setup and on every connection, replacing what the hub held for it. A write and a hub-served read go
  to the editor that has the file in a normal buffer; a large or remote buffer refuses the write; a file open in an
  editor that went away refuses "the editor is away" until an editor opens it again or sends its set; a file no editor
  has is read from the disk and written there (`pair::disk`, next item).
- **The disk path** (`pair::disk`): a write of a file open nowhere lands only when the file's content hash (of its
  canonical text: no BOM, LF) equals the last read the hub served that session ("changed since you read it; read it
  with read_file"; never read: "you have not read it yet"), or, for a whole-file write, when the file does not exist.
  It is atomic: a temporary file in the same folder, made beneath the checkout without following a link, takes the old
  file's mode, owner (when the hub may set it), ACLs, extended attributes and SELinux context, keeps its BOM and CRLF
  line ends, is synced, and is renamed over the file (a hard link is broken on purpose). The gate resolved a link to its
  target inside the checkout, which is written; a link that names nothing is refused. Missing parent folders are made
  only after every check passed and removed again if the write fails. The project's edit history gets the rename
  (`history::Landing`) with the write and records it as the agent's operations in the same step
  (`TreeHistory::on_agent_write`, the same record an agent's own write gets; see
  [Streams](streams.md#what-replaced-the-edit-history)). The written text is the session's read from then on.
- **The toggle** (`agents/pair {id, on}`, the user's only): on needs `chat.project-edit` not never; off closes the
  door at once: the session's writes not yet sent are refused "pair mode was turned off by the user", each editor
  holding one is sent `pair-drop` (its answers `dropped` are the verdicts), and a note is queued to the agent; nothing
  is cancelled. The snapshot's `paired` (chats in a project only) is the toggle, else the cell's allow.
  `Door::hold` closes the door the same way while the user holds the wheel ("the user holds the wheel"), and
  `Door::recheck` when the matrix makes the session's `chat.project-edit` never (a preset or a cell changed, reason
  `never`): the task `pair::door::follow_matrix` decides every paired session again at each change that may change an
  answer (`coord::Signals::follow_answers`, the bus), so the writes queued in the editor are dropped then, not at the next
  write.
- **Presence**: the door shares the hub's presence model (`work::presence::Live`). A write it sends is the session's
  live entry `pair:WRITE` in `pending` mode on the lines it will change (`edit_lines::of_diff` over the session's served
  read, else the file on disk up to `EDIT_TEXT_MAX`; the file only when `old` is not there once), in place before
  `pair-apply` goes out. Applied, the entry closes into the session's `edit` entry on the lines the new text covers,
  ranked at the session's step in that file (`Presence::step_in`), so it replaces the read before it and a later step
  replaces it; refused, dropped or lost, it goes. The editor's buffer views and `agent-presence` follow; the Work map
  hears it with the session's next step.
- **The editor's side** is the client's buffer model, which answers every pair call on the subscribed connection.
  A `pair-apply` waits until no command runs and no input mode (macro, search) is active. An expired write is answered
  `dropped` (`expired`) before its apply starts; a started one is never dropped. Answers are kept (the last 256) for
  `pair-reconcile` and sent again on the next connection until acknowledged. `pair-read` is answered with the
  buffer's text and its version (the edit history's drain counter; a buffer the history does not track refuses a
  whole-file write).
- **The shift.** While an `agent` snapshot says a chat is paired in a folder, each buffer there keeps the changes of
  every drain, bounded by 4096 drains or back to the hub's `floor` (sent with each `pair-apply`), whichever reaches
  further; a drain that returned `resync` is a gap. An apply moves each `lines` edit's range past the changes since its
  version: a change before it shifts it, one after leaves it, one inside it (or typed at its start) is a conflict and
  the whole write is refused `overlap` with the lines it would change now; a version older than the log or before a
  gap is refused `gap` ("read it with read_file"). An `edit_file` edit must match once in the text. No edit may touch
  the guard zone (the line at the cursor ±1 in every view of the buffer, and the selection): refused `guard` with its
  lines. Nothing falls back to an unshifted apply. The applied answer carries the version after the write.
- **The apply.** A read-only buffer refuses (`read-only`), a file another editor locked refuses (`locked`); a file
  changed on disk is read again first when the buffer has no unsaved edits (origin `external:disk`), else refused
  (`changed-on-disk`). The ranges are replaced last to first as one undo step, with the origin `agent:SESSION#STEP`
  (`pair-apply` carries `step`, the session's current step, 0 before its first). The edit history drains right after
  (the answer's version), so the change reaches the hub as the agent's before a resync could strip its origin. Typing
  after an apply starts its own undo group, and one undo takes the agent's write away as one step.

## The origin of a connection

`holl::origin` reads, when a connection opens, the process at its other end and that process's parents (at most 64,
each with its start time). From these each connection has one of three origins. The parents are walked from the
process up, and the nearest sign counts.

- **A program of an agent**: a parent is the process of an outside agent that attached a bridge (with a project or
  without one; the hub keeps the process, with its start time, after the bridge has gone).
- **A terminal of drgnx**: the terminal keeps who asked `term/open` for it, in its record, and the walk stops at its
  worker. A program of an agent asked: a program of that agent. The editor or the user asked, or a record says
  nothing: another program of the account, never the editor. A debug session's terminal counts as an agent's.
- **A terminal that an agent typed into**: before a program of an agent writes into a terminal (`term/key`, `text`,
  `paste`, `mouse`, `focus`, `config` or `clipboard-reply`), the hub marks the terminal. From then on each program in it
  is judged as that agent's, whoever asked for the terminal, also on connections that are open. The mark is never taken
  back. It is a file of its own beside the terminal's record (`ID.typed`), so a hub that restarts keeps it. The typing
  itself is not refused.
- With neither, a program below another child of the hub (a session, a debug adapter, a language server, the jobs
  service and so its jobs) is a program of an agent.
- **The editor**: the program that runs is `drgnx-editor` of this install, and all parents were read.
- **Another program of the account**: all else, and each case where the system gives no answer.

An agent that attaches later counts from then on, also for the connections that are open, and an origin only gets
stricter. It is a fence, not a lock: a program that leaves its parents (a double fork, a service started through
the system) is another program of the account.

### What a program of an agent may do

Each row of the registry says one word (`runstav::registry::FromProgram`); `test/conformance/class-matrix.json` holds it
too, and `drgnx methods --markdown` prints it. A row with no word is read as `never`, and a test fails for it.

| Word | A program of an agent | Another program of the account | The editor |
|---|---|---|---|
| `free` | yes | yes | yes |
| `as-agent` | yes | yes | yes |
| `asks` | counted | yes | yes |
| `never` | refused or counted | counted | yes |
| `answer` | refused | counted | yes |

`holl::gate` reads the word and the origin for a connection of the class `user`, after the class and before the call
is decoded or forwarded to a service (`dispatch::prelude_judged`). The answers are `cards/settle`, `agents/permission`, `pair/answer`, the two answers about a setting
(`settings/confirm`, `config/settings-confirm`), and those of a job that settle one of its cards (`job/approve`,
`job/card`, `job/reply`, `job/resume`). A `never` method is refused to a program of an
agent when it is `tasks/approve` or `agents/rules/add`, `list`, `remove`, `restore` or `forget`, or when the setting
`agents.programs` is `refuse` and the row names its place in the editor. A row with no place is only counted, and
`test/conformance/no-place.txt` lists these rows: the list only gets shorter. A count is one line of the agent hook's
count file, with the method and no argument; `drgnx agents hook stats` shows the sums. The refusal names the act, the
command with `!` in Claude Code, the place in the editor and, where there is one, the command for the user's own
terminal. In a terminal that an agent typed into, the refusal says so and names the editor or a new terminal.

## Per-session sockets

A sandboxed session's agent reaches drgnx's MCP tools through a directory of its own, `s/SID` beside the hub's socket
(`$XDG_RUNTIME_DIR/drgnx/s/SID`, or the fallback place beside it), which the sandbox may bind as its `:run`
(`/run/drgnx` inside on Linux, its own path on macOS). The hub serves it: `hub.sock` (the hub protocol's agent class),
`mcp.sock` (the coordination tools, hosted in the hub: [Sessions and their sockets](#sessions-and-their-sockets)) and
`gateway.sock` ([Registrations](#registrations)). Each level is private (mode 0700, this user's, never a link), and a
socket's path there must fit 103 bytes. The agent's side, the bridge, is in
[coordination.md](coordination.md#how-an-agent-reaches-the-tools).

## Sessions

The hub holds agent sessions itself (`holl/src/agents/`; agent system part 1, Task 8a). It is each
session's ACP client (`hermod`): `agents/start` takes a profile (settings: `agents.profiles`), starts the
agent, runs `initialize` (with `fs` read and write offered, never `terminal`) and `session/new`, and answers the id
and name. The session is recorded in `runtime.db` (`asession`, migration 5) and in the graph as a `session` entity
(`run_by` its agent, `works_on` its task; a brainstorm's topic note and design document are in its `data`).

- **Module env.** `agents/start` takes `env` (at most 8 `{name, value}`): what the editor's extensions add (none adds one by
  default). Each name must be on the runtime
  setting `agents.start-env-names` and must not be `refused_env_name` (a name with KEY, TOKEN, SECRET, PASSWORD,
  PASSPHRASE or CREDENTIAL in it) nor a provider's `key_env` (as `env/set`), else `invalid-params` at `env[i].name`; the values are added to the launch plan's
  environment last, so they win over the profile's and the lock's. The hub keeps them in the session's notes
  (the `meta` column of its `asession` row in runtime.db, 0600): a session it restarts or resumes gets them again, checked against the settings
  as they are then (a name taken off the list since, or now a provider's `key_env`, is left out and logged). The mirror drops, with one notice, the names the hub would refuse. For hub
  sessions that have a task the mirror raises three task events: `start` when a session is first seen, `turn-start`
  when a turn begins and `turn-end` when it ends. A turn begins when the status becomes `busy` and ends when it stops
  being busy or when its `stop` entry arrives, whichever the mirror sees first: the hub sends a session's state at
  most every 50 ms, so a short turn can go by with no `busy` snapshot. Each turn raises its events once (the mirror
  counts turns per session), a snapshot or entries sent again raise nothing, and a fetched transcript's turns that had
  ended when the editor last heard of the session (within the `entries-count` of the last snapshot it applied) raise
  none. A turn that ended after that raises them once, even when it ended before the fetch's answer and its own events
  were dropped as older than it. The work tracker records a task's commits from `turn-end`.

- **Shapes.** Snapshots and entries are records 2 (`runstav::methods::agents::{Snapshot, Entry}`), unchanged for the
  mirror and the Work space. Message chunks of one message join into one entry (`text`, `length`); a tool call and its
  updates are one `tool` entry; a plan is replaced, not repeated. `agent` and `agent-entries` events come at most
  once per session per 50 ms. `agents/list` for an `agent` or `service` caller is shaped by `shape::result`.
- **Permissions.** A permission request of the agent waits in the snapshot's `permissions` until the user answers it
  with `agents/permission` (an option the agent offered, or none to reject). Only the user's connection answers: no
  peer's or manager's message is approval. The matrix (Task 12) is asked first; a `Never` rejects at once. A request
  the matrix asks about carries its `matrix` card's id: the answer settles the card, settling the card
  (`cards/settle`) answers the request, and the matrix is checked again before the agent goes on. A request without a
  card (the store made none) has the id `r<n>`. Requests of one session share a card only when they show the same
  call: the card's facts hold the SHA-256 of the whole tool call but its id and state (`diff_hash`), and facts that
  cannot be made (a command over 65,536 bytes) are equal to no other facts.
- **Files.** `fs/read_text_file` and `fs/write_text_file` are served inside the session's directory only (symlinks
  resolved first). A brainstorm session may read the project and write only its design document. A write goes through
  `pair::disk::replace` (written and synced beside the file, then renamed; attributes kept).
- **Launch.** A session starts inside Gleipnir (`agents/launch.rs`); only test builds (`test-hooks`) can start one
  unsandboxed.
- **Stop and kill.** `agents/stop` on a running turn cancels it (`session/cancel`), answers the pending permission
  requests cancelled and holds the queue (`paused`); an agent that has not ended the turn after 2 s loses its process
  group. A second Stop of the same turn changes nothing. A Stop that comes before the turn's prompt has reached the
  agent wins: the prompt is not sent, no `session/cancel` goes, and it waits at the front of the held queue. On a
  session with no turn running it ends the session
  (SIGTERM, SIGKILL after 3 s). `agents/kill` ends it at once. The pause after a tool call and the turn's end answer
  the requests still waiting cancelled too.

### Prompts, queue and steer (Task 8b)

`Hub::prompt(sid, text, Origin::{User, Peer(name), Hub})` (`Hub::send` is the user's). Idle, the prompt goes behind
whatever a Stop held back; the user's own prompt then delivers the queue, a peer's or the hub's waits behind the hold
([A session's turn](#a-sessions-turn)); during a turn it is queued, and nothing but Stop cancels:
`:mode interrupt` is `queue`, and `:mode steer` puts the prompt ahead of the ordinary queued ones (a steer into the
running turn needs an adapter request `hermod` does not send yet). A peer's prompt is quoted under a header naming the
peer; its entry carries `origin: "peer:NAME"`. `agents/do`: `deliver-queue` releases the hold and sends the next
prompt; `unqueue` (`item`) removes the waiting prompt with that number; `requeue` (`item`, `text`) replaces it (empty
removes it). The numbers are those of [the list of agents](agents-panel.md)'s `queue`. The
snapshot's `queue` lists the waiting texts and `paused` is true while they are held. `Hub::cancel_after_tool(sid)` is
the pause: the running tool call completes, then the turn is cancelled and the queue held.

A turn ending as cancelled holds the queue, an error does too; an end-of-turn stop delivers the next prompt at once.

### Background work (ACP v2)

An agent that speaks ACP v2 ([hermod](runtime.md#hermod-the-acp-client)) reports what runs independently of its turn:
terminals, tool calls that outlive their turn (a watcher, a workflow) and child sessions. The hub keeps it per session
(`einherjar/src/session/background.rs`) and shows it as `Snapshot.background`:

- `background` is the agent's list, **replaced whole** by each snapshot (v2's rule; a resumed session's first snapshot
  replaces the stale one). **None is "the agent does not report it"** (a v1 agent never does; the panel says
  unknown), `[]` is "nothing runs"; the state `unknown` marks every item `unknown`, never running or done. An item is
  `{kind: terminal|tool_call|subagent, id, description, started_ms, progress?, status: running|pending|paused|unknown,
  end?, can_cancel}`; its description and progress come from its tool call (title, last content line), terminal
  (command, last output line) or child (title). The hub's own jobs (`exec/start` of the session) are items too
  (`terminal`, cancel = Stop Job).
- `background_ended` keeps the last 20 items that left the list, with how they ended (`end: {status:
  completed|failed|stopped, summary?, exit_code?}`: a terminal's exit code and signal, a tool call's final status, a
  child's last stop reason). An item that left with no final status ended without saying how: no `end`.
- A display terminal's output is kept as bytes in order (a chunk may end inside a UTF-8 sequence), the newest 4 MiB
  (a `terminal_update` snapshot replaces what was kept). Output of a child session is not the parent's transcript.
- `agents/background-cancel {id, item}` stops one item: a terminal by `terminal/cancel`, a tool call by
  `tool_call/cancel`, a child by `session/cancel` of its session, one of the hub's jobs by its stop. An item that does
  not (or no longer does) advertise `capabilities.cancel` is refused (`not-allowed`) and nothing is sent; an id that
  is not listed (or names two items) is `invalid-params`. The turn's Stop is unchanged and leaves background work
  running.
- Whole-message upserts (`Event::Replace`) replace the entry's text; the user message v2 reports back is the turn's
  own entry. `Snapshot.proto` says which ACP version the agent speaks, and `Snapshot.v2_fallback` why a profile that
  asked for v2 got v1: `rejected: …` (the agent answered the v2 `initialize` with an error and was asked again as v1)
  or `exited: …` (it exited there and was started once more as v1; a second exit refuses the start). The profile setting `:acp-v2 auto|off` (`AgentProfile::acp_v2`; `auto` for the profiles named `claude`
  and `codex`, `off` otherwise) decides whether the hub asks for v2.

### A session's turn

The choices about a session's turn are a pure core, `einherjar/src/session/turn_core.rs` (`TurnCore`). It has no I/O, clock
or threads, and lives in the session's state under the same lock. The shell (`einherjar/src/session.rs`) feeds it every
event and performs what it answers; the entries, steps and transcript stay with `State::apply` and the shell.

A job's result says what became of it in the hub's log (`wake: at the session's cell`, `woke`): the turn that it
started, or the holds, the turn or the missing process that it waits behind, or that the session had it already. When
no core took it, the line is a warning (`wake: no core took it`), and the job's `wake` row stays, unless the session
has ended: it is delivered again only at a gap in the job events or when the hub starts again. At the debug level, a turn logs each step before and
at its send (`turn: taken`, `the history mark done`, `the tree done`, `sending`, `the transcript handed to its
writer`, `the transcript on disk`, `the row kept`, `the prompt written`), so that a turn that never reached its agent
shows the step that did not end.

A user's Stop after the hub's own Stop of the same turn holds the queue for the user too, with no second cancel. A
prompt that reached no agent when a new process launches waits at the front of the queue.

- Events: `Send` (a prompt, with the profile's steer mode and `if_free`), `PromptDone` (cancelled or not),
  `PromptFailed` (closed or not), `Stop` (or the pause after a tool call), `Kill` (`agents/kill`, the hub ending, or
  a Stop's deadline for its turn), `PermissionAsked` (with the turn it came in), `PermissionAnswered`,
  `ToolCompleted`, `EmitTick`, `QueueEdited` (deliver, unqueue, requeue, the freshness gate's notice), `Changed`,
  `Exited`, `Sending` (the turn's task is about to hand its prompt to the agent), `Written` (the prompt's line is on
  its way to the agent), `NotSent` (the prompt could not go: see [Before the send](#before-the-send)), and `Detach` /
  `Reattach` (a rewind swaps the conversation: [Rewind and fork](#rewind-and-fork)). `PromptDone` and `PromptFailed`
  name their turn.
- Effects: start a turn with the next prompt, send its prompt now (`Prompt`) or put it back (`PutBack`, the hub's
  end), name what a user's kill drops (`Discard`), end it (waiting on a job, or held), tell the agent to cancel, arm a
  Stop's deadline, end the process group, hold a permission request for the user, answer it or answer it cancelled,
  keep the queue on disk, announce a change, arm and send the event pair; and the refusals (exited, not free, no
  turn running, no such queued prompt, no such request).
- The shell asks it `status()`, `queue()`, `kept()` (what the queue on disk holds), `paused()`, `turn()`, `ending()`,
  `writes()` (the turn's prompt may still go) and `is_free()`.

What the core keeps:

- The number of a turn goes up by one and is never given again to a turn that reached its agent: the row keeps the last
  number (beside the queue, in the write that comes before the prompt), and a new cell counts on from it. So a stop that
  names a turn from before a restart stops no later turn.
- A turn starts only when none runs, with the queue's next prompt, and only when the queue is not held, no kill is
  under way and the hub is not ending.
- The holds are one set, each a source's: a source that stops the turn running (a Stop at once, a pause after the
  tool call, a wheel being taken) is `Pausing` until that turn ends, however it ends (an answer, a cancel, a swap, an
  exit, a restart), and then `Held`; one that asks with no turn running is `Held` at once. `DropPending` (the budget's
  raise) drops a source's `Pausing` only: the turn runs on past its tool call. A `Held` is lifted by its owner only
  (`Lift`, refused to anyone else): the budget's by its raise (`budget/raise`), the wheel's by the give, the hub's own
  Stop (`Pausing{hub}`, the cancel of a turn that waited on its running job past `agents.wait-refusals`) by a job's
  result (its wake), every other (a Stop, an error, `agents/pause`, the supervisor's, a manager's, a revert's, a
  move's) by the user's delivery or own new prompt. A user's hold is lifted only by the user. A peer's prompt and a
  job's result lift no user's hold: they queue behind it. A raise without
  resume lifts the budget's hold with no "Continue." (a turn starts only for what is queued). A delivery between a
  Stop and its turn's end lifts nothing: the
  end holds the queue, and the delivery's prompt waits behind it. **Holds across a swap** (a rewind, a rotation, a
  move): the holds bound to the old conversation, a revert's and a move's (`Pausing` or `Held`), are lifted by the
  swap's `Reattach`, because that conversation is gone; a hold the user set (a Stop, `agents/pause`, an error) stays
  until they lift it. `paused()` is any `Held`, or a `Pausing` whose
  cancel is under way.
- A prompt sent while the process is being ended for good (`agents/kill`, `agents/stop` with no turn running, a
  Stop's deadline) is refused as exited, and the session is not free then: the sender keeps it (a peer's message goes
  back to `queued`, a wake stays pending). A prompt sent while the hub ends waits on disk for the next start.
- A turn's prompt reaches the agent only through its `Sending` step. Until then the queue on disk holds it at its
  front (`kept()`: the waiting prompts behind the prompt not yet sent), so a hub that dies in between, with no end
  step, runs it at the next start; the shell writes the turn's entries to the transcript file first and then the
  queue without it (a hub that dies between the two runs the prompt again rather than losing it). When the hub ends,
  a Stop comes or the agent's process exits between a turn's start and that step, the turn is put back: its prompt
  goes back to the front of the queue, on disk too (held, after a Stop; for the next start or resume, after an exit),
  and the shell drops the turn's entries (the transcript file holds a turn's entries
  only once its prompt was sent). Between `Sending` and `Written` the turn's task still awaits (the transcript and the
  row, on the disk): a Stop then sends its `session/cancel` at `Written`, after the prompt's line, and its 2 s deadline
  runs from there (an agent reads its input in order; a cancel ahead of the prompt would be lost, and the deadline
  would end a turn the agent was never told to stop). The hub's end, the agent's exit and a swap that come there put
  the prompt back at the front of the queue, and the line does not go (`writes()`); the turn's entry stays, because the
  transcript file can have it. When the user's kill comes before the send, the prompt is dropped with the queue, and
  `Discard` names both, so a peer's message among them goes back to `queued` in the store.
- A turn ends once, at its agent's answer. A second Stop of a stopped turn changes nothing; a Stop's deadline ends
  the process only if the turn it stopped still runs.
- Each permission request is answered or answered cancelled once. A Stop, the pause after a tool call, the turn's end,
  a kill and the agent's exit cancel what is held; a kill's cancels change the snapshot at once, so the editors drop
  the card before the exit. A request the matrix decides on after its turn was cancelled or ended is answered
  cancelled at once: the agent no longer waits on it. A matrix card that no request waits on any more after such a
  cancel is withdrawn (`Withdraw`: `norn::write::cards::card_withdraw`, state `withdrawn` with a `card` event), so it
  leaves the open cards and the needs-you lists; a card the user settled first stays settled. A hub that crashed took
  its sessions' agents with it, so at the next start, before any session resumes, every open matrix card with a
  session (`norn::write::cards::withdraw_orphaned_matrix_cards`) is withdrawn the same way; a resumed session that
  asks again gets a new card, and a matrix card with no session (a job's spending limit) stays.
- One event pair is armed at a time; the timer's tick sends it. While the hub ends none is armed or sent: the shell
  reads the snapshot when it sends a pair, so one sent then could show the session's own exit, and an editor that read
  it before its connection's end of file would keep that reason instead of the hub's.

The shell acts on a turn's end as the step decided it: whether the hub is ending is read under the step's lock, never
again after it.

#### Before the send

The turn's task (`Session::turn`) does four things for a prompt. Each has an end, also when the disk, git or the store
gives no answer:

| Step | When it fails | When it gives no answer |
|---|---|---|
| The tree's snapshot, before `Sending`: the prompt is still in the queue | the turn goes on without a checkpoint | a Stop, an exit or the hub's end puts the turn back at once; after 60 s (`SNAPSHOT_WITHIN`) the turn goes on without a checkpoint |
| The turn's entry in the transcript file, after `Sending` | a log line; the turn goes on | after 30 s (`DISK_WITHIN`, for this step and the next one) `NotSent` ends the turn |
| The row's commit, without the prompt | `NotSent` ends the turn: the row on the disk still has the prompt, so a hub that died later would run it again | as above |
| The line to the agent, with `Written` in one step under the lock | `NotSent` ends the turn | the line is queued at once; the agent's answer has the Stop's deadline and the supervisor's `silent` card |

`NotSent` puts the prompt back at the front of the queue and holds the queue with an error (`not-sent`). The session is
idle, and its transcript has an `error` entry that says why. A delivery or the user's next prompt sends it. The exit of the
agent lifts that hold: the exit says why, and the next process takes the prompt. The two limits are one-shot deadlines,
because a disk that does not answer sends no event.

What a hub that ends here does to the prompt (`test/conformance/restart/`):

| The end | The prompt |
|---|---|
| The hub stops (TERM) anywhere before the line | back at the front of the queue; the next hub sends it once (`a-prompt-that-did-not-go-runs-once`) |
| The hub is killed before the row's commit without the prompt | still in the row; the next hub sends it once (`a-killed-hub-keeps-the-prompt-of-a-snapshot`) |
| The hub is killed after that commit | the row cannot say whether the line went, so the next hub never sends it again: the transcript has the prompt and an `Interrupted` stop (`a-killed-hub-never-sends-a-prompt-again`) |

The row is written before the line, never after it, and without the row no line goes: a prompt that went has its record,
so no prompt goes twice. The price is the last line of the table: between the commit and the line a kill loses the prompt
for the agent, and the user sees it and sends it again.

`einherjar/src/session/turn_core/tests.rs` runs the core in every order (skuld, exhaustive) of:

- a user who sends, stops and delivers, a second Stop (the refused waits), an agent that answers what it works on, and
  the stops' deadlines (a deadline's kill leaves the process alive until the agent's next answer);
- four senders, an editor that removes and delivers, an agent, and a pause after the tool call;
- two senders, the hub's delivery (`sending`, then the prompt), an editor that delivers, an agent, and the user's kill
  or the hub's end, then the exit;
- a sender, an agent, the event pair's timer, and the hub's end, then the exit (no pair goes out while the hub ends);
- a user who answers and stops, an agent that asks twice, completes a tool call and answers, a pause after the tool
  call, and the Work space settling a card;
- two senders, an agent that asks in each turn, the matrix deciding late, and the user's kill, the hub's end or a
  crash;
- a user who sends and stops, an agent that asks the same question twice and answers, the matrix deciding late
  through the question's open card or a new one, and the Work space settling the open card (no card stays open that no
  request waits on, and none is withdrawn while one does);
- two senders, the turn's task that sends each prompt in a step of its own, an agent, and the hub's end, then the exit
  (every prompt reached the agent or waits in the queue on disk);
- the same, but the hub dies with no end step and nothing of it runs after (every prompt reached the agent or is in
  the queue on disk);
- a sender, the turn's task that sends in a step of its own, the freshness gate's notice (a queue write), and the
  agent's exit, then a resume from the queue on disk (every prompt reaches an agent once);
- a user who sends, stops and delivers, the turn's task that sends each prompt in a step of its own, an agent, and
  the stop's deadline (no prompt goes after its turn was told to cancel);
- the hub's end, and the agent's exit with a resume, with the prompt's line in a step of its own after `Sending` (every
  prompt reached an agent once or waits);
- a user who sends, stops and delivers, and the turn's task that cannot send one prompt and sends the next one (the turn
  ends, and each prompt ran or waits);
- a sender, the hub's delivery (`sending`, the prompt, the mark), an agent, and the user's kill, then the exit (a
  message marked delivered ran; one the kill discarded is `queued` again).

After every step the tests check that a turn starts only when none runs, once per prompt, never while the queue is
held or on a process being ended; that a turn ends at its agent's answer; that a request waits only while its turn
runs and never once the process is being ended; that what is on disk (each `Persist`, and a turn's start) is what the
core holds; and that a free session starts a turn with the next prompt. Each source was shown to fail on a bug it
exists for. The edges those orders take as given are the shell's:

- a turn's answer follows its start, and every update the agent sent in that turn (the reader drains them first);
- a permission request names the turn that ran when the reader received it;
- a Stop's deadline names the turn that Stop stopped.

### Transcripts

`<state>/hub/transcripts/<sid>.jsonl` (0600; the folder 0700): one line `{"n": INDEX, "entry": ENTRY}` per entry,
written when a turn starts and ends and when the agent exits; a later line for an index replaces the earlier one. An
entry that changes after it was written (a tool call that ends later, a refusal by a hook, a replaced message) is
appended again as its revision at the next write (`State::touch`, `take_flush`). A tool call's state is typed
(`session::tool::ToolState`: pending, in progress, paused, completed, failed, cancelled, orphaned); one still pending or
running when its process is gone is `orphaned`, with `orphaned: agent-exited` at the agent's exit or
`hub-restarted` when a restart reads the transcript back, so it never reads as running forever. Each batch after
the first starts on a line of its own, so a line a hub left torn when it died is skipped and never swallows the next.
Every string goes through `runstav::secrets::looks_like_secret` first: a private key replaces the whole text, any
other hit the word (or the line) with `[redacted: KIND]`. The queue, holds and notes are the session's `asession`
row's (the old `<sid>.queue.json`, `.wheel.json` and `.meta.json` are removed at the start).

### Past sessions (`history.db`)

`fylgja/src/past.rs` (the methods: `einherjar/src/past.rs`) reads the other agent CLIs' session files (Claude Code, Codex; formats in the `minni`
crate, [runtime.md](runtime.md#minni-other-clis-session-files)) and indexes them in `<state>/hub/history.db` (0600,
opened `O_NOFOLLOW`): a `session` table (key `PROVIDER:ID`, path, cwd, title, branch, dates, turns, and the file's
size, mtime and the offset read to) and an FTS5 table `turn` of each entry's text, redacted like transcripts.

- **Roots** (`Roots::of`): `$CLAUDE_CONFIG_DIR` or `~/.claude`, `$CODEX_HOME` or `~/.codex`, narrowed by `agents.history-providers`; the walk never follows a link. The same folders are
  on norn's deny list (`cli_session_dirs`), hard tier.
- **Scan**: `follow` watches the CLIs' session folders (`eitri::watch`: Claude's `projects`, Codex's
  `sessions` and `archived_sessions`; a folder not made yet is covered by its nearest one that exists) and scans on a
  blocking thread: everything at the start, when the settings change, and when the OS lost events (`Seen::Lost`: an
  overflow or a watch error); else, after the quiet of a burst of writes, only the leaf folders (a Claude project folder,
  a Codex day) of the files the OS named (`History::scan_touched`, `Roots::walk`, `Walk::touch`), the
  others taken as they were. The walk is stat-only. The known files (path, size, mtime,
  offset) are kept in memory, loaded from the index once, and a scan compares the walk with them. When nothing is new,
  changed or gone it opens no file, starts no transaction, reads no list and builds no view (`scan_changed` answers
  `changed: false`; `History::reads` counts the files opened, for the test). Files whose mtime is older than
  `agents.history-days` (180; 0 = no cap) are not read and leave the index. A file whose size and mtime are
  unchanged is skipped, a grown one is read on from its offset with the kept `minni::Reader` (32 kept), a shrunk or unknown one is read whole,
  a gone one dropped. The hub's own watch (`eitri::watch`) is used, not Hrafn's (whose inotify mask has no in-place modify:
  Codex appends to a file it keeps open). A scan writes nothing in the roots (a test holds bytes, mtimes and modes equal).
- **Views**: `agents/history/subscribe {view, workspace?, query?}` makes VIEW the list (rows keyed `h:PROVIDER:ID`
  with a `past` prop `{provider, id}`; the workspace's sessions under "This workspace" first); every scan builds
  the shown lists again. With `limit` the rows are a section of another list: a "Past sessions" header (`h:past`), at
  most LIMIT sessions and an `h:more` row counting the rest. The Agents list asks for one and
  places it after its own rows. `agents/history/open` reads the file whole and publishes the transcript on
  `agent-history/PROVIDER:ID` with the agent panel's row builder (16 kept), and answers the terminal's resume argv.
  `agents/history/status` answers `{on, sessions, drift}`: `drift` lists, per CLI, the files whose share of lines of a type
  minni has never heard of (`Reader::unknown`; the types skipped on purpose are `minni::known_skipped`) is 20% or more over at
  least 10 lines (the `session` table's `lines` and `unknown` columns); the doctor's `past-sessions` check shows it. An
  index made before those columns is dropped and read again (it is a cache). `agents/history/search` answers the hits (title matches first, then FTS, 50 at most; with an empty query every session, the newest first; not one that a session of drgnx has as its own conversation and that does not run now, as that one is in `agents/conversation/list`); `rescan` scans now. `agents/talk/open` with the session `claude:ID` or `codex:ID` reads one as a conversation ([agents-panel.md](agents-panel.md)).
- **The programs**: `minni::Program` is the one form of a program whose conversations the hub reads (word, name, sign,
  its own service, its folder, its terminal command, its lines), one file for each, in the table `minni::PROGRAMS`.
- **Resume**: `agents/history/resume {program, id, folder?, yes?, profile?}` checks the file (`checked_file`: a
  regular file, its true name under the root), copies it for the new session id (0600; Claude's `subagents/` too) and
  starts the session on the program's profile with `Attach::Copy(ID)`: a fork, so the copy has an id of its own, else
  a resume. A fork that fails is an error, never a new conversation. The CLI's file is never written.
- **Who reads it**: with no `yes` it starts only on a profile with the program's own sign-in, and only when every
  service that the file names is that one. In every other case, also when the file names none, it starts nothing and
  answers `needs_yes {from, to, profile}`. The yes is the same call with `yes {profile, to}`, compared again then.
- **No second row**: the session's row keeps `meta.from {program, id, mark}` (the bytes copied). The original is left
  out of `search` while its file has that length; when the terminal wrote more, or the copy is gone, it is listed.
- All five methods are class `user` only, and `search`, `open` and `agents/conversation/list` are never for a program
  that an agent started (they give titles and text). Such a program also gets no row of a session that went on from a
  terminal (`agents/list`, `agents/rows`) and is refused `agents/get`, `slice`, `entries/subscribe`, `talk/*`,
  `tool-input`, `tool-output`, `background-output`, `explain`, `compact-preview`, `grants` and `history/fork` of it,
  and `huddle/get` of a huddle it is in. A fork of such a session is read by the same rule (`meta.saved`). A
  connection of the user's class from a program of an agent counts as that program (`gate.rs`, `agent_core::reader`).
  A resume asks first unless the profile is known to change nothing: a shipped profile's command, with no variable but
  that profile's own and the one that names the program's folder.
- **The copy** (`dromi::keep_past`) is made one time, by the hub at `resume`, in `<state>/hub/agent-files/SID`: first in
  `SID.part`, each file written to the disk, then renamed. No later launch looks at the original; each one binds this
  folder where the CLI looks (`bind_kept`), also after a restart of the hub, and needs the full sandbox tier. It is
  removed by a start that fails and by "Delete" of the conversation (the copy holds the conversation's file, its
  subagents' files and its `tool-results`, not the project's `memory` folder), and by nothing else: the hub's start removes only
  `.part` folders, so a folder with no row of the store stays. The session's `meta.copy` is the copy's file; when that
  file is gone, a resume ends in `LaunchFail::CopyGone` with no retry and no new conversation, and `search` lists the
  original again.
- **The files of the temporary folder** (`dromi::keep_scratch`): what a session's program wrote in its scratch stand-ins
  (`claude-project`, `login/sessions`: the transcripts, the subagents' files and `tool-results`; not Claude's `memory`
  folder, which is the program's own), also a copy that an older release made there, is copied into its
  `agent-files/SID` the same way, for every session with a row: at the hub's start, beside the restore of the rows,
  and before each launch of that session. No link is followed and nothing else of `login/` is taken. A session whose
  sandbox still runs is left to its next launch. A copy that fails stops nothing: it leaves `agent-files/SID.failed`,
  which `drgnx doctor` names.
- **Off**: with `agents.history` off every method but subscribe refuses, nothing is read, and `history.db` is
  deleted.

### Steps

The hub cuts each turn into steps from its own clock (`think` between tool calls, `tool` from the tool call to its
`completed`/`failed` with the title and ACP kind, `user-wait` while a permission request waits, `paused` while the
queue is held) and writes each closed step to schema 8's `step` table (`norn::write::steps`), in order, from one
writer task per session; the last step of a turn carries its tokens and `turn_id` (`_meta.turnId`). The steps that
closed while the writer was busy go in one transaction (at most 256): the graph writer holds a transaction open for
its linger after the first request, so one transaction per step capped a session at about one step per linger, and a
10,000-step turn's steps were readable (`timeline/get` waits for them) only minutes after it ended. A batch that fails
is written again one step at a time, so a bad row loses only itself. Each write is announced as an `agent-step` event
(`{session, step}`) and on `Hub::subscribe_steps()`. A store that is not ready loses the row (logged), not the event.

**Step detail** (`work::detail::of`, schema 9's `step_detail`): a tool step also records what it read, searched or
fetched, in the same transaction as the step, taken when the call completes because `rawInput` is refined while it
streams. The hub keeps `_meta.claudeCode.toolName` and `.parentToolUseId` of each tool call beside the entries (the
entries' wire shape is unchanged) and classifies by tool name, never by ACP kind alone: Claude's `WebSearch` is kind
`fetch`, like `WebFetch`. A provider that sends no name (Codex's parsed calls) is classified by kind; its
query or URL, which is only in the title, is labelled `acp-title`. A `Read` has `line_end` only from `rawInput.limit`.
Content is never kept and no text field is longer than 4 KiB. A shell call has no detail yet (the shell-read layers
write `command` and `opened` details). The detail is the step's `detail` on `agent-step` and `timeline/get`
(`runstav::methods::timeline::StepDetail`). The mock agent's `provider:read|grep|web-search|web-fetch|write` words
send each personality's real shapes. A Claude Code subagent's steps (the `Task` tool's nested calls) keep the
`Task` call's id as `detail.parent_tool` (`work::subagents`); the mock's `provider:task DESCRIPTION` sends one.
Edits have their own words (table in `crates/hub/conformance/src/mock_acp/mod.rs`): `provider:edit-stream`,
`provider:pending-edit`, `provider:diff-hunks`, `provider:whole-diff`, `provider:native-edit` and `moves N [SECONDS]`.

The step table's schema 13 (`norn::migrate13`) adds `machine`, `slots_used`, `slots_total` and the index
`step_session_start (session, start)`. A step carries the machine it ran on (`Step.machine`; none: the hub's own or not
known) and a machine-queue step the slots in use and in all when its wait began (`Step.slots`); a session's steps carry its machine, the hub's own (`work::machines::LOCAL`) until
`Session::set_machine` says another (the placement's setter); `slots` stay empty, because nothing queues a session for a
machine any more (`JobEvent::Queued` and `Admitted` are not sent: a job that finds the machine full is recorded as queued
and its starter told at once, so no step waits in the queue). A roll-up carries `first` (the
first step's start) and `last` (the last step's end, none while a step is open).

### The presence model

Who is in which file, at which line, now (`work::presence`; agent system part 2 builds it, part 3's cursors, gutter
and badges build on it). This is its contract.

- **An entry** is one session's latest `{session, file, mode, line?, source, step, at}` in one file
  (`runstav::methods::work::PresenceEntry`). `file` is an absolute path, its links followed: a file that does not exist
  (not made yet, or removed) under the true name of its nearest folder that does, as a workspace root is (on macOS a
  root asked as `/tmp/…` and a missing file under it are both `/private/tmp/…`); `mode`
  is `read`, `edit`, `listed` (a listing, a recursive search) or `write` (a shell command's); `line` is the last line
  known, or absent ("file only"); `source` is `acp` (a read or search step's fields), `edit` (an edit step), `command`
  (a file a shell step's command names, from `work::shell_read`, only inside the session's folder) or `opened` (a file
  its processes opened; Gleipnir's tracer, not yet); `step` is the timeline step it came from, `at` the hub's time.
  Of one session's entries in one file the later step wins, then the stronger mode (`edit` > `write` > `pending` >
  `read` > `listed`). Part 3 adds `line_end` (the range's last line), `col` (the column after an edit's last inserted
  character, where its cursor sits) and `pending` (an edit about to land).
- **Edit lines and read ranges** (part 3, `work::edit_lines`): an edit's lines come from its ACP `diff` content, never
  from `rawInput`. A fragment (Claude's `Edit`, Codex's one `diff` per hunk) is placed where its `oldText` is found
  exactly once in the file's text now, or its `newText` once it has landed; a whole file (Antigravity CLI's diff, a `Write`, a
  new file) is its old text diffed against its new, line by line. A call with several hunks sits on its last one.
  Lines count on LF (a CRLF file is read as LF); found nowhere, or more than once, or in a file over 8 MiB, the entry
  is the file only. The step's detail records the lines (`line_start`, `line_end`), so they survive a restart. A
  read's range is its location's line (else its `offset`) through `limit` lines.
- **Pending:** an edit call with `diff` content that is still `pending` or `in_progress`, and a permission request
  for one that waits for the user, show as `pending` on the lines the diff will change. A refused request's entry
  goes at once; an allowed one gives way to the call's own updates.
- **The live feed** (part 3): the session's reader applies each `tool_call` and `tool_call_update` as it arrives, not
  only when the step closes. Such an entry has `live: true`, `tool_call` (the call's id) and `step: 0`, and stands in
  for the session's closed entry in that file while the call runs. The call's end replaces it: the closed step's entry
  when it completed, nothing when it failed or was denied; a step cut while its call runs on (a permission wait, the
  next call starting) leaves the live entry standing, and a call that ends with no step of its own open drops it at
  once. An update for a call already closed is dropped, so the reader and the step writer may come in either order.
  Live entries are never rebuilt after a restart.
- **Now:** a session's running call in a file is now; otherwise an entry is now while its session is live and it is
  younger than 120 s (`presence-stale-after`) or it is its session's latest entry (a running call's, if it has one).
  Older entries stay as history. A session ended with `agents/stop` or `agents/kill` is in no file.
- **Methods** (user connections): `agents/presence/subscribe {workspace: {id, roots}} | {file}` makes the connection
  get `agent-presence` for the files under the roots (or that file) from then on, and answers `{files: [{file, rel?,
  repo?, entries}]}`, who is in them now; `agents/presence/get {file} -> {file, rel?, repo?, entries}`. `rel` is the
  file's path from the top of its git checkout and `repo` the checkout's project id (the one norn's project table
  minted, `norn::project::Door`: the same for every worktree and clone of the project, and kept when a checkout
  moves), so a badge lands on the user's tree whatever worktree the agent is in; the top is read from the `.git`
  entries and the id from the table (git runs once for a checkout the table has not seen). The names keep clear of `presence/set`, the user's away
  state. A connection's subscriptions end with it.
- **The event** `agent-presence {file, entries}` goes only to the connections that asked (`Front::send_to`), at most
  once per file per 100 ms of the hub's clock: a change arms one flush 100 ms later (task `presence:flush`), and every
  file changed meanwhile goes out once, with its entries then.
- **Who is here as a view model** (`work::presence::here`): `agents/presence/subscribe {workspace, view}` (the editor
  sent `view/env` for VIEW first; drgnx's is `agents-here` in a data class `data`, its rows reading none of the env)
  also makes VIEW get a model (`here::doc`, published before the rows, which name its version) and rows: a node and a
  row per agent present in the user's tree (`a:SESSION`, in ordinal order, its newest entry: kind `agent`, fields
  `label` (its handle), `session`, `ordinal`, `mode`, `file`, `line`) and per shown path (`p:PATH`, a file an agent is
  about to change or has changed (`pending`, `write`, `edit`) and each folder above it up to its root: kind `file` or
  `folder`, fields `path` and `ordinals`, space-separated); the lists `agents` and `paths`. A row holds only its text
  and its `drgnx-work-id` prop; a path's text carries its ordinals, so every change of a node changes its row. A file outside the roots is shown where it lands
  in the user's tree (a linked worktree's file at its place in the main checkout, from `rel` and the main checkout);
  one landing nowhere, and an agent the hub has not named yet, are not shown. The subscription starts with a reset;
  each flush publishes the model and the rows again and only what changed goes out. Marks and colours are the
  editor's, by ordinal.
  Tests: `work/presence/here/tests.rs`, scenario `work/presence-rows`.
- **Durability:** none of its own. At start, before the recorded sessions resume, it is rebuilt from their steps'
  details (reads, searches, edits); a shell step's command is not stored, so its files come back with its next step.
- New sources (Gleipnir's opens, part 3's own refinements) add a `source` value without changing this contract.

### Identity

Every live session holds an identity from its start until it ends (`agents::identity`, part 3), so every surface
names and colours an agent the same way:

- **Ordinal:** the lowest number from 1 that no other live session of its workspace holds, kept for its life. A
  workspace is the session's git repository (the project id of its checkout's common directory, the same for every
  worktree of it), else its folder. The hub never gives a live ordinal twice; a display that has fewer
  colour-and-mark pairs than agents reuses one by its own rule, reading `last_active`.
- **Handle:** the model's short name (Claude's families by name, `Opus`, `Sonnet`, `Haiku`; another model by the first
  word of its name; else the provider: `Claude`, `Codex`, `Agy`), numbered from the second live agent of that model
  in the workspace on (`Opus`, `Opus 2`, `Opus 3`; a freed number is given again, lowest first). The **monogram** is
  its initial and that number (`O`, `O2`).
- **Where:** the `agent` snapshot (`agents/list`, the `agent` event) carries `ordinal`, `handle`, `monogram` and
  `last_active` (the hub's time of its latest update); an ended session has none. A session frees its identity when it
  is stopped or killed, or its process exits; a session resumed after a restart takes one again. The pool gives a
  Claude subagent's id (`agent:SID/TOOLID`, as the Work map names it) an identity of its own and frees it with its
  parent's; subagents have no snapshot, so none is shown yet.

### Editor marks

The marks in a buffer's gutter (changed lines, blame, an agent's strip, breakpoints, end-of-line diagnostics) are the
hub's arithmetic: the hub holds the buffer's text (the edit history's mirror), counts its lines
and answers in **positions**, the buffer's own (1-based, in characters); the client keeps the marks, and an answer
changes only the marks that changed. No line is counted or walked to per keystroke. An answer is sent
on a change only (the history's drain), never per keystroke, and the hub being
down leaves the marks as they are and asks nothing of the user. An answer is for the text the hub held when it was asked:
the client keeps it only if the buffer has not changed since; the drain that follows an edit asks again. The native
editor's marks are lane V's V15 and the text pane's rows (`docs/specs/drgnx/2026-12-21-classic-views-v1.md`).

`editor::marks` (pure) is the one place the arithmetic lives: `line_starts` (positions by characters, not bytes) and
`hunk_marks`. Every mark builder asks `marks::within_limit` first: a text over `marks::MAX_BYTES` (50 MiB, the
large-files module's default `:ask-above`, the size from which a file opens lean or in chunks) gets no marks. Large-files v2's cost registry replaces this one constant.

- The `debug-breakpoints` event and `debug/breakpoints`' answer give each breakpoint `pos` and `end` (the positions its
  line starts at and just after it, `marks::place_breakpoints`, from the edit history's mirror; none without a tracked
  buffer or over the limit). `Debug::on_lines` is the hook the hub binds to give a file's `marks::Lines`.
- `history/eol-fit {path, worktree_root, width, tab_width, items: [{key, pos, text}]}` answers `{tracked, items:
  [{key, text}]}`: each end-of-line problem's text cut with an ellipsis to the room `width` columns leave after the end
  of its line in the text the hub holds (`marks::eol_columns` counts tabs, `marks::eol_fit` cuts: room is `width` less
  the column less 4, at least 8). The client shows the words whole at first, asks once for all the problems it has no
  fit for and draws the answers; an answer for text typed since is dropped and the problems are asked for again.
  A buffer the hub does not track, or a hub that fails the question, gets no cut.
- `history/line-positions {path, worktree_root, lines}` answers `{tracked, positions: [{line, pos, end}]}`: where those
  lines of the editor's tracked buffer start and just after them, in the text the hub holds (asked after the buffer's
  changes were handed over); none past the limit.
- `git/blame/line {path, worktree_root, pos, width}` answers the inline blame of the line the position is on, as
  `{text?, sha?, time?}`: `marks::blame_text` words it ("Ada, 3 days ago · Fix the parser", "You · Uncommitted
  changes", "agent s1 · …") and cuts it to `width` columns (`BLAME_MIN_WIDTH` 20: none under it, `BLAME_MAX_WIDTH` 80),
  from `git/blame`'s cached answer for the text the hub holds; none for an untracked buffer, a text over the limit or
  the empty last line. The client asks once per line change at idle and again on a resize.
- The buffer view's frame (`agents/buffer/watch`, the `agent-buffer` event) carries positions beside its lines
  (`marks::place`, text: the edit history's mirror, else the file; none over the limit): an agent's `pos` (line_end at
  col, clamped), `line_pos`, `end_pos` and `symbol` (hrafn's `symbol_at_line` of the text, 2 MB at most, kept per file,
  text and line), a range's `start_pos` and `end_pos`. Positions are the text the frame's `doc_version` names; the client
  drops a frame older than the buffer's last change sent.
- `history/hunks/head` answers `marks: [{line, pos, kind}]` (`kind` `added`, `changed` or `deleted`; a deletion marks
  the line after it) beside the hunks, which Show, Revert and Stage Change still use.

### The buffer view

What an editor draws in a buffer comes from one frame per visible buffer (`editor`, part 3; the client only draws from it):

- **Views:** `agents/buffer/watch {view, file, worktree?, doc_version?}` (user connections) opens view VIEW of this
  connection on FILE, or opens it again, and answers its full frame (`base` 0); `agents/buffer/unwatch {view}` ends it
  (`false`: none was open). Views are keyed by (connection, view), like the Work map's, and a connection's views end
  with it. A view matches its file's true name and `REPO:REL` (the same file in every worktree of its repository, the
  presence model's `rel` and `repo`).
- **Frames:** a presence change in a matched file makes the view due, and one flush 50 ms of the hub's clock later
  (task `editor:flush`) builds each due file's frame once and sends `agent-buffer` to that view's connection only
  (`Front::send_to`), so a view gets at most one frame per 50 ms. Every frame is whole; `version` counts the view's
  frames and `base` names the one it follows, so an editor that sees a gap watches again for a full frame. A watch with
  a newer `doc_version` (the buffer's version, its edit history drain counter) is the user typing: that view's frame
  follows after 300 ms without another (task `editor:quiet`). A frame of a file the streams hold names the
  trunk's version (the length of its event list) as `doc_version`; any other the watch's. Nothing is built while no view matches, and an
  unwatched file costs nothing.
- **What a frame holds:** `agents`, each session present in the file now (the presence model's entries, with the
  session's `ordinal` and `handle`, and `step_title`, its running step's title); `gutter`, ranges merged per session
  and kind: `pending` for an edit about to land, and `changed` for the lines a session wrote. Where the project's edit
  history holds the file, those come from its operations (`editor::ranges`, below): an agent's lines in its own
  worktree, and a paired agent's writes in the user's checkout, drawn in that agent's identity ("NAME · changed");
  where it does not, from the lines the session's latest step snapshot changed in its own worktree against its base,
  with a hover that names the handle, the step and its age ("Opus · changed in step 14 · 2 min ago").
- **Line authors** (`editor::ranges`, pure; kept by `history::Inner`). For each document on each branch, the runs of
  characters each author wrote (`user`, `agent:<session>`, …; the base's text has none). The hook on every operation
  the history applies (an agent's captured write, an editor's batch or resync) updates them in step; a document whose
  version moved another way (a revert, a merge) or that was not kept (after a restart) is made again from its blame
  when read, off the tick. A line is an author's when one of its characters is (its line break only on an empty
  line); a line with the user's characters is never an agent's. A deletion leaves no character: it marks the line the text
  joined for its author (so an agent's pure deletion shows in the gutter). After a restart the ranges are made again by
  replaying the document's recorded edits in order (`History::edit_log`: each change with its peer, the seed the base's),
  which keeps those marks; when the log cannot be replayed to exactly the text (a merge's concurrent edits, a history
  cut shallow by compaction) they come from the blame, which knows characters only, so the marks go. A batch with an
  `agent:` change (a paired chat's write) makes the file's views due at once; the user's typing waits for the quiet.
- **Other worktrees, projected** (`editor::project`, pure). A session working in another worktree of the file's
  repository shows on the user's checkout mapped three-way: base (the file at the session's base tree) → agent (its
  copy now) gives the lines it changed, base → user (the user's text) maps them onto the user's lines. A change that
  meets a user change is a `conflict` range there; the user's own lines are never in an agent's gutter. The session's
  entry carries `projected {worktree_label}` (its worktree's folder name) and its cursor mapped the same way; its
  ranges are `changed` or `conflict`, also `projected`. The user's text is the edit history's mirror of the buffer
  when the editor tracks it (unsaved typing, and a paired agent's writes, are the user's side); an untracked buffer's is
  read from disk, and such a frame is `approximate`. Base texts are kept by (base tree, path), the 256 last used. While
  the user types, a watch is answered from the frame already built; the file is projected again after the quiet.
- **Test hooks:** `__test_buffer_views` answers `{views, built}`: the views open and the frame bodies built so far.

### The effect on tasks

`review/effects {change}` (`starf/src/work/task_effects.rs`, user, read-only) says what a change under review would do to the
tasks under way: a run's task that is claimed or running (`running`), `needs-input`, `in-review`, or ready or pending in
a run that goes on (`queued`). Tasks not started (a proposed run) or done are left out. The answer is one `TaskEffect
{task, task_title, plan?, agent?, state, effect, why}` per task reached, in task order; `agent` is the name of the
session the task's `works_on` link comes from.

- **A spec or plan edit**, `{doc, from}`: `doc` is the document's absolute path and `from` the git blob id of its text
  before (40 or 64 hex digits), read with `git cat-file` in the main checkout of the document's repository, never in an
  agent's tree. The text after is the file now; no file is a retired document. For a plan (the runs whose plan file
  is `doc`), the old and new tasks are aligned: by text first (title and body without the number, so a renumbered task
  is the same task), then by number with a similar text, then by the most similar text (`similar`'s line ratio, at
  least 0.5). A task with no match was removed: `stops` ("Task 3 is running: it would stop.", "Task 2 is queued: it
  would not start."). A running task whose own text changed, or every running task when the plan's shared text changed
  (the sections before, between and after the tasks), `brief-changes` ("… its brief changes; the agent gets a steer.").
  A plan retired (no text, or a `**Status:**` line that says dropped, superseded or rejected) stops all its tasks. For a
  spec, retiring it stops every task of the plans that `derive` from it.
- **A code change**, `{paths, branch?}`: `paths` relative to the repository. A task under way whose agent edited one
  (`work::edits::edited`) or is in one now (the presence model) `overlaps` ("Task 5 edits session.rs: it would need to
  rebase."). `branch`, the change's own branch, leaves out the task the runner made it for (`job/JOB-N`).

### Paragraph comments

A comment on one paragraph of a spec, plan, decision or task (`starf/src/work/comments.rs`; the user's guide is
[Writing documents with agents](../guide/documents.md)). Methods: `comments/add {record, anchor, text}` → `{comment,
sent_to?, anchor}`, `comments/reply {comment, text}` → the reply, `comments/list {record}` → `{threads}`, and
`comments/resolve {comment}`. All are user-class; the three that write are the hub's writes (`("hub", System)`, through
`norn::write::work::{new_comment, new_reply, move_anchor, comment_patch}`), which refuse any other author.

- **Records.** A thread is a `comment` entity (`comment:N`, numbered in order; data `{text, author, at, sent_to?,
  resolved?}`, `author` `user` or the answering session) with a `comments_on` link to the record. The link's data is the
  thread's anchor `{heading, key, quote, state}` (records.md, "Comment anchors"). Replies are `comment` entities with a
  `replies_to` link to the thread's first comment; a reply to a reply joins the same thread.
- **The writer.** On `comments/add`, the hub picks the record's writer: of the live sessions, the one whose write in
  the record's file is the newest. That is the newest history record of the file's text, by `blame` over the file in
  the session's tree, that the session made; the file is matched in its own worktree of the same repository too.
  Failing that, a live session with a `works_on` link to a task of a run whose plan file is the record's file, newest
  link first.
- **Delivery.** The comment reaches the writer as `Comment on "<heading>" ¶ "<quote…>": <text> (reply with
  comment_reply, id comment:N)`: a prompt keyed `comment:N` when the session is free, so an idle writer answers now;
  while a turn runs, a steer (`steer_in`) ahead of the queued prompts, read at the next turn. Neither cancels a turn. The thread's `sent_to` notes the session. With no writer, `sent_to` stays empty and the thread
  waits. The delivery pass tries the waiting threads again every 5 s at most, and the Work map's Detail of a waiting
  spec or plan says "N comments waiting: no agent is writing it" (`GraphFact::Comments`). A user's reply is steered to
  the thread's session, or to the record's writer now when that session is gone.
- **`comment_reply {comment, text}`** is a drgnx MCP tool every session has (`verk::comment`, through the hub's
  `comment_reply`). Only the session the thread was steered to may answer; anyone else is refused ("comment:N was not
  sent to you"), and nothing is written.

### The Work map

> Switched off in the ratatoskr split (Wave 0b): not compiled, kept as reference until the Living Document UI replaces it; see the `REPLACED.md` next to the code (`crates/hub/holl/src/view/`, `work/`, `einherjar/src/session/`).

The Work space's map (`work::map`): the hub feeds the pure map core `vegvisir` from its sources, lays each map view
out, and sends the connection that shows it the view's model and rows.

- **Methods** (user connections). `work/map/subscribe {view, workspace: {id, roots}, width_units, density?, filters?,
  collapsed?, selected?, outline?}` opens one view of the connection (again, if it is open) and answers `{hub,
  version}`. `view` is the editor's id for it: one editor can show two workspaces, or one at two widths, so the hub
  keeps state per (connection, view). `work/map/set {view, filters? | collapsed? | width_units? | density? | shown? |
  selected? | clear? | outline?}` answers `{version}`; an unknown view is `invalid-params`. `work/map/close {view}`
  ends one; a connection's views end with it. `work/target/set {item, target_at}` writes (null removes) a spec's or
  plan's target date, seconds since the epoch, into the entity's `data.target_at`; the map reads the store again after
  the write and the item's `fields.target_at` carries it (`vegvisir::GraphFact::Target`); a `task:` id or a
  non-finite time is `invalid-params`, an id with no live entity answers false. A workspace no view shows is dropped. `version` counts the view's
  layouts and changes from the subscription's 1.
- **Model and rows** ("The native view model" and "Rows" below). The subscription sends the view's model as
  `view-model` (a reset first: the items shown as nodes with their links, the edges among them, the lists the keys
  walk), then its rows, built in the hub (`vegvisir::render`, `docs/develop/work-space.md`, "The rows"), to each
  display class the editor sent a `view/env` for (the env's `view` is the map view's id) as `view-patch`, the first per
  class a reset, each naming the model's version. Both go by `Front::send_to` to the view's connection only. Its width
  is its narrowest GUI class's window (`(width_px / scale - 96) / 4` units; `width_units` until one sent an env, and a
  terminal class alone keeps it): an env whose width moves the units lays the view out again at once, as the user's
  change; any other env, a delta, a relayout or a new `selected` (the chain's edges) draws the classes again, and each
  gets only what changed (a resize: `replace`s of the rows whose fit changed). The first row is `strip` (the needs-you
  strip and the machines' load). Task 34 of the render offload removed the editor's own drawing and with it the
  hub's frames (`work-map`).
- **Coalescing** (design §11.3 step 5; `work::map::Coalescer`, pure, tested in every order). Field changes go out at
  most once per 100 ms per view: the first change arms a flush 100 ms later on the hub's clock. A live arrival takes a
  free place at the end of its layer's last row (or a row of its own at the bottom); a departure leaves its place
  empty; nothing else moves (`vegvisir::layout::place_live`). What arrived and went reflows after a quiet second (no
  change and no `work/map/set` with `selected` for 1 s) as one relayout, unless that would move an item of the
  selection's chain: then it waits for the user. The user's own change (filters, collapsed layers, width, density,
  shown again) relayouts at once. The clock's minute is one delta (time fields are minutes).
- **Hidden:** `shown: false` (its editor hid it) gets nothing however much changes: no model, no rows; `shown: true`
  lays it out and draws it anew, its model a reset.
- **Sources.** Each session's snapshot and subagents at its `agent` emit (state, spend, context; its branch and tree
  read from its folder's `.git` at first sight: `branch:REPO/NAME`, REPO being the main tree's folder name, so a linked
  worktree is a branch of its repository); each closed step (the card's activity); the presence model's changed files
  (edits in flight and reads, keyed `file:REPO/PATH` through the session's tree or a workspace root); after each step
  that took a snapshot (an edit, or a turn's first step), the worktree's changed files against its base
  (`work::edits::changed`, the interim before the edit history) as its changed set; the machine registry; and, re-read after each write while a map is open (task `map:run`), the store's asks, specs, plans,
  tasks, `asked` and `derives` links, open cards and the worktree bases' "based on" pairs. A session belongs to a
  workspace when its folder, its tree or its repository is under one of the roots. Overlaps are the core's: two live
  agents on two branches changing one file, from their edits in flight and from their worktrees' changed sets, so a
  finished edit still overlaps.
- **Restart:** nothing is kept. The editor's re-subscription after a restart gets a model reset and its rows from the
  new hub's sessions and store, under the new hub's id.

### The trail and the Timeline

> Switched off in the ratatoskr split (Wave 0b): not compiled, kept as reference until the Living Document UI replaces it; see the `REPLACED.md` next to the code (`crates/hub/holl/src/view/`, `work/`, `einherjar/src/session/`).

The Work space's trail (one session's steps, its conclusions among them) and Timeline (a lane per agent session) as
rows built in the hub (`work::trail`, pure part `vegvisir::trail`), per display class like the map's ("Rows" below).

- **Methods** (user connections). `work/trail/subscribe {view, session}` opens a trail view of the connection (again,
  if it is open); `{view, lanes: [{session, label}], window?, follow?, filter?}` (up to 256 lanes: a plan's, a task's or
  a machine's sessions, as the editor reads them from the map's model) a Timeline view instead; one of the two. Its
  rows go to each class the editor sent a `view/env` for (the env's `view` is this view's id) as `view-patch`, the
  first per class a reset, before the answer `{hub}`. `work/trail/set {view, window?, follow?, filter?}` zooms, pans or
  filters a Timeline without subscribing again (a window given without `follow` stops following; false when the view
  is not a Timeline). `work/trail/close {view}` ends one (a Schedule or Board too); a connection's views end with it.
- **Windows.** `window {from, to}` (seconds since the epoch, `from` before `to`, a year at most) is the time a Timeline
  shows; without one it shows its lanes' last 500 steps each over the time they cover, as before. With one, each lane
  is one ranged read (`norn::read::steps::window`: the steps that overlap it, an open one from its start, on the index
  `step_session_start`, the detail's kind joined). `follow` keeps now in view: when the now-line moves, the window
  moves to end a tenth of its length after now. `filter` is `all`, `edits` (edit segments keep their colour, the rest
  are `drgnx-work-dim`) or `waits` (`Y M P !`).
- **Rows.** A trail: `step:ID` per step (the session's last 500, oldest first: its kind's icon, its title, the number of
  each conclusion resting on it, and its time and duration 14 columns from the right edge), the two lines of each
  conclusion's card (`conc:N:0`, `conc:N:1`) after the step it was stamped on, and those on no step shown at the end.
  A Timeline: `axis` (the window's start, "now" and the time where the now-line falls, the window's end), then
  `lane:SESSION` per lane (its label fitted to 130 px, its steps binned on a track from 140 px to the width less
  160 px: one column a pixel, a cell on a terminal; `vegvisir::trail::bins`): a column takes the kind with the most
  time in it (a tie to the earlier kind of the table below) and that kind's longest step there, and neighbouring
  columns of one step and kind are one segment, so a lane never has more segments than columns. Each segment carries
  its kind's letter as the `drgnx-work-kind` prop, its step as `drgnx-work-step` and its node as `drgnx-work-id`; the kinds: `R` read, `S` search, `W` web, `E` edit, `T` tool, `·` think, `J` job, `Y` waiting on
  you, `M` waiting for a machine, `P` paused, `!` stalled. The now-line is a `│` (the `drgnx-work-now` prop, as is the axis's "now") on each row where now falls in the window. Without lanes, `none`.
  Times are in the env's `tz` (`+HHMM`, as `%z` prints it; anything else is UTC).
- **The clock.** A Timeline or Schedule draws its axis again each second from what it last read (the diff sends the
  axis row alone) and its now-line at most once every 5 s, only when it moved (`vegvisir::trail::NowLine`; a move a
  track does not show changes no row, and nothing goes out); a followed Timeline reads again when its window moves.
- **Updates.** Every view is read again (the timeline and the conclusions store, as `timeline/get` and
  `work/conclusions` answer) after each write and each closed step, coalesced, one view at a time; each class gets
  only what changed: a new step is an insert of its row, a conclusion replaces the rows of the steps it rests on and
  inserts its card, a step in a lane's range redraws that lane, one past it the axis and every lane. A new env draws
  the view again for its class. `timeline/get` and `work/conclusions` stay for their other callers.
- **Model** (`work::trail::model`, the editor's replica; "The native view model"). Before the rows, each refresh sends
  the view's `view-model`. A trail: nodes `step:ID` (kind `step`) and `conc:N` (kind `conclusion`) in the rows' order,
  `up`/`left` to the row before and `down`/`right` to the row after; edges `conc:N → step:ID` of kind `rests-on` (the
  chain kind: a selected conclusion lights its steps); the list `steps`, a window `{total, from}` of the session's
  when it holds fewer steps than the session has (`from` = its first step's seq − 1): the last 500, or the 500 from
  where `view/window` asked (clamped; the rows are those steps too). A Timeline: `lane:SESSION` (kind `lane`) and
  `step:SESSION:SEQ` (kind `step`); left and right along the lane (left of the first step is the lane), up and down to
  the step of the lane above or below nearest in time, wrapping (the lane when it has none); lists `lanes`, `lasts`
  (each lane's last step, else the lane: the descriptor's `start`) and `near`, the lanes of the sessions the selection
  of the connection's shown rows map views reaches (`Map::near`: the agents and subagents on its chain). A
  `work/map/set` that moves a selection sends the connection's Timelines their model again from what was last read
  (`Trails::map_moved`), no rows. Step nodes carry what opening one needs: `label seq class tool detail-kind path line
  query url` and, in a Timeline, `session`. The rows' node spans are their `drgnx-work-id` props. The native Timeline, Trail and Schedule pages are lane V's V6 (`docs/specs/drgnx/2026-12-21-classic-views-v1.md`).
- **The Schedule** (`work::schedule`, pure part `vegvisir::schedule`). `work/schedule/subscribe {view, window, group}`
  opens a Schedule view: the List of the connection's map view (a shown one first; its filter, folds and order), each
  row with a bar over `window`; `group` `plan` (the List's spec › plan › task, the default) or `machine` (a heading per
  machine of the map, `machine:NAME` with its slots, its tasks under it, then `machine:` "Not placed yet" with the
  tasks no machine holds: a task has a machine only once it started). `work/schedule/set {view, window?, group?}`
  zooms, pans or regroups it (false when the view is not a Schedule). Rows alone, no model (the List's is the map's):
  `axis`, then `sched:ITEM` per row (its label indented by depth and fitted to 130 px, its bar's parts as runs with a
  `drgnx-work-part` of `done`, `p50`, `p90`, `forecast`, `late`, `baseline` or `target`, the now-line, and the state's
  words right of the track), or `none`. A bar: a task's span is its steps' roll-up (`Rollup.first`/`last`); a task of
  a running job (`JOB#N`) has its job's forecast of what remains (`forecast/get {remaining}`: start, p50 and p90
  finish, wall-clock) and its baseline's finish (the run's start, its tasks' first step, plus the baseline's offset); a
  plan spans its tasks and takes its running job's own wall time (its draws, never a sum of its tasks') and baseline; a
  spec spans its plans and takes their latest finish. States (the timeline spec's §4): on track, behind (past p50),
  late (past p90: "past p90 by 0h35"), waiting (its agent waits on you, a machine or a job), slipped (a spec or plan
  whose p50 is over a quarter of its baseline's wall time past the baseline: "was 14:20"), done ("took 1h10"),
  forecast (not started, placed at its forecast start); and on a spec or plan with a target, in its place: on target
  (p90 before it), at risk (p50 before, p90 after), misses target (p50 after; "overdue" once it passed), and when done
  "met target" or "missed by …". Until the kit's `range-bar`, the parts are today's map faces and stops.
- **The Board** (`work::trail::board`). `work/board/subscribe {view, map, plans?}` opens a Board view the same way:
  the tasks of `plans` (`plans/get` each, their steps the progress), else every task (`tasks/find`, up to four pages),
  each card naming the agent of the connection's map view `map` that works on it (the agent whose task id is the
  card's: two tasks of one title never show each other's agent). It is read again after each write like a trail; `work/trail/close` ends it. Rows: `head` (each column's
  heading and count at a sixth of the width, at least 120 px), then `cards:I:0` (the titles at height I) and
  `cards:I:1` (state · agent · steps done) and `cards:I:2` (the progress bar: the kit's `progress` bar from 4 px in,
  the column less 16 px wide, the steps done its value; on a terminal the card's text width in the kit's cells), or
  `none`. Its model is its own, not the map's: a `card` node per task
  (fields `label status column plan agent agent-label`) whose links are the `board` form's (`navs.board`: up and down
  in its column, left and right to the nearest column with cards, at the same height or its last card), lists
  `cards` (column by column) and `team` (the cards an agent works on).

### The follow feed

A follow window in the editor shows where one agent is (`editor::follow`). `agents/follow {view, session}` (user
connections) makes the connection's VIEW follow SESSION from now on, its latest place first; `agents/unfollow {view}`
ends it (true when it followed one), and a connection's views end with it. The event `agent-follow {view, session,
file?, worktree, line?, col?, mode, step_title?, plan_entry?, why_source, changed?}` goes by `Front::send_to` to the
view's connection only.

- **Source:** each tool call update of the session (`tool_call`, `tool_call_update`), as the transcript merges it:
  its first location is the place, its kind the mode (`read`; `search` → `listed`; `edit`, `delete`, `move` →
  `pending` until completed, then `edit`, or `write` for a whole-file write). A failed call and other kinds (a
  command, a fetch) do not move the window.
- **The rules** (`editor::follow::Core`, pure, tested in every order on the hub's clock): at most one move per 200 ms
  per view (the latest one held goes when the window ends); a read of another file switches only after the agent has
  stayed in it 500 ms (a third file starts the dwell again, a move back cancels it); a search or a glob never switches
  files: its query (the step's title) goes in the line and the window stays; an edit, a write or a pending edit
  switches at once (the throttle still holds). `changed` is set when a completed edit changed the file shown, so the
  window reverts it from disk.
- **The line is the agent's own words:** the plan's `in_progress` entry when the agent sends plans
  (`why_source: plan_entry`), else the tool call's title (`step_title`). Nothing is generated.
- **Restart:** nothing is kept; the editor follows again.

### After a restart

`Hub::shutdown` (server end) ends every session's process group and leaves the rows, transcripts and queues.
`Hub::resume_all` (a background task after the settings are read) reads `asession`, makes each session's cell from
its row (`life::restart`: a live or waiting session resumes, a closed or exited one stays down until a door calls)
and launches the ones that resume: `session/resume` when the agent advertises it, else `session/load` (the agent
replays its history, and the transcript is not used). A launch that fails is retried at its backoff and, after its
tries or at once when its profile is gone, leaves the session `LaunchFailed` (its cell kept, a send or `agents/resume`
launches it again); a first start that fails ends it (`ended: {reason: resume-failed}`, or `profile-gone`). The
transcript (its running tool calls marked `orphaned: hub-restarted`), the queue and the Always
grants (from their `always:<sid>:*` records, revoked ones too) are read back, and the first queued prompt is delivered. `restart-when-idle` counts the hub's busy sessions: a running
turn delays the restart, an idle session does not.

## Rows

A hub-fed view gets finished rows from the hub and only draws them. The format,
its builder, the fitter and the SVG writer are in the crate `rodd` (no I/O, no clock, no platform dependency:
it builds for Android too).

- **A row** `{key, text, runs: [[start, end, face]], props: [[start, end, name, value]], stops: [[pos, px]], images:
  [[pos, image_id, alt]], spaces: [[pos, width, height]], height: {lines, unit}?}`. `face` is a registered drgnx face name (a client drops one it does
  not know); a stop is one placeholder character at POS, displayed as the space up to PX; an image takes one placeholder character too, and so does a space, shown as WIDTH x
  HEIGHT device px (`(space :width (W) :height (H))`, a card's progress bar; a HEIGHT of 0 is the line's, as a kit pad
  has: `(space :width (W))`) in its run's face. Empty lists are left out. Runs may
  overlap: the editor adds them in order, each below those before it (a card's box face under its text's faces).
- **Faces by `FaceId`.** Rust never spells a drgnx face as a string: it writes `FaceId::TextMuted.name()` (or a
  family's `FaceId::AGENT[i].name()`), from `rodd::faces` (see
  `docs/develop/design-system.md`), so a renamed or removed face is a compile error. `RowBuilder`
  keeps its `&str` API; the standard faces (`default`, `bold`, `error`, …) are left as words.
- **The kit.** A view builds a kit component (`rodd::kit_gen`'s tables) with `rodd::kit`: a `Comp` (JSON
  `{"c": "row", "kind": "tree", "depth": 2, "twisty": true, "text": …, "state": "selected", "action": {"kind", "args"}}`)
  and a `KitEnv` (`ViewEnv::kit()`: the env's scale, whether it is a terminal, its `glyphs`, `ascii` and `density`) go through
  `kit::expand(&mut builder, &kit_env, &comp)` (inline, onto the row being built) or `kit::expand_rows(&kit_env, key,
  &comp)` (whole rows, keys `KEY/0`, `KEY/1`…). Pads are `RowBuilder::pad` spaces of `floor(logical × scale + 0.5 +
  1e-9)` device px per part; on a terminal, characters, and glyphs in the env's form (else Unicode, `kit::GLYPHS`; a tab's icon from the whole table, `kit::ALL_GLYPHS`, in ASCII when the env says `ascii`);
  the runs are the component's kit face and the state's under it (above it for a component with colours of its own,
  a button, chip or card: `RowBuilder::face_over`); an `Action` puts `drgnx-action` = `[kind, args…]`
  and `mouse-face` over the component, which the editor maps to the kind's one keymap. Besides rows the kit has `{"c": "agent-mark", "slot": 1-12, "handle": "Q"}` (the
  handle on its agent's colour) and `{"c": "progress", "kind": "bar"|"ring", "value": 0-1, "width": LOGICAL-PX}` (a bar
  of `kit::BAR_PX`-high spaces, the fill then the track, which the editor draws as images, or a ring glyph) and
  `{"c": "meter", "spent", "limit", "unit", "forecast": [P50, P90], "state", "size", "width", "text"}` (a budget against
  its limit; the hub formats `text`, the kit never converts a unit), each with its spoken label as `help-echo`
  (`docs/design/components/chips-and-keys.md`). The conformance test
  (`tests/kit_conformance.rs` over `test/fixtures/kit`) keeps the kit's expansion fixed.
- **Positions** are Unicode scalar indices into `text`, never bytes or UTF-16 units. `RowBuilder` counts them and merges adjacent runs of one face.
- **Ids** (row keys, image ids, item ids in props) go in arrays, never as JSON object keys, so no client interns them as
  keywords. A runstav test checks every method and event; the places that still map (an event's stored payload, the
  gateway's and runners' keys, history's cost by unit) are listed in it and wait for the wires' own plans. An image
  id is one string, `HASH-EPOCH`: the content's hash and the env epoch it was drawn for, so a new
  epoch (a theme change) never reuses an old tile.
- **A patch** `{view, class, hub, base, version, env_epoch, ops, images: [[id, svg]]}` moves one (view, display
  class) from version `base` to `version`. `ops` apply in order: `{reset: [row]}` (the view is exactly these rows),
  `{insert: {after: key | null, rows}}`, `{replace: [row]}` (each by its key), `{remove: [key]}`. `images` carries the
  images the rows name that the editor may not hold yet.
- **Styles and terminal state** (a terminal's view; `rodd::style`). A patch may carry `styles: [[id, {fg, bg,
  ul_color, bold, faint, italic, underline, strike, inverse, blink}]]`, each style sent once and kept by the editor
  until the next reset (a reset carries every style its rows name). A run names a style as the face `s:<id>`
  (`Face::Style`). A colour is `{ansi: 0..15}`, `{rgb: "#rrggbb"}` (program data, the 256-colour cube included, never
  a theme literal) or absent (the default); attributes are present only when true. `term: {cursor: [row_key, col,
  shape, visible], alt_screen, mouse_tracking, title}` (shape `block`, `block_hollow`, `bar` or `underline`; COL a
  scalar index) comes on a patch that changes them. Both are left out when empty, so other views see no change.

### The wire: envs, patches, resyncs (`view`)

> Switched off in the ratatoskr split (Wave 0b): only the terminals' `view/env`, `view/resync` and `view/ack` are served; the rest of the view wire is reference code, see `crates/hub/holl/src/view/REPLACED.md`.

The hub keeps, per (connection, view, display class), the env the editor sent, the version and rows it last sent,
and the images that editor holds (`view::Store`, pure, tested in every order of envs, rows, resyncs and restarts).
All of it is in memory only.

- **Methods** (user connections, sent on the editor's subscribed connection, which the patches come back on).
  `view/env {view, class, epoch, display, scale, fonts: [[role, file, index, px, ascent, descent, avg, space]], cell,
  width_px, palette: [[role, colour]], tty_widths: [[from, to, width]], tz, reduced_motion, hc?, glyphs: [[name, glyph]],
  ascii?, density?, tail?, badge?, attach?, rows_in_sja?, headless?}` keeps the env of (view, class) and builds its rows again.
  `hc` is true while the frame's theme is a high-contrast one: the Timeline then writes each
  Activity segment's kind letter and draws a Schedule bar's tail to p90 as an outline.
  `reduced_motion` in any class's env makes a followed Timeline scroll in steps (it stays until now reaches its end,
  then moves half its span; `work::trail::followed`).
  `width_px` is the window's body. `tail: [mark, control]` is where the view's buffer draws a row's tail after it (the
  Explorer's and the Buffers panel's), px from the right edge: the start
  of its git mark and of its control. A row ends its text short of what its tail always draws: the mark's place on a
  row with a git mark, the control's on a row whose control is always shown (a buffer's unsaved ●, every control on
  a terminal), nothing on a row whose control shows on hover only; such a row whose text reaches the control's place
  gets the `drgnx-row-tail-short` prop, and its tail leaves the control out (Glitnir paints it over the text on hover).
  `badge: [[file_each, file_limit], [folder_each, folder_limit], more]` is how wide the buffer draws the Explorer's
  who-is-here badge between a row's name and its tail:
  each agent shown takes EACH (a space and the widest mark, a file's with the widest initial), LIMIT shown at most,
  and MORE for the `+N` of the rest. A row with agents at it keeps that room after its name too (the row's `keep`),
  so name and badge end short of the tail, and count against the control's place for `drgnx-row-tail-short`. `glyphs` are
  the kit's glyphs as the class's frame draws them (ASCII on a terminal that is not UTF-8); `ascii: true` marks such a
  terminal, where a glyph the hub takes from its own whole table (a tab's icon, `kit::ALL_GLYPHS`) is drawn in its ASCII form; `density` is the user's
  (`compact`, `comfortable` when absent, `roomy`), which the kit's sizes follow (a tree level's
  indent), and a change of it is a new epoch. `headless: true` marks a view that the client only
  reads and never draws (git's letters): its rows are fitted to no window.  `attach: true` (the editor sends it with the first env of a new buffer) makes the hub
  drop a pair it already holds for the connection, with no `view/close` between (a buffer closed without its hook, a
  client restarted on the same connection), and start over: the rows go out whole, a reset from version 1.
  `rows_in_sja: true` says the editor holds the view's rows in Sjá, where they are drawn: the patches then go out on the
  raw `view-model` line as `{view, rows: PATCH}` (the patch whole), which Sjá's push takes without the client reading it, for
  every view (a terminal's view, `term:<id>`, says it on `term/open` and `term/attach`); the env of the pair decides
  each patch, so an env without it puts the pair back on `view-patch` events. `view/resync {view, class, version}` answers a reset (with `model: true`, a reset
  of the view's model: below). `view/glyphs {view, class,
  glyphs: [[role, char, px]], faces?}` answers the event `view-glyphs {view, class, ask: [[role, char]], faces?:
  [face], measure?: [[key, text, runs]]}`: `faces` says how each face asked draws (`{face, role, pad, file?, index?,
  px?, avg?, wght?}`, Fitting below); each `measure` is answered by `view/measured` with `[key, text, px]`. `view/measured {view, class, measured: [[roles, string, px]]}` is the editor's fit guard's report. `view/ack {view, class,
  version}` says the editor applied that patch (sent by a view type with `:ack t`; others may ignore it).
  `view/close {view}` forgets the view; a connection's views end with it.
- **The event** `view-patch` (a patch, above) goes by `Front::send_to` to the view's connection only.

**The rules** (one owner each). The hub and every client follow them:

- **The epoch is the editor's.** It numbers each (view, class)'s env, one more for every change of its look (fonts,
  scale, palette, display, widths, zone, motion); a width change alone keeps it. The hub echoes it as `env_epoch` on
  every patch and owns no epoch counter.
- **The hub owns `version`.** A patch's `base` is the version it applies to; `version` is one more.
- **The hub's instance id `hub`** is drawn at its start (a random number below 2^53) and is on every patch. The editor
  drops a patch whose `hub` is not its last reset's, and anything for a (view, class) before that pair's first reset.
- **The first patch per (view, class)** after a `view/env` with a new epoch (or the first env) is a `reset`; a
  `view/env` with the same epoch is answered by what changed (a resize: `replace`s of the rows whose fit changed).
- **No env, no rows:** a hub with no env for a (view, class) builds nothing for it. A restarted hub holds none until
  the editor sends its envs again, so its first patch is a reset with a new `hub`.
- **Held and stale patches** (the editor's side). A patch with an epoch behind the editor's is held and the view dims;
  a reset drops every held patch. A patch whose `base` is older than the editor's version is dropped silently. Only a
  `base` newer than the version, an unknown `base` or an image the editor lacks sends `view/resync`, at most one
  outstanding per (view, class).
- **A stream is a row stream.** A stream method (`search/run`, `search/files`, `explorer/subscribe`) is a (view,
  class) row stream like any other: a reset per new query, then inserts. A cancelled query's late patches carry an old `version` and are dropped.
- **Images:** a reset carries every image its rows name; any other patch only those the editor was not sent.
- **View options** (`view::ViewOpts`, set by the view's builder; the test hook `__test_view_rows` takes `ack` and
  `epoch_reset`). **Acknowledged** (`ack`, a terminal's): at most one patch is in flight per (view, class). Rows built
  before the editor's `view/ack` of the version sent wait, the newest winning, and go as one patch on that ack; an ack
  of another version releases nothing. A `view/resync` answers a reset of the newest rows at once (it is then in
  flight), and a reconnect starts afresh, so a lost ack never stalls the view. **No epoch reset** (`epoch_reset`
  false, a terminal's: its faces repaint in the editor): a new epoch is answered by a diff, and the editor applies a
  patch of an older epoch instead of holding it. A terminal view's resize is a reset, sent by its builder. Views with
  the default options (`ack` false, `epoch_reset` true) behave as above.
- **Styles in the editor:** a run naming a style the editor lacks (not in a reset) sends `view/resync`. An ansi
  foreground is the theme's terminal colour N itself, so a theme change shows on rows already drawn; the other
  attributes, program colours and ansi backgrounds become one style per distinct value, from an LRU of 4,096 per view.
- **SVG images** (lanes, band tiles, chips) are drawn with `rodd::svg`, which takes palette roles, never colour
  literals: each colour comes from the env's `palette` (the theme's faces), a role the palette lacks is drawn in `currentColor`, and a palette value that is not a `#hex` or a
  colour name is never written. An image's id is its content hash and the epoch it was drawn at, so a theme change
  never reuses an old tile. `rodd::image::ImageSet` keeps a (view, class)'s images and picks the ones a patch
  carries.

### The native view model (`view-model`)

> Switched off in the ratatoskr split (Wave 0b): not compiled, kept as reference until the Living Document UI replaces it; see the `REPLACED.md` next to the code (`crates/hub/holl/src/view/`, `work/`, `einherjar/src/session/`).

A view whose keys move a selection (the Work map first) also sends its **model**: what the editor's replica (Sjá) needs to answer every key in-process, never from the hub. The hub keeps, per (connection, view), the model
and version it last sent (`view::Store`'s models, `view::model`), and sends what changed as the event `view-model
{view, hub, base, version, reset?, model}`:

- **One line, unparsed by the editor.** The line starts `{"event":"view-model"` (the event writer, `runstav::wire::Event`,
  puts `event` first) and `model` is a JSON object, `{"ops": [...]}`. The editor routes the line by that prefix,
  before any parse, and hands it whole to Sjá, which reads the envelope and the model; the client
  never makes host-language data of it. Unframed, the line's chunks are held as they came until its newline and joined once
  (a model of megabytes is not copied chunk by chunk). Every publisher (the map, the trail, the board, the panel, Search, the Explorer, agents
  here, extensions, a terminal's Find) writes it through `view::model` or as an object. The ops are Sjá's wire: `reset {descriptor, nodes, edges, lists}`, then `edges
  {remove}`, `remove [id]`, `nodes [node]`, `edges {add}`, `list {name, ids}` (a list that went is sent empty). A
  changed descriptor is a reset.
- **Windows.** A list longer than its builder sends whole is a window `{total, from}` of it. `view/window {view, list,
  from}` (user) asks for the window from FROM (a position in the whole list): the hub keeps it per (connection, view,
  list) and the view's builder (a trail's `steps`, a search's or an Explorer's `order`) sends its model again with
  it, a diff that says the list whole (and, for a trail, its rows). A search that has not grown since its last model
  sends the move alone (`Sent::move_window`): the ids the new window drops, the nodes it adds (only those are built;
  no node is compared) and the list, so a move costs what it changes. When the two windows share entries, the
  entries both hold are not looked at either: the ids dropped are the old list's ends and the parents outside it (as
  the last move left them; found by one scan after any other change), the nodes added the new list's ends and parents,
  and the list is spliced in place (a 2,000-entry step of a 20,000 window: 5–6 ms, was 11–12). Its answer is false for a view no such builder
  holds. A view's from goes when its model starts again (a subscribe), when it closes and with its connection; the
  editor moves the window a step past the key that stopped at its edge (half the window, at most 2,000), or centres
  it on a `walk-to`'s entry.
- **The model goes first.** A builder writes the model before the rows built from it (`work::map`'s `publish`), and
  each `view-patch` carries `model: N`, the version its rows were built from; the editor applies its queued models up
  to N at the draw. A change only the model sees (a field the rows don't show) sends a model and no patch.
- **Resets.** The first model after a `work/map/subscribe` (the editor starts a new replica: version 1), after a
  hidden view is shown again (`work/map/set {shown}`), and the answer to `view/resync {view, model: true}` (CLASS is
  not read) are resets, and say so in the envelope (`reset: true`); a subscribe's reset has `base` 0. A hub restart is a new `hub`, and the subscribe that follows starts at a reset; the ids are the
  items' own, so the same records give the same model.
- **Hidden views get none.** A view hidden by its editor gets no model until it is shown again.
- **The selection is the editor's.** The hub's own selection only draws the chain's edges in the rows: `work/map/set
  {selected}` moves it, `{clear: true}` drops it; neither changes the model.

The Work map's model (`work::map::model`): scheme `links`; the chain kinds `came-from`, `edits`, `reads`, `runs-on`;
search over `label` and `task`; the lists `team`, `needs-you`, `outline` (`vegvisir::nav`) and `plans` (the plans
the view shows: the Board's scope is those on the selection's chain); classes `selected`, `match`, `chain`, `dim` (the
editor's faces by index); flags `needs-you`, `warn`, `live`; forms `graph` and `outline` (up and down walk the outline).
Each node is an item the view shows, with its `nav` links, `then`, `parent`, and the fields `label`, `state`, `task`,
its card's rect `x y w h` in layout units, what the review panel's summary reads (`done` of `steps`, `edit_files`
`edit_plus` `edit_minus`, `reads`, `conclusion`, `spend`, `minutes`; each when known, `work::map::model::card_fields`)
and `overlaps`, the agents it overlaps (ids, space-separated: the huddle key). Rows: `test/conformance/view-model/`,
`work/map-set-clear-drops-selected`; unit: `work::map::tests::map_model_carries_review_fields_overlaps_and_plans`.

A rows view is drawn in the form `work/map/set {outline}` asks (or `work/map/subscribe {outline}`: the editor keeps
the word and sends it again; row `work/map-subscribe-keeps-the-outline-asked-for`): `on` the outline, `off` the cards, `auto` (until one is
asked) the outline only where the cards do not fit or in a terminal; a new form is drawn at once, laid out as it is.
An open huddle (`runner::huddle`, waiting for the user or going on) is a needs-you card of every map, `huddle: CLASH`
about its two agents (`work::map::huddle_card`, kind `huddle`): on the strip and in the `needs-you` list, after the
other cards and the agents that need you, marking and covering neither agent (`vegvisir::nav::strip_entries`, one
order for both, so `g N` is the Nth chip; an entry about nothing shown holds its card's id; unit
`the_strip_and_the_needs_you_list_line_up`). A conclusion that changed since the view was last drawn marks its card `new` for 4 s of the hub's
clock (`NewMarks`; an item seen for the first time marks nothing); one wake per view draws it again when the oldest
mark leaves. Unit: `outline_follows_the_users_choice`, `open_huddle_is_on_the_strip_and_the_needs_you_list`,
`a_new_conclusion_is_marked_for_four_seconds`.

### Fitting: text to a pixel width

A builder fits each label to its segment's width with `rodd::fit` (the terminal: `fit_tty`, in columns). The
hub sums the advances of the font file the client uses for the role (`view/env`'s `fonts`), read with skrifa, and trims
with `…` to the width minus a slack of 10 px (`fit::SLACK`). The sum is an estimate: no shaping, kerning or hinting.

- **Cut and wrapped by measure, never by the cell.** A builder that cuts or wraps a text to its room does it in px
  with `fit::fit_in` (and wraps by `fit::width_in`), never by a count of chars at the cell's width: in a font
  narrower than the cell a char count leaves room free beside the `…`, which the scenes' width check reports as a row
  cut whose full text fits (the Flow's Rules and Detail tiles did). Buttons side by side go on as many rows as the
  width holds, less the slack (the Flow detail's actions).
- **Measured in the face it is drawn in.** A builder names the face, never a role: `fit::width_in` and `fit::fit_in`
  measure text in the font the editor says the face draws in. The hub asks once per (pair, face) in `view-glyphs`'
  `faces`; the editor answers with the role whose font the face resolves to in the view's buffer (`ui`, `text`,
  `caption`, `code`, `heading`, …; the role whose face draws a probe text as wide in that
  view, so a face that sets only colours draws in the view's default font),
  or, for a face with a font of its own, that font's file (as it draws merged over the view's default:
  `bold` in the agent panel is the UI family's bold, not the code font's),
  index, px, average and `wght` (the face's weight, for a variable font) under a role named after the face; and the
  ends of its box (`pad`: half what the box adds to the probe as drawn, so a frame that scales boxes is counted),
  which a run adds at each end. Until the answer comes a face
  measures as `ui`, and the rows are built again when it does.
- **No row wider than its window.** The hub fits every row it publishes (`rodd::fit_row`, in `Store::publish`
  and `publish_splice`), whatever its builder did: each segment (the text before the first stop, between two stops,
  after the last) is measured as drawn, each char in the font of the topmost run whose face sets one (a face that sets
  only colours draws in the font of the faces under it), images at their SVG's width, spaces at theirs, boxes'
  ends; a segment that runs past the next stop (the last: past `width_px`) is cut with `…` between grapheme clusters,
  to the stop less the slack (a terminal: in columns, no slack). A text that must be read whole wraps in its
  builder instead, measured with the same fit: the Outline's notice (`outline::rows_in`) goes on at its spaces in
  rows of its own (`notice`, `notice-2`, …). The row then carries `fonts: [[start, end, role]]`,
  the roles its chars were measured in (`ui` left out), and the editor's fit guard reports under the same key: the
  segment's roles in the order they first appear, joined by `+` (`fit_row::roles_key`,
  the client's guard uses the same key). A headless env (`view/env`'s `headless`) or a width of 0 fits nothing.
- **Too close to call, the editor measures.** A segment whose sum fits but comes within the slack of its end (the sum
  can be off by a few px: no shaping, kerning or hinting) is asked of the editor once (`view-glyphs`' `measure`: its
  roles key, its text and its runs from its start), which draws it in the view with those faces
  and answers with `view/measured`; the rows are built again, and that width decides from
  then on. The text asked is the segment's without its images' and spaces' placeholders (their widths are known and
  added), its runs moved to match. A builder's own cut (`fit::fit_in`: a Flow card's footer, a Run and Debug frame)
  asks the same when its sum comes within twice the slack of its budget, either side (a 90-char caption summed 9 px
  wider than the client drew it kerned, and was cut with room to spare); a face with a box is left to the row's fit. A text
  no wider than the ellipsis is never cut (the cut would draw no narrower).

- **Per grapheme cluster.** A cut never splits a cluster (a letter and its combining marks, an emoji ZWJ sequence, a
  flag). In a row, a cluster of several chars is asked of the editor whole (`view-glyphs`' `measure`: its roles key,
  its text, the row's runs over it), and its answer is its width from then on; until it comes, the cluster counts its
  first char's advance. Its chars' own advances would be wrong both ways: asked one by one (no font file, as on macOS)
  each had a width of its own, and the combining and ZWJ labels were cut 21 to 35 px short; the first char's alone
  ran 1 to 8 px over when the font did not join a ZWJ sequence. Outside rows (`fit::fit`, `fit::width_in`, a builder's
  own placing) the first char's advance stands; the row's fit corrects it.

- **Measured against a drawn width.** The sums are fixed in `test/fixtures/rows-fit-sums.toml` (written and
  compared by `rodd`'s `fit_sums_match_the_toml_fixture`) for 40-char Latin, digit and punctuation strings in
  Inter and JetBrains Mono at 11 to 16 px. The rounding with the smaller largest error is `fit::ROUNDING`: each
  advance rounded to whole pixels (largest error 4.0 px; the fractional sum's was 16.4 px, as the old client placed
  glyphs on whole pixels). The error must stay within the slack.
- **No I/O in the crate.** `rodd` measures through the `Measure` trait over bytes handed in, so the builders
  (vegvisir too) stay testable in every order. The hub's `view/fonts.rs` reads each file once when a `view/env`
  names it (at most 64 files, none over 64 MiB), and drops it when no env names it.
- **The editor's advances win.** Every char measured is asked of the editor once per (role, char) in `view-glyphs`;
  its `view/glyphs` answers are kept and the rows built again. The editor's advance is the one it draws: a hinted
  font's can be a pixel wider than the file's (Adwaita Sans at 12 px: a Flow button 6 px wider, a row 12 px, past the
  slack), so it wins over the file's sum, which stands in until it comes. A char with no glyph, or a role with no
  font file (as `font-info` often has on macOS), measures as the role's average until then. The editor measures each
  in the asked class's buffer on the frame that shows it, keyed by the font its face resolves to there (a buffer's
  remaps change it, and so does a window of another scale or default font). An advance is measured without the face's box (a chip's
  face): the hub adds the box's ends once per run, from the face's `:pad`. Caches are bounded: 4096 chars per font and per set, 1024 measured strings.
- **The editor's measurement wins.** The fit guard reports a line it measured wider than the hub fitted it
  (`view/measured`); from then on that width is used for that string instead of the sum (least recently used out).
- **A label's width is logical**, as every view's sizes are: a GUI class fits it, and puts its stop, at the env's
  scale in device px, rounded half up (160 is 320 at 2, 200 at 1.25). No segment runs past its stop after the guard,
  and none is cut more than the slack and one cluster (its widest, as drawn: an unjoined ZWJ sequence is several
  glyphs) short. Joined Arabic in a font without it is the known exception: its letters come per char from the
  client's fallback font, whose shaped (joined) forms are narrower, so the sum runs wide and the label may be cut up
  to about 26 px short at 80 px.
- **The terminal** counts columns with Unicode's widths, overridden by the client's width ranges (`tty_widths`).

### Models in the search answers: fingerprints and labels

Hrafn's vectors are keyed by the model's fingerprint (64 hex characters; `runtime.md`, "The fingerprint"), never by a
name. The answers say both: `search/query`'s `model` is the fingerprint of the model whose vectors took part and `label`
its name (`granite-embedding-small-english-r2`, a server's model id); `lag.model` and `search/status`'s `models[].model`
are fingerprints (`models[].label` is set when an embedder of this hub states that fingerprint now); `search/status`'s
`sources[]` is each fingerprint's chain of sources as tier 2's last pass left it (`model`, and `entries[]` of `id`,
`kind`, `state` and, when down, `why`; runtime.md, "The source chain"); `search/embedders`
gives `builtin.fingerprint` and `builtin.label`, each server's `fingerprint` (none until it answers a probe) and `label`,
and `prefer`, a fingerprint. The MCP and CLI clients print the label where they printed the model.

### Text search as rows (`search/run`)

> Switched off in the ratatoskr split (Wave 0b): not compiled, kept as reference until the Living Document UI replaces it; see the `REPLACED.md` next to the code (`crates/hub/holl/src/view/`, `work/`, `einherjar/src/session/`).

The Search view's results are a row stream under the rules above (`crates/hub/holl/src/view/search/`:
`mod.rs` the runs, `rows.rs` the rows and the model, `run.rs` the match ids, the carried unticks and the files'
snapshots; the search itself is `hrafn::grep`).

- `search/run {view, root, search, ignore?, off?, context?, count?}` takes a `SearchSpec` (as the saved searches below): a Text query
  (`{mode: "text", text, case?, word?, regexp?}`; Symbol and Meaning below), `replace?`,
  `scope?` (none or `project`; `file` with one file in `files`; `open` with the editor's open files in `files`; a git
  scope, [below](#git-scopes-searchscope-bases)), `include?`, `exclude?`; `root` must be a folder. A list of files
  (Open, a git scope) is searched alone, the globs narrowing it (`hrafn::grep`: a name glob names any part of the path,
  one with a slash the path from the root; a list goes to the searcher a thousand files at a time; files outside the
  root are not searched). It stops the view's earlier search, records the search as recent,
  sends every class of `view` a `reset` of no rows at once (Text and Pattern; Symbol's and Meaning's go with their first rows, below), and answers `{run}`, the run's number. A thread then runs
  ripgrep (else `git grep` in a repository, else `grep`) and sends, as each file's lines are complete, one `insert`
  after the last row: the file's header row `f:<file>` and one row `m:<run>:<n>` per match (`n` from 0 in the run's
  order; the id is opaque, the row's props name the match). `<file>` is the path relative to `root` when it is under
  it, else whole (`key_path`; the editor's `drgnx-replace--key-path` names it the same way): a window move sends
  thousands of ids, and whole paths in them were most of its bytes. A class whose env changed meanwhile gets a
  `reset` of every row so far instead. The event `search-run-done {view, run, files, matches, error?, off?, scope?}` ends the
  search; a search a newer one stopped sends neither rows nor the event, so a late row of an old query never reaches
  the view (and the editor drops one by `base` as well). `count: true` sends only that event: no model, no rows, no
  context labels, and the search is not recorded as recent (a pinned saved search's live count, on a view id of its
  own, `<view>~pin<N>`).
- **Symbol and Meaning** (`view/search/modes.rs`) ask the index on a task of their own and, once it answers, send
  each file as it is read (off the runtime, in the order shown), then `search-run-done` (its `error` is the index's
  refusal, e.g. no index yet). The first file (or the end, when none came) goes as one patch: the `reset` with its
  rows (and the run's model), after `{run}`. (Holding the whole first window instead put a Symbol search's first
  rows at 55–70 ms, p50, against 26 ms: a name's files are read one by one.) The
  client draws that patch at once rather than a frame later; the files after it go as Text's do. The view keeps the
  previous search's rows until then. Symbol (`{mode:
  "symbol", name, case?}`, case on by default) is `search/usages`' answer: the files that define the name first, each
  definition's line and then the file's uses in line order, then the files that use it in the index's rank (at most
  100), each line's whole-word occurrences of the name a match (the line read from disk; a definition whose line lacks
  the name is a match of nothing at its start). A definition's row is its kind's icon (`ƒ` function or method, `◇`
  type, `#` macro, `≡` variable or constant, `•` else; face `drgnx-replace-kind`, the kind on hover) and its
  signature, the name lit as a match; with `context`, the uses inside a definition follow one label row of it (as
  Text's), the definition's own row standing for its label. Meaning (`{mode: "meaning", question}`) is
  `search/query`'s hits (code scope, at most 100, re-located in the files as they are now): one match per hit under
  its file, a row of a four-cell score bar (the hit's share of the best one, in eighths; face `drgnx-replace-score`,
  the score on hover), the hit's symbol (face `drgnx-replace-kind`; else its first line) and its first line, and
  `(moved)` when its lines moved since indexing. Both kinds of row keep a match row's tick box, `drgnx-replace-match`
  and id. Both modes are read-only: a non-empty `replace` is refused at `search.replace`; scopes, globs and the open
  buffers do not apply.
- **Context labels** (`context?`, default true; the editor sends false when `drgnx-search-context` is off): the thread
  that reads each file for its snapshot also parses it once (`search/context.rs`, Hrafn's definitions; code languages
  only, none past 2 MB; an open buffer's text the same way; with labels on, up to 4 reader threads take the files as
  grep finds them, so the parses overlap) and gives each match its innermost definition. A label row
  `c:<run>:<n>` (`  ƒ name`, face `drgnx-replace-ctx`, the names around it in `help-echo`) goes above match `n` when
  it is the first of its definition in a row; a top-level match gets none. A label is a row, not a node: no tick, no
  `drgnx-work-id`, not in the model, not a stop for Next Match; the window and `upto` count it among the rows. The
  index's outline is not used yet (a file is always parsed), and the match nodes carry no `ctx` field yet.
- **Grouping** (`group?`: `file` (default), `tree`, `symbol`; `sort?`: `path`, `count`, and through `search/group`
  only `rank`; `search/group {view, group, sort?}` regroups without searching, `view/search/group.rs`). `rank` asks
  the project's index once per run for the files' unpersonalised rank in Hrafn's map (`hrafn::graph::file_ranks`;
  a folder sorts by its files' ranks together; `search/run` refuses it, since it waits for the index, so the editor
  sends it as a regroup right after the run). `search/fold {view, node, open}` folds a `d:` folder in Folders: its
  row stays (`▸`, a `drgnx-replace-fold` property on the chevron), the rows under it go, the model keeps every
  node; `upto` to a row under it opens the folders above it, and a regroup opens all. A regroup re-parents every
  node, so its model goes as a first window of 2,000 entries (`FIRST_MODEL_WINDOW`) with the first window's rows;
  once those are drawn the editor asks for the whole window (`view/window`), which drains after them (spec §8's
  50 ms is the first window's). Files in the run's order need nothing; any other
  grouping or a sort builds a layout of the run's files (every row in order with its parent node), again only when the
  files change. Folders: a tree by path, folders before files, one-child chains joined, `d:<path>` nodes (kind
  `folder`, a `count` field) parenting their folders and files. Symbols: each file's matches under `s:<path>:<start
  byte>:<end byte>:<name>` nodes (kind `symbol`, `path` the file's, so a match still finds its file on its parent),
  in the file's order, `s:<path>:top` "(top level)" last; no label rows. Rows step two columns in per level. While
  grouped, each file found sends the rows and the model whole (diffs) at most once per `model_every`, and the end
  sends what waited. A regroup sends the model from its start and the first window of rows; the match ids stay, so
  Sjá's ticks do. The editor ticks a group's every match under it (walking `order` by parents) and Next Group follows
  `down:file`, or `down:symbol` in Symbols.
- **Unticks carried across runs:** `off` is the ids of the last run's matches the editor's user unticked. The hub
  turns each into its match's key, a digest of the file, the text before and after the match, the match, its column
  and end; not its line, so a line added above a match keeps it. A key two matches of a run share is dropped, and
  both come back ticked. At the end `search-run-done`'s `off` is the new run's ids with those keys (absent when
  none), and the editor unticks them. A run stopped before its end hands what it carried to the next run; the
  skipped list of Replace All (`search/grep-skipped`) ends the carry.
- **Snapshots:** the run records each file's size, modified time, inode and, up to 16 MiB, an xxh3 of its bytes, read
  in the search's thread outside every lock; for a buffer's text (below), its size, xxh3 and the buffer's tick.
- **Open buffers:** `search/buffer {view, path, tick?, text?, large?, mirror?, version?}` → `true`. With `mirror` (and no
  `text`) the editor sends no text: the hub reads the edit history's mirror of the tracked buffer
  (`editor::mirror_of`), once the mirror's version has reached `version` (the editor's drain counter after it handed its
  changes over); until then, or with no tracked buffer of the file, the answer is `false` and nothing changes. With `text`, the view's searches
  search it in place of the file at `path` (absolute) from now on: a run drops the file's matches on disk and, at its
  end, searches each such text (`hrafn::grep::search_text`, line by line with the fallbacks' regex) where the run
  would search its file (the File scope's one file, else under the root and searched by the ignore rules; the globs
  do not apply), outside every lock. The current run takes a text sent while it runs or after it ended at once: the
  file's matches are replaced in place with new numbers after the run's others (so no id sent names another match),
  a file the run did not list comes last, and one left with no match goes; the model and the rows go out whole as
  diffs, and a run that had ended sends `search-run-done` again with the new totals (no `off`). `large` (a buffer
  over the editor's threshold, or open as a large file) keeps the file's matches on disk and adds "open in chunks:
  searched on disk" to its header. Neither forgets the buffer (saved or killed): the next run reads the file. A
  view's buffers go when the view closes or its connection ends.
- **Row text:** a header is `[x] name` and, below the root, the folder in `drgnx-replace-dim`; a match is `  [x] ` and
  the text around it, with the match in `drgnx-replace-match`, or, when `replace` is not empty, the changed characters
  only: what the match and the replacement share at the start and the end shows once, untinted, and between them the
  match's part struck out (`drgnx-replace-old`) then the replacement's (`drgnx-replace-new`); after a regexp search `\1`, `\&` and
  `\\` in `replace` are the groups. Props: `drgnx-replace-box` on the box (the file, or the match as an object),
  `drgnx-replace-file` on a header, `drgnx-replace-match` (the match: `file`, `line`, `col`, `end`, `text`,
  `before`, `after`; positions in characters, `line` from 1) on a match row, and `drgnx-work-id` (the row's node id)
  over each row. The tick state is the editor's.
- **The model** (`view-model`, before the rows that name it; "The native view model"): a `tree` whose list `order`
  holds each file node `f:<file>` (kind `file`, open: flag `expanded`; fields `label`, the name, and `path`) followed
  by its match nodes `m:<run>:<n>` (kind `match`, `parent` the file; fields `label`, the text around it,
  and `line`, `col`, `end`, `text`; its file is the parent's `path`, sent once per file, not again per match). A
  search starts with a model of no nodes; each file's batch is a diff; a class's first env sends the model before its
  rows. Replace reads the matches it writes from these fields and the parent's `path`. Past
  20,000 entries (files and matches) the model holds 20,000 and `order` is a window `{total, from}`: the first ones,
  or from where `view/window` asked (a window that starts inside a file holds the file's node outside `order`). A new
  search starts at the first again.
- **The window** (the agent panel's shape, `agents/panel/look`): the hub keeps every match and Sjá's model holds them
  (so Next Match, Previous Match and Replace All, which read the model, act on all of them), but the rows sent are
  the first 200 (a file's header and its matches) and no more until the editor asks. A Text or Pattern search keeps
  its files by path, component by component (`a/x` before `a-b/x`, as VS Code lists them), whatever order the walk
  finds them in (rg's threads and the file system: macOS's walk lists `b.txt` before `a.txt`), each file's lines in
  file order: a file after the last goes as an insert, one inside the rows (or any while the rows are stale) sends
  the rows and the model whole as diffs, at most once per throttle window (as a grouped search's) and at the end, and
  moves a block after it down; Symbol and Meaning keep their own order; the totals (files, matches) come with `search-run-done`. `search/grep-look {view, more?, fill?, upto?}` goes
  on: `more` is one window more (the editor's window neared the end of the rows), `upto` a row's key (Next or Previous
  Match went to a match beyond them): the rows up to it and 100 after it. A row more than 400 rows (`FAR`) past the
  rows sent comes in a block, the 100 rows before it, it and the 100 after, after a gap row (key `gap`, "⋯ N more"),
  never every row before it (SJA-ROWS-FAR-1: a jump past ~19,000 rows was one patch over the 16 MiB a client may have
  queued, and the hub dropped the editor); `more` then grows the block, an `upto` next to it grows it either way, and
  `fill` (the editor shows the gap row) is one window more before the gap; when those rows reach the block the gap row
  goes. Each look is the rows the editor should hold, sent as a diff (inserts where they go, the gap row's count
  replaced). A search still streaming fills the room a look made. The answer is `false` when the view has no search. A replacement's preview (`search/grep-replace`) patches
  the rows sent only.
- **The model's cadence:** a file's batch adds its nodes and ids to what waits, and the model goes out with each file
  while rows go out (the rows name the model they were built from), else at most once per 100 ms (`MODEL_EVERY`, the
  client's throttle: it applies a model no row names one frame after it comes when it was quiet,
  else one throttle after the last), and before `search-run-done` when anything waits. A send is what waited appended to
  what the editor holds (`Sent::append`: the nodes by id and one `splice` at the end of `order`, the ops `Doc::diff`
  would send, made from the batches alone, so the hub never rebuilds and diffs the whole model per send). The whole is
  sent, and diffed, for a run's first batch and when the editor's model is not this run's up to what waits (a reset
  due, a class's env that arrived); `Doc::diff` sends any changed list as the splice of what lies between its common
  prefix and suffix, or whole when that is shorter or when its total moved by other than the ids added less those
  removed, which is how Sjá moves a window's total. A window whose `from` moved over the same total goes as at most
  two splices that name the new `from` (the ids after the part both windows hold, then those before it; Sjá sets
  `from` and keeps the total), or whole when the windows share no ids or that is shorter. Past 20,000 entries the list is a
  window whose total grows with no id to carry it, so each send is the window whole, sent when the search has doubled
  it, while rows go out and at the end. What waits goes with the next batch or at the end: a search whose files come
  more than 100 ms apart sends each with the next. Measured at 10k matches in 100 files (pinned lab): six model lines;
  rebuilt and diffed per batch the hub took seconds and the models came over 4.7 s instead of 0.9 s; appended per batch
  with no throttle each line woke the editor for a pass that redrew nothing, 1.3 times the editor CPU with framing on;
  coalesced, 0.84 times the doubling cadence's CPU with framing on and 0.82 times off.
- `search/grep-replace {view, replace}` changes the replacement the rows preview: the hub patches the rows that
  change (`replace` ops) and searches nothing again.
- `search/grep-skipped {view, skipped: [{id, why}]}` is what Replace All left: the search stops, its files and matches
  become the ones named (each row shows why after the match), and the model and the rows go out as diffs.
- `ignore` is `index` (no dot paths, no secret-looking names, the filters of the index) or `real` (only what
  `.gitignore` files and the globs name). Without it the setting `search.ignore-rules` decides (`index` by
  default); it is a runtime setting, so the hub reads the user's value.

### Search writes (`search/edits`, `search/apply`, `search/undo`)

> Switched off in the ratatoskr split (Wave 0b): not compiled, kept as reference until the Living Document UI replaces it; see the `REPLACED.md` next to the code (`crates/hub/holl/src/view/`, `work/`, `einherjar/src/session/`).

The Search view's one write path (`crates/hub/holl/src/view/search/edits.rs`, `apply.rs`): Replace All,
Replace This, Undo Replace and Symbol mode's rename go through it, so a write never lands behind an open buffer.

- `search/edits {view, ids?, off?, replace?, edits?, root?}` makes the edit set: the matches of the view's search (all
  but `off`, or only `ids`; `replace` when the fields have one the run was not told yet), or `edits` the caller gives
  (`{path, line, col, end_line?, end_col, old, new}`, ids `e:K` in their order; `root` required). Per file it reads the
  text (a buffer's text sent with `search/buffer` in place of its file) and places each edit by line and character
  columns, checks its old text, and gives both ranges, character and byte. Skipped with why: an overlapping match (the
  first stays), a file changed since the search (size, mtime, inode, xxh3 of its snapshot), a buffer edited since,
  binary (NUL in the first 8 KiB), not UTF-8, over 16 MiB, open in chunks, gone. The answer `{change, files: [{path,
  source: disk|buffer, edits}], skipped}` names a change set the hub keeps (the last 20 per hub). With `lines` (an Edit
  Results buffer's changed lines, `{line_id, path, line, old, new?, eol?}`) the edits are those lines: `old` (one line,
  or several once a save split it) replaced by `new` joined with newlines, or with no `new` deleted with its newline
  (`eol` false, the file's last line: emptied); each is checked by its old text where it was ("its text changed"), not
  by the run's snapshot, so a buffer saved before keeps working; the change set's origin is `edit-results`.
- `search/edit-doc {view, context?, max?}` is the Edit Results document: each source line of the run's matches once
  (`{line_id: "l:K", path, line, text, kind: match|context, eol}`), `context` lines (0 to 3) around each match line,
  by file and line; past `max` lines (default 20,000; counted from the match lines first, so a huge search reads no
  file) it gives no lines and `over`, with `total`. A file that could not be written is left out with why, as
  `search/edits` would skip it.
- `search/handoff {view, ids?, off?, instruction, to: {new: {profile}} | {session: {id}}, hidden?}` (Ask an Agent,
  `view/search/handoff.rs`) hands the run's matches (`ids`, else all but `off`) to an agent: a new worker of `profile`
  in a worktree of its own from the project's HEAD (registered as a worker, so the Work space's review lists it), or a
  live session, which edits where it is. The brief is the instruction, the search and the replacement, then the
  matches by file as `path:line:col  in <definition>  <line>`, at most 300 lines or 32,000 characters (~8k tokens),
  then (while the Search view was compiled; its `search_results` MCP tool is gone with it) "N more", the files changed since the search, and the rule
  to edit only those places and say which were skipped. Paths the index never reads (dot paths, secret-looking names)
  are left out unless `hidden` and named in the answer, `{handoff, session, worktree?, ids, sent, more, hidden?}`.
  `search_results {handoff, page?}` is the drgnx-search MCP server's tool: 100 rows a page, to the session the
  hand-off went to only (the server's own session, never the agent's word), for 24 hours, 2 MB in all; each page
  names the files changed since. `search/handoff-state {handoff}` and the event `search-handoff-state` (after the
  agent's steps settle, until its session ends) say where it is: `phase` sent, editing or done, and the matches
  `done` (a hunk of the session's edit records near the match's line took out its line or its old text), `left`
  (its line is still there near its place) and `unknown` (neither: never counted done).
- `search/preview {view, path, off?, replace?}` is one file's part of the same edit set as a diff (the preview tile):
  the unified diff (1 line of context, so nearby changes in different definitions are hunks of their own; `similar`),
  its lines added and removed, the hunks (`old_start`, `old_lines`,
  `new_start`, `new_lines`, the ids of the matches in each) and, for a regexp search, each match's groups (at most 8,
  200 characters each, `null` for a group that matched nothing: the groups line), each hunk's `label` (the head of the
  definition its first match is in: its first line up to its name, `defvar drgnx-gateway--pending`, `pub fn queue`) and `kept` (the old file's lines of
  the unticked matches inside it), and what is skipped, with why. It reads the file and keeps nothing.
- `search/apply {view, change, open}` writes it (false when the change set is unknown or written already) and answers at
  once; the writes run in the background, a file at a time, each in its turn of the pair door's queue for that file
  (`einherjar/src/pair/door.rs`, a user turn: an agent's write to the same file waits, and the search waits for one in flight). A
  file open in an editor (the pair open set, or a path in `open`, the asking editor's visited files) goes to that
  editor as the event `search-apply {view, change, path, edits, ttl_ms, tick?}`; it answers `search/applied {change,
  path, applied, skipped, inverse, tick?, saved, not_open}` within `ttl_ms` (else every edit is skipped, "the editor
  did not answer"; a late answer is still recorded for Undo). `not_open` (no buffer visits the file any more) sends the
  file to the disk writer. Any other file is written on disk (`einherjar/src/pair/disk.rs`'s `replace`: a temporary file in the same
  folder, owner, mode and xattrs kept, fsynced, renamed over the file), and only when the file's bytes still hash to
  what the edit set read ("changed on disk since the preview") and nothing replaced it between the read and the rename.
  `search-change {view, change, origin: replace-all|edit-results|undo, undoes?, written, files, skipped, left}` ends it.
- `search/undo {view, change, open}` puts a written change set back as a new one (origin `undo`, `undoes` the change):
  a file written on disk is restored when its digest is still the one the write left, a buffer by its inverse edits
  when its tick is still the one the editor answered (else "edited since the replacement"); a buffer killed since gets
  its file restored on disk when it was saved. Files left alone are listed in `left`.

### Recent and saved searches (`search/recent`, `search/saved/*`)

The Search view's history, per project root (`crates/hub/muninn/src/search/saved.rs`). A search is a
`SearchSpec`: `query` (`{mode: "text", text, case?, word?, regexp?}`, `{mode: "symbol", name, case?}` or `{mode:
"meaning", question}`), `replace?`, `scope?` (`{kind, base?, changed_lines?}`; the open files of File and Open are
never kept), `include?`, `exclude?`.

- **Recent:** a view's search is recorded once it has stood for the typing pause (250 ms): the next search of the
  view, or a `search/recent` after the pause, records it; one replaced sooner is not, and an empty one never is. Newest
  first, each once (a search run again moves to the front), the last 50. `search/recent {root}` → `{recent}`.
- **Saved:** `search/saved/put {root, name, search, pinned?}` (a name of 1 to 200 characters, one line; the same name
  replaces), `search/saved/delete {root, name}` → whether there was one, `search/saved/list {root}` → `{saved,
  problems?}`: the hub's, then the project's, each `{name, search, pinned, project, shared}`.
- **Where:** the hub's state, `<state>/hub/search/<key>.json` (a digest of the root's path names the file; written
  whole through a temporary file and a rename, mode 0600). At most 64 projects stay in memory. A `search/run` never
  writes: when it records a search that changes the recent list, a thread of its own writes the file, one at a time,
  each writing the newest state (a write and its sync on the run's path held a key's reset past the next key).
- **The project's searches** are `.drgnx/searches.toml` (`schema = 1`), one `[[search]]` table per search:
  `name = "TODOs"`, `mode = "text"`, `query = "todo!("`, `case = true`, `scope = "changed"`, `changed_lines = true`,
  `include = ["*.rs"]`; keys `name`, `mode` (`text`, `symbol`, `meaning`), `query`, `case`, `word`, `regexp` (booleans),
  `replace`, `scope`, `base`, `changed_lines`, `include`, `exclude` (a string or a list of strings). The file is read as
  data only; a table that is not such a search, or has an unknown key, is left out and named in `problems`. They are listed after the hub's, `project: true`, read-only in the view; one with the name of a
  hub's saved search is not listed again (the hub's is, `shared: true`).
- `search/saved/share {root, name}` → `{path}` writes the hub's saved search into that file on the user's click: the
  `[[search]]` table of that name is replaced where it stands, else appended, every other byte kept (comments too); the new file is a
  temporary file beside it, synced, then renamed over it, with the old file's mode. A file the reader refuses is not
  touched (`invalid-params`).

### Git scopes (`search/scope-bases`)

Which files the Search view's git scopes search (`search/scope.rs`), read with the trusted git (`draugr::git`, a
read-only call): Changed is the working tree's modified, added and untracked files (`status --porcelain=v2 -z
--untracked-files=all`, ignored left out); Staged the files whose index entry differs from HEAD (their working-tree
text is what is searched); Branch the files changed between the merge base of HEAD and a base (`merge-base`, `diff
--raw -z -M BASE`) and the untracked ones. A rename is searched at its new path; deleted files and submodules are
counted, not searched; a linked worktree is its own top level; an empty list says why ("nothing staged"). Branch's
base when none is chosen is the upstream, else `main`, else `master`; a detached HEAD or an unborn branch has none, so
the view asks. Changed lines only (`±`) keeps a match whose lines meet an added-side hunk (`diff -U0`, against HEAD,
the index, or the merge base); a deleted-only hunk keeps nothing; a new file counts whole; Staged takes the
working-tree hunks of a file that also has unstaged changes. A git child, not gix: the workspace's gix has no
`status` feature, and Branch needs a merge base and a diff anyway.

- **In `search/run`** (`scope: {kind: "changed" | "staged" | "branch", base?, changed_lines?}`;
  `view/search/scoped.rs`): the list (and with `changed_lines` the added lines) is found on the search's thread, not
  on the request's path; until then the run searches no file, and an open buffer's text counts only when its file is
  in the list. `search-run-done`'s `scope` says what it searched: `{files, submodules, deleted, base?, why_empty?,
  needs_base?}` (`files` the list under the root, before the globs). A folder outside git, or git's refusal, ends the
  run with that `error`; a Branch with no base to take also sets `needs_base` (the view offers its menu). A match is
  kept by `±` when its line meets one of its file's added ranges (a buffer's text is held to the file's ranges on
  disk). Symbol and Meaning search the project whatever the scope.
- `search/scope-bases {root}` → `{current?, upstream?, default?, recent, detached}`: the Branch menu (the 20 branches
  most recently committed to, local and remote, without the current one).

### Git letters as rows (`git/letters`)

`git/letters {view, root, shown?}` reads the repository's status on a thread and gives the view the rows `f:<path>` (a
letter in its git face; ignored paths too, unless more than 20,000), `d:<folder>` (a mark for each folder in `shown` and
for `.` that holds a change) and `branch`; a later call sends only what changed.  When git cannot read the status (no
repository, git's ownership check, a missing git) the hub sends the event `git-letters-error {view, root, error}` to the
asking connection with git's first complaint, and the view keeps its rows; the editor shows it as a warning notice and in
` *drgnx git errors*`.  A root that is no folder is an `invalid-params` error of the call. The status read is also kept per (connection,
repository) for the Explorer's marks (`explorer/subscribe`, "Git marks").

Once read for a connection, a repository is **watched** until the connection goes or its view closes
(`view/close`): its gitdir (the index, `HEAD`, `packed-refs`; a linked worktree's own and the common dir) and the
common dir's `refs`, not recursive except `refs`. A commit, checkout, `git add` or branch move from a terminal reads
the status again once its burst is quiet for 50 ms (at most 250 ms after its first change) and git holds no lock it
took (a commit stalled on its ref's fsync is still one burst; at most 2 s after its first change, for a lock a dead git
left or a commit waiting in an editor), and sends what changed; a lock file's events and reads (the hub's own
`git status` runs with `GIT_OPTIONAL_LOCKS=0`) are not changes. An
Explorer listing that its watch relisted (a name made or removed outside the editor) also reads its repositories again.

### Vector packs (`search/export`, `search/import`)

The file format, the proof of possession and the warning are in [runtime.md](runtime.md#vector-packs).

- `search/export {root, out?, branch?, all_trees?}` → `{path, sha256, keys, warning}`: the vectors of the keys the
  folder's tree references (`branch`: the indexed checkout on that branch, else `invalid_params`; `all_trees`: every tree
  of the repo's store; not both). Without `out` the pack is `<repo>/.drgnx/packs/<sha16>.vpack`; a place outside the
  repo is the user's to name. `warning` says the file can recreate the code's text; a client shows it before the path
  (`drgnx search export` does). `invalid_params` when the cache has no vector for the tree yet.
- `search/import {file, root?, keep_all?}` → `{fingerprint, label, keys_in_pack, kept, skipped_unreferenced,
  already_had}`: `root` opens that project and brings its index current first. Only keys a repo store on this machine
  references are kept (every store file under the state's `code/` counts, open or not); `keep_all` keeps the whole
  pack and also takes a fingerprint no source here serves. `invalid_params` for a file that is not a pack, a format
  this build does not read, a fingerprint no source here can use (without `keep_all`) and a row of the wrong size.

### Managing indexing (`search/list`, `pause`, `resume`, `stop`, `delete`)

Every root's index has a state the user controls, kept in its store's `meta` (`index_state`: `on`, `paused`,
`stopped`), so neither a hub restart nor a file change undoes it (`search/manage.rs`, `Project::pause|resume|stop`).
`drgnx search list|status|pause|resume|stop|delete` are the terminal's clients.

- `search/list {}` → `{roots: [{root, id, state, why?, open, files, chunks, bytes}]}`: every store under the state's
  `code/`, open or not. With `counts: false`, `files`, `chunks` and `bytes` are 0 and nothing is counted. `state` is `idle`, `running`, `paused` or `stopped`; `why` (`{name, text}`) says what a paused
  root waits for: `user`, `battery`, `load`, `disk-floor`, `engine` or `no-embedder` (no source, none that answers its probe,
  such as a built-in model not downloaded, or one that failed). `engine` is the case where the `embed` chain names the
  local engine and it waits (on battery with `search.battery-gpu` at `pause`, no usable GPU, not installed): its
  `text` is "waits for the engine: <its reason>". A query's `vectors: not used` notice says the same reason in that
  case, and lists a `tei` or Ollama server as "did not answer" only when the chain names it (`Gateway::embedders`). The user's pause comes first: an automatic
  reason that clears never lifts it. `search/status` has the same `state` and `why`, and `tier2` says `load` or
  `disk-floor` while one holds.
- **The automatic pauses** (`search/host.rs`, read when something wakes tier 2: a user's call, the host's power event
  (`Project::host_changed`, from the host watch), the state's freed space (`Project::space_freed`), a store's pressure
  reading, the sources; never on an interval). The pure decision is `project/tier2.rs` (`Facts`, `decide`). A clock stays
  only where no event can end the pause, one one-shot with its reason in a `// timer:` comment: the disk floor (free
  blocks have no kernel event; 10 s doubling to 5 min), the load (30 s), the battery on a host with no power event
  (60 s), a transient IO error of a store (30 s doubling to 10 min). *Battery*: with `search.battery-engine` off, the local sources (the built-in model, the engine) wait for AC, unless
  `index now`. It ships as on, and as off where only `search.battery-gpu = "pause"` is set (`hattr`, `values_in`). On
  battery the built-in model's worker takes the measured device where both settings let the discrete GPU run
  (`engine_setup::builtin_gpu_on_battery`), else the CPU path. *Load*: the local sources wait while the 1-minute load average is above 2 per online
  CPU (the machine's CPUs, `/sys/devices/system/cpu/online`, not a container's share), unless `index now`.
  *Disk floor*: every source waits while the state directory's filesystem has less free than 2 GiB or 5% of it,
  whichever is more (`statvfs`), even for `index now`, since tier 2 writes vectors. Remote sources are never held by
  the battery or the load. A stand-in sysfs root (tests) holds `loadavg` and `statvfs` (`AVAIL TOTAL`) files.
- `search/pause|resume|stop {root} | {all: true}` → `{roots}` (the roots as they are after it). **Pause**: the batch in
  flight finishes and is written, then tier 2 holds (`Tier2::Paused`) until resume; queries answer from what is
  indexed. **Resume**: tier 2 goes on with the keys still missing, nothing done is sent again. **Stop**: tier 2 is
  cancelled now (a request in flight is dropped) and what it wrote stays; the watcher stays on, and the next change
  (tier 1 with files changed) or `search/index` goes on. A root that is not open gets the state written to its store and
  stays closed, except that a resume of one root opens it (it goes on now). The answer comes after the change is in the
  store. A call waits for what runs on that root at the time (at the longest its open). When it
  must wait, one `notice` for each root and call (key `index-wait:ID`) names the root and what runs: the project opens, the
  index is deleted, or another call on it. With `all`, one late root delays the
  answer and no other root, and a root that cannot be changed is an `internal` error that names it, after the others were
  changed.
- `search/bypass-deny {accept?: MARK, off?: true}` → `{state: "in-force"|"stopped"|"bypassed", problem?, mark?, holds?:
  "good-entries"|"last-whole"|"built-ins"}`: the user lets the search go on past a problem of their deny file
  (`drgnx search bypass-deny [--off]`). With no argument it changes nothing and says the state. `accept` is the mark of the
  problem that the user saw: a mark of another problem starts nothing, and the answer has the new problem and its mark. `off` ends
  the bypass; both together are `invalid-params`. The user's class only: an agent and the MCP tools are refused. During a bypass each
  answer that shows files has `notice` (`search/query`: a row `deny-list` of `notices`), which the MCP tools print as the last
  line, and `search/export` is refused. How it holds: [hrafn-index.md](hrafn-index.md). Conformance:
  `search/bypassing-the-deny-list-is-the-users`.
- `search/extra-gpus {answer: "use"|"dismiss"}` → `{gpus, changed}`: the answer to the one-time **extra-GPU notice**. When the engine
  is resolved and usable GPUs exist beyond the fastest, the hub sends one `notice` event (`key: "search-extra-gpus"`, `life: "condition"`,
  `level: "info"`, `command: "search-use-extra-gpus"`, `actions: [{"id": "search-dismiss-extra-gpus"}]`, the text naming the GPUs) once per run per set of
  GPUs, unless `search.gpus-noticed` already holds that set's key. The two editor commands call this method. Either answer writes
  `search.gpus-noticed` (the set's key) into the global overrides, "use" also writes `search.gpus` `"all"`, and the notice is cleared (`clear: true`).
  A different set of GPUs shows it once more. It is a notice, never a prompt: nothing waits on it. With no extra GPUs known the answer is `{gpus: [], changed: false}` and nothing is written.
- `search/delete {root, confirm: true}` → `{root, bytes, vectors, packs}`: the project is closed, then the files of its
  code store and of its change history, its `.drgnx/packs/` and the vectors only it held (`VectorCache::drop_holder`: a key another store holds stays) go.
  The hub's log says it (the root, the reason, what was freed); nothing else keeps a record of it. `confirm` must be
  true: the CLI asks (`[y/N]`, a terminal only) unless `--yes`. The hub deletes the index of a project whose root the user's
  deny-list refuses in the same way, at its start and at a change of the list, but leaves the packs in the project's folder.
- **Agents.** An agent reads the index with the MCP tools `code op=index` (`search/list`) and `code op=status`
  (`search/status` of the session's folder); no tool pauses, resumes, stops or deletes. The MCP search tools call only
  `search/query`, `symbols`, `outline`, `map`, `usages`, `results`, `list` and `status` (`mcp::MCP_METHODS`); both MCP
  backends refuse anything else ("… is not for an MCP tool"). On the wire every verb here is the user's class only.
  Conformance: `search/managing-an-index`, `search/an-agent-cannot-change-an-index`,
  `mcp/search-tools-read-the-index-only`.

### The vector server (`embed/serve-*`) and remote sources

The protocol, the token, TLS and pinning are in [vector-protocol.md](vector-protocol.md).

- `embed/serve-start {listen, plain?, no_embed?}` → `{url, cert_sha256?, token?}`: serves this machine's caches and its
  local embedders (the engine, the built-in model); a server already running is replaced. `token` only at the first
  start. `invalid_params` for an address that is not `ADDR:PORT`, plain HTTP off loopback, or a port that
  does not bind.
- `embed/serve-stop {}` → whether one ran. `embed/serve-token {}` → `{token}`: a new token, the old refused from the
  next request.
- `search/forget-pin {provider}` → whether a pin was kept: the `vectors` provider's pinned certificate is forgotten
  (its `kv` row deleted: `gateway::kv_del`).
- `search/packs-reload {}` → whether the parser set changed: the lock, the installed packs and the grammar libraries are read
  again and the hub's `Parsers` holder takes the new set (each store reads it at its next pass, and its language stamp
  makes that pass parse again). Nothing watches the packs: `drgnx packs install` calls this itself, and a hub not
  running reads them at start.
- **Spend.** Embeds are spend and lookups are free (MP-9): each `/v1/embed` this hub serves is a `spend` row with
  provider and agent `embed-serve`, and each request of texts to a trusted remote one under the remote's provider id
  (agent `hrafn`). Both through the gateway's ledger (`Gate::ledger`, `WorkLedger`), with the model's id; the protocol
  carries no token counts, so `input` is estimated at four bytes a token, and `cost` is 0.
- **Remote sources.** Each `vectors` provider of the table (`Gate::vectors`: id, URL, the token its `key_env` handed
  over, `trusted`) is a `RemoteVectors` source of every project the hub opens; the providers are part of the project's
  signature, so a change opens it again.

### Ranked file names as rows (`search/files`)

> Switched off in the ratatoskr split (Wave 0b): not compiled, kept as reference until the Living Document UI replaces it; see the `REPLACED.md` next to the code (`crates/hub/holl/src/view/`, `work/`, `einherjar/src/session/`).

Quick Open's and Find's candidates are a row stream too (`crates/hub/holl/src/view/files.rs`; the list
and the ranking are `hrafn::rank`).

- `search/files {view, root, query, n?, ignore?, name?, exclude?}` stops the view's earlier query and answers
  `{query}`. A thread then ranks the root's names and sends every class of `view` the `n` best (default 100, at most
  1000) as rows: the first query of a view a `reset`, a later one the patch from the rows it shows (the store's diff).
  The rows of the earlier query stay until the new ones arrive; a query a newer one stopped sends nothing.
- **The Explorer's Find** asks with `name: true` (only a basename that holds every word: the ranking's third tier is
  left out) and `exclude`, the Explorer's left-out names (exact or `*`/`?` globs, at
  most 256): a path any part of which is one is not listed. All of Find's filtering is the hub's.
- **The names.** In a repository, what `git ls-files -z --cached --others --exclude-standard` lists (a nested
  repository, listed as its folder, is left out); elsewhere a walk that follows no link, skips `.git` folders and
  applies every `.gitignore` it meets (a deeper file decides first, the last matching line of a file wins, `!` keeps,
  a trailing `/` names folders, a leading or inner `/` anchors to the file's folder). No file is read: binary, large
  and linked files are names like any other. The `ignore` globs of `.drgnx/search.toml` and `search.rules`
  apply (not the built-in defaults: a licence text is still found by name), and `ignore` as for `search/run` (dot paths and secret-looking names out under `index`, listed under `real`).
- **The ranking.** Every word of `query` (case-insensitive) is in the path; a basename that starts with the first
  word and holds them all first, then a basename that holds them all, then a path that does; shorter, then by path,
  among equals. A query checks its cancel flag every 4096 names.
- **Row:** the key and the text are the path relative to `root`; each word's first place (in the basename when it is
  there) is in `drgnx-quick-open-match` (the editor's face for it).
- **The kept lists.** The names of at most 8 roots are kept (by root, rule, globs and `exclude`; the one used longest
  ago goes).
  A root whose Hrafn project is open is listed again when the project's watcher reports any change (a tap of
  `Project::tap`, taken without opening the project); any other root is listed again for each new view, so the keys
  typed in one Quick Open rank one listing and the next Quick Open sees the files as they are.

### The Explorer's listing (`explorer/list`)

One folder's entries as plain values, for the Explorer's models in the editor (`crates/hub/holl/src/explorer.rs`;
the editor side is `app/src/explorer.rs`, [the UI](ui.md)). The hub makes no model or
row: the editor owns the open folders, the order it shows and its compact folders.

**A listing runs beside the connection's line** (below), in the order of the listings of its folder.

### Calls that run beside the line

A connection's line is read one call after the other. A handler that waits for a disk, a program or a long read runs
beside it, so that `ping`, a key in a terminal and every other call go on. `holl/src/turns.rs` (`lane`) is the one
place that says which methods do, and by which key: a terminal, a folder, a notebook, or `write`. All calls that write
a working tree or its repository (`git/*` writes, `history/revert/*`, `history/take` and `redo`, `review/*` writes,
`undo/start`) have the one key `write`, because one tree has many names and the line cannot resolve them. Calls of one key run in the order they were read; calls of different keys, and reads that no order
concerns, run together. Each answer carries the id of its call. At most 32 calls wait for one key and at most 128 of a
connection are beside its line; a further one is refused at once with `unavailable`, and did not run. Calls that only
queue, whose order matters, stay on the line, and so does each call that must pass a running one (`git/remote-stop`,
`undo/stop`, `notebook/interrupt`, `debug/run/stop`).

- `explorer/list {dir, offset?, limit?, exclude?, repo?, watch?}` answers `{entries, total, head?}`. `entries` is the window
  from `offset` (default 0), at most `limit` (1 to 20000, default 5000); each is `{name, folder, git?}`. `total` is how
  many entries the folder has, so a window knows what is past it. A folder that cannot be read is `invalid-params` at
  `dir`, with the reason in words (`no such folder`, `not a folder`, `permission denied`) for the view to show in place;
  an empty folder answers no entries and a `total` of 0.
- **The entries.** Folders first, then names in natural, case-insensitive order (`file2` before `file10`); a link to a
  folder is a folder. The names of `exclude` (at most 256, exact or globs with `*` and `?`) are left out and do not
  count in `total`; without it: `.git`, `.hg`, `.svn`, `.DS_Store`, `__pycache__` and `.#*`.
- **Names that are not UTF-8.** A name on disk may hold any byte, and JSON holds only Unicode. `dir`, each entry's
  `name` and the `dirs` of the `folders` change are path text (`runstav::path_text`): what is UTF-8 is written as it is,
  and each byte that is not part of UTF-8 as NUL and two upper-case hex digits (`caf`, byte `E9`: `caf\u0000E9`). No
  name holds a NUL, so no real name reads as such a byte. A client decodes it before it uses it as a path, and shows
  each such byte as U+FFFD. The order and `exclude` see the name as it is shown. `repo` is a plain path: it only asks
  for marks.
- **Git marks.** With `repo` (it asks for the marks; the editor sends the project's folder), each entry has `git` when
  git has something to say of it:
  `ignored`, `untracked`, `added`, `renamed`, `modified`, `deleted` or `conflict`. A file has its own mark; a folder its
  own when it is ignored or untracked, else the strongest mark of what is inside it; what an ignored or untracked folder
  holds takes the folder's mark; a folder that is a repository of its own is that repository's to mark.
  - **The branch.** With `repo` the answer has `head`: `{branch?, commit?, ahead, behind}`, from the same read of git. A
    checkout of a commit has no `branch`, and `commit` is the start of it (7 characters; on a branch there is none); a folder of no repository, and one whose repository was not read yet, has no `head`. A switch
    of the branch, a commit or a fetch that changes one of these is told as a change of the marks is. The editor lists
    the project's own folder all the time, and its status bar shows the `head` of that listing.
  - **Which repository.** The innermost one that holds `dir`: the nearest folder, `dir` or one above it, that holds a
    `.git`. So a project that is a subfolder of a repository has marks too.
  - **No wait.** The listing answers at once with the marks of the last status read (none before the first one). When a
    read ends, the hub publishes the `folders` change of the bus store `explorer` for each watched folder of that repository
    whose listing shows another mark than before (all of them when the branch differs), and the editor lists those again.
    So a file that comes and goes in an ignored folder lists no other folder again. A listing without `watch` has marks only while another
    one watches a folder of the repository.
  - **One status, one watch.** The hub keeps one status for each repository with a watched folder, in memory only, for all
    connections; one thread alone reads it, so one read of a repository runs at a time. The read is the trusted, read-only
    git (no optional locks, so it writes no index; no hooks, no fsmonitor program), with a limit of 10 s. When it fails,
    the entries have no mark, and the next event reads again (`crates/hub/holl/src/explorer/repos.rs`).
  - **What starts a read.** A folder that was not watched before, or was removed and made again; a change of git's own
    files (the git dir's index, `HEAD` and `packed-refs`, and the common dir's `refs`), so a commit, a checkout or a
    `git add` in a terminal; a finished write or a new or removed name in a watched folder that git does not ignore. A
    listing of a folder that is watched already starts none, unless the last read failed or a watch of git's files could
    not be made: then it reads and tries the watch again. A change of those files' attributes alone starts none (with a
    split index git sets the time of a file at each read).
  - **What no event tells.** A write in a folder that no editor watches changes the mark of the folder above it only at
    the next read. So does `chmod +x`: git counts it as a change, and it is no write.
  - **A repository that comes or goes.** When a listing finds a new `.git`, the watched folders below it are told and
    move to it. A repository that git is still making has its marks when its `HEAD` is there. One whose `.git` is gone
    tells its folders, which move to the repository outside it.
  - **Limits of a burst** (`crates/hub/holl/src/repo_watch.rs`). A burst is read once it is quiet for 50 ms. For git's
    events: at the latest 250 ms after the first one, and while git holds a lock that it took, when the lock goes, at the
    latest 2 s after the first one. For writes: at the latest 2 s after the first one, and no sooner after the last read
    than ten times as long as that read took. A git event does not wait for that. Each limit is one deadline that an event
    starts; a repository in which nothing happens has no timer.
- **Watching.** With `watch: true` the hub watches `dir` for this connection (`eitri::watch`, not recursive, so a
  closed folder's changes send nothing) before it reads the folder, so a change made once the answer is read is never
  missed. After a burst of changes (a name made, removed or renamed; a file's data does not count) is quiet for 30 ms,
  or 100 ms after its first change, the hub publishes one change of the bus store `explorer`
  (`{kind: "folders", dirs: [dir]}`, with the name the call gave; [the bus](bus.md)); an editor that follows the store
  lists the folder again. Listing the folder again with `watch` false or left out ends its watch. A connection has one
  thread and one watch per folder exactly while it watches a folder: the last one taken off, or the connection's end,
  ends them. A watch that lost events tells every watched folder. The hub keeps nothing across its restart; the editor
  lists its open folders again when it connects.
- **Ending a watch.** `watch: false` ends the watch of `dir` and does nothing else: the folder is not read, git does not
  run (the repository's status and watch go with its last watched folder), and the answer is `{entries: [], total: 0}`. That `total` does not say that the folder is empty. A client that
  wants the entries and no watch leaves `watch` out.

### Private files (`files/private`)

The editor's journal keeps nothing of the text of a private file once it is saved ([the streams](streams.md)), so the
editor asks which files are private. `files/private {paths}` (at most 1000 absolute paths, as path text) answers
`{files}`: a word for each path, in the order of the call (`crates/hub/holl/src/private.rs`).

- `denied`: the user's deny list keeps the file out, or its name is one of a secret file: the one list, `stig::secret`,
  that the search, the step snapshots, the chat's file gate and the sandbox read too. A link also has the name of the
  file, or of the folder, that it leads to. `auth.json` and `credentials.json` are secret at the top of the file's
  checkout and below a folder whose name begins with a dot (the place where tools keep their settings; the checkout's
  own folder counts); outside any checkout the name alone counts.
- `ignored`: git ignores it. The repository is that of the nearest folder above the file that holds a `.git`; a link is
  asked for by its own name and by the file that it leads to. A file that is in git's index is not ignored, also when a
  pattern names it.
- `normal`: neither. A file in no repository is judged by the deny list and its name alone. A file whose folder is gone
  is never `normal`. The change tool asks with the worktree that it works in: while that stands, a missing folder below
  it is one that is not there yet, and the deny list and git judge the path by the folders that are.
- `not-known`: the deny list or git gave no answer (a broken deny file, a repository that git cannot read, the limit of
  10 s), and nothing else says that the file is private. It never reads as `normal`.

No file is read, and a file does not have to exist. Nothing is kept between two calls: both lists change. No event says
that they did: the list of the deny file has a generation inside the hub that is not on the bus, and git's status is read
again only for a folder that an Explorer watches. The intake of the editors' journals asks the same function before it
keeps any text ([the streams](streams.md), "Files that the hub keeps no text of"). Equal questions to git that run at the
same moment (one repository, the same names) are one question (`holl::private::Questions`).

A chat in a project is held to the same words by its sandbox: on Linux it reads the project through a view that refuses
what is `denied` here ([gleipnir](gleipnir.md), "The private view"). It does not refuse what is only `ignored`.

#### Saved conversations of agents

The transcript of a session (`<state>/hub/transcripts/<id>.jsonl`, mode 0600) holds no text of a private file. The
hub's one writer of the file asks `files/private`'s function for each tool step and each answered question
(`einherjar::private_entry`): about the places of the step, its comparison, its input, the words of its command and the
names that its output says. Only `normal` lets the text through. A name that no folder can judge is private.

- A private step keeps its kind, the name of the file, its state and its time, and `private: true`. When a step is seen
  as private after a part of it was written, the hub writes the whole file again, with only the newest line of each
  entry, so no older line keeps the text.
- A search keeps its words and the number of its hits (`hits`), never its output.
- Other output, and the words of the agent and of the user, are written after the redaction of secrets. **A private
  text that a command prints without the name of its file can still be saved.**
- A manager agent (`transcript_slice`) and a hand-over get no secret, and "a private file" in the place of each
  private path.
- A file starts with `{"judged":1}`. A file from before has no such line: `agents/conversation/clean` writes it again
  once ([the Agents panel](agents-panel.md)). No file is deleted.

While the agent runs, the user sees the full text: the entries in the memory of the hub are not changed.

Two other keepers of text ask before they take it:

- **The history of an agent's work.** A step's claim and a write through the hub ask `files/private`'s function first. A
  file whose word is not `normal` leaves no text in the stream, the write still lands, and a notice of the stream names
  the file: no undo can change it.
- **The trees of the step snapshots** (`eykt::snapshot`, under `<state>/hub/checkpoints`). A tree is written only
  through `Checkpoints`, which holds the folder and the rule of what its trees must not hold
  (`holl::private::checkpoints`: the deny list; secret names are in the fixed excludes of the module). A file that the
  rule keeps out is in the tree as a commit entry that names no commit: it has no bytes, and a restore, a revert and a
  redo leave it as it is and list it as `protected`. While the rule cannot answer, no tree is taken. The debugger's
  launch snapshots, forks and bisects use the same folder and rule.
- **A file with a secret inside** (`stig::secret::content`) has such an entry too, with an id that says which bytes
  it had, so that a change of it shows; a restore lists it as left for a password or key. New objects of a tree are
  written to a folder of their own (`new-*` in the shadow repository) and only those of judged files without a secret
  go in; the index takes its place only then. A blob is judged once in the life of the hub (by its id). When it
  cannot be judged, no tree is taken. Trees written before this rule stay as they are.
### The Explorer's listing as a tree (`explorer/subscribe`)

> Switched off in the ratatoskr split (Wave 0b): not compiled, kept as reference until the Living Document UI replaces it; see the `REPLACED.md` next to the code (`crates/hub/holl/src/view/`, `work/`, `einherjar/src/session/`).

The Explorer's folders, listed by the hub as a model and rows (`crates/hub/holl/src/view/explorer.rs`).

- `explorer/subscribe {view, roots, expanded?, compact?, indent?, exclude?, only?, window?, around?}` stops the view's earlier listing and answers `{listing}`. A
  thread then reads each root (1 to 16 existing folders) and, inside it, each folder of `expanded` (at most 10000, no
  trailing slash) that is shown, and sends the view its model (`view-model`), then its rows to every class: the first
  listing a reset, a later one the difference. The editor opens or closes a folder by asking again with the new set,
  without waiting; a listing a newer one stopped sends nothing. A folder that cannot be read has no entries.
- **Watching.** After its listing the thread watches every folder it read (the roots, the open folders and the
  middle folders of a joined row; `eitri::watch`, one folder each, not recursive, so a closed folder's changes send nothing)
  until `view/close`, a Find's listing or the connection's end, which stop it through its channel (the watcher goes
  with the thread; nothing polls). A newer subscribe of the view goes to the same thread, which lists again at once
  from the folders it has read (only a newly opened one is read from disk; up to 64 closed ones stay read and watched,
  so opening one again reads nothing) and always sends the result: no change falls between two watchers. A burst of changes (a name made, removed or renamed; a file's data or metadata does
  not count) is read again once it is quiet for 30 ms, or 100 ms after its first change: only the changed folders are
  read, the others come from the listing's own copy, and the model and rows go out as for a listing when the entries
  differ. A watch that lost events reads every folder again; a folder that cannot be watched (the inotify limit) is
  tried again at the next relisting. The editor adds no watch of its own on this path.
- **The entries.** Folders first, then names in natural, case-insensitive order (`file2` before `file10`); a link to a
  folder is a folder. The names of `exclude` (at most 256, exact or globs with `*` and `?`; the editor sends
  the user's setting) never show; without it `.git`, `.hg`, `.svn`, `.DS_Store`, `__pycache__` and `.#*`.
- **Find** sends `only`, the files it found (at most 5000): the listing is those files under the roots with every
  folder above them open, made from the names alone (nothing read from disk) and not watched. The model's descriptor
  names the class `ticked`: the editor's marks are Sjá's ticked set. With
  `compact` (default on), an open folder whose only entry is a folder shares its row with it (`src/app`, the node being
  the last folder); the chain ends at the first closed folder, which is not read.
- **The model** is a `tree`: one node per row, its id the path (a root's without the trailing slash), kind `root`, `dir`
  or `file`, its parent the row above it in the tree, the flag `expanded` on a root and on each open folder, and the
  fields `label` (as shown; a root's name in capitals), `path` and `dir` (1 or 0). The list `order` holds the rows in
  pre-order; past `window` entries (50 to 20,000, default 20,000; the editor sends 150)
  it is a window of the first ones, or from where `view/window` asked (with the folders above its first entry as nodes
  outside `order`). The rows hold the window's entries only, so opening a folder of thousands costs a window: a
  `view/window` sends the model and the rows again, the rows it dropped removed and the ones it added inserted. The
  client moves the window on a key at its edge and on a scroll within a page of the rows' ends (half the window), and
  after a draw that leaves a window at the rows' top or end. `around` (a reveal) names an entry the next listing's window must
  hold: when it falls outside, the window starts at the root while the entry fits in the first window (the tree above
  it shows), else it moves to hold the entry a quarter of the way down. A window that starts below the root draws the
  folders above its first entry (root → … → parent) as its first rows, outside `order`, so a deep reveal never shows
  a slice with nothing above it (`window_shown`). Each path is listed once: a root given twice
  is listed the first time only, and a root inside another is its own top row, not listed again inside that one.
- **Row,** per display class (`view/env`): the key is the path. On a terminal, the indent guides (`│ ` per level below
  the first) and the chevron (`▾ `, `▸ `, or two spaces for a file) in `drgnx-explorer-guide`. On a graphical display
  the look-fix layout (window-dark.html `.row`), sizes in device px at the env's scale: a space of `indent` (default 12,
  the density's `tree-indent`) per level below the first, the chevron as an image (a space for a file), 6 px, the folder
  (open or closed) or file-kind icon as an image, 6 px. The icons are drgnx's Lucide files, 16 logical px, stroke 1.6, in
  `currentColor` (each image sent once); a file's kind is its exact name's in `etc/icons/files.toml`, else its extension's. Then the name in `drgnx-explorer-root`,
  `-directory` or `-file` (`drgnx-git-ignored` when ignored), a control character as `^X`; the path is the
  `drgnx-work-id` over the whole row. A listing with one root makes the root's row `invisible` (the island's header
  names it).
- **Git marks.** The hub keeps each repository's last status read on the connection (`git/letters`) and puts the
  `drgnx-git-status` of each entry on its name: a file's own, a folder's strongest change inside it (untracked as
  added), an untracked or ignored folder's on everything under it; ignored ones carry none. A read that changes a status
  draws the connection's listings again (only the changed rows go out). The editor draws the mark at the right edge with
  the ⋯ control.
- **Who is here.** Each time the connection's presence subscription (`agents/presence/subscribe` with a view) draws
  who is here, the hub keeps its paths' ordinals for the connection and puts `drgnx-agents-here` (the ordinals, a
  list) on the name of each entry an agent is changing, or holding such a file inside; a change draws the listings
  again. The editor makes the badge (the marks and colours of an ordinal are the
  display's) and draws it after the name, before the tail.

### The Buffers panel's rows (`buffers/set`)

> Switched off in the ratatoskr split (Wave 0b): not compiled, kept as reference until the Living Document UI replaces it; see the `REPLACED.md` next to the code (`crates/hub/holl/src/view/`, `work/`, `einherjar/src/session/`).

The Open list's rows, built by the hub from what the editor says is open (`crates/hub/holl/src/view/buffers.rs`;
the native Open list is a lane V row, `docs/specs/drgnx/2026-12-21-classic-views-v1.md`).

- `buffers/set {view, ops}` applies OPS in order to the (connection, view)'s open buffers and answers `true`; every class
  of the view then gets the rows that changed (the first set a reset). An op is `{op: "reset"}` (none open: the editor
  puts its whole set after it, at attach and after a reconnect), `{op: "put", id, name, file?, modified?}` (a new id goes
  last in the open order, a known one keeps its place: a rename or a save never moves a row), `{op: "modified", id,
  modified}`, `{op: "remove", id}`, `{op: "scope", ids}` (only those buffers on rows, in the open order; `null`: all)
  and `{op: "filter", text}` (only names holding TEXT in any case; `null` or empty: all). At most 50,000 ops; ids are 1
  to 64 bytes (the editor's `bN`, N counting up as buffers are first seen).
- **When it is sent.** From the change bus's edges only (`buffer-set-changed`, `modified-changed`, a window or tab
  change for the scope), coalesced into one call when the command loop is next idle; an unsaved flag goes as a
  `modified` op on its flips, never per keystroke. Nothing goes while a mouse button pressed in the panel is held.
- **A row** is two characters of room (on a graphical display a space, then the file's icon, chosen by the file's name
  or else the buffer's, with 6 px either side, as the Explorer's top files), then the name with control characters as
  `^X`. `drgnx-work-id` (the id) is over the row; over the name `drgnx-git-status` (the file's status in the
  connection's repositories read by `git/letters`, an ignored or untracked folder's around it; an ignored name is dimmed
  instead) and `drgnx-buffers-modified` while it has unsaved changes. A status read draws the connection's panels
  again. The editor draws the right edge (the letter, ● or ×, the hover) for the rows drawn near what a window shows.

### What Source Control shows (`git/changes`, `git/log`, `git/blob`)

The editor's view (`app/src/scm`) asks for data, not rows.

- `git/changes {root, limit?, cursor?}`: the changed files, staged and not staged apart, with the branch, the upstream
  and how far it is from it. A page has 1,000 rows (at most 5,000); the status holds the first 10,000 and `total`
  counts them all. It is the one status of the repository that the Explorer's marks come from, so a watched folder
  keeps it fresh, and the Explorer's event of the project's folder says when to ask again. No poll.
- `git/log {root, limit?, cursor?}`: the commits of HEAD, 100 a page (at most 500). The cursor holds the HEAD of the
  first page, so a new commit moves no row.
- `git/blob {root, path, side, from_byte?, max_bytes?}`: a file's text at HEAD, in the index, or at a side of its
  conflict (`base`, `ours`, `theirs`: the classic design's `git/conflict`), at most 256 KiB a
  read. A file over 16 MiB or one that is not text has its size and no text.

The writes (`git/stage`, `git/unstage`, `git/discard`) take names with their letters as they are (`:(literal)`), on
git's input. A write has no deadline: to stop it half way leaves a half-changed tree. A commit runs the user's hooks
and ends after 10 minutes; git is asked to stop (SIGTERM, so that it removes its locks) and is killed 5 s later.

### The Source Control view (`scm/*`, `git/*`)

> Switched off in the ratatoskr split (Wave 0b): the `scm/*` rows are reference code (`crates/hub/holl/src/view/REPLACED.md`); the `git/*` actions stay, in `git_actions.rs`.

The side bar's Source Control rows: the repositories of the workspace, each one's changes and its commit graph, built
by the hub (`crates/hub/holl/src/view/scm.rs` and `view/scm/`; the methods are
`runstav::methods::scm`; the native Source Control view is a client of them). Git runs in the hub, never in the editor.

- `scm/subscribe {view, roots, active?, view_as}` starts the view: the hub finds the repositories under ROOTS on a
  thread (breadth first, at most 200 repositories, 50,000 folders and 6 levels; `.git`, `node_modules`, `target` and
  `.venv` are not entered), adds each one's linked worktrees (read from `.git/worktrees/*/gitdir`, named "MAIN · wt"),
  reads each (`git status --porcelain=v2 --branch -z --untracked-files=all`) and draws. One repository shows its
  sections; several show a Repositories list first, and the one chosen (`scm/set {select}`), else the one holding the
  ACTIVE file, else one with changes, below it. `scm/set {view, active?, select?, view_as?, toggle?, more?, refresh}`
  changes it: the editor's file, the chosen repository, list or tree (`view_as`, folders first), a section or folder
  folded (`toggle`, a row's key), 200 more commits of the graph (`more`), or a read of every shown repository
  (`refresh`: the window took the focus). `scm/close` and the connection's end forget it.
- **Kept current.** A thread watches each shown repository's git dir and refs (as the Explorer's letters do) and
  reads them again; a 3 s poll covers what a watch misses (an edit in a folder without a watch). An after-save in the
  editor sends `active`, which reads that file's repository at once.
- **The rows.** Keys are tab-joined (`repos`, `repo⇥ROOT`, `head⇥ROOT`, `branch⇥ROOT`, `commit⇥ROOT`, `sec⇥ROOT⇥SECTION`,
  `f⇥ROOT⇥SECTION⇥PATH`, `d⇥…` a folder, `graph⇥ROOT`, `c⇥ROOT⇥SHA`, `more⇥ROOT`); each row carries `drgnx-scm` (a JSON
  object: kind, root, path, section, untracked, letter, sha, branch) and a button `drgnx-scm-action`. Sections are
  Merge Changes, Staged Changes and Changes (git's X letter is staged, Y unstaged, `?` is U); the graph starts folded
  and draws lanes with ● │ ╮ ╯, the commits ahead and behind the upstream marked. An empty tree says "No changes.
  Your working tree matches HEAD.", wrapped to the view's width (measured in the face's font, as the fit measures) on
  `note⇥ROOT`, then `note⇥ROOT⇥1`, …, never cut with `…`.
- **Commands.** `git/stage` (`add -A --`), `git/unstage` (`restore --staged`, or `rm --cached` before the first commit),
  `git/discard` (`restore --worktree`; untracked files are the editor's: it moves them to the trash), `git/commit
  {root, message, all, amend}` (the message on stdin, `add -A` first with ALL; answers `{sha}`), `git/undo-commit`
  (`reset --soft HEAD~1`), `git/branches`, `git/checkout {branch, create}`, `git/delete-branch`, `git/stash`. Paths
  are relative, without `..` or NUL, 1 to 10,000 of them. Each runs off the hub's loop; local ones have a 10 s
  deadline, a commit 300 s (its hooks), and the process group is killed past it.
- **The user's commands run as the user.** They do not go through draugr (whose overrides turn hooks off): a commit
  runs the repository's hooks, with `core.editor=false`, `core.pager=cat`, `protocol.ext.allow=never` and
  `GIT_TERMINAL_PROMPT=0`; `GIT_DIR` and the other variables a git hook would leak are removed.
- **Remotes.** `git/remote {root, op}` (push, pull, fetch, sync = pull then push, publish = `push -u REMOTE HEAD`)
  answers an id at once and runs on a thread; its `scm-remote` events say running, done, failed (git's text) or
  stopped. `git/remote-stop {id}` kills it.

Rows: `test/conformance/scm/`. They wait on the view's own patches (an `insert` carrying the row a change makes),
never a fixed time.

### The Outline panel's rows (`outline/set`)

> Switched off in the ratatoskr split (Wave 0b): not compiled, kept as reference until the Living Document UI replaces it; see the `REPLACED.md` next to the code (`crates/hub/holl/src/view/`, `work/`, `einherjar/src/session/`).

The Outline section's rows: the definitions of the file in the editor, built by the hub with Hrafn's parse
(`hrafn::symbols::outline_text`; `crates/hub/holl/src/view/outline.rs`).

- `outline/set {view, file?, folded?}` says the (connection, view) shows FILE now (absolute, at most 4096 bytes; none:
  no file the hub can read, such as a buffer without one or a remote file), outlines it and answers `true` once its
  model and rows have gone. FOLDED (at most 65536 lines, from 1) names the lines where the editor's folded ranges
  start: a definition starting on one has `folded` true in the model and `⋯` (`FOLDED_GLYPH`, muted, help-echo
  "folded") after its name. The editor sends it when the file it shows changes and after a save, never per keystroke.
- **The text.** The editor's own text of the file where the edit history tracks the buffer (unsaved typing included,
  from the mirror Search already reads), else the file on disk. A buffer that has sent nothing since it registered
  reads the disk too: it is unmodified then (a modified one is resynced at once), while the history's document still
  holds the base commit's text, none for a file in no commit (`editor::mirror_of`). An edit the history takes for a shown file outlines it
  again once the edits pause for 500 ms of the hub's clock (`QUIET`); an answer for an ask a later one replaced is
  dropped.
- **The size guard.** One check, `too_large` (`OUTLINE_MAX`, 1 MiB), on both paths: a text or
  a file past it is not parsed, and the view shows the notice "This file is too large for an outline".
- **The model** is a node per definition with its `label`, its `line` (from 1) and `folded` in the list `order`, in file order:
  the editor asks Sjá which definition a line is in (`at-line`) to mark the current one, and a row's line to jump.
- **A row** is the name, indented two columns plus two per definition around it, with control characters as `^X`;
  its key (`DEPTH:N:NAME`, N counting the earlier definitions of that name and depth) is over it as `drgnx-work-id`, so a
  definition that only moved keeps its row. A file with nothing to outline (plain text, a language with no definitions)
  is one inert, muted notice row, "No outline for this file", after the info icon on a graphical display.
- `outline/scopes {file | path + worktree_root, line}` answers `{scopes: [{name, line}]}`: the definitions that hold LINE
  (from 1), outermost first, one that starts on it included, from the same text and the same size guard (past it,
  none). The breadcrumb's symbol (the innermost) and sticky scroll's scopes in a buffer without
  tree-sitter (those starting above the window's top line) read it; a buffer the
  edit history tracks asks through it (`drgnx-history-ask`: its changes go first), another by its file. The last
  `PARSED_FILES` (8) parses are kept by file and a hash of their text, so a scroll or a moved point parses nothing again.

### The minimap's labels and folds (`minimap/watch`)

> Switched off in the ratatoskr split (Wave 0b): not compiled, kept as reference until the Living Document UI replaces it; see the `REPLACED.md` next to the code (`crates/hub/holl/src/view/`, `work/`, `einherjar/src/session/`).

`minimap/watch {file, on}` says the editor shows FILE (absolute, its true name) in a minimap, or no longer. While a
connection watches it, the hub sends it the file's definitions as the minimap's `labels` layer (`view/minimap.rs`):
a `view-model` line whose data holds `minimap` (`{file, layer: "labels", version, items: [[line, depth, kind,
name]]}`), on the model's raw path, so the editor hands it to Sjá unparsed. The text is the Outline's (the edit
history's mirror where it tracks the buffer, else the disk), outlined by Hrafn, up to `LABELS_MAX` (8 MiB, past the
Outline's 1 MiB; a larger file gets an empty layer). It is sent before the answer, and again `QUIET` (500 ms of the
hub's clock) after the edits to it pause (`outline::touched` calls `minimap::touched`); a later ask or `on: false`
drops a pending send. Versions come from one counter for the hub, so a later layer is always newer. A connection's
watches end with it. MARK sections are not the hub's: the editor's line model finds them.

With the labels goes the file's `folds` layer (`items: [[first line, last line, kind]]`, lines from 1, kind a name from
`hrafn::chunk::folds::KINDS`): the language pack's fold query over the same text (`hrafn::chunk::folds::of_file`; a
fetched pack's in its parse worker; [packs.md](packs.md), "Fold queries"). A file with no grammar has no `folds`
layer. The editor takes it as the line model's `hub` fold source for a buffer that has no tree-sitter parser of its own;
one with a parser folds by the same query in the editor.

With `heat` (`blame`, `coverage`, `profile` or `agent-read`) the watch also sends that heat layer, `heat:S` with
`items: [[first line, last line, value, fact]]`, value 0 to 1000, lines from 1 (`view/heat.rs`, design X3), with the labels
and again when they go again:

- `blame`: git's blame of the file (`git/blame`'s, the editor's text where the history tracks it): each line's commit
  time between the file's oldest commit (0) and newest (1000); lines not committed are 1000.
- `coverage`: the newest report among the watch's `coverage` paths (relative to the file's worktree; `*` and `?` match
  in the last part) that names the file: an lcov tracefile, a Cobertura XML report or llvm-cov's JSON export. A
  covered line is 1000, an uncovered one 0. The reports' folders are watched: a report written there (a test run)
  sends the layer again after `QUIET`.
- `profile`: the watch's `profile` file: pprof (gzipped or not), `perf script` text with source lines (`-F +srcline`)
  or a speedscope file. Each line's own samples (a pprof sample's first value goes to its leaf's innermost line; a
  speedscope evented profile's self time); the hottest line is 1000.
- `agent-read`: the Work space's `read` steps of the file (`step_detail`, by its absolute or worktree-relative name;
  `norn::read::work::reads_of`): how many reads cover each line, the most-read 1000.

A report names a file by its absolute path or a path relative to where it ran: a relative name matches the file when
it is a suffix of it at a `/`. Reports and profiles over 256 MiB are not read. Each span also has a fact for the peek
("2 days ago · 9f3c21e read tables lazily · r.okafor", "covered · 3 hits", "12.5 % of this file's samples",
"read 2× · claude"), sent as the item's 4th element; the peek and Describe Position read it from Sjá. A watch with another layer, or none,
or `on: false`, first removes the layer the last one asked for (`items: null`).

With `density` (`{error, warning}`, two Rust regexes of at most 1024 bytes; design M7, §7.6) the file is past the
editor's density limit: the watch sends no labels, folds or heat but scans the file on disk (`view/minimap/density.rs`)
in 4 MiB blocks. The file is cut into at most 1024 equal byte ranges (`geometry`); each bucket counts its ink (the
bytes that are not whitespace: equal ranges would all be equally bright) and the lines matching each expression
where the line starts, as `grep -c` counts. The `density` layer (`items: {buckets: [[ink, errors, warnings]], total}`,
the finished buckets of `total`) goes out once 250 ms have passed, then at each further tenth of the file, then
whole. A watch that goes, or asks again, stops the scan within a block; a file that changes under it is scanned
from the start, and after the scan it is looked at every 2 s and scanned again when it changed. A watch that no
longer asks for density removes the layer. A regex that does not compile is refused (`invalid-params`,
`density.error` or `density.warning`).

`minimap/bucket {file, bucket, lines}` (bucket below 1024, 1 to 40 lines) answers `{text, start, buckets}`: the first
LINES lines that start in the bucket, each cut at 400 bytes, invalid UTF-8 replaced; START is the first one's byte
offset. It reads the file from disk; an unreadable file is `invalid-params` at `file`.

### Folds remembered (`folds/save`, `folds/load`)

A file's folds and pinned regions are Urdr entities of kind `anchor` (`editor/anchors.rs`), one for each, keyed by the
file's worktree (absolute) and its path in it: `data` holds `{worktree, path, i, kind: "fold" | "pin", start, end,
hash, name?, fold_kind?, open?}`, lines from 1, `hash` what the editor finds the first line again by, `fold_kind` the
fold table's kind or `manual`, `open` a manual fold not folded, `i` the order. `folds/save {worktree, path, anchors}`
replaces the file's set in one transaction (the old entities retired, the new created; an empty set forgets the file)
and answers whether it wrote: a set equal to the kept one is read first and writes nothing, so the editor's save on
every kill costs no transaction. `folds/load {worktree, path}` answers `{anchors}` in their order. Limits: 20,000
anchors a file, paths of 4 KiB, names, hashes and kinds of 256 bytes. The editor sends the set when the file is saved
or closed and 30 s idle after a fold change, asks for it when it opens the file, and finds each again within 50 lines
by its hash ([the guide](../guide/editing.md), "Folding").

### The agent panel's rows

> Switched off in the ratatoskr split (Wave 0b): not compiled, kept as reference until the Living Document UI replaces it; see the `REPLACED.md` next to the code (`crates/hub/holl/src/view/`, `work/`, `einherjar/src/session/`).

**Two views.** A panel is two hub views of one session (`view/panel.rs`): `agent-panel-top/SID` (`view_of_top`), the
header, the chips and the strip, which the editor shows in the panel's header window; and `agent-panel/SID`
(`view_of`), the cards, the transcript and the review cards, which it shows in the transcript window. `session_of`
takes either prefix, so building, pruning and a connection's close treat both as the session's. They share one look:
the editor sends `agents/panel/look` to `agent-panel/SID` only, and the top view reads that view's choices
(`look_view`; a look sent for the top view is stored under the transcript view). A change of the session's entries
builds the changed groups of the transcript view and the top view whole (a few rows; the store sends only what
changed); `build_session` builds both. The top view has no model.

**The thresholds.** A step's time and cost are drawn in `drgnx-agent-panel-warn` over the editor's
`drgnx-agent-panel-slow-seconds` and `drgnx-agent-panel-expensive-cost`: every `agents/panel/look` carries them
(`slow_secs`, `dear_cost`; one not given keeps the one before, 10 s and 0.5 until the first), and setting either option
sends every open panel's look again, so the rows are built again at once.

**The header and the chips (offload step F1).** The top view's rows are the hub's (`view/panel_top.rs`): `p:head`
(the agent's Lucide icon and name, what it is doing cut to the room the lens leaves, a stop, then the lens of presets and
the pin and ⋯ buttons, 24 px around 16 px icons) and, when the snapshot feeds any, `p:chips` (the context used, the cost,
the mode). They are built again from the session's snapshot at each `emit`, also when no entry changed, and the store sends
only what changed. The lens is the editor's: `agents/panel/look` carries `lens` (the presets' names) and `lens_on` (the one
in force, from 1, 0 none). A clickable part has the `drgnx-agent-panel-action` property (`lens:N`, `pin`, `more`) or
`drgnx-agent-panel-chip` (`context`, `cost`, `mode`); a client reads them from the row text under a click and runs
the part's command.

**Two views and a composer.** The panel is two hub views, `agent-panel-top/SID` (the header: the lens, the pin, the
chips) and the transcript view, with the composer under them. The header and composer are fitted to their lines and
never scroll; the transcript scrolls between them. It opens at its end and keeps the end in view as rows come in; a
view scrolled back stays on its row. Scrolling the transcript to its top loads the page before. Until the first patch
of the transcript view, a panel shows a waiting line ("Waiting for the hub to send the agent's steps…"); with the hub
down it stays, and the panel draws no rows of its own. The header sends no look of its own (the hub reads the
transcript view's). The editor's panel is in [the Agents panel](agents-panel.md).
The chips beyond the snapshot's usage and mode come from state the hub holds: the model (`Snapshot.model`: the one the
agent reported in its `session/new` (or load, resume, fork) answer, `models.currentModelId`, which hermod keeps per
session (`Conn::reported_model`) and each accepted `session/set_model` or `model` config option changes), `sandboxed` or
`not enforced` from the session's `enforced`, `MCP N` from `Snapshot.mcp` (the names of the servers the hub gave the
session at its start: `drgnx`, `drgnx-search` and `drgnx-plugins`; the agent's own servers are its business and are not
counted), `N files` from the ledger's edited files and `N checkpoints` from the steps' facts. The model and MCP chips
explain themselves on a click; the restore level has no source in the hub, so no chip is drawn for it. Every clickable part (an action or a chip) carries
`mouse-face` `drgnx-hover`: the row names the face, and the editor's row dressing maps the name to the face symbol.

**The cards (offload step F1, cards).** The pinned cards (`p:pinN:0`), the agent's to-do list (`p:todo:N`) and the edits
ledger (`p:ledger:N`) are the hub's rows too (`view/panel_cards.rs`), each a card in the card faces to the right edge less
12 px. The state split: what is pinned (the cards' texts, oldest first), whether the ledger is open and the ledger's mark
are per-(connection, view) user state in the hub's `Chosen`; the editor sends `pins` and `ledger_open` in
`agents/panel/look`, and the hub sets the mark to the entry count less one when the ledger opens. The plan comes from the
session; the ledger's files and the hunks of a paired chat or a session in a tree it shares with you (`work::edits::shared`)
the hub reads itself (`work/files`, `history/op/hunks`) when the
count of finished edits changes. A card's buttons are `card:*` values of `drgnx-agent-panel-action`, which the editor's
click dispatcher (`drgnx-agent-panel-act`) answers by calling the existing command. The hub orders every row of the
panel; the editor inserts them in that order, with no key prefix or special case.

The cards under the transcript are the hub's too (`view/panel_review.rs`; Reject and Accept
are kit buttons): a diff card for each hunk of each file the
agent edited, the kit's diff block (`kit::expand_rows` of `Comp::DiffBlock`: `c:diff:PATH:I/0` the head row with the file,
which hunk, `+N −M`, Reject and Accept; `c:diff:PATH:I/h0` the `@@` row; `c:diff:PATH:I/h0/N` the numbered lines in the
kit's diff block faces, 30 at most, in the plain card's ring) and a permission card for each
request in the snapshot (`c:perm:ID:0` the ringed line, `c:perm:ID:1` Allow, Always and Deny). The hub reads each file's
diff (`work/hunks`, 20 files at most) when the count of finished edits changes, as it does the ledger's files. A button is
a `card:accept:PATH:I`, `card:reject:PATH:I`, `card:allow:ID`, `card:always:ID` or `card:deny:ID` value of
`drgnx-agent-panel-action`; every row of a card carries `drgnx-agent-panel-card` (`["diff", PATH, I]` or `["perm", ID]`),
which the keys (`a`, `D`, `RET`, `A`) and the click dispatcher read at point to run the existing commands. The editor keeps
no diffs: Accept and Reject ask `work/hunks` for the file first, for the review mark's hash.
A note queued for the agent is a row there too (`c:q:N`, "queued N  text   (e edit · d drop)", with
`drgnx-agent-panel-queued` N, which the edit and drop commands read at point). The composer is not a row: it is a
buffer of its own in the window under the transcript.

The transcript of an agent session, as rows the panel only inserts (`crates/hub/holl/src/view/panel.rs`;
the rows themselves are `einherjar/src/session/rows.rs`, pure).

- **The view.** An editor that shows session SID's panel sends `view/env` for the view `agent-panel/SID`; the hub sends
  every class of it the rows of the session's last 200 entries, a reset first, then each change of the transcript as
  the patch of the rows it touched. `agent-entries` is unchanged: the mirror and the old panel still read it.
- **Groups.** An entry is drawn in a group: a tool call with the thoughts right after it, or any other entry alone.
  A change of the transcript (each `emit`, the same moment `agent-entries` is sent) builds again only the groups that
  hold a changed entry; per (connection, view, class) a cache keeps the others' rows, so the store's diff sends only
  the changed rows. A new env (its epoch or width), a new look or new step facts build every group again.
- **Rows.** `e:I` is entry I's row (a step on one line: its state, title (an `execute` call: `Shell` and the title, its backticks dropped, in
  `drgnx-agent-panel-code`), the first line of its result, `↶ undone`,
  and its time and cost right-aligned, in `drgnx-agent-panel-warn` past 10 s or $0.50); `e:I/p:N` the lines under a
  step (each hook's verdict that refused, changed, failed or was busy, `hooked at the hub's server`, and `allowed by
  your Always`); `e:I/t`, `e:I/t:N` its thinking, folded to a line count or open (40 lines); `e:I/d:N` its output
  when open (12 lines, or a large one's first and last 10 around a count of the hidden lines), in
  `drgnx-agent-panel-output`; `e:I/h:N` its diff hunks when open (ACP `diff` items, or a paired chat's `edit_file` old
  and new text), at most 30 lines a row, unchanged lines in `drgnx-kit-diff-block-ctx` (the kit's diff block faces; the panel's own text is in the
  UI font, so every code line names a code face);
  `b:I:N` block N of an agent message, its Markdown spans as runs; `more` above the first row when earlier entries
  are not shown. A subagent's step is indented and drawn in one of the six agent faces, by its `Task` call.
- **Props.** Every row carries `drgnx-agent-panel-entry` (the entry's index); a step that can be reverted to
  `drgnx-agent-panel-checkpoint` (its step's seq); a hook line `drgnx-agent-panel-hook` (`[seq, row, record]`, for
  the provenance); a hunk `drgnx-agent-panel-hunk` (`[path, hunk, part]`); and every row of a group
  `drgnx-work-id` `e:HEAD`, its step's node in the model.
- **The model** (`view-model`, before the rows, which name its version; `panel_doc`): a `list` scheme of the steps
  shown alone (each group's head that draws rows, `e:I`, kind the entry's type, fields `entry` and `diff`, 1 for a
  tool call with an edit). No step links to another and no list is kept: Sjá sends a list whole each time it
  changes, so a list of the tool calls would go whole with each new one (about 4.7 MB over a 1,900-entry stream,
  against about 140 kB of nodes). A new step adds its node and nothing else changes. The model is made again only
  when the entries or the window changed, on a full build or when a tool call changed (a streamed chunk of a message
  changes no step), and then only from the last step (or the changed tool call) on: the hub keeps each connection's
  steps and sends the new or changed ones as their own op (`extend_model`), so an appended entry costs its steps, not
  the transcript's (1,900 appends: 7 s whole in a debug build, 26 ms extended). It goes whole on a full build, a
  window change, a step that went, past the cap, or when the view owes a reset. At most the newest 20,000 steps. A connection's first rows of the view start the model again (a
  reset at base 0). The panel's next/previous keys look through the drawn rows from point for the next step whose
  kind (or `diff`) in Sjá matches, wrapping, and select it there; a fold stays the panel's own state, told to the hub
  after with `agents/panel/look`.
- **The facts** of a step (time, cost, checkpoint, undone, subagent, hooks) are keyed by the entry's `step`, the
  `step` table's seq a tool entry is given when its step begins (a resumed session counts on from its last step in
  the table): they
  come from the step bus as steps close, from the `step` table when a panel first shows the session, and again after
  every `history/applied`. Grants changing (an Always given or revoked) build the session's panels again.
- `agents/panel/look {view, open?, rows?, older?}` answers whether VIEW is a panel: the step types open
  (`thinking`, `read`, `search`, `edit`, `execute`, `fetch`, `other`; a failed step is open anyway), the rows opened
  or folded by hand (`[[entry, open], …]`), and `older` to show 200 entries more. It is per connection and view, and
  is dropped when the view closes or the connection goes.
- `huddle_rows` builds a huddle thread's rows (`h`, `r:N`, `o`) from its record.

### Conversation blocks

`einherjar/src/session/blocks.rs` folds a session's transcript into the blocks the conversation view shows, and reads the
plan strip. It is pure (no lock, no I/O, no clock).

The agent panel (`view/panel.rs`) draws three kinds from it: `You`, `Explored` and `Finding`
(`rows::panel_roles`, `rows::panel_block_rows`). Each is keyed by its first entry (`e:N/…`) and carries
`drgnx-agent-panel-entry`, so the panel's toggle, navigation and selection treat it as a step. An Explored run's other
steps draw as their own groups only while the run is open: `look.rows` for its first entry, else the `read` or
`search` step type. A step that joins a run rebuilds the run's head too. Every other entry stays a group
(`rows::group_rows`): a tool step keeps its time, cost, provenance, hunks and checkpoint there.

- **Blocks.** `You` (a user message), `Markdown` (an agent message, by its entry: its Markdown blocks are the panel's
  `b:I:N` rows), `Explored {reads, searches, secs, steps}`, `Finding {conclusion, text, sources}`, `Edit {path, plus,
  minus, hunks}`, `Step` (any other tool call: a shell command, a fetch), `Subagent {call_id, title, blocks}`, `Notice`
  (a notice, an error or a compaction), and, after them, `Ask`, `Live` and `Queued`.
- **Explored.** Consecutive `read` and `search` tool calls fold into one block. Any other block, a turn's end, or a
  step on a private file breaks the run; thoughts, usage and plan entries break nothing. `secs` is the run's steps'
  seconds, summed: from their timeline steps, else from the entry's own `secs`, which the session writes when the step
  closes (it is in the saved conversation too).
- **Findings.** A `work op=decide` or `work op=note` call of the drgnx MCP server (any provider's spelling,
  `work::conclusions::mcp_tool_of`) is a `Finding`: `decision` with "subject: reason", or `finding` with its text, and
  the sources its call named.
- **Edits.** A tool call of kind `edit`, or one carrying `diff` content, is an `Edit`: its path, the lines added and
  removed over its diffs, and their hunks in the new text's lines.
- **Subagents.** A subagent's tool calls (their `_meta.claudeCode.parentToolUseId`, kept beside the entries and passed
  in as `Meta::parents`) nest in a `Subagent` block under their `Task` call, whose title is the block's. The steps
  fold inside it the same way. A call with no parent id stays at the parent's level.
- **Incremental.** `Folder::append` folds only new entries: onto the last block, or as new blocks. `Folder::update`
  folds again from the block that holds a changed entry, because a tool call's status and diff arrive after the call.
  Both answer a `Patch {from, len}`: the blocks before `from` are unchanged, so appending one entry to a 10,000-entry
  transcript patches one block.
- **Overlay.** `overlay(entries, asks, running, queued)` gives what follows the transcript, in order:
  - each waiting permission or question as an `Ask`, its options keyed `y` (allow once), `a` (always), `n` (deny);
  - while the turn runs, `Live`: the last entry when it is a tool call still running, or a thought;
  - each queued message as `Queued`.
- **The plan strip.** `plan_strip(entries)` is the latest plan entry's items as `(text, Done | Doing | Todo)`
  (`completed`, `in_progress`, anything else). The panel keeps no row for a plan entry: its plan card
  (`view/panel_cards.rs`, "To do · 1 of 3 done") already shows it.
- **The chain row.** The header's chain (`p:chain`) is the session's task's spec › plan › task, read from the Work
  model (`vegvisir::Model::breadcrumb`, through `work::map::Map::breadcrumb`, the first workspace that holds the task); the
  task alone, named by the session, while no workspace's model holds it.

### The symbol at a line (`search/symbol-at`)

`search/symbol-at {root, file, line}` answers `{name?}`: of the symbols Hrafn's chunker finds in `file` (relative to
`root`, inside it, read from disk; at most 2 MB), the innermost whose span reaches into `line` (from 1), the shortest
one among them; no name outside every symbol or when the file is missing or too large (`hrafn::chunk::symbol_at_line`).
A path that leaves `root` is refused (`file`). The editor's agent line asks it once per line of a saved file
([agents-editor.md](agents-editor.md)).

## Sessions and their sockets

Under Ratatoskr the coordination tools (`verk`, served by `mimir`) run in the hub itself, with no server
process per connection (`crates/hub/holl/src/sessions.rs`). Two doors lead to them, and neither takes
an identity from the agent: not from a tool's arguments, and never from `DRGNX_AGENT` (the hub's own is ignored).

- **A session's socket (`mcp/session`, user).** `{agent, sid?, job?, task?, cwd?, owner}` answers `{sid, socket}`.
  One that takes longer than 1 s (real time) logs a warning with each stage's time (the owner's check, the serial
  lock, the directory, the runtime.db row, the bind, the tools, the listener), and the settings' refresh before it
  one of its own when that alone took longer.
  - Without `sid` the hub mints one (12 hex digits of `getrandom`) and makes its directory with
    `runstav::paths::make_session_dir` (Gleipnir's session directory: `s/SID` beside the main socket, or under
    `<tmp>/drgnx-hub-UID/` when the longest socket name, `gateway.sock`, would not fit 103 bytes; each level 0700, the
    user's). With `sid`, `mcp.sock` goes beside the session's agent `hub.sock`: one directory per session.
  - `agent` is an agent's id (letters, digits, `.`, `_`, `:`, `-`; never `user`: `invalid-params` at `agent`).
    `owner` is the pid of the process the session belongs to; it must be running (`invalid-params` at `owner`), and its
    start time is kept with it.
  - The row `msession(sid, agent, job, task, cwd, owner, owner_start, at)` is written to `runtime.db` **before**
    `mcp.sock` is bound (0600): a hub that dies in between leaves a row the next start binds. A bind that fails deletes
    the row again.
  - Whoever connects is that agent: the tools act as `agent` (with its `job` and `task`), their home is `cwd` (`/`
    without one). The peer's uid is checked as on every socket, there is no challenge (the first byte is MCP), and a
    socket serves at most 4 connections at once: a fifth is closed with nothing said and logged.
- **Closing.** `mcp/session-close {sid}` (user) answers `true` once (`false` for a session that is not open): the
  socket, the directory (unless the session's `hub.sock` is still in it) and the row go, then its connections are
  closed — a client that sees its connection close finds the rest gone. The hub closes the sessions whose owner is
  gone the moment it ends (a pidfd on Linux, a kqueue on macOS: no look on a clock): not running, a zombie, or a pid the
  system gave to a new process (another start time).
  `__test_owner_gone {owner}` (test hooks) closes an owner's sessions at once and answers `{closed: N}`.
- **Across a restart.** At the stop the sockets are unbound and their connections end; rows and directories stay. At
  the next start, after the reaper, each row whose owner runs with its recorded start time is bound again at the same
  path (a bridge redials it); the others are deleted with their directories. A `runtime.db` of another schema is
  deleted and loses them (step 5 of the start order).
- **An outside agent's bridge (`mcp/attach`, service).** The bridge of an agent drgnx did not start connects to the
  main socket, says `hello` without a proof but with its `cwd` (it stays `service`), then
  `mcp/attach {kind}` (`AgentKind`, e.g. `claude`). The hub reads the connection's peer (`SO_PEERCRED`;
  `LOCAL_PEERPID` on macOS), that process's parent and the parent's start time (`/proc/PID/stat`; `proc_pidinfo` on
  macOS; elsewhere unsupported), and answers `{identity: "ext:KIND:PID-HASH"}`: PID the parent's, HASH the first 6
  hex digits of the SHA-1 of its start time in whole seconds. A parent that is init (pid 1) is refused (`not-allowed`,
  "an outside agent needs a parent process"). After the answer line the same connection carries MCP, with
  `hello`'s `cwd` as the tools' home; whatever the bridge sent after `mcp/attach` is read as MCP. An outside identity
  is unverified: it may report, but a job's tools (`work op=job_claim`, `work op=job_update`, `work op=job_complete`, `work op=decide`)
  are a tool error for it.
- **What `status` says.** `mcp: {sessions, outside}`: the session sockets bound and the outside bridges attached.

Rows: `test/conformance/mcp/`.

### No session reaches the user's keyring

A session never gets the user's session bus, and on macOS no Keychain service. The Secret Service gives a caller each
item of an unlocked collection, and a proxy cannot bind a caller to one item: it reads a message's header, not its
body, where the item paths are.

Antigravity CLI keeps its Google sign-in there, under one entry (service `gemini`, user name `antigravity`). A profile
with no `GEMINI_API_KEY` in its `env` (`las::keyring_sign_in`, Linux only) gets a guard of that one entry, a process of
its own (`drgnx agy-guard serve`, `skyggna::agyguard`): it answers the calls that `agy`'s keyring library makes, gives
that entry and nothing else, and takes only a new secret for it (the renewal of the sign-in). The session's
`DBUS_SESSION_BUS_ADDRESS` is its socket, `secrets.sock` in the session's folder. Only the `agy` that the hub started
comes in, and nobody after the session's `session/new`, `resume`, `load` or `fork` is answered: the hub tells it
`close` before the first prompt. It ends with the session's network, and when its input closes (a hub that dies).

Before a start the hub asks `drgnx agy-guard check`, which reads no secret; `launch()` refuses with the sentence of
what it found (locked, no entry, no keyring), and `agents/profiles` says the same as `no_sign_in`. A profile with a key
of another name, and on macOS a profile with no key, is refused (`las::no_sign_in`). The hub has no code that reads the
sign-in. Not tried with the real `agy`.

Limits: a command that Antigravity runs is in the same sandbox as `agy`. It can read the memory of `agy` there, and
so reach the sign-in. A wall between them is not in v1.

Rows: `dromi` `tests::an_antigravity_session_never_gets_the_users_session_bus`, `las`
`tests::antigravity_signs_in_with_its_key_or_the_keyrings_entry`, `skyggna` `tests_agyguard`, conformance
`agents/agy-signs-in-through-its-guard` and `agents/agy-with-no-key-says-why`.

### The session's provider proxy (`proxy.sock`)

A sandboxed session whose network cell is provider-only or provider-and-packages (every session `agents/start`
makes: the hub never grants `Open`) has no network but its sandbox's relay port, 3128, whose other end is
`proxy.sock` in its session directory (`runstav::paths::SESSION_PROXY_SOCKET`; the spec sets
`HTTPS_PROXY`/`HTTP_PROXY`/`ALL_PROXY` to it, [gleipnir.md](gleipnir.md)). The hub serves that socket
(`crates/hub/einherjar/src/net.rs`):

- **One proxy per session**, Gleipnir's CONNECT-only allowlist proxy (`gleipnir::net::proxy`, as a container job's),
  held in `agents::net::SessionNet`. `launch()` binds it after the session's MCP bridge and the prepared sandbox spec
  (either makes the session directory), and before the spawn: a stale file at the path is replaced, the socket is
  0600 (`sessions::bind_socket`).
- **What it allows** (`net::provider_hosts`), each an exact `host:port`, in this order:
  - the base host and port of each provider the profile's gateway chain names in the provider table in effect (none
    for a profile without `:ai`);
  - the hosts of the CLI it starts (`net::CLI_HOSTS`): claude → `api.anthropic.com:443`, `platform.claude.com:443`
    (the OAuth token refresh); codex → `api.openai.com:443`, `chatgpt.com:443`, `auth.openai.com:443` (the ChatGPT
    login's token refresh); agy →
    `generativelanguage.googleapis.com:443`, `oauth2.googleapis.com:443`, `daily-cloudcode-pa.googleapis.com:443` (the
    Antigravity model service, seen in a live `agy` 1.5.20 prompt; its optional hosts are denied);
  - the `agents-net-hosts` tier of the cell (`provider-only`, or `packages` for provider-and-packages).
- **A denied host is an event, never a card.** The proxy says each denied `host:port` once per session; the hub writes
  it to work.db's `event` table: kind `status`, the session as `agent`, data
  `{"proxy-denied": true, "session": SID, "host": "HOST:PORT"}`. A refusal (a private address, a wildcard, a malformed
  request) is only logged. Claude's lock sets `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1` (`agents::lock::plan`), so
  its telemetry, error reports and update checks are not even tried (code.claude.com/docs/en/env-vars).
- **It goes with the session.** When the agent's process ends (a stop, a kill, a crash, a close while it waits on a
  job) its owner ends it (`SessionNet::end`): the proxy closes its listener and every tunnel, and the socket is
  removed on a blocking thread, never on a runtime worker; a resume binds a new one. A start that fails after the bind
  ends it the same way. The removal checks the socket's inode, so an old session's end never removes a newer socket at
  the same path. A drop does no file work: a network dropped without its end is a bug, and its drop panics (on a
  panic's unwinding it cleans up instead).
- **Pinned names.** The proxy resolves the names of `sandbox.proxy-pinned-addresses` (a runtime setting,
  `ProxyPins`, from `settings.toml` or the editor's `config/settings`; `agents::net::pins`) to their address instead of
  asking DNS; a pinned name may lead to a private address and must still be on the allowlist. A container job's
  proxy pins the same names (`Caps.pins`, from `settings::containers::caps`). A runner gets none (its `start` frame's
  `pins` is always empty): a pin names an address on this machine's network, and a runner's proxy reaches only public
  addresses. So a job whose granted hosts include a pinned name stays on this machine (`exec::pinned_host` sets
  `local_only`). A `test-hooks` build adds
  `DRGNX_TEST_PROXY_PINS` (`NAME=ADDR,…`), so a row reaches the mock LLM on loopback under a name.

Rows: `test/conformance/sandbox-net/`. The real launch: `tests/launch_sandboxed.rs`
(`a_session_reaches_its_provider_through_the_proxy`, the sandbox lane).

### The web proxy (`web.sock`)

A session with the agent browser reaches the web only through its web relay port, 3130, whose other end is `web.sock`
in its session directory (`runstav::paths::SESSION_WEB_SOCKET`). The hub serves it with **a web proxy of its own per
session** (`crates/hub/einherjar/src/web.rs`): a `gleipnir::net::proxy` under the web policy
(`Policy::Web`, [gleipnir.md](gleipnir.md), "The web policy"), separate from the session's provider proxy, with its own
connection cap (64), so one session's flood never takes another's places. `browser::web::start_web(sid, dir, ctx, who,
front)` binds it (a stale file replaced, 0600), reads the state below, and only then listens; the
`agents::net::SessionNet` it is given (`set_web`) ends it with the session, removing the socket when it is still its
own.

- **The state, read at the start and again at each change:**
  - `browser.web` is on when the session's cell for it is Allow, or a grant with no host covers the session (a
    `session` or `plan` answer); a grant that names a `host:port` (an `once` answer, until it expires) opens that one
    target alone (`WebState::set_web_hosts`);
  - the `browser.private` grants of the session and its plan (`norn::grants::matrix_grants_for`), each target in its
    wire form, go to the proxy, which matches them against what was asked and where it leads;
  - a Never cell ignores every grant;
  - the deny list is the `agents-browser-deny-hosts` setting.
- **What the proxy refuses becomes a card, at most:**
  - **`WebOff`**, a public target while the web is off: `MatrixGate::decide(browser.web)` with the facts
    `{host: "H:P"}`, the first host refused, so a page of thirty hosts makes one card. A session has at most one open
    `browser.web` card; the targets refused while it is open make none. An Allow (the cell, or a grant that covers the
    session) turns the web on without a card. Once the user refused one (a settled matrix card of the session with the
    choice `refuse` or `deny`, or one marked `refused`), the session gets no more `browser.web` cards, after a hub
    restart too.
  - **`Private`**, a private target no grant opens: `decide(browser.private)` with the facts `{target, addr, class}`:
    `target` the target as a grant names it, `{"host_port": "H:P"}` (the name, the literal or the
    `host.drgnx.internal` port that was asked), `addr` the address and port it led to, `class` its class (`lan`,
    `ula`, `link_local`, `cgnat`, `loopback`, `host_own`). One card per target; none for a refused target.
    `browser.private` is capped at Ask, so every new target asks.
  - **A container job's host port** (`leidangr`'s `exec/hostgrants.rs`, the loop; `holl`'s `exec/hostcards.rs`, the hub's half): a
    session's networked job's proxy runs under `Policy::Job` with a web state of its own and sends its `Private` events
    to the job's loop, which has the hub ask `decide(browser.private)` with the facts `{target, job}` (`target` `{"host_port": "host.drgnx.internal:PORT"}`;
    other targets are the allow-list's and ask nothing). The card's title is "Job ID wants your port PORT
    (`host.drgnx.internal:PORT`)", its body says the grant opens the port for the whole session (its browser and its
    other jobs) and that a revoke leaves open connections until they end; its choices are the browser's scopes, never
    a CIDR or "all private". One card per port per job, whatever the answer; none once the job ended, none for a
    user's job. An MCP session's job asks with the default (no role) columns, as the hub holds no `Who` for it. On every change to an answer the loop reads the session's
    `browser.private` grants again and sets the job's proxy's grants to their `host.drgnx.internal` ports
    (`WebState::set_grants`): a grant opens the next request, a revoke refuses it; open streams stay (no
    `CloseStreams`). The pure core is `Core::step(Ev) -> Vec<Effect>`; the loop ends with the relay.
  - **`Refused`** (a hard never, a port, a rebinding, a malformed request) is logged only; **`Reached`** is a store
    event, once per host per session: kind `status`, the session as `agent`, data
    `{"browser-host": true, "session": SID, "host": HOST}`.
- **Changes reach it at once.** `coord::Signals::follow_answers` follows the bus: every write to the records (a settled
  card, `graph/grants`, a plan's or a project's matrix override), every `config/settings`, every settings refresh that
  changed what is in effect (the store `settings`), and `presence/set` (the store `presence`). Every web proxy then reads its cells, grants and cards again, so a
  narrowed `browser.web` cell refuses the very next request. The proxy also reads again when the earliest grant in
  force expires and, while the matrix setting has time presets, at each minute's turn.
  - When what the session's browser may reach changed (the start included, when it is not nothing), a store event
    says so: kind `status`, the session as `agent`, data `{"browser-net": true, "session": SID, "web": BOOL,
    "hosts": ["H:P", …], "private": [TARGET, …]}` (the once-opened hosts, the private grants' targets in their wire
    form). Rows wait on it after a settle.
  - When the state changed or a card it asked settled, the proxy may ask its questions anew
    (`ProxyHandle::forget_questions`), so the target refused while another card was open asks on its retry.
- **What no grant opens** (`browser/nevers.rs`, shared by every session's proxy, started with the hub):
  - `HostAddrsWatch`: every interface address of the host (`getifaddrs`, at the start and at each address change the
    kernel announces on a netlink route socket; every 5 s only where it announces none), which the policy treats as
    loopback. The kernel's netlink dump waits for the lock that each change of an interface holds, so each read runs on
    a thread of its own: one read at a time, and a change during a read gives one more read. A read that hangs holds
    neither a runtime worker nor the stop. Until the first read ends the set is `HostAddrs::Unread`: the policy takes
    every address for the host's own, so it connects nothing but `host.drgnx.internal` under its grant.
  - `NeverSetWatch`: the hub's own TCP ports on the host's loopback: the gateway's (registered once it listens), every
    listener the hub registers (`hold`, `release`), and an Emacs TCP server's port, read every 30 s from the first line
    (`HOST:PORT PID`) of each server file in `~/.emacs.d/server/` and `$XDG_CONFIG_HOME/emacs/server/` (the hub's
    HOME; the line with the key is never read). On a Mac also podman machine's control ports (B4): its SSH port and
    its hypervisor's REST port (`machine_ports` over `podman machine inspect` and the machine's config file,
    `AppleHypervisor.Vfkit.Endpoint` or `LibKrunHypervisor.KRun.Endpoint`), read on the same 30 s tick and before
    each networked container job; a restart that moves a port swaps the held pair (`set_machine_ports`).
- **Test hooks.** A test launch is unsandboxed and has no browser host. With `DRGNX_TEST_BROWSER` set, a session
  whose `browser` cell is not Never still gets the hub's side of its browser at its start (the web proxy, and the
  broker with the far end of its socketpair held); `DRGNX_TEST_WEB_REDIRECT=ADDR:PORT` sends every upstream but the
  host's loopback there (the mock LLM stands for the site), and `DRGNX_TEST_PROXY_PINS` pins names for it as for the
  provider proxy.

Rows: `test/conformance/browser/web-*.jsonl`, `browser/private-*.jsonl`.

### A session with the browser

At `prepare`, the session's `browser` cell decides (`einherjar/src/session.rs`, `sandbox::browser_for`):

- **Never:** today's spec, no browser.
- **Allow or Ask:** the browser, when the sandbox is bubblewrap's full tier, the kernel's Landlock ABI is at least 9
  and `browser::resolve` finds a program. Ask comes at first use: the broker asks the cell at each websocket upgrade.
  Otherwise (OD1 (b)) the session starts without it: `agents/get` says why in `browser_why`, with the fix, and the hub
  raises one `notice` per reason per hub run (`id` `browser-tier`, `browser-landlock` or `browser-program`).
- **The spec** ([gleipnir.md](gleipnir.md), "Ratatoskr's side"): the relays 3128 → `proxy.sock`, 9222 → `cdp.sock`,
  3130 → `web.sock`; the local ports (`agents-browser-local-ports`) in `extra_tcp_ports`; the program's folder and
  `/var/cache/fontconfig` read-only; `PLAYWRIGHT_MCP_CDP_ENDPOINT` and `DRGNX_BROWSER_CDP` set to
  `ws://127.0.0.1:9222/devtools/browser/SECRET` (a fresh 32-byte secret per session, in hex, in the environment
  only: never in an argv or a log); no display, no runtime dir; `Spec.browser` with `--headless-shell` or `--full`
  and `--max-message N`. An editor's value for either endpoint name is dropped for every session (`module_env`).
- **The launch** makes the browser host's socketpair (`agents::launch::launch_on`): the host's end goes into the
  sandbox, the hub's end to the broker. The status line must say the browser host is layered and ready
  (`gleipnir::inner::read_status_for`). Where a user systemd answers, the sandbox runs in a scope of its own,
  `drgnx-session-SID`, with `MemoryMax` = `agents-session-memory` and `TasksMax=4096` (`exec::unit::session_scope`).
- **Before the spawn** `agents::net::start_browser` starts the web proxy (above) and the CDP broker on `cdp.sock`
  (0600): its gate is the `browser` cell, its limits `agents-browser-max-message` and `agents-browser-idle`.
- **The memory watch** (a scope only): it reads the scope's cgroup once (`systemctl --user show -P ControlGroup`),
  sets the scope's `MemoryHigh` to `agents-browser-memory-high` percent of `agents-session-memory`
  (`systemctl --user set-property`), and stops the browser (`stop("memory")`) each time the cgroup's `memory.events`
  `high` count rises (the kernel announces the change of that file; nothing reads the use on a timer).
- **At the end** of the agent's process the broker, the web proxy, the provider proxy and the socketpair close (the
  browser host stops Chromium and exits), their sockets go, and the scope ends with its process. A resumed session
  is launched again, with a fresh browser.

## The MCP bridge

An agent speaks MCP over stdio; `drgnx mcp-bridge` is that stdio server, and it copies lines to the hub
(`crates/hub/holl/src/bridge.rs`; the state machine is `mimir::bridge`). Claude Code never respawns a
stdio server that died (anthropics/claude-code#82746), so the bridge outlives the hub instead (design §5.8).

- **Inside: `mcp-bridge --socket PATH`.** PATH is a session's `mcp.sock` (`mcp/session`). It must be a socket when
  the bridge starts (exit 1 otherwise); after that the bridge connects with no challenge and the first byte is MCP.
  The socket is the identity: nothing in the bridge's environment (`DRGNX_AGENT` included) is read.
- **Outside: `mcp-bridge --outside --kind KIND [--cwd DIR]`.** For an agent drgnx did not start. The bridge finds the
  main socket as every client does (its environment's data dir), checks the socket's directory first (the client's
  rule: the user's, 0700; otherwise it ends with exit 1 and the reason on stderr, never connecting), reads
  the challenge, says `hello {proto: 1, nonce, client: "mcp-bridge", cwd}` with no proof (the connection stays
  `service`) and `mcp/attach {kind}`; the next byte is MCP. `cwd` is `--cwd`, else the bridge's working directory. A binding counts
  only when the bridge process works in that folder (`outside::folder_check`), so a `--cwd` other than the bridge's
  own folder gets no rights.
  A refused `hello` or `mcp/attach` ends the bridge with exit 1; a hub that is not there yet is dialled again.
  The agent's `initialize` is answered by the bridge itself, at once (`Connector::greeting`, `server::initialize_result`
  is the one source): its answer holds the version the agent asked for, the server's name and version, and that the
  tool list can change, and nothing of the hub's state. So a hub that is busy with `mcp/attach` (a disk that is slow to
  commit) delays no handshake; the bridge sends the `initialize` to the hub when it is connected and drops the hub's
  answer. A call still waits for the hub. `mcp/attach` writes no project for a folder that is no repository
  (`Door::identify_repo`); a repository the hub did not know is placed there, as the hub learns the project.
- **Code: the `code` tool.** There is no second server for the code index: `drgnx search mcp` and
  `mcp/search-attach` are gone. The outside bridge's tool `code` takes `{op, args}` (`op`: `search`, `files`, `symbols`,
  `outline`, `map`, `usages`, `commits`, `commit`, `index`, `status`, `why`, `at`, `bases`, `searches`) and asks the hub
  (`Hub::code`, `ToolHub::code`), which runs the search tool of the op (`kvedja::mcp::code_op`, `CODE_OPS`) for the
  folder the caller works in: a linked worktree asks its project's root with itself as the `worktree` (`code_root`).
  A project nested in that folder (the org folder holds the gitignored repository `drgnx/`) is asked with its main
  checkout or one of its worktrees as the `worktree` (`SearchCtx::home`, `mcp::view_root`): accepted when the main
  checkout lies inside the caller's folder and `search/list` names it, asked at each call and never kept. Then `path` and
  every other op resolve against that worktree. Any other path is refused with the rule: an outside agent reads nothing
  outside its own folder. The hook's served set (`agents_kit::hook::served`) is the same set, and its refusals name the
  call with that root as `worktree`. A facade tool (`work`, `memory`) answers a text-only op with structured content
  `{"text": …}`, as its output schema says (`facade::with_structure`).
  Tests: `mcp/one-server-code-ops`, `mcp/code-serves-a-nested-project`.
- **When the hub goes away.** The bridge dials again after 0.1 s, doubling to 5 s between dials, and gives up after
  10 min without a connection (exit 1, "giving up" on stderr). On each reconnect it replays the agent's cached
  `initialize` under an id of its own (the answer is dropped: the agent has one) and `notifications/initialized`,
  fetches `tools/list` once, and sends the agent `notifications/tools/list_changed` when the list differs. The
  stateless era (2026-07-28) has nothing to replay. An outside bridge says `hello` and `mcp/attach` again.
- **While it is away.** `tools/list` and `server/discover` are answered from the cache, `ping` with `{}`. Any other
  request waits up to 10 s for the socket (the bridge dials at once), then a `tools/call` gets the tool error
  `drgnx hub restarting; retry` and anything else `-32603`. A dial that is under way when the 10 s end is waited for (an
  outside bridge's `hello` and `mcp/attach` are bounded to 5 s): a hub that answers late, for example on a busy disk,
  still answers the request; only a dial that fails ends the wait with the error.
- **A call caught by the drop is never sent again.** A write has no request key before schema 7, so a resend could
  write twice: a `tools/call` in flight when the socket dropped gets a tool error that says the hub went away and the
  effect is unknown (check `work op=inbox`, `work op=task_status` or `work op=decisions` before a retry); the agent decides. Any
  other request in flight gets `-32603`.
- **Lines.** An agent line over 1 MiB is answered `-32600` on its id (dropped without one) and the bridge goes on; a
  hub line over 16 MiB drops the connection (and the bridge redials).
- **The end.** The agent closing stdin ends the bridge at once with exit 0 (MCP stdio), as does a closed stdout.
  Warnings (the hub went away, came back) go to stderr.

Test hooks: `--bridge-backoff-ms N` and `--bridge-give-up-ms N` shorten the timings. Rows: `test/conformance/bridge/`.

## Registrations

The gateway is the crate `hlid` in the hub (`crates/hub/hlid/src/gateway.rs`, forwarding by
[`bifrost`](runtime.md#bifrost-the-gateway)): the front serves `gateway/register`, `gateway/unregister`,
`gateway/keys`, `gateway/set-budget`, `gateway/editor-token`, `gateway/keys-held` and `spend`
itself; nothing is forwarded.

`gateway/register {chain, job?, task?, agent?, budget?, openrouter?, keys?, owner?, sid?}` returns `{token, url?,
socket?, openrouter?}`: a token of 64 hex digits (32 random bytes) and, without `sid`, the loopback URL
`http://127.0.0.1:PORT`; with `sid`, the session's `gateway.sock` (`SDIR/gateway.sock`, 0600, bound once per session
and served until the session closes) instead, for an agent in a sandbox without the host's loopback.

A session `agents/start` makes on a gateway profile is registered by the hub itself (`Gate::register_session`). Its
launch is sandboxed, so the token is registered with the session's `sid`, on its `gateway.sock`: the hub opens the
session's MCP session (which `gateway.sock` needs) before it prepares the launch. The socket is the session's, not the
launch attempt's: a refused or failed attempt, the Resume-to-New fallback, an idle close and a restart leave it open (a
client's call in flight is not lost), and only the session's end (`SessionEnd`) closes it. The spec relays a second port, 3129 on the full tier (`sandbox::GATEWAY_PORT`; any free
one on the reduced tier), to that socket and sets `ANTHROPIC_BASE_URL=http://127.0.0.1:PORT` and
`NO_PROXY=127.0.0.1,localhost` (and `no_proxy`), so the agent's requests go to the gateway straight, never through
its provider proxy; the Claude options carry no base URL, so the process's is the one Claude uses. A session on any
other profile gets no gateway relay. A test build's launch is the unsandboxed test one and keeps the loopback URL.

- **The chain is judged first.** A step whose provider is not in the table ("not configured"), does not speak
  Messages ("the gateway cannot carry it") or has no key ("no key") cannot be used; with none usable the registration
  is refused, `invalid-params` at `chain` with every step's reason ("no step of the chain can be used: nowhere: not
  configured; embedder: the gateway cannot carry it"), or, when every step only lacks its key, "No key for P in the
  drgnx hub: an editor hands its keys over when it connects". Nothing is kept.
- **Only the hash is kept.** The registration lives in memory (what `bifrost` admits by) and in `runtime.db`'s
  `registration` table (`<state>/hub/runtime.db`, 0600; migration 3), keyed by the SHA-256 of its token: the token is
  answered once and is in no file, log or table. The row is written before the answer, so a token always has its
  row. `gateway/unregister {token}` removes both (true).
- **Owners.** A registration's owner is `owner` when given (a live pid, else `invalid-params` at `owner`), else the
  caller's pid as the system reports it (the peer's credentials), with that process's start time. At start and on
  the moment a registration's owner ends (its pidfd) or its session closes, the hub prunes it; a pid that now names
  another process (another start time) counts as ended (M9b1-10). One without an owner stays until it is
  unregistered.
- **Across a restart** the rows are read back (a row that does not read is dropped and logged), owners checked again,
  the sessions' sockets bound again, and the gateway's port too: `runtime.db`'s `kv.gateway_port` is tried first,
  else a free one, and the one used is kept. When the kept port is taken, the hub logs a warning and drops every
  loopback registration at start (the editor's tokens and agents' on 127.0.0.1; a session's `gateway.sock` ones
  stay): their holders still know the old port, so a process squatting it would collect live tokens. Each holder asks
  again: the editor does on its next proven connect and learns the new port.
- **Budget.** A registration's `budget` (USD), else its job's `data.budget` in work.db. `gateway/set-budget {job,
  budget}` sets it for every registration of the job, in memory and in `runtime.db` (the editor's `job resume
  --budget`).

**The provider table** is the settings' ([Settings](#settings)): the presets and the providers of `settings.toml` and of
the editor's global `config/settings` override, replaced whole whenever either changes (there is no `config/providers`
any more). Each entry becomes `{id, kind, base, auth, messages, caps, price?}` (`kind` one of `openai ollama llamacpp
tei anthropic`, `auth` one of `bearer x-api-key none`). `base` follows the URL rule (`runstav::url::provider_base`):
`https`, or `http` for any host, never a user, password, fragment or control character; a provider with a bad one is
left out with a settings problem (a `notice`). A keyed provider over `http` off loopback is applied
with a warning, "ID's key travels in clear text over http://HOST; use https" (the user's answer 4): in
`status`'s and the doctor's `gateway.warnings`, and in the hub log once per provider per start. A keyless one there
has none. The last good table is the settings' (`settings-last-good` in `runtime.db`'s `kv` and the editor's sets in `decisions.db`;
it holds no key), in effect again at start.

## Forwarding

`bifrost` admits and forwards ([runtime.md](runtime.md#bifrost-the-gateway) has its rules): an agent's request on
127.0.0.1 (`Host` must be `127.0.0.1:PORT` or `localhost:PORT`) or on its session's socket shows its token as
`Authorization: Bearer` or `x-api-key`; only Anthropic Messages paths (`/v1/messages`, `/v1/messages/count_tokens`,
`/v1/models[/ID]`) and OpenAI's Responses path (`POST /v1/responses`, Codex's wire; another method is 405, and no
stateful sub-path is forwarded) are forwarded, to the steps of its chain in turn, the provider's key added and the
agent's token never passed on. A Responses request goes only to the steps whose provider speaks it (the provider
table's `responses`, `true` for the OpenRouter preset); a chain with none answers 400, "no provider of this agent's
chain speaks the Responses API". Its usage is read from the `response.completed` event (or the JSON body's `usage`);
its `input_tokens_details.cached_tokens` count as cache reads, once. `status.gateway` counts requests, errors, fallbacks and the bytes each way.

Old tool results (settings `agents.clear-trigger`, `-keep`, `-at-least`; `Gate::apply_clearing`, on each change of the
settings): a Messages request of an agent gets, for an Anthropic provider, the context edit `clear_tool_uses_20250919`
(`rewrite::clearing`; `exclude_tools` are the tools the tool table marks `keep`, as `mcp__drgnx__TOOL`) and the beta header
`context-management-2025-06-27`; for another provider the gateway masks the results of the tool uses older than the newest
`clear-keep` (`rewrite::mask`) once the body is about `clear-trigger` tokens big. An answer whose
`context_management.applied_edits` is not empty (`usage::Scanner`) gives the event `GatewayEvent::ToolResultsCleared`, and
`workbench::tool_results_cleared` empties that session's seen ledger (`ResetWhy::ToolResultsCleared`): the next read sends
full text. The same event reaches the session's turn core (`TurnEvent::Cleared`), which is the one owner of the clear-cycle
count (`TurnCore::clears`; a restart starts it at 0). Each request of a session also gives `GatewayEvent::ContextInput`
(input, cache read and cache write tokens; only while clearing is on); at 80 % of `clear-trigger` the core queues
`CLEAR_STEER` as a steer, once for each cycle (`TurnCore::steered`). The clearing is the gateway's single holder (`Gate.clearing`, shared with the engine); the settings are the truth.

Spend: each request's usage (the answer's `cost` when given, else the provider's `price`, USD per million tokens) is a
`spend` row in `work.db` (`norn::write::spend`), recorded before its `request` event. The budget is checked before
forwarding: a job whose spend reached its budget gets 429 `budget_exceeded` and a `budget` event, and the request
whose spend reaches the budget sends that event as soon as its row is written. The front sends each `budget {job,
spent, budget}` to its subscribers. `spend {job?, task?, agent?}` sums the rows (an agent: its own job's).

## Keys

Provider keys reach the hub from a user connection only: `gateway/keys {keys: {PROVIDER: KEY}}` (an editor hands its
keys over once each subscription is answered, and `drgnx hub start` does so too) and a registration's
`keys`. They are held in Ratatoskr's
memory only (`bifrost::keys::Keys`): never in `runtime.db`, a file, a log, an environment, or a command line; the last key handed over for a provider wins. An empty key is no key: it is skipped, so it never replaces a
held one or marks its provider held (the editor never sends one either). `status` and the doctor name the providers whose key is held
(`keys_held`), never a key. A restarted hub holds no key until an editor connects again; meanwhile a request that
needs one fails over or answers "no key", and the `gateway/need-keys {providers}` event (also sent to each new
subscriber for the providers kept registrations need) tells the editor to hand them over. The hub is not dumpable
([Stopping a hub](#stopping-a-hub)), so another process of the user's cannot read them from its memory.

One terminal command hands keys over, and only one the user starts: `drgnx agents run --keys-fd N` (recordings,
`docs/develop/recordings.md`). It reads `PROVIDER=KEY` lines from descriptor N into `hulda::Secret` values, refuses a
descriptor that is a terminal or a regular file (a key comes only through a pipe, never argv, the environment or a
file), sends them once with `gateway/keys` and drops them. No other terminal command hands keys, the login shell's
variables (`env/set`) or settings overrides (`config/settings`) over:
the hub's CLI clients send none of them, and a hub the CLI starts (`drgnx ensure`, a job command) holds no key,
has the supervisor's `PATH` and reads only the settings files. Agents on a subscription need no key. These three are
marked "re-decide at B1" in the registry; the native UI is their client.

**What a client does** (the contract; the native client's key store is a frontend row, not described here):
- **The runtime settings.** Once a subscription is answered, a client sends `config/settings` with the runtime
  settings whose value it holds rather than the files (the hub reads `settings.toml` itself, and the presets are its
  own). A provider goes in `ProviderEntry` form (`{kind, url, key_env, caps, price: [in, out], messages, auth, name}`
  per id), never a key. The set is sent again on a change, per project for what a workspace file sets, and
  `config/changed` follows each write of a settings file. An empty list clears the set. Only a client subscribed to a
  hub that proved itself sends on a change; the next connection sends the set anyway.
- **`gateway/need-keys`** (on the subscription) is answered only on a proven connection. For each provider the key is
  looked for again without asking the user; found keys go with `gateway/keys` and are dropped once taken. It runs in a
  daemon path, so nothing asks; a key not found is a `hub` notice "agents need your P key in the drgnx hub". The keys
  and the table go after the subscription's answer, so the need-keys a hub sends a new subscriber is about the keys it
  held before them.
- **The hand-over's keys** go on every proven (re)connect, for each keyed provider of the effective table, from the
  same quiet read. So a hub that restarted gets back the keys that live in a quiet file, and the client keeps none of
  them afterwards.
- **A key the hub lost.** A hub's `need-keys` names only what agents need, never the client's own providers, so the
  client checks itself: when `gateway/keys-held` answers, a keyed provider whose key a hub held earlier in this client
  session (ids only), which this hub does not hold and which the quiet read cannot find, is a `hub` condition "the
  drgnx hub restarted without your P key". It goes when `keys-held` or `keys-changed` names the provider again. The
  client decides this rather than the hub because only the client knows which providers it used: the hub's table
  holds every keyed preset, and a hub-side list would warn about providers the user never set up.
- **The drop** (design §5.6). When a `gateway/keys` the client sent is answered without an error, and after an agent's
  `gateway/register` that carried keys, the client forgets them. `gateway/keys` goes only on a proven connection, so a
  key goes only to a hub that proved itself. The environment is left as it is (`drgnx doctor` names the variables
  set). Only an explicit key load keeps a key it reads until the hand-over takes it; every other read, and above all a
  usability check, keeps nothing. Keyed providers and agent profiles have no direct route: without a hub a request
  skips the provider and an agent fails closed.

## The editor's token

The editor's own AI requests (chat, completion, embeddings of a provider with a key) go through the gateway too, with
a token of their own, so the editor need not hold the keys.

- **`gateway/editor-token {}`** (user) returns `{token, url}`: a registration of class `editor`, owned by the caller's
  process (its pid as the system reports it, with its start time; a caller whose process cannot be read is
  `not-allowed`), and `url` is `http://127.0.0.1:PORT`.
- **What it reaches.** Only `/p/PROVIDER/REST[?query]`, PROVIDER in the provider table and REST one of its kind's paths
  (`openai` `/chat/completions`, `/completions`, `/embeddings`; `ollama` `/api/chat`, `/api/generate`, `/api/embed`;
  `llamacpp` `/infill`, `/v1/chat/completions`, `/v1/embeddings`; `tei` `/embed`; `anthropic` none), forwarded to
  the provider's base + REST as they came: one provider, no chain or fallback, no model rewrite, no budget, no
  OpenRouter restrictions. A Messages path is 404 for it, and an agent's token never reaches `/p/…`
  ([runtime.md](runtime.md#bifrost-the-gateway)). Each request is a `spend` row with no job and agent `editor`.
- **Loopback only.** The token is good on the loopback listener and nowhere else: on a session's `gateway.sock` it is
  401. A `runtime.db` row of class `editor` that names another listener, or no owner, is dropped at start.
- **One per owner.** A second call from the same process deletes its earlier editor token first, so a reconnecting
  editor rotates; another process (a batch job, the `drgnx` CLI) takes its own.
- **Kept across a restart.** It is a `registration` row like an agent's: read back at start, pruned with its owner,
  and good again only while the port is the same (`kv.gateway_port`): a moved port drops it. The editor asks for its
  token again on every proven reconnect, so it learns a new port.

**Which keys the hub holds.** `gateway/keys-held {}` (user) answers `{providers: [Id]}`, the ids whose key is held, and
user subscribers get the event `gateway/keys-changed {providers}` whenever that set changes (`gateway/keys`, a
registration's `keys`; a key replaced for a provider already held changes nothing). Never a key. The editor judges a
provider usable from these, not from a key of its own. A restarted hub holds none: a reconnecting editor asks
`gateway/keys-held`, and hears `gateway/keys-changed` when its handover fills the set again.

**Forgetting a key.** `gateway/revoke-key {provider}` (user) makes the hub forget that provider's key (zeroed) and
answers whether it held one; a provider it never held is `false`, not an error. The next request for the provider finds
no key (the editor's route answers 503 `no key for P in the drgnx hub`, an agent's chain moves on and the hub asks again
with `gateway/need-keys` when an agent needs it); a request already sent upstream finishes with the key it used. The set
changes, so `gateway/keys-changed` follows. A client calls it when a key it stored replaces the old one
(the new key goes with the next hand-over): a replaced key is revoke plus
set. It only asks a connection that proved itself and starts nothing.

## Settings

Ratatoskr reads its settings through `skipan` ([settings.md](settings.md#how-the-hub-reads-its-settings-hattr-over-skipan)):
`<config>/settings.toml` (user), `<config>/machine.toml`, each served project's `.drgnx/settings.toml` (the team's,
restricted by `hattr::trust`) and `<config>/projects/<id>/settings.toml` (the user's own, project-local), over the
shipped `settings/defaults.toml`, which it embeds at build time (`include_str!`): with no editor connected the hub still
has every preset and built-in profile. The user's guide is [guide/settings.md](../guide/settings.md); the user's door
is `drgnx settings get|set` (`settings/get`, `settings/set`: a setting's value and every level that sets it, and a
value in one level's file, both user class). The hub's own readers of the store's old `setting:` kv rows are gone: the
`work.only-user-closes` and `records.adopt` settings are files, and `settings::move_old_rows` and
`hattr::migrate::move_user_file` (the old user file) are the start's install migration. An edit of a file while
the hub runs applies when the OS says the file changed (`settings::watch`: the task waits on the OS watch of the files'
folders, with no timer; on an event it checks the stamps, then `refresh_settings`; a file that does not parse keeps the
last good values, and a file that a program is writing in place is read when it is closed). A repository's `.drgnx/settings.toml` also comes in as parsed
`option:shared/…` entities through `graph/put-parsed` (`norn::parsed`). The code is
the `hattr` crate, `crates/hub/hattr/src/` (`lib.rs`: the runtime settings and `Settings`; `load.rs`: the checks,
reading and fallbacks; `profiles.rs`, `providers.rs`: the types), which the hub re-exports as `settings`.

- **Only the runtime settings.** `settings::RUNTIME` lists them with their Rust type and fallback: the
  `agents.{profiles,default,mcp,routes,openrouter,allow-unsandboxed}` (`strict`) and `ai.{providers,roles}`
  (last good). Each top-level entry of one of them is decoded through serde into its type (`AgentProfile`,
  `AgentRoute`, `OpenRouterRestrictions`, `ProviderEntry`, `RoleChain`); every other key (the editor's, a
  package's, an unknown name) is skipped, never an error, so a package's setting never stops the hub.
- **The files.** A link is followed (a stow link); what it reaches must be a regular file of at most 1 MiB, owned by
  the user and writable by nobody else. The checks are made on the opened file (opened without waiting, so a FIFO is
  refused, not waited on). A repository's file gets the size and depth limits only.
- **Fallbacks** (the user's rule, design §5.2). A file that is refused or does not read: the `strict` settings take
  their shipped defaults, `ai.providers` and `ai.roles` their last good values. An entry whose value does
  not fit falls back alone by the same rule; its problem names the file, the line and the path inside the value
  (`settings.toml line 4: agents.profiles: review.mode: unknown variant …`). The last good values are kept in
  `runtime.db`'s `kv` under `settings-last-good` (a JSON object, setting → the JSON text of the value that last
  decoded), so they survive a restart. An entry that is absent has its default, and no last good value.
- **The provider table** (design §11.1's mapping): the presets, each of the
  user's `ai.providers` entries replacing the preset of its id and going first; `url` → `base`, `auth`
  (`x-api-key`, a key variable, or neither) → `auth`, the known `caps` once each, `price` → `price`, `trusted` →
  `trusted: true` (document text may go to a `vectors`, `tei` or `ollama` server off this machine; kind `vectors` is
  another machine's `embed serve`, [vector-protocol.md](vector-protocol.md)). A provider
  with no `url` or `kind` is left out silently; one the gateway would refuse (a URL
  that is not a provider's) is left out with a problem. The gateway's table is this one
  (`Front::apply_settings`): `config/providers` is gone, folded into `config/settings`.
- **The editor's values** (`config/settings {project: null | NAME, overrides: [{name, value, source}]}` → `{applied: N}`,
  user class; `settings/overrides.rs`). The editor sends the values it and its workspaces hold: `name` is one of
  `RUNTIME_NAMES` and `value` JSON of the setting's runtime type (`ai.roles` a
  list of `{role, chain: [{provider, model}]}`; at most 64 KiB). A call replaces the whole set of that project (none:
  global); an empty list clears it (the project still counts as having sent). A project's set holds only the settings
  declared with project scope (`overrides::PER_PROJECT`: `ai.roles`, `search.rules`, `search.off`, and the user's own `agents.plugins`, `agents.hook-rules`, `agents.hook-rules-off`: see "Plugins"); every other runtime setting is
  global and security-bearing (profiles and their commands, providers and their URLs,
  `agents.allow-unsandboxed`), so a project never changes it. A name that is not a runtime setting, a global one
  in a project's set, or a value that does not fit is `invalid-params` at `overrides[N].name` or
  `overrides[N].value[.PATH]`, and nothing changes. Each set is kept as last good in `decisions.db` (kind `override`, named `global` or the project; an older hub kept it in `runtime.db`'s `kv`, and the first start moves it) and read
  again at start, so a hub with no editor connected still has them. In effect, for a setting and a project
  (`Settings::effective(name, project) -> (value, seen)`): the project's override, else the global one, else
  the settings files, else the shipped default; `seen` is false when the project never sent a set. The global overrides are
  also what `Settings::current()` (and so the gateway) reads. `config/changed {}` checks the settings files' stamps now.
- **A trust key asks the user.** An override of a setting that changes trust (`hattr::trust`: every key a repository's
  `.drgnx/settings.toml` may not set, such as `agents.profiles`, `agents.matrix`, `ai.providers`, `runners.*`) is not
  applied by `config/settings`; the hub never prompts. The answer holds it:
  `{applied: N, pending: [{id, key, old, old_from, new, origin, project}]}`, and the key keeps its value (the set's
  other keys apply at once, and a set that repeats a value already in force asks nothing). The client shows a `spurn`
  permission card naming the key, the old value with where it comes from, the new value, the origin (the
  override's `source`: the user, an extension, an agent session) and the project or "all projects", and answers with
  `config/settings-confirm {id, allow}` (user class: an agent or extension connection is `not-allowed`). `allow: true`
  applies it as an `override` entry; `allow: false`, or no answer in `PENDING_WAIT` (two minutes, read when the next
  `config/settings` or `config/changed` arrives, or a confirm), drops it with one `notice` (`id`
  `settings-override-<key>`). A held value is never written to `kv`: a restart drops it, and a confirm for an id
  nothing waits on is `invalid-params` at `id`. An origin of an agent or an extension is asked too, never approved.
- **The project levels.** The hub serves a project with `Settings::serve(root)`: the `project` level reads
  `<root>/.drgnx/settings.toml` (the worktree served last), the `project-local` level
  `<config>/projects/<id>/settings.toml`, `<id>` being the search project id (`hattr::project::project_id`, shared by
  every worktree of one repository). A project key a caller passes as the worktree's or the main checkout's path is
  taken as its id. The repository's file may not set a trust key, nor a path outside the project: one `notice` per
  skipped key naming the file and line.
- **When.** At start, before anything is served, again when the file's stamp (device, inode, size, mtime, mode, owner)
  changed when a session starts (`mcp/session`, and `agents/start` before it looks up the profile), and on
  `config/changed`.
- **Problems.** Each is a `notice` event (`source` `hub`, `id` `settings-file` or `settings-<setting>`, `life`
  `event`): a read's new problems go to the subscribers, and a new subscriber hears the current ones after its
  `subscribe` answer. They are logged too.
- **`status.settings`** is `{file: "ok" | "failed", problems: N, presets: N, profiles: N}`: `ok` also when there is no
  file; `presets` is the provider table's size, `profiles` the profile names an agent may start on (the user's, then
  the built-in ones, each once).
- **Rows.** `test/conformance/settings/*.jsonl`, among them `no-editor-still-has-presets-and-profiles`,
  `a-package-entry-never-stops-the-hub`, `a-broken-file-gives-strict-agents-and-last-good-providers` and
  `a-file-edit-applies-without-a-restart`.

## Jobs (`exec/*`)

`leidangr/src/exec/` (Task 11; its method handlers in `leidangr/src/exec/methods.rs`): `Runner::{start, get, list, stop, log_slice, log_tail}` (`exec/log`'s slice
reads lines only up to the last it answers; its `tail_bytes` form seeks to the file's end; both replace bytes that are
not UTF-8). A job's folder
`<state>/hub/exec/<id>/` holds `meta.json`, `log`, `exit` (written by the wrapper shell through a rename), `why`
(`stopped`, `timed-out` or `infra: proxy: <reason>`, written before the hub kills the group; the infra reason is also
the log's last line) and, once ended, `result.json`; a folder without
`result.json` is running. A session's job is launched with `launch::launch` (its sandbox spec) and the status pipe is
read with `gleipnir::read_status`; the user's runs with the user's rights. The command is wrapped by a shell that logs
and records the exit, and (Linux with a user systemd) by `systemd-run --user --scope -p MemoryMax=…`, a scope so the
command stays the hub's child. `Runner::open` re-attaches every folder without a result, except a networked container
job's (its meta names a `relay`): its relay died with the old hub, so the job's container is removed and the job
recorded `infra` ("the jobs service restarted, and a networked job can't keep its relay"); a graceful stop ends the running
ones the same way first (`Runner::end_networked`, "the jobs service stopped"). Then it sweeps: the containers labelled `drgnx.owner=<this hub's
tag>` that are no live attempt's (`drgnx.job` and `drgnx.attempt`, against the job store), job containers before sidecars (`sleipnir::jobs::sweep::leftovers`, shared with
the runners), and relay images (`localhost/drgnx-px:<tag>`) other than the current binary's. A sibling hub's
containers carry its own tag and stay; unlabelled ones (made before the labels) are left. Every job but the editor's
servers (a user's `no_timebox` job, up for days, started at once) goes through the queue ("Runners: the queue"), whose
local runner admits it here (`Hooks::admission`). `exec/get`, `exec/log` and
`exec/stop` answer an agent caller (`Class::Agent`, the job tools through `Coord::exec`) only for its own session's
jobs (`exec::visible`: "not yours", `not-allowed`); the norn tools refuse the same (row
`exec/an-agent-cannot-read-another-callers-job`). The graph record is
`norn::write::exec`. The `exec/runs-in-the-starters-sandbox` row (`exec::tests::exec_runs_in_the_starters_sandbox`) is
`#[ignore]`d where bwrap is missing (build containers): run it on a host with bwrap or in CI with `-- --ignored`. So are
the `launch-sandboxed/*` rows (`tests/launch_sandboxed.rs`, a session's launch spec run in a real sandbox): a
container has no user namespaces for bwrap, so CI runs them in `escape-host`'s sandbox lane; the rows of the reduced
tier run on it where the kernel has Landlock ABI 9 and on the full tier elsewhere (no runner has ABI 9 yet).

**Rows and failure classes.** `result.json` keeps every row of the whole log (`End.rows`, read a line at a time by
`vordr::rows::Reader`, whatever the job's kind: cargo test and ERT lines don't overlap; a local job has no `domr` kind
any more, and `exec/start` refuses it): its name, verdict
(`pass`, `skip`, `fail`) and a failure's class — `assert` (a panic or a `should` in the test), `build` (a compile error,
an ERT void function or a file that didn't load; it carries the symbols the errors say are missing: rustc's
`vordr::rows::MISSING` codes, `(void-function S)`), `error`, `timeout` and `infra`. A compile error is the row
`build:CRATE (TARGET)` from cargo's `could not compile` line. `vordr::rows::close` adds the row `(job)` for a job that
timed out (`timeout`), was lost or ended `infra` (`infra`), was stopped, or failed with no failing row (`error`). The
summary's `failing` names the failed rows (at most 50, `(job)` left out); `Runner::rows` reads them. The gates read
rows only (`docs/develop/orchestration.md`).

An `exec/start` that takes over a second of real time logs its phases (`exec/start took N ms: matrix …, keys …,
network …, placement …, start …`): a slow start lets a task's review overtake the run it should judge, as macOS's
did once.

The editor's own jobs are the user's `exec/start` with four more fields (`StartParams`: `name`, `env`, `memory_max`,
`nice`; `StartParams::user_only_field` names the first one a request sets). `exec::start` refuses them from a session
(`user_job`: `invalid-params`), `env` and `memory_max` from a container job, and `memory_max` on macOS; the decode check
(`check_start`) refuses a malformed size, a `nice` outside 0 to 19 and a key-like variable name
(`runstav::methods::hub::refused_env_name`, `env/set`'s check), and `exec::start` a provider's `key_env`. The job's base
environment is the hub's whole environment with `env/set`'s overlay (`ShellEnv::vars_os`) less every key-like name and
every provider's `key_env` (`user_env`; `Hooks::key_envs` reads the providers from the settings at each start); a
session's job run unsandboxed (the conformance lane) keeps a short list (`agent_plain_env`), and a sandboxed one the
tool paths (`tool_env`). `unit::wrap` hands the spec's environment to `systemd-run --scope` (the scope's command gets
the caller's environment) or to the plain shell (macOS, no user systemd). They travel in `ExecSpec.user` (`UserJob`, also in a queued job's
`Pending`, kept in the job store's `job` row); the name is in `meta.json` and on the `ExecRow`. The unit takes `memory_max` as its `MemoryMax=`;
`nice` is `nice -n N` in front of the command inside the logging shell (a scope takes no `Nice=`), the same line with
and without a unit, and the form BSD's `nice` (macOS) takes too.

A fifth user-only field, `no_timebox: true`, runs the job with no time box (the editor's servers stay up for days, and
`timebox_s` stops at 86400): `user_only_field` names it for a session (refused like the others), `check_start` refuses it
together with `timebox_s` (`invalid-params`, path `no_timebox`), and a missing `timebox_s` still means 3600. The flag is
`UserJob.no_timebox`; `ExecSpec::time_box` is then none, `meta.json` has no `timebox_s` and no `deadline` (both
optional; an older file with numbers reads as before), the `ExecRow` has no `timebox_s`, and `watch` has no timer arm
(`Meta::time_left` is none), so only the process's end, `exec/stop` or the hub's stop ends the job. The graph row records
a time box of 0. The editor shows jobs from `exec/list` and `exec-done` (see
`docs/guide/jobs.md`, "The editor's jobs").

**Progress** (`exec/progress.rs`): a job whose command line has `--progress FILE` (the Extensions view's jobs) is
watched while it runs. Every 250 ms the hub reads `FILE.plan.json` and then `FILE` (each up to `MAX_BYTES`), and for
each that changed since the last look and holds a JSON object it broadcasts `exec-progress {id, file, plan}` or
`{id, file, step}`; one last look runs before `exec-done`, so the final step is never lost. The editor's jobs take
these events instead of watching and reading the files themselves.

**Where a job runs, and moving it.** Each placement records why (`runners/queue.rs`, `why_placed`): a job whose
machine was named says "pinned by you" (`Placement.by_user`: the user's connection named it, moved it, or set its
session's preference) or "pinned by its starter"; otherwise the machine chosen and its estimate come first, then every
other candidate with the reason it was passed over (held for the head, refused by admission here, a filter's refusal
in `wait_text`'s words, or just its estimate): "r1: about 4 min, warm cache; local: every job slot of the machine is in
use". The text is `Row.placed_why`, the `ExecRow`'s `placed_why` (absent while the job waits; a requeue clears it), and
the map's `JobFact.why`; the Detail of a job's agent says "Runs on r1 · why: …".

`machines/move {target, machine}` (user class only; `starf/src/work/machines.rs`, `move_to`) answers `{moved, card?, said}`:

- `session:ID`: the session's next jobs that name no machine are pinned to `machine` (`Queue::prefer`; a job that
  machine can't take is placed as before). The choice is kept in `runtime.db` on the session's `asession` row
  (column `machine`, migration 11; the row is upserted, so recording the session again keeps it) and comes back
  after a hub restart with the queue's other state (`queue::kept`). A running turn is not moved.
- `job:ID` of a waiting job: `Queue::move_job` pins it there (`by_user`) and the queue ticks; `moved: true`.
- `job:ID` of a running job: nothing stops. The hub opens a `machine-move` card ("Restart make check on laptop? It
  stops the run on desk", choices `restart` and `keep`) and answers its id. Only the card's Restart moves it
  (`card_settled`): a job on a runner gets `attempts::Event::Move` (its attempt is cancelled there and requeued,
  `Effect::Requeue` "moved by you", a late result kept as that attempt's); a job running here has no attempt to
  requeue, so it is stopped and its start request (`Pending`) started again, pinned to the machine, as a new job.
- The job's own machine is a no-op (`moved: false`). A machine the queue doesn't know (`no runner NAME`), a job that
  runs here only, or a machine one of the placement filters refuses (trust, OS, features, the send and accept modes,
  the matrix cell) is refused, `invalid-params` at `machine`; an unknown session or job at `target`. A runner that is
  only benched, unreachable or draining is accepted: the job waits for it.

## The log feed

A client never polls a job's log. `exec/log/subscribe {id, at}` (answer `{id, from, pruned}`) makes the caller's
connection a subscriber (`exec::feed::LogFeed`, one per hub, owned by the `Queue`): the bytes from `at` come first as
`exec/log-chunk` events (`{id, attempt, from, to, at_ms, text}`), then every write as it is made, then `exec/log-end
{id, end, status}`. The events go before the answer. The connection must have asked for events (`subscribe`).
`exec/log/unsubscribe {id}` answers whether it followed the job; a job the hub does not know is refused in both.

- **Chunks.** At most 64 KiB (`CHUNK`), cut after the last `\n` of the window, else at a character start; a character
  cut by a write is whole in the next chunk. `at_ms` is the time the runner read the bytes (its clock; the hub's for a
  job that ran here).
- **Writers.** A runner's `log` frame (`QRoute::write_log`), a keyed local job's pump (`keys::pump`, after the
  redactor) and the job's end (`Inner::finish` → `LogFeed::ended`) tell the feed. A plain local job's log is written by
  its process, so the OS tells the feed: when a connection follows a running job, `Runner::follow_log` makes one
  `eitri::watch` watch of the log's folder (`Hooks::log_watch`, `holl::exec::log_watch`; no timer), which calls
  `LogFeed::wrote` at each change of the file and is dropped at the job's end. A late attempt's log (`log.N`) is
  followed by no one.
- **Slow clients.** A subscriber has a queue of at most 256 events and its events go through `send_to_lossy`. When the
  queue is full the feed drops it for one `exec/log-resync {id, end}`: the client reads the gap with `exec/log` (`at`,
  `max_bytes`) and the next chunk starts at `end`. An end the connection could not take is lost with the subscription;
  the client asks the job's row when it hears nothing for 30 s.
- **An end of the service.** A subscription lives in the process that answers `exec/*`. When that process ends, the
  connection to the hub stays, and no event says that the subscription is gone. So a follower (`jobs log -f`, the live
  view of `jobs`, `jobs check`, `runner top`, the canary of `drgnx update`) keeps the service's process id
  (`Client::follow_process`) and hears the store `services`. At each of its changes it asks `services/list`
  (`Client::still`). Another process, or none, means: wait until the service runs, then subscribe again from the next byte.
- **Pruned.** `log.first` beside `log` holds the first byte the hub still keeps; a subscribe below it starts there and
  answers `pruned`. `exec/log` by bytes answers `at`, `next_at`, `first`, `text` and `times` (the time of each line
  start, from `log.at`: one 16-byte `(to, at_ms)` record per appended chunk, written only by `link::note_time`).
- **Close.** `Front::gone` calls `LogFeed::closed`, so no subscription outlives its connection.

Tests: `exec::feed::tests::`, `exec::logbytes::tests::`, `exec::tests::log_push::`, `exec::log_watch::tests::` (`a_plain_local_jobs_chunk_arrives_before_the_job_ends`,
`a_subscription_ends_when_its_connection_closes`), `runners::link::tests::`
`the_hubs_copy_keeps_a_time_for_each_chunk`, `runners::queue::tests::link_health::a_runner_jobs_log_is_pushed`,
`jobs_log::tests::`, conformance `exec/log-subscribe-*`.

## Test progress and the quiet mark

A stage's `progress` names a reader of its test output (`sleipnir::jobs::testrun`, docs/develop/sleipnir.md, "Test
progress"). The runner's `serve` sends a `tests` frame (`hofr::TestProgress`, the whole progress each time) and, when
job-exec saw CPU above the guard's floor, an `active` frame. The queue's owner keeps them in `queue::live::Live`
(`Core::live`: the one writer; in memory only, set again by the next frame after a restart). Only a frame of the
current attempt counts (`frame_ok == Some(false)`); `Queue::apply` drops a job's facts at its verdict, requeue or loss.

- **Methods.** `jobs/tests {id}` answers `{progress}` (none for a job that does not run, or has no reader);
  `jobs/tests/subscribe {ids}` (none named: every job) answers `{subscribed}`, and the connection then hears
  `jobs/tests {job, progress}` events, each change once. `jobs/tests/unsubscribe {ids}` answers `{was}`. A subscriber
  (`queue::TestsFeed`, one per queue) has at most 256 events queued; past that its queue is dropped and, with room, the
  latest progress of each job goes: the newest state wins, an old one is never replayed. `Front::gone` calls
  `TestsFeed::closed`. `ExecRow.tests` (counts) and `ExecRow.quiet_since` are filled for a running job
  (`Queue::live_row`), and `jobs/why` carries `quiet_since`.
- **The quiet mark.** `Activity {since, cpu_at, log_at, tests_at}` holds the hub's own time at receipt of each sign of
  life (a runner's clock is never read, so a runner with a wrong clock does not make a job quiet or never quiet). The
  mark, `quiet_since(activity, now, minutes)`, is computed at each read: the latest sign, when it is `jobs.quiet-minutes`
  old (setting read at each look, `Queue::read_quiet_minutes`; default 10). Nothing is stored or repaired by a restart: a
  reattached attempt begins its clock at the reattach. A job here has a CPU reading only under the progress guard
  (`Inner::guard` → `Queue::cpu_seen`); an unguarded plain job has none.
- **The usual time.** `jobs/history` gives `p50_minutes`: the median `wall_s` of the last ten runs of a name on a
  machine (by the run's time), none under three runs.

- **The checks list.** `jobs/checks {limit?}` answers `{at, checks}`: every open check and the last `limit` ended ones
  (default the setting `jobs.checks-shown`, 20; 1 to 200), each a `CheckLine` with a `StageCell` per stage of the
  project file's pipeline (`CheckRec.pipeline`; a stage the check left out is `not-asked`). The check is the job
  store's (`job_check.rec`, a `Held`): `CheckRec` keeps `submitter` and `pipeline`, and `StageRec.needs`, as new
  defaulted JSON fields (no schema step). `Queue::checks` reads in two steps like `check_state`: the owner hands the
  writer the listing (`Store::listing_later`) with the jobs snapshot, each running job's test counts and each stage's
  usual time; `checks_from` then maps them to `checks_list::CheckIn`s, and `choose`, `line_of` and `critical_path` (pure)
  make the lines. The critical path is the chain of needs with the most seconds. The same change is on the bus: a commit
  that opens a check or ends a stage job of an open check names it in `Delta::Jobs.checks`
  (`Shared::touch`, drained at `writer::transition`); two jobs deltas join their checks.

Tests: `queue::tests::live_facts::`, `queue::live::tests::`, `queue::views::tests::`, `sleipnir::jobs::testrun::tests::`,
`sleipnir::jobs::cachestats::tests::`, `job::checks_list::tests::`, `job::check::tests::a_check_change_names_the_check_on_the_bus`,
`jobs_cli::tests::the_frame_shows_test_progress`, conformance `jobs/tests-*`, the fleet row
`fleet_runners::progress::a_nextest_stage_shows_progress_on_the_hub`.

## Runners: the jobs service's proxies

No variable that names a proxy is in the environment of the jobs service's process (`runners_service/compose.rs`,
`NEEDS`). The values come with the job environment (`jobs-port/shell-env`). The cloud client asks for them at each new
connection and the credential command gets them as its own variables (`bifrost::upstream::use_proxies`,
`handed_vars`). `ssh` gets none: the `openssh` crate starts the master and cannot set its environment
(`docs/guide/runners.md`, "A proxy").

## Runners: the transport

`leidangr/src/runners/` reaches the user's other machines (runners) over the user's own OpenSSH
(`docs/guide/runners.md`, "How drgnx reaches your machines"). A runner is a `RunnerCfg {name, host, linger, cloud,
remote}`: the registry's name (letters, digits, `_`, `-`, at most 32 bytes), the host as the user's ssh knows it, a
cloud machine's agent, certificate and pinned host key (`CloudSsh`), and the argv of its three sessions (`Remote`).
`RunnerCfg::check` refuses a host or name that would read as an ssh option or holds a space, a path in the config
that ssh would expand (`%`) or that would break its line, and an empty argv; `grace()` is an attempt's grace there
(600 s with linger, 0 without).

**The generated config** (`ssh_config.rs`). `render` writes the forced options first, because ssh keeps the first value
it reads for an option: `ForwardAgent no`, `ForwardX11 no`, `ClearAllForwardings yes`, `PermitLocalCommand no`,
`BatchMode yes`, `StrictHostKeyChecking yes`, `UpdateHostKeys no`, `ServerAliveInterval 15`, `ServerAliveCountMax 4`,
`Compression yes`, `ControlPersist 10m`, `RemoteCommand none` and `RequestTTY no` (`FORCED`). A cloud runner adds
`IdentityAgent`, `IdentityFile` (the public half of the agent's key), `CertificateFile`, `IdentitiesOnly yes` and
`UserKnownHostsFile` (paths quoted) and reads no user config. The `IdentityFile` is needed: under `IdentitiesOnly`
ssh pairs a certificate only with a named identity's agent key ("no separate private key for certificate"), and
without one it offers the user's default keys; an SSH runner ends with `Include ~/.ssh/config`, so its host name, user, port, keys and `ProxyJump` /
`ProxyCommand` stay the user's. `write` puts it at `$XDG_RUNTIME_DIR/drgnx-runners/<name>/ssh_config`, mode 0600, its
folders 0700 (made, or narrowed), replaced in one rename; a runner folder that is a link or someone else's is refused.
ssh expands `~` from the password database, not `$HOME`, so a test's `Include` reaches its own home only in a
container.

**The transport** (`transport.rs`). `trait Transport` (methods return `BoxFuture`, so a link can hold a `dyn
Transport`):

- `open(r) -> Channels`: R's master (the one it has if its socket answers, else one a previous hub left in the runner's
  folder, resumed with `Session::resume_mux`, else a new one through `connect_mux`; the master's socket is in the
  runner's folder unless its path would pass a Unix socket's limit, 104 bytes on macOS, whose per-user temporary
  folder is long: then it is in a short folder of its own, `/tmp/drgnx-ssh-<uid>/<hash of the runner's folder>`, both
  0700 and refused when a link or another user's, `ssh_config::control_dir`), then `true` on it, so a dead link
  or a login banner shows before any session of ours starts, then three sessions: control, bulk in, bulk out. Each
  `Channel` has `tx`, `rx` and `err`; `Channel::new(tx, rx)` makes one over any pipe, for a link's tests. At most
  `SESSIONS` (3) per runner, kept by a semaphore: a second `open` while they are open is refused. A link's
  `Session::close` returns only once its tasks are gone (`clock::Spawned::stop`), so a reconnect right after it
  (`runners/set`, `runners/feature`, a bench) finds the sessions free.
- `round_trip(r) -> Duration`, within `ROUND_TRIP_DEADLINE` (60 s, the keep-alive's 15 s × 4): `true` while a session
  is free, else the next bytes on the control channel (both ends ping every 10 s), so the check never needs a fourth
  session. `-O check` only asks the master's local socket, which still answers after its link died: it is
  `OpensshTransport::check_master`, never health.
- `replace_master(r)` stops the master listening (the crate's `close`, which is `-O stop`) and dials a new one;
  sessions on the old master finish or end through the keep-alive. `stop(r)` stops it the same way and forgets R.
  **The hub never sends `-O exit`**, and dropping an `OpensshTransport` detaches its masters, which stay up for
  `ControlPersist 10m` so the next hub resumes them. Sessions are opened from a handle that owns nothing (dropping it
  never touches the master); one owner per master stops or detaches it.
- `lost_because(r)`: ssh's words when the last `open` of R counted its link as lost. `LinkError::Lost` itself has none,
  because nothing decides by them. Each loss that ssh reports is a line of the hub's log (`ssh lost the link`, with the
  crate's `kind`: `Connect`, `Disconnected`, `RemoteProcessTerminated`, `SshMux`, `ChildIo`, or `Deadline`). A step of
  the registry (`registry/step.rs`: the host key, a script, the probe of `serve`) that meets a lost link names itself and
  these words to the person and in a warning of the log.
- sshd counts a session until its command has ended, not until the hub has dropped it. So the probe of `serve` (`add`,
  the update's gate) ends the input of its sessions and waits for their commands (`step::ended`, at most 10 s, then an
  error that names `serve`; an `add` then keeps no record). The link's own close does not wait for the old `serve`: up to
  six sessions are open for that moment, below sshd's default `MaxSessions` of 10.
- A `serve` that hears nothing for `lost-s` (`jobs.sizing.link`, 45 s) ends, also while it works on a probe, whose checks
  may take longer on a slow or busy host. So the probe sends the link's own `ping` while it waits (`step::pinged`).

`OpensshTransport` and `effective` are `cfg(all(unix, not(target_os = "android")))`: the `openssh` crate (native mux
only, no process mux) with `config_file`, `KnownHosts::Strict` and `ControlPersist::IdleFor(600)` on the master's
command line too (the crate's defaults, `accept-new` and `yes`, would win over the file there), the control folder in
the runner's folder. `LinkError {Lost, NeedsLogin(Login), HostKeyChanged, Refused(String)}` is never a job's result.
`classify_stderr` reads ssh's error output: Tailscale's "requires an additional check" (its URL kept for the card,
never opened), a passphrase, a host key not known yet (`Login`), a changed host key (`HostKeyChanged`, never
accepted); `link_error` makes the machine down or out of reach `Lost` and the rest `Refused` in ssh's words.
`for_runner` makes a cloud machine's unknown host key `HostKeyChanged` and any login it asks for a refusal: its keys
are pinned and there is nothing to log in to. `Redial::delay(n)` is 5, 15, 45, then 120 s. A dial of a new master that
has not ended is checked every 250 ms for a login in the master's own log (`ssh -E`): an ssh that prints Tailscale's
check (or a passphrase prompt) and then waits ends the dial as `NeedsLogin` with the text, at once and without a retry
or a local fallback; a dial still running after 45 s is `Lost`. `effective(config, host)` runs `ssh -G -F <generated> host` and reads
`forwardagent`, the forwards and the proxy (`Effective`), for the onboarding probe and the runner list.

Tests: unit rows `runners::` [D]; the fleet rows `tests/fleet_link.rs` [C] (`#[ignore = "fleet"]`) run in a fleet's
harness against real sshd (its header has the commands). The target builds only with `--features fleet`, so the
escape lane's `--ignored` run never picks it up. They need sshd set two ways, through
`DRGNX_FLEET_RUNNER_OPTS` mounting `test/runners/link/*.conf` as `05-link.conf` (read before the image's
`10-fleet.conf`): agent forwarding allowed with `--max-sessions 3`, and a `ForceCommand` that prints Tailscale's
banner. One row (`an_ssh_login_prompt_reads_as_needs_login`) needs no sshd: its fake `ssh` prints the check and waits.
Each row first shows the user's own ssh doing what the hub must not (forwarding the agent, running the user's
`RemoteCommand` on a terminal and their `LocalCommand`, opening their `LocalForward`), and that ssh reads the setting
through the hub's `Include ~/.ssh/config` (ssh expands that `~` by `$HOME`). The jump-host row needs two runners: the link
comes from `r2`'s address, and a probe through a jump host that does not answer gets no key. The dead-link row stops the
runner's sshd for the master's connection (`kill -STOP` over a second connection), which a network cut would do too.

## Runners: cloud machines

`runners/cloud/` starts and ends the user's cloud machines (`docs/guide/runners.md`, "Cloud: what you give drgnx").
`trait Provider` (`BoxFuture` methods, so the hub holds a `dyn Provider`): `preflight() -> Vec<Check>`, `start(&StartReq)
-> Instance`, `describe(id) -> InstanceInfo`, `list_ours()`, `end(id)` (one already gone is fine), `console(id)` (where
a machine prints its host keys) and `prices(sizes) -> Prices`. Every call is bounded by `CALL_TIMEOUT` (30 s) and an
answer by `MAX_BODY` (8 MiB). `CloudError {NeedsLogin(cmd), Denied, Capacity, Transient, Other}` carries the
provider's code and message, never a credential.

**AWS** (`aws.rs`): EC2's Query API (and STS `GetCallerIdentity`, the Pricing API's `GetProducts`), signed by
`aws-sigv4` (`sign-http` only), sent through bifrost's `Upstream` (HTTP/1.1, rustls on ring) and read by a small
`quick-xml` tree (`El`). `run_params` always sets `ClientToken` (the start's token: a retry returns the same
machine), the `drgnx-hub` and `Name` tags on the instance, its volumes and its network interface,
`InstanceInitiatedShutdownBehavior=terminate`, `MetadataOptions` tokens required with hop limit 1, the security group,
the spot options, and the user-data (public things only). `classify(status, code)`: a 401/403 with an expired or
unrecognised token (`ExpiredToken`, `AuthFailure`, …) is `NeedsLogin` and drops the cached credentials;
`UnauthorizedOperation` is `Denied`; `Insufficient*Capacity` is `Capacity`; throttling, 5xx and a just-started
machine not listed yet are `Transient`. `POLICY` is the IAM fixture (`aws-policy.json`), `policy_for(hub, regions,
sizes)` what `drgnx runner cloud setup aws` prints.

**GCP** (`gcp.rs`, design §6.7.1, §6.7.6, H6): Compute Engine's REST API (and Resource Manager's
`testIamPermissions`, the Billing Catalog's `skus.list`) as JSON with a bearer token, through the same `Upstream`.
`Gcp::new(GcpCfg {project, zone, hub_id, lifetime}, creds)`; a machine's id is `ZONE/NAME`. `insert_request(req, now)`
always sets the `requestId` (`request_id(token)`: a UUID from the start's token, so a retry is the same request), the
`drgnx-hub` label on the instance and its disk, `terminationTime` = now + the lifetime with
`instanceTerminationAction=DELETE`, `SPOT` with `preemptionNoticeDuration` 120 s for a spot start (`STANDARD`
otherwise), `automaticRestart` off, no service account, the network tag `drgnx-<hub id>-ssh` and the Ignition config
as `user-data`; a name that isn't `drgnx-…` is refused (the conditional role allows only those). `start` waits for its
operation (GCE reports capacity and quota there); `describe` of a deleted machine is `Gone` (GCE keeps no record);
`list_ours` is `instances.aggregatedList` with the label filter, in the zone's region; `end` is `instances.delete` (a
machine already gone is fine) and there is no stop: on GCP the guest never powers off, and the idle stop is the hub's
delete (`Sweeper::with_idle`). `scheduling(id)` reads back the deadline and its action (the first start's check).
`classify`: 401 is `NeedsLogin` (a cached token gets one retry with a fresh one first), the zone-pool reasons are
`Capacity`, 429/5xx and rate limits `Transient`, other 403s `Denied`. Tokens: the credential source's output
(`Resolver::raw`) is a token (`gcloud auth print-access-token`, used 5 minutes) or a service-account JSON key
(`parse_service_account`), whose `jwt_assertion` (RS256 by `ring`, scope `cloud-platform`) is traded at its
`token_uri`. `ROLE` is the custom-role fixture (`gcp-role.json`); `setup_check(gcp, member)` lists the VMs without a
`drgnx-hub` label and gives the `gcloud` commands (`setup_commands`), the binding with `condition(project)` when there
are any; `drgnx runner cloud setup gcp` prints both bindings. `ensure_firewall` finds or makes the two rules
`drgnx-<hub id>-ssh` (`0.0.0.0/0`) and `…-ssh6` (`::/0`), TCP 22 to that tag, the hub id in their description; one of
ours that allows anything else is refused. The pre-flight's lines: credentials, permissions (every one of the role's),
the base image (`images.getFromFamily`), other machines, firewall rules.

**Ignition** (`ignition.rs`, design §6.7.2): `render(&Machine {ca_public, principal, limits, bundle_url,
bundle_sha256})` writes the Fedora CoreOS `stable` config (spec 3.4.0). Ignition runs once, on a disk's first boot, so
each machine gets its whole setup there instead of in a baked image: the runner user (linger, subordinate ids),
`/usr/local/bin/sleipnir` fetched from the hub with its `sha256-` verification, the CA's public key, the principal and
sshd's certificate-only drop-in, the watchdog's `watchdog.env` with `DRGNX_WATCHDOG_PROVIDER=gcp` and the image's own
watchdog unit (without its first-boot dependency), `drgnx-host-keys.service` printing the fingerprints and keys to
`/dev/ttyS0` in cloud-init's shape (`ca::pin::from_console` reads them from `getSerialPortOutput`), and Zincati off (a
`config.d` drop-in and the unit masked). Files are percent-encoded `data:` URLs; nothing in it is secret, and nothing
in it powers the machine off.

**Credentials** (`creds.rs`): `Source {Command(argv), Keyring(name)}`. `run_command(argv, timeout)` runs with stdin on
`/dev/null` in a session of its own (`setsid`: no `/dev/tty`), kills its process group at the limit, and refuses a
prompt on its error output (even when it then exits 0), a failure and empty output (`CredError`); what it printed is
in a `Zeroizing` buffer, parsed into `SecretString`s (`AwsCredentials`, never `Debug` or `Clone`), and no error quotes
it. `Resolver` keeps them until 5 minutes before they expire; a keyring source reads `Keys::value`. `Resolver::raw()`
is the source's output unparsed (in a `Zeroizing` buffer), for GCP.

**The market** (`market.rs`, design §6.7.3, pure): `Policy {mode}` with `Mode {Spot, OnDemand, SpotThenOnDemand}`
(`drgnx-runners-cloud-market`, the default the last). `History::record(region, at, Event {Preempted, NoCapacity})`
keeps only what can still matter (`WINDOW_S` + `FALLBACK_S`). `choose(region, now, history)` is on-demand in a region
where two events of one kind came within `WINDOW_S` (1 h), for `FALLBACK_S` (6 h) after the second;
`for_job(restartable, …)` never gives a job that can't be restarted spot (on-demand, or none with `spot` only). A
runner's `preempting` frame (its watchdog's notice, `docs/develop/sleipnir.md`, "The watchdog") ends its attempts
`infra: preempted` and requeues them at once (`attempts`, `Event::Preempting`).

**Endpoints**: the providers' own, `https://` only. A `test-hooks` build reads `DRGNX_TEST_CLOUD_ENDPOINT_AWS` /
`_GCP` and accepts `http://`, for `ratatoskr-mock cloud` ([testing.md](testing.md), "The cloud mock").

Tests: `runners::cloud::` [D] (the SigV4 test suite's `get-vanilla`, the `RunInstances` parameters, the error
classes, the policy's statements, a prompting credential command, the market's fallback and restartability), and [B]
rows against the mock with its virtual clock (`start_describe_end_round_trip`,
`a_retry_after_a_crash_returns_the_same_instance`). GCP: [D] `gcp::insert_always_has_deadline_delete_and_request_id`,
`gcp::jwt_fallback_signs_with_ring` (a key `ssh-keygen` makes, verified by `ring`),
`ignition::ignition_turns_zincati_off_and_holds_no_secret`, `ignition::the_guest_never_powers_off_on_gcp`; [B]
`gcp::a_stopped_vm_is_deleted_by_the_sweeper` (and an idle one), `gcp::the_deadline_deletes_with_the_hub_down` (the
mock's clock moved to the deadline with no client running; the firewall rules, the console, the prices),
`gcp::a_shared_project_gets_the_conditional_role_warning` (the role, the setup's commands, the pre-flight).

## Runners: cloud spend, the sweeper, the network rule

**The meter** (`meter.rs`, design §6.7.5): `Meter::new(Rates, month_spent)` per month, from that month's records.
Per machine (`Started {machine, runner, provider, region, size, market, price_h, disk_gb, at}`): running seconds ×
the price at its start, its disk's GB-hours, its public IPv4 address-hours (`Rates`, AWS's list prices by default)
and the bytes it sent back (`sent`) at the egress price; and the images' storage (`images(gb, now)`, the `images`
record). `tick(now)` gives one `CloudSpend {machine, provider, region, type, market, from, to, amount}` per whole
machine-hour, each once; `end(machine, now)` the last part-hour; `write(db, rec)` puts it in the graph as
`cloud_spend:<machine>.<from>` (`("hub", Class::System)`, `norn::write::runners`). `spent(now)` is the records and
what runs since.

- `gate(now, cap, size, price_h, busy_s, idle_s, running, needs_login)`: while the credentials need a login, the
  card's text (`needs_login_text`: "Run CMD, then Runners: Retry Cloud", CMD in backquotes); at the cap `"cloud cap: $50 of $50 used; no new cloud work"`; and a
  start whose `forseti::cost::projection` passes the cap `"cloud cap: $41 of $50 used; a c7a.4xlarge for ~40 min would
  pass it"` (dollars from $10, cents below; the minutes are busy + idle).
- `check(now, cap, machine_hour, CHECK_S) -> CapAct {Go, NoNewWork, StopAll([(instance, runner)])}`, through
  `forseti::cost::guard` one check (10 s) ahead: on `StopAll` the hub runs a sweep with `CapState::PastCapPlusHour`,
  which ends every machine, and `Queue::cloud_gone(runner, now)` requeues their attempts at once
  (`attempts::Event::CloudGone`; a job that can't be restarted ends lost).

**The sweeper** (`sweep.rs`, design §6.7.6 layer 3): `Sweeper::new(hub_id, Bounds {lifetime_s, unreachable_s})`;
`pass(provider, now, reached, cap) -> Pass {Done(Swept), Paused(cmd), Failed(e)}`, at hub start, every `EVERY_S`
(600 s) and on the cap's stop. It lists the provider's tagged machines and skips (into `Swept::not_ours`) any without
`drgnx-hub=<this hub>`, whatever the list returned. A running machine `reached` says the hub has no link to goes into
`reattach`, and is ended after `UNREACHABLE_S` (300 s) unreached in a row; a machine past its lifetime (its
`launchTime`, `InstanceInfo::launched`), a stopped one, and with `PastCapPlusHour` every one is ended
(`Ended {Unreachable, Lifetime, Stopped, Cap, Idle}`). Where the idle stop is the hub's (GCP), `with_idle(idle_s)`
ends a reached machine that `idle_since(id, Some(t))` (its watchdog's `Idle {since}`, through `serve`) says has been
idle that long; `idle_since(id, None)` is busy again. A `NeedsLogin` pauses it (`paused()` names the command, nothing is
ended); the next pass the credentials work for resumes and ends what is past its bound by then.

**The network rule** (`net.rs`): `ensure_rule(&Aws)` finds or makes the region's one security group
`drgnx-<hub id>-ssh` in the default VPC, tagged `drgnx-hub` at creation, and gives it the one rule TCP 22 from
`0.0.0.0/0` and `::/0`. A group of ours with no rule (a crash between the calls) gets it; one with any other rule is
refused, never used.

Tests: `forseti::cost::` [D] (`docs/develop/forseti.md`); `runners::cloud::meter::` [D]
(`the_reason_text_is_the_designs`, `cap_plus_one_hour_stops_now`, `the_meter_counts_disk_ipv4_egress_and_images`); and
against the mock with its virtual clock [B]: `sweep::ends_an_unreachable_tagged_machine_after_5_minutes`,
`sweep::stops_every_machine_past_the_cap`, `sweep::never_touches_an_untagged_instance` (with a list that returns the
whole account), `sweep::creds::expired_pauses_the_sweeper_and_it_resumes`, `net::the_rule_is_port_22_only_and_tagged`.

## Runners: cloud SSH

`runners/cloud/ca.rs` (design §6.7.4). Keys are `ring` ed25519 (the plan's fallback: `ssh-key` 0.6 would add sha2
0.10), and the OpenSSH formats are written here:

- `Ca::new() -> (Ca, PublicKey)`: one CA per hub. `to_secret()` is its unencrypted `openssh-key-v1` PEM as a
  `SecretString`, for the editor to write to the keyring; `from_secret` reads it back from `runners/keys`. Its seed is
  a `Zeroizing` array; nothing writes it.
- `UserKey::generate()`: a fresh key per redial, in memory only.
- `Ca::sign(user, principal, valid) -> Certificate`: an `ssh-ed25519-cert-v01@openssh.com` user certificate, the
  principal as its only principal and key id, valid from now less 60 s (clock skew) to now plus VALID (1 h), with no
  critical options and no extensions (no pty, no forwarding). Public: written beside the key's public half.
- `Agent::start(runtime_dir)`: the hub's own `ssh-agent -D -a $XDG_RUNTIME_DIR/drgnx-runners/agent.sock` (`$TMPDIR`
  on macOS), ready when it prints `SSH_AUTH_SOCK=`. `add(key, lifetime)` is `ssh-add -t SECS -` with the PEM on
  stdin. Both run with a cleared environment (`PATH` and our `SSH_AUTH_SOCK` only), so the user's agent is never
  asked. Dropping it stops the agent.
- `pin::from_console(text) -> Vec<HostKey>`: the machine's host keys as cloud-init's `write-ssh-key-fingerprints`
  prints them: the fingerprint lines (after `logger`'s syslog prefix) and the public keys, the last pair of blocks
  winning. A key counts only when its SHA-256 is among the fingerprints; a console without both blocks, a key the
  fingerprints don't list, or no key refuses the machine. No trust on first use. `pin::known_hosts(host, keys)` is the
  machine's `UserKnownHostsFile`. The GCP image (Fedora CoreOS has no cloud-init) prints the same blocks.
- `ssh_config::write_in(runtime_dir, name, file, text)` writes those public files into the runner's folder, 0600.

Tests: `runners::cloud::ca::` [D] (a certificate's fields and its signature, the CA's bytes in no file after signing,
the user's agent untouched with `SSH_AUTH_SOCK` on a recording listener, the console's refusals), and the fleet rows
`tests/fleet_cloud.rs` [C] (`fleet.sh up --cloud`: a mock cloud's machine reached by certificate only, a changed host
key refused).

## Runners: the AWS image

`runners/cloud/image.rs` and `user_data.rs` (design §6.7.2). drgnx's own image is Fedora Cloud 45 with everything a
runner needs baked in, so a started machine is ready in about a minute.

- `image::build(api, list, cfg, inputs) -> Built {id, reused, base}`: resolves the base (`resolve_base`: Fedora's
  published `releases.json` through `FedoraList`, parsed by `parse_fedora_list` for the release, region and arch;
  else the caller's named fallback; else `unavailable: no supported base image`), hashes the inputs with the base
  (`user_data::input_hash`), and returns the image already carrying that hash (`reused`, no machine). Otherwise it
  starts the build machine (`ImageApi::start_builder`: on-demand, **stops** at power-off instead of terminating),
  waits for it to stop (`wait_stopped`, bounded by `BuildCfg.wait`, 10 s polls on the hub clock), images it
  (`create_image`: encrypted block device, the hub's tag and `drgnx-version`, `drgnx-bundle`, `drgnx-input-hash`,
  `drgnx-built` on the image and its snapshot), ends the machine (also when imaging failed), and keeps the newest two
  (`keep_newest`; the older ones are `deregister`ed with their snapshots).
- `user_data::render_build(inputs)`: the build machine's cloud-config. It installs git, podman, the runner bundle
  (checked against its SHA-256), the watchdog and first-boot units, the CA's public key, the `runner` user, the
  project images by digest, the git mirrors fetched from the hub and a warm cargo registry, then runs `FINAL_STEPS`:
  remove `/etc/ssh/ssh_host_*`, `cloud-init clean --logs`, `sync`, `systemctl poweroff`. `ssh_deletekeys` is set, so
  each instance makes its own host keys. `BuildInputs` takes public data only and refuses anything else (a private key
  line, a URL with credentials, an image not named by digest).
- `user_data::render(ca, principal, limits, flavor)`: an instance's user-data, **public things only** (the principal,
  the watchdog's limits, optionally a newer CA public key). Any process on the machine can read it from the instance
  metadata. `image/drgnx-first-boot` reads it at boot (IMDSv2), writes the `TrustedUserCAKeys` and
  `AuthorizedPrincipalsFile` drop-in and the watchdog's limits, and reloads sshd.

Tests: `runners::cloud::image::` and `user_data::` ([D] pure: `user_data_holds_no_secret`,
`host_keys_removed_before_the_snapshot`, `keeps_the_newest_two_images`; [B] `image::build_then_start_from_it` against
`ratatoskr-mock cloud`, the guest's power-off played by the test at the one point the build waits), and
`test/runners/image-units.sh` (the first-boot script against a stand-in metadata service, and the units, in a
container).

## Runners: attempts

Every placement of a job on a runner is an **attempt** with a nonce the hub made (`hofr::JobRef {job,
attempt, nonce}`), and every frame about it carries all three.

**The attempt state machine** (`runners/attempts.rs`) is pure: `Core::step(now, Event) -> Vec<Effect>`, no I/O and no
clock, so `tests/runners_orders.rs` runs it in every order of what can happen to an attempt. Events: `Placed {job,
attempt, nonce, runner, grace_s, restartable}`, `Started`, `Finished {runner, r, result}`, `FrameFrom {runner, r}`,
`Refused {runner, r}` (an offer the runner refused: back to the queue, never lost), `LinkLost {runner}`, `Hello
{runner, listed}`, `GraceEnded {job, attempt}`, `CloudGone {runner}`, `Preempting {runner}`, `HubRestarted`, `Cancel
{job}`. Effects: `Verdict {job, attempt, result}`, `Requeue {job, reason}`, `Lost
{job}`, `Ignore {notice}`, `ResumeLog {job, attempt, offset}` (send `attach`), `KeepLate {job, attempt}` and
`SendCancel {runner, r}`. States: `offered`, `running`, `detached {since, grace_until}`, `finished`, `requeued`,
`lost`.

- A frame counts only from the runner the attempt was placed on and with its nonce (`frame_ok`); anything else is an
  `Ignore` with a notice and changes nothing. A `hello` that lists an attempt the hub never gave that runner is ignored
  the same way, but the runner is told: one still running gets `cancel` (nobody waits for it, and it holds the machine),
  and one that ended gets `done`, so its folder goes.
- **An offer is bounded** (review L2): an `offered` attempt with no word from its runner (no `started`, no `refuse`, no
  frame of it) for `OFFER_WAIT_S` (600 s) is taken back at the next tick: its runner gets `cancel`, and the job goes back
  to the queue as a refusal (`refused`), or ends cancelled when it was stopped. Its time is the clock's deadline
  `Due::Offer` (a peer that may vanish: no event can say a dropped offer).
- **One machine has one attempt of a job at a time.** When the hub tells a runner to stop an attempt and its job goes back to
  the queue (an offer taken back, the user's restart, an eviction by a drain, no word past the wall maximum, a late attempt
  that a `hello` lists, for example when its runner was away for longer than its grace), the attempt's record
  keeps the stop (`Attempt::stop`, `StopSent::Waits {until}`). Until the attempt ends there, `Queue::candidates` keeps that runner off the job with the reason `WaitReason::LastAttempt {attempt, until}`; any other machine may take the job
  at once. The wait ends on the runner's word (`finished`, a `refuse`, or a `hello` that does not list the attempt), or at the
  limit of `LAST_ATTEMPT_WAIT_S` (120 s, `Due::LastAttempt`: a runner that dropped the attempt has nothing to say). At the
  limit the record says `StopSent::Over`. While the wait runs, a second stop does not move the limit, and it is in the store,
  so a hub that starts again waits only for what is left. A `hello` that still lists such an attempt gets the `cancel` again;
  after `Over` it proves that the attempt lives, so the wait starts again (`Core::stop_sent`).
- **A cancel is its attempt's** (audit D4): `Cancel {job}` notes the attempt it was owed to (the job's current one), and
  only that attempt ends cancelled by it; a later attempt of the same job starts with no cancel.
- **`detached`** is exactly the design's (§6.9): no verdict, and the runner's control link is down (`LinkLost`), or the
  hub restarted (`HubRestarted`) and the runner's `hello` hasn't listed it yet. It is a state, never a verdict. It ends
  `running` when the `hello` lists it running or finished (the log resumes from the hub's offset, and a finished one
  then sends its `finished`); requeued (`infra: runner lost`) when the `hello` doesn't list it or lists it lost, when
  the grace ends (`graces_due(now)`, read at each tick), or when the cloud says the machine is gone; `lost` instead
  when the job isn't restartable. The attempt alone holds the grace: the job's own row has no time for it, so one place
  decides, and the rows that the attempt gave are read before its job goes back. A restart of the hub gives each open
  attempt its whole grace from then on (no runner could be heard while no hub ran) and keeps the first `since`.
- **The grace** is the runner's, passed in at `Placed`: the registry's (`RunnerCfg::grace()`, 600 s with linger) while
  the runner's last `hello` says it lingers, 0 when it says it doesn't, where a lost link ends the attempt at once (the
  runner's jobs die with the login). Each `hello` is read again: one without linger sets the grace of the runner's open
  attempts to 0 (`Core::set_grace`), so linger turned off between two `hello`s ends them with the next lost link.
- **Only `finished` gives a verdict.** A preemption requeues at once (`infra: preempted`), never a verdict and never an
  eviction. A cancel sends `cancel` to a running or offered attempt and waits for its `finished` (or the offer's
  `refuse`). A detached attempt, whose runner can't be told, stays detached with the cancel owed (the job's row in the
  attempt table says `cancelled`, so a hub restart keeps it): the runner's next `hello` that lists it gets the `cancel`,
  and a grace that ends first ends it `cancelled`. Until then the job is `stopping`: a verdict at once would end the job
  and forget the attempt, and the runner, never told, would run it on.
- **An attempt that could not start** (`infra: setup`, e.g. a slow podman on a loaded but healthy runner) is like a
  preemption: the job goes back to the queue with its reason and no end, so the jobs that need it keep waiting, and the
  runner gets no strike for it. The job store counts these sends (`infra_requeues`, kept over a restart); after
  `jobs.sizing.infra-setup-max` (2) sends (`Core::ctx_for` reads it for the job's runner and project table, so a project may
  only lower it; the transition, the store's count and the queue's strike all take it from `Ctx`) the next `infra: setup` ends the job `infra` and is the runner's strike. Each send makes the
  runner's health check due, so a runner that keeps failing its setups is benched by a failed check (a strike), and a
  healthy one is proven. A count, never a timer. Only `setup` is sent back, and, for an artifact's build that may run
  again, a kill on the runner's side (`killed`, `killed from outside: WHO`, `oomd/killed`; reason `Requeue::Killed`, on
  the same count): a build makes the same files on each run, so the kill says nothing of it. A killed command still
  ends. A job of any kind that its runner stopped because the disk was under its stop floor (`disk`; `Requeue::DiskFull`)
  goes back on the same count and waits for space; it is no strike. Its result says what the disk watch read (`disk_full`:
  the free space, the floor, what it had written), the store keeps it (`Job::disk_full`), and the job goes again only when
  that need fits over the floor (`Job::disk_need_mib`). Its wait and, when the count is used up, its end say the numbers. `sync`, `image` and the other infra ends still end the job
  and strike. The runner's controller writes
  its own reason: a unit it killed (shed, the one-job kill) that ends before job-exec wrote a result ends `shed`
  (`serve::pump`, read from the attempt's control record), never `killed`.
- **Late results** (L8): an attempt whose job was requeued that still finishes is `KeepLate`: its log, patch, outputs
  and rows are kept as that attempt's, never applied, and never replace the current attempt's verdict.
  A late attempt gets a `cancel` after each `hello-ok` that lists it while its job has not ended; after the job's end, one
  whose rows another attempt reran gets it, and one of a job without rows runs on. Only the state
  `requeued` in the attempt's own record says that it is late: a refused offer was no start, so it goes back to the queue at once,
  with no read of a log for its rows (a refusal for a lost result then finds the job in the queue), and the next offer has the same
  attempt number, and a mark by number would stop the attempt that runs. An end by a `cancelled` verdict with no stop in
  the store reads as `stopped` by the runner that said it, never as a failed step. The rule reads the job's record, so it
  holds after the job has ended, also by the user's stop. The log route and the redactor read the same record: the log of a
  late attempt keeps its redaction after the job's end. With the record pruned nobody knows if the log holds keys, so none
  of it is taken in: the late attempt gets a `cancel` and no `attach`, and the hub forgets it, so its next `named` list
  lets the runner remove the attempt's folder. The log of an attempt is a late one's (`log.N`, `Core::late_log`) from the
  moment its job goes back to the queue, not from the next offer: else what the runner still sends would begin the next
  attempt's `log`.
  The label `shared` (it keeps a result out of a gate) comes from the machines of the rows that count, not only from the
  last runner: one row of a shared runner, or of a runner that was removed, gives it (`Queue::shared_of`). When the rows
  are done while another runner has the offer, the end names the attempt and the runner that gave the latest row.
- `restore` puts the database's attempts back after a restart, before `HubRestarted` detaches the open ones. Of a job that
  ended only a `requeued` attempt comes back, so the first `hello` stops it if its runner still runs it. `forget`
  drops a job once its verdict is recorded and no late attempt is open.

**The link session** (`runners/link.rs`). `Session::start(runner, Link, Channels, route, events)` reads and writes the
control channel with the protocol's codec (a frame's line, then the chunk its `len` announces), pings every `ping-s`
(10 s), answers the runner's pings, and reports the link lost (`LinkEvent::Lost`) after `lost-s` (45 s) without a byte: a
big frame that still comes is a sign of life before its end
(the machine's `jobs.sizing.link`, read when the link starts: `Queue::link_of`; the runner gets the same table in the
`machine` frame and keeps the same two timers on its side), at an EOF without `bye`, or at a channel error; a `bye` is `LinkEvent::Bye`. A `log` frame is appended
to the file `Route::log_path(runner, r)` names, only for an attempt the route accepts (placed there, with its nonce),
through `append_at(path, offset, bytes)`: only the bytes the hub's copy lacks, so a chunk sent again after a
reconnect is never doubled and a gap is refused; `LinkEvent::Logged {r, upto}` says where the copy ends, which the
next `attach` sends as its `log_offset`. Every other frame is a `LinkEvent::Frame`. A `key` frame's encoded bytes are
zeroed once written. Dropping the session ends it; the runner's attempts run on.

Tests: `runners::attempts::` and `runners::link::` [D]; `tests/runners_orders.rs` [A] (every order of a lost link, a
reattaching and a non-listing `hello`, a restart, the grace, a preemption and a wrong nonce around a `finished`,
exhaustively, then 2000 drawn orders with a cancel); `tests/fleet_runners.rs` [C] (`#[ignore = "fleet"]`, its header
has the commands; like `fleet_link` it builds only with `--features fleet`, out of the escape lane's `--ignored`): a
job's log cut mid-stream and reattached equals the runner's file byte for byte.

## Runners: the job store

A job's state lives in one place: the `job` table of `jobs.db` (made in `runtime.db` by migration 20, moved by its step 12), written only by
`runners::job::Store` (`runners/job/`). The queue's owner keeps the jobs in memory as a write-through copy: it changes
the copy and stages the rows in the same step, and the writer thread commits them (below). Nothing else keeps a job's
state.

A job's row does not hold the same big list three times (`job/blobs.rs`). The list of artifact build specs that a check's jobs
share (300 KB; it is in the job's spec and its placement's pack; a row of before the start request lost its placement also holds
it in `pending`) is written once to `job_blob`, by the digest of
its JSON (sha256), and the row names it as `{"$blob": digest}`; a list under 2 KB stays in the row. `put_op` writes the list in
the transaction of the job's row (`insert or ignore`), and the loader reads each digest once. A `Job` in memory is whole, but
the lists are one `Arc` (`JobSpec::artifacts`, `PackJob::artifacts`): the loader gives every job that names a digest the same
`Arc`, so a hub that starts again over thousands of jobs holds each list once. The start request (`Pending`) holds no placement:
the job's `place` is the store's one copy. The retention pass removes the lists that no row names
(`blobs::sweep`: the digests are read from all rows once; a row that does not parse keeps every list, with a warning). Schema step 6 writes every
existing job row in this form and drops none.

The values that many jobs hold the same are kept the same way, from 1 KB on: what a spec is derived from, a start's
container and the project's sizing table. A row holds no fact twice: a start's command and session are left out when the
job's spec and the job say the same. The facts that are listed or searched are also columns of `job` (`kind`, `session`,
`submitted`, `name`, `project`, `verdict`, `stage`, `stage_digest`; `job/columns.rs`), written with the body.

The test rows of a run (`job/testrows.rs`) are not kept as whole names: the names are sorted, one list for each crate
(the part before the first `::`), each list once in `job_blob` by its digest; the list of those digests is also kept
once; and `job_tests.rows`, `job_check.rec` and `job_check.ended` hold that digest and `(position, verdict)` for each
test that did not pass. A reader gets the rows in name order. The sweep counts the names of all these places. Schema
step 17 adds the columns and writes every existing row in these forms; a body or a row that does not parse stays.

An ended job holds no pack, in memory and in its row (`Job::drop_work`): it is the biggest part of a stage's record,
and only a run needs it. Two of its words stay, the stage name and the compile word (`Job::stage_name`,
`Job::compiles`). Step 17 drops it from the ended rows too.

The store's map of jobs holds the jobs that have not ended; an ended job is in a second map (`Store::ended`, shared with the
readers that cannot ask the owner, each entry with the number of the batch that ended it) until `prune` drops it (`jobs.ended-days`).
An entry there is not the record (`job/gone.rs`, `Gone`): it is the facts that the owner asks for (its end, attempt, kind,
session, stage, keys, red ends), the list of its artifacts packed (`job/listed.rs`: one pack for every ended job that used
the same list, kept while such a job is kept), and the record packed with zstd. A reader that needs one
fact takes a `Store` accessor for it; only `Store::record`, the writes to an ended job and the restart reads of
`exec/finish.rs` unpack, the list with the record. So 7,500 ended jobs hold about 20 MiB (291 with whole records;
`exec/tests/memory.rs`). A question about one ended job costs what it did before: `jobs why` and `jobs log` of an
acknowledged job read `jobs.db`; a reader of the store's copy unpacks one record and one list (some ten KiB).
The map that every owner turn changes, and that each batch's snapshot shares, so does not grow with the days the store keeps
ended jobs, and `next_due`, `run_due` and the per-frame looks (`thaw_frozen`, `move_frozen`, `review_held_on`) read the live jobs
only. `get`, `rev` and `jobs` read both maps.

A job with a row that cannot be read is **set aside** at the start (`job/load.rs`): a body in `job`, `attempt` or, for a live
job, `job_units`, `job_listing` or `job_input` that does not decode, or a list that is not in `job_blob`. The other jobs load. The
job is in no map; `Store::unread(id)` has the reason, the log says it in one warning for each start, and `jobs/why` gives it for
the job and at the end of the chain of a job that needs it. Its rows stay as they are: `prune` leaves them out, and a job with
its id, or a new job that needs it, is refused with the reason (a build's id is its key's, so that build waits until the row is
readable). A job that waited for it before goes on waiting, and so does its check: its end is not known. A runner that still
has an attempt of it is told what it is told of any attempt that the hub does not know. Only a bad row does this
(`villa::Kind::Invalid`): when SQLite cannot read the file or a table, the load fails, so no hub starts with jobs missing.

**A row that cannot be read, in any table.** The start reads every table through one reader (`job/rows.rs`: `read` with a
`Rows`, the table, how many columns are its key, and what the hub does without a row). A bad row never stops the load: it stays
in the file, the hub uses the safe value, and the log has one warning for each start with the table and the key.

| Table | The safe value |
|---|---|
| `req` | the command counts as made: its repeat is refused, and names the request |
| `runner_health` | the runner is unproven, so its check runs before a job goes there; a bench of it is lost |
| `runner_allow` | nothing on the list is allowed (`Allow::lost`); the wait of each job that needs the list says so, `jobs/allow` answers `lost`, a removal is refused and the next entry is the new list |
| `artifact` | each column alone: pins become the user's pin, a trust the strictest one, a digest or a number none; without its variant or its kind the row is left out |
| `artifact_copy` | no copy: the runner's inventory brings it back; a copy that is wanted takes the build of its id that goes on |
| `outbox` | the effect is not carried out |
| `job_check` | the check is not shown and ends no batch |

The two numbers that a start counts on from, `epoch` in `meta` and the store's row in `version`, have no safe value: from 0, an
old version of a job would count as a new one. The load fails (`rows::start_number`), the hub runs with its runners down, and
the reason names the table, the key, the value and the ways back.

- **The state** (`job/phase.rs`): `Phase` is the only state a job has, and its reason is data, never text:
  `Held(Needs(ids) | StatePath {path, holder})`, `Ready {why, since, deadline}` with `Why = New(requeue) | Behind(p) |
  Drain(m) | Card(reason) | Machines(each machine's Refusal)`, `Starting {site, attempt, since, unit}`, `Offered
  {runner, attempt}`, `Running {site, attempt}`,
  `Detached {runner, attempt, since}` (its grace is the attempt's), `Stopping {stop, site, attempt, since}` and `Ended(End {verdict, at,
  how})`. A `Refusal` is one machine's: its `WaitReason`, its class (`Transient`, `NeedsUser(command)`, `Never`) and
  when it was last heard from. The words are rendered from these (`job/render.rs`), never stored.
- **The one rule** (`job/transition.rs`): `transition(job, event, ctx) -> (Phase, Vec<Effect>)` is pure. A wait on
  machines that only the user can end (every refusal `NeedsUser` or `Never`) ends the job at once as infra, naming
  every machine with its command; a wait that may never be met (a gap, a priority ahead, a machine that never comes, a
  refusal no card answers) ends at its deadline (`since + min(timeout_s, jobs.wait-limit)`, kept from the first such
  wait; the setting is read at each transition through `Queue::read_wait_limit`, so a change applies to the next wait), naming each machine with when it was last heard from. A wait the jobs ahead bound has no deadline
  (`Why::bounded_by_others`: a drain, or a machine refusing only for its room, a room kept for another job, its island,
  threads, disk bandwidth or an output folder): each job ahead has its own time box, and its end frees the wait. A
  card waits for the user with no deadline. A stop works from every phase that has not ended: one with no attempt ends
  cancelled, one on a runner is `Stopping` (its cancel sent) until its end or the stop wait, one here is `Stopping`
  (its kill asked, as `Outcome::Kill` to the job layer, the one place that kills a job's process group) until its process exits.
  The job is due at the end of the stop wait (`STOP_WAIT_S`), and the clock then asks for the kill again (the phase stays,
  its wait begins again); a restart that finds the unit alive asks for it too. A restart detaches what ran on runners, ends what ran
  here when its unit is gone, keeps a stop, and changes nothing the second time.
- **This machine's room** (`Job::room`): the placing here writes the job's grant (memory, cores), its expected time,
  its start and its priority on the job in the `Placed` transition. The room in use is the store's jobs running or
  stopping here with their rooms (`St::local_running`, read at every look and lifted to each job's effective
  priority); a job's room goes only in the transition that sees its process exit (its verdict, or a restart that finds
  its unit gone), never at a kill, a time box or a requeue (an attempt here never goes back to the queue). What each
  job's slice uses is an observation of the tick, keyed by the store's jobs here, never a list of what runs. A restart
  reads the room back from the store alone; an adopted job keeps its placing's room. The admission's `Slot` passes to
  the process once it runs (`Slot::to_process`): the job layer releases it at the exit, so a hub that stops while the
  job runs (its tasks dropped) leaves the job running in the store for the next hub to adopt. No file is written for
  other schedulers: they count the job through the lower `MemAvailable`.
- **The one writer** (`job/store.rs`): `Store::apply(id, event)` reads the job, runs the transition and writes the job,
  its `job_event` row (the phase history) and what an end causes to the jobs held for it (a need that ended without
  passing ends its consumer as infra) in one transaction; an event the phase can't take is refused and nothing is
  written. Every commit of the store ends in one place, `publish::commit` (`job/publish.rs`): the store's durable
  version goes up by one, the commit's own version-carrying rows (a command's kept outcome) are written in the same
  transaction, and after the commit the new version is sent on the store's one door (`Store::publish_to`, a watch: a
  slow reader sees the latest version, nothing is queued); no other site bumps the version or publishes a change. A runner's health is its own row
  (`runner_health`), never a `kv` key. `submit` refuses a need the store doesn't hold (never read as met). An ended job stays in the table
  (`prune` drops those older than `jobs.ended-days`), so a consumer submitted later reads its end.
- **The commit path and the ack** (store batch 6c; `job/writer.rs`, `queue/gate.rs`):
  - The queue's owner thread decides from the jobs in memory (`Store`, write-through: the owner changes its copy and
    stages the rows in the same step). It reads no file and never waits for the disk.
  - Each owner turn's rows are one `Batch`. At the end of the turn the owner numbers it (`seq`), hands it to the file's
    urdr store as one write with no answer (`urdr::Handle::enqueue`), and goes on. One batch has one store version.
    The reads that wait for the batch (`Store::later`) go in the same write, which stages them.
  - The urdr store's thread (`urdr:jobs.db`) owns the one writing connection, on the hub's disks. It commits up to 64
    waiting batches in one transaction (`OnFail::EndStore`, `Commit::Durable`: `synchronous = FULL`). A failure aborts
    the whole group: nothing of it is acknowledged, the store ends (`Ended(Failed)`), and the owner ends. The restart
    reads the file as the last ack left it. A `jobs.db` that was moved or replaced ends the store in the same way
    (`Ended(FileChanged)`); the close of the store looks too, so a rebuild after a panic never opens a file that was put
    there since the last write. An owner that ends by itself writes the reason once (`Queue::down`) before it drops what
    waits; each ask, `Runner::down` and `status.degraded` read it there.
  - After a commit the store's publish hook puts each batch's change on the bus and runs the batches' reads (so what
    they send is there when the owner hears the ack); then the store's acks move and its
    wake (`Writes.on_acks`) wakes the owner (`Msg::Acked`, a tell: it needs no permit, so a full mailbox does not stop
    it). The same wake comes when the store ends.
  - **A full store queue is `StoreBehind`, never a blocked owner.** The store's queue holds 256 requests. While it is
    half full, the owner decides no new start. A seal that meets a full queue takes no number: the batch stays open,
    whole, with its reads, and goes at the next seal, which the next ack starts (an event, not a timer).
  - **Nothing outward leaves before its ack.** A frame to a runner, the answer to an asker, what the job layer gets and
    file work are thunks in the gate. The end of the turn binds each thunk to the batch of that turn, also when a full store
    queue did not take the batch: then to the number that it gets at a later seal (`Store::written_in`). A thunk runs on the
    owner when its batch is acknowledged, in the order it was made. A batch that the store did not take because it had ended
    is never acknowledged: its thunks are dropped, and each ask in them gets an error. Tests:
    `an_answer_waits_for_a_batch_that_a_full_store_queue_did_not_take`,
    `a_write_that_an_ended_store_did_not_take_is_never_acknowledged`.
  - **Duplicates.** A command's `(actor, req)` keeps its outcome with the number of its batch. A duplicate changes
    nothing, and its answer waits for the ack of the original's batch.
  - **Versions and revs.** A shown rev is `epoch << 32 | rev`. The epoch goes up by one at each start of the owner, so a
    rev read before a restart or a rebuild never matches after it.
  - **Views.** The owner publishes two snapshots: `mem` (as decided) and `acked` (as the last ack left it). A reader
    that only shows reads `mem` (`Queue::read_jobs`). A reader that acts outside on what it reads takes `acked`
    (`Queue::read_jobs_acked`): the restart's `live_units`, `unrecorded_ends` and `reattach`.
- **How far the writer is behind** (M12): `wdepth` is the batches sent and not acknowledged, `wage_ms` the age of the
  oldest of them on the hub's clock. `drgnx debug stacks` shows them in the owner's part, `status` as
  `jobs_writer`.
- **What the owner spends on each kind of message** (`queue/kinds.rs`): the owner times every message under its kind (a
  runner's frame by its `t` word, any other by what it is). The owner's part of the stall dump names the kind in hand and
  for how long, then the kinds by total time (count, total, longest). The warning of a batch over 100 ms names the kind
  that took most of it.
  - While `wdepth > 256` or `wage_ms > 30 s`, a tick decides no new start: each queued job waits with the typed reason
    `StoreBehind {depth, age_ms}` (written once for the episode). The jobs ahead bound this wait: it has no deadline.
  - A slow commit holds only the frames that carry a transition (`Session::send` gates a frame with a job; the rest go
    at once): a runner's ping is answered and its pull is taken while a batch waits (audit M3,
    `queue::tests::writer::a_held_writer_holds_no_ping_and_no_pull`).
  - An ask waits at most 30 s on the hub's clock for its ack (`jobs.sizing.store.ask-bound-s`, the hub machine's), then gets a `timeout` error,
    `StoreTooSlow`. Its transition stays in its batch: the same `(actor, req)` asked again finds its first outcome. An
    ask from a thread with no runtime (the hub's start, the hand-fed tests) has the same bound and error: it blocks on
    the reply with a deadline on the `stund` clock (`saman::owner::Mailbox::ask_within`), with no tokio timer. The
    thread parks until the reply wakes it or the deadline passes (a virtual clock's timer, else the real deadline):
    it never looks at a fixed interval. The real deadline ends the wait too, under a virtual clock that stands still:
    a lost answer fails a test in real seconds, and its error says "a lost answer" (not the bound of the virtual
    clock). The store's own bounded waits (its flush, pause and close: `job::writer::recv_until`) take the earlier of
    the two deadlines in the same way, and `Waited::Late` names which one ended them.
  - No ack for more than 2 s while a batch waits is a stall of "jobs.db's writer": one warning in the log and one
    `notice` (key `jobs-writer-stall`) for the episode; the ack clears it.
  - The owner's report has a second wait figure, `head_wait_ms`: how long the message at the head of its mailbox
    waits now.
- **The commit path's state** is the urdr store's one state (`urdr::StoreState`, `Store::store_state`): `Ready`,
  `Stuck {since_ms, call}` (the close bound, `CLOSE_BOUND`, 20 s on the hub's clock, passed and its thread is still
  alive in `call`, the code place of its request) or `Ended(Closed | Failed | FileChanged | Panicked | StuckClose)`. A panic of the
  store thread is `Ended(Panicked)` at once. `Store::close(bound)` asks the thread to end and waits on the hub's clock
  until it has ended or the bound passed: `Ended` or `Stuck`, never a bool. `Store::join_writer` waits for a stuck one
  with no bound (after the forced end) and gives the thread's own end; a thread that gave none is `StuckClose`, never
  read as a panic.
- **One writer per file, by type.** The urdr store holds the file's lease (`jobs.db.writer`) until its connection is
  closed. `Store::open_writer_at` refuses a file whose lease is held, in this process or another (`Conflict`), and
  `Store::reopen(&mut self)` refuses while its own store has not ended. So a second writer cannot exist, also not after
  a failed close: a `Stuck` store keeps its lease.
- **The stop and the rebuild.** No wait without a bound, and no lie at the bound:
  - The stop (the owner's last turn): close with `CLOSE_BOUND`. `Ended`: the owner ends, and the hub's stop goes on
    (it joins the owner before it lets the hub's lock go). `Stuck`: the owner writes the stall record (the writer, its
    call, since when) and asks for the forced end (`Queue::set_forced_end`; the hub's asks the control thread, which
    ends the process at once, `control::forced`). The owner then waits for its writer to end and does not end before
    it, so the hub's lock goes only with the process. The bound of that wait is the forced end.
  - The rebuild after a panic in a message needs `Ended` before it opens the new writer (`Store::reopen`). `Stuck`: no
    rebuild in this process. It takes the same forced end, every ask that waits gets `Cancelled`, and the next start
    rebuilds from the store.
  - Why this is correct: SQLite's WAL keeps every acknowledged commit, and a write that was not acknowledged never
    started its effect (nothing outward leaves before its ack). The restart reads the file as the last ack left it.
  - With no forced end set (a queue that no hub holds), the forced end logs the stall record and exits the process
    with 70.
- **The start and the restart story.** A placing is stored as `Starting {site, attempt, since, unit}` before its launch
  or its offer; `unit` is the start row's id (`<job>.<attempt>`). The launch here or the offer leaves after the ack of
  that batch. Here, the transition that keeps the job's process (`Launched`) makes it `Running`; there, `Started`
  after the offer makes it `Offered`. At a restart:
  - a batch that was not acknowledged is not on the file: the job is as before it, and no effect of it left;
  - `Starting` on a runner becomes `Detached` (its grace): the runner's `hello` lists the attempt (it runs) or not
    (lost, and back to the queue when it may run again);
  - a `Detached` job whose attempt is not open (`Queue::unheld`: the hub stopped before it wrote the attempt's row, while
    it read the lost attempt's log, or before it wrote the job's end) gets its end at once: back to the queue with the
    rows of its log when it may run again or its attempt says `requeued`, else lost. No job waits for an attempt that
    nothing will end;
  - `Starting` here with no process kept (the hub stopped between the launch and its record): the command never ran. The
    job's wrapper waits for one line on its input, which the hub sends only when the store holds the process
    (`exec::unit::go`); a hub that ends closes the pipe, and the wrapper exits with no command, no log and no exit file.
    So the job goes back to the queue (`Requeue::NotStarted`) and runs once, with or without systemd; a user's server,
    which never queues, ends `infra` ("the server never started"). A wrapper that still lives in the job's unit (found
    by its fixed name, `drgnx-exec-<id>.scope` in the job's slice, `exec::unit::scope_leader`) is ended before the
    store's restart, so a second unit of one job never starts beside a live one;
  - `Running`, `Frozen` or `Stopping` here: the store's restart takes the kernel's word on the job's `Proc`
    (`job::adopt::found`, through `queue::Alive::Kernel`): its pid with its recorded start time in this boot is alive,
    and the job runs on (a frozen one is asked to freeze again, a stopping one to be killed again). Another boot is
    `Lost::Rebooted`; no process, or the pid with another start time, is `Lost::ProcessGone`, and nothing is signalled.
    A lost job ends `How::ProcessLost(..)` (a restartable frozen one runs again; a stopping one ends cancelled). The
    restore answers the jobs it adopted, and the job layer watches only those (`Inner::reattach`), each with the time box
    and the progress guard of its start request;
  - a plain `Running` job here that ended by itself while no hub ran takes its own result (`Found::Exited`): its wrapper
    wrote `CODE PID.START_TIME` to the job's `exit` file, and the restart takes it only when the line is whole and names
    the process that the store holds (`exec::unit::left_exit`). The store leaves the job `Running`, and the job layer
    ends it at once, as any end, with the file's time as its end. No such file, another process's file or a cut line:
    `infra`, never a pass. After a reboot it is `infra` too, also with a whole file: a power cut can keep that file and
    lose files that the job wrote before it. A pass whose files can be lost is a wrong pass, and a second run costs
    less. A stop stays a stop, and a keyed or networked job ends with its hub;
  - the sweep of the containers that the last hub left (`container::remove_leftovers`) runs beside the queue. It lists
    this hub's containers, then asks the store which attempts are live here, and removes the others by their ids. A job
    is in the store before its container is made, and each container and sidecar carries its attempt
    (`drgnx.attempt`), so a job that starts meanwhile keeps its container and an earlier attempt's goes;
  - a job whose time box ends while no hub runs: its scope has `RuntimeMaxSec`, its container `--timeout`, each the time
    box and 60 seconds (`exec::unit::BOX_SLACK_S`), so a hub that lives always ends the job first and writes the verdict.
    The restart that finds such a process gone after that moment says so (`Lost::TimeBoxOver`). Without systemd nothing
    ends the job until the next hub start, whose watch finds the time box over;
  - the other phases are as before.
- **File work** (`queue/files.rs`): the renames of a job's log, the end of a redacted log, a late result's file and the
  rows read back from a requeued attempt's log run on one thread of the queue, `queue-files`, in order, each after the
  ack of its batch. The file thread is the owner's servant: it does the IO and decides nothing. Work whose answer the
  owner decides from comes back as `Msg::FileDone`: a requeue whose suite reads rows is two transitions (the log is
  kept and read, then the owner records the rows and decides the requeue or the end). Until then the job stays on its
  runner in the store, so no second attempt starts (`queue/row_reads.rs`). A read that does not end in 30 s
  (`READ_WAIT_S`: a dead disk says nothing) is given up: the job goes back with no rows of that attempt, all its rows run
  again, and what the read gives later is dropped. A job that is stopped during the read ends cancelled when the read
  ends: its attempt is over already, and its runner sends no end of it. The outcome of that second
  transition is the owner's own: it goes in that turn's output, after the ack of the batch that holds the rows' write
  and the transition, never into a later tick and never from a read of the rows back. Before the restore the owner runs
  only setups and acks and holds every other message, `Msg::FileDone` too (`Core::restored`); a hub restores before any
  link event, so only a hand-fed test can meet it, and its door (`Queue::try_on_link`) refuses such an event at once with
  "the queue is not restored", never a job that waits for ever. What the job layer
  gets, the restore's answer and the rebuild's word go through the same thread, after the file work decided before
  them. `Queue::flush` waits in the gate for the ack of the last batch sent.

  Tests: `runners::job::writer::tests`, `runners::queue::tests::writer`, the crash property test
  `a_crash_at_any_point_of_the_writer_keeps_the_invariants` (`runners::job::props`) and
  `the_restart_reads_acked_state_for_live_units` (`exec::tests::rebuild`) [D].
- **Artifacts** are not the job store's: they are `runners::artifact` ("Runners: artifact placement", below). A build
  job is a job of kind `build`, pinned to the machine its copy is made on.
- **Checks** read the store too: a job of a stage's identity in flight is a live job of the store's with that pack
  identity and role (the oldest is joined), and a stage's row (verdict, machine, start, end, tests) is built from its
  job's end and phase history when its check is told (`St::stage_end`); the checks keep only their records and the
  stages a reused pass answered.
- **Inputs and attempts** (migration 21): `job_input` holds a job's frozen inputs whole, written in the transaction that
  enters it and deleted in the one that ends the job (an ended job needs none, and a manifest is megabytes); `attempt` holds each attempt on a runner as the attempt protocol (`runners/attempts.rs`) has it, written
  through after every step of the protocol, so a restart gives the protocol back exactly what it had. `job_units`
  (migration 23) holds a unit-keyed stage's frozen file listing (`(path, blob)`, what its units' keys are of), written
  in the same entering transaction and read when the runner lists the units (`Store::unit_files`): it is too big for
  the job's row, which every look decodes. Like `job_input`, it is deleted in the transaction that ends the job (jobs.db
  step 12 removed what ended jobs had left: 1.3 GB on one hub). The units' keys are made once, from the listing, on the
  job store's thread, and kept in the job's plan (`job_listing`, `Listed::keys`): the job's end records its passes at
  those keys, so the queue's owner never walks the tree for them (one `finished` held it for 58 s, 2026-12-21). A key
  is made from one pass over the tree's files: each file's owners are found by its parent folders, not by a walk of the
  tree for each unit and member (`forseti::passkey`).
- **The queue over it** (`runners/queue.rs`): placement reads the store at every tick and writes only through events
  (`Waits`, `Placed`, `Started`, `Accepted`, `Requeued`, `Verdict`, `LinkLost`, `Reattached`, `GraceEnded`, `Stop`, `Clock`); what
  an end causes reaches the job layer as an `Outcome` at the tick (an end outside a tick waits in the queue's outbox).
  The ended jobs older than a week leave the store once a day.

Tests: `runners::job::tests` (one case per finding of the queue's review, and
`a_job_behind_a_long_one_waits_past_the_limit_and_runs`) and `runners::job::props` (proptest: the seven invariants
over random event sequences with restarts, twice, and at the end of each sequence the eighth: with the clock past
every bound and the jobs ahead ended, every job has ended or waits only on the user) [D].

**The typed end of a job** (jobs panel, D1 and D2; `runners/job/phase.rs`, `reason.rs`, `queue/failure.rs`):

- **The failure.** An `End` has `failure: Option<Failure>`: `Step`, `Fetch` (for a fetch artifact's download, with the
  hosts its network reaches), `Tests`, `Infra` or `TimedOut`. The runner's `finished` result says the failed step
  (`result.json` `step`, [sleipnir](sleipnir.md)); `queue::failure::failure_of` reads it, the failing tests and the spec
  into the failure, and it travels in `Evidence`. A local job's red gets its step and the tail of its log in
  `exec/finish.rs`. The transition fills a missing one from the verdict for every end that ran and did not pass, so
  the invariant is one: a ran end that did not pass has a failure (the ninth invariant of `runners::job::props`). A
  row an older hub wrote has none, and `end_reason` reads it from its verdict.
- **The reason.** `job::end_reason(&End)` is the one map to the wire's `EndReason` (`jobs/why`'s `end.reason`, the
  row's `end_reason`); text is made from it by the readers. `Runner::job_end` adds the time and the last 20 lines (4 KiB)
  of the job's log.
- **One list.** A job's status in `exec/list`, `exec/get` and `jobs/status` is its phase in the job store, never
  whether its folder holds `summary.json`; the record only gives the summary. A restart writes the record of every
  job the store ended without one (`Inner::finish_unrecorded`, after the restore). An artifact's build (kind `build`,
  no start request) is a row of kind `input` with the artifact's name.
- **Unreachable.** `Phase::Detached` keeps `since`, when the runner was lost; the row's `unreachable` names the runner
  and the time while the attempt runs on in its grace.
- **Paused.** The row of a `Phase::Frozen` job has `paused`, the reason in words (`render::paused`); its `status` stays
  `running`, for it keeps its machine and its room. `jobs/pause` of an attempt on a runner answers before the runner's
  `froze`, so its words say that the runner is asked (`render::pause_answer`), and the row changes with the `froze`.
- **The cursor.** `jobs/status` has `at`, the job store's `(instance, version)` read before the rows, so a client that
  applies the bus's changes above it never misses one and re-applies at worst one the rows already hold.

## Runners: the queue

One queue holds every job but the user's servers (`runners/queue.rs`), for this machine and the runners alike. The
job layer (`exec/`) records a job's folder and meta as before, then `Queue::submit`s it: its forseti `JobSpec`, its
`Placement {machine (auto | local | runner), heavy, keys, local_only, background, writes, priority, send, machines_cell,
image, weight, visibility, shared_overlay, origin_key, suite, net_hosts, os, features, unregistered}`, its frozen inputs (below)
and what to start it from (`Pending`). Before that, the job's tree is resolved in the project registry
(`runners/projects.rs`, a thin adapter over norn's project table, see "One project identity" below): its tree maps to
the project id norn minted for its history (the root commits over the heads, remotes and tags, read without replace
objects, and the origin: a fork with another origin is another project); the project is registered when it has a
name; no match, two, or a shallow clone leave `JobSpec.project` empty and `unregistered` holding why. Such a job is no
runner's candidate and, while it waits, its row shows that text (`WaitReason::NotRegistered`). `runtime.db` holds no
project table; `jobs/project-add` names a project, `jobs/project-remove` takes the name off (the id, the settings
and the index stay), and `jobs/project-list` lists the named ones; all three are the user's. `os` is the start's `os` (`macos`: a Mac runner's host job, counted heavy, refused for a container
or `local_only` job); a Mac job's `features` are `xcode-clt` and a `brew:NAME` for each of the project's
`runners.mac-tools`, which the Mac's probe offers by name and at major.minor (`brew:cmake`, `brew:cmake@3.31`),
and a `tool:PIN` for each of its `runners.mac-toolchains` (`tool:rust@1.95`); a check's Mac stages ask the same, and
their pass key names them. The registry installs every
project's pins on a Mac (`Settings::values_everywhere`) with `sleipnir tools` over the runner's ssh, as the runner
account and outside any job, at `runner add` (before the probe) and at `runner check` (its session closed first, then
dialled again); a pin that fails is logged, and its jobs wait with "`drgnx runner check` on the Mac installs the
toolchains".
A job that starts from a build's result (`forseti::StartFrom`) carries `start_on` in its placement: the runner that has the
result (the runner where the build passed), the reasons of earlier losses and the build itself, to run it again. It is
offered to that runner only (`WaitReason::ResultOn`). The hub tells each runner the results that jobs need (frame `results`,
the whole set, after each `hello-ok` and at each change), and each runner says which results it has (frame `held`), which is
what a check looks at before it uses an earlier build. A runner that refuses the offer with `ResultGone`, or that is removed,
makes the hub run the build again as one job for all the jobs that wait for the result (`queue/results.rs`); it is a new stage
of each of their checks. A build is offered only to the runners that can take every job that waits for its result, when there
is such a runner. A result on a runner that can never take its job (an earlier build that a check uses, a feature that was
taken away) counts as lost when another runner can take both. No pass removes a needed result: on a full disk new builds wait
(`jobs why` says how many results stay and for how many jobs), and the jobs over the results start in half of the stop floor,
because their ends free the disk (`forseti::disk::hold::low`, the one rule for the hub's placement, the runner's admission and
the stop of running jobs; a health check's canary has it too, because a runner with a new bundle takes no job before one
passed). `ResultOfOtherTree` ends the job as infra.
`net_hosts` is what a container job's network grant reaches (its cell over the caps' hosts, as its
proxy here allows them): a runner's `start` frame carries it, and the runner's proxy allows those hosts (it pins no
name, so `pins` stay empty). `exec/start` lost `check_machine` and the agents' semaphore:
`machine` names `auto` (the default), `local` or a runner the queue knows (else `invalid-params`); `priority` (1–5) is
honoured on the user's connections only (a session's is `invalid-params`); `job_start` takes `JobStartParams`,
`exec/start`'s fields without `priority`, so an agent's request that names one is refused as an unknown field.
`exec/bump {id}` (classes `[User]`) sets a live job's priority to 1; an ended job is not bumped, and the answer says
that no queue holds it. `ExecRow` gained `machine`, `attempt`,
`waiting` and `priority`.

A job has one live priority, its `own` in the job store. The start's request is kept apart, as it was asked
(`Placement::asked_priority`: `exec/start`'s `priority` on the user's connections, or a check's stage word): it sets the
first `own` when the job enters the queue (`ExecSpec::priority`), and nothing writes it again. `exec/bump` and
`jobs/priority {job|tag, priority}` (`drgnx jobs priority J|tag=T urgent|gate|author|background`) go through the
queue's one writer, and so does a check that joins a job in flight and raises it to its own stage's priority: the one writer of `own` (`set_own_in`, in the owner thread): it changes a live job only, and asks the queue to
place again at once (an event, no wait for the tick). A queued job moves in the order; a running one keeps its attempt,
and the allocator reads the new priority. `exec/get`'s `priority` is `own`.

The queue's state is one `Core` (`runners/queue/core.rs`). It holds the job store and everything the queue keeps beside
it, and the owner thread below is the only thing that touches it: it is a local of the thread's loop, with no lock and no
second handle. A tick and a runner's link event reach it as messages (`Msg::Tick`, `Msg::Link`) through `Core::handle`,
which returns the effects for the job layer (starts, evictions, outcomes).

The queue has one owner thread, `runners-queue` (`runners/queue/owner.rs`, over `saman::owner`: a mailbox bounded by
permits, a reply for each ask, batches). Every change reaches it as a `Msg`: `Tick`, `Link`, `Submit`, `Ask` (a closure
over the state that sends its own reply), `Setup` (an `Ask` that runs before the restore), `Told`, `Restore` and `Stop`.
The owner holds every message but a `Setup` until `Restore` has run (the hub's start registers the local runner, adopts
the jobs that run here and sets its readers through `Setup`). It takes
a batch (one blocking take, then only what is already queued, at most 256: no timed wait), stamps one `now`, applies the
messages in order, runs one tick when the batch needs one (a submit, a restore, a `Tick`, a link event that changes a
state: never a `Logged` or a `Clock` frame, which also coalesce per attempt), answers each `Submit` with its own start
(the slot to launch it with, or none when it waits), and sends the batch's effects as one `Out` to the task
`exec:queue-out`. That task carries them out in order (the callbacks of ended checks, the starts, the evictions, the
outcomes) and never asks the owner. A reply that nobody awaits leaves the start to `exec:queue-out`, which launches the
job once. The owner never spawns a task and never asks its own mailbox (an `ask` on the owner thread is an error). The
job layer's `pump` sends `Tick` through `Queue::tick_soon`, which keeps at most one in the mailbox; no timer of 2 s ticks the
queue (see "The queue waits on events" below). The link read
loop answers `Ping` and writes logs first; `exec:queue-links` sends `Logged` and `Clock` with a permit and every other
event with none. A `Slot` carries the queue's generation, so a release after a rebuild is ignored. Every public method
of `Queue` is an ask (`runners/queue/asks.rs`): its body is the method of the same name with the suffix `_in`, which
takes the state as an argument and runs on the owner thread. The few readers that cannot wait (a session's running jobs)
read the job store's file through a connection of their own (`Queue::read_jobs`): no ask, no copy of the state. The tests
that feed the queue by hand call it through `runners/queue/hand.rs` (`test` and `test-support` only), which sends each call
to the real owner thread and waits for its answer: there is no second door to the state.

A panic in a batch (`catch_unwind` around the batch) does not end the thread. The asker of the message that panicked gets
an error (its reply is dropped). `Queue::rebuild` opens the job store again and makes a new `Core` over it: what is not
job state carries over (the readers of `jobs.sizing` and `jobs.wait-limit`, the ends that waited in the outbox for a
tick, the disk register's sources, the telemetry watchers, the store's bus, the runners' upgrade drains and links, each
runner saying `hello` again and ready at its `hello-ok`, as at a new link), and the redactors of keyed logs go, as at a
hub restart. The generation grows, so the state's release of a `Slot` of the old state is ignored. The owner then holds every message until a new `Restore` has run, and sends one
`Out` with `rebuilt`: `exec:queue-out` runs the restart story again (`Inner::rebuilt`: it flushes the queue's database
writes, waits until no launch is in flight (`Queue::launches_settled`: a slot is a launch until its process runs), then
`restore`, whose restart asks the kernel again about each job's process, and records the ends the store settled that
no folder records, `Inner::unrecorded_ends`). So no running job ends. The route rows of jobs that hold no
attempt go with the restart. The ends of checks that the job layer was given and did not acknowledge are given again.
The rebuild lets the old store's connection go first (`Store::release`), so `jobs.db` has one writing connection at every
moment; if the store then does not open, the owner ends (every ask is cancelled), as the file is gone from the old state. If the
rebuild itself panics, the old state stays and the error is logged. The owner makes
at most three rebuilds in a minute (the hub's clock): the fourth stops it with an error in the log, and every ask is
then cancelled.

The owner ends on `Stop`. The hub's stop tree (`saman::tree`) calls `Queue::end` (`Queue::stop` is the job-stop ask): it ends the runner task, sends the
`Stop`, joins the owner thread and the files thread, and returns the `jb::Ended` that the owner minted after its writer
ended. The next queue on the same file opens through `Queue::open_after(cfg, &ended)`; `Store::open_writer_after` refuses
the end of another file. The owner thread holds the queue itself, and `Queue` has no `Drop` that joins. A `Stop` in a batch ends the batch's work: no tick runs, a submit that had entered the
store is answered "it waits" (the store holds it; the job layer treats a `Cancelled` submit whose job the store holds as
entered), every ask behind the stop gets `Cancelled`, and so does an ask made after the end. A `Stop` is taken before
the restore too, so a queue that never restored leaves no thread.

A tick reads the live jobs once. `Msg::Tick` opens a view of them (`Store::begin_view`: one `live_all`) and drops it
at its end, after the look at the resource graph (`Queue::graph_in`). While it is open, `Store::live` and
`Store::live_all` answer from it, so the tick's `live`, drains, `local_running` and graph facts read no more rows. It is
no cache: a tick opens its own, and every write of the store (`enter`, `submit_ended`, `edit` and `apply`, the jobs a
cascade wrote too) puts the jobs it wrote back in the same call. A job's frozen inputs are in the store's memory
under the job's own id, from its entry to its end. They are not kept by input key: two jobs with one key may come from two
worktrees (what a runner returns goes to the job's own), or from before and after a push.

**The queue waits on events** (`runners/queue/wake.rs`; the plan `2026-12-15-runners-repair.md`, batch 5). The owner is the
only driver: it alone decides when a pass runs, and an idle queue with a proven local runner wakes nothing.
- *A pass* is the clock half of the old tick (graces, the wall maximum, the outbox, the health checks, the log reads whose time is over, the store's due jobs, the
  hub's disk sources, sent to the disk thread) and, when something asked for it or the clock half changed what placement reads, the placement half
  (held inputs, drains, the queue's order, the kept rooms, each job placed). `Core::wake` (`Wake { pass, place }`)
  holds what the batch asked; only the owner thread writes it, and a pass clears it. A new or rebuilt state asks for one
  pass, and the restore message asks for one. There is no pass before the restore.
- *What asks:* a submit, a restore, a `Tick` (the job layer: a job ended, a start went out), a `Due`, and a link event by the
  kind of frame (`LinkWake`): `Logged`, `Clock` and the frames that carry nothing placement reads never; a `state` or a `pull`
  frame only when `Core::wake_key` (a hash of the store's version and of each runner's state, link, standing pull, free
  figure, disk, slots, images, battery and holds) changed across it; every other event always. An ask over the state (`Core::around`) asks when
  that key or the store's write count changed.
- *Time:* `Queue::deadlines_in` gives each time the state waits for, typed (`Deadline`: a grace, a wall maximum, an ask's wait,
  the read of a lost attempt's log, a stored job's time, a health check, a check's wait, a canary gap, a runner's gap, a
  drain, the end of a stopped attempt, the day's retention), and
  the owner publishes the least of them at the end of each batch on a `watch` (`Clock { due, sampling }`). The task
  `exec:queue-clock` sleeps to that one deadline and sends `Msg::Due`; with none it sets no timer. The pass of the hub's disk sources (10 min)
  has no deadline of its own: it runs in the first pass after it is due.
- *Memory of the jobs here:* no event tells it (`memory.current` does not notify), so while a job runs here the task
  `exec:queue-sample` sends `Msg::Sample` every 2 s: the machine's state and the use count. It is the one interval left,
  listed by the `no-poll` scanner under leidangr's `state_later`; the plan's batch 8 (a PSI trigger and the cgroup's memory
  events) replaces it.
- *Copies:* a pass reads the jobs as the store holds them (`Store::live_arcs`: pointers) and copies no body (the test counts
  `Store::copies`). The residual is `Core::job`, a clone of one job's queue view for each job placed.
- *Tests* feed the queue as the hub does: `hand.rs` sends real messages to the real owner and `settle_owner` answers when the
  owner has ended its batch. A hand-fed queue (`for_test`) is in step mode: it passes only for a message that drives it (a
  `Tick`, `Due`, `Sample`, the restore, or a settle that asks for a pass), reads the time its helpers name
  (`Queue::sync_clock`, never back) and takes link events before a restore. Before a hand-fed `tick`, `due` or `batch_end`
  the file work of the earlier messages has ended and its result is in the mailbox, so no test depends on the speed of the
  file thread. A test of the owner's own loop calls `free_run`.

**Priority** (`priority_of(starter, background, from: Origin)`, design §6.8.1): 1 for the user's request, 2 for the
splitter's (`Origin::Splitter`), 3 for an agent's `job_start`, 4 for a plan's or gate's bulk (`Origin::Bulk`), 5 for
`background` and the hub's upkeep (`Origin::Upkeep`); `background` only lowers.

**A tick** (`Queue::tick(now)`, every 2 s on the hub's clock, at every start and on every link event): the detached
attempts whose grace ended; then the queued jobs in `forseti`'s order (`effective_priorities`, `queue_order`, then
`Drr::order` by project, weighted by `runners.weight`); each placed by `forseti::pick_with` over this machine and every
runner (trust, pin, features, state, the project's send mode, the `machines` cell; `heavy` is read as `all` while this
machine's jobs are switched off, `SendMode::forseti`). `Pick::Local` asks the local
runner's admission: admitted, the job starts (`Ticked.starts`; the job layer holds a `Slot` until it ends, and dropping
it frees the room); refused, the pick is made again without this machine, so the job may still go to a runner.
`Pick::Runner` gives it there (a new attempt, a random nonce, `Placed` into the attempt state machine, a `job`
frame that answers the runner's `pull`); `Pick::Wait` is the job's `Waits(Why::Machines(…))` in the job store: every
machine with its refusal, its class (`Transient`, `NeedsUser(command)`, `Never`) and when it was last heard from. A
runner tells its machine in one `state` frame (protocol 11), the word of its controller. **Pull, not offer** (allocator design 5.3.7): the hub gives a job
only to a runner whose controller is in `fill` and has said so with a `pull` (the version of its last state, and its
free-for-jobs figure). The pull stands, in `Remote::pull`, until a job answers it or a `state` that is not `fill` ends it
(a pull of a version older than the last state is not taken). The hub keeps no figure of what a runner holds: the last
`state` is a hint (`ReadyNow`, with the controller's frame and its disk) and no permanent decision reads it. In each
tick the jobs are placed in the queue's order; a runner is a candidate only if it has a standing pull that the job fits
by the runner's own start rule (`forseti::control::fits`: free above the job's estimate and its cache margin, and the
ceiling), so the first job of the order that fits gets the pull (`Queue::pull_refusal`; its words are `NoRoom` with the
need and the free figure, `OverCeiling` with the need, what the jobs there take and the ceiling when only the ceiling
refuses it, the reason of a state that is not `fill`, or `NoPull` when the job fits and no pull stands:
the runner settles after a start or answers an offer, and `jobs why` never words that as a lack of memory). A job whose
least memory is over a runner's ceiling for one job is refused there (`BelowFloor`, a refusal that does not end by
itself), and this machine's in-place admission says the same. The ceiling is one value (audit D8): the `hello-ok`, each
`state` and each `ceiling` frame write `Remote::ceiling_mib` and the last state's copy in the same step. The controller never refuses a `job`; it only
learns of it (a job with no rows arms the settle). A runner hears `job-waiting` (`yes` when a waiting job passes the
placement filter for it and is not passed there for its ceiling, `Queue::tell_runners`) on change and after each
`hello-ok`; no job that waits changes a running job, and the hub keeps a room for it (**The room of a waiting job**,
below). A runner's `admit` is answered with
`start`; a `refuse` puts the job back with the runner's reason, for a check that no pull can know (see below). A refusal for busy threads, slot family or island (`Threads`, `State`, `IslandBusy`), for a full admission (`Busy`), for the lock or the disk, or for any other reason a runner names after it started the job is held per job and runner (`Remote::busy_held`) until a `finished` frame there (for `State`: see the next sentences), a newer `state` that fills again, a newer `state` that lets more in and covers the hold (`NoRoom` when its free memory for jobs covers the need, `OverCeiling` when the ceiling leaves the need (`StateFrame::ceiling_left_mib`; a `ceiling` frame is judged the same way, for the free memory need not change), `DiskNeed` when the disk covers the need and its reserve above the stop floor, `DiskFloorStop` when the disk is back at the floor; a rise that stays below the need keeps the hold: the NoRoom loop of 2026-12-20 gave back jobs on each jitter of free memory, `runners::queue::tests::room_fit::`), a `disk` report that says the disk is writable again for `DiskReadOnly`, its `hello-ok` or link loss (a full admission also ends at the runner's next `admit`). With no hold, a job at once again was a loop at the speed of the link (the proof run ipf12 saw one job offered and refused many times in a second; `runners::queue::tests::busy_hold::`). A refusal for the checkout slots of a family (`State`) ends only when an attempt of the same `SlotFamily` is over on that runner, or with its `hello-ok` or link loss (`Queue::slot_may_end`): the end of another family's job, and a `state` that fills again, leave the slots in use, and the runner would refuse the job again. An attempt is over when it finished, when the runner gave it back (`refuse` for the result that it starts from), and when the hub ended it by its own bound (its wall maximum and one ask with no word, an offer with no word, a stopped attempt whose end never came). An attempt that ends while an offer of its family is out makes a `State` refusal of that offer old (`Remote::slot_ended`): it holds nothing, for no later end would tell of the free slot. More free disk can raise the number of slots with no end of a job; the hub does not hear of that, so a job waits at most until the next end in its family, which the wall maximum of the jobs that read the slots bounds. A refusal for the machine's own state (`WaitReason::OnBattery`, `state_refusal`) is held per job and runner in `never_held`, as a refusal that never ends by itself is, but its class stays `Transient`: the job waits saying so, and the next job to that runner waits for the event that changes the state (a `state` that says another battery, a new link, a change of the machine's switches), never for a tick (proof run ipf5: 9029 offers in 3.5 minutes, `runners::queue::tests::state_hold::`). A job refused with any wait (`reason` set: before its
process started) was no start: the attempt goes back as `Requeue::Waited` and the job keeps its attempt number, so the next
attempt is the same number (`runners::queue::tests::refused_hold::`). `started` is written to the `attempt` table at once and the job's phase becomes `running` (so a restart never
reads `offered` for a job that ran); `finished`, a lost link, a `hello` and a preemption go
through the attempt state machine, whose verdicts, losses and late results become `Outcome`s: the job layer writes the
verdict as the job's `exit` (or `why`) and ends it as a job here ends. The session's `Route` writes a runner's log
frames to `<id>/log` for the current attempt and `<id>/log.<n>` for a late one. Every requeue, whatever its reason, moves
the log and its times aside as `log.<n>` and `log.<n>.at` (`Queue::keep_log`, from the job's own `Forget` effect), so an
attempt's log starts empty and no attempt's bytes are read as another's. The rename is work of the queue's file thread, which
may stand behind a read of a slow disk, so no machine gets the job before it has ended (`queue/log_aside.rs`): the job waits in
the queue with the reason `WaitReason::LogAside`, and the end of the rename is the event that places it. A hub that starts again
puts the log of each queued job aside again before it gives any out (`Queue::logs_aside`).

**Dialing** (`Queue::dial`, which the registry's `connect` calls): the transport opens the runner, its session starts
and the queue takes it (adding a runner it doesn't know yet). A dial refused for a login the user must do, or for a
changed host key, puts the runner in `needs login` with the command its card shows (`ssh HOST true`); a lost link
leaves that state as it is, and nothing is placed there until the runner's next `hello`. A Mac runner whose last
`state` said `on_battery` and whose link is then lost is `sleeping` (its lid closed), not `unreachable`: no strike,
its attempts detached for the grace, redialed like an unreachable one (`a_mac_on_battery_that_goes_quiet_is_sleeping`,
`a_mac_on_mains_that_goes_quiet_is_unreachable`).

**This machine as a runner** (`runners/here.rs`): the hub's own machine is a runner like any other, named `local`: a
`sleipnir::serve::run_on` thread of the hub's process on one end of a socket pair, and the queue's session (`Session::
start(LOCAL)`) on the other, added with `add_runner`. It is the last row of the registry's list (the same record
type as any runner, `local_record()`); its `hello` carries the hub's own `boot_id`, so its candidate is `local: true`.
A supervisor restarts the thread when `run_on` returns (after `Redial::delay(n)`, through `crate::clock`) and the new
`hello` reattaches what ran. The bundle `serve` runs from is installed from `Hooks.bundles`; its platform comes from
`Hooks.doubles.platform` (the machine's own, `platform::native`; a test's, `exec::fake_platform(&[features])`). Its probe
`features` are what this machine has: whether it has podman is read from them (`Queue::local_podman`, none until the
probe is `Ready`, then a wait as `Transient`), never from a probe of the hub's own. The switches (`battery_ok`,
`heavy_until`) are sent as a `rules` frame at its `hello` and on each change; another machine's runner gets the same frame
with its own `battery_ok`. The per-job ceiling is no switch: it is the
machine's `jobs.sizing` key `max-job-mib`, which only `serve` reads (allocator design 5.8.7).

**Which jobs may be placed where** (`queue/place.rs`): a job of an in-place kind (a session's, a sealed one, a keyed
one, a progress-watched one, a user's server; `ExecSpec::in_place()` sets `JobSpec.local_only`) has the `Site::Local`
candidate only, and is launched by the job layer here; every other job, stages and builds among them, has runner
candidates only, `local` among them, so a stage never runs as `Site::Local` and an in-place job is never offered to a
runner. A job in no registered project stays on `local`. The two never share a candidate list. A job layer submits its
start as a typed `Ask` (`exec/ask.rs`): placement, keys, machine and lane are fields of it, never a JSON round trip.

**The in-place admission** (`runners/local.rs`; the allocator design, step 8 and 5.10): the hub runs no admission of
its own. A job of an in-place kind starts here only on the standing pull of this machine's runner `local` (its
`serve`), judged by `forseti::control::admit_room` on that runner's last `state` frame (`local::in_place`): the one room
formula that `serve`'s own admission and its controller read, so the hub and the machine never disagree. The job
answers the pull (`Remote::pull` is used up, as a runner's job does), and the next waits for the next pull. A wait names
the frame's reason: the controller's state, or `NoRoom` with the need and the frame's free figure; with no `state` yet,
`NoRoom` with free 0. No reservation file is written, and no lock is taken: another scheduler counts our jobs only
through the lower `MemAvailable`. The user's servers (`no_timebox`) bypass the queue and count in the memory the
controller reads. Tests and `test-hooks` builds admit by count (`Admission::Fixed`, 4; `DRGNX_TEST_JOB_SLOTS=N`;
`local::by_count`), so no row depends on the machine it runs on. The move of these jobs into `serve`'s job-exec is split
step P1 (the allocator design, 5.10).

**`jobs.db`** (the runners' file since `runtime.db`'s step 12): the jobs are the job store's (below, "Runners: the job store": `job`, `job_input`, `attempt`,
`job_event`, migrations 20 and 21; the artifacts are `artifact` and `artifact_copy`, step 11, which dropped the old `rq_job`, `rq_attempt`, `rq_offer`,
`rq_admission`, `rq_detached` and `rq_input`); the queue keeps `rq_history` and `rq_rows` (§7.4's columns, migration
9), the graph's events and the disk register's rows, all written by the owner on the job store's connection, which is the
one connection that writes the file (the hub opens the file to make or migrate it and closes it again; a rebuild lets the old connection go before it
opens the fresh one; a test counts the descriptors that hold the file for writing, `jobs_db_has_one_writing_connection`). The owner does that IO on
its own thread: that is a known fault (the owner waits on the disk), and the next stage of the work moves it behind a writer thread.
`Queue::flush` is a turn of the owner. The queue holds no job of its own:
every look reads the store. A restart is the store's restart story (`Queue::restart`): the attempt protocol gets the
attempts back from `attempt`, queued jobs wait again, jobs on runners keep their attempts, detached until the runner's
`hello` lists them, and jobs running here go on only when the job layer adopted their unit (the rest end `hub
restarted`).

**The job layer on the store** (`exec`): a job's folder keeps what it is, written once (`meta.json`: argv, folder,
kind, session, image, name, time box, unit, pid and start time, relay, keyed), its log, outputs and reports, and its
recorded end (`result.json`: exit, summary, rows). Whether it waits, where it runs, its priority and a stop are the
store's: a row (`exec/list`, `exec/get`) reads them there, the sessions' running jobs (`exec::Live`) are a view of the
rows, a stop is `Queue::stop` (a queued job ends cancelled, one here is killed, one on a runner cancelled there), and
the end's status is the store's end (a stop's, a runner's verdict, a wait that ended it; a run here, its process's).
The restart reads the store: a job queued or on a runner is the store's restart's; one here is adopted while its
process lives; one the store ended has its end recorded. The user's servers (no time box) enter the store as
`Kind::Server`, running here at once (`Store::serve`): never placed and taking no room, their running a wait on the
user ("the user stops it"), stopped and ended by the same transition as any job; a restart keeps one whose process
lives and ends the rest `the jobs service restarted: the server … was gone`.

**The attempt number only goes up.** A job id is made from its content, so the same job submitted again is the same id.
`Store::enter` (and `submit_ended`) keep the attempt the job had, and a placement is the next number (`Store::serve`
and the canary place with the prior number plus one). A runner keeps the folder of each attempt it ran, and refuses an
offer for a (job, attempt) it holds from another placement (`this runner already holds that job's attempt from another
placement`); with a reset number, a resubmitted job was refused there for good. Test:
`runners::job::tests::a_job_submitted_again_never_reuses_an_attempt_number`. An attempt a runner lists at `hello-ok`
that the hub never gave it (with that nonce) is ignored, and once it no longer runs the runner is told `done`, so its
folder goes; one that runs is left to end, and an attempt the hub knows is never told so
(`runners::attempts::tests::a_listed_attempt_the_hub_never_gave_is_told_done`).

**An attempt ends only by an event of its own.** The events are its `finished` frame, a `refuse`, the link's end (a
close or an error), and a `hello-ok` on a new link that does not name it (then it ends `infra: runner lost`, with the
typed reason that the runner does not know it: the job goes back to the queue, or ends lost when it can't restart, or
ends cancelled when the user stopped it). A runner's `ready` is the machine's sample only: the hub never reads its
`running` list, so a `ready` that lacks a started attempt (a runner that could not read its machine sends it empty)
ends nothing. An attempt a `hello-ok` lists as finished is held no more: its `finished` frame follows its attach. No
clock and no snapshot decides it (`runners::queue::tests::jobs_end::a_ready_that_lacks_a_started_job_changes_nothing`,
`a_reconnect_that_does_not_name_an_attempt_ends_it_lost`). The user's stop of a job the queue made
itself (an artifact's build) is taken whenever the job store takes it; the store's own reason answers a refusal.

**Git that does not answer is not "no project".** `Projects::resolve` gives `Resolved::GitUnanswered` when `norn`'s
door could not read the tree's git (its 3 s bound over, git not started, not trusted). `Inner::start` refuses the start
with the words "ask again when the machine is less busy"; the job is never stored with the reason
`WaitReason::NotRegistered` (class `Never`), which a job that may not leave the machine would wait on for good. A tree
that is really not in a clone still resolves `NotRegistered`. Tests: `runners::projects::tests::a_git_that_does_not_answer_is_never_read_as_a_tree_in_no_project`
(norn's `test-hooks` feature gives the door a fake git).

Tests: `runners::queue::`, `runners::local::`, `runtime_db::`, `exec::tests::` [D] (`a_queued_job_can_be_stopped_and_survives_a_restart`,
`the_users_servers_leave_the_agents_slots_free`), `runners::job::props` (invariant 9: servers);
`test/conformance/runners/*.jsonl` [B]; `tests/fleet_runners.rs` `queue::` [C] (a heavy job goes to the runner under
`send heavy` while the light one waits here).

## Runners: the operator's view and the resource graph

**Waits** (`leidangr::runners::waits`). A job's waits are its phase history in the job store (`job_event`): the store
writes a row when the phase changes or the reason in it changes *kind* (`job::render::kind`: the text without its
digits, so moving numbers are one wait), and `waits::rows` reads the queued steps back, one wait per kind; `jobs why`
appends them to the job's text. `Queue::wait_notices` keeps only what it said last of each waiting job
(`waits::Said`: the kind and when): a wait not said yet is said, one of another kind is said again, and one that goes
on is said every 5 minutes (`REPEAT_S`); a job that stops waiting leaves it. (`rq_wait`, migration 18, was dropped in
22.) `jobs check --wait` repeats a wait the same way
(`jobs_cli::follow_check`). `place_line` and `places` give the `jobs --once` place lines (`JobsStatus.waiters`);
`MachineLine.notes` holds a machine's btrfs line and its alarm. A machine line's jobs, the drain's victims and its
busy test read `Core::on_runners`: what each placing expected (`OnMachine`), on the runner the store's phase names
(audit D3: no second map of where a job is). A stuck report is `waits::write_report`
(`<state>/reports/<time>-<job>.txt`, one notice naming it).

**Switches** (`LocalRunner`, `runners/switch`): `battery_ok` and `heavy_until` (the laptop-only mode;
`Limits::light_only_at`) are atomics read at every admission try (`LocalRunner::switches`), so a change
reaches jobs already waiting. The method is the user's connection only, except reading. `jobs` (`LocalRunner::jobs_on`,
default on) is the pause of the runner `local` (`runners/pause`, "Runners: the registry"): `Queue::local_refusal` refuses
every job first with `WaitReason::PausedByUser` and `Class::NeedsUser("drgnx runner resume local")`, no input is
built or copied here (`cost_on`'s machines, `make_inputs`'s held jobs), and a job whose only other refusals are not
transient waits with no deadline (`Why::awaits_switch`). A machine that the job may not go to (its pin, trust, the OS,
the send mode, the matrix, its floor) is `Class::Never` whether it is paused or not (`Queue::for_job`), so its pause
holds no job: a job fixed to `r1` that `r1` refuses for good ends with `r1`'s reason. The one store of the three
switches (`jobs`, `battery-ok`, `heavy-until`) is this machine's registry record (`Record::paused`,
`Record::battery_pause` and `Record::local`, the name `local`),
written only by `Registry::switch` and `Registry::pause` through `Store::put` in a registry turn; then the queue gets
its copy (`Queue::switches`, `Queue::set_paused`), and the local runner's atomics are that copy, which admission reads.
At the hub's start the record is read before the queue opens (`Hooks::local`, `registry::seed_local`), so a paused
machine starts no job before the registry's start. jobs.db keeps no switch (its step 9 dropped `local_switch` and
`local_feature`; nothing moved, so a record starts at its defaults). The editor's own servers (`Queue::serve_in`, never
placed) are not jobs for this switch.

**The graph** (`leidangr::runners::graph`, migration 19 `graph_event`). `graph::build(Facts)` is pure: `Queue::graph_facts`
reads the queue (running jobs and their slots and reservations, waiting jobs and what each waits on, images, disk items),
and `Queue::graph_tick` (after every `tick`) turns each appearing or vanishing edge into an `Event`, written to
`graph_event` and never held in memory. `graph::at_db(c, t, max_rows)` replays the rows up to `t` one by one and holds
the live edge set only, so its memory is the graph's, not the table's: `Kept::graph` is the graph the events leave (the
baseline after a restart). The queue holds that graph in two parts: the jobs' (built only when `graph_facts` changed) and
each machine's disk items (compared only for a machine that `DiskRegister::take_changed` names, so a look with no
change reads no item; `graph::with_stored` puts the parts together when the whole is asked). `Queue::graph_at(Some(t))` replays on the store thread, which every write waits for, so
more than `REPLAY_MAX_ROWS` rows up to `t` is refused. `Prune` drops events older than 14 days, step by step, and moves the edges true at the cut to one second before it, so a replay
stays right. A slot's number stays with its job while the job runs on that runner: `graph::slots` reads it from the last graph
(so also after a restart), and a new job takes the lowest free number. A job that comes or goes so writes its own edges only.
`why` follows `waits_for` edges (through the job that holds a reservation or lease) to the root; `uses`
lists holders. Wire: `runners/graph`, `runners/why`, `runners/uses`. Gaps: the lease and cache nodes appear only as far as
the queue knows them (a lease from a wait's text), and `evicts` edges are not filled yet.

Tests: `runners::waits::`, `runners::graph::`, `runners::local::a_setting_change_reaches_jobs_already_waiting`,
`forseti::admit::{a_run_on_battery_is_flagged, heavy_until_expires, a_grant_over_the_ceiling_is_clamped}`,
`forseti::place::why_names_the_missing_device_per_runner`, `jobs_cli::tests` (golden frames) [D];
`test/conformance/runners/graph-why-names-the-blocker.jsonl`, `runners/switch-is-user-only.jsonl` [B].

## Runners: partial rows and learned placement

**Rows** (design §6.9, "Partial results"). A test job whose suite supports row selection carries
`Placement.suite = Suite {parser, listed}`: the row parser that reads its log (`ert`, `cargo-test`, `plist`), and its
rows in listing order. A suite whose parser counts rows (`ert`, `cargo-test`) sets the spec's `expect.min_ran` to 1, so a
run that ran no row (a selector that matched nothing) is `suspect`, never `pass`. Its command holds `{rows}`
(`queue::ROWS`) where the selector goes; each attempt's spec
(`attempt_spec`) puts there `forseti::split::selector` of the listed rows that have no result yet
(`forseti::split::remaining_rows`), all of them on a first attempt, and sets `select` to it. A job with no suite, a
parser that reads no rows (`exit`), or no `{rows}` in its command (`selects_rows` false) reruns whole, as before. The
`start` frame names the suite's parser, so the runner sends `row` frames; each counts for an attempt placed on that
runner with that nonce, current or late, until the job's verdict (`attempts::Rows`, and `rq_rows`). A runner sends its
rows at an attempt's end, so when an attempt is requeued the hub reads the rows its own copy of the log shows (up to the
last whole line) as that attempt's. A requeued attempt whose rows the next one reruns is cancelled when its runner lists
it again (an `attach`, then a `cancel`; its log and result are kept as late), so no row runs to its end twice. When
every listed row already has its result at the requeue, nothing runs again: the job ends there from those rows, judged
as a finish is (a `Pass` judged over the union), and the job layer gets its `Outcome::Done` for that attempt.

At the verdict, `attempts::union_result` gives the runner's `result.json` the union's `counts`, `rows` (each with its
attempt and machine) and `failing`: each row once, from its latest attempt. A `Pass` is judged again over the union
(`sleipnir::jobs::parse::judge` with the job's `expect`), so a row an earlier attempt failed keeps the job red; any other
verdict stands. An end has two verdicts (`job::Verdicts`), made in one place (`queue::verdicts_of`): `job`, over the rows of
every attempt, is what the store's end, the result, the failure, the summary and the unit passes say; `attempt`, of the
attempt that ended alone, decides its runner's strike, whether it goes back to the queue, its `oom` or eviction rule and its
history row. As the last guard the store's writer (`Store::apply_ended`) writes no pass over a row that did not pass: the log has
an error, the job ends red and no unit of it has a pass record. When the rows came from more than one attempt the result
carries `split`, `exec::summary::split_line`'s
words ("rows 1–212 on desktop (attempt 1), 213–240 on laptop (attempt 2)"), which the job layer puts first in the
summary (the job folder's `split` file).

`exec/start` takes the suite as `rows: {parser, dialect?, listed}` (`StartParams.rows`, at most 20000 rows): the job's
`Placement.suite`. A run on this machine runs once, whole: the argv item `{rows}` becomes the dialect's selector of every
listed row.

**Learned placement** (`forseti::learn`). A runner's `Pass` or `Red`, undisturbed and not a run of only some rows, is a
history row (`rq_history`: key `forseti::history_key`, machine, wall, CPU, peak memory, verdict, time, and `in_place` when
its start found its slot and image in place: no grant; jobs.db step 14 renamed the column from `warm`, because the warm
mode of a job's outputs is another fact, `RowSizing::reuse`). A job here that ran to its end is one too, machine `local` (`Queue::ran_here`, from the job
layer's finish). The queue keeps each key's last 5 runs per machine, and `forseti::Learned` learns the speed ratios
between machines from each new row (`Learned::observe_run`). A bundle the runner took in times the link: its bytes
over the time from its sending to the runner's next `sync-need` (`Learned::observe_transfer`), and a candidate's
transfer counts its overlay's bytes unless an attempt there synced the same inputs (the queue remembers the last 64
input keys per runner; an `evicted` frame that removed anything ends the list, audit D11). A start is warm on a runner whose last `ready` lists the job's slot
(`sleipnir::sync::slot::SlotFamily::of(spec)`) and holds its image; `serve` lists the slot folders under its root and the
images its attempts ran in. Every candidate's estimate reads the job's history on every machine, and the pick is
`forseti::pick_with` with what was learned and each candidate's warmth. After a restart `queue::kept` reads `rq_rows`
and `rq_history` (oldest first) and `Queue::restore_kept` puts the rows back and learns again in the same order, so
placement is what it was; with no history it is the static rule's.

**The recording of the disk** (`queue::disk_runs`, table `rq_disk`, `jobs/disk`). One row for each attempt that started on
a runner (no health check, no job here): its times, its priority, whether its key said at the start that it is a disk job,
and the facts from its result. The queue keeps none of the rows in memory. `Frame::Started` makes the
row, the result fills it (a late one too), and every other end closes it: `Queue::apply` and the job's own end in
the store (`Effect::Ended`), which comes also when the runner of a stopped job says nothing.

**The disk limit** (`queue::disk_limit`). The hub offers a disk job to a runner only while fewer disk jobs of its priority
or higher run there than the number that the runner's disk takes well (`forseti::disk_learn::learned`). A light job
passes. The number is never under 6 (`forseti::disk_learn::LOWEST_LIMIT`), because with fewer at one time the jobs take
longer in all (replay of 447 disk jobs, 2026-12-28: 366 s in the mean at 3, 242 s with no limit, 233 s at 6); a machine
with no facts has 6, and the rule raises it over 6 with no upper bound. A machine where no disk job works always takes
one. A job that was started past its soft holds is held by no limit. A runner job on this machine is under the limit of
the runner `local`; a job that the hub starts in place has no row and no limit.

- **One owner, one writer.** The number is a function of `jobs.db`: the rows of the last two days and the times that a disk
  job waited for a place (the `meta` key `disk_waited`, which the queue writes when the set of machines with such a job
  changes, and keeps for as long as the number reads). The store's writer computes it once when jobs end (not at the
  result and again at the end), and once after a restart, and publishes it to the queue. The writer's ack of that batch
  places again (no timer). There is no stored copy of the number, so it cannot be stale or lost. Until the first
  computation after a start, each machine has 6.
- **What holds a place.** A disk job from its offer to its end. A frozen job does no disk work and holds none; when it
  goes on, more may run than the number, and then only new starts wait. No running job is stopped or paused for the limit.
- **The priority.** Only the disk jobs of the same or a higher priority count, so a more urgent job does not wait for the
  end of a lower one; more than the number may then run. The priority is the one that the pass orders by
  (`forseti::ordered_priority`: the lifted one, or the job's own raised one step for each hour waited, never over P2), for
  the waiting and the running jobs alike. So a job that waited long is not held for newer jobs of its rank. A priority
  only rises, so a running job keeps counting against the jobs it went before; a P2 job can wait for an older lower job
  that runs and has waited or run so long that it counts as P2.
- **What a waiting job keeps.** While a more urgent disk job waits there for the limit or for room (its memory or the
  machine's ceiling), one place counts as taken for a lower one (design section 5, the next place goes to the first of
  the order). While it waits for the limit, its memory is kept too: a lower job waits (`DiskLimit { kept_mib }`) unless it
  fits beside that need or ends within one look of the rule (`wall_p95` at most 60 s). The memory is kept for as long as
  the limit holds the more urgent job, which can be most of a gate, not only until one job ends; part of it is unused
  then. A machine where no disk job works is never held. While a job lacks room and the limit holds it, its reason stays
  the limit.
- **What is not built yet** (design sections 3 to 5): the hub does not look at a running job after 60 s, it does not
  protect an urgent job while it waits for the disk, and it freezes no lower job to make a place. The first two need live
  figures from the runner, which its state frames do not carry: a job's minutes come with its result. Two gaps of the
  review stay open: a place can be kept on a machine that cannot take the waiting job, and a runner can make room for a
  job that the hub holds.
- **Why a job waits.** `WaitReason::DiskLimit { running, limit, kept_mib }`: `jobs why` and the machine's line say it. It
  has no time box of its own, because the end of a job frees it.
- **The minutes come with the result**, so a minute teaches only when the runs beside it have ended. The number follows
  with this delay.
- **No second check on the runner.** Each job on a runner starts from the hub's offer, so the runner admits what it is
  offered.
- **The switch.** `jobs.sizing.control.<dedicated|away|present>.disk-limit = false`, or the same under a machine's own
  `control`. The recording goes on, and `jobs disk` says that the limit does not act.

Tests: `queue::tests::disk_limit`.

- **A lost `started`.** The next hello that names the attempt makes the row, or its result does. `late` marks it: the hub
  judged later than the start whether it is a disk job. The result's `launched_at` says the true start.
- **An open row with no attempt.** `Queue::disk_runs` compares the open rows with the attempts that the queue holds. When a
  row belongs to none of them, its end is the time when the hub last heard of the job, and its facts are missing.
- **An error costs one fact.** A write that fails is logged and counted (`Core::disk_fails`), and the report's first line says
  the count. It never ends the job store, except when SQLite rolled the whole transaction back (a full disk), which is the
  store's own error.
- **The report** reads through the store's reader and is worked out on a blocking thread, so no write waits for it
  (test: `the_report_answers_while_the_stores_writer_is_held`).
- **Facts missing.** Such a run has a row with its times, and a minute beside it teaches nothing. The report counts the
  reasons as far as the row says them (`forseti::disk_learn::Missing`; test: `the_report_says_why_facts_are_missing`): the
  row has no figure (lost, killed with its runner, or a result with no minutes of a job that moved nothing: the row cannot tell
  them apart); its result has no minutes (the pressure triggers of the machine are not armed, or a runner of another version);
  its minutes have a gap (a new link starts the measuring again, or a read came late); its minutes have no gap and do not cover
  its time (the machine slept).
- **A restart of the hub, or a sleep of the hub's machine, breaks the links and so takes the facts of the jobs that run at
  that time.** Such a day may not count as one with enough load.
- **Paused by hand.** The phase history marks the row (`by_hand`), also when the job was paused while it waited. The time
  in the queue is in no figure.
- **Versions.** `disk_minutes` is a key of the runner's `result`, which is an open JSON value. A new hub with an older
  runner writes rows with facts missing; an older hub ignores the key of a newer runner. So the hub can be updated first.
- **Bounds.** `retention.disk-evictions-days` and `retention.disk-evictions-rows` bound this table too.

Tests: `queue::tests::disk_runs`, `disk_runs_retention_by_age_and_by_rows`, `the_disk_report_counts_by_the_local_day`,
`the_days_of_the_disk_report_change_at_the_local_midnight`, `a_job_whose_key_is_refused_ends_with_the_reason`,
`a_jobs_db_at_17_or_18_opens_with_its_rows_and_an_empty_disk_recording`.

**The room of a waiting job** (`forseti::room`; it replaces the head and its drain). At each tick the hub finds, for each
queued job, the runners that could take it (`Queue::could_take`: placement's own rules, with no pull and no look at a
room) and gives the rooms one look (`Core::rooms`, `Queue::look_at_rooms`) before it places a job, and one after each
placement. A pull gets a job only when it fits and `forseti::room::may_start` allows it (`Queue::pull_refusal`); a job
that acts in place asks the same. A job behind a kept room waits with `WaitReason::HeadProtection` ("room is kept for
job J"). The hub sends no job for memory to a runner while a job that acts in place and is no server runs there. A
change of `passed` is one log line with its figures. The rooms are not stored; after a restart of the hub the first
look makes them again. A runner that is lost, paused or benched keeps no room.

Tests: `runners::attempts::tests::union_with_latest_attempt_winning`,
`exec::summary::tests::summary_shows_the_split`, `runners::queue::tests::a_requeue_runs_only_the_rows_without_a_result`,
`learned_placement_comes_back_after_a_restart`, `runners::queue::tests::kept_room`,
`a_timed_bundle_teaches_the_link_and_placement_counts_the_transfer`, `a_runner_with_the_jobs_slot_and_image_wins_a_tie`,
`a_run_here_is_this_machines_history`, `exec::tests::rows_reach_the_queue_and_a_run_here_runs_them_all` [D];
`tests/runners_orders.rs`
`every_order_each_row_counted_once_latest_wins` [A] (two attempts' rows and a late `finished`, all 280 orders);
`tests/fleet_runners.rs` `drill::a_dropped_link_at_row_150_of_240_reruns_only_the_rest` [C].

## Runners: sync and job trust

`runners/sync.rs` (design §6.2, §6.6). **Inputs are frozen at submit**: when the queue knows a runner and the job may
leave this machine (`Placement::may_leave`), `Inner::freeze_inputs` calls `sync::freeze(tree, extras, visibility,
shared_overlay, store)`. The freeze walks the tree, runs git and copies bytes, so it is blocking work: it runs through
`clock::blocking`, never on a runtime thread, before the job takes any queue lock (`start_gap`). A stage of a check
reuses the check's own freeze (`Inner::frozen`, made once by `jobs/check`); any other job freezes alone, one at a time
(`Inner::freezing`), so a burst of jobs makes one walk, not one per job. The same holds for the git reads of
`jobs/check` and `jobs/green` (the base commit, its project file, its presets and its tree listing): one blocking call.
The freeze is sleipnir's `capture` (the commit, its tree, the overlay against it, the input key), the origin's URL and the
commits its `refs/remotes/origin/*` reach, how many commits of the job's are on none of them (`not_on`), and each
overlay file's bytes copied into the hub's blob store (`<state>/runner-store/blobs/<sha256>`, sleipnir's `Store`). A file
that changes while it is read refuses the freeze; a worktree that can't be frozen (not git, a submodule's change)
makes the job `local_only`, logged. The frozen inputs (`Frozen`) go whole in the job store's `job_input` (migration 21),
in the transaction that enters the job, and the job's row names them by input key.

**Job trust** (`job_trust(visibility, not_on_origin, keys)`): `private+keys` when the job names keys, `public` when
`runners.project-visibility` is `public` and every commit is on the origin, `private` otherwise. Placement gets
`commits_not_on_origin` for a public project, and the wait's refusal for each shared runner names them: "r1: N commits
not on origin; runner r1 is shared" (`forseti::filter`'s AHEAD), never "project … is private".

**The overlay** (`overlay_for(job, runner trust)`): the lock's protected files (`agents::lock::PROTECTED_RO`) are left
out for every runner: worktrees carry stub `.envrc` and `mise.toml` routinely, and the runner gets their committed
versions. A shared runner gets an overlay only with `runners.shared-overlay` on and every file passing
`runstav::secrets::looks_like_secret`; otherwise the queue keeps the job off shared runners and says why
(`QJob::shared_why`).

**The sync** (`Queue::sync_have`, `sync_need`): an `admit` of an attempt with inputs is answered with `sync-have`
(the repository's mirror id, `repo_id`; the commit, the tree, the overlay for that runner's trust) instead of `start`.
The runner's `sync-need` gets, for the commit, `sync::plan(job, trust, missing, origin key)`:

| Case | What the hub does |
|---|---|
| public, the commit on the origin, any runner | `origin-fetch` with the origin's URL |
| a private origin, a deploy key named, the commit on it (`mine`, `my-cloud`) | the key in a `key` frame (recorded as `key_sent`), then `origin-fetch` naming it (`cred`); the key is `runners.origin-key`, taken only while the hub holds it (else asked for, and the commit goes another way) |
| over 8 MiB missing (`missing_bytes`: `rev-list --objects --disk-usage` past the runner's ref tips) | one bundle (`make_bundle`: a temporary bare repository borrowing the objects, `refs/hub/job`, the runner's tips left out), in 1 MiB chunks |
| a small gap | a push; for now a bundle too |
| a shared runner and anything not on the public origin | never: the attempt is cancelled with the reason |

then the blobs it lacks (only those of its own overlay, `send_blob` in 1 MiB chunks), and asks again; an empty answer
starts the attempt. Past 6 rounds, or when a step fails, the attempt is cancelled with why logged (`give_up`). A
verdict, requeue or loss drops the attempt's sync and its bundle file.

Tests: `runners::sync::` [D] (trust from visibility and reachability; the four cases; no lock file in any overlay; a
bundle sent in chunks from an offset); `tests/fleet_sync.rs` [C] (one unpushed commit keeps a public job off the
shared runner; the shared runner fetches from origin; the shared overlay off by default, and scanned when on).

## Runners: keys

`runners/keys.rs` and `runners/redact.rs` (design §6.3, §6.6; the user's side is docs/guide/runners.md, "Keys").

**Naming a key.** `exec/start`'s `keys` (names) must each be on the global `runners.job-keys`
(`keys::on_the_project_list`, else invalid-params naming the key and the setting); a session's start also passes the
matrix's `job.keys` (`gate_session_job`; Cautious and Balanced ask, Autonomous allows the manager and workers, chat
never). The names go to `Placement::keys` and the spec; the job is `private+keys`. This machine is a candidate for a
keyed job as for any other (`Queue::candidates`).

**Keyed jobs here** (`exec/keys.rs`). A keyed command job (user or session starter) launches behind
`drgnx-key exec NAME=NAME… -- ARGV` (`Hooks::key_bin`, `drgnx-key` next to the hub; missing: refused at start) with
`DRGNX_KEY_SOCK` naming its key socket: `<job dir>/key.sock` for a user's job (over 103 bytes, `k-ID.sock` in the hub's
private temporary folder), `k-ID.sock` in the session's folder for a session's (its sandbox reaches sockets there only;
`SessionShape::sockets` lists the path alone, which Gleipnir allows by path and Seatbelt by `path-literal`, and
`drgnx-key` is a `read` file). `keys::serve` binds it 0600 under a temporary name and renames it into place, answers
this user's connections only, one request line each, and is dropped (the file removed) when the job ends.
`JobKeys::answer` speaks `sleipnir::keyline` (the job helper's request and answers, shared): only a name the job lists,
waited for up to 60 s (`Keys::wait_for`, which asks `runners/need-keys` once), every value added to the job's
`Redactor` before it is written, the first hand-out of each key recorded as `key_sent` on runner `local` (attempt 0); a
key that never comes writes `why` = `infra: key not delivered` (any `why` starting `infra:` is `ExecStatus::Infra`)
and a log line naming it, then answers `timeout`. The job's output never goes through the logging shell's file: its
wrapper (`unit::wrap_to_hub`) leaves stdout and stderr on the pipe the hub reads, and `keys::pump` appends each chunk
to the log through the redactor (the held-back end at EOF; `watch` waits up to 5 s for it before the result is
written). `Meta::keyed` marks it: a restarted hub kills such a job and ends it `infra` rather than adopting it. A keyed
container job (`Runner::container_keys`) has no socket: the static `drgnx-key-<arch>-linux-musl` next to the hub
(`keys::static_key_name`; missing: refused) is copied into its folder and mounted read-only as its entrypoint
(`ContainerReq::keys`, the names only in its argv), and its relay starts even without a network grant (no host
allowed): `net::prepare_net` gives the sidecar `--keys drgnx-key` and runs `owner::run_keyed` with `keys::Source`, so
the same `JobKeys` answers its key streams, redacts its output and records `key_sent`.

**The handover.** `runners/keys {keys: {NAME: value}}` (user only; refused while `Gate::protects_keys` fails, as
`gateway/keys` is) puts the values in `Keys` (`SecretString`s in memory; `RunnerKeys` refuses a NUL, an over-64-KiB
value and more than 32 keys, naming the key, never the value). `runners/keys-held` answers the names. When an attempt
needs a key the hub doesn't hold, `runners/need-keys {names}` goes to the user's connections; nothing answers it but a
command the user runs.

**Sending.** On a keyed attempt's `started` (never before), `Queue::send_keys` sends each held key it hasn't sent yet in
its own `key` frame, only where `keys::trust_ok` (never `shared`; `my-cloud` only its list, empty until cloud runners
come); each is a `key_sent` row. Keys taken later go to the started attempts still missing them. A `key-use` frame
from an attempt the hub placed there becomes a `key_use` row, `runner_reported: true`. Rows go to memory (the last
10 000) and to the graph (norn kind `key_sent` / `key_use` / `key_lease`, written as `("hub", System)`);
`runners/audit {job?, key?}` reads the graph, or memory when the graph can't be read.

**The leases of the jobs service.** The hub holds the keys (`runners/keys` and `runners/keys-held` are its own rows); the
jobs service has none of them and leases a value for one job and one purpose (`port::hub::SECRET_LEASE`, a `LeaseAsk`):
- *The names.* The feed `jobs-port/key-names` (`runners_port::keys::feed`) tells the service the names that the hub holds
  and the list `runners.job-keys`, with a generation that moves with each `runners/keys`, each change of the list and
  each change of a `runners.origin-key`. New names drop every lease (`runners::leases::Leases`), so a replaced value or a
  name that left the list is asked for again.
- *What the hub checks* (`runners_port::keys::lease`), at each lease: the form of the job's id; for the purpose `job`,
  that the name is on the global `runners.job-keys`; for the purpose `origin`, that it is the global `runners.origin-key`
  or that of the job's project (the user's levels: a repository's file sets neither); and that it holds the key. A key
  of one purpose is never given for the other. The matrix's cell `job.keys` is asked once, at the start.
- *The answer* carries the generation that it was made at. It can overtake the names, so the service waits for them, at
  most 10 s, and uses a value only at the names that it was made from.
- *The audit.* Each lease is a `key_lease` row with its purpose and its project; a refusal has the reason, and is one row
  for each job, key, purpose and reason. The job and the project of a row are what the service said.
- *When a value goes:* at the end of the job's attempt, at new names, at the service's stop and at the end of the link. A
  mask that has the value lives as long as the log that it masks. None is leased for an ended job, so the log of its late
  attempt is not taken in, nor for a `shared` runner.
- *A refusal ends the wait.* The attempt is stopped and the job ends `infra: key not delivered` with the reason in its
  log and its result, with no strike for the runner. A refused deploy key stops no job: the commit goes from the hub's
  machine, and a notice and the last line of the log say why. A hub that goes away refuses nothing.

This does not protect against a service that lies: the service has the values of its running jobs, and it can name a job
or a project that is not the true one. The checks of the hub hold a mistake in the service, and keep each key that no
setting of the user names out of it. A value that is replaced between two starts of the service is not masked in the rest
of the log of an attempt that got the old one.

**A client's connection that closes.** The clients are connected to the hub, and the jobs service holds what they follow: a
job's log, the test progress and a runner's samples. So the hub tells the service of each close
(`port::hub_events::CONN_CLOSED`, from `Services::conn_ended`), and `Queue::conn_closed` ends all three. A call to follow
can still be open when its connection closes. The service counts the open calls of each connection
(`runners_service::conns`) and ends what the connection follows once more at the end of the last one.

**The end of a check, told until it is answered.** The hub writes the run record of a check that ended, and the jobs
service has the end. The outbox of the job store (`check-ended`) is the one list of the ends that nobody has taken yet:
- The runner wakes a task of the service at the end of a check (`Hooks::confirm_ends`). The task sends every end in the
  outbox to the hub, oldest first (`port::hub::CHECK_ENDED`).
- The hub answers when the run is in the graph (`stjorn::records::runs::take_end`); then the row leaves the outbox
  (`Queue::told`). A refusal that will be the same the next time takes it out too, with a warning.
- With no answer the row stays. It is told again after the next check's end and at the next start of the service.
- So the hub can get one end two times. The run has the check's id, and the second time writes nothing. The event
  `runners/check-ended` goes to the editors at each time: a reader takes the check's id, and does not count events.

**Redaction.** `QRoute::write_log` (the link's `Route` hook for `log` frames) runs a keyed attempt's chunks through its
`Redactor` before they reach the hub's copy: every value sent masked in its raw, base64 (both alphabets, padded or not)
and percent forms, at its own length, so the copy keeps the runner's offsets; the end of a chunk that could begin a
form is held back until the next one (`Redacting::consumed` is the runner's offset taken in). A redactor exists from
`start`; a key is added to it before its frame goes. After a hub restart a keyed attempt's log isn't taken in until all
its keys are held again (`runners/keys`), then it is attached from the copy's end; its runner's `hello` that lists it
asks for the missing ones (`runners/need-keys`). At `finished` the held tail is
written and `redact::notices` (the `looks_like_secret` heuristic) sends one `notice` per log that may hold some other
secret, never masking it.

Tests: `runners::keys::` and `runners::redact::` [D]; `runners/keys-never-in-the-log-or-any-reply` [B] (conformance);
`tests/fleet_keys.rs` [C] (one frame and one `key_sent` per key and one `key_use` per read, no key bytes on the runner;
the returned log redacted; a shared runner never gets a key; a key that never arrives is infra; `podman inspect` names
only and `memory.swap.max` 0).

## Runners: returned data

`runners/returned.rs` (design §6.3; the user's side is docs/guide/runners.md, "What comes back"): what a runner
returns is checked before it reaches anyone. The runner's side is docs/develop/sleipnir.md, "What comes back"; the
hub's:

- **Declaring.** A pack stage's `writes` and `outputs` go into its `PackJob`; `exec/check.rs` puts `writes` in the job's
  placement (`place.writes`), `check::apply` puts `outputs` in the spec. `jobs/check-state` names, for an ended stage,
  the job folder's `outputs/` (`StageState.outputs`), and `jobs check --out` copies it to `OUT/STAGE/`.
- **Arriving.** The queue sets `spec.writes_tree` for a job that declares `writes` or `outputs`. A `returned` frame of
  the job's current attempt (`frame_ok` is `Some(false)`; a late attempt's is dropped) is written by
  `Queue::returned_piece` at its offset into the job folder's `returned.WHAT.part` (`queue::returned_file`); the first
  piece starts afresh, makes the folder (a job that printed nothing has no log there yet) and writes what was left out
  to `returned.WHAT.left` (or the size to `returned.WHAT.kept`); the last is checked against its total and sha256 and
  renamed `returned.WHAT`. A piece that doesn't follow on, or a whole that doesn't check, is refused and logged.
  After each piece, also a refused or a late one, the hub gives its bytes back to the runner (`returned-taken`). A runner
  has at most 8 MiB of pieces on their way, so a hub whose queue is slow holds no more than that for each runner. A piece that
  came on a link which the runner's newer one replaced is dropped and gives no credit: the credit was that link's, and the
  runner sends the file from its start on the new one.
- **Before the end.** A job on a runner that declared `writes` or `outputs` is not ended in the store until what it
  returned is put back: `Queue::ended_there` hands the `Back` to the job layer's hook (`Queue::on_returned`, which runs
  `Inner::put_back`) on the queue's file thread, and decides the end on the owner after it (`Queue::end_there`). So a
  reader that sees the stage ended (`jobs/check-state`, the check's `ended`) sees its patch applied or kept with its card
  and its outputs unpacked; `jobs check --wait` returns after them. Without the hook (a test) `Outcome::Done` carries the
  `Back`, as below. Only the attempt that ends the job writes in the worktree: one that goes back to the queue (shed,
  `oom`, stalled; `Store::goes_back` asks the store's own transition) puts nothing back, and the next attempt's start
  removes what it returned. A job that ends red puts its patch back, as one that passes.
- **At the verdict.** `Queue::apply` gives `Outcome::Done` a `Back` (the job's `writes`, the frozen inputs' worktree,
  the attempt's `JobRef` with its nonce, the runner and its trust) when the job declared `writes` or `outputs`. The
  job layer (`exec::Inner::take_back`, off the runtime's threads) asks `history::revert::patch_returned` first (a
  patch for a session whose revert runs is kept and listed), then calls `returned::take_back(dir, back, held,
  record)`: the outputs archive through `archive_ok` and unpacked by `write` into `outputs/` (made afresh); the patch
  through `Patch::parse` and `patch_ok` against the worktree as it is now (each file's blob id, read through `eitri`
  with no link followed: a file edited since is no longer what the runner changed), applied by `git apply` to copies
  in the folder's `apply/` (no repository looked for above it), the new contents handed to RECORD
  (`history::Hub::on_returned_writes`: one version, the session's `AgentStep` or `runner NAME`'s `External`) before
  any file is written through `eitri` (a removed file through `remove_beneath`). Its lines (what was left out or kept,
  where the outputs went, "runner NAME's changes were applied to N files" or the `review_card` with each reason) go to
  the job's `returned` file, which `finish` adds to the summary.

- `path_ok(rel)`: relative and normalised (`.` and empty segments dropped), refused for `..`, an absolute name, a NUL
  or nothing left. `never_returned(path)`: a `target` component, a build tree (`CMakeFiles`, `CMakeCache.txt`,
  `build.ninja`, `.ninja_log`, `.ninja_deps`, `config.status`) or an image (`oci-layout`; `.oci`, `.qcow2`, `.vmdk`,
  `.vdi`, `.iso`, `.img`), by name, whatever a job declared.
- `write(job_dir_fd, rel, bytes)`: both checks, then each folder on the way opened with `eitri::open_beneath` (a link
  is refused) or made with `mkdirat` beneath the last one, then `eitri::write_regular` (0644; a link at the name is
  replaced, never followed).
- `archive_ok(tar)`: ustar (checksums checked; a ustar prefix, a GNU long name and a pax `path` taken; a global pax
  `path` refused) holding only regular files and folders, every name through both checks; a link, device, FIFO,
  any other type, a truncated entry or a missing end is refused.
- `Patch::parse(from, bytes)` reads `git diff --full-index --binary` output: per file the paths before and after
  (none: created or deleted), the modes and the blob before. A quoted path, a copy, a binary change without its data,
  text before the first `diff --git` or an unknown header line can't be read: the patch is kept. `patch_ok(patch, spec,
  attempt, submit, runner_trust)` lists every reason not to apply it: a path outside `spec.writes` (`*`/`?` within a
  segment, `**` any segments, `dir/` the folder), a protected name (`lock::NEVER_RESTORED`, the list a revert never writes either) or `.git` at any depth, a bad path,
  a symlink or submodule mode, a changed mode or a new executable file, a blob before that isn't the file's `submit`
  hash (or a created file that had one), another job, attempt number or nonce than `attempt`, a `shared` runner, more
  than `PATCH_MAX`. A refused patch is kept with `review_card(runner, n)`.
- **`shared`:** `Queue::apply` gives `Outcome::Done` the runner's name when its trust is `shared`; the job layer writes
  it to the job's `shared` file, `finish` starts the summary with `shared_label` ("output from runner NAME (shared)"),
  so `exec-done` and the starter's wake carry it, and `Runner::counts_for_gates(id)` is false for it
  (`counts_for_gates(trust)`): what a gate or `needs` reads once the hub has one.

Tests: `runners::returned::` [D] (the returned-data rules: paths, archive links, a planted link, writes globs, protected files and
`.git`, exec bits, an old attempt, `shared`, `target/`; a patch applied and told once, one against a file changed since
kept, the outputs unpacked, an applied patch as one history version); `sleipnir::sync::returned::` [D] (the runner's
patch and archive); `exec::tests::a_shared_runners_result_is_labelled_and_never_counts_for_a_gate` [D]; the fleet row
`fleet_sync::sync_rows::a_runners_changes_and_outputs_come_back` [C] (a real `sleipnir serve`: the change applied,
the output unpacked).

## Runners: health

`runners/health.rs` (design §6.9). `is_strike(verdict, StrikeCtx {link_lost_today, link_stayed_up})` is the strike
table: `infra: setup`, `sync`, `image`, `killed` and `health check` always; `runner lost` the second time in a day
(the day's count in the runner's fitness); `key not delivered` only on a link that stayed up; nothing else (reds, crashes, `oom`, `oomd/killed`, `killed from outside`,
timeouts, `preempted`, evictions, cancels). `infra: disk` is no strike, and a low disk is no part of the health check:
the disk is full of what jobs need, admission holds each job that has no space, and a bench would stop the jobs whose ends
free it. It is not silent: while the disk is under its stop floor, `runner list` and `jobs` say so in one line with the
largest items there and whether one of them may go (`disk::low_line`). A disk that gives errors is another thing: a
read-only one holds each job (`DiskReadOnly`), and a job that cannot start on it ends `infra: setup`, which counts.

**The fitness record** (`runners/fitness.rs`, audit D2/M5: a bench ended with a hub restart, and the runner's state
had 16 writers). A runner's `Fitness` is one record in jobs.db (`runner_health.fitness`, schema step 11): the health of
its bundle, its strikes since the last clear (when and why), the strikes in a row, the bench (reason and time), the
checks in a row that could not tell (count, first time, last words) and the day's link losses. Its fields are private;
`fitness::step(Fitness, FitEvent, Limits, now) -> (Fitness, Vec<FitEffect>)` is its one writer. `FitEvent`: `Verdict
{v, link_up}` (a job that ran ends a run of strikes, a non-strike infra end doesn't), `LinkLost {ran, planned,
asleep}`, `Check(Judged)`, `Unbench`, `NewBundle`; `FitEffect`: `Benched(reason)` (one WARN line, `runners: NAME is
benched: REASON`) and `CheckDue`. Two strikes in a row or two within 3600 s (`BENCH_WINDOW_S`) bench it; a pass and
`unbench` clear the strikes. The queue owner is the one caller (`Core::fitness_event`), and it writes the new record
in the turn's own store batch (`Store::set_fitness`). A hub restart reads it back whole: a bench and its strikes hold.

**The runner's state is computed, never stored.** `Remote` keeps only link facts that a restart or a new link ends
(`fitness::LinkFacts`: the link `Down {since}`, `Asleep {since}` or `Up`, a login the user must do, another protocol,
a preemption; each changed by its one method: `new_link`, `hello`, `lost`, `needs_login`, `preempting`).
`fitness::runner_state(LinkFacts, Fitness, unknown_limit)` gives the `RunnerState` at each read (`Core::state_of`), in
this order: another protocol, a login, no link, a preemption, a bench, an unproven bundle, unanswered checks, ready. The
runner list shows a bench as `benched: REASON (HH:MM, HH:MM)`, UTC.

The queue counts a strike at each runner verdict (`Queue::strike_of`) and at a link lost with attempts open (a health
check's canary is not one: a link lost during the check drops the check unjudged and makes a fresh one due on the next
link, `Queue::link_lost`; a new link put in place of a live one, as `runner upgrade` after an install does, closes the
old one with no `Lost`, so `Queue::set_session_in` drops the check the same way, `Queue::dropped_canary`). A benched
runner reads as `RunnerState::Benched`, which `forseti`'s filter keeps every job off; its `hello` doesn't put it back.
A link lost while the hub restarts the runner's `serve` itself is no strike and no loss of the day: `Registry::connect`
(every hub-made restart: `runner upgrade`, the update's bundle copy in `retry_stale` and `connect_all`, `check`, `set`,
`feature`, the redial) marks `Remote::restarting` through `Queue::restart_planned` before it closes the old link, and
its guard `RestartEnds` ends the mark through `Queue::restart_done` when it returns (c45 install, 2026-12-21: three
losses in one `runner upgrade` benched the desktop). One outage is one loss: a link that ends before its `hello-ok` (a
dial that fails while the old `serve` still holds the runner folder) counts nothing (`LinkFacts::up`; desktop,
2026-12-22: the lost link and the next dial's were two losses, and benched it).
**The check** runs every 300 s per runner (`CHECK_EVERY_S`; `Queue::check_now` makes it due), on a ready or benched one:
a `probe` frame (its `probe-result`: the contract's missing items, `check_limits`, the free disk), a canary attempt
offered straight to the runner (job `health<runner><at><8 hex digits of the attempt's nonce>`, so two checks in one
second have two ids: a runner refuses an id that another placement holds; letters and digits as a runner takes a job id, `true` in
`RemoteRunner.image`, of `forseti::Kind::Canary`, the hub's own kind that only the check makes: a submitted job of that
kind is refused, "canary is the hub's own kind" (`CANARY_IS_THE_HUBS`, `Queue::check_kind`), priority 1, no grace;
the machine's own runner has no image, and its `serve` runs this one job, kind canary and command `true`, on the host
(`artifacts::canary_on_host`); every other job with no image stays refused;
offered again after a refusal, 2 s later at the soonest, only when the runner's `ready` shows another battery state than
at the refusal (no hold timer: a runner on battery gets one canary in a check, not one every 2 s; its verdict never
reaches the job layer), and the runner's clock from its last `pong`
(`LinkEvent::Clock`). The clock is read NTP-style, in ms: the hub's `ping` carries its send time `ms` (t0), the
runner's `pong` echoes it and adds its own `now_ms`, and the session stamps t1 as it reads the pong (never at a tick
or when the queue handles the event). The skew is `now_ms - (t0 + t1) / 2`, sure to within `(t1 - t0) / 2`
(`health::skew_of`), so a slow link is never read as a skew. `judge(Facts)` passes only when all hold: the probe
answered with its facts, nothing missing and no `check_limits` failure, the canary
`Pass`, the clock within 2 s (`CLOCK_SKEW_S`) once the uncertainty is taken off; else it names every part that failed.
A reading less sure than 5 s (`CLOCK_JUDGE_MAX_MS`) judges nothing: the check logs that it can't judge the clock
(`health::clock_note`) and never benches for it. It judges once every answer is in,
or after 120 s (`CHECK_WAIT_S`) with what it has. `judge` answers `Judged`: `Pass`, `Fail(why)` or `Unknown(why)`. A part
that answered and failed is a `Fail`. A part that gave **no answer** is `Unknown`: a probe that did not come, a tool
the runner killed at its bound (`hofr::Missing::late`: a `podman info` that took longer than 30 s, the
caps check), a probe with no facts, a canary that did
not finish, a clock not read, a canary the runner turned down for its own state (`Facts::turned_down`: on battery; the
canary never ran, so it tells nothing of the runner's health, and a battery is never a fault: proof run ipf5 benched `local` for it). A
check whose probe answered and whose canary was turned down is parked (`Facts::parked`): it has no time limit and ends by the event its refusal waits for (`Check::may_offer`: a refusal on battery waits for the runner's `state` to say another battery; any other typed refusal waits for the runner's next `state`, of a newer version; the canary is then offered again), by a lost link or by a pass. The runner admits a canary past the memory room (`serve::admit`: it is `true` in at most 256 MiB); its battery and disk checks still hold it. A `Fail` beats an `Unknown` (the check names only what failed). Every bench
has one writer (`fitness::step`: the typed reason in the record and one WARN line, `runners: NAME is benched: REASON`); its exits are a passing check
and `runner unbench`. A pass clears the strikes
and returns a benched runner to rotation; a failure of a proven runner is a strike (`health check: …`). An `Unknown`
is no strike, no bench and no new health. The fitness counts the checks in a row that could not tell: at the
`unknown-checks`th (`jobs.sizing`, 3) a proven runner is `RunnerState::Unanswered {since, why}` (the runner list says "health not
known: …", a job's wait says `WaitReason::Unanswered`, "its runner's health checks got no answer, so its health is
not known: WHY"; the wait is transient, so a job pinned to it waits and never ends at once), and the checks go on every 300 s (`RETRY_S`) until one answers; the first check that answers (a pass or a failure) ends
it. An unproven bundle whose last checks could not tell reads `unproven: not known yet: WHY`.

**A check runs on an event, never on the clock** (the user, 2026-12-13: events, not timers; the hub offered 637 canaries
a day). `Remote::next_check` is 0 when no check is due. These make one due: a runner's `hello-ok` (every new link, a new
bundle after an upgrade included), a strike (`Queue::strike_of`), `runner check NAME`, a link that cut a check short, and
`runner resume NAME` (for this machine also `runner switch --jobs on`). A pass leaves none due. A check that did not pass (no answer, or a fail) is due
again after `RETRY_S`: the one timer left, set by that check alone, because a runner that did not answer, or is
benched, tells nothing when it is well again. One such check has an event: a canary that ended `timeout` while the
runner's last `state` said a pressure over its target (`StateFrame::over_target`, kept in `Facts::pressed`) is
`Unknown`, not a failure, and the first `state` with the pressure under the target makes the next check due
(`Remote::check_when_calm`), `RETRY_S` at the latest. A time-out with no such pressure, and any other end of a canary, is
a failure. `CHECK_WAIT_S` is a one-shot deadline of a check (a peer that does not
answer sends no event). A paused runner (`runner pause NAME`; this machine's `--jobs off` is its pause) is never
checked and is offered no canary (`Queue::paused_in`); its due check waits for the resume. The clock skew rides the link's `ping` and `pong` frames, not a
canary. `Queue::runner(name)` gives the row (`state`, `strikes`, `last`) and
`Queue::unbench(name)` is the user's override (the `runners/unbench` method is the registry's).

**The time box a time out names.** An offer carries the job's time box capped at three times its p95 on that runner
(`Core::timeout_on`); the attempt keeps it (`Attempt::box_s`, set by `Core::attempts.boxed` at the offer), and a time
out ends the job with `Failure::TimedOut { limit_s }` of that box (`failure_of`), so `jobs why` names the 30 s box that
ended it, not the 3600 s of the job's own. A row with no kept box (an older row) says the job's own.

**A new bundle is unproven.** A runner's `health::Health` (`Unproven`, `Healthy {at}`, `Failed(why)`) is a fact of the
job store (`Store::health`, `set_health`: `runtime.db`'s `kv` row `runner-health/<name>`, read at every look, no copy
in memory; no row is `Unproven`). `runner add` (`Queue::set_unproven`, before its link) and every bundle copy
(`Registry::upgrade_bundle`) make it `Unproven`; its link's `hello-ok` then puts it in `RunnerState::Unproven {failed}`
(forseti's filter keeps every job off it: `WaitReason::Unproven`, "its runner's health check has not passed yet") and
makes its check due at once. A pass writes `Healthy {at}` and puts it in rotation; a failure of an unproven runner writes
`Failed(why)` (no strike: it was in no rotation; the row says `unproven: its health check failed: …`, a wait on it needs
`runner check`), and the next check, every 300 s or `runner check`, may prove it. A proven runner's failure is a strike
as above and leaves its health alone. A restart keeps the store's word: an unproven runner stays out and checks again at
its next link. The list's `checked` is the `Healthy` time; `runner remove` drops the row (`Queue::forget_health`).

**Unknown is not missing.** `Remote::probed` says whether this hub has read an answer of the runner's probe. Until
then placement lets the machine's features hide nothing: a job that asks for features waits for the answer (`the hub
waits for the answer of NAME`), and an away machine is judged as away. So "no machine can take it" is said only of
machines whose facts the hub has read. The end of the wait is the `probe-result` event.

**`runner upgrade` drains first.** `Registry::upgrade` asks `Queue::upgrade_drain(name)`: the runner is offered no job
(placement reads it as `Draining`; its row says `draining: its bundle is upgraded once its jobs end`), and each tick
(`Queue::drain_for_upgrade`) answers once its attempts (a canary aside) have ended, or, `DRAIN_ABANDON_S` (1800 s, the
whole-machine drain's limit) after the drain's first tick, with the attempts still running: the upgrade is refused
naming them (`attempts still running: x1.1; its bundle is kept`), and the runner takes jobs again on its old bundle,
never half swapped. Drained, it copies and links as `connect` does and the new bundle is unproven. The drain ends with
the call however it ends (`UpgradeEnds`), so a stopped upgrade puts the runner back in rotation.

**The link's health (`runners/list`'s `link`).** The queue keeps, per runner, the hub's time of the last event of its
link (`Remote.heard_at`, seconds; set in `link_in` for every `LinkEvent`: a frame, a log position, a clock reading, a
loss) beside the last clock reading (`Remote.skew`). `Core::link_health` gives `LinkHealth {ping_ms, skew_ms,
skew_within_ms, heard_at}`: `ping_ms` is twice the reading's `within` (half the round trip), and the value is `None`
until both a frame and a reading came. Neither is kept over a restart. `runners/list` always writes `link` (`null` for
none) and `at`, the `runners` store's cursor on the bus (`Volatile::cursor`), read before the rows so a client that
follows the store from it misses nothing. `runner list` prints a line `ping 24 ms · skew -0.35 s (±12 ms) · heard 5 s
ago` (minutes after 120 s). Tests: `runners::queue::tests::link_health::` [D], `runner_cli::tests::`
`runner_list_prints_ping_skew_and_last_heard`, conformance `runners/list-carries-link-health`.

**A runner's slow call (`LinkHealth.slow`).** Each `pong` from `serve` names its oldest call in flight (`SlowCall
{label, attempt, age_ms, queued_ms, call}`: `age_ms` its time on its class's thread, 0 before it starts, `queued_ms` its
time in its class's queue before that; none when no call runs), and the clock reading keeps it (`Remote.slow`).
`health::past_bound` passes it on only at `SLOW_CALL_S` (60 s) or more of the two together: `link_health` carries it as
`slow` (its `age_ms` the sum), and `health::slow_warning` writes one WARN to the hub's log per call (`Remote.slow_told`
holds the call last warned of), with the two times apart ("runs for N s, after Q s in its class's queue", or "waits Q s
in its class's queue"), so a call behind another of its class does not look slow itself.
`runner list` prints `serve's `LABEL` (JOB.ATTEMPT) runs for N s` under the link line. The conformance hub has no
runner, so the slow call has no conformance case; the tests are in `runners::queue::tests::link_health::` and
`runner_cli::tests::`.

**A runner without file watches (`LinkHealth.watch`).** A `serve` whose OS gives no inotify watch (item 19 of the hub
isolation plan) pumps every attempt each `TICK` (100 ms) instead of on the OS's word, and says why in each `pong`
(`Pong.watch`). The clock reading keeps it (`Remote.watch`); the hub writes one WARN when it begins (`file watches
unavailable: REASON`), `link_health` carries it as `watch`, and `runner list` prints `file watches unavailable: REASON;
pump falls back to a 100 ms look`. Tests: `runners::queue::tests::link_health::missing_file_watches_are_one_warn_and_shown`
and `runner_cli::tests::runner_list_shows_missing_file_watches`. `drgnx doctor` has no runners section; the list is
where a runner's health shows.

Tests: `runners::health::` [D] (the strike table, two in an hour, the check's parts); `runners::queue::tests::`
`an_added_runner_gets_no_job_before_its_canary_passes`, `an_unproven_runner_that_fails_its_check_stays_out_across_a_restart`,
`an_upgrade_drain_waits_for_the_running_attempt`, `an_upgrade_drain_past_its_limit_names_the_attempts_and_ends` [D];
`tests/fleet_runners.rs` `health::`
[C]: two jobs a runner can't start bench it and the next job runs here; a passing check returns a benched runner with no
strikes; a hub clock 5 s off the runner's fails the check, saying so.

## Runners: the registry

`runners/registry.rs`, `runners/methods.rs`, `runner_cli.rs` (design §6.10, §7.2). A runner is a `Record` (name, host,
trust, profile, accept, root, prefix, the bundle's folder, its architecture and OS, linger, speed, image: its identity
and what the user set) and a link in the queue. What a probe reads of the machine (cores, memory, free disk, podman,
landlock, features) is the queue's alone (`RunnerFacts`; its one writer is `Queue::take_probe_in`, from a link's
`probe-result` and from the probe of `add`): a new link keeps the last facts with their time until its own probe, a hub
that starts again has none until the first probe (the list says `not probed yet`), and the row's free disk is the last
`state` frame's, newer than the probe's.
Records are entities of kind `runner` in the graph (`norn::write::runners`, id `runner:<name>`); only
`("hub", Class::System)` writes them (also kinds `cloud_spend`, `key_sent`, `key_use`, which later tasks fill), and the
graph's own door is shut to every other class (`write::runners::an_agent_write_of_runner_is_refused`). `Store` is the
seam: `UrdrStore` in the hub, `MemStore` in tests.

The record is the one store of every runner fact the user sets (`registry/pause.rs`). The hub's own machine has a record
too, the name `local` (`Record::local`: `heavy_until`; its per-project features are in
`enabled`); it has no host and is never linked, so `Registry::runners` lists the store without it.
`Record::battery_pause` is the user's battery pause of a runner, off by default (`runners/switch` for `local`,
`runners/set` for another; the queue's copy is `LocalRunner`'s `battery_ok` or a name in `Core::battery_paused`, and the
runner hears it in a `rules` frame). A record of an older hub has `local.battery_ok`, whose off was the default: nobody
reads it (`only_a_pause_that_the_user_sets_stops_this_machines_jobs_on_battery`). It stays in the record for the hub that
`update --back` starts: as that hub left it, until `runner switch --battery-ok` writes both. `Record::paused`
(`Paused { by, at }`) is the user's pause: `runners/pause` and `runners/resume` (`Registry::pause`, `Registry::resume`;
the matrix row `runner.switch`) write it through `Store::put` in a registry turn, and then give the queue its
write-through copy (`Queue::set_paused`: a name in `Core::paused`, or `LocalRunner::jobs_on` for `local`). A second
pause keeps the first record. A paused runner gets no new job (`WaitReason::PausedByUser`, `Class::NeedsUser("ratatoskr
runner resume NAME")`), and its health check and canaries wait; running jobs drain. A resume re-offers the waiting jobs
and makes the health check due. `runners/switch` and `runner feature local` write this machine's record the same way
(`Registry::switch`, `Registry::local_feature`). `Registry::seed_queue`, at `connect_all`, gives the queue every stored
pause and this machine's features; the local runner's switches were seeded before the queue opened (`seed_local`).
`runners/list` names the pauser (`paused_by`). `runner unbench` is for strikes only.

The record and the queue's copy stay one (audit D5-D7): when the queue refuses the change, the registry puts the record
before it back (`kept_or_undone`); a rebuild of the queue's state after a panic carries the copies over
(`Core::paused`, `Core::local_enabled`). A remote runner's opt-ins ride in its `RemoteRunner` (`enabled`), the queue's
view of its record that each dial gives with the link in one message (`registry::remote_of`): the first link and every
new one (`Queue::set_session_in` takes the view whole: a new image, role, trust or opt-in) never run on an older view.
Its grace is always the lingering one (`RunnerCfg::LINGER_GRACE`); whether the runner lingers is its `hello`'s word at
each link (`Remote::grace`), never the record's of its add.

`Registry::add(host, trust, …)`, in order, each step a `sh -c` on the runner over the user's own ssh (the generated
config, no terminal): `uname -m`, `uname -s`, `$HOME` and, on a Mac, `sysctl.proc_translated` (neither Linux nor
Darwin, an architecture without a bundle, or an Intel Mac: refused; a Rosetta shell, x86_64 and translated, is Apple
silicon). A Mac (`host_kind`) takes the `aarch64-apple-darwin` bundle (`sleipnir` alone, built and ad-hoc signed on a
Mac by macOS CI), checked with `shasum -a 256`, into the root
`~/.drgnx-runner.noindex` (Spotlight skips `.noindex`), made 0700 and excluded from Time Machine (`tmutil
addexclusion`). The hub's own boot id is `/proc/sys/kernel/random/boot_id`, or `kern.bootsessionuuid` on a Mac
(`hub_boot_id`). A Linux host takes the bundle for its architecture from
`DRGNX_RUNNER_BUNDLES` (default `target/bundle` beside the hub's build folder, where `bash xtask/runner-bundle.sh`
puts `<arch>/sleipnir`, `drgnx-key`, `drgnx-px-<arch>-linux-musl`) copied to `<root>/bin/<hash>/` (written as `.part`, hash checked, moved
into place; refused with the build command when there is none); `sleipnir serve` asked for `hello-ok` and `probe` over
one set of sessions that end after. A `boot_id` equal to the hub's is refused (`this is the hub's own machine; it
already runs jobs as `local``), then anything the contract finds missing (`Probe`'s missing items and `check_limits`)
is refused with all of it, each with its fix. Then `podman pull --policy=missing` of each image in
`runners.image` (it must be pinned by digest), `sleipnir bench` in the first, the record, and the link:
`Session::start` over the queue's route and events, `Queue::add_runner`. A root must be absolute, plain, and never the
home or a top-level folder. `remove` refuses while a job is on the runner (`Queue::remove_runner`), stops our containers
(label `drgnx.runner=<hub>` and our prefix), units (`<prefix>*`) and slices (`drgnx-runner*`), then deletes the root.

**The close of a link** (`Session::close`). sshd counts a session until its command has ended, and the next `serve` needs
the runner folder's lock. So a close drops the input of the three sessions (only a drop ends the input over ssh) and
returns when each command has ended, at most 10 s later (`SERVE_END`); from its begin the link tells nothing more. After
a loss it waits for nothing. A step whose close reached the bound goes on with a warning that names the runner and what
did not end, and an open that is refused after that says so too, until one works (`Registry::opened`). The hub's own
stop waits for no runner (`Session::cut`): the next hub's `serve` waits there for the old one.

`check` links a runner whose link is gone again (`Registry::connect`: the old session ended with `Session::close`, so the
transport's three sessions are free) and makes its health check due; `set` changes trust and accept at once, a new
profile starts `serve` again; `unbench` is `Queue::unbench`; `bench` ends the link, runs the bench, links again.
`connect` returns once the new link has settled (`Queue::settled`: its `hello-ok` came or the link ended, at most 30 s,
`HELLO_SETTLE`: a runner under load answered past 5 s), so the list an `add`, `set` or `check` answers with shows the
link's state, not the `unreachable` of a dial not yet answered. **The bundle follows the hub.** Before it starts
`serve`, `connect` compares the record's bundle with the hub's own for that runner (`<arch>/sleipnir`, or the Mac
bundle, hashed as `add` names it) and, when they differ, copies the hub's (`Registry::copy_bundle`, the same checked
copy as `add`'s), records it, and starts `serve` from it (`Registry::upgrade_bundle`; trust, profile, features, island
and IO limit are the record's and stay). A failed copy is kept by name (`Registry::stale`), shown as the row's
`stale_bundle`, and the runner is linked from the bundle it has. The copy resumes (placement spec §11 M8): for each
file `Registry::send_file` asks the runner the size of its `FILE.part`, sends only the rest (appended), and checks the
whole part against its sum (a bad sum removes the part); a file is tried `jobs.sizing.bundle-tries` (3) times in a row (`Queue::machine_settings` is the registry's one read of the machine's settings; the runner's reserve and `strikes-to-bench` come the same way). The reserve for the user is one value, the machine's `jobs.sizing` keys `reserve-mib` and `reserve-threads`:
`Registry::serve_cfg` reads them (through `Queue::machine_settings`) into `--reserve-mib` and `--reserve-threads` at every
start; `runners/add` and `runners/set` (`reserve_mib`, `reserve_threads`) write them through the one `ReserveWriter` the
hub gives the registry (the user's own `jobs.sizing` table, `machine.<NAME>` only; a new profile without a reserve takes
both keys out). The registry is in the jobs service, whose writer asks the hub (`jobs-port/reserve-write`) and returns
when the service has the settings of that write (tests: `runners_service::reserve_tests::` [D] and the conformance row
`runners/runner-add-writes-the-reserve` [B]). A record an older hub kept with a `reserve_mib` is moved by `Registry::move_reserves` at the first
`connect_all`: copied into the setting when it has none, then cleared from the record; one that cannot be written stays in
its record. A runner with a
stale mark is given the bundle again by `Registry::retry_stale`, which `redial_lost` runs every `STALE_RETRY` (ten
minutes). `runners/upgrade` (`runner upgrade NAME`) stays as the override: it links it again, which tries the copy
again, and answers the copy's failure as its error. The old bundle goes at the runner's
next cleanup (`serve::cleanup::plan`: older than its own and not in use). At the hub's start every record is linked in the background (`runners::methods::start`); one that can't be
reached stays recorded and shows `not connected`, and `Registry::redial_lost` dials a lost link again on its backoff.
A runner whose `bye` says that another runner has its account is not dialled again: its row has `account_taken`, a job
that may go nowhere else waits with `Class::NeedsUser("drgnx runner resume NAME")`, and that command (or `runner check`)
links it (docs/develop/sleipnir.md, "One runner for each account").
The jobs service holds the links, so it runs that loop. In a test build, the service takes the folder of played runners
that the hub would take; a release build has no such switch.
Each change of a runner (`add`, `set`, `check`, `bench`, `pause`, `upgrade`, `remove`, a link at the start, a redial)
runs as one turn of that runner's own owner (`Registry::turn`, one `registry::turns::Turns` per name). `pause`, `resume`,
`set`, `bench` and `unbench` wait at most 45 s (`turns::TURN_WITHIN`, under the 60 s bound of their caller): then they
change nothing, and name the change that holds the turn. So a caller that has given up never sees its change applied
later. Changes of one
runner never interleave, and a change of one runner never waits for another (audit M2: one turn for all let the dial
of a host that did not answer hold a `pause` of every other runner). The links at the start and the dials of one
redial round run at the same time, each in its runner's turn; this machine's switches and opt-ins are the turn of
`local` (`registry::tests::pause::a_pause_answers_while_another_runners_dial_stands_still`).
The redial is events, not a tick (runner networking design §8): a round runs when a link is lost (`Queue::wait_link_lost`,
told by the owner at `LinkEvent::Lost` and `Bye`), when the hub's own addresses change (`HostAddrsWatch::subscribe`: a
laptop that moved dials every lost runner at once, its backoff started over, but not sooner than 5 s after its last
dial: `RedialClock::restart`), and at the one deadline next due (`RedialRound::next_due`: the earliest backoff of a lost
runner, or the retry of a failed bundle copy). That deadline is the only timer left: the backoff of a peer that may
have vanished with no notice, for which no event can exist. The runner's side: `sleipnir serve` watches its host's
links, addresses and routes through a netlink route socket (`linux::netwatch`, one thread, started at the first
hello) and sends `net-changed` with the new interfaces at each change; the hub keeps them for `runner net`.
The list's `checked` is the last passing health check, as the job store keeps the runner's health ("Runners: health").

`runners/list` and the others are the user's alone (`runstav::methods::runners`); each change is a `bus/change` of the store `runners`
(naming the runners; read `runners/list` for the rest) and gives the runner names to the machine registry (`work::machines::set_runners`), which lists them
after `local`. The CLI (`drgnx runner …`, `drgnx runner …`) prints the list in plain text of at most 60 columns:
per runner, its state dot, name, trust, profile and accept; its cores, memory, jobs, free disk and last check; and, out
of rotation, its reason on a line of its own. `runner remove` without `--yes` only says what it would do.

### Runners: other programs' load

A runner's `state` carries the need of our jobs (`frame.need_mib`); the queue keeps it as `ours_mib` in the runner's
`ReadyNow` (`others_mib` is 0: the controller counts other programs only through the memory available) and `runners/list` shows them as the row's `load {ours_mib, others_mib, frozen}` (absent until the
runner has reported; conformance row `runners/list-carries-the-memory-load-and-the-frozen-jobs`). `frozen` is read from
the job store, never from the frame.

**The frozen state is the job store's** (`Phase::Frozen {site, attempt, since, deadline, why: FrozenWhy::Control
{need_mib, signal, pct}}`; `job::transition` is its one writer). The runner's controller decides the freeze and the thaw
(allocator design, 5.3.5); the store records the facts:
- A runner freezes the attempt (a safety step: no round trip) and reports the fact with a `froze` frame (`need_mib`, the
  `signal` and its `pct`, `since_ms`, `box_left_s`). The queue applies `Event::Froze` for the job's current attempt; a
  frame for another attempt changes nothing. The store notes the attempt (`Job::frozen_attempt`). The deadline is a
  backstop: the hub's now plus `box_left_s` plus the runner's `freeze-max` (after `freeze-max` the runner lets the job go on,
  or ends it on a machine with a user at it).
- **The priority of a running job** (`Queue::tell_priorities`, in each placing pass): when the effective priority of an open
  attempt changes (a job of another priority starts or stops to wait for it), the hub says it to the runner with a
  `priority` frame. `Remote::prio_told` holds what each runner heard on this link.
- **Thaw.** The runner thaws the job and sends `thawed` (`frozen_ms`). The queue grows the attempt's time box by the
  frozen time (`Attempts::boxed`: frozen time is not run time) and applies `Event::Thawed`. The hub never thaws a
  controller's freeze; its `thaw` frame is only the user's `jobs resume`.
- **A fail after a freeze** (`transition::freeze_rerun`): a red, crash, timeout or suspect verdict of the attempt that
  was frozen requeues the job once (`Requeue::AfterFreeze`), with no strike and no count against the retry limits
  (`Job::freeze_reruns`).
- **Link down.** The job stays frozen; the result waits for the link as a fact, like every result. This is not a second
  writer: only `transition` moves the state, and a result for a job the store already moved is refused.
- After a hub restart a frozen attempt on a runner is `Detached` like a running one, and the runner's `hello-ok` list
  makes it `Frozen` again.

The hub keeps no figure of what a runner holds, so it moves no frozen job to another runner: a job frozen on a runner
stays there until it is thawed. A shed (verdict `shed`) requeues the job (`Requeue::Shed`) against `evict-max`; after
`evict-max` sheds the job is protected (no runner sheds it again), and its `oom` ends it at once with
`needs more than the machine` (`OomRun::protected`).

### Runners: the host key

The pin of a runner's host key lives in its record (`Record.host_keys`, lines `algo base64`), the one truth. The hub
renders the per-runner `known_hosts` file from the record each time it renders the ssh config (`ssh_config::render`);
it never reads that file back. For a pinned SSH runner the config has `Host <host>`, `HostKeyAlias drgnx-<name>`,
`UserKnownHostsFile <folder>/known_hosts` and `GlobalKnownHostsFile none`, then `Host *` and the `Include` of the user's
config, so a jump host keeps the user's own `known_hosts`.

`runners/probe-host` and `runners/add` ask `Transport::host_keys` (through the same ssh, so ProxyJump works). The probe
first runs ssh strict with the user's config: success means the user's `known_hosts` knows the host (`UserFile::Known`),
and no pin is needed. An unknown key (`Unknown`) or a changed key (`Differs`) leads to a second ssh with
`StrictHostKeyChecking=accept-new` and a private `learned_hosts` file, which learns the presented keys. `hostkey::decide`
then gives the keys to pin, or a typed refusal:
- `Unconfirmed`: no pin and no match; the reason names the fingerprints and the confirm command (`runner add --pin
  SHA256:...`). The hub path never prompts. Only the CLI `runner add` asks (`spurn`) on a terminal.
- `NotConfirmed`: a `pin` fingerprint does not match a presented key.
- `Differs`: the user's `known_hosts` has another key; both fingerprints are in the reason.

A pinned key that changes later gives `LinkError::PinChanged {old, new}`; nothing pins again by itself. `Queue::dial`
puts the runner in `needs login` with a card that names both fingerprints and the commands (`runner remove NAME --yes`,
then `runner add HOST --trust T --pin NEW`), so a job never fails with it in a log. For a pinned runner ssh files its own
key under the `HostKeyAlias`, so a key failure that names another host is a jump host's (`LinkError::JumpHostKey`): the
card says `ssh JUMP true`, and nothing of the runner is called changed (`link_error_named` and `for_runner`). A runner
with no pin has no alias, so ssh's name for it may be its `HostName` and a jump host cannot be told from it there. The wire carries
`pin` (fingerprints `SHA256:` + 43 characters) on `runners/add` and `runners/probe-host`, and `Probed.host_key`
(`known`, `unconfirmed`, `pinned`) with `Probed.host_keys`. Conformance:
`test/conformance/runners/runner-pin-is-a-sha256-fingerprint`. The fleet row `a_runner_behind_a_jump_host_…`
(`#[ignore = "fleet"]`, `fleet.sh up --runners 2`) checks the path through a jump host.

Tests: `norn::write::runners::` [D]; `runners::registry::` and `runner_cli::` [D]; `work::machines::` [D]; conformance
`runners/methods-are-user-only` [B]; `tests/fleet_registry.rs` [C]: add (probe, copy, pull, bench, link), the contract's
refusal with its list, the hub's own machine, a removal that leaves nothing of ours.

## Runners: resource telemetry

`runners/telemetry.rs` (the relay), `runners/queue.rs`, `runners/methods.rs`, `runner_cli.rs` (Task 38; the runner's
half is docs/develop/sleipnir.md, "Resource telemetry"). The hub holds no samples: a runner keeps its own history.

- **`runners/telemetry/subscribe {runner, level, ids, every_ms}`** (user): the queue asks the runner to stream
  (`telemetry-watch`) and the answer is the stream's id. Each batch the runner sends reaches the caller's connection
  as the event `runners-telemetry` (`{watch, runner, every_ms, samples, markers}`); a connection that has gone is
  unwatched at its next batch, and the runner told. A lost link ends its runner's streams.
- **`runners/telemetry/range {runner, level, ids, from, to, step_ms}`** (user): asked of the runner
  (`telemetry-range`, answered within 30 s); at most 366 days.
- **CLI.** `runner top` subscribes to the runner, slot and job levels on one connection and redraws `format_top`.
  After an end of the jobs service it asks the new process for the levels, again at each change of the store `runners`
  until the link to the runner is there (`Levels`);
  `runner telemetry` asks for every page of the range (`runner_cli/history.rs`) and prints them as one JSON (`--json`) or one
  line a series; an error of one page is the error of the command.
- **Settings.** The rates are the runner's own (`runner.conf` `[telemetry]`), not hub settings: they differ per
  machine and apply on the machine without the hub.

Tests: `runners::telemetry::` and `runner_cli::` [D]; `runstav` `telemetry_tests` [D]; conformance
`runners/telemetry-is-user-only` [B]; `tests/fleet_sync.rs` `telemetry_rows::` [C] (a synced job, so it holds a slot).

## Runners: artifact placement

`runners/artifact/` and `runners/queue/inputs.rs` (artifact placement spec). An artifact is one row of `artifact`
(project, key, variant, kind, use, digest, bytes, cost, trust, pins, last use) and one row per machine of
`artifact_copy` (the copy's state as JSON), both in `runtime.db` (step 11 made them from `job_artifact` and
`job_presence`, which it dropped). `artifact::store` is their one writer: `apply` runs the copy's `transition` and
writes the rows in one transaction; nothing else writes them (the scanner's store `runner-artifacts`).

- **Variants** (`forseti::artifact::Variant`, the user's R-C): a `fetch` and an `image` are `any`, shared by
  key (an image is built from a context folder that holds only the files its key names, `image::stage_context`, so one
  key is one content for every role); a `command` keeps its role. A gate uses only a gate's build of a command; an
  author either, the gate's first (`forseti::artifact::serving`).
- **A copy's state** (`artifact::CopyState`): `wanted`, `building`, `copying`, `present {since, verified, digest}`,
  `busy {job, item, runner}`, `evicting`, `stopping`, `gone {why}`. The events are the runner's frames, the build job's
  end, the relay's end and the queue's wants; a restart keeps a `present` copy and asks a build's job store for the rest
  (`on_restart`). `busy` is a copy whose job a runner ended with `copy-busy {copy, item}` (a live maker of that item on
  its disk): the consumers keep waiting, the runner's `item-free {item}` is the one event that asks again (`wanted`, once;
  a second `item-free` is refused), a lost link of that runner or a hub restart ends it typed (`gone`, `link-lost`), and
  no timer is involved. The property
  test `random_events_with_restarts_keep_the_invariants` holds the spec's invariants.
- **Consumer first** (spec §5.3): placement picks a machine for the consumer by its own cost plus the cost to make its
  inputs present there (`forseti::place::inputs::make_all`: present costs nothing; else the cheapest of a copy from a
  runner that holds it, over the learned link rates of both hops, a build there, and a build on another of the user's
  own runners, then the copy). A build may run on a machine only where it can start (`Queue::start_refusal`, read at
  the look: this machine's light-only rule for a heavy build, its battery rule, and memory against the runner's last
  `ready`; `Unreach::CantStart`), so a consumer is never held on a build that can't start: it goes where its input can
  be built, or, pinned to a machine that can't build it, the input is built elsewhere and copied (`jobs why`: "is
  copied once job J on S has built it"). The consumer is held there
  (`Held::Inputs`) and the queue starts the ways: a build job pinned to that machine
  (`queue::artifact_build_id`), or a copy job the hub relays (`artifact::copy::Relay`: `import-begin`, `export`, 1 MiB
  chunks, `imported`). Two consumers share one way. A consumer is let go when its inputs are present; one whose input no
  machine may make waits with the reason (`InputUnreachable`, its command when the user must act) or ends. A held consumer
  says each input's way, read from the copies when it is asked (`Queue::ways_of`): "held on M until its inputs are there: X
  is copied from S (…)". The words have one writer, `queue::words::inputs_text`; a phase alone has the names only.
- **Sources.** A runner is a source and hears pins only after its `hello-ok` on its current link
  (`Remote::hello_link`); a frame of an older link changes nothing. A source whose copy gave another digest is never a
  source of that artifact again while the hub runs (`Core::suspects`).
- **The guard tells first** (spec §7.2): a runner sends `evicting` before it removes artifacts; the copies go
  `evicting`, and a consumer that needs one is held for another way.

## Runners: the disk

`runners/disk.rs`, `runners/queue.rs`, `runners/local.rs` (editing-model design §4.8; the runner's half is
docs/develop/sleipnir.md, "The disk guard in serve"). The queue holds a `DiskRegister`: per machine its last `disk`
report, its items, the pins it was sent and the user's pins.

- **Reports.** A runner sends `disk` after `hello-ok` (every item) and after each guard pass (what changed, what is
  gone). `report` keeps them and writes `disk_items` in `runtime.db` (migration 12: machine, id, kind, owner, bytes,
  last used, state, who pinned it).
- **Pins.** The runner hears `pins` at every change of what it must keep (artifact placement spec §7.2): after
  `hello-ok`, after each report, when it commits an artifact (`committed`), and on every runner when a job enters the
  queue or ends (`Queue::send_pins_all`). Active, what its open attempts use (their
  folders `jobs/<job>.<attempt>`, and `slot:`/`build:` of their slot family, `sleipnir::sync::slot::SlotFamily::of(spec).id()`; a pin on a family covers its instances `<family>-<n>`); pinned, the
  slots queued jobs will check out, the artifacts they use, and the user's pins (`pins_for`). The user's pins also go in
  `Pins::user`: the runner's plan keeps them over the owner's quota (a pool folder too), where a queued job's pin yields
  (`runner pin NAME ID on|off`; the ID is in `runner disk`).
- **No order after a report.** The runner plans its own disk (its guard, with its pins and its owner's quota); the hub
  keeps the view and plans no eviction after a report (artifact placement spec §7.1: two planners took a queued job's
  artifact twice). Only the user's `runner reclaim` orders: `evict` with a number, every item past its age and not
  pinned or in use. The runner re-checks
  each item and answers `evicted`; `evicted` records each outcome in `disk_evictions` (machine, id, kind, owner, bytes,
  why, when, the refusal) and drops the removed items, for the runner's own passes too. An `unknown` item (a folder the
  runner's register doesn't hold) is reported and never ordered. A refused item keeps its refusal text
  (`MachineDisk::refused`) until the runner reports it gone or changed (its kind, owner or last use; its size
  alone moving is no change, as a tree it can't remove shrinks as far as it can; a new `hello-ok` reports every item
  again). The same refusal again adds no `disk_evictions` row; `runners/disk` shows its state as `refused: REASON`. `runner reclaim` is the
  user's own act and tries again.
- **A tree of another uid.** A rootless podman container writes files as a uid of the user's subordinate range (a
  folder of mode 000 there): the runner's user can't open or change it, and the guard's removal got `EACCES`. The guard
  then removes the tree with `podman unshare rm -rf --one-file-system -- PATH` (`sync::guard::remove_beneath`), which
  runs in the user's namespace where those uids are the user's own.
- **Sources.** A hub-side producer (streams, backups, recordings) reports its bytes through
  `forseti::disk::DiskSource` (`stjorn::host::Host::add_disk_source`, which calls `Queue::add_disk_source`; one line in
  `server.rs`: `records::disk::add_sources`). Two exist: `records` (the records
  backups and the nightly copies of `work.db`: `store.md`) and `recordings` (the folder of the setting
  `recordings.root`: `recordings.md`). Every ten minutes the queue plans the hub's
  own disk (the exec folder's file system) over them as machine `hub`: each item is asked `live` first and removed only
  through the source's `remove`, never by path.
- **The laptop** (`local`). `local_limits`: the `shared` role's limits with light jobs only (`light_only`: a heavy job
  waits with `Mode`) and 2 GiB kept for its user. This machine's disk has one guard: its own `serve`'s, which reports
  as machine `local` with its `disk` frames, as every runner does (audit D10). The hub keeps no register over the exec
  folder: a job folder there is an item of the `exec` source above, kept while its job is live (the job store's live
  ids are the pass's active pins, after a restart too) and removed through the source once the policy's time for an
  ended job's folder has passed. `serve`'s guard counts the exec folder's bytes as others' (they are in no item of its
  register) until the split step P1 moves the in-place jobs into `serve`.
- **Off the owner** (audit M1): the queue lists, plans and removes the hub's own sources on a thread of their own,
  `queue-disk` (`Queue::disk_effect`, `DiskRegister::sources_pass`, `SourcesPass::run`), and the result comes back as a
  message (`DiskRegister::sources_done`); a slow disk holds no frame, pull or ask, and no output of the queue (those go in
  order on `queue-files`; a pass there held the job layer's starts)
  (`queue::tests::findings::a_slow_disk_pass_holds_no_message_of_the_queue`).

Methods (`runstav::methods::runners`): `runners/disk {name?}` reads (the user and agents); `runners/reclaim {name,
dry_run}` and `runners/pin {name, id, on}` are the user's alone. A pin on an `unknown` item or a source's item is
refused; one on an item the hub hasn't heard of is not found. The CLI: `runner disk [NAME] [--json]` (per machine its
free space, what drgnx keeps, the quota and btrfs's unallocated space, the floors and the total of the policy the hub
resolves for the disk; per kind its size, its budget and what may go; with NAME, the 256 biggest items with size and
state, reason, value, cost, uses and style from the runner's `values` in the report). `runners/disk` gives items only
for a named machine, a page of at most 256, the biggest first (`offset`, `items_total`, `items_next`), `runner reclaim NAME [--dry-run]`,
`runner pin NAME ID on|off`.
`runners/net {name?}` (the user's alone; CLI `runner net [NAME] [--json]`; runner networking design §4.3) answers each
runner's interfaces from its last probe (`Facts::net`, read by `jord::linux::netfacts` from `getifaddrs` and
`/sys/class/net`, kept in the queue's runner state and replaced at each probe): kind, state, MTU, each address with its
class (`gleipnir::net::policy::classify`, the one owner of the classes) and the overlay tool the name suggests, and the
notes of `leidangr::runners::netfacts::notes` (no interface up with an address; a tunnel that is down; a tunnel MTU under
IPv6's least or without room for its header under the uplink's MTU). Facts only: nothing is probed on a timer, and
nothing changes a network. The host policy reads every interface address, overlay ones too, as the host's own
(`kanna::nevers::interface_addrs`; test `an_overlay_address_of_the_host_is_the_hosts_own`). `PROTO_VERSION` is 7
(`pins` carries `user`; the facts carry `net`; `room` carries a version, `held` and `waits`, and `ready` no free memory).
`runners/disk/why {name, id}` (the user and agents; CLI `runner disk-why NAME ID`) answers the lines of `DiskRegister::why`: the
item's state with its reason, the step and rule that planned it, a refusal, and the policy notices that name its kind.
The hub's own sources (job folders, models, debug runs; records, recordings, the shadow repositories of the step
snapshots and the vector caches report only: `holl::reported_disk`) run through
`DiskRegister::run_sources` under the machine `hub`; `holl::hub_disk` registers the settings policy and the sources
at the hub's start, and backups are rotated by `urdr::graph::backup` only, with the numbers of
`disk.kinds.store-backup` (`forseti::disk::policy::rotation`, read through `hattr::disk::backup_policy`;
the update uses the built-in ones). The job folders keep 14 days (`keep` and `max-age`, no count of newest folders);
all debug runs keep at most 4 GB, and a project's own cap is its child key `disk.kinds.debug-run.max`.

Tests: `runners::disk::` [D] (reports, reclaim orders, pins, every eviction recorded, a source item removed only
through its source after `live`, a report-only item never ordered); `runners::queue::tests::disk_pins` [D] (pins at a
commit, an entry and an end; a report makes no order); `runners::local::` [D] (light jobs only, the 2 GiB, the local pass never removing what is in use); `runner_cli::runner_disk_prints_classes_sizes_and_states`
[D]; conformance `runners/disk-user-only` [B]; `fleet_drills::drill::fleet_guard_evicts_an_idle_mirror_on_order` [C].

## Streams (`laekr::streams`)

The hub owns the machine's store of streams (`spor`, [Streams](streams.md)) through one service on one OS thread
(`saman::owner`): nothing else opens `streams.db` or a segment file for writing. The store has a folder of its own (`Places::store`: the file, the
segments, `seal.key`); the journals and the worktrees are in `Places::home`, also when the store's folder has a number
(`runstav::stores`). `streams::start` runs at hub start; it
starts the service, gives it the hooks that read the graph (the task's `files` list, and a note
on the task for a write outside it) and adds `StreamsSource` to the disk register.

- **Memory.** The store holds the events and engines of an open stream from its first read. A stream that was merged or
  closed is in memory only while a job reads it: at the end of each job (`Store::run_job`) its log, prefix, engines and
  path index go, and the next question loads them from the disk again. The store's one thread runs one job at a time,
  so no reader can lose them in the middle. A late change (a redaction, a compaction) and a restart need nothing more:
  the disk is the truth. A stream whose row cannot be read stays in memory, and the log says why once, until the row
  reads again. The bytes held are the memory's owner `edit streams` (`spor::held_bytes`).
- **Methods.** `streams/open` makes the branch's trunk once and answers the bus cursor to follow; `streams/fork`,
  `merge`, `undo`, `resolve` and `settings-set` take a request key `req`, which the store keeps with the change, so a repeat
  of the same `(caller, req)` answers the first outcome and changes nothing. `streams/list`, `status`, `events`, `text`,
  `settings` and `journal` read. `streams/edit` is the edit tools' door (below). A fork of a task the graph does not have, and
  a merge of a stream that is not there, are `invalid-params`. `merge`, `undo`, `resolve`, `settings-set`, `journal` and
  `open` are the user's alone (the registry's classes). Each stream has a record `stream:<id>` in the graph (`norn::write::streams`,
  written only by the hub; a link `stream_of` to its task): a pointer, never a second copy of the stream.
- **Journal intake.** The editor is the one writer of its journals, one for each file it edits, under
  `<state>/hub/streams/journals/files/<doc>/` (`runstav::paths::file_journals_in`): the editor names the folder with no
  hub call and the hub names it with the same function. Each journal names its file, and the hub takes it for the open
  project that the file is in. The hub follows the folder with the OS (`eitri::watch`, no
  timer), reads each document's journal from the position in the store (`journal_pos`), groups the events by task, takes each
  group into its stream, and records the new position in the same commit as the events. A hub that ended between two groups
  reads the earlier group again, and the store drops what it has. The hub never writes a journal.
- **Edit methods.** `streams/text` and `streams/edit` called as the agent (the MCP server no longer serves
  the three stream tools): the events are the events of the agent's own writer (kind `outside` for
  an `ext:` session, `agent` otherwise, machine `hub`) with the task of the stream, taken as `TakeFrom::Tool`. A path that
  the task's `files` do not name is refused (`not-allowed`) and writes no event. `OUTSIDE_STREAM_METHODS` is the streams'
  slice of the outside methods.
- **The overlay (`change/*`, `tx/*`).** An agent session's overlay is a fork of the worktree's trunk, one for each
  `(session key, worktree)`. Its state is one enum (`spor::overlay::OverlayState`: empty, open, checked, committing, diverged, ended),
  changed only by `spor::overlay::step` through the stream store's one writer (`StreamEvent::Overlay`). The service is in
  `laekr::overlay`; `laekr::overlay::serve` answers the tools `change` and `tx` (through `verk::Hub::workbench`) and the
  user's methods alike, but for one rule that holds for an agent only (`serve::without_paths`): its `tx check` and
  `tx discard` with no `paths` are refused while the overlay holds a file, since the hub cannot know which agent of the
  session made a change. A commit writes the files from the overlay texts after the token and the per-file disk hash match,
  reads each back, then makes one git commit. The check of the token, the texts to write and the `committing` state
  are one job of the store's writer, so no change goes in between; a service that opens finds no commit running and makes
  such an overlay `open` again. No timer ends an overlay. A change with `commit: true` (`serve`, `write_made`) is the
  same change, check and commit in one call: it writes only what this call changed and its check saw, and a text that
  another call of the session put in the overlay stays there. The agent's other edit tools are refused for a
  file that the overlay holds: the hook of an outside agent asks `tx/holds` (the file, the agent's kind and the process
  ids of the hook's parents), and the file requests of a hub-run session ask the same of their own session key through
  `einherjar::host::Host::overlay_holds`. Before a refusal that names a call, the hook asks `agents/can-answer`
(`holl/src/workbench/tree.rs`, which also resolves the `worktree` of `change` and `tx` and tags the handles of a linked
worktree).
  - **Replace** (`laekr::overlay::replace`): the places are resolved on the overlay's texts in the same store job that
    applies the changes, and the matches on shared lines become one change of those lines, so it goes through the same
    `hefill::apply` as an edit. A handle carries the hash of its text, and a `path:line@hash` place the hash of its line
    (`hefill::handle::line_hash`, which the `search` tool writes on each exact line). A `path:line` place has none; the
    only other proof is the seen ledger (`laekr::host::Host::seen`), which records what `code read` sent and not what a search showed.
  - **The short proof** (`hefill::handle`): a read ends with `PATH@A-B CODE`. CODE is 60 bits in 12 characters: 40 of
    the number of the text of the lines and 20 of those lines with 3 lines on each side, mixed with a number of the
    checkout tag and the path (SHA-256). A text that stands at another line than the read's is taken only when the lines
    around it are the ones of the read. The front that knows the call's checkout (`holl::workbench::tree`) removes the
    number of checkout and path and gives the workbench `=CODE`, which names a text and no checkout. So a proof of
    another checkout or path names no text, and the front then says which checkout it is of. Lines that do not stand
    once get the long handle. The long form stays accepted.
  - **One edit** (`holl::workbench::tree::one_edit`): `change/edit` with the keys of one change as its args is that
    change with `commit: true`.
  - **Rename** (`laekr::overlay::rename`, on `hrafn::resolve`): `def_at` names the definition on a line, `uses_of`
    lists every occurrence of its name in the project as proven or ambiguous (a file that does not hold the name is not
    parsed). No occurrence is left out: what no rule proves is listed. The resolver reads no types, so a method on a
    value is never proven (`self` in the type's own `impl` of its file excepted), and `crate::` of another crate folder
    is not this crate. Another crate reaches the definition by the crate's name from the manifests, and a `pub use`
    gives it another path (`resolve::reach`). `uses_of` is the one finder: another source of sites (a language server)
    would answer the same proven and ambiguous sites. The plan applies only when every ambiguous site of a Rust file is
    in `include` or `skip`, each by a place with the hash of its line (at most 40 are listed at once); the other files
    that hold the name are only counted. The files that the resolver reads are those of `git ls-files` and the overlay, less
    the ones the door refuses and the deny list denies. The call resolves once to learn the files, asks the door, then
    resolves again in the store job that writes, and refuses when the set of files changed in between.
  - **One door for each write for an agent** (`laekr::overlay::door`): a path that the hub never writes (`.git` in any
    case form, the overlay's base folder, `las::restorable`, also after links are followed), the deny list
    (`laekr::host::Host::denied`, the check of `code read`) before a text is read and again at `check` and `commit`, and
    at `commit` the permissions matrix through `stjorn::manager::gate_in` (`code.edit`, `code.ci-config`, `commit`). A new
    tool that writes files goes through it.
  - **Unsaved editor text** comes from one reader, `laekr::streams::Service::unsaved_texts(root)`, which search and `tx`
    share. It reads the editors' journals of that checkout and nothing else: no stream, no intake. It answers
    `muninn::host::EditorTexts`: `texts`, the whole text of each file as the editor shows it, by path; `unknown`, the files
    whose journal cannot be read or does not say the text, each with why (`tx commit` refuses such a file, and a search
    answers for it from the saved text and says so); and `unplaced`, the ids of the journals that cannot be read and name
    no file (`tx commit` refuses a file whose `skra::doc_id_of` is one of them)
    ([hrafn-index.md](hrafn-index.md), "The editor's unsaved text and the answer"). `stjorn::manager::gate_all` asks the matrix for all actions of a commit in one call and keeps
    each yes while another card waits. A search, `change` and `tx` wait for this reader 1 s at most
    (`muninn::host::EDITOR_WAIT`): a search then says that it did not read the editor, and `change` and `tx` fail and do
    nothing.
- **Texts that are not on disk.** A query takes one `hrafn::aside::Asides` value at its start (the asking session's
  overlay, then the editor's unsaved texts, through `muninn::host::Host`) and reads these texts in place of the stored rows
  of the same paths: the structural answers parse them (`hrafn::live::read_asides`), the exact engine scans them
  (`hrafn::exact::scan_texts`). The value lives for one query and makes no store row; the texts in it can come from the
  ones that the search keeps by their hash ([The hub and its search](#the-hub-and-its-search)). An unsaved text with a
  secret inside (a key block, a token) is in no `Asides`: the index leaves such a file out under any name.
- **Ranking the texts of overlays.** The stored chunks of those paths are in no ranked list
  (`hrafn::query::Extra::hidden`). `muninn::search::meaning::Meaning`, one for the hub, ranks the chunks of the overlay
  texts when the local engine's model ranks the query: it cuts them as tier 1 cuts a file, takes the vector of an
  unchanged chunk from the shared cache, and keeps the others in memory (`mem_vectors`, 64 MiB). The query waits for no
  vector. What has none goes to one step for each project, a task of the project that embeds 8 chunks at a time as
  document requests (the engine answers a query's request before them, and its holds apply; on battery no step starts).
  A vector goes when no overlay path wants it: the stream store's change on the bus (an overlay ends or loses a path), a
  change of the deny list, and the hub's stop. A text that the editor holds unsaved gets no vector, and no overlay text
  goes to a server, a reranker elsewhere or a store file.
- **Worktrees and the disk.** See [Streams](streams.md#worktrees-and-the-disk).

## Extensions

`extensions/*` (the catalog in `crates/hub/safn/src/`, the methods in `holl/src/extensions/methods.rs`) serve the Extensions view's list from memory. The hub never installs
and never reaches the network here: the refresh job (`drgnx extensions refresh`) writes
`<cache>/extensions/catalog.json` (docs/develop/extensions.md), `drgnx packs install` writes the lock, and the hub
reads them.

- **Sources, merged into rows:** the catalog; the language packs of the user's lock (`<config>/drgnx.lock.toml`, its
  `[[packs]]`, read up to 8 MiB through `skald::lock`); the modules the editor sent with `extensions/modules` (held in
  memory, replaced by each call); and the built-ins from the catalog. No package is installed through the lock, so a
  package row is never `installed` and `required_by` is empty. The states `update`, `dependency` and `held`, the
  trust words `signed` and `git-commit`, and the reasons `packages-eld`, `ensure`, `needed-by` and `by-hand` stay in
  the wire for the extensions system; nothing makes them now.
- **Reload:** each call looks at the two files' `(mtime, size)` in a blocking task and reads only those that changed,
  so a refresh run from the command line is seen too. A file that does not read (truncated JSON, a catalog of another
  `version`, a lock with a mistake) keeps its last good copy; `extensions/details` carries a note saying so. A file that
  is gone is empty.
- **Ids:** `pkg:NAME`, `module:NAME`, `plugin:NAME`, `bundled:NAME` (a package a module that is on names: kind
  `package`, state `built-in`, source `drgnx`, `why` the modules; the `bundled` filter keeps them). A plugin's row comes from the plugins' last look
  (`plugins/list`, memory only), with the hub's `unapproved`, `changed`, `disabled` or `broken`, and for an approved one
  `on` or `off` by the global `agents.plugins`; `signed` is `hash-approved`. A search never reads the folder.
- **State:** a package is `missing` (a module names it) or `available`; a pack is `installed` (the lock records it,
  `why` `you` when its row has `wanted = true`) or `available`; `built-in`, and for modules `on`, `off`,
  `needs-package`, `failed`.
- **Signed:** a row of an archive that signs (GNU or NonGNU) is `signing-archive` (no trust card); a MELPA package is
  `unsigned-archive`, a directory archive `local`.
- **Search:** words are lower-cased; a row matches when each word is a prefix of a word of its name or a substring of
  its name, keywords or summary. Rank: exact name, name prefix, name word prefix, inside the name, keyword, summary
  (the worst of the words), then installed first, then downloads, then name. `limit` is 1 to 500 (default 200).
- **The list as rows** (`extensions/list`, `view/extensions.rs`): the Extensions view sends its sections (name,
  title, a search each, at most 8; `minus_updates` drops the rows the updates section shows), `dense`, its glyphs
  (`{kind, gui, tty}` each) and the ids that need a restart. The hub runs the searches, builds the rows (a bold header
  `Title (N)` per section, then a line per row with glyph, name, version, state chip and "restart to use", and unless
  `dense` a shadowed `ID/2` line with summary, source and trust) and the model (a tree: section nodes with `label`,
  `section`, `count`; row nodes with `label` (the name, once: the model reaches the editor as one line), `state`,
  `signed`, `source`, `section`, `version`, `latest`),
  publishes both to the `extensions` view of that connection, and answers each section's `{name, total, loaded}`. The
  editor also sends the package generations it reads from disk (`generations`, newest first, at most 256: `n`, `time`,
  `note`, `differs`, `in_use`, `current`, `size`, `copies`); they end the list as a Generations section (header
  `section:generations`, a row `gen:N` with glyph, number, time, note, "in use" or "current" and size, then `gen:N/2`
  for what differs and `gen:N/3` for the copies note; model nodes of kind `generation` with `label` and `gen`).
  Roll Back Packages reads the selected row's `gen`. With `@generations` typed the editor sends no sections and the
  generations alone. The last list per connection is kept to rebuild on a resync, dropped when the connection goes.
- **The Recommended set** (`extensions/recommended {ids, version}`): the editor sends its Recommended ids once per
  version and the hub holds them per connection (replaced by each call, dropped when the connection goes); a search or
  a list section names the set by its version (`filters.recommended`) and carries no ids. A version the connection
  does not hold (a new connection, a hub restart) is `invalid-params` at `filters/recommended`
  (`sections/N/search/filters/recommended` in a list), and the editor sends its set again and asks once more. At most
  20,000 ids. Scenario `extensions/the-recommended-set-is-the-connections`.
- **Classes:** `extensions/search` and `extensions/details` are open to agents; `extensions/rows`,
  `extensions/list`, `extensions/modules` and `extensions/recommended` are the user's.

Tests: `extensions::catalog::` [D, one every-order test A], `extensions::rank::` [D] and
`view::extensions::` [D]; conformance `extensions/search-ranks-the-fixture`, `details-of-a-package-and-an-installed-pack`,
`rows-keep-their-order`, `a-new-catalog-is-read-on-the-next-call`, `an-agent-may-search-but-not-send-modules` and
`extensions/rows` [B].

## Colours from a closed process

`colours/open`, `colours/rows` and `colours/close` colour a file of a language whose parser is not ours
(`holl/src/colours.rs`; the process is `drgnx hrafn-parse`, `hrafn::chunk::worker::colours`). They are for the user's own
programs: a program of an agent is refused.

- Between two answers the process stands still (the hub stops it), so a thread of its library uses no processor time.
  Its own filter refuses each way to continue itself ([packs.md](packs.md), "Fetched packs").
- A fetched pack's parse worker (index, search, folds) stands still in the same way between two requests. An index pass
  or a Pattern search stops it one time, at its end, and not after each file. A built-in pack's worker is not stopped:
  its library is shipped with drgnx.
- A process has a hard limit of 512 MiB of data (`RLIMIT_DATA`: heap and anonymous memory) and the 1 GiB of address
  space of each parse worker. The binary alone maps hundreds of MiB, so a smaller limit of the address space stops it at
  its start.
- A process that does not start is logged once, and the row of its language says it.
- One process for each open file of each connection, four in the hub. A fifth ends the one that was asked longest ago,
  which then answers `text_again`. They do not count in the limit of the index, and no file waits for another.
- A text goes in parts of at most 128 KiB. The hub keeps no text.
- A process that fails or is too slow is started one more time; at the second failure the file is off, with the reason,
  until it is closed and opened again or the extension changes.
- An answer holds what fits in its size: a wanted row that is not in it is asked for again.
- Of a line of these methods that the hub cannot read, the log keeps the method and the length only. A failure that the
  process reports is logged with no word of the process: it has the text.
- The processes of a removed extension end before its folder goes. A process ends with its hub, also when the hub is
  killed. There is no idle end: a process stays while its file is open.

**In the editor** (`app/src/closed_colours.rs`, `skuggsja/src/remote.rs`): a text of such a language keeps a table of
rows, which moves through the edits, so an old answer never stands on new text. After a draw found rows with no colour,
one question goes, one at a time for each text. Each question first asks `files/private`: only a `normal` file's text is
sent. A private one says so and keeps no piece. A preview of a paste stays plain.

## Plugins

`plugins/list`, `plugins/approve` and `plugins/disable` are the user's alone (`runstav::methods::plugins`); no agent
connection and no tool reaches them, and `plugins/approve` takes the hash the editor displayed and refuses it when the
files on disk hash differently. The plugins live in `<data>/plugins/NAME/` (`drgnx plugins install PATH
[--replace] | list | remove NAME` puts them there); the hub reads that folder with `brokkr::scan` at its start and at
every `plugins/list`.

**`runtime.db`** (migration 10): `plugin` (`name`, `hash` last seen on disk, `approved_hash`, `approved_at`, `enabled`,
`approved_reach` the manifest's whole reach as JSON) and `plugin_kv` (`plugin`, `key`, `value`: the plugins' key-value
stores). A plugin is `unapproved`, `approved`, `changed`, `disabled` or `broken`; a `changed` entry of `plugins/list`
also carries `approved_reach`. A change of state sends the event `plugin {name, state}` (`state` also `removed`) and
keeps one card of kind `plugin` for each plugin that is `unapproved` or `changed`.

Which approved plugins run for a project, and the hook rules in force, come from three settings declared with project scope, never set by a workspace or an agent (`agents.plugins`, `agents.hook-rules`,
`agents.hook-rules-off`; `overrides::PER_PROJECT`): `Plugins::enabled_for` and `Plugins::rules_for` read the
global value and the project's own set from `config/settings` (`Settings::project_value`). A rule list that
`norn::hooks::parse_rules` refuses refuses the whole set at `overrides[N].value[I].KEY`. `plugins::io` holds the
decisions a plugin's imports need (the store's quota, `judge_http`); `docs/develop/plugins.md` ("Plugins in the hub")
has the whole account.

## Antigravity CLI (`agy acp`) and what an agent sends

`Provider::Agy` (`hattr`) is found by a command named `agy` or `antigravity`. `las` allows only the mode `default`
(`AGY_LOCK_PROVEN` is false: no source says how to make each tool ask the client), so its lock is `Enforced::No` and a
worker or manager is refused. It removes `--dangerously-skip-permissions`. The user guide is `docs/guide/antigravity.md`.

Every field an agent sends has a place, and none is dropped without a trace:

- **Snapshot** (`agents/*`, `runstav` `Snapshot`): `agent` (name, version, `authMethods`, protocol version, `_meta` of
  `initialize`), `setup` (`hermod::Conn::reported_setup`: modes with `currentModeId`, models, `configOptions`; the
  `Conn` owns them and `current_mode_update` and `config_option_update` change them there), `info` (`session_info_update`
  fields; `null` removes a field), `commands`, `usage`.
- **Entries**: a tool call keeps `rawInput`, `rawOutput` (cut for the stored entry through `capped_tool_input`; the
  event drops one above `kall::wire::RAW_OUTPUT_EVENT_CAP` and sets `rawOutputBytes`) and the agent's own `_meta` as
  `meta`.
- **Unknown input**: a `session/update` kind, a notification, an `_ext` call or a request the hub does not know is
  `hermod::Event::Unrecognised {method, params}`. `einherjar` shows it as a Notice entry with `text` and `method`
  (the JSON cut at 4000 bytes). An unknown request is also answered "method not found". For `agy`, an extension
  event with no meter is a notice too.
- **Mock**: `conformance` runs `--as agy` (`mock_acp/agy.rs`): the modes, models, `thought_level` option and a word per
  update kind (`agy:think|plan|tool|hang|usage|title|commands|mode|option|unknown|ext|elicit|ask`). The shapes are those
  of ACP v1 (`agent-client-protocol-schema`); `agy`'s docs state none, so they are not confirmed against a real `agy`.
  Rows: `agents/agy-*`, `adapters/agy-rebase`.

## The _drgnx/panel extension

An ACP extension between the hub and an agent's adapter, for what standard ACP does not give: the context breakdown,
dropping and pinning what is in it, a compaction preview, and the `before-tool` hooks on steps the agent allows itself.
The org's adapter forks (Claude, Kimi Code, DeepSeek Harness) speak it; any other agent simply does not
advertise it, and the panel then shows none of it (hidden, never faked). Codex runs the stock `codex-acp`, which does
not: its steps reach the hooks through its lock's managed hook instead ("The `before_tool` tool", above). The hub's side is `einherjar/src/session/panel.rs`.

- **Handshake.** `initialize` sends `clientCapabilities._meta["_drgnx/panel"] = {"version": 1}`. The agent answers
  in `agentCapabilities._meta["_drgnx/panel"] = {version, features}`, features among `context`, `drop`, `pin`,
  `compact-preview` and `before-tool`. Only version 1 counts, and only those names: they become the snapshot's
  `panel.features` (in that order). An agent that advertises none has no `panel` in its snapshot.
- **`_drgnx/context`** (agent → hub notification) `{sessionId, used, size, parts: [{kind, tokens, items?: [{id, label,
  tokens}]}], compact_frees?}`, `kind` one of `system`, `tools`, `files`, `tool-output`, `conversation`: the
  snapshot's `panel.context`, at most 4 times a second (the first at once, then the latest after the quarter second;
  the last one is never lost). At most 8 parts, 200 items a part and 256 characters a label.
- **User actions.** `agents/context-drop {id, item}`, `agents/context-pin {id, item, pinned}` and
  `agents/compact-preview {id}` (user class) go to the agent as `_drgnx/context/drop {sessionId, item}`,
  `_drgnx/context/pin {sessionId, item, pinned}` and `_drgnx/compact/preview {sessionId}`, each with a 10 s deadline.
  The preview's answer is `{frees?, kept?, summarised?, note?}` (items as in the breakdown); nothing is compacted. A
  session whose agent does not offer the feature gets `invalid-params` "this agent does not offer it" (the editor hides
  the action instead). An agent's error is `not-allowed` with its message quoted; no answer in time, or an answer that
  does not fit its schema, is `internal`.
- **Mode and model: `agents/config {id, option, value}`** (user class, writes). `option` is `mode`, `model` or
  `thought_level` (the agent's own option, `agy`); any other is `not-allowed`. A mode is switched only to one on the provider's lock allow-list
  (`agents::lock::allowed_modes`: Claude `default` and `plan`, Antigravity (`agy`) `default`, Kimi Code `default` without plan, Codex
  and DeepSeek none); any other is `not-allowed` with the mode, the allowed list and why (Claude's other modes run tools
  without asking, which skips the matrix; Codex's lock pins `read-only`). A session with no lock cannot switch its mode.
  A model is free within the profile (the agent refuses one it does not have). The agent is asked by
  `session/set_config_option {sessionId, configId, value}`; one without the method (`-32601`) gets `session/set_mode`
  or `session/set_model`. An agent's refusal is `not-allowed` with its message quoted.
- **The facts behind a chip: `agents/explain {id, item}`** (user class), `item` among `context`, `cost`, `mode`,
  `model`, `waiting`, `mcp`; the answer `{item, facts: [{name, value}]}`, facts only (a value the hub does not know is
  not listed, or says so). `context` is the adapter's own `_drgnx/context` count when it sent one (`source` says so),
  else the agent's `usage_update`, else says none is known. `mode` names the lock (provider, enforced or why not), the
  matrix column (`row`: role, agent, provider), the allowed switches and why the others are refused. `cost` has the
  turns, the tokens of finished turns and the cost the agent reported; `model` the profile's model and environment;
  `waiting` the status, the job waited on and the permission requests waiting; `mcp` the hub's server and the agent's
  `mcpCapabilities`.
- **The trusted folders: `agents/trust-folder {path?, trusted = true}`** (user class only; an agent gets
  `not-allowed`). With a path, the one writer `fylgja::trust::Trust::set` trusts it or not in
  `<state>/trusted-folders.toml` (mode 0600, replaced whole) and replaces the hub's cached answer for the file in the
  same call, so the change counts at once. With no path it changes nothing. The answer is `{file, folders, untrusted}`,
  the names as written. `/`, the home folder, a temp dir and their ancestors are refused (`invalid-params`), as is a
  file that does not read (it stays as it is). `drgnx trust add|remove|list` (kvedja `trust_cli`) is its CLI.
- **`_drgnx/before_tool`** (agent → hub request) `{sessionId, toolCall}`, `toolCall` as in
  `session/request_permission`: the session's `before-tool` rules and hooks run at the adapter site
  (`hook_points::before_tool` with `At::Adapter`, no matrix cell, so they can only refuse; `change` is not taken), with
  one hook row as at the seam. The answer is `{outcome: "allow"}`, or `{outcome: "deny", reason}` with the hub's words
  and the hook's quoted, and a deny is also steered into the turn. A hub tool's step answers `allow`: it is hooked at its
  server. The adapter runs inside the agent's sandbox, so this check is the agent's own and a second line: a fork's
  steps still reach the seam (its lock makes them ask), so the snapshot's `hooked` comes from the lock alone
  (`hooked.by_adapter` is Codex's managed hook), and a session whose lock leaves a subscribed kind unhooked is refused
  whatever the fork advertises. A step both sites hooked has one provenance row, the seam's (`timeline/get`); a step
  only the adapter hooked keeps its own.
- **What the agent sends is untrusted.** Every params object is checked against its schema with unknown fields
  refused, so an `outcome` or a verdict of the agent's own in a `_drgnx/before_tool` is refused (`-32602`, the field
  named) and runs nothing: the answer is the hooks' outcome, never the agent's say. A `sessionId` that is not the
  agent's own session, and a message over 256 KiB, are refused. A request the hub does not take from an agent (one it
  sends, such as `_drgnx/context/drop`, or one it does not know) gets `-32601` "drgnx refuses it: it takes no METHOD
  from an agent"; a feature the agent did not advertise is refused too. A notification that does not fit is dropped
  with a warning in the hub's log. Nothing in the extension changes a session's matrix, grants or lock.
- **Tests.** `agents::session::panel::tests` (the checks and the context gate, pure), hermod's
  `an_extension_request_comes_with_a_responder` and `ext_request_returns_the_answer_or_ends_at_its_deadline`, and the
  rows `panel/*` against `ratatoskr-mock acp --panel FEATURES`. The rows that run the hooks over every profile are
  `system/hooks-every-profile` and `system/abilities-every-profile` (Claude, Claude through the gateway, Codex's
  stock adapter, and Kimi and DeepSeek stock and as their forks: with `before-tool` the mock asks
  `_drgnx/before_tool` first, with the step's tool call id, and a deny vetoes it, as the forks' listeners do); each
  fork's rebase is checked by `adapters/{claude,kimi,dsh}-rebase` (Codex has no fork). The fuzz targets
  `drgnx_context`, `plugin_manifest` and `hook_rules` and the `perf/hook-overhead*` and `perf/ability-20-sessions`
  rows are in [runtime.md](runtime.md).

## The timeline

Every step of an agent's work is a row of the `step` table (`norn::write::steps`), written when it closes by the
session's step writer (`einherjar/src/session.rs`) and announced as `agent-step`. The classifier sees the updates as they
arrive: text between tool calls is `think`; a tool call is `tool` from `in_progress` to `completed`; a permission
request is `user-wait` (the hub answers it, so it is the user's time, not the tool's); a paused session is `paused`.
A refused call is finished: when the hub refuses it (a seam deny, the matrix's Never, a gate, a fork's
`_drgnx/before_tool` deny) or the user does (a card, an answer, a cancel), its `tool` step ends before the answer goes
back and the agent's time after it is `think` (`State::call_refused`); a step the wait had only just given back
writes no row. So the timeline holds the refused call when the agent hears the refusal, not at its next update.
`job-wait`, `machine-queue` and `stalled` are written by the tasks that own those events (exec, the supervisor).
A step's `provider` is the profile's gateway provider environment (`:ai`) when it has one, else whose CLI it starts
(`claude`, `codex`, `agy`), so a subscription session's steps say where they ran (the matrix's `(:provider NAME)`
column still matches `:ai` only).

Anchors of a step (part 4's rewind): `message_id` (the last message id seen, so tool calls carry their turn's
message), `turn_id` (it arrives with the turn's last step; the turn's earlier rows get it then), `log_version` (the
decision log's version when the step closed) and `snapshot`; from schema 12 also `acp` (the agent conversation the
step ran in), `head` (the worktree's commit when its snapshot was taken, read from the ref files without git), and
`history_op` and `undone_by` (the edit history's record it anchors, and the revert that abandoned it). The wire step
adds `revertible`: it has a history record and its session's snapshots were not removed at the cap in this hub's run
([store.md](store.md#schema-12-the-timelines-step-facts-agent-system-part-4)).

A **step snapshot** is a tree of the session's worktree, written at the first step of each turn and after each completed edit (`edit`, `delete`, `move`
tool kinds) into a shadow repository `<state>/hub/checkpoints/<hash>.git` and kept as `refs/drgnx/s/<sid>/<seq>`. A
turn's tree is taken before its prompt goes to the agent (through an index of its own, held by `refs/drgnx/turn/<sid>`
until the turn's first step is written and keeps it), so nothing the agent writes in the turn is in it. An edit's
tree is taken by the step writer once the step's row is written, unless the session serves the agent's next
`fs/write_text_file` first: then the session takes the tree before it serves that write (`Snap::before_write`, through an
index of its own, held by `refs/drgnx/write/<sid>/<tree>` until the step keeps it), one tree for every edit step closed
since the last write, and the writer keeps that one. The writer holds the step's cell while it takes its own tree, so no
write is served meanwhile; with no edit step waiting, a write costs a lock and nothing more. A step whose row cannot be
written closes its cell (`EditCell::close`), so no later write takes a tree nobody would keep; a tree taken for it
already stays held until the session's refs are pruned, since the steps closed before one write share it. Each
session has its own persistent index file in the shadow repository, so a snapshot only hashes what changed. A missing
shadow repository is made by `git init` in a folder of its own beside it, then renamed into place: a session's first
two snapshots (its turn's and its base's) are taken at once, and two inits in one folder failed on each other's
template files, which left the turn without its checkpoint (a revert to its first step then went back to a later
tree). The secret files (the one list of names, `stig::secret`, and the settings' secret paths) are never in a tree. Over
`agents.checkpoint-cap` (summed over the shadow repositories of the folder; one prune runs at a time, and it measures
again after its claim), the refs of finished
sessions go oldest first and the repositories are collected (`git gc --prune=now`), one at a time; with nothing finished
left, snapshots stop and the editors get one `notice` (a running task's refs are never removed). The stop is no flag
that stays: each take compares the last measured size with the cap of this time, and it goes on again when the setting is
raised or a session ends (an ended session counts as finished, and the next measure lists only the folders that changed).
After a collection each
`index-*` of the repository goes, as one can name objects that are gone; the next tree makes it again.

A take holds its repository's `indexes.lock` shared until the ref of its tree is written; a collection holds it alone.
A take waits at most 10 s for a collection: after that the state has no copy (the agent's write goes on, no later tree
stands for that step, and the editors get the notice `agents-snapshot-missed`). A collection waits at most 30 s for the
takes of a repository and then leaves it for a later prune, which does not stop the snapshots. Every tree the list of
operations names has a ref of its session (`refs/drgnx/s/…` or `refs/drgnx/write/…`), and the newest tree read for a
restore has `refs/drgnx/now/<folder>`. Restore and fork are part 4's.

`timeline/get {scope, id, since?, rollup?}` answers the steps of a session, task, plan or project (500 a page, `next`
continues) and their rollup: seconds by class (closed steps), cost by unit (never summed across units) and tokens.

A step's `cost` is what the budget booked from the agent's cost readings (ACP's `usage_update`) during the turn the
step closes, on the turn's last step, with the unit `usd-est`: an estimate, since a subscription agent reports an
API-equivalent price. Both the step and the budget book the same delta, keyed by the agent's conversation, so a new
conversation (a rotation, a fresh start, a rewind or fork) counts from its first reading in both and `budget/get`
never disagrees with the steps. An agent that reports no cost leaves `cost` empty (never `0`). The rollup of a task
or plan adds a `usd` line with what the gateway charged (the `spend` table), next to the estimate. A plan scope is
`plan:<id>` for a graph plan, `plan:<path>` for a plan file and `plan:<job>` for a job with none; steps and budget of
a job use the same key. Rows written before this keep their old key.

**Forecast samples.** Every task that finished (`done` or `dropped`) and ran a turn becomes one `forecast_sample` row
(`forecast.rs`, `norn::forecast::sample`), and so does a finished job's manager (`JOB#manager`). The sweep runs once
at hub start, which backfills the history of earlier runs, and at the end of each runner tick; it takes what is due in
pages of 100. A task is due when every step of it has closed and no sample covers its newest step, so a restart, a
second sweep and a task reopened after review are all the same query and leave one row per task. Because it runs
every tick, the query reads no whole table of the graph: a finished job's manager sessions are found through the
partial expression index `entity_manager_job` (work.db migration 11: live sessions whose `data.role` is `manager`, by
`data.job`), compared as `+j.id` so the index is searched, and their steps through `step_session`. Every step with the
task counts, whichever session wrote it (a fallback, a move, a reviewer) and whatever a rewind marked: spent is spent.
A session with no task (a chat, a fork) makes no sample. The row's profile and provider are those of the last session
that is no review: the runner marks a task's reviewer session (`review` in its record), whose steps count on the task
but whose profile is not the task's class (else the next proposal would find the worker's class empty and fall to
the role). Its model comes
from the profile's setting, a wake is a job wait and a cold one is longer than the cache TTL (assumed 300 s).

## The CDP broker

A session with the browser drives a Chromium inside its own sandbox over CDP. The hub is the broker between the
agent's websocket and the browser's pipe. Its routing is the crate `heimdall`: pure, with no I/O and no async runtime,
std and serde only, built for every target (Android included). The hub's websocket server and the browser host wrap
it.

**Envelopes** (`heimdall::envelope`). `parse(msg, max)` reads `id`, `method` and `sessionId`, and for `Target.*` the
`targetId` and `sessionId` params. `params`, `result` and `error` stay `serde_json` `RawValue`s borrowed from the
message, so a 20 MiB screenshot passes byte for byte and is never re-encoded. The parse is strict, so the broker and
Chromium never read one message two ways:
- one JSON object (serde would read an array as a struct);
- a key the broker reads appears once;
- the strings it routes by are plain (an escape is an error, not decoded);
- `id` is a whole number;
- a message has a method or a reply, not both;
- over `max` (`agents-browser-max-message`) is `TooLarge`.

The router itself takes no limit: the pipe's codec and the websocket enforce it before a message reaches the router.
What the router sends is rebuilt from what it parsed, so only `id`, `method`, `sessionId` and `params` reach the
browser, and a key CDP does not have is dropped.

**Routing** (`heimdall::route::Router`). One router per browser start. `Router::new()` returns the hub's first command,
`Target.attachToBrowserTarget` on the root session. The agent gets that browser session, so it sees what looks like a
root connection:
- every agent message without a `sessionId` gets the browser session, and replies and events on it lose it again;
- the hub's own commands use ids from `HUB_ID_BASE` (2^30) to `i32::MAX`, because Chromium reads an id as a 32-bit
  integer; an agent id at or above it is refused (`-32600`), and a reply with a hub id is the hub's whatever its session;
- a child session belongs to the owner of the session its `Target.attachedToTarget` arrived on, and an attach event
  never changes the owner of a session that exists;
- an agent command on a session it does not own (the hub's, a closed one, an unknown one), or naming one or the browser
  target in `Target.*` params, gets `-32000` "not yours";
- `REFUSED_ALWAYS` gets `-32601` "refused by drgnx": `Target.exposeDevToolsProtocol`, `Target.setRemoteLocations`,
  `Target.sendMessageToTarget` (a whole message for a non-flat session that would pass unread), `Tethering.*`,
  `Extensions.*`, `Browser.close`, `Browser.crash` and `Browser.crashGpuProcess`;
- messages to or from the hub's sessions never reach the agent.

Until the attach is answered the router is not `ready()`: the broker holds the agent's messages until it is, and a
message passed anyway gets `-32000` "the browser is starting". If the attach fails, the agent gets the root session as it
is, the router reports `BrokerEvent::NoBrowserSession`, and the hub cannot watch that browser.

**Downloads.** Playwright sets `Browser.setDownloadBehavior` with a path in its own artifacts dir, which the browser
layer cannot write. The router answers the agent `{}` and sends its own on the root: `allowAndName` into
`/tmp/drgnx-browser/downloads` (`DOWNLOAD_DIR`), with events and the agent's `browserContextId`. The download events
then arrive on the root session. They go to the agent, and a `downloadProgress` with `state: "completed"` and a plain
guid is also `BrokerEvent::Download { guid, path }` (`Step::ToAgentAndEvent`). Playwright's `download.path()` does not
find the file; the agent reads it from that dir.

**The agent goes** (`agent_closed`). The router:
1. resumes every agent session still paused by auto-attach (`waitingForDebugger`, not yet resumed by the agent) that no
   hub session holds, with `Runtime.runIfWaitingForDebugger`;
2. detaches every agent session on its parent, children first;
3. marks them closing (what they still send is dropped until Chromium reports them detached);
4. attaches to the browser target again for the next agent, and is not ready until that is answered.

In the fallback it instead turns the root's auto-attach and target discovery off.

**Codecs** (`heimdall::codec`):
- `Nul` splits Chromium's NUL-delimited pipe messages under a limit. An overlong message is one `Overlong` error, and
  the next message after its NUL reads as usual. `Nul::encode` refuses a message with a NUL inside.
- `Frame::encode(kind, payload)` and `FrameDecoder` carry the socketpair between the hub and the browser host,
  `[kind u8][len u32 BE][payload]`: kind 1 (`KIND_CDP`) is one CDP message, kind 2 (`KIND_CONTROL`) control JSON. A header
  over the decoder's limit fails it for good, since the stream cannot resync.

Tests: unit tests in each module. `route`'s tests play transcripts written by hand from the protocol JSON
(`crates/heimdall/tests/data/*.jsonl`: an input line, then what it must give), and the fuzz target `cdp_envelope`
([runtime.md](runtime.md#fuzzing)) seeds from them. `real-full.jsonl` and `real-headless-shell.jsonl` are recorded
from real runs (the browser side only, long strings as their length; [runtime.md](runtime.md)'s `browser_real`):
a test checks that the router's first command is the one sent there and that everything the browser said goes
through a router as well-formed output.

**The fallback's late replies.** In the fallback the agent owns the root session, so a reply there could outlive its
agent and reach the next one. The router remembers the root commands an agent left unanswered when it went, and drops
the first reply with each such id: Chromium answers one session's commands in order, so that reply is the old agent's,
even when the next agent reused the id. At most 4096 ids are kept (the oldest go first).

### The websocket server (`browser::broker`)

The hub serves each browser session's `cdp.sock` with `broker::start(cfg, listener, host) -> BrokerHandle`, where `host`
is the hub's end of the socketpair to the browser host ([The browser host](#the-browser-host)). `BrokerCfg` holds:
- `sid` (logs say `cdp://SID`, never the path);
- `secret` (32 bytes);
- `max_message` (`agents-browser-max-message`);
- `idle` (`agents-browser-idle`);
- `gate`, an async closure that returns the session's `browser` cell as a `Gate`;
- `events`, a channel of `BrokerEvent`s: downloads, `NoBrowserSession` and `Stopped { why }`. A full channel loses the
  event, which is logged.

The handle's `stop(why)`, `close()` and `connected()` do what their names say, and dropping the handle closes it.

**The upgrade.** A connection from another uid is closed at once (`conn::peer_allowed`). HTTP/1.1 (hyper, a 10 s head
timeout) then serves one path, `GET /devtools/browser/<the secret's 64 hex>` with a websocket upgrade (fastwebsockets).
The secret is compared in constant time (`subtle`). Anything else (a wrong secret, no upgrade, a query) is 404 with no
body. With the right secret:
1. a broker whose host has ended answers 503;
2. while an agent websocket is open, a second gets 409 "the agent's browser is already connected";
3. `gate()` is asked: `Allow` goes on, `Ask(n)` is 403 "waiting for the user's yes: card N", and `Never(why)` is 403 with
   WHY. So a cell narrowed to Never refuses the next connection, though not the open one;
4. then 101.

**The browser's life.** The first upgrade while the browser is stopped sends `{"op":"start"}` to the host. The agent's
messages are held, in order, until `started` has come and the router is ready (its attach answered). More than twice
the message limit held closes the agent with 1008. A message over the limit closes it with 1009.
- **The agent goes:** the router's `agent_closed` commands go to the browser (resume, detach, attach afresh). A new
  agent's messages wait for that attach.
- **Idle:** with no agent websocket for `idle`, the broker sends `stop` with `idle` and reports `Stopped { why: "idle" }`.
- **`stop(why)`:** an open websocket is closed with 1001. For `memory` the reason is "the browser was stopped: the
  session is near its memory cap", and otherwise "the browser was stopped (WHY)". The broker then sends `{"op":"stop",
  "why":WHY}` and reports `Stopped { why }`.
- **`exited` while the browser ran** (a crash, or Chromium's own end): an open websocket is closed with 1011 "the browser
  exited (signal N)" (or "(code N)", or the host's error text).
- **After any stop or exit:** the next upgrade starts a fresh Chromium through the same host. An agent that connected
  while a stop was under way gets the fresh one when `exited` comes.
- **The host's end** (EOF on the socketpair): an open websocket is closed with 1011, and every later upgrade with the
  right secret is 503 "the browser's host ended; restart the session to get it back".
- **The hub restarted:** a resumed session has no host, since the socketpair died with the old hub.
  `broker::start_after_restart(cfg, listener)` serves its endpoint with 503 "the browser ended with the hub's restart;
  restart the session to get it back".
- **`close()`:** the broker sends `stop` with `hub`, closes the agent with 1001, and closes the socketpair, so the
  host exits.

One task, the actor, owns the router and the state. The accept loop, each connection's reader and writer (the
websocket split in two, fastwebsockets' `unstable-split`), and the host's reader and writer are tasks that talk to it
over channels.

Tests: `browser::broker` tests run a broker over the real browser host (`host::serve` on a thread with the stand-in
Chromium), with a websocket client of their own: the 404s, 403s, 409, 503, the relay both ways, idle, the memory stop, a
crash (Review Focus 3), a reconnect while the router detaches, and a log with no secret in it. The row
`browser/the-endpoint-refuses-a-wrong-secret` (test-hooks) checks the endpoint through a hub: `__test_browser_endpoint
{socket}` starts a broker with no browser behind it and answers its secret.

## The browser check

`browser/found` (user class, `writes: false`) is the cheap half: the lookup `kanna::resolve::resolve` over the hub's own
`ShellEnv`, as `{found: {path, kind, version, source} | null, fix: string | null}`. It runs no browser. The doctor and
`browser list` ask it on the connection they already hold (conformance: `cli/browser-asks-the-hub`).

`browser/check` (user class, `writes: false`) is the doctor's smoke run (`browser::check`). `drgnx doctor --json`
has two seconds, so the doctor only reads `<state>/hub/browser-check.json`, which this method writes. The method runs a
throwaway session of the real shape: sid `check-<8 hex>`, command `sleep 60`, the browser on, made by
`sandbox::browser_for` (so the reasons are a session's: `tier`, `landlock`, `program`), launched by `launch::spawn_plain`
and, where a user systemd answers, in a scope. Its broker is `start_browser_with` with two hooks (`CheckHooks`): a gate
that allows, so no card is raised, and a channel for the host's `stderr` events (`BrokerCfg::stderr`; only the check
sets it). The hub then connects to its own `cdp.sock` with the secret as a websocket client, sends
`Target.createTarget data:text/html,<p>drgnx`, `Target.attachToTarget` (flat) and `Page.captureScreenshot`, and tears
the session down. The whole run has a 45 s deadline; the sandbox's process group is killed after it, and the session
dir and scratch dir are removed.

The answer is `{ok, browser, start_ms, peak_bytes, sys_missed, screenshot_bytes, why, at}`: `start_ms` runs from the
connect to the page's target, `peak_bytes` is the scope's `MemoryPeak`, and `sys_missed` is true when a stderr line
names `/sys/`. A check that could not run is `ok: false` with `why`. Under `test-hooks`,
`DRGNX_TEST_BROWSER_CHECK_ABI=N` replaces the kernel's Landlock ABI, so the `landlock` reason can be tested on any host.

The doctor's `browser` section (`doctor::browser_section`) is
`{found, fix, tier, landlock_abi, verdict, modes, cap, proxy_refusals, last_check, age_warning}`. `proxy_refusals` are
four `gleipnir::net::policy` judgements made in the doctor, no I/O: each must not be `Connect`.

Tests: `browser::check` (the file round trip, the PNG size, the `/sys/` test), `doctor::tests::browser_section_shape`
and `proxy_refusals_all_hold`, and the `#[ignore]` `browser_sandboxed::the_check_takes_a_screenshot` (a hub, the stand-in
`tests/data/fake-chromium-png.sh` as the browser program, the real sandbox).

## The browser host

`drgnx browser-host` (`browser::host`, Linux only) runs Chromium inside a session's sandbox for the hub. The inner
helper forks it under the browser layer, its own Landlock domain and seccomp filter ([gleipnir.md](gleipnir.md), "The
inner helper", step 6b), with the hub's end of a socketpair at fd 3 and a ready pipe at fd 4:

```
browser-host --hub-fd 3 --ready-fd 4 --program P --dir D --web-port N [--max-message B] [--headless-shell|--full]
```

**The layer check.** Before it touches a descriptor or makes a dir, the host checks that it runs under the browser
layer: `NoNewPrivs: 1` in `/proc/self/status`, and a TCP bind on loopback refused (`EACCES`). The browser layer binds no
port at all, while the agent's own layer and an unsandboxed process may, so the bind tells the layers apart without a
path. Otherwise it exits 1. Only a `test-hooks` build has `--unconfined`, which skips the check for the container tests
that run it with a real Chromium and no sandbox ([the real browser tests](runtime.md#the-real-browser-tests)); the
sandboxed path with a real Chromium is the `real-start/the-agent-drives-its-browser` row
([the real-start rows](runtime.md#the-real-start-rows)).

**Start.** The host makes `D/profile` and `D/downloads` (0700), writes `ready\n` on fd 4, closes it, and reads frames
from fd 3 (`heimdall::codec`, `[kind u8][len u32 BE][payload]`; the largest is the message limit plus 64 bytes). A
`{"op":"start"}` forks Chromium:
- in its own process group, with `PR_SET_PDEATHSIG(SIGKILL)`;
- stdin and stdout on `/dev/null`, stderr on a pipe, the CDP pipe at fds 3 (in) and 4 (out), every other fd closed at
  the exec;
- exactly the flags of the design (`--remote-debugging-pipe --user-data-dir=D/profile --no-sandbox --disable-gpu
  --proxy-server=http://127.0.0.1:N …  about:blank`), and `--headless` unless `--headless-shell`;
- an environment of `HOME`, `XDG_CACHE_HOME` and `TMPDIR`, all `D`, and nothing else.

It answers `{"ev":"started","pid":N}`. A program that cannot be exec'd gets `{"ev":"exited","code":127|126,
"signal":null,"error":"cannot start P: …"}` instead. A start while one runs answers `started` for the running one.

**The relay.** A CDP frame from the hub goes to the pipe with its NUL. Each NUL-ended message from the pipe goes back as
one CDP frame; one over the limit is dropped up to its NUL. A CDP frame while no browser runs is dropped.

**Stop and exit.** `{"op":"stop","why":W}` sends SIGTERM to Chromium's process group, then closes the pipe (in that order: with
the pipe closed first, a browser that ends at the pipe's end could exit 0 before the signal came), and SIGKILL after
2 s. However Chromium ends (stopped, crashed, or on its own), the host waits for the main process without reaping it,
kills what is left of its group (the group's id is still held by the unreaped leader), tells the pipe's reader how many
bytes the pipe holds then (`FIONREAD`: all the group wrote), reaps it, and sends `{"ev":"exited","code":N|null,
"signal":N|null}` once the reader has passed those bytes on and stopped. The reader never waits for the pipe's EOF
there: a copy of its write end outside the group (any fork beside the host holds one until its exec; in the unit
tests, every thread of the test binary forks) would hold that back, and what such a copy writes is never read as the
browser. A Chromium without a group of its own (a filter refused `setpgid`) is waited for by the pipe's end, for up to
1 s. The next `start` is a fresh
Chromium through the same host. The host counts the browser as ended in the same hold of its stream as it writes
`exited`, so a `start` the hub sends once it has read `exited` always gets a fresh Chromium: never the dead one's
`started` (whose CDP would then be dropped), however late the waiting thread runs on a loaded machine.

**The hub goes.** EOF on fd 3 (the hub ended, or restarted: an inherited fd cannot be handed over again), or a reset
(the hub closed its end with the host's last lines unread), stops Chromium as
`stop` does, and the host exits 0, so no Chromium is left behind.

**Stderr.** Chromium's stderr lines go out as `{"ev":"stderr","line":S}`, at most one a second (the others are only in the
tail), and the last 16 KiB are kept in `D/stderr.tail` across starts.

There is no async runtime: the main thread reads the hub, and each start has a writer, a reader, a stderr reader and a
waiter thread. The main thread is the one that forks, so Chromium's death signal fires when the host ends.

Tests: `browser::host` unit tests run the host on a thread against `ratatoskr/tests/data/fake-chromium.sh`, a stand-in that
speaks the pipe and echoes every command as its reply. It records its argv, its environment and every call in its
dir, and answers `Target.attachToBrowserTarget` and `Target.detachFromTarget` as Chromium would. On `Fake.attach` it
sends a paused child target, on `Fake.crash` it dies by SIGKILL, on `Fake.stubborn` it ignores SIGTERM and the
pipe's end, and on `Fake.stray` a process in its own session keeps a copy of the pipe and writes to it once the
browser is reaped (`a_stray_copy_of_the_pipe_is_never_read_after_the_end`). `tests/browser_sandboxed.rs` (`#[ignore]`, the
VM) starts the host under a real bwrap launch with the stand-in.

## Forecasts

A forecast comes from the history of similar finished tasks, never from a model's own guess. `norn::forecast` is pure:
no store and no clock, so the same history and the same seed give the same numbers.

**The reference class** (`model::reference_class`). A task is compared with finished tasks at each level in turn, and
the first level with at least 5 observations (`MIN_CLASS`) wins:

| Level | Same | |
|---|---|---|
| `Project` | role, profile, model and project | a task with no project skips this level |
| `Profile` | role, profile and model | |
| `Role` | role | `other_model` says when some ran on another model: their tokens are carried and priced at the task's rates |
| `Any` | nothing | |
| `Prior` | | `n` is 0, and the answer says it has no history |

`other_model` compares models: another profile on the same model is the same model. A profile with no model set is
the CLI's choice, so across profiles it counts as another model.

Within a class an observation weighs `exp(-(ln b - ln b0)² / (2 · 0.7²))`, where `b` and `b0` are the two briefs'
bytes, floored at 1 KiB: a brief twice the size weighs 0.61, four times 0.14. The prior is unweighted.

**The prior** (`model::prior`) is one base task at ×⅓, ×½, ×1, ×2 and ×3: 19M cache reads, 600k cache writes, 60k input,
90k output, 40 minutes active, 60 minutes of wall time. The cache reads and the output's share (under 0.5 %) are
measured on this project's agents; the other figures are judgement. Its 2 wakes (1 cold) and 300k context are not
scaled: the first is an assumed count, the second a level a task reaches.

**Rates** (`model::usd`) are USD per million tokens, per token class. A cache write pays the 5 minute rate at a TTL of
300 s or less, else the 1 hour rate. Every token class counts towards a forecast's tokens (`Usage::total`).

**A wake** (`model::wake_usd`) costs the session's context × the cache read rate if the job ended within the TTL,
and × the write rate after it, because the whole context is written again. At Opus 5.5's rates, 300k of context costs
$0.06 within the TTL, $1.50 after a 5 minute TTL and $2.40 after an hour's. History already contains its wakes, so a
forecast shows the wake as a part of the total, never added to it.

**The simulation** (`sim::simulate`) runs the plan 2000 times (`DRAWS`). Each draw takes one whole observation per task,
by weight, so one run's tokens, time and cost stay together. Time is a list schedule of each observation's wall time:
whenever one of the slots is free it takes the ready task with the lowest `n`, as the runner does, and a task starts
once its parents have finished. So wall time shows merge bias: three parallel tasks together end later than the p50 of
any of them. Each range comes from the plan's own draws, because p90s do not add up.

**What remains** (`sim::simulate_fixed`, `forecast/get {remaining}`). Each task of a running job is a `sim::Fixed`,
with now as the origin: `Done` (its steps' first start and last end, cost by unit and tokens, from `steps::rollup` of
`JOB#N`) is the same in every draw and stays out of the totals; `Running` (a step and not finished) draws only from its
class's picks at least `elapsed` long and holds a slot for what is left of the drawn run; `Open` starts from now on the
free slots. A running task no pick is as long as draws the whole class as a whole run more, its finish widened with
the small-class floor, and the hub warns "T{n} is past every run like it". Every task still draws one number, so
all-`Open` is `simulate`'s forecast exactly. The hub adds now to every start and finish (clock times), keeps done
tasks unwidened and uncalibrated, runs the draws through `block_in_place` off the async worker, and keeps an answer
for 5 s per (job, newest step id). `forecast/plan` answers a running plan with it.

The stream is SplitMix64, and `seed_of` is FNV-1a over the inputs: both are written here so that the numbers do not move
with a library or a compiler. Quantiles are nearest-rank (`quantile`).

`price` answers a task's unit and amount for an observation, or nothing. Units are never summed. A pick with no price is
not a zero: the task's cost comes from its priced picks, and a task with none is in no unit. Run again with the same
seed and a `price` of a wake's cost, and the draws are the same, which gives the plan's wake cost.

The class's picks count into the history, and a prior's count on past its end, so `simulate` takes the history followed
by the prior. A prior serves only when the whole history is under 5 rows, because the `Any` level takes the rest.

**The small-class floor** (`sim::widen`): below 20 observations a p90 is at least 1.5 × p50, whatever the draws say, so
a class of five near-identical runs cannot print a tight range.

**Calibration** (`sim::conformal`) is split conformal scaling. Past pairs of (p90, actual), per role, profile and model,
give the actual/p90 ratios, and the factor is the ratio at rank ⌈(n+1)·0.9⌉, so it needs 9 pairs. `p90 × factor` then
covers the next run at least 9 times in 10, provided past and future runs are exchangeable, which a change of model
breaks; hence the model in the key and a recent window. Keep the p90 of each pair as it stood before calibration:
ratios against a calibrated p90 say only how the last factor did, and the factor would swing. The factor can be below
1, so the caller holds a scaled p90 at its p50 or above.

**Prices and the hub's side** (`holl::forecast`). Tokens are priced at today's rates, not at the sample's own
cost. `rates_for` takes the rates of a profile from the setting `agents.model-prices` (US dollars per million
tokens, shipped dated `2026-11-01`; a cache price left out is the input price): the row with the longest key that is a
prefix of the profile's model id; else, for a gateway profile, the provider's `:price (IN . OUT)` with every cache token
at the input rate; else the row named for the profile's CLI (`claude`, for a Claude profile with no model set). No
rate: the task is unpriced, and its cost is empty, never zero; a sample's own recorded cost serves only on the same
profile. `prices_as_of` is the oldest date of a row. The cost unit is `usd` for a gateway profile and `usd-est` for a
subscription's, which is an estimate.

`ttl_of` is the prompt cache time to live of a profile in a role: 3600 s for a Claude subscription in any role and for a
gateway Claude worker or manager (the lock asks for `LONG_CACHE_TTL`, `crates/hub/las`), 300 s for everything else. The
sweep passes it to `gather`, so a sample's cold wakes use the TTL its session had.

`for_tasks` reads the newest 5000 samples, forms each task's class, simulates on `runner::agent_slots` slots (the number
the tick starts at once) with a seed from the job key and every want's fields, widens each task by its class's size and
the plan's totals by the smallest class's, and scales a task's p90 by its class's calibration factor when it has one.
The plan's total has its own factor (a task's holds for that task alone and says nothing of a sum's p90): split
conformal over whole plans, from `sample::plan_pairs`, the job's own `forecast_made` row (its total's tokens p90 before
calibration) against what its tasks used, summed, managers apart, for `done` jobs whose every task that ran has its
sample; the latest 200, at least 9. It scales the total's p90 of tokens, time and every cost unit, and the pace's
added share, so the Autonomous rule's spend and week checks read the calibrated total; a session's forecast
(`forecast/session`) has none. `forecast_made` keeps the p90 as it stood before calibration (`for_job` returns the rows
to keep). The wake line is a
second simulation with the same seed and a price of each drawn observation's cold wakes × its context at the cache
write rate. A manager's own spend comes from the `manager` samples, per task, beside the total.

**Budget scopes** (`budget.rs`, `BudgetScope`). Keys are `kind:id`: `project:`, `spec:`, `plan:`, `run:`, `task:`,
`manager:`, `worker:`. `Plan` is the plan document (`runner::plan_id`: a graph plan's id, or `plan:` and the plan file's
path, which is its parsed entity's id), `Run` one job (`runner::run_scope`), `Task` one task by its bare reference
(`JOB#N`: `norn::write::tasks::task_key` takes off a `task:`, so `J#5` and `task:J#5` are one scope). A session keeps its
task as the caller named it (the editor's tracker says `task:…`, the runner `JOB#N`), so `agents/list` answers it
unchanged; whatever joins on it compares `task_key`, and the graph's lookups, such as the session's `works_on` link, add
the prefix back with `tasks::entity_id(task_key(…))`. The chain (`Budgets::link_up`) is worker →
task → run → plan → spec → project: the tick links a worker's whole chain when it starts it (`runner::budget_chain`
reads the plan's `derives` link for its spec; a plan with no spec, or a run with no plan, sits under the project), the
approval links the run's (`runner::link_run`), a manager links under its run, a worker it started under it.
`Budgets::rekey` moves a session's links to its new session (`agents/move`). The saved state carries a version: one
saved before the split (below 2) gave a job with no plan its own `plan:JOB` scope, which is migrated on load to the
job's `run` scope with its limits, spend, joint dollars and links; a plan file's or graph plan's scope keeps its meaning. A hit's sessions are `members` of the scope
that hit; its jobs are the `Run` scopes below it and the gateway jobs bound below it (`jobs_under`), so a spec's or a
plan's limit pauses every run under it, one card each. The saved state carries `version` 2; a state saved before (when
`plan:` was one job) drops its `plan` scopes on load, with one log line.

**The week's pace** (`Forecast.pace`, one `PaceEffect` for each subscription meter a task of the plan runs on). A
meter's readings are kept in a thinned history (`Budgets::history`): one for each quarter hour, none older than 8 days,
at most 768 a provider, saved with the budgets in `decisions.db` (the `meters` field of the `budget` row; a row saved
before has none) and replayed when the hub starts, so a restart keeps the pace. `pace/get`'s rate still reads only the
last 24 hours. A fall in the meter is a reset, a new segment: only rises count (`budget::rise_total`).
`share_per_usd` is the rises over the `usd-est` that the provider's steps booked since the first kept reading; the
account's meter includes use outside drgnx, so it is an estimate, high if anything. The plan's `added_share` is the
plan's own `usd-est` draws on that provider (a second simulation with the same seed) times that ratio. `runs_out_p90`
is true when the used share, the plan's p90 share and what the current rate adds before the reset reach 1; the
forecast then warns, and the Autonomous preset's auto-start waits. `window` is `week` when the reset is more than a
day off, else `short` ("this window"). No spend or no rise: no `added_share`, and the view says "no pace yet".

| Method | Class | Answer |
|---|---|---|
| `forecast/get` | user | the forecast of a job, from its data as proposed |
| `forecast/session` | user | one more run like a session: one task of its role and profile, nothing recorded |
| `forecast/accuracy` | user | per role and profile, the share of finished tasks that took no more than their p90, and the median of actual over p50 |

End to end, on mocks: `system/a-forecast-before-dispatch` proposes a plan on a subscription Claude mock and a gateway
profile with a provider price, checks the card's range and the prior's basis before any worker exists, runs it to the
end, and checks that each task's and the plan's rollup equal the step table summed in SQL, that the plan's `usd-est`
equals what `budget/get` booked, that the gateway task's `usd` equals its spend rows, that `forecast/accuracy` has a
row per role, and that the next proposal's implement task is forecast from its class of five. The rows wait on a
condition with a deadline (`poll`), never a quiet period. `system/say-it-survives-a-restart` keeps a Say proposal,
its card and its forecast across a second hub on the same root, where `say/revise` on the old planning session says
the planning stopped. `system/mixed-providers-lease-clash-review-spend` checks cost per session, task and plan.

## Say it

One prompt becomes a proposed plan (`say.rs`). `say/start {text, repo, project?, profile?}` starts a planning session:
a chat on `profile`, else the `say` route's first profile, which is the first `implement` route's when `say` has none
(`runner::route`). It runs in a scratch folder of its own (no `cwd`: `spawn_plain`), with no repository, no task and
no graph, so repository and graph text, the injection surface, never reach the session that shapes the plan. Its
first prompt (origin `hub`) is the fixed instructions with the one block form, a digest of the profiles a task may
name (those a job may run on), each role's route, the roles and the project's id (`say::digest`: settings only), and
the user's words.

The session's turn ends at the shell's `PromptDone` handling (`einherjar/src/session.rs`, where the last message is already
read for `drgnx-report`): when its id is a planning session's (one set lookup), `(sid, message)` goes to `say::run`.
A message with no `drgnx-proposal` block is a question: `say-message {id, text}` carries it to the editor. A block
ends at the first line that is only "```" (a JSON string holds no raw line break, so a fenced command inside a task's
body is never that line), and is parsed with every unknown key refused (`grants`, `approved`, `auto`, `repo` and the like: the format has `title`,
`tasks` of `{n, title, role, profile?, deps, body}`, `budget` and `gate` only), and more than one block is refused.
`say::check` then refuses, all at once: no title, no tasks or more than 32, a role other than `implement`, `test`,
`docs`, `review` and `review-long`, a profile the settings do not have or a job may not run on
(`runner::review::profile_refusal`), a body over 16 KiB, a dependency that is not there or goes round
(`plan::check`), and a budget that is not a positive amount in `usd` or `usd-est`. A block that does not hold is
answered with the reasons, twice at most; the third is `say-failed {id, why}` and the session is stopped. A block
that holds is written as a graph plan as the user would (`plans/write`: each task's `role`, `profile` and `body`)
and proposed with the repository `say/start` named, the smallest dollar budget of the block and its gate
(`runner::propose_graph`): the job is `proposed` with its proposal card, whose title is the hub's (`card_title`),
never the block's, and `say-proposal {id, job, started}` names it (`started`: the Autonomous preset started it at
once, so nothing waits for an OK and the editor says so). The planning session's own use is the job's
`data.planning` (`tokens`, `usd_est`, `usd`: numbers only), shown and not budgeted.

A Say proposal waits for the user's OK (`job/approve`, a user-class method: an agent's connection is refused, and
no word of the user's prompt or of the block is read for an OK) unless the Autonomous rule holds
(`say::rule`, called from `runner::propose_job` before the job is written). All of these must hold, read with the
manager's column (`MatrixGate::dry`, the project's and the plan's layers applied); the first that fails is why it
waits, kept in the job's `data.waits`:

1. the active preset is Autonomous (time presets and the away flag applied);
2. `agents.start` with the number of tasks is Allow (Autonomous: up to 8);
3. `spend` with the plan's p90 in `usd` plus its p90 in `usd-est`, the estimate counted as dollars, is Allow
   (Autonomous: up to $150);
4. nothing is unpriced;
5. no meter would run out at the plan's p90 before it resets (`runs_out_p90`), whatever its `window`: Claude's one
   meter blends the week with its 5 h window, the week's last day reads as `short`, and a meter with no reset known
   is `short` too, so every window is checked and the reason names the one that would run out; and every
   subscription a task runs on (a profile with no API key) has a pace with the plan's share known: a subscription
   with no meter reading yet never starts alone.

When it holds, the job is approved as the user's preset decided (`approve_job`, no proposal card) and a decision
records it: kind `build`, author `user`, reason "started by the Autonomous preset within its cells".

The order of one planning session is a pure core (`say::SayCore`, every order tested with skuld): at most one prompt
is in flight; a revision (`say/revise {id, text}`) that comes while a prompt, a check or a proposal is under way
waits for it and replaces what it would have done; a revision of a standing proposal withdraws it first and prompts
again only when it was withdrawn (or the user had rejected it). The withdrawal and `job/approve` each decide in their
own store write whether the job is still `proposed` (`norn::write::jobs::withdraw_proposal`, `approve_proposal`), and
the store's writes are one at a time, so of the two exactly one holds: an approval that lands between a status read
and the withdrawal runs on, never stopped (every order tested). `job/stop` (the editor's and the card's reject)
decides in its write the same way (`stop_job`): a proposal is withdrawn and marked never approved, any other job is
stopped unmarked, so an approval that landed first can still be resumed. It answers only once the job's work in
flight ended (`Runs::settled`: a start still writing its task's tree, a merge, each clearing its own busy mark), so
nothing of the job writes after the answer, and an agent such a start made is ended with the rest; the budget pause (`pause_running`) and
`job/resume` (`resume_job`) read the status in their own write too (every order tested). A say has at
most one live job: when its proposal starts (the Autonomous preset at once, or the user's `job/approve`, which the
withdrawal finds), the planning is done: the session is stopped and forgotten, the latest 64 such sessions remember
their job, `say/revise` on one answers `invalid` "JOB has started: stop it, then say it again", and a revision that
was waiting is answered `say-failed` with that reason. A revision never stops a running job. The job's start is
recorded before `say-proposal` goes out, so a revision the event prompts is refused at once. `agents/stop` or
`agents/kill` of a planning session stops its planning: nothing
more is prompted or proposed, and a proposal of it still proposed is stopped. `say/end {id}` stops the session and
forgets it; its proposal is a job and stays. Say's state is memory only: after a restart `say/revise` answers "the
planning stopped: say it again", and a proposal it made stays a job with its card.

| Method | Class | Answer |
|---|---|---|
| `say/start` | user | the planning session's id |
| `say/revise` | user | true (refused for a planning session the hub no longer holds, or whose job has started) |
| `say/end` | user | true, or false for a session that is not a planning session |

Events: `say-proposal {id, job, started}`, `say-message {id, text}` (agent-written), `say-failed {id, why}`.

## The artifacts (`runners::artifact`) and the job pack (`runners::jobpack`)

The artifacts are `runners::artifact`'s ("Runners: artifact placement"): one `artifact` row per `(project, key,
variant)` and one `artifact_copy` row per machine. The key is a pure content hash (also CI's image tag), so the project
is part of the identity, as on the runner (`<project>@<variant>@<kind>@<key>`): a consumer uses only its own project's
artifact. A consumer's entry makes the rows of the artifacts it uses (`Queue::ensure_rows`) and nothing else: the
builds and copies start when placement holds the consumer on a machine.

- **Variants**: a gate consumer takes only a gate's build; an author consumer either, the gate's first
  (`forseti::artifact::serving`); a `fetch` and an `image` are `any`. A build job takes its consumer's role and project, always (the
  runner files the artifact under the build's project and variant).
- **A build that fails** makes its copy `gone` (build failed) and the consumers held for it are let go to end so; a
  build the hub lost at a restart ends with it (the store's restart story). A build job's id is fixed per `(project,
  key, variant, machine)` (`art<key12><variant><machine><project>`, `queue::artifact_build_id`): entering it again clears
  its old end, so the rebuild's end is the one that counts.
- **A build that ended red is not built again for the same tree.** An artifact's key does not hold every file that its
  build may read, so the job keeps its red ends by the inputs it ran on (`Job::red_ends`: one for each tree, at most
  `RED_ENDS`, in the job's own row). A consumer with the same inputs is refused there with the build's job and its last
  error; one from another tree starts the build again.
- **Where a container job runs** is placement's decision alone (`Queue::no_podman_here`): a job whose
  `derived.container` is set (exec sets it from the request's container) never takes this machine without podman
  (`set_local_podman`, from exec's hooks at open); it goes to a runner (a proven one ran its canary in podman), or, when
  none can take it, ends with `drgnx doctor` as the user's step. A user's server, never placed, is refused by the same
  rule. Exec reads its podman path without a decision of its own. A stage's `machine` (`PackJob::pinned`) is its
  placement's machine.
- **Where a build runs.** A `command` artifact is built on a runner only. An `image` one is built on this machine too
  (`exec`'s `build_image`, through `sleipnir::artifact::image::job_argv`, the builder `sleipnir serve` uses) when podman
  is here and, for a build from the tree, `Queue::build_net_refusal` lets it: this machine's own grant (`runner feature
  local build-net on --project P`, kept in this machine's registry record), or the project's one consent for every `mine`
  machine (`jobs allow P build-net mine`, the `build-net` allow class; placement spec decision 2). A runner is read the
  same way (its `runner feature NAME` grant, or the consent when it is `mine`), and its probe's `build-net-off` (its
  `runner.conf`) refuses it whatever is granted. Otherwise the build waits naming the command, or goes to a runner. A
  pull (a base image by digest, `check::bases`, or a registry's image) is made only where the project's `image` list
  allows its digest (`Unreach::NoAllow`).
  The build job carries its consumer's tree and project. Its dnf cache and image ID are in `<state>/hub/artifacts/<key>/`.
- **An artifact stays where it was made** (none moves between machines): a stage that uses one made on a runner never
  runs here, and one made here never leaves. A stage bound so goes to that runner whatever its class (a light stage
  too: `Queue::bound_to`, `send` Heavy taken as All), and ends at once as infra when that runner is gone (`nowhere`).
  Here, a stage whose toolchain is an image artifact runs in that image (`ContainerJob::artifact`: by ID, only with the
  key's label; a pulled one by its digest), with the worktree as its only mount, under its own layer ("Runners: the tree
  a stage writes").
- **The image of a stage by digest.** The job's spec holds the digest only (`derived.toolchain`), so the plan gives the
  references (`Planned::images`, digest to `NAME@sha256:…`, for the stage and the builds of its artifacts) and the queue
  keeps them beside the job (`Placement::images`; a build gets its consumer's). `Placement::image_of` picks the image of
  each start: the one of `JobSpec::image_digest`, else `runners.image`. `allowed::not_allowed` holds a job whose digest its
  project's `image` list lacks, except where it is the user's own `runners.image`. A stage with no toolchain takes the
  digest of `runners.image` as its toolchain's identity (`check::toolchain_of`), so its key names what ran; with a tag
  only it has no identity and no units, and records nothing. The key of an artifact on a digest toolchain says `image
  sha256:…`: the artifacts that a hub up to 0.1.0 built in `runners.image` lie under the plain digest and are not used.
- **A restart** brings back an artifact build the queue made though it has no job folder (`exec::restorable`: no end,
  and a folder or a `derived.build`); without it the build's row and its stages' rows stayed queued for ever.
- **Only the user can place it**: refused here (`local_refusal`) and by every runner for a reason only the user ends
  (`lasting`: trust, the OS, a feature, a bench, a login, the send mode, the matrix), or with no runner, a job ends at
  once (`nowhere`), naming each machine with the command that ends its refusal (`runners_say`: a bench with `runner
  unbench NAME`). An image not on the project's allow-list is the exception: it waits with its card, and answering the
  card places it. A runner unreachable or never heard from (no features known yet) keeps it waiting, and
  the wait names every machine (`runner_refusals`), never only this one.
- **`exec/stop` of a job the queue made** (an artifact's build, no folder yet) takes it out of the queue
  (`Queue::remove`) and answers a `stopped` row; the stages waiting on it end at the next tick.
- **Images** (`runners::images`): the registry is asked for this tree's tag only, once per tag (`TagDigests`); a digest
  means a pull by digest, none means the runner builds. The older image under another tag is never offered.
- **Allow-lists** (`runners::allow`, `jobs/allow`): per project and class (`image`, `tool`, `host`, `fetch`), in
  `runtime.db`'s `kv` as `allow/<project>/<class>`. An `image` entry is an index or a platform digest (an index allows
  the platforms it lists), or `any` (`forseti::ANY_IMAGE`, every image of the project, read by the hub and the runner in
  `forseti::image_allowed`). A job that pulls a digest its project has not allowed waits `NotAllowed` with the command that
  allows it. The offer of a pull carries the list as it is then, because the runner checks it again. Only the user's connection may call `jobs/allow`; an agent is refused, `host` included. `ptrace` is a runner
  feature like `sandbox`: `runners/feature` refuses it on a `shared` or `my-cloud` runner, and the queue offers it only
  on a `mine` one that has it enabled for the job's project.
- **The pack** (`jobpack::discover`): an author's run reads `.drgnx/jobs.toml` from the frozen tree, a gate from the
  base commit; then the overlay. A job from the overlay (`Placement::pack_overlay`) is held off every runner that is not
  `mine`: "its overlay stays on your own runners". `jobpack::key_inputs` assembles an entry's key inputs.

## Runners: the tree a stage writes (`jord::linux::overlay`)

A stage's tree is the frozen tree, shared read-only by the stages of one slot key, and real projects write all over it:
cargo makes `Cargo.lock`, pytest and gotestsum write `junit.xml` at the top, pnpm links `node_modules` into every
workspace package, a lint runs `cmake -B build-lint`. So every container stage attempt gets a private writable layer
over its tree: the runner's own `volatile` overlay (sleipnir.md, "The job's own mounts"), the slot as the lower layer
and U, W in
the attempt's folder on the runner's disk (`tree.upper`, `tree.work`; here, in the job's folder). A local container
stage gets the same over the worktree, so a run never changes the tree whose key it ran on.

- **Writes stay in the attempt.** They never reach the frozen tree, another stage or the cache keys: a job's identity
  is still the tree's hash and the command. The layer is removed when the attempt is judged (job-exec on a runner,
  `exec::finish` here); `writes_tree` (a private copy written in place, its changes returned) is unchanged. A runner
  whose file system mounts no overlay gives the attempt a private copy in place of the layer (sleipnir.md, "A stage's own
  layer").
- **Declared outputs** (the preset's `[outputs.*]`: `target`, `node_modules`, `build`) ride in `Derived::outputs`
  (`check::plan_stage`, from the stage's preset; `outputs-pool = false` sets `unpooled`). A runner gives each one a
  folder (over the result that the job starts from, sleipnir.md "The results of builds") and mounts it inside the layer at its path under the stage's folder
  (`/work/DIR/target`, `overlay::output_inside`), where the tool writes it by default whatever its point; `{out:NAME}`
  names the same place. So the build stage's `build/` is the next stage's.
- **The report** (the preset's `[results] report`, `Derived::report`) is read where the stage wrote it: the upper
  folder, or the output folder it is under. A report the preset names that the stage did not write is said in the log,
  naming the file, and makes its pass red when the stage must show rows (`Expect::min_ran`); every stage of a preset
  carries the report, and a build or a lint never writes it, so otherwise the exit decides.
- **Disk.** The layer is under the attempt folder, so the disk watch counts it; past the job's `disk_gib` the job stops
  as `infra: disk` whatever the free space.

## Runners: checks (`runners::check`, `checks`, `frozen`; `exec::check`; `jobs_cli`)

`jobs/check` turns a project file's stages into jobs of the queue. It is the one door for what `drgnx-check.sh` did by
hand; `drgnx job` (plan jobs) is another thing than `drgnx jobs` (runner jobs).

- **One freeze per tree.** The handler freezes the worktree once (`sync::freeze`, plus the pack overlay's files,
  `sync::freeze_pack_overlay`) and keeps it in `Inner.frozen` under the check's id; `submit_of` hands that freeze to every
  job of the check instead of freezing again, and the `runners/check-ended` callback drops it. The project file, the
  artifact inputs and the key listing are read from the freeze (`runners::frozen::FrozenFiles`: the commit's files with
  the overlay's laid over them, the overlay's bytes from the blob store), so an edit made after the submit reaches
  neither the graph nor the job a runner syncs (`an_edit_after_submit_never_reaches_the_job`).
- **A stage that reads another's writes is refused** (`check::conflicts`, after `check::graph`). A stage's `writes` come
  back to the worktree, never to the check's freeze, so a stage of the same check that reads one of those files (its
  `Planned.inputs` globs match a file of the listing; no `inputs`: every file) would read the old file, `needs` or not.
  The handler then opens the check's record with no stages and `CheckRec.refused` (`runstav::methods::runners::Refusal`,
  `reads-a-write {reader, writer, path}`); the job store ends it in the transaction that opens it (`CheckEnded.refused`,
  verdict fail). The answer is `invalid-params` (the wire has no refusal kind) with `data` `CheckRefusedData {check,
  refused}`. A gate holds no writing stage, so only an author's check meets it.
- **The listing** (`FrozenFiles::files`, `forseti::passkey::TreeFile`): each file with its path, its git mode and its blob
  id. It holds the commit's files, the overlay's laid over them, then the declared extras: the files a runner's slot holds
  after it syncs the same inputs (`the_listing_equals_the_slot_with_extras_and_overlay` proves it with real git). The mode
  is in no declared key (`declared_keys_ignore_the_mode`); a recording's manifest (recorded keys) holds it.
  `FrozenFiles::listing` is the `(path, blob id)` view of the same rows, for artifact globs. A stored listing of the old
  format (`[path, blob]` rows) decodes with no mode: no manifest is made from it. `JobSpec.derived.listing_digest` is the
  digest of the listing (`passkey::listing_digest`) that a traced stage's runner compares with its slot's.
- **Traced stages** (`check::packjob::trace_spec`; off until after v1: the pack reader refuses the stage,
  `vordr::jobs`, `trace.rs`, and a runner refuses a job that an older hub queued): a stage with `trace = true` (and no `timing` lane) gets
  `JobSpec.derived.trace` (the facts it names and its preset's `[trace]` tables, `forseti::recorded::TraceSpec`) and
  `derived.listing_digest`. The stage's `run` words that name tree files are in every unit key (`unitcache::key_cfg`,
  `extra_files`). `StageId.recorded` (the facts the stage names; none: declared keys) is in `StageId::digest`, so a stage
  that changes `trace` is another stage and the two kinds of record never mix. `StageId::fixed_part(facts)` is the one
  hash of what a traced stage adds to a recorded key besides files: its entry hash, platform, architecture, toolchain,
  artifact keys and the values of the facts it names (a fact the machine did not say differs from one it said empty). The
  lookup before a job and the record after it both call it.
- **The key facts of a runner** (`Remote.key_facts`, `Queue::key_facts_of`): the runner sends `Facts.key_facts`
  (`kernel`, `cpu`, `memory`, `gpu`, in the text of the recording) in each `probe-result`. The `probe-result` handler is
  the one writer: it replaces the value whole, and a probe with no facts, or with none read, makes it unknown (`None`).
  `key_facts_of(arch)` gives each distinct value of the user's own (`mine`) runners of that architecture once, sorted;
  a shared runner's facts never count.
- **Recordings** (recorded keys; `runners::job::recorded`, `passes::record`). A traced stage's result holds
  `recorded` (`forseti::recorded::Recorded`). The manifest is the pass record of a traced stage: no `job_unit_pass` row
  is written for it, and a declared pass is never read for it. The end of its job writes, in the one transaction that
  ends it: `job_unit_manifest(stage, unit, fixed, job, at, tests, body)` (the entries of a unit that passed with a
  complete, trusted recording, taken at the facts of the lookup; the newest `jobs.manifests-per-key` of one
  `(stage, unit, fixed)` stay, the older rows go in the same transaction),
  `job_unit_reads(job, stage, unit, body)` (a `UnitReport` for each passed unit: recorded or its losses, its entry count,
  its aborted calls; the row of the empty unit is the stage's own: outcome, calls by kind, answer-time histogram) and
  `job_compile_verdict(hash, digest, verdict, job, at)` (the audit of each compile unit that ran; a unit whose compile did
  not run takes the stored trusted verdict at its `(hash, digest)`). The tables go with their job. The queue's owner
  thread never reads the recording (it is tree-sized: its read held the owner about 1.4 s at each clippy or build end):
  `evidence_of` moves `recorded` out of the result unread (`RecordedInput.raw`) and reads only its `facts`; the job
  store's thread reads the rest in the transaction that ends the job, and a recording that does not read gives the
  stage row `bad-recording` there. The job's result, as the job layer gets it, has no `recorded`.
- **The lookup** (`queue::frames::units_listed`, `unitcache::answer_at`, `passes::manifest_hit_in`). When a runner lists
  the units of a traced stage, the hub takes the key facts of that runner (`Remote.key_facts`) and the key of every unit
  is `StageId::fixed_part(facts)`. A unit is left out of the command when a manifest of `(stage digest, unit, fixed)`
  holds in the job's tree: the SQL reads at most `jobs.manifests-per-key` rows, newest first, and the tree is indexed
  once for the answer (`TreeIndex`). With no key facts known there is no lookup (every unit runs); the plan keeps the
  lookup's fixed part (`Listed.fixed`, in the job's store row, so a restart keeps it), and the end records only when the
  facts the job measured give that same fixed part. If they differ (`LossReason::FactsChanged`), nothing is recorded and
  the hub sends that runner one `probe` (`Queue::reprobe`); the mismatch is the event, no timer. `jobs/green` and reuse
  take a traced stage's manifests under the facts of any of the user's own runners of the architecture
  (`passes::green_in`, `reuse_in`); with none known, the stage's units are missing and `jobs/green` says so (`no_facts`).
  `jobs/check-state` gives each stage row `warnings` (`recorded::no_record_line`), and `jobs/reads` the rows of a job.
  The fixed part leaves out the lock files and the stage's env words: its entry hash holds the env, and a manifest holds
  each lock file the unit read.
- **The graph** (`check::graph`, pure): `expand` turns the words (`STAGE`, `STAGE=ROWS`, a pipeline) into stages, each
  after its `needs`, once each; every stage becomes a `Planned` job with its argv (`{rows}` kept as one item only when
  rows are selected, through the stage's dialect), its toolchain's identity, the artifacts it uses (key and build spec)
  and the fields its entry declares (`check::apply` puts them into the scheduler's `JobSpec`). `JobSpec.role` is `Gate`
  only for a gate submission (`--role gate`, refused to an agent's session); a `--fresh` run and a timing run have no
  identity.
- **Identity** (`check::identity`): the stage, selector, cell, the frozen tree's key, the artifact keys, the environment
  stamp (`exec::env_stamp` and the platform: the toolchain identity), the toolchain and the contention flags. A job
  whose identity (and role) is one in flight **joins** it (`Checks::join`; the answer says `joined job J (started by WHO
  at T UTC)`); an author's job whose identity passed in the last day **reuses** that pass (`Checks::reuse`, the
  `cachekey` rules: never a gate's, a fresh or a timing job, a red, or a pass the job's `expect` no longer accepts).
  Passes are in memory; the records that survive a restart are the gate's (Task 28).
- **Ends.** `St::ended` is the one hook: it records an author's pass or red under the job's identity and gives every open
  check the job's end. A check ends once, when every stage has an end; `Queue::take_check_ends` tells the callbacks
  (`Queue::on_check_ended`; the event `runners/check-ended` to the editors) at the next tick or `jobs/check-state`.
  The check's verdict is the worst stage (infra over fail over stopped over pass).
- **Health checks end with an event.** A runner's health check, once judged, tells the users' connections
  `runners/health-ended` (`name`, `verdict` pass, unknown or fail, `reason`). `drgnx update` waits on it for the
  canary's verdict of each upgraded runner, with one deadline (the check's own limit).
- **The views.** `jobs/status` (the live jobs and each machine: free memory, reservations, pressure, the island's
  holder, disk classes), `jobs/why` (the wait chain: each step's `needs` that is still in the queue; then `lines`, the
  job's own lines from `Queue::wait_lines`: waits, sizing, lends and phase times, also of an ended job), `jobs/history`
  (the runs of a stage by machine), `jobs/artifacts`, `jobs/pin` (the user's pin on an artifact key, kept through the
  disk guard; an agent may only list), `jobs/retire` (a worktree's pins go). `jobs/check`, `check-state`, `status`,
  `why`, `history`, `artifacts` and `pin` are for the user's and an agent's connections (an agent sees only its own jobs
  in `status`); `jobs/retire` is the user's.
- **The stamp** (`kvedja::stamp`): the commit, the build id and the checkout of a binary are not compiled in (a compiled-in
  commit recompiled `kvedja` and `ratatoskr` at every commit, so no release folder or compiler cache could be reused).
  `static STAMP` is a marker and three fixed fields; `version --stamp SRC --out DST …` writes a copy of SRC with them.
  - The patch refuses (exit 1, nothing written) unless the marker occurs exactly once, the block is whole and each value
    fits its field. The marker is two halves that are compared one after the other, so only `STAMP` holds it.
  - The install stage stamps before the manifest's sha256s and before any signing step (a macOS signature then covers
    the stamp). The file in the build folder is never changed.
  - A program may hold at most 1 GiB (`PROGRAM_MAX`), four times the limit of a text file.
  - Unstamped: commit `unknown`, no stamped build id (the compile-time one stands).
- **`summary.txt`** (`jobs check --wait`): one `STAGE rc=N` line per stage, `rc=no-result` for a stage that never
  reported (infra or stopped), never a red code; exit 0 passed, 1 a red, 75 no result. After them come the `warnings` of
  each `StageState` (`job::check::said_in`: a failed listing, a filter that matched no test, no pass record; then
  `job::passes::counted_in`: the tests that ran, those in the records of the other units, the empty units), then the **phase
  rows** (`phase WHO NAME start=EPOCH secs=S.S`, `kvedja::jobs_cli::phase_lines`).
  - One row type, `forseti::phase_row::PhaseRow`; the writers' names are `phase_row::name`, a closed list for writers
    only. On every wire the name is an open string, so an older client reads a newer runner's row and shows it.
  - **Hub phases are a view of `job_event`** (the one record of each phase change): `leidangr::runners::job::phase_rows`
    makes one row for each run of steps in the same phase. Nothing is kept a second time.
  - **Runner phases** are measured with `stund::Lap` (the installed clock; a test moves it with `Manual`). `serve` notes
    `checkout`, `outputs-borrow` (with `outputs-probe`, the part of it that tries a real clone and a real mount on the
    pool's file system) and `launch` in the attempt's `phases.json` (`sleipnir::jobs::phases`); job-exec adds
    `setup`, `command` and `results-write` and puts all of them in `result.json` as `phases`. The hub keeps them in the
    job's `End` (`End::phases`, as `cache` is kept) and shows them in `jobs why` and in the `phases` lines of
    `StageState` (`jobs/check-state`).
  - `drgnx update` keeps its own rows (`kvedja::update::phases`) and prints them and adds them to its `--json` report.
  - Gaps, on purpose: the container's start is part of `command`; the output release comes after `result.json`; the time
    of an artifact build is the time of the artifact's own job.
- **The setting `runners.jobs-overlay`** names the folder whose `jobs.toml` is added to the project file and whose
  files are frozen beside the overlay (a job that reads them runs only on `mine` runners).

## Runners: net identity and fetch trees (pack fetch)

- A pack entry with `hosts` has an identity, `net_hash`. `runners/netid.rs` is the only maker of it (`netid::net_hash`): the entry
  hash of the resolved entry, then `+PATH=BLOB` for each script that the entry runs (`netid::scripts_of`, one function with its
  rules), BLOB the git blob id from the tree's listing. `Derived` holds `hosts`, `net_hash`, `net_base` and `fetch`.
- `netid::net_of` makes both for a job. `net_hash` is over the files that the job gets: the frozen tree's, and for a gate's fetch the
  base's `config` files. `net_base` is the base pack's entry over the base's files (`Found.base_net`, from
  `discover(Role::Gate, ..)` and `Source::base_files`), for a gate and for an author. So a gate of a branch with a changed script
  differs from its base and asks. Nothing is read from the live folder.
- The queue waits on `NAME@HASH` only when `net_hash` is set and differs from `net_base` (`queue::net_wait`). `netid::value` makes
  that value: `NAME@` and the entry hash with no script; else the SHA-256 of the whole identity and 8-digit marks (the entry's, then one
  for each script), at most 256 bytes. The whole hash decides; `netid::says` compares the marks with the last permission, to name what is new.
- A fetch build gets inputs from `Frozen::for_fetch` and its own `net_hosts`. `sync::fetch_manifest` builds the
  manifest. `keep_fetches` stores the empty blobs and input keys.
- `TreeFacts` carries `base_listing`, `base_files` and `now`. The refresh period is `forseti::period_index(r, now)`.
- `exec::net::hosts_for` gives the proxy hosts of a submit. `Frame::Start.net` carries the project's net entries
  to the runner.
