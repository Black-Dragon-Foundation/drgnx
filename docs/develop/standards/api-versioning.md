# The extension API

**The rule.** The extension API is one WIT package, `drgnx:api` (`crates/ext/mal/drgnx.wit`). Both hosts, WebAssembly
components and Luau, are generated from it by `mal-gen` into `sattr`; nothing binds a function of the API by hand. A
change to the package needs the version bump it deserves.

**Doing it right.**

- Edit the WIT, then run the xtask's `wit-check`: it compares the file with the one at the last `api-v*` tag (no tag, nothing to
  compare; a tag whose tree lacks the file fails). An added case, field or flag at the end of an enum, record, flags or variant
  is additive. A removed or changed item
  needs a breaking bump, and so does an added enum case, record field or flag (types must match exactly where a guest meets the host)
  and a function added to an interface the extension exports (`entry`) or an export added to the world (old guests lack it). A function added
  to an interface the host provides, a new interface, type or import is additive: from 1.0 the major and the minor version, below 1.0 (as cargo
  reads it) the minor and the patch version. Comments and docs are not the API.
- The editor implements the generated `Api` trait once; both hosts call it.
- Supported WIT: bool, the integers, floats, string, enum, a record of those (no record inside a record), a list of those or of such records (a record in a list holds no list), a variant whose cases hold nothing or one
  value that has no list in it (in Luau a table `{ kind = "case", value = payload }`), and `result<T, E>` or
  `result<_, E>` as a result, E an enum or a record. The API's error is the record `error { kind, message }`.
  `mal-gen` checks every position and refuses anything else with the WIT name.
- **Resources** (an interface the host provides may declare `resource`): the editor owns the thing, the extension holds a
  handle to it, so a 100 GB buffer is never copied into a guest (ranged reads with a limit). Supported: a constructor and
  methods whose parameters and results are the types above. Refused with the WIT name: a static function, a resource
  without a constructor, a handle as a parameter or result of any other function (a method that returns another resource
  comes with its first consumer), and a resource in an interface the extension exports. The editor implements, per resource
  `r`, `r_new` (returns its own `u64` rep of the new thing), `r_<method>` (gets that rep after the `Caller`) and
  `r_dropped` (the handle is gone: dropped, collected, or its extension unloaded; called once per handle). The extension
  never sees a rep, and the editor never sees a handle.

**Ports** (`sattr::ports`). The editor gives the API what it needs through `Send + Sync` traits: `Documents` (text
snapshots, versions, edits, cursors, rows), `Facts` (a document's project, file and hidden state, the tile's window,
what an agent may do, the settings scope of a place) and `Rights` (what one version of an extension was granted). A port
gives a value or a snapshot, never a guard. Without `Documents`, each `buffers` and `views` call is `unavailable`.

**Places.** A call into an extension carries one number. `places` answers from it: window, tile, view, document,
project, who asked, and the extensions that the call went through. A number that is 0 is absent. The export `event`
brings the result of something that the extension started (now: the answer of a question) with the same number. An
answer for a tile that is gone is `cancelled`.

**Documents and views.** `buffers.text` gives a part of the text with its version and the position of the next part;
one call reads at most 1048576 bytes. `buffers.edit` takes that version and a list of changes: all or none, one undo
step, `conflict` when the version is old, `limit` above 1048576 inserted bytes. It is an edit by the extension's own
writer, the id that the hub's writer registry gave it (`Editor::assign_extension_writer`, kind `Extension`); an
extension with no such id gets `unavailable`. `buffers.writers` names an extension's writer `ext/<name>`.
`views.projection` reads at most 10000 rows of the document that the view shows now.

**Rights** (`mal::rights`, judged only in `sattr::rights`). Each right is `read-started`, `read-project`, `change`,
`settings-read`, `settings-set`, `agents-run` or `ask`, for all projects or for a list of them, with file patterns or
setting names. What counts is what the origin, each extension that the call went through and the one that runs may
all do. What an extension may not see is `not-found`; what it sees and may not do is `refused`. A file on the deny list
is never seen. No grant lets an extension set a setting under a key in `mal::rights::CLOSED_SETTINGS`. A panel is read
only by the extension that opened it. A run by an agent names no project, so `agents-run` opens commands to agents only
when it is for all projects; the text that asks the user for the right says so.

**Off.** One flag (`sattr::Stop`) says that an extension is off; `Editor::stop_extension` sets it. A running call ends,
each call into the API is `refused`, and the extension's commands, keys, open questions, queued runs, notices, model
types and handles go. The hosts turn an extension off after `Limits.failures` calls of its exports failed one after
another (3 unless the user says otherwise). `Editor::start_extension` gives a new flag to a new host.

**Threads** (`sattr::fleet`). Each extension has its own thread, started at its first call. The thread makes the
extension's editor and host, runs `init`, and then runs the calls of its inbox one at a time. `Fleet::post` never waits
for an extension: an inbox holds 64 calls that wait, and a full one answers `busy`. Each call that is taken ends once
with an `Outcome`. A call that is not taken has the error of `post` and no outcome.

| What happens | The call that runs | The calls that wait | A later `post` |
|---|---|---|---|
| `Fleet::stop` | `failed(refused)` when it did not succeed | dropped, `refused` | `refused` |
| The editor turns it off, or its calls fail too often | its own outcome | dropped, `refused` | `refused` |
| Its host or its `init` fails | | dropped, `invalid` | `invalid` |
| A panic on its thread | `failed(internal)` | dropped, `internal` | `internal` |
| `Fleet::end` | `failed(unavailable)` when it did not succeed | dropped, `unavailable` | `unavailable` |

A thread that ends takes its extension's commands, keys and questions out of its editor. `Fleet::end` waits for all
threads together for at most the time that its caller gives. It leaves a thread that does not end, answers its call and
gives its name. If the editor turns an extension off while its thread is idle, the thread ends at the next `post` or at
the end of the fleet. The fleet does not yet put answers back into an inbox, number the requests of `ui.show`, `read`
and `commands.run`, or count the memory of all extensions together.
**Memory.** A component's limit counts all of its memories together. An extension gets 8 MiB unless the user says
otherwise.

**Who is calling.** Every `Api` method gets the `Caller` first: the extension, the call's number, the origin of the
request (an agent that has an extension act stays the agent), the chain of extensions and the place. The editor also
decides on: namespaced command ids, notice keys and ids owned per extension (and a cap of 20), no reserved keys, and
`commands.run` through the extension's door. An extension runs, describes and finds only its own commands and commands
that are open to extensions and declare what they need (`bod::Need`). Both hosts hold an extension to the same
`Limits`: Luau a step budget, a time limit and a memory limit; a component fuel, a memory limit (a `ResourceLimiter`)
and one deadline for each call (`wasm::ticker`). The deadline and a stop move the engine's epoch once, and the guest's
code then looks at both flags; nothing ticks. A panic that poisoned the API's lock stops the extension: no call after it
succeeds.
Every list is bounded by `Limits.max_list` (Luau before it reads or writes one; the component host on what the guest
sent). A guest runs only through `wasm::Guest`, whose every call arms fuel and the epoch, sets the caller and puts it
back after, as `LuauHost` does. Extension names are `[a-z0-9-]`, so the ids made from them cannot collide. A message
tells an extension what happened, and never a file path. `settings.set` takes `scoped-level` (stream, language,
document, pane) and a scope id; `ask.choose` returns a question id and the answer comes to `event`.

**Resource handles** (`sattr`, generated by `mal-gen`; the fixture world is `crates/ext/sattr/tests/wit-res`):

- Every extension instance has one `HandleTable`, held to `Limits.handles` (4096) over all its resource types. A handle is
  a slot index and a generation, so a dropped handle is never read as the one that took its slot; a slot whose last
  generation is used is retired, never reused, so a generation never wraps onto a live handle. The 4097th is refused with
  the number ("this extension holds 4096 handles, the most it may") before the editor makes anything. A handle of another
  resource type, a dropped one and one that was never issued are refused; nothing reaches the editor.
- **Luau:** `drgnx.<interface>.<resource>.new(...)` returns a userdata (generated, like the functions); its methods are the
  WIT's, `:drop()` ends it (a second use raises "the handle was dropped"). The collector drops a handle nothing holds;
  if the API is in use at that moment the editor is told with the extension's next resource call. A handle is used only
  in the state it was made in.
- **Components:** the guest's handle is wasmtime's (a guest cannot name a handle it was not given); the host maps it to the
  same table by slot index. A guest's `drop` calls `r_dropped`.
- **Unload:** `LuauHost::unload` and `wasm::Guest::unload` (also run when the host is dropped) drain the table and call
  `r_dropped` once per live handle. They wait for the API's lock, so they are never called from inside an API call.

**The Luau side** (one contract):

- Functions live in `drgnx.<interface>.<name>`, also under `drgnx.<package>_v<version>.<interface>.<name>`;
  `drgnx.api_version` is the package version. Every table is read-only to scripts.
- An integer must be whole and in range; a 64-bit one exact up to 2^53 (Luau numbers are doubles): anything else is
  raised as an error, never rounded. A result above 2^53 is an error too.
- An API failure (`result<_, E>`) is returned, never raised: `nil, error` (a table `{ kind = "refused", message = "…" }`); success is the value (or `true`) alone. A
  misuse (wrong argument, a busy API) is raised. A script's function that breaks the contract (`true, "kind"`, a lone
  `nil`, an unknown kind or a missing message) is refused, never read as success.
- A call from inside a call is refused with an error, never a deadlock; a panic in the API poisons its lock and fails the extension (no call after it succeeds, nothing recovers the lock).

**Enforced by:** `wit-check` in CI, and the scan rule `no-hand-luau-binding` (an `impl … UserData` anywhere but
`sattr`). Owner: `sattr`. Conformance: `crates/ext/sattr/tests/conformance.rs` (every function of the world is bound,
from an independent read of the WIT).

**Why.** Two hosts bound by hand drift apart, and an API without a version cannot be kept compatible.
