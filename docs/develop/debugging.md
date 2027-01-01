# Graphical debugging: the internals

drgnx's debugger is a client of the Debug Adapter Protocol (DAP): the hub owns each session through the `vor` crate,
and a client draws the gutter, the toolbar and the views. This page is for contributors; it grows with the feature.

## Debug information of drgnx's own builds

A dev or test build of the workspace gives its own crates line tables only (`[profile.dev] debug = "line-tables-only"`
in `Cargo.toml`) and the dependencies none. A panic prints its file and line, and a backtrace names each function, file
and line, but a debugger sees no variables, types or inlined frames. To step through drgnx's own code with variables, build
with full debug information for that session: `CARGO_PROFILE_DEV_DEBUG=full cargo build` (the variable wins over the
table). For a dependency, add a local, uncommitted `[profile.dev.package.NAME] debug = true` too (docs/develop/ci.md, "The
dev profile"). Each change of the setting rebuilds the crates it covers once.

## vor: the DAP client

`crates/hub/vor/` (Vör) speaks DAP to one adapter over stdio or TCP, on tokio. It knows nothing of drgnx.

- **Framing** (`vor::codec::DapCodec`): `Content-Length: N` headers, then N bytes of JSON. Other headers are skipped
  and the header name is matched in any case. A header block over 8 KiB, a missing or malformed length, or a body
  over 256 MiB breaks the stream (the connection ends); a body that is not a DAP message (bad JSON, not UTF-8) is
  reported as `Incoming::Bad` and the stream goes on.
- **Correlation** (`vor::Client`): `request(command, arguments)` returns a `Pending` future answered by the
  response with the same `request_seq`, in any order. A `success: false` answer is `Error::Failed` with the
  adapter's message. Dropping a `Pending` forgets the request, so a late answer is ignored; `cancel(seq)` asks the
  adapter to stop it (only when it has `supportsCancelRequest`). Callers put their own deadline around the future.
- **What the adapter sends on its own** arrives in order on the stream `Client::new` returns: events and reverse
  requests (`runInTerminal`, `startDebugging`). A `ReverseRequest` is answered with `ok(body)` or `err(message)`;
  dropped unanswered, it is refused (`not handled`), so an adapter never waits forever.
- **The end:** when the adapter exits or the stream breaks, every waiting request gets `Error::Closed` once, with
  the same reason, the stream ends, and later requests fail at once with that reason.
- **Transports:** `Client::stdio(&mut child)`, `Client::tcp(stream)`, and `Client::connect_tcp(addr, within)`, which
  tries a port the hub picked every 50 ms until the adapter opens it (adapters such as delve and js-debug listen a
  moment after they start).
- **Types** (`vor::types`): generated from the protocol's JSON schema, vendored at `schema/debugAdapterProtocol.json`
  (`schema/README.md` gives its revision and terms). Each request has a marker type in `types::requests` (`Request`:
  `COMMAND`, `Arguments`, `Body`) used with `Client::send`, and each event one in `types::events` (`Event`), read with
  `vor::event_body`. Every struct keeps the fields it does not know in `extra`, so an adapter's own fields pass
  through. String enums are `String` with the known values as constants (`…Values`), since adapters send others.
  To refresh: replace the schema, then from `runtime/` run
  `cargo run -p vor --example gen_types -- crates/vor/schema/debugAdapterProtocol.json > crates/vor/src/types.rs`
  and `cargo fmt -p vor` (in a container, like every build).

Dropping every handle (the `Client`s and unanswered reverse requests) closes the adapter's input, so a stdio adapter
reads its end.

### The mock adapter

`vor::mock` (feature `mock`) plays a script against a client: expected requests (in order, or a set in any order)
with canned answers, events, reverse requests whose answers it checks, and the adapter's death. It fails on any request
it did not expect, a request after the script's end, or a client that leaves early, and `Mock::finish` names what it
expected and what came, with a log of every request and its arguments. The steps are JSON (the module's doc lists
them); the `vor-mock SCRIPT.json` binary (built with the feature) plays one on stdio for ERT, and so does a test-hooks
hub's `drgnx debug-mock SCRIPT.json`, which the `debug/*` conformance rows name as their adapter (`$HUB_BIN`).

```json
[{"expect": "initialize", "ok": {"supportsTerminateRequest": true}},
 {"expect": "launch", "defer": true},
 {"event": "initialized"},
 {"expect": "configurationDone"},
 {"answer": "launch"},
 {"any": [{"expect": "variables", "args": {"variablesReference": 1}},
          {"expect": "variables", "args": {"variablesReference": 2}}]},
 {"expect": "terminate", "silent": true},
 {"die": true}]
```

Its tests (`crates/vor/tests/client.rs`) drive the client against a hand-written adapter on an in-memory pipe and one
TCP socket, and the mock's own (`tests/mock.rs`); the waits use tokio's paused clock.

## Sessions in the hub

`crates/hub/skyggna/src/session.rs` runs one session as one task that owns the adapter's connection and its
process; the hub holds a `Handle` and reads `Update`s in order. Its waits read the hub's clock.

- **Launch** (spec §3.3 step 4): `initialize` (drgnx declares paging, types, `runInTerminal`, `startDebugging`,
  progress, `invalidated`, ANSI styling), then `launch` / `attach` without waiting for the answer. On `initialized`:
  `setBreakpoints` for each source, `setExceptionBreakpoints` when the adapter has filters, `configurationDone` when it
  has the request. The launch answer may come before or after; a failed launch ends the session with its message.
  Whatever the adapter sends before the `initialize` answer is kept and handled after it: js-debug sends `initialized`
  right behind its answer, and on a loaded machine the event can be read first (dropped, the session never
  configured and js-debug never answered the attach).
- **Stops and epochs:** each `stopped` opens a new epoch and fetches `threads`, `stackTrace` (20 frames;
  `more_frames` fetches the next 20 while `totalFrames` says there are more), `scopes` of the top frame and the first
  page of `variables` of every scope that is not `expensive`, published as one `Stop`. `variables(epoch, reference)`
  refuses a reference from an older epoch, so it never reaches the adapter. `invalidated` fetches its areas again in
  the same epoch; `Select` fetches another frame's scopes.
- **Stop sequence:** a launch session sends `terminate` (with `supportsTerminateRequest`) and waits 2 s for
  `terminated`; then `disconnect {terminateDebuggee}` with 2 s for the answer and the process's exit; then SIGTERM to
  the adapter's process group, 1 s, SIGKILL. An attach session starts at `disconnect {terminateDebuggee: false}`. The
  process is always waited for (an adapter that died gets 2 s, then the same signals).
- **Restart:** `restart` with the launch arguments when the adapter has it; otherwise the session stops and ends with
  `restart: Some(null)`, and the hub starts it again. `terminated {restart: V}` ends it with `restart: Some(V)`, which
  the next start passes back as `__restart`.
- **Reverse requests** go up as `Update::RunInTerminal` (answered with the terminal's pid) and
  `Update::StartDebugging`; unanswered they are refused.
- **The end** (`Update::Ended`) comes once: after a stop, `terminated`, `exited` (with its code), the adapter's death,
  or the last handle dropped. Controls queued behind it are told the session has ended.

The hub's sessions (`debug::Debug`, in `debug/mod.rs`) start each through a `Launcher` (the adapter started on stdio
or on a port, or a `debugServer` connected to) and route its updates:

- `debug-state` to every editor whenever a session starts, runs, stops or ends: `{sessions: [{id, name, parent, root,
  state, reason, caps, attach}]}` (`attach`: an attach session, whose toolbar shows Disconnect); `debug-ended` once per session, with its reason and exit code.
- `debug-frame` on a stop: the selected frame's `path` (or `ref` for a `sourceReference`), `line`, `col`, `top`,
  `reason`, its `name` and its source's `source_name`, and on an exception stop `exception`: `exceptionInfo`'s `{id,
  message, break_mode, type, trace}` (asked in the same stop when the adapter has `supportsExceptionInfoRequest`), else
  `{message}` from the stop's description. The editor that started the session gets it with `open: true` (it opens the file); the
  others get `open: false` and draw it only in windows already showing the file (spec §3.3 step 12).
- `runInTerminal` opens a drgnx terminal for the starting editor (`Terminals`), answers the program's pid and sends
  that editor `debug-terminal {session, term, view, editor}` (to every editor when the start's connection takes no
  events: `editor` says whose it is; `debug::show_terminal`).
- `startDebugging` starts a child session (`Launcher::child`: a second connection for a TCP adapter) under its parent.
  A stop or disconnect stops the children first and resolves when all have ended (a parent that ends on its own
  meanwhile, as js-debug's root session does once the program is gone, counts as stopped); the hub's end stops every
  session and refuses new ones.
- A restart without the adapter's request, or `terminated {restart}`, starts the same configuration again (with
  `__restart`).

The tests (`debug/tests.rs`, `debug/tests_registry.rs`) run each of these against the mock adapter on tokio's paused clock; the stop sequence's
waits are checked to the second.

## launch.json

`debug/launch.rs` reads `.vscode/launch.json` as JSONC (comments and trailing commas only; a syntax error gives its
line and column). The picker lists configurations by `presentation.group`, then `order`, then the file's order, and
leaves `hidden` ones out. The `linux` / `osx` / `windows` section for this system is merged over the base (objects such
as `env` key by key) and removed.

Variables come in two passes. The first (`needs`) finds what must be asked: each `${input:id}` (its `promptString` or
`pickString` declaration; a `pickString` answer must be one of its options) and `${command:pickProcess}`. The second
(`substitute`) replaces every variable in every string in one scan, so an answer or an environment value is never
read for variables again and an `args` item stays one argument. It knows all of VS Code's predefined variables
(`workspaceFolder`, `file` and its parts, `relativeFile`, `lineNumber`, `selectedText`, `execPath`, `userHome`,
`defaultBuildTask`, `workspaceFolder:NAME` …), `${env:…}` and `${config:…}`; the latter reads drgnx settings by name or
through a short table of VS Code names (`python.defaultInterpreterPath` → `debug-python-interpreter`). Paths are true
names (symlinks resolved). An unknown variable, setting or folder is an error that names it.

`compounds` are listed after the configurations as `compound:N` (by `presentation` as configurations are; source
`compound`, empty type and request). Starting one (`wire::start_compound`) resolves its `configurations` by name
(`launch::compound_members`; `{name, folder}` is read by its name, one folder here; an unknown name is an error naming
the compound), asks every member's inputs at once, runs the compound's own `preLaunchTask`, then starts each member as
`launch:I` with its own tasks, in order. A member that fails stops those started and is the start's error. The answer
carries `sessions` (all, in order) and `session` (the first). With `stopAll` (off unless set, as in VS Code) the first
member to end stops the others.

`debugServer` connects to this machine only (a port, or `localhost:N`). The fields drgnx reads itself
(`presentation`, `preLaunchTask`, `postDebugTask`, `debugServer`, `internalConsoleOptions`, `serverReadyAction`) are
not passed to the adapter; every other field is.

### Tasks (`debug/tasks.rs`)

A configuration's `preLaunchTask` names a task in the root's `.vscode/tasks.json`, read as JSONC like launch.json, each
task with its platform section merged over it and its strings through the same variables. The task's `dependsOn` (a
label or a list) runs first, depth first in the order given, each task once; a cycle (`a → b → a`) or an unknown
label is an error that names it. A `shell` task (also one without a `type`) runs its command line in `/bin/sh -c`,
each `args` item quoted for the shell; a `process` task runs `command` and `args` as they are, never split.
`options.cwd` (relative: under the root) and `options.env` apply. An `isBackground` task (a watcher that never ends)
runs until a line of its output (stdout and stderr merged through `sh -c 'exec "$@" 2>&1'`, terminal escapes removed)
matches its problem matcher's `background.endsPattern`, after its `beginsPattern` unless `activeBegin`; the matcher is
the task's own object (string or `{regexp}` patterns, Rust `regex` syntax) or `$tsc-watch`, the one named matcher
drgnx carries. Without an end pattern it is refused, naming the task (and any matcher drgnx does not know); a
background `postDebugTask` is refused too. `tasks::run` answers the background steps' `Watch`es: `wire::keep_watches`
sends their later lines to the sessions' Debug Console and drops them when every session they started for has ended,
which sends SIGTERM to the task's process group (SIGKILL 2 s later). Background steps always run in the hub, never in
a tab, even from a frame: the hub must read their output, and a terminal tab's output reaches it only as drawn
screens. The steps run one at a time before the adapter starts (so a TCP adapter's free port is picked after the
build); the first that fails stops the rest and the start, and the error gives its exit status and the end of its
output (2,000 bytes of stdout, then stderr's tail). `${defaultBuildTask}` is the label of the task whose `group` is
`{"kind": "build", "isDefault": true}`.

A start from a client with a window (`debug/start` `terminal`) runs each `preLaunchTask` step in a drgnx terminal tab instead (`tasks::run_in`, spec
§9.3): `sh -c` a wrapper that waits for the hub's go (a line, sent once the hub waits: `Terminals::run_task`), runs the
step, marks its end with OSC 133 `D;status` and, on a failure, keeps the tab open until Enter. The hub waits for that
status (`term::Terms::wait_exit`: the first command end with a status, or the program's exit); a failure's error has
the status and the end of the tab's text (`term/text-range`, without the wrapper's line). The editor shows the tab on
`debug-terminal {term, view, task, editor}` and waits for the answer drawing, up to half an hour. A headless or daemon
start (no frame) runs the steps captured as above, so nothing opens there. Either way the step runs with the user's
rights and the shell's environment. `postDebugTask` is read from the same file at the start (a wrong name stops the
start too) and runs once the root session has ended, a restart's end included; its failure goes to the hub's log
until the debug console shows it.

## Adapters

The adapter table is the `adapters` of the extensions' folders (`packs/NAME/pack.toml`: debugpy in python, js-debug in
javascript, delve in go, lldb-dap, gdb and CodeLLDB in c (C++ and Rust use them), bash-debug in shell, rdbg in ruby,
cpptools in cpp, java, flutter in dart, xdebug in php, netcoredbg in csharp; `skald::builtin` compiles them in,
`Table::with_pack` adds an installed or fixture pack's). The keys are snake_case (`python_module`, `lsp_command`,
`not_built_in`). The hub reads them as data only (nothing is evaluated; an unknown key is an error).

Besides the start, a folder says:

- `records`, `memory`: the adapter can record a run, or read memory. Only a word for the view before a start; then
  the adapter's own answer decides.
- `thread`, `value`: the language's expression for the current thread, and the text of a value (with one `{expr}`).
  They run in the user's program, so only drgnx's own folders give them; else the adapter's defaults are used.
- `helpers`: the files of the folder that the debugger runs; as `thread`.

Each entry names the launch.json `types` it serves, the `languages` whose
default configurations it gives, whether drgnx's live tests run it (`tested`: debugpy, js-debug, delve, lldb-dap), how
to find it and how to start it:

- `find`: `{ path = "dlv" }` (an executable on `PATH`), `{ tools = "js-debug/src/dapDebugServer.js" }` (a file in
  drgnx's tools folder) or `{ python_module = "debugpy" }` (in the tools venv, `venv/lib/python*/site-packages`).
- `start`: `{ stdio = [ARGV…] }` or `{ tcp = [ARGV…] }`, where `{program}`, `{python}`, `{tools}` and `{port}` are filled in; a
  TCP adapter gets a free port on 127.0.0.1 picked by the hub (`adapters::free_port`). The hub frees it for the adapter
  to bind, so another local process could take it first, and DAP has no authentication (spec §9.5): the hub connects
  only once the port's listener is in the adapter's process group (`blocked::wait_owned`, `ports::owned`: /proc on
  Linux, lsof on macOS, run with `-b -w` and killed past `ports::LSOF_WITHIN`, 5 s, so a blocked lsof cannot hold the
  start past its own deadline), and a stranger's listener ends the start at once, never connected to.

- `install` (Debug: Install Adapter, `debug/install`, `debug/install.rs`): `{ url = U, sha256 = H, into = DIR, root = R }`
  (`root` optional) or `{ into = DIR, platforms = [{ platform = "linux-x64", url = U, sha256 = H }, …] }` (the platform
  keys are `linux-x64`, `linux-arm64`, `darwin-x64`, `darwin-arm64`), `{ pip = "debugpy==V", hash = "sha256:…" }` or
  `{ system = "dnf install …" }`.
  The recipes and the downloads are the one installer, `kanna::recipe` (the debugger adds pip and the system message).
  An archive is downloaded over https through the browser installer's client (`browser::install::fetch`, its proxy and
  certificate settings), checked against the pin, and unpacked (a tar.gz, or a zip such as CodeLLDB's `.vsix`) with
  only regular files and folders allowed: an absolute, climbing or linking entry fails the whole install. The result
  (only its `root` folder, when given) replaces `<data>/debug-adapters/DIR` whole through `DIR.partial` and `DIR.old`,
  so any failure leaves the folder as it was. debugpy goes into the tools venv (made first if missing) with `pip
  install --require-hashes --no-deps`. A system package is never run: the error names its command. js-debug and
  CodeLLDB are pinned archives (CodeLLDB started from its `extension/adapter/codelldb`; tested live in the adapter
  image, which carries the same pinned `.vsix`).

- `install` also takes `{ into = DIR, parts = [INSTALL, …] }`, each part a url/sha256 install into `DIR/<part's into>`,
  and `file = NAME` (the download is one file, such as a jar, kept under that bare name instead of unpacked). Parts are
  all-or-none: they are staged beside each other and committed together, and a failed part rolls the rest back. A
  `.drgnx-installed` marker in each folder records its `version` and digest, so the doctor shows pinned and installed
  versions side by side. A tar.gz may hold symlinks that stay inside its own root (a JDK's); any other link fails.
  A link target may only start with `..` (never one after a name), so no chain of links leaves the root. Redirects are
  followed up to five hops, https only; a relative `Location` (`b`, `../b`) and `//host/x` are resolved as RFC 3986 says.
  Installs of one adapter take turns on an flock of `.DIR.lock` beside the target (the lock file stays).

### The `lsp_command` start kind

Some adapters are started by a language server, not by a command line: java-debug runs inside jdtls. An adapter with
`start = { lsp_command = { … } }` (`debug/lsp_command.rs`; the client of the server is the crate `tulkr`) is launched in these steps, each with
a deadline and a named error (never a hang): spawn `server` (stdio LSP, as its own process group); `initialize` with
`init_options` (the debug plugin's `bundles`); `initialized`; wait for `language/status` `ServiceReady`; when `open_file`
is set, `textDocument/didOpen` of the launch's file; `workspace/executeCommand` of `debug_command`, whose answer is the DAP
port; connect to it once the listener is owned by the server's process group (`blocked::wait_owned`; a stranger's port
ends the start). An oversized frame, a server that exits during `initialize` and one that is never ready each end in an
error naming the step, with the server's log tail. Killing the session kills the server's whole group.

`server` and `debug_args` words: `{tools}`, `{root}`, `{root-uri}`, `{session}`, `{os}`, `{arch-suffix}` and
`{glob:REL}` (exactly one file under the tools folder). Only a built-in or installed pack may use `lsp_command`
(a fetched pack is refused by `skald::check`): it runs a program.

`fill` is a list of steps that complete the launch arguments from the server's answers before the DAP `launch`
(`Launcher::fill`). Each step: `command` and `args` (executeCommand; retried while the answer is an empty list for
`retry_empty` seconds, as jdtls is still importing), `select = { field = F, equals = V }` (pick the list item whose F
is V), `when_missing = KEY` (skip the step when the launch already has KEY), and `into` puts
`{ key = K, field = F | index = N, optional = true }` (`optional` may be left out). The argument language of `args`
and `equals`: `${config:KEY}` (a string in the launch arguments; an
error if missing), `${config:KEY?}` (the same, or null when the launch has no such key, for a value the server may
legitimately not have, such as a lone file's project name), `${file}`, and the brace words above. A put whose field is
missing from the answer is an error naming it, unless it is `optional = true`, which leaves the key out. An answer is put into
the launch only when it is a plain string or a list of strings with no `${`: nothing else (an object, a nested list, a
variable) is ever copied in, and a value put in is never read for variables again.

`drgnx doctor` prints, per adapter, each part with its pinned and installed version (or what is missing). The
Java adapter pins Temurin JDK 25, jdtls and java-debug by hash; nothing is looked up on the system. The live test
(`java_breaks_steps_and_inspects_through_jdtls`, ignored; `DRGNX_DEBUG_LIVE_JAVA_TOOLS` names the installed tools) breaks,
steps and inspects a small Java file.

`debug/configs` marks a configuration whose adapter is not found here with `missing` `{adapter, name, install,
command?}` (`wire::missing_of`; `install` is `download`, `pip`, `system` with its command, or `none`; a `debugServer`
configuration and a compound carry none). A client shows such a row as "not
installed", and picking it offers the install on one yes (from the command only),
then starts; a `system` adapter's error names its command.

The untested entries' command lines come from dape's recipes (credited in the file). Adapters drgnx cannot start are
listed with `:not-built-in t`, so their type says to add them in the setting `debug.adapters`; an unknown type lists
the known ones.

## Breakpoints: the store (`debug/breakpoints.rs`)

Each project (by root) has one store, saved in the hub's state directory as `debug-breakpoints/<hash of the
root>.json`, written atomically, in order and off the hub's async workers (`crate::disk::Ordered`, one per
project: the operation answers at once and the save lands after it; `Debug::written` waits for them). A project's
probes are saved the same way. If the file is damaged, it is moved aside to `….damaged` and the store starts empty.

- **Operations by id** (`Op`): add, remove, edit, move, add or remove a function breakpoint.
  - Adding a line that already has a breakpoint gives that one. Removing or editing one that is gone is no change.
    So two editors toggling one file never undo each other.
  - Every change raises the file's version: an operation, and whatever changes what the file's view shows without
    one (an adapter's `setBreakpoints` answer or `breakpoint` event, what was sent to a session, a hit arming a
    triggered breakpoint, a session's end). The call's answer and the `debug-breakpoints` event travel on different
    connections and the editor takes the newer version, so a view taken before verification never greys out the dots
    after it (`what_the_adapter_makes_of_a_breakpoint_raises_its_files_version`).
  - The line held is the saved line: the editor keeps a moved line as a draft and sends `move` on save.
  - **Inline breakpoints** have a `column` (1-based, in characters on the wire; `add` and `move` take one, a `move`
    without one keeps the breakpoint's). One at another column of a line, or one without a column on the same line,
    is its own breakpoint; `add` at an existing line and column answers that one's id in `added`. The hub turns the
    column into the adapter's UTF-16 units (`columnsStartAt1`) from the line's text on disk when it is set
    (`breakpoints::col_of`, read off the workers), keeps both, and sends `{line, column}`. The view shows `column`
    in characters; the Breakpoints rows are named `file:line:col` with a field `column`.
- **What each session made of a breakpoint:** its adapter id, verified, message and line. These come from the
  `setBreakpoints` answer, read in the order sent, and from `breakpoint` events by adapter id.
  - A breakpoint shows verified when any session verified it.
  - It shows `bound_line` when the adapter put it on another line.
  - When a session ends, what it made of the breakpoints goes with it.
- **Adapter capabilities:** conditions, hit counts and log messages go only to adapters whose capabilities take them
  (`fit`). The store keeps them and shows them as `unsupported` for that session.
- **Function breakpoints** go to adapters with `supportsFunctionBreakpoints`.
- **Exception filters:** the ones chosen are remembered per adapter type; otherwise the adapter's defaults.
- **Run to Cursor:** a breakpoint for one session only. It is never shown or saved, and goes at that session's next
  stop or end. The registry then sends the file again.
- **Triggered breakpoints** (`Op::Trigger {id, by}`, `triggered_by` in the saved store): left out of a session's
  `send_list` until that session stops on the trigger. `Store::hit(session, hitBreakpointIds)` maps the adapter's
  ids back through `bound` and arms what they trigger for that session alone; the registry sends those files again at
  the stop. A session's arming goes when it ends; the view's `waiting` is true while no session has armed it.
  Removing a trigger makes what it held plain again (`drain_touched` names those files to send).
- **Data breakpoints** (`debug/data-breakpoint {op: add|remove|list, session, reference, name | view, node,
  access_type?, data_id?}`): `dataBreakpointInfo` names the variable (no `dataId`: refused with the adapter's
  `description`), then the session's whole list goes in `setDataBreakpoints`. `access_type` is `write` when absent,
  as VS Code's Break on Value Change sends it: lldb-dap's own default also stops on reads, before the value changes. They live in the store per session
  (`data_add`, `data_answer`, `data_view`), never saved, and go when it ends; the Run and Debug view lists them under
  Breakpoints (`kind: "data"`). Adapters without `supportsDataBreakpoints` are refused.
- **Instruction breakpoints** (`debug/breakpoints {root, session, kind: "instruction", op?}` with the ops
  `add-instruction {instruction, offset?, condition?, hit?}`, `remove-instruction {id: N}` and `edit-instruction {id:
  N, enabled?, condition?, hit?}`): a session's own, at a memory reference (a frame's `instruction_pointer`, a
  disassembled address). They live in the store per session (`instr_op`, `instr_list`, `instr_answer`, `instr_view`),
  never saved, and go when it ends; each op sends the session's enabled ones in `setInstructionBreakpoints` (fitted to
  the adapter's fields like source breakpoints). The view, and the `debug-breakpoints` event it is published as, is
  `{root, session, version, breakpoints: [{id: "i:SESSION:N", n, kind: "instruction", instruction, offset?, verified,
  enabled, condition?, hit?, message?}]}`, with no path; a newer version wins. Adapters without
  `supportsInstructionBreakpoints` are refused.

The registry starts each session with the store's breakpoints, and sends a changed file to every session of the
root at once. It tells the editors with the `debug-breakpoints` event: the file's view, with its root. The editors use `debug/breakpoints` (`{root, path?, op?}`: an operation by id, answered with the file's view) and
`debug/run-to-cursor` (`{session, path, line}`). Tests:
`tests_breakpoints.rs` (the store) and `tests_registry.rs` (with mock adapters).

## The `debug/*` methods

`debug/wire.rs` serves them (runstav `methods::debug`, the user class) and keeps, in memory for the hub's life, each
root's last started configuration.

Trust is not kept by the debugger. A root is trusted when it is inside a folder of the list of `drgnx trust`
(`<state>/trusted-folders.toml`, its one writer `fylgja::trust`; [agents](../guide/agents.md), "Trusted folders"), and
the handlers ask the hub ([`Host::trusted`](../../crates/hub/skyggna/src/host.rs)) at each call. Only the user changes
the list: the hub refuses `agents/trust-folder` to every other connection. When the user takes trust back, the hub
stops the sessions of the folders that are no longer trusted.

- `debug/configs {root, file?, language?, user?, adapters?}` → `{configs: [{id, name, source, type, request,
  needs_trust}], last?, error?}`: launch.json's (`launch:N`, in the picker's order, `hidden` ones left out), the user's
  own configurations from the setting `debug.configurations`, which the editor sends (`user:N`), and the adapter table's
  defaults for the language (`default:N`). A launch.json that does not parse comes back as `error {path, line, col,
  message}`.
- `debug/start {root, config, file?, line?, col?, selection?, language?, inputs?, user?, adapters?}`: a root that is
  not trusted answers `{needs: "trust"}` and runs nothing. Then the configuration's `${input:…}` and
  `${command:pickProcess}` that `inputs` (`[{id, value}]`) does not answer come back as `{needs: [{input: {id, kind,
  description, default, options, password}} | "pickProcess"]}`; a `pickString` answer outside its options is
  `invalid-params` at `inputs`. With every answer: the platform section, the variables, the type's adapter (the user's
  `adapters`, from the setting `debug.adapters` in the table's fields, before the folders'), and
  `{session}`.
- `debug/control {session, thread?, op, granularity?}` (`continue`, `pause`, `next`, `step-in`, `step-out`, `restart`,
  `stop`, `stop-and-kill`, `disconnect`; `granularity: "instruction"` steps `next`, `step-in` and `step-out` one
  instruction, for the disassembly view, and a recorded run keeps it as `next-i`, `in-i`, `out-i` for its forks),
  and `debug/select {session, thread?, frame}`.
- `debug/source {session, ref}`: the adapter's `source` request for a frame with no file, answered `{text, mime?}`.
- `debug/breakpoint-locations {session, path, line}`: the adapter's `breakpointLocations` for the line, answered
  `{locations: [{line, column, end_line?, end_column?}]}` with columns turned back into characters from the file's
  lines (`breakpoints::chars_of`); empty when the adapter lacks `supportsBreakpointLocationsRequest`.
- `debug/completions {session, frame?, text, column}`: the Debug Console's completions. `column` is point's 0-based
  character offset in `text`, sent as the adapter's 1-based UTF-16 column, in `frame` or the stopped one; answered
  `{targets: [{label, text?, type?, start?, length?}]}` with the replaced span in 0-based characters; empty without
  `supportsCompletionsRequest`.
- `debug/read-memory {session, reference, offset?, count}` and `debug/write-memory {session, reference, offset?,
  data, allow_partial?}`: the memory view's `readMemory` / `writeMemory` at a variable's `memoryReference`, data in
  base64. A read is at most 64 KiB (`READ_MEMORY_MAX`; more is `invalid-params` before the adapter) and answers
  `{address, data, unreadable?}`; a write answers `{offset?, written?}`. Refused with words when the adapter lacks
  `supportsReadMemoryRequest` / `supportsWriteMemoryRequest`.
- `debug/disassemble {session, reference, offset?, instruction_offset?, count}`: the adapter's `disassemble` (symbols
  resolved) around a memory reference, most often the `instruction_pointer` that `debug-frame` carries from the frame's
  `instructionPointerReference`. At most 500 instructions (`DISASSEMBLE_MAX`; more is `invalid-params`); answered
  `{instructions: [{address, bytes?, instruction, symbol?, path?, line?, end_line?}]}`. Refused with words without
  `supportsDisassembleRequest`; `debug-state`'s caps carry it and `supportsInstructionBreakpoints`.
- `debug/hot-reload {session, path}` (`debug/hot_reload.rs`, spec §19.7 D8, Python first): the stopped program takes
  the saved file's changed function bodies. DAP has no code-replace request, so it is for debugpy sessions only (the
  adapter type `debugpy` or `python`; others are refused with words). One `evaluate` (context `clipboard`, so nothing
  is truncated) in the selected frame runs `packs/python/helpers/debug-hot-reload.py` with `exec` in a namespace of its own (the frame's
  locals untouched): it compiles the file, walks its code objects by qualified name, and sets `__code__` on each live
  function of that module (module level, classes, static and class methods) whose code changed and whose free
  variables match; nothing at module level runs again. Its answer comes back as JSON hex-encoded in a string, so no
  repr quoting reaches the hub: `{patched: [qualname], skipped: [{name, why}], restarted}`. `why` is `its closure
  changed` or `new: it exists from the next run`. Frames already running keep their old code (jurigged's limit): where
  the adapter has `supportsRestartFrame` the selected frame restarts (`restarted: true`), else the change applies from
  the next call (debugpy today). Refused while the program runs. Tests: row `debug/hot-reload` (mock), live
  `debugpy_hot_reloads_a_saved_function`.
- These and `debug/breakpoint-locations` read the session's capabilities: asked before the adapter has given them
  (the session is starting) they are refused, so the editors offer them once `debug-state` shows the capability.
  A client reads a `debug-state` session's `caps`: the
  console completes only on `:supportsCompletionsRequest`, inline candidates are asked only on
  `:supportsBreakpointLocationsRequest`, and View Binary Data / Write Bytes say so instead of asking without
  `:supportsReadMemoryRequest` / `:supportsWriteMemoryRequest`.
- `debug/install {adapter, adapters?}`: the adapter's `install` entry carried out (see Adapters); the answer says what
  was installed. A system package's, an adapter without an entry and an unknown id are errors (conformance
  `debug/install-refusals`; the downloads are the unit tests' `debug::tests_install`, from local files).

Adapters start in the root with the shell's environment (`env/set`), each in its own process group: a stdio adapter
over pipes; a TCP adapter with stdin on `/dev/null`, on a free port of 127.0.0.1 that the hub connects to within 5 s
(`LISTEN_WITHIN`) once the adapter itself listens there, with a child session (`startDebugging`) on a second connection to the same port. They are found on
`PATH` or in `<data>/debug-adapters` (debugpy in its `venv/`). `debugServer` connects to 127.0.0.1 and starts nothing.
An adapter that goes on its own ends its session with the end of its stderr in the reason.

`runInTerminal` opens a drgnx terminal in the panel (`term::Terms::spawn`, 80×24 until the editor sizes it) with the
shell's environment and the adapter's `env` over it; `debug-terminal {session, term, view, editor}` tells the starting
editor, which shows it in the panel. At the hub's end every session stops, children first, before the store closes.

## What a client does

The hub holds every session, breakpoint and view; a client sends commands and draws what the hub sends. The native
pages are lane V's V13 (the debug base: breakpoint column, stopped line, toolbar, Run and Debug view, console) and V14
(the extras: data tips, memory, disassembly, inline breakpoints); see `docs/specs/drgnx/2026-12-21-classic-views-v1.md`.
This page describes the hub's side only.

- Each `debug-state` event replaces the client's list of sessions. A command acts on the project's session, the
  stopped one first, so a stopped child comes before its running parent: Start Debugging continues it (`debug/control
  continue`) or, with none stopped, picks a configuration and starts it; Step Over, Into, Out and Stop send `next`,
  `step-in`, `step-out` and `stop`.
- Start: `debug/configs` for the project root with the file's language gives the launch.json configurations and the
  adapters of the table (`-` in a key becomes `_`, lists become arrays); the client offers the root's last start first
  and marks untrusted rows. A launch.json that does not read is reported with its line and column. `debug/start` answers
  a session; `needs: "trust"` names the command `drgnx trust add PATH`; inputs (`pickString`, `promptString`, a password,
  `pickProcess`) are asked by the client and sent back as `inputs`.
- Trust: the client tells the hub nothing. The user trusts a folder with `drgnx trust add PATH`, and takes the trust
  back with `drgnx trust remove PATH`, which also stops the folder's sessions. `debug/start` asks for the trust again
  after its `preLaunchTask` and once more when the session is in the list, so a start that runs while the trust is taken
  back ends with `needs: "trust"`.
- `debug/install` installs a built-in adapter that has an `install` entry in the table; the answer or the error is shown
  to the user.

`drgnx doctor`'s `debug-adapters` line (group Tools) reads the folders' adapters and says which built-in
adapters are found (`path` on `PATH`, `python_module` importable by `python3`, `tools` under
`<data>/debug-adapters/`) and how to get the others (a system package's command, else the install command).

### The breakpoint column

The hub holds the breakpoints. A client asks `debug/breakpoints` for a file, sends each change as an op by id and
draws the answer, and redraws on the hub's `debug-breakpoints` event (a newer `version` only). Each breakpoint of that
view and event carries `pos` and `end` (offload step E, hub.md "Editor marks"): the buffer positions where its line
(the adapter's, when it bound it elsewhere) starts and just after it, counted by the hub in the text of the tracked
buffer (`editor::marks::place_breakpoints`; none when no buffer of the file is tracked or its text is over the marks'
limit). A client lays a mark at them when the buffer has no unsaved changes and they bound a whole line of its text. A
buffer with unsaved changes asks the hub instead (`history/line-positions {path, worktree_root, lines}`, after the
buffer's changes were handed over, so the hub's text is the buffer's), one question for all the marks that need placing;
an answer for text typed since is dropped and the marks are asked for again. Lines are counted only when the hub cannot
say.

- Kinds of mark (the mockup's legend, `docs/specs/drgnx/the-look/debugging.html`): `bp`, `unverified`, `cond`, `log`,
  `off`, `hover`, `stop`, `stop-bp`, `frame`, `exception`.
- While the buffer has unsaved changes a moved mark is a draft and a hub event leaves it where the text put it; on save
  each moved mark sends `move` (the store's line plus how far it moved), each mark whose line was deleted sends
  `remove`; a revert puts the marks back on the store's lines. A breakpoint the adapter bound elsewhere (`bound_line`)
  sits on that line.
- Edits: Add Breakpoint, Conditional, Logpoint on an empty line; Remove, Edit Condition, Hit Count, Log Message and
  Enable or Disable on a breakpoint; Run to Cursor while a session runs in the project (`debug/run-to-cursor`). An edit
  with `""` clears the field, and on a line without a breakpoint a non-empty answer adds one with that field.
- Inline breakpoints: a breakpoint with a `column` (1-based characters; the hub converts for the adapter) is its own
  breakpoint beside the line's. A save that moved it sends `move` with its column.
- Candidates: while a session of the project is stopped, `debug/breakpoint-locations {session, path, line}` →
  `{locations: [{line, column, …}]}` gives the columns where an inline breakpoint may go. A client drops an older answer
  by a generation count, and shows candidates only when there are two or more and not at the first column when the line
  has a line breakpoint (it stops at the line's first statement: the same place).
- Tests: `test/conformance/` rows for the wire; `debug::tests_*` in the hub; the `debug-mock` adapter (a test-hooks
  build) serves the console's groups and these answers.

### Marks in the gutter (the new editor)

The app makes the marks of all open files from what Run and Debug holds, each turn (`app/src/debug/marks.rs`), and
gives them to the views at once (`mynd`, `Documents::set_marks`). The views keep no other copy, so a mark cannot stay
after its breakpoint or stop is gone. A file with marks has the column (18 px, left of the change bar); a file whose
language has an adapter has it always, so no text moves when a breakpoint or a session comes. The pointer shows a
pale dot there (`Documents::hover`). A press in the column sends `add` or `remove`
(`debug/breakpoints`), and the menu of the line number has the other acts on the line's breakpoint. The values stand
after the lines (`inline.rs`), the line that raised an exception says it (`stop.rs`), and the mouse at rest on a name
shows its value (`hover.rs`). Not in the new editor yet: a dot that moves to the
line where the adapter bound the breakpoint (the list says that line). The rest of this part of the page says what the
classic editor did.

### Breakpoints follow the text (the new editor)

The store has the line of the saved file, since the program runs that file. While a text is open, an anchor before the
first word of each breakpoint's line says where the line is now, and the gutter and the list show that
(`app/src/debug/follow.rs`). When the file has the text (a save, a read after a change on disk), the editor sends
`move` for each breakpoint whose line changed. A text that is back at what was saved (an undo, a discard) sends
nothing. A breakpoint whose line was deleted goes to the line that took its place; it is not removed. **Limit:** a
breakpoint that was already there when an unsaved text was first seen (after a restart) stays where the hub says.

### The stopped line (spec §5)

The hub sends each `debug-frame` to every client:

- A top frame is a new stop (or the top picked again): the session's marks go (its inline values stay until the stop's
  own `debug-inline` replaces them, below), then its line gets the arrow (`stop`; `stop-bp` over a breakpoint, whose own
  glyph is hidden until the stop goes; `exception` on an exception) and a band. A caller frame (`top: false`) replaces
  only the session's caller mark: the outline arrow and the frame band. An exception shows a card: the type, break mode
  and place, the message, and the keys for Stop and Continue.
- `open: true` (the starting client) visits the file, puts the cursor at the line and column and shows it in the window
  the session's last stop used. Without `open` only a buffer already visiting the file is marked.
- A `ref` (no file) opens a read-only buffer `<source_name> (from the debugger)`, filled by `debug/source`; a frame with
  neither says `No source: <name>`.
- `debug-state` with the session running clears the marks 150 ms later unless a stop comes first, so a step does not
  flicker; a session gone from `debug-state`, or `debug-ended`, clears them at once.
- The bands' colours are theme tokens: `stop-band` (warn at 15 % in dark, the warn tint in light), `ok-tint`,
  `error-tint`; high contrast has no tints, so there the arrow alone marks the line.

### Inline values (spec §8)

At each stop the hub sends `debug-inline` (`{session, epoch, path, lines: [{line, text, changed}]}`) after the
`debug-frame`, from `debug/inline.rs`, which picks what to show:

- **Which names:** the frame's file is parsed with Hrafn's grammar for its language (unsupported: none); the
  innermost function around the stopped line (else the top level) gives its identifiers from its first line to the
  stopped line, plus the rest of the outermost loop around it (its later lines ran on earlier passes). Called names,
  a function's own name and fields after a dot are not values. They are matched against the frame's fetched scopes:
  Locals and Arguments, then Globals only for names no local has; registers are skipped.
- **Where:** each name on the last line it appears on up to the stop (else its last line in the loop), at most three a
  line, `name = value` with the value on one line and cut at 60 characters, the line cut at 120.
- **Changed:** values that differ from the session's previous stop; `changed` gives each one's character range.
- **Cost:** one parse per file text, cached by its digest (8 trees), the walk only over the function.

A client draws them at the end of each line, replaces only the lines that changed, and drops them 150 ms after the
session runs and at once when it ends. A buffer modified since its save gets none (the program runs the saved file).

Tests: `inline_tests` (the hub) and `tests_registry::a_stop_publishes_its_inline_values` (`skyggna`); the bench
`crates/hub/skyggna/benches/debug_inline.rs` (the hub's, p95 ≤ 8 ms).

## The session controls (spec §6)

From each `debug-state` a client draws:

- **Buttons**: Continue while stopped, Pause while running (disabled while starting), Step Over / Into / Out only while
  stopped, Restart always (the hub stops and starts again when the adapter has no `restart`), and Stop, or Disconnect
  for an attach session (`debug-state`'s `attach`). With two or more sessions a chip names the session the controls act
  on; Select Debug Session changes it.
- **Status bar**: a segment `<bug> NAME · STATE` while a session runs ("paused on breakpoint", "running"). **Title
  row**: a Paused chip while the session is stopped.

## The Run and Debug view (spec §7)

A sidebar view the hub builds, as the Explorer is (Sjá: the hub sends the model and the rows; keys answer from the
replica in the key's own frame). Hub: `view/debug.rs` keeps each (connection, view)'s state and builds it; the pure
parts are `view/debug/model.rs` (the lines, the model, the requests that fill it) and `view/debug/rows.rs` (the rows).
The native page is lane V's V13.

The editor's view (`app/src/debug`) holds one Run and Debug for each open project, by its root. Each window shows the
one of its project, in its own document (`side.rs`). Its commands, keys and Start act on that project alone. A
breakpoint of a file belongs to the project that the file is in; for a file outside every open project, to the project
of the window that shows it. An event of the hub names no project: each held
project reads its state again, and a stopped line opens in a window of the session's project.

- **Header (debugging.html `.ph`, `.cfg`):** the view is named "Run and Debug", with Open launch.json and ⋯, and a
  header line with Start and the configuration picker (the configuration's name cut to its room, `launch.json` quiet
  and the chevron at the right edge).
- **Sections:** VARIABLES (the selected session's scopes: a cheap scope open with the variables its stop fetched, an
  `expensive` one closed and fetched when opened), WATCH, CALL STACK (sessions only when two or more → threads →
  frames), BREAKPOINTS (each adapter type's exception filters as tick boxes, function breakpoints, each file's source
  breakpoints, the adapter's message as a field). Each header opens and closes.
- **Rows (`rows.rs`, debugging.html `.dv`):** a variable is `name: value` with no type, the value cut with `…` to the
  row's room. A breakpoint is its dot as the gutter draws it (the line's `mark`: ● plain, ⊜ condition or hit count,
  ◆ log, ○ disabled, grey ● not bound yet), its file, its condition or "log message" and its line at the right edge.
  A frame's `file line:col` and a thread's state chip stand at the right edge too. The room is the env's `width_px`,
  measured with the class's fonts (`Room`: the `ui` role for the row, `caption` for the right-edge text; a column a
  char on a terminal); text with no room at the edge follows after a gap.
- **Node ids are paths, stable across stops:** `v:SESSION:SCOPE/NAME/…`, chunks `…/[100..199]`, watches `w:EXPR`,
  threads `t:SESSION:THREAD`, frames `f:SESSION:THREAD:N` (their place in the stack), hidden runs `h:…:N`, more frames
  `m:SESSION:THREAD`, filters `x:TYPE:FILTER`, `fn:NAME`, `b:ID`. A `/` or `%` in a name is escaped; a name seen twice
  under a parent gets `#2`. So a step's model diff (`Doc::diff`) and row patch carry only what changed, and the
  editor's selection survives it.
- **Open nodes** are kept per view (each node has a default: sections, cheap scopes, the stopped thread and sessions
  open; the user's opening or closing wins). At each stop the hub fetches the open paths again, breadth first
  (`model::wants`), at most `FETCH_CAP` = 200 calls (`variables`, or `stackTrace` for another thread's frames); past
  it a node is shown closed with "expand again", and opening it fetches it past the cap. A fetch that fails is kept
  with its message and not asked again in that stop.
- **Paging:** a node with more than 100 `indexedVariables` lists its named children (`filter: named`, unless
  `namedVariables` is 0), then chunks; past 100 chunks the chunk size grows by 100 (100,000 is ten chunks of 10,000,
  each a hundred of 100). Only an opened leaf chunk is fetched (`filter: indexed`, `start`, `count`). A view keeps
  at most `PAGE_CAP` = 64 pages (leaf chunks) open: opening one more closes the one opened longest ago, and a page
  that closes lets its elements, and all fetched under them, go (`Opened::set` returns the pages, `Tree::forget`
  drops them), so a long look through a big list holds what 64 pages hold (the bench `debug-hub-memory-pages`).
- **Lazy values** (`presentationHint.lazy`) show `(…)`; opened, the one child's value shows in their place (its own
  children then come from `PATH/(…)`).
- **Changed values:** the selected session's values at its last stop are kept by `evaluateName` (else path); a value
  that differs now is drawn as changed. A new value is not marked.
- **Running again:** the last stop's nodes stay, dim, and fetch nothing (`Line::dim`; a client refuses to open them)
  until the next stop.
- **Watch:** the project's expressions, saved with its breakpoints (`Store::watches`), evaluated in the selected
  frame (`context: watch`) once per stop and frame and after every change of the list; an error is kept as its
  message.
- **Call Stack:** a thread's chip says why it stopped (`PAUSED ON BREAKPOINT`, `… EXCEPTION`, `… STEP`, `… ENTRY`)
  or `PAUSED` / `RUNNING`; a run of two or more `subtle` (or `deemphasize`d) frames folds into "N frames hidden";
  `label` frames are dim separators; "Load more frames" (`debug/expand` on the `m:` node) fetches the next page
  (`Handle::more_frames`), kept with the view.
- **Filter on typing:** `debug/view`'s `filter` keeps the rows whose label or value contains it (any case), the rows
  above them and the section headers (`model::filter`).
- **Rebuilds:** `Debug::on_change` listeners are told at every `debug-state` and breakpoint change; the views build
  again, one at a time (a change meanwhile builds once more), and a class that sends its env gets the last lines.
- **An expand costs its subtree:** opening or closing a node of the selected session's Variables (`v:` ids) fetches,
  walks and sends only that node's subtree, and the page the cap closed with it (`DebugViews::splice`): each line
  keeps what drew it (`Line::src`), `model::subtree` walks it again alone, and the spans go out as one `view-model`
  (`Sent::splice`: the nodes that left, the new or changed ones, a list `splice` per span) and one `view-patch`
  (`Store::publish_splice`: each span's row diff, its first new rows after the row before it). A filter, another
  session shown, a new stop, or a model or rows the editor must get whole build the view whole instead. The perf row
  `debug-expand-chunks` holds it (a whole build was ~15 ms of the hub's per key at 4,500 lines).

Methods (runstav `methods::debug`, the user class; served by `view::debug::serve`):

- `debug/view {view, root, session?, indent?, filter?}` → bool: show ROOT's view (the open nodes are kept while the
  root is the same).
- `debug/expand {view, node, open}` → bool.
- `debug/watch {root, op: add | edit | remove | move, index?, expr?, to?}` → the list.
- `debug/set-value {view, node, value}` → `{value}`: `setExpression` when the adapter has it and the node an
  `evaluateName`, else `setVariable` on the parent's reference; the view's fetched values are then fetched again.
- `debug/evaluate {session, frame?, expr, context: repl | hover | clipboard | watch}` → `{result, type?, reference?,
  epoch?}` (EPOCH: the stop the answer is of)
- `debug/children {session, reference, epoch?}` → `{variables: [{name, value, type?, reference?}]}`: a value's
  children while its stop (EPOCH, default the current one) lasts; after it, the error says the stop is over.
  (Copy Value uses `clipboard` when the adapter has `supportsClipboardContext`).
- Data tips (the mouse; lane V's V14): a client waits for the mouse to rest, drops an older request and gives up after
  a second. It asks `debug/evaluate` (`hover`) of the expression under the pointer in the project's stopped session and
  shows `EXPR = VALUE  TYPE` as a small card (the expression, the value coloured by its look, the type;
  debugging-extras.html `.dtip`). Nothing is evaluated in the echo area.
- `debug/breakpoints`' ops `filter {adapter, name, enabled}` (kept per adapter type and sent to its sessions at once),
  `enable-all {enabled}`, `toggle-all` (all off when any is on, else all on: Toggle All Breakpoints) and `remove-all`
  (function breakpoints too).
- `debug/start`'s `no_debug` (Run Without Debugging) launches the configuration with `noDebug: true`, as VS Code does.

A client asks on the connection the rows come on: the hub keeps the view per connection. A key that opens or closes a node waits up to 12 ms for the rows, so they show in the key's own frame.

## What the editor's own view asks

The editor makes its rows itself (`app/src/debug`), so it asks for data, not for rows (`skyggna/src/view_wire.rs`):
`debug/state` (the sessions, the watches, the breakpoints of a root), `debug/stack`, `debug/children` (a page),
`debug/console` (what the hub kept, at most 4 MiB a session and 4 sessions), `debug/evaluate`, `debug/set-value`
and `debug/watch`. The events `debug-state`, `debug-frame`, `debug-output`, `debug-breakpoints`, `debug-ended`
and `debug-notice` say when to ask again.

## The debug console (spec §10)

The panel's **Debug Console** tab. The hub makes the lines; a client only inserts them (lane V's V13).

- **Hub (`debug/console.rs`):** a session's `output` events (probe hits are taken out first, see Recorded runs) go
  into its `Console`: text split into lines (the end of an event with no newline waits for the rest, or for the
  session's end), ANSI SGR made into face runs in characters (`drgnx-debug-console-red` …; bold, faint, italic,
  underline; 256-colour's first 16; other escapes dropped) for `stdout` / `stderr` or an adapter with
  `supportsANSIStyling`, identical consecutive lines counted (`count`; one that continues the last line of the
  batch before says `more`), `group` start / end indenting the lines between (`depth`), the line that opens one naming it (`group`, numbered per
  session; `collapsed` for `startCollapsed`) and every line the groups around it, outermost first (`within`), so a
  client folds a group (an `end` with no group open changes nothing),
  each line's `time` (ms since the epoch, from the hub's clock when its output event arrived; a counted repeat keeps
  the first's, a `more` line has none),
  a logpoint's `source {path, line}` and an output's structured value (`node {reference}`) kept, `telemetry` left
  out. The lines wait in a batch the session's loop sends 50 ms after the first (`BATCH`) or at once past 64 KiB
  (`BATCH_BYTES`), as the event `debug-output {session, lines: [{text, category, count, time?, runs?, depth?, group?, collapsed?, within?, source?,
  node?, more?}], skipped?}` to every client. A batch keeps at most 4 MB (`QUEUE_CAP`); past it the oldest lines
  go and `skipped` counts them. At a session's end its last batch goes with it.
- A `postDebugTask` that fails says so in the console (`important`), after the session's own lines.
- **Client rules:** each line has the hub's runs and its category's look (stderr warn, `important` error, `console`
  dim, a logpoint's with its source after it), a count as ` ×N`; the client keeps the last 10,000 lines. The input
  evaluates in the selected frame of the console's session (`debug/evaluate`, context `repl`). A result or an output
  with children shows a chevron that opens it in place (`debug/children {session, reference, epoch}` →
  `{variables: [{name, value, type?, reference?}]}`; `debug/evaluate`'s answer names its stop as `epoch`); after a
  resume the stop is over, the hub says so, and the value turns stale (dim, no longer opens).
- Groups fold: the client keys them (SESSION . N), keeps the folded ones until the output is emptied, and hides a line
  while any group it is in is folded, also as lines arrive; a group inside stays as it was.
- Timestamps: a client may show each line's `time` as `HH:MM:SS.mmm` in front of it, without asking the hub.
- The console stays after its session ends; starting a configuration of the same name again clears it once no session
  of the last run is left.
- Completion in the input asks `debug/completions {session, frame?, text, column}` (characters, 0-based) →
  `{targets: [{label, text?, type?, start?, length?}]}` on the call connection (2 s); a target's `start`/`length` name
  the span of the input it replaces, else the word before the cursor; the type is the annotation. Nothing outside the
  input, with no session, or when the adapter has no `completions`.

## The memory view

- A variable or watch whose adapter gives a `memoryReference` carries it as the field `memory_reference`
  (view/debug/model.rs). View Binary Data on its row opens the memory of the row's session (the `v:SESSION:` of its
  id; a watch's, the stopped one).
- `debug/read-memory {session, reference, offset, count}` → `{address, data (base64), unreadable?}` reads a page (a
  client asks for 256 bytes; the hub refuses more than 64 KiB), drawn 16 bytes a line: the address (`%08x` from
  `address` when it is hex, else the offset), the bytes in hex in two halves of 8 (`??` for unreadable ones), the text
  (`.` for the unprintable). A redraw replaces only the lines that changed.
- Keys: next and previous page (never before the reference), refresh, and write: hex typed at the byte under the cursor
  goes as `debug/write-memory {session, reference, offset, data (base64)}`, then the page is read again.

## The disassembly view

- `debug-frame` events that carry `instruction_pointer` are remembered per session. Open Disassembly View opens at the
  stopped session's last frame. It is offered only when the session's `caps` has `supportsDisassembleRequest`. A stop
  that a client opens with no path and no source reference opens the view instead of "No source".
- `debug/disassemble {session, reference, instruction_offset, count}` →
  `{instructions: [{address, bytes?, instruction, symbol?, path?, line?, end_line?}]}` reads `count` instructions (a
  client asks for 200; the hub caps it at 500) around the instruction, a quarter of them before it. A source row (the
  file's line, and `file:line` at the right edge) goes above each change of place. Earlier and later page by a whole
  count. A page is redrawn only on open, paging, or a stop off the page. A stop on the page only moves the marks.
- The debug column marks the current instruction (the stop, or a caller's frame) and the session's instruction
  breakpoints. The client asks `debug/breakpoints {root, session, kind: "instruction"}`, which answers the session's
  instruction view
  `{session, version, breakpoints: [{id: "i:S:N", n, instruction, offset?, verified, enabled, condition?, hit?}]}`.
  With `op` (`add-instruction {instruction}`, `remove-instruction {id: N}`, N the entry's `n`) the same call answers
  the same view; instruction breakpoints are never saved and go with the session. The
  hub's `debug-breakpoints` event with a `session` and no `path` redraws it; a newer `version` wins. Toggling needs
  `supportsInstructionBreakpoints`.
- With the view focused, a client sends `granularity: "instruction"` on `next`, `step-in` and `step-out`, and shows an
  "instruction step" chip.

## Live adapters: the image

The tests that run real adapters (debugpy, js-debug, delve, lldb-dap) use `drgnx-debug-adapters:f45`, built from
`test/container/Containerfile.debug` on top of the line's dev image. Every download is pinned: the debugpy wheel by
pip's `--require-hashes`, delve by Go's checksum database, the js-debug tarball by SHA-256; lldb-dap is Fedora's.

Native debuggers trace their debuggee, so their container needs `CAP_SYS_PTRACE`: the container script's `--ptrace`
adds it (podman's default seccomp profile then allows `ptrace`). lldb-dap launches set `disableASLR: false`, since a
container may not turn address randomisation off.

Inside the sandbox (Gleipnir) `ptrace` stays refused in both tiers, so delve and lldb-dap run outside it; Python and
JavaScript adapters run in the full tier.

### Live adapters: the runs (spec §13)

`debug::tests_live_adapters` (ignored in normal runs) starts each adapter for real through the hub's own launcher
(`adapters::command`, `wire::Spawned`) and drives the hub's API, wire level: no editor is needed, since the events the
editor gets are what it checks. Each adapter runs the same scenario over a small program: a breakpoint hit, a
condition (`i == 3`) and a hit count (`2`), a logpoint's output, step in, out and over, Variables with a structure
expanded, `setVariable` (the program then uses the value set), a watch (`evaluate`), an exception filter's stop, a
restart and Stop (the hub empty, the debuggee gone). debugpy adds a `subprocess` child, js-debug a `fork` child (both
through `startDebugging`), and lldb-dap starts its program through `runInTerminal`. debugpy and lldb-dap also attach
to a running process by PID, where Stop leaves the process running. Each test prints a `T10-REPORT` line: the
capabilities, the exception filters and what each step saw. The `*_probe_cost` tests run a 500-pass loop with a probe's
logpoint and without, and print a `T10-PROBES` line: the cost of a hit and its value's text, per adapter (debugpy
0.6 ms, js-debug 2.5 ms, delve 8.7 ms, lldb-dap 1 ms on the desktop; lldb-dap shows a struct as its type name only).

The hub's library test binary, run with `--ignored --test-threads=1 --nocapture debug::tests_live_adapters` inside
`drgnx-debug-adapters:f45` with `ctr.sh --ptrace` (about 3 GB of memory), runs them all in about 2 minutes. What the
runs showed, and the hub keeps to:

- debugpy's children are attaches whose `connect` names the parent adapter's own client listener (it serves one even
  over stdio): a child session connects there (`launch::child_server`), as VS Code's Python extension does.
- delve restarts in place: `restart` is answered, then `initialized` comes again and the adapter waits for its
  configuration. The session configures again with the project's breakpoints, functions and filters of now
  (`Update::Configure`). debugpy, js-debug and lldb-dap restart as a new session.
- Adapters differ in where a step lands: delve's step in stops on the function's `func` line (its prologue) before the
  body, and js-debug's step out lands on the line after the call when the call's value is assigned there. The
  scenario accepts both and reports which.
- After a `setVariable` the same stop is published again, in the same epoch; a new stop has the next epoch, which is
  how the scenario tells them apart.

## Sessions inside a port block (spec §21)

Under macOS's Seatbelt a session's adapter and program may use only the loopback ports its profile names
(`mac_loopback_ports`), and debugpy's and js-debug's launch modes bind ephemeral ports of their own. So a sandboxed
session gets a block of ports and its launch configuration becomes an attach the hub sets up
(`stofn/src/ports.rs`, `debug/blocked.rs`):

- **The block** (`ports::Blocks`): 8 ports cut from 28000–29999, below macOS's ephemeral range (49152) and Linux's default
  one (32768), so the system never hands one out for an outgoing connection or a `bind(0)` (a claimed port is free but
  not held until the session's own program binds it); not 30000–32767, the Kubernetes NodePort default range. A block is claimed machine-wide: an exclusive `flock` on
  `block-FIRST` in `/private/tmp/drgnx-debug-ports/` (`/tmp/…` on Linux; made 1777, each file 0666, so every hub on
  the machine, another account's or a test hub, sees it; an existing directory that is not sticky is refused, since
  a held lock file could be deleted and its name locked again). The lock is held for the session's life and goes
  with the process. A child forked by another thread shares the locked file until it execs, so the block's drop
  unlocks it (`LOCK_UN`, which frees it for every copy) before closing: a block is free as soon as its session lets it
  go. Under it each port is bound once on 127.0.0.1, ::1 and 0.0.0.0 and let go; a block locked
  elsewhere or with a port another process holds is passed over (the macOS runner had a port of the earlier range taken now and then), and
  when none is free the session is refused, naming the range. The block goes back when the session's launcher is
  dropped. Linux's reduced tier has no loopback flag, so no blocks.
- **Whose listener:** the probe and the adapter's own bind are apart, so before the hub connects to a block port, or
  starts a program that will, it checks that every listener on it is in the process group of the adapter or program
  it started there (`ports::owned`: `lsof` on macOS, `/proc/net/tcp*` and the processes' descriptors on Linux). A
  stranger's listener ends the session with a message naming the port and process; the hub never connects to it.
  (`lsof` sees this account's processes only: another account's listener makes the adapter's own bind fail instead.)
- **debugpy:** the adapter listens for the hub on the block's first port (`debugpy.adapter --host 127.0.0.1 --port
  A`); the attach has `listen: {host, port: B}` and `subProcess`; the hub starts the program as `python -m debugpy
  --connect 127.0.0.1:B --configure-subProcess BOOL (PROGRAM | -m MODULE) ARGS…`. debugpy connects once without
  retrying, so the hub starts it once B listens, the listener checked to be the adapter's (no probe connection), and
  gives up after 30 s, stopping the adapter.
  Subprocesses connect to B too. The session sends the plan's attach, not the configuration's launch: a fork's start
  asks its launcher (`Launcher::own_start`), since a `launch` has debugpy's adapter bind a listener for its servers on
  a port of its own, which Seatbelt refuses (`couldn't create listener socket for servers: [Errno 1]`). If the program
  is never started, or starts and ends, the session's end says why (and how its stderr ended).
- **js-debug:** the hub starts `node RUNTIME-ARGS… --inspect-brk=127.0.0.1:B PROGRAM ARGS…`, which waits at its first
  line, then the adapter (`dapDebugServer.js A`), and attaches to B with `autoAttachChildProcesses` and
  `continueOnAttach`. js-debug writes its bootloader into the program's `NODE_OPTIONS` only once attached (104–166
  ms later on the macOS runner), and it answers the attach only after `configurationDone`, so the program already
  runs by then (holding `configurationDone` for the answer deadlocks): a child started before the bootloader is there
  would run without a debugger. So `packs/javascript/helpers/debug-node-preload.js`, first in `NODE_OPTIONS`, makes `child_process`'s
  spawn, fork and exec functions wait for it first (`DRGNX_DEBUG_WAIT_BOOTLOADER`, set unless
  `autoAttachChildProcesses` is off), in 5 ms sleeps between which V8 runs the inspector's messages, at most 5 s
  (measured: 128–165 ms on the macOS runner, at most 52 ms on a desktop under full CPU load); past it the child
  starts without the debugger and stderr says so.
  Children (`startDebugging`) are second connections to A. A child's `inspector.open(0)` goes through the preload
  too: it takes the block's next port, claimed with an O_EXCL file under `TMP/drgnx-debug-ports/`, and drops an
  inherited `--inspect-brk` from forked children's `execArgv`. The preload is written into each session's tmp.
- **A seventh child** (the block has six ports for children), or a child whose port another process holds, runs
  without the debugger: its inspector stays closed (the sandbox allows no other port), stderr says
  `drgnx: process PID runs without the debugger: …`, and `TMP/drgnx-debug-ports/refused-PID` records it. The program
  goes on; the children that got ports keep their breakpoints.
- TMPDIR is the session's tmp for the program (js-debug's inspector socket lands there). Its stdout is drained: the
  adapters send what it prints as output events (debugpy with `redirectOutput`; js-debug the console's calls).
- The hub owns both processes: they get the session's signals, and once the adapter is gone the program is killed.
- lldb-dap runs outside the sandbox on macOS (no task port) and delve needs `ptrace`: both are refused here.
- **Sealed (what-if forks on macOS):** `fork_seal::Sealed` claims a block from the hub's table (`ports::machine`)
  and gives `Blocked` a seal (`Blocked::sealed`) that starts the adapter and the program each through Seatbelt
  under `fork_seal::mac_spec`: the fork's spec with the block as its only `mac_loopback_ports` and each `.env` pinned
  read-only at its own place, a link to it in the tree (`link_env_files`; no mount namespace, never copied). Each
  process's environment and folder go into the spec, then `sandbox-exec` runs it. The macOS fork row of the runtime
  workflow (`debug::tests_fork_live::mac_forks_keep_to_their_port_block`) runs a Python and a JS fork while lsof
  sweeps their process groups every 50 ms: every socket has an end in one block.

The live tests (`debug/tests_blocked_live.rs`, ignored by default) run both adapters through the hub's sessions in
the adapter image: each program starts a child at once (js-debug forks on its first line), the breakpoint is in the
child, and while it is stopped every TCP listener in the container is one of the block's ports; a third gives a
js-debug program a block of three ports, so its second child runs without the debugger and says so. The block's own
tests (`debug/tests_ports.rs`) include two processes claiming in one lock directory (the test binary runs itself as
the second) and a stranger's listener on the adapter's port (`debug/tests_blocked.rs`).

## Recorded runs: probes, the stop timeline (spec §19.2)

Every session the hub starts is recorded (`debug/record.rs`, `Records`; the hub's records are made in
`debug/runs_wire.rs` from `<state>`):

- **The launch snapshot**: `begin` writes the root's tree into the checkpoints' shadow repository
  (`timeline::snapshot::take_kept`, the files as on disk, with the editor's unsaved list kept beside it) and keeps it
  as `refs/drgnx/debug/<run>`, so a past stop shows the file that ran. A Python launch gets `PYTHONHASHSEED` (the
  run's, kept in the record) so a replay hashes the same.
- **Probes** (`debug/probes.rs`): logpoints whose message is `"\u{1e}drgnx:<probe>:{<thread>}:{<expr>}"`. Python's
  thread is `threading.get_ident()` and its value `repr(expr)`; the others send no thread. Output events carry no
  thread, so it rides in the marker. `Records::output` takes those lines out of the console text and records them as
  hits. Probes are appended after the user's breakpoints in every `setBreakpoints` (a line with a user breakpoint gets
  no probe), and `breakpoints::fit` drops them for an adapter without `supportsLogPoints`, so a probe never becomes a
  stop. Caps per second (`probes::cap`): 2000 for debugpy and js-debug, 200 for the rest (which stop to probe, and
  the run says so); the rest are thinned and counted; a fork's run keeps every hit. "Probe the Result"
  (`probes::next_line`) places the probe on the next line that runs, past continuation lines, blanks and comments. A
  project's probes are kept in `<state>/debug-probes/<xxh3 of root>.json`.
- **Off the workers:** what a session's events record (its stops, steps, probe hits and end) runs on one
  `crate::disk::Ordered` of the recorder, in the events' order on the blocking pool, since it writes the run files;
  the session's own events (its frame, the views) never wait for it. What reads the runs (`debug/runs/list`,
  `debug/run/*`, forks, bisect) first waits for what is queued (`Records::written`).
- **The run file** (`debug/runfile.rs`): `<state>/debug/runs/<run>.drun`, `DRUN2\n` and a 32-byte salt, then blocks
  (u32 raw length, u32 sealed length, the sealed zstd bytes) of JSON-lines frames, 64 KB raw each; `<run>.drun.idx`
  (sealed JSON) indexes blocks, stops and each probe's hits. Each stop's capture (threads, the stack, the selected frame's scopes and variables) is cut to 64 KB:
  the last scope's variables first, then frames past the selected one, then threads. A file holds 64 MB: past that
  the oldest hits go (rewritten to three quarters), never a stop.
- **The record** (`<run>.json`, `RunMeta`) is also an Urdr entity of kind `debug_run` (`norn::write::debug`), written
  in order on one task, `recording` then `ended`. Its `start` (the launch's resolved configuration and inputs) is
  sealed on disk (`{"sealed": hex(salt, nonce, sealed JSON)}`) and left out of the entity; the rest (ids, root, times,
  size, pinned, task) stays plain, which is what retention reads.
- **Sealed at rest** (`debug/runkey.rs`, spec §19.2): one 32-byte key in the user's keyring; each file's key is
  HKDF-SHA256 of it with the file's salt; every block, the index and the start are ChaCha20-Poly1305 (`ring`) with a
  random nonce in front and the piece's name as associated data. A rewrite under the cap keeps the salt (new nonces).
  `Records::unlock` reads the key at the hub's start and before each `debug/run*` call, never making one;
  `begin` makes it on the first recording, in an unlocked keyring only. No key: `begin` records nothing and
  broadcasts `debug-recording-off {session, root, why, short}` (the timeline says `short` once per reason, "Debug:
  not recorded: no keyring", and keeps `why`, the keyring's whole answer, for the status segment's tooltip); reads answer "cannot
  be read until the keyring unlocks"; a file under another key (the keyring lost its key) answers "cannot be read";
  `prune` needs no key. The key, derived keys, salts and nonces are never logged; key bytes are `Zeroizing`.
  - **Linux**: the Secret Service's calls are made one by one over zbus 6 (tokio, `default-features = false`,
    `proxy` only; the `service` and `p2p` features are for the tests' fake), not through a client crate: the
    `secret-service` crate runs any Prompt it is handed (its `create_item`), and the hub never prompts. The calls are
    `ReadAlias("default")` (`/`: no default collection, which counts as no keyring, since making one would prompt),
    the collection's `Locked`, `OpenSession("plain")` (the session bus is the boundary), `SearchItems` / `GetSecret`,
    `CreateItem`, and `Dismiss` on a prompt handed back. Never `Unlock`, `CreateCollection` or `Prompt`:
    `debug::tests_runkey` serves a fake Secret Service on a socket pair that records every call and fails if one of
    those three is made.
  - **macOS**: the login keychain's generic password `drgnx` / `debug-runs` (`security-framework`), with
    `SecKeychain::disable_user_interaction` held around each call: locked is `errSecInteractionNotAllowed`, never a
    dialog. `debug::tests_keychain` runs on the macOS runners against a throwaway keychain (unlocked, then locked).
- **Retention** (`Records::prune`, after every run's end): 14 days, except pinned runs and runs whose task is open,
  then 2 GB per project, oldest first; a pruned run's file, snapshot ref and entity go.
- **Ordering**: `RunHit.seq` and `RunStop.index` come from one counter, so "the hits before stop k" is
  `seq < index`. `bp_hit` counts the stops at that line, this one included; `steps` are the step ops since the last
  breakpoint stop. `RunInfo` and `trait Runs` are what a fork (spec §19.3) reads.

Methods (runstav `methods::debug_runs`, the user class only: agents are refused, which is `debug.read`'s gate):
`debug/probe/op {root, op?}` (add, result, remove, edit) → the project's probes; `debug/runs/list {root}`;
`debug/run/get {run, from?, count?, current?}` → a page of stops, each probe's lane (at most 2000 hits) and `strip`,
the timeline's rows (`debug/strip.rs`, the hub's rows: a head, the stops, a lane per probe with a sparkline);
`debug/run/stop {run, stop, file?}` → the capture and the file's text from the snapshot (`not_what_ran` when it was
unsaved at the start); `debug/run/pin {run, pinned}`; `debug/run/export {run, path}` → `{path, code, bytes}` and
`debug/run/import {root, path, code}` → `{run}` (sending a run, below). Events: `debug-run {run, n, root, session, name, state, stops, hits,
thinned, dropped, stops_to_probe, outcome, stop}` at the start, each stop and the end; `debug-probe-hits {run, hits}`, batched every 50 ms.

A client draws the probe column (after the breakpoint column; a ring with a dot), the values at a line's end
(throttled to 10 a second), the strip (it only inserts the hub's rows) and past stops (the snapshot's text with the
banner, and the variables); this is lane V's V14 with the Timeline of V6. Tests: `debug::tests_probes`,
`debug::tests_record`.

### Sending a run (spec §19.7 D9)

`debug/record/share.rs`. An ended run and the files that ran (its launch snapshot's tree, as a git pack) go into one file
sealed under a key made for it: `DRSHARE1\n`, a salt, then the zstd stream in pieces of at most 1 MiB, each sealed with
ChaCha20-Poly1305 bound to its number and whether it is the last (so a piece cannot be dropped, moved or cut off). The
stream's records are a kind byte and a length: the run's record (its start opened), each frame of its file, the pack;
at most 512 MB before compression. The answer's `code` is the key in base32 (52 letters, groups of four): it is shown
once and stored nowhere, and the hub sends nothing. Import opens the pieces, puts the pack into the recipient's shadow
repository through `git index-pack --strict` (git's fsck of every object), keeps the tree as the run's ref, moves the
paths under the sender's project to the recipient's, and writes the frames into a new run file under the recipient's
keyring key. The run's record has `imported {at, n}`; it is kept 14 days from the import, and it is read-only:
`fork::check` refuses it, since its launch (program, arguments, environment) is the sender's and opening a file never
runs it. Tests: `debug::tests_record_sealed` (sent and opened), `debug::record::share` (codes, paths),
`debug::tests_fork` (refused).

A client shows the card (it takes the focus until it closes) and calls `debug/run/export` only on Write File; the
answer's code is held only in the card's state and wiped as the card closes (no undo, no auto-save, no history or
ring). Copy Code sets only the clipboard and clears it after 60 s when its sha256 is still the code's. Open Sent Run
reads the code as a password and calls `debug/run/import`, then shows the strip. A sent run's strip says "Sent" (the
run's record has `imported`), the past stop says "Sent run", and Fork from Here is refused before it asks the hub. The
card is lane V's V14. Tests: `debug::tests_fork` (refused) and the conformance rows of the export and import.

## What-if forks (spec §19.3)

A fork replays a recorded run in a sealed copy up to a point, changes a value or the code there, and runs on; the
What-if tab shows it beside the run. Linux (Gleipnir's full tier: the shim over stdio, its own loopback) and macOS
(Seatbelt with a port block, below); other hosts refuse with the reason (`fork::SEALS_HERE`).

- **The engine** (`debug/fork.rs`): `check` maps the point onto the run: a stop of the run (a stop reached by
  stepping maps to the breakpoint stop before it plus the steps since), or a line's N-th pass. Refused: an attach
  run, an adapter that needs `ptrace` (delve, lldb-dap: Gleipnir allows none), a run with no launch snapshot, a hit
  beyond the run's. A point the run took more than 60 s to reach asks first. `drive` sets a breakpoint on the point's
  line and the probes' logpoints (a plain breakpoint wins on a shared line, and the probe there is read by
  `evaluate`), reaches the line's pass (the adapter counts where it can and no probe sits on the line: debugpy's
  `hitCondition`, for js-debug a condition with a counter that V8 runs (under `Symbol.for('drgnx.forkPass')`, a key no program
  name can clash with), since its `hitCondition` pauses at every pass;
  the landing must have had the run's probe hits before it and the stack the run recorded at that stop (names and
  lines), and, where no probe hit tells the passes apart, the run's plain locals there (values without children):
  when the run recorded two or more passes of the line, only the locals that change between them (`fork::varying`:
  loop counters, accumulators), and a difference fails naming both sides; without that record any plain local, and a
  difference fails saying it may come from a source the fork does not replay, with `anyway` in the failed view (the
  editor's Fork Anyway sends `debug/fork` again with `anyway`). Only `PYTHONHASHSEED` is replayed: the clock, random
  numbers and the environment's other values are the program's own; otherwise the
  hub counts, stopping and continuing at each pass), repeats the steps, reads the thread's id
  expression, applies the change (`setExpression` when the adapter has it and the variable an `evaluateName`, else
  `setVariable`), takes the point's breakpoint away and runs until the next stop, the end, or a probe's next hit.
  Child sessions (`startDebugging`) are second connections to the same sandbox. It stops every session at the end,
  children first.
- **Probes**: the run's own (`debug/probes.rs`), each a logpoint whose message is the one the run recorded with
  (Python's value its `repr`); hits are parsed out of output events. Threads are paired by the order of their first
  hit (the id expression differs per run; JavaScript names none, on either side).
- **Comparison** (`debug/compare.rs`): "matched on N of M hits" on the stopping thread before the point and the first
  hit that differs; each probe's values after it, then and now.
- **In the hub** (`debug/fork_hub.rs`): each fork is an object of its own (`fN`), never `history/fork`. Its tree is a
  folder under the runs root, `debug-forks/FORK/w`, with the run's launch snapshot restored into it (no git branch);
  `tmp/` beside it is the session's temp. The run's configuration is resolved again from its `debug/start`, and its
  hash (`record::config_hash`: xxh3 of the substituted configuration with keys sorted) must be the run's, else the
  fork is refused (the run would not replay). A code what-if stops at `editing` with the tree's path; `debug/fork/run`
  measures what the edit changed (each file's hash against the tree as restored, `.env` files left out) and runs it.
  The run's `PYTHONHASHSEED` is replayed. The `debug-fork` event follows the fork; `debug/fork/drop` removes it and
  its folder. The hub's start removes any trees an earlier hub left under `debug-forks/`.
- **For the other debugging tools** (`debug/fork_wire.rs`): `trace(front, run, stop, env, files)` replays a run to
  one of its stops in a tree of its own and ends there (the origin trail): FILES (paths inside the tree) are written
  into it and ENV, called with the tree's path, adds to the environment before the launch; the tree goes when the
  returned `TraceTree` does. `run_in(front, run, tree, watch, limit)` runs the run's configuration, sealed, in a
  bisect slot (TREE, its links resolved, strictly under `fork_seal::slots_root`, `debug-forks/slots`) to the
  program's end, watching an exception stop at a line or a probe's values (paths relative to the project), and
  reports where the exception stopped, the values, the exit code, or that LIMIT ran out (`timed_out`, not an error).
  Both resolve the configuration again and refuse a different hash or an input the run needs; neither makes a fork
  entry or an event.
- **The seal** (`debug/fork_seal.rs`): the adapter and the program run under Gleipnir's full tier (the reduced tier
  is refused): the system, the adapter's install and the hub's own program read-only; the tree and the temp
  writable; an isolated network with its own loopback and no relay (`net.isolated.loopback` with an empty `relay`,
  allowed for this alone), so nothing gets out. The project's `.env` and `.env.*` (at its root and the
  configuration's cwd) and its `envFile` are bound read-only over empty files at their places in the tree: the
  program reads them, and they are never copied or shown. The configuration's environment values reach the launch
  and never an event.
- **The shim** (`packs/python/helpers/debug-fork-shim.py`, `packs/javascript/helpers/debug-fork-shim.js`; the hub's side `debug/fork_mux.rs`): the hub
  reaches nothing inside the namespace but stdio, so a shim in the adapter's own runtime (the hub's program and its
  folder stay closed to sandboxes) multiplexes: each message carries `Drgnx-Conn: N`; connection N is one more
  `python -m debugpy.adapter` (debugpy's sub-process sessions), or one more TCP connection to js-debug's server, which
  the shim starts on the namespace's loopback; `Drgnx-Close: N` says one ended. It is written into the fork's temp.
- **The methods** (runstav `methods::debug_fork`): `debug/fork` (the fork, or `ask` for a slow point, or `needs` for
  an input whose value was not kept), `debug/fork/run`, `debug/fork/drop`, `debug/compare`.
- **A client:** Fork from Here asks what changes and where the fork ends, the What-if tab draws each `debug-fork`
  event (values that differ marked as a warning), Open Fork finds the file in the tree, and Take Fork's Change shows
  each changed file's diff and puts the fork's text into the buffer (undoable, not saved). Lane V's V14.
- **Tests:** `debug::tests_fork` (the engine on mock adapters), `debug::tests_fork_hub` (refusals, the event from
  preparing to done, a code what-if, drop; no environment value in any event; a trace's env and files, plain runs'
  exception, probe values and time box, the slot check), `debug::tests_fork_seal` (the
  manifest, the `.env` binds, the spec validates), the mux test, and the
  live rows in `debug::tests_fork_live` (ignored by default; the adapter image, `--sandbox`): Python and JS forks
  that match 20 of 20, a clock fixture whose first difference is found, a program that cannot connect out or write
  outside its tree, a `.env` the program reads that is never in the tree, a trace whose program sees its injected
  value and file, plain runs in bisect slots, and a run recorded live and then forked.

## Debugging with an agent (spec §19.5)

A partner agent debugs beside the user through six norn tools (`norn/src/tools/debug.rs`), which a session gets once its project debugs (a launch
configuration, a live session or a recorded run; [coordination.md](coordination.md)), mid-session too;
each is a thin `CoordTool` whose call reaches the hub as `Hub::debug(sid, op, args)` with the caller's session (an
outside agent with no binding of the user's is refused, a bound one passes the same gate). The hub's half is
`crates/hub/skyggna/src/agent.rs`: `tool` maps the op to its matrix row (`action_of`) and asks the hub
(`Host::gate`; the hub's answer is `holl/src/debug_hub.rs`: it finds the session and gates the call with the
manager's gate. An Ask makes a card and the call answers "X needs the user's yes (card N)"; Never answers its reason).
Only an `Ok` goes on: a session that ended, a question nobody answers and a hub that stops all refuse. Then it
dispatches:

- `debug op=read` (`debug.read`): the sessions, a session's stop, a recorded run's summary or one stop (`Runs::capture`),
  a fork's view, or (`heap`) a stopped session's heap graph from an expression (`heap::read`, the default limits; not
  recorded, and with the stop's epoch for a later `debug op=live`). `history/*` stays the user's: no tool reads the edit history.
  A heap graph of an expression runs in the program, so it asks as `debug.live-eval`.

  **One door for every answer.** An agent reads only the sessions, runs and forks of its own project. The deny list and
  the names of secret files are asked when the answer is read: of a private file it gives no source, no values of a stop
  or a hit, and `a private file` in the place of its path; a heap of a stop in one is refused; a deny list that cannot be
  read makes the read an error. A fork's tree is written without the files that are private now. The user's own views ask
  nothing. **Limit:** a private text that the program read into a variable of a normal file cannot be known by its path.
- `debug op=probe` (`debug.probe`): adds a probe or breakpoint marked with the agent's session (`Probe.agent`,
  `Bp.agent`; `Probes::mark`, `Debug::mark_breakpoint`) and removes only its own. `debug-probes` tells the editors.
- `debug op=fork` (`debug.fork`): a value or replay what-if, marked as the agent's (`Forks::mark`, the view's `agent`).
  A code what-if is refused here: code goes through `debug op=fix`.
- `debug op=live` (`debug.live-eval` for `evaluate`, `debug.drive` for steps): carries the `epoch` of the stop the agent
  read. `still_at` checks it before and again right before the control op, so a step the user took first wins.
- `debug op=hypothesis`: an Urdr record (`norn::write::debug::hypothesis`; open, confirmed or
  rejected, with evidence), written as `agent:SID` and changed only by the agent that made it; `debug-investigation`
  `{root, hypothesis}` tells the editors.
- `debug op=fix` (`debug.fork`): `Forks::check_fix` makes a fresh tree from the run's launch snapshot, writes the files
  (relative paths inside the tree only), runs the run's configuration in it (`run_in`, `FIX_LIMIT` 120 s) and drops the
  tree. The fix is offered (`debug-investigation` `{root, fix}`) only when the predicate passes: a clean exit with no
  stop on the failure's `watch` text (`Predicate`).

A client asks the agent to explain itself (`agents/send`), shows a fix as diffs against the user's buffers and accepts
it as the agent's step (the history and undo record it with the origin `agent:SID#fix-H`), and rings an agent's marks
in the gutter and the probe column, naming the agent in the tooltip. It keeps the hypotheses (200) and fixes (20) the
events bring.

Tests: `debug::tests_agent` (each row gates its tool, the user's step wins, an agent removes only its own marks
(`may_remove`), a fix passes only a clean exit without the failure, and one that still fails is not offered
(`offer`)), the fork hub's `a_fix_is_run_in_a_fresh_tree_with_its_files` and `a_forks_view_names_the_agent_that_made_it`,
norn's `each_debugger_tool_reaches_the_hub_as_its_session`, `a_hypothesis_is_recorded_changed_by_its_agent_only` and
`debug_rows_per_preset`, and the conformance scenarios
`debug/partner-agent-under-cautious` (Never: a reason, no card), `debug/partner-agent-under-balanced` (Ask: a card)
and `debug/partner-agent-investigates` (the mock adapter, Autonomous: the agent reads the stop, cannot remove the
user's breakpoint, sets its own, which the editors get with its agent, and its step read before the user's step is
refused while its step at the new stop runs), and `debug/partner-agent-reads-heap` (the agent reads an expression's heap
graph at the user's stop). The tools' schemas are held to `BUDGET_DEBUG` (5,000 bytes; 3,791 when
it was set) in `tools_schema`.

## Which change broke it: bisect over the edit history (spec §19.6)

`debug/bisect.rs` is the search, `debug/bisect_wire.rs` the states and the methods, `debug/bisect_card.rs` the card.

- **The states** (`bisect_wire::gather`): the good state the user picked (a commit, a recorded run's launch snapshot, or
  an agent step of the streams), then everything after it, ordered by time: the commits on HEAD's
  first-parent line (`git log good..HEAD`), the agent steps of the branch's trunk (the takes whose cause names a
  session, `Store::takes`; typing is never a state), the launch snapshots of recorded runs; and last "now",
  the folder as it is (`take_kept`, ref `refs/drgnx/bisect/<id>` until the next bisect of the project). At most 512
  (the newest).
- **Their trees** (`bisect_wire::materialise`): each state is a tree in the bisect's own shadow repository
  (`<state>/hub/runs/debug-forks/slots/<id>/`, the forks' slots root: the one place in the state folder a sealed
  job's tree may be), which borrows the objects of the project's repository and of the snapshots'
  through `objects/info/alternates`, so a commit's or a launch's tree is used as it is and nothing is copied. A record
  is the history branch's base commit with every document as it was after it (`History::texts_after`) written over
  it (blobs by `hash-object`, the base's file modes kept). A state whose tree equals the one before it is dropped.
- **The search** (`bisect::Search`): `git bisect run`'s meanings (exit 0 good, 125 skip, 1–127 bad; a signal, a time
  box or a code past 127 skips). The good state runs first; when it fails too the bisect ends with `needs-good`. Then
  each round runs the states that cut the range between the last good and the first bad into equal parts, one per
  free slot (default 3, at most 8); a skipped state's neighbour is asked instead. The first bad state and the last
  good one run once more: a run that disagrees is reported as flaky. Only skipped states between them: the answer is a
  range (`skipped`).
- **Slots**: each slot keeps one folder (`slot-N`), moved from state to state by delta
  (`timeline::snapshot::restore_into`: only the files that differ are written, a file the state lacks is removed).
  The slots go when the bisect ends; the repository stays for narrowing until the project's next bisect, and nothing
  outlives the hub (the forks' sweep at the hub's start clears the slots root).
- **The predicate** (`bisect_wire::Jobs`): `test` (ARGV's exit code) or `exit` (ARGV exits with CODE: bad), with an
  optional BUILD run first (its failure skips the state), each run a sealed job in the slot's folder
  (`exec::start_sealed`, label `bisect-<id>`: an agent's sandbox with the slot its only writable folder, since the
  states may be an agent's writing; the time box `timebox_s`, default 600 s). `exception` and `probe` (Python and
  JS) run the recorded run RUN's configuration in the slot, sealed as a fork is (`fork_wire::run_in`, spec §19.3),
  watching AT (`path:line`, relative to the project): `exception` is bad when it raises there; `probe` is bad when
  CONDITION is true there once (`bisect_wire::outcome_of`). A run the time box cut, or a probe line that never ran
  in that state, skips it.
- **Narrowing** (`bisect::narrow`): the hunks from the last good tree to the first bad one (`git diff -U0`), then delta
  debugging (ddmin) over them: each set tried is the good tree with those hunks applied (`git apply --cached
  --unidiff-zero` into a temporary index), run in its own `narrow` folder.

Methods (runstav `methods::debug_bisect`, the user class only): `debug/bisect/states {root, good?}` → the states
after GOOD (`{id, kind, at, label, author?, session?, step?, decision?, record?}`); `debug/bisect {root, good,
predicate, parallel?}` → `{bisect, states, estimate: {runs, slots, states}}`; `debug/bisect/cancel {bisect}` (the runs
are stopped); `debug/bisect/narrow {bisect}`. Event: `debug-bisect {bisect, state, dots, estimate, result?, why?,
hunks?, rows}`, `state` one of `checking-good`, `running`, `found`, `needs-good`, `cancelled`, `failed`, `narrowing`,
`narrowed`, `narrow-failed`; `result` is `{first_bad, last_good, skipped, flaky, runs, diff}` (the diff at most 256
KB). `rows` is the card (`bisect_card::rows` over the bisect's events merged).

A client reads a good state and a command; the card inserts the hub's rows, and its actions are Show Step (the diff),
Revert Step (`history/revert`'s card of the step before, for an agent's step), Ask the Agent (`agents/send` to the
session that made it), Narrow and Cancel.
Tests: `debug::tests_bisect` (the search, ddmin, slots, flaky, cancel), `debug::tests_bisect_wire` (commits and records
as trees, a slot moved between them, hunks, the card).

## Where did this come from: the origin trail (spec §19.4)

`debug/origin.rs` is the trail, `debug/origin_wire.rs` the method, `packs/python/helpers/debug-origin.py` the tracer.

- **The tracer** runs inside the replayed program, so it is Python (≥ 3.12, `sys.monitoring`, PEP 669; tool id 4,
  else 3 or 1). It is written into the replay's tree (`.drgnx-origin/drgnx_origin.py` with a `sitecustomize.py`,
  first on `PYTHONPATH`) and turned on by `DRGNX_ORIGIN={"out", "root", "watch"}`: only code under ROOT is watched.
  For each code object it reads the bytecode once (`dis`): each line's stores (names, attributes, subscripts), the
  names it loads, and method calls on names. On LINE events it records the previous line's stores to the watched
  targets (a dotted question matches that attribute on any object), with the line's operand values, as JSON lines in
  `.drgnx-origin/records.jsonl`; the first line is `{"python": version}`. A method call on a watched value is a record
  of kind `call` ("changed inside `list.append`").
- **The trail** (`origin::trail`): level 1 replays to the stop watching the question; its link is the last record
  about it (`origin::link`). The link's operands that hold data (not functions, classes or modules) are the next
  level's questions (`origin::follow`, at most 6), one replay per level, at most 3 levels (`depth`).
- **Python older than 3.12** (the records file names the version and holds nothing else): the static candidates, the
  assignments to the name in the files of the stop and its stack as they ran (the launch snapshot), found with
  Hrafn's grammar (`$O.attr = $V`, `name = $V` and the augmented forms), labelled "candidates, not traced".
- **Other languages** (JavaScript, TypeScript, Go, C, Rust, Java, by the stop's file: `origin::lang_of`) have no
  tracer; their trail is traced by logpoints (`origin::probed_trail`). Per level, `origin::stores` finds the lines that
  store to each question in the stop's and its stack's files with Hrafn's grammar for the language: assignments
  (plain and compound), `$O.attr = $V` for a dotted question, and the language's declarations (`const`/`let`/`var`,
  `:=` and `var`, `let`/`let mut`, `TYPE name = …`). Each line gets one logpoint (a line takes one breakpoint) in a
  replay to the stop (`Replay::probe`, the trace with probes: `fork_hub::Forks::trace`'s PROBES go before the run's
  own, and `TraceTree::hits` holds theirs), logging what the line reads (`origin::reads`: the names and member paths
  not called) and, when what it stores is a pure read of a plain store (`origin::is_pure`: no call, `new`, increment
  or assignment), that value too, joined by the unit separator. Values are never logged by running a call again. The
  last line to log before the stop is the link, its reads the next level's questions. The card's note says what it
  cannot see (`origin::PROBED`): a store through another name, or in a file off the stop's stack.
- **The replay** is the `origin::Replay` trait, set when the hub binds (`origin_wire::ForkReplay`): a sealed trace
  of the run (`fork_wire::trace`, spec §19.3), ended at the stop, with the tracer's files written into the trace's
  tree (`origin::trace_files`) and its environment (`origin::trace_env`); the records are read back with their files
  named as the project's (`origin::read_trace`), and the tree goes. One replay per level.

Method (runstav `methods::debug_origin`, the user class only): `debug/origin {run, stop, expr, depth?}` →
`{origin}`; EXPR is a name or a dotted path. Event: `debug-origin {origin, run, stop, expr, n, state, level?, links,
note?, why?, rows}`, `state` one of `tracing`, `done`, `failed`; a link is `{level, question, target, value?, path,
line, func, operands, inside?, traced}`. `rows` is the card (`origin::rows`).

A client asks for the name under the cursor in a past stop and the card inserts the hub's rows; a link opens as a past
stop.
Tests: `debug::tests_origin` (golden trails on
`tests/fixtures/origin/stock.py` run by python3 under the tracer: three levels with attribute stores, a change inside
`list.append`, the 3.11 candidates, lenient parsing, the card), `debug::tests_fork_live`'s
`a_python_trail_is_traced_in_sealed_replays` (live: debugpy in Gleipnir, three levels through real traces) and
`a_js_trail_is_traced_by_logpoints_in_sealed_replays` (live: js-debug, `tests/fixtures/origin/stock.js`), the
stores' unit tests (JavaScript, Go).

## The heap graph (spec §19.7 D7)

The design is `docs/specs/drgnx/2026-11-13-heap-graph-design.md` in the org folder. The hub half:

- **The walk** (`heap::walk`) goes breadth first from the roots. It expands each object once through the session's
  `variables` (`heap::SessionProbe`), and a reference to an object already seen is an edge to it. It stops at
  `Limits::nodes` objects, at `Limits::depth` levels or at `Limits::within`, and counts the references left in `cut`;
  each left field keeps its own `cut`: the elements a list or map reports (`indexedVariables` + `namedVariables`),
  else 1.
  Skipped as fields: debugpy's groups (`special variables` …) and js-debug's internals (`[[Prototype]]` …). A delve
  pointer's one dereferenced child (evaluateName `(*E)`, name empty) is the object itself.
- **Identity** (`heap::Ident`, by the adapter type) comes from an expression evaluated in the stopped frame,
  `context: watch`:
  - debugpy: `id(E)`;
  - delve: `uintptr(E)` of a pointer, which needs no `unsafe` import in the program;
  - lldb-dap and CodeLLDB: `(void *)(E)` of a pointer;
  - js-debug: `heap::JS_TAG`, a tag from a hidden `WeakMap` under `Symbol.for('drgnx.ids')`. It is created on first
    use. The session's stop sequence evaluates `heap::JS_FORGET` before a disconnect that leaves the program running.
  Anything else is named by its path, so the graph is a tree. DAP's `memoryReference` doesn't serve here: the hub
  sends `supportsMemoryReferences: false`, and delve has none.
- **A frame's locals** (`heap::locals`): asked with `locals: true`, or a FRAME and no EXPR, the hub asks the frame's
  `scopes`, takes the one hinted `locals` (else the first that is not expensive, `heap::locals_scope`) and walks its
  variables as the roots. The frame is the first object, `{id: "frame", type: "frame", path: "Locals"}`, its fields
  the locals; a reference local's field points at its object like any field, so a local that is the same object as
  another's field (`shared` and `a.next`) is one card with two edges into it. The frame is the graph's one root, so
  the layout puts it alone in the first layer. An open graph of locals is read again the same way, and a recorded
  run keeps it as answered (`locals: true`).
- **The layout** (`heap_layout::layout`) is in cells:
  - a card is a type row, then up to `FIELDS_SHOWN` field rows and a "+N more" row;
  - the layers go left to right by distance from the roots, each ordered by its sources (barycentre, two sweeps);
  - an edge is straight runs from its field's row into the target card's top row. An edge back, or within a layer,
    climbs into its own lane above the cards;
  - given the last read's layout, the cards still there keep their cells;
  - a left field ends at a stub, "+N not shown" (`Stub`, one row right of its card, moved down to free cells), by
    an edge marked `cut` with no target, which the editor draws dashed.
  A client turns cells into positions plus pixel offsets for its edge primitive.
- **Open graphs** (`heap_wire::Heaps`, on `Debug`) are kept by id with the editor connection that opened them and
  the stop they were read at. A graph read again (`debug/heap {graph}`) keeps its cells and returns `heap::diff`: the
  objects added, changed and gone. At each new stop of its session (`Update::Stopped`), an open graph not yet read
  at that epoch is read again in the selected frame and sent to that editor as `debug-heap`: the same shape as the
  answer, or `{graph, session, error}`. The graphs of an ended session go at the next read.
- **Recorded runs** keep every graph read at a stop: `Records::heap` appends a `Frame::Heap {seq, stop, graph}` to
  the run file once the session's last stop matches the read's epoch. The block's index lists the frame
  (`BlockMeta::heaps`), and making room drops hits but keeps it. `debug/run/stop` returns the graphs as `heaps`, the
  last read of each graph id, so a replay or a sent run shows them with no live program.

Methods (runstav `methods::debug_heap`, the user class):
- `debug/heap {session?, frame?, expr?, locals?, graph?, limit?, depth?}` returns `{graph, session, expr, locals?, node?, nodes, cut,
  cards, edges, cuts, width, height, added, changed, gone}`: a field's `cut`, an edge's `cut: true` (its `to` empty),
  each stub `{from, field, count, col, row, width}`. It takes SESSION and EXPR (a variable's `evaluateName`), SESSION
  and LOCALS or a FRAME (the frame's locals; `expr` is then empty, `locals` true and `node` is `frame`), or GRAPH. LIMIT is 1–200 (default 50), DEPTH 1–32 (default 8).
- `debug/heap/close {graph}` returns `{closed}`.
- Event `debug-heap`: an open graph read again at a new stop, sent to the editor that opened it.

Tests:
- `debug::tests_heap`: fakes shaped like each adapter as measured, plus the time limit and the diff;
- `debug::tests_heap_layout`;
- `debug::tests_live_adapters`'s `heap_graph_*`: a ring and a shared reference on all five adapters, through the walk
  and through `heap::read`;
- `an_open_heap_graph_follows_the_stops` (debugpy): `debug-heap` at the next stops, with a changed value, then a
  new object and a gone one, while a's card keeps its cell;
- `js_debug_detach_leaves_no_hidden_map`: after a detach, the program's own `Object.getOwnPropertySymbols(globalThis)`
  no longer has the map.

A client asks `debug/heap {session, expr}` on the events connection, the one the hub sends `debug-heap` to, and shows
one graph at a time in the panel's Graph tab; on a local (a row under a scope named `Local…`, id
`v:SESSION:Locals/NAME`) it asks `debug/heap {session, locals: true}` instead, and the first answer selects that
local's card (the frame's field NAME's `to`). Cells are columns of the code font; each card has a title (the path that
reached it, then its type), then ` name … value` lines (a reference's value is its target's type), then `+N more`.
The references are edges from the field's row to the target's title row through the hub's points. A field the limit cut
(`cut: N`, no target) shows its value as a reference; its stub (`cuts[{from, field, count, col, row, width}]`) is one
row, `+N not shown`, at the cells the hub gave it, and its edge (`cut: true`, `to: ""`) ends there, dashed, with no
arrowhead. At a `debug-heap` push, the fields whose value changed since the last read are marked changed, an added
card's title says `new`, and a gone card is written once more at its old cells with a subtle ring and no edges; the
next push drops it. Closing the graph sends `debug/heap/close`. Lane V's V14.
