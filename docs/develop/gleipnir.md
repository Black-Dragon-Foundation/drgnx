# Gleipnir: the sandbox

Gleipnir is the Rust sandbox in `crates/hub/gleipnir` ([runtime.md](runtime.md#crate-names)). It runs a program
inside a boundary the kernel enforces: bubblewrap with Landlock and seccomp on Linux (the full tier), Landlock and
seccomp alone (the reduced tier), or Seatbelt on macOS. It is self-contained: the caller passes every path, name and
port, and nothing in gleipnir names a drgnx directory or reads a drgnx variable. The hub runs every agent session in
it ([hub.md](hub.md#session-start-lock-sandbox-and-matrix)); the sandbox's wider design is in
[sandbox.md](sandbox.md).

Each section below is written by the task named in it.

## Using it

One API runs a command in every backend (`gleipnir::backend`, re-exported at the crate root):

1. `Sandbox::detect(tier, helper, bwrap_override)` picks the backend for a `Tier` (`Full` or `Reduced`):
   - Linux, full: bwrap ≥ 0.12.0 from a root-owned path ([The bubblewrap argv](#the-bubblewrap-argv)). Without one
     the full tier is **refused; it never falls back to the reduced tier**, which only the caller chooses (phase 6:
     a job's opt-in). `bwrap_override` is passed only by Ratatoskr's `test-hooks` code and is held to the same
     root-owned rule.
   - Linux, reduced: the inner helper alone. Both Linux tiers also need a seccomp filter for this architecture.
   - macOS: Seatbelt (a root-owned `/usr/bin/sandbox-exec`), whatever the tier. `Sandbox::with_mac(MacContext)`
     gives it the developer dir; gleipnir reads none itself. The hub gives the active one
     (`draugr::git::developer_dir()`: xcode-select's root-owned link, by its true name), an Xcode's too, though
     draugr refuses that one's git.
   - Anything else (Android among them): refused (`BackendKind::None`).

   `helper` is an `InnerCommand`: the helper binary's path outside, its `inner_args` (`sandbox-inner`), its
   `relay_args` (`relay`) and its `browser_host_args` (`browser-host`).
2. `gleipnir::validate(spec, &ctx, sandbox.target()?)` checks the spec for that backend's `Target`.
3. `sandbox.prepare(valid, command, browser_hub)` returns a `Prepared { invocation, status, layers, browser }`.
   `browser_hub` is the browser host's end of a socketpair the caller made (it keeps the other end), given exactly
   when the spec has a `browser`, else `None`; a mismatch either way is `Malformed`. Nothing is spawned; the
   full tier's sources are opened here, so what was checked is what gets mounted. `Invocation` is the program, its
   args, its exact environment, its cwd, the fds to pass at fixed numbers, and `new_session`:

   | Backend | Program and args | Env | fds | `new_session` |
   |---|---|---|---|---|
   | bwrap | bwrap's argv, ending `-- /run/gleipnir/helper sandbox-inner --spec-fd 3 -- CMD…` | none | 3 the inner spec (sealed memfd), 4 the status pipe's write end, 5 the browser's socketpair end (only with a browser), 6… the binds | no (bwrap's `--new-session`) |
   | reduced | `HELPER sandbox-inner --spec-fd 3 -- CMD…` | none | 3, 4 | **yes**: the helper calls `setsid()` itself, which a process-group leader cannot |
   | Seatbelt | `sandbox-exec -f PROFILE CMD…` or `-p TEXT CMD…` | the spec's | none | no |

   The program's environment travels in the inner spec, never in argv. The relay is `/run/gleipnir/helper relay …`
   under bwrap and the helper's own path in the reduced tier. `status` is the read end of the status pipe; its only
   write end is in `invocation.fds`, so it moves into the spawn and is gone once the spawn returns, and EOF means the
   helper (or bwrap before it) failed (review S6). Seatbelt has no status line: `layers` is
   `LayersReport::seatbelt()` at once.
4. The caller spawns the invocation from one long-lived thread (Ratatoskr: `draugr::spawn_pinned`, with `pass_fds`
   and, for `new_session`, `setsid` before exec instead of a process group of its own) and reads
   `gleipnir::read_status(status, stderr_tail, deadline)`, or with `Prepared::browser` set
   `gleipnir::inner::read_status_for(status, stderr_tail, deadline, true)`, which also refuses a status that does not
   report the browser host. On a refusal or a timeout it kills the process group.

`prepare` has one signature under every feature set (a feature only adds, never changes a function). With the
`test-hooks` feature, `prepare_with_hooks` also takes `TestHooks { landlock_omit, abi_cap, browser_argv }`, which goes
into the inner spec (Task 15's rows `landlock-layer-2` and `landlock-below-required-refused`). A release build has
neither the type nor the function.

**What the reduced tier refuses besides.** Without a mount namespace nothing can be laid over a file, and Landlock
only ever adds rights, so a `hide` entry inside a root the reduced tier grants (a read, write or session root, a
system root, the helper) is refused (`Malformed`), never left readable. A hide outside every granted root is
unreachable anyway and passes.
This stays a refusal (decided, GL-T13-1): honouring it would mean granting the root's children one by one, which
works for a read root but leaves a write root (the worktree) unable to create a file at its top, and dropping the
hide would leave `.env` readable. A task folder with a `.env` hide therefore runs in the full tier, or after the file
is moved out of the folder.

**Relay ports.** `backend::relay_ports(tier, wanted)` gives one session's ports. The full tier's network namespace
is the session's own, so `wanted` (3128, 3129) is used as given. The reduced tier's relay binds on the host's
loopback, where another session's relay may hold the same port, so it gets free ports from the kernel, held all at
once so they differ from each other and from every port bound now (GL-T8-3). A port taken by someone else between
the call and the relay's bind fails that run; it is never shared. The program's `HTTPS_PROXY` must name the ports
this returns.

### Ratatoskr's side

`crates/hub/dromi/src/lib.rs`:

- `context(env)` is the `Context`, every path taken to its true name on disk (a link resolved; a path that does
  not exist keeps the true name of its deepest existing ancestor):
  - `closed`: drgnx's data, config, cache (the package cache a sync installs from) and state dirs; every socket dir a hub may use (`<runtime>/drgnx`,
    `<state>/hub`, `<tmp>/drgnx-hub-UID`); `DRGNX_DIR`; Emacs's server dirs (`<tmp>/emacsUID`, `/tmp/emacsUID`,
    `<runtime>/emacs`); and the helper binary's own dir (review M12), so no write bind can replace the helper;
  - `user_sockets`: `SSH_AUTH_SOCK` and the D-Bus session bus's `unix:path=` (and `runtime=yes`);
  - `run_parents`: `runstav::paths::session_parents`, `<socket dir>/s` and the fallback `<tmp>/drgnx-hub-UID/s`
    (a session's dir is `s/SID/`, never the backend's `hub-HASH.d/`); `program_dirs`: the absolute `PATH` entries;
    `env_deny`: `DRGNX_DATA_DIR DRGNX_CONFIG_DIR DRGNX_AGENT DRGNX_HUB_SERVE_SOCKET DRGNX_HUB_PARENT_PID
    DRGNX_HUB_SERVE_SECRET`.
- `helper()` is this binary (its path resolved at start) with `sandbox-inner` and `relay`.
- `to_draugr(invocation)` is the `draugr::Spec` (stdin `/dev/null`, the fds as `PassFd`s, `new_session`). An agent
  session's launch (`launch::spawn`, `spawn_plain`, `spawn_chat`) gives the program a stdin pipe instead
  (`launch::with_stdin`): the hub speaks ACP on its stdin and stdout. A job's stdin stays `/dev/null`.
- A session with the agent browser (`SessionShape.browser: Option<BrowserShape>`, decided by
  `sandbox::browser_for`: the `browser` cell not Never, the `Bwrap` backend, Landlock ABI ≥ 9, a program found;
  [hub.md](hub.md#a-session-with-the-browser)). `session_spec` adds the relays `CDP_PORT` 9222 → `cdp.sock` and
  `WEB_PORT` 3130 → `web.sock` after the proxy's (and the gateway's), the local ports to `extra_tcp_ports`, the
  program's folder (outside `/usr` and `/opt`) and `/var/cache/fontconfig` to `read` and to the browser's
  `extra_read`, the two endpoint variables (the hub's alone: the lock's and an editor's are dropped), and
  `Spec.browser` (`own_dir` `/tmp/drgnx-browser`, `host_args` `--headless-shell` or `--full` and `--max-message N`).
  It never carries `WAYLAND_DISPLAY`, `DISPLAY`, `XDG_RUNTIME_DIR` or a `/run/user` path. `launch_on` makes the
  socketpair: the host's end to `Sandbox::prepare`, the hub's end in `Launch.browser`; the caller reads the status
  with `inner::read_status_for(…, browser)`. `context` opens `<data>/browsers` inside the closed data dir, where
  `drgnx browser install` puts its downloads.
- Agent sessions (`agents/launch.rs`, `sandbox::session_spec`; Task 10): `launch::spawn(sb, plan, req)` for a worker or
  manager, `launch::spawn_plain(sb, plan, sid)` for a chat with no project and `launch::spawn_chat(sb, plan, sid,
  project)` (`sb`: the sandbox `launch::detect` found, asked once for a launch) for a chat in a project (`launch::kind(role, cwd, scratch)` picks: the cwd is the scratch dir → plain; else a chat →
  project chat; else the worktree launch, which refuses a chat) return a `Launch { spec, status, layers }`:
  the `draugr::Spec` of the lock's argv inside Gleipnir, and the status pipe the caller reads with
  `gleipnir::read_status` after spawning (an unread status means the start is unknown: kill the session). No path
  starts a session unsandboxed. The spec:
  - writable: the worktree (a chat: its scratch dir `<tmp>/drgnx-scratch-UID/SID`, not in the session dir, which is
    read-only and takes nothing else); no home, no other login dir; `HOME` is told but unreadable beyond it;
  - the CLI's own login dir (`LaunchPlan.login_dir`, for that CLI alone) is never shown itself: your own CLI runs and
    loads what is in it (settings and hooks, commands, skills, plugins, shell snapshots), and it holds the keys of
    your CLI's daemon and live sessions and every project's transcripts. Only the entries `lock::login_entries` names
    are, each that exists, as the CLI uses it: what it loads in `read` (Claude's `settings.json`, `CLAUDE.md`,
    `agents`, `commands`, `skills`, `plugins`, `output-styles`, `keybindings.json`; Codex's `config.toml`,
    `AGENTS.md`, `prompts`, `skills`, `rules`), an entry that is a link read at its true name and, on the full tier, bound read-only
    at the link's path (`sandbox::read_login_entry`); the token file and the CLI's state in `write` (a missing folder
    made 0700 first, never through a link, and a link there left out): Claude's `.credentials.json` and `todos`,
    Codex's `auth.json` and `log` (a file bind or Landlock file rule; a token file is
    rewritten in place, not renamed over). Codex's `sessions` holds all of that CLI's sessions,
    yours too (`LoginUse::Own`): on the full tier an rw bind of `<scratch>/login/NAME` takes its place, elsewhere
    it is not shown. Claude's folder for the cwd,
    `projects/<the cwd, each non-alphanumeric UTF-16 unit as ->` (`lock::claude_project`; none past 200 characters, where Claude Code adds a hash), is writable when the cwd is the
    session's own (a worktree, a plain chat's scratch). A project chat's cwd is your project, whose folder holds your
    transcripts and auto memory: on the full tier (`sandbox::login_grants`) an rw bind of `<scratch>/claude-project`
    covers it, elsewhere nothing is granted;
  - a chat in a project: the project (its true name: no trailing slash, links resolved) is its cwd and is
    read-only (`read`), never in the write set; nothing in it can be written, so its git folder's hooks and config are
    out of reach too, and the lock's protected paths are not pinned (nothing is made in your project). A linked
    worktree's (or a submodule's) git folders outside the project (`launch::outside_git_dirs`: the common folder from
    `.git`'s `gitdir:` and its `commondir`, as `sandbox::git_dirs` resolves them) are read-only as well, so `git log`
    and `git diff` work; a `.git` file whose folders do not resolve refuses the launch. The hub's own
    `fs/write_text_file` for such a chat refuses every path (a brainstorm's design document excepted), since the hub
    writes outside the sandbox;
  - the lock's `protected_ro` paths are read-only binds (a pin inside the writable root: the full tier only, as for
    [your settings files](#ratatoskrs-side));
  - network from the matrix's Network cell: `ProviderOnly` and `ProviderAndPackages` are isolated with the relay to
    `<session dir>/proxy.sock` and `HTTPS_PROXY`/`HTTP_PROXY`/`ALL_PROXY` set (the proxy's allowlist is what differs;
    the hub binds the session's proxy there before the spawn, [hub.md](hub.md#the-sessions-provider-proxy-proxysock));
    `Open` shares the host network. A chat is always provider-only. A plan on the gateway's socket
    (`LaunchPlan::gateway`, a gateway profile) gets a second relay port, `GATEWAY_PORT` 3129, to
    `<session dir>/gateway.sock`, with `ANTHROPIC_BASE_URL` on it (the plan's own is dropped) and loopback in
    `NO_PROXY`/`no_proxy`; with an open network such a plan is refused;
  - the session dir (`run`, read-only) is made by the spec itself (`paths::make_session_dir`, which leaves one that
    is there alone), since validation requires `run`'s source to exist and a new session has none yet: `agents/start`
    and `agents/probe` build the spec before anything else uses the id (`agents/start` opens the session's MCP
    socket, `mcp.sock`, which also makes the dir, just before it prepares the launch, and closes it when the launch is
    refused). The sockets the spec names (`hub.sock`, `proxy.sock`, `gateway.sock`) need not exist at the start: the dir is bound, not each socket, and the relay connects per
    connection. A launch that is refused removes a session dir it made; the probe removes its own when it is done;
  - the user's toolchains read-only (`sandbox::toolchain`, [Toolchain roots](#toolchain-roots)): the roots the
    `PATH` entries lead into, with the program's own folder counted as one (a link there leads to its install:
    `~/.local/bin/claude` → `~/.local/share/claude/versions`), each passed through `readable`, drgnx's data dir and
    checkout excluded, and `hide_list`'s credential files hidden (the reduced tier leaves a root holding one out
    instead). The program is the profile's command looked up on `PATH` (or its absolute path), its folder taken to its
    true name and its file name kept, and the launch runs it by that path. It is refused, naming the path, when it is
    not found or the sandbox would not show it or its link's target: outside every root, the session's own reads and
    writes and the system's trees: what the sandbox really reads (bwrap's `/usr`, `SYSTEM_READS` and the `USR_MERGED`
    top-level dirs, which a host without a merged `/usr` binds as they are; the reduced tier's `REDUCED_SYSTEM_ROOTS`;
    Seatbelt's `SYSTEM_READ` without `SYSTEM_HIDDEN`, so on macOS `/bin/sh`, Homebrew's `/opt/homebrew` and
    `/usr/local` pass, while MacPorts' `/opt/local` or an app bundle under `/Applications` is refused: deny-default
    shows nothing else outside the home). A
    mise shim is refused so: it runs mise, which needs its config, and the shims folder is no root. `session_spec`
    returns a `SessionSpec { spec, program }`;
  - the tier whose check passes (`launch::detect`: [the check](#the-check), the doctor's, run once per hub while it
    passes): the full tier, else the reduced tier; neither: refused with the full tier's reason and fix (so a bwrap that
    is installed but cannot run, as in a container without `unmask=ALL`, never gets picked). `launch::launch` and the
    `spawn*` functions are async for it; the check runs on a blocking thread with a runtime of its own.
- `drgnx relay --parent-pid PID [--ready-fd N] (PORT=SOCKET | fd:N=SOCKET)…` runs [the relay](#the-relay-task-11).
- `drgnx sandbox check` and the doctor's `sandbox` section run [the check](#the-check); `sandbox::run_probe`
  spawns its probe, and `sandbox::check_blocking` gives it a runtime of its own. On the reduced tier both add
  `sandbox_settings::REDUCED_CANNOT_PIN` (the text line, and `pins_note` in the JSON; null elsewhere).
- Your settings files (`crates/hub/dromi/src/sandbox_settings.rs`, unified settings design §13), for phase 6's job
  spec builder, which does not exist yet: it will add the first to its `Context.closed` and the second to its
  spec's `binds`:
  - **The closed list.** `closed_config_targets(config_dir)` is the true path of `settings.toml`, `machine.toml`,
    `config.el`, `custom.el`, `described.el`, `projects/` and `workspaces/` in the config dir. Each name is taken as
    Emacs loads it: `..` collapsed first, as `expand-file-name` does, then every link followed as the kernel does, a
    dangling one too (a stow link whose target is not there yet names the place it would be made), 40 links at most
    (more: left out). Each entry of `workspaces/` that is a link adds its target too, and so does each one in
    `projects/` and `projects/<id>/` (an unfolded stow tree links the files one by one). The config dir itself is
    closed already; these entries close the places links lead to, so a write root that holds one is refused as
    `ExposesUser` in every tier.
  - **The pins.** `settings_pins(write_roots)` is `Bind { mode: Ro, source: p, dest: p }` for the existing `.drgnx`
    at the top of each write root, once each. bwrap binds them after
    the roots (read-only mounts over the writable root: a write is EROFS, an unlink or rename EBUSY); Seatbelt denies
    their writes in every case of the name. A missing one is not pinned (bwrap cannot bind it); one that is a link is
    pinned at its target when that lies in a write root, else not at all (it is not writable); the link itself, like a
    missing file, stays replaceable. The reduced tier has no mount namespace and Landlock only adds rights, so a pin
    there does nothing: the review gate (workspace trust) guards those files, and the check says so.
- `drgnx sandbox run --spec FILE --result FILE [--tier full|reduced] [--bwrap PATH] [--pause-before-spawn FIFO]
  [--landlock-omit PATH]… [--landlock-abi-cap N] [--settings-guards] [--browser-probe ARG]… -- CMD…` exists only with
  `test-hooks`, for the escape rows. `--settings-guards` applies both settings guards above, as a job will.
  `--browser-probe`, one per argument, puts the probe in the browser host's place (the `TestHooks::browser_argv` hook:
  the rest of the browser plan, its layer and filter, stays): the spec must have a `browser`, and the run makes the
  socketpair, passes the host's end and holds the hub's end until it is over. It
  detects, validates the spec against `context`, prepares, and with `--pause-before-spawn` writes `opened` to the
  FIFO once the sources are open and waits for a line back. It spawns through `draugr::spawn_pinned` (stdin
  `/dev/null`, the child's stdout passed through, its stderr's tail written once it has exited), reads the status
  line within its deadline, waits, and writes `{"refused": null|{rule, path, message}, "layers": …, "exit": N}` to
  `--result`. A refusal exits 3, otherwise the child's code; rows judge by the result file alone, since a child may
  exit 3 itself.

## The private view

A chat in a project reads its project on Linux through a read-only FUSE file system (`gleipnir::view`, mounted by
`gleipnir::view::serve` with the `fuser` crate) that the sandbox binds at the project's path. The hub starts one process
for it for each session (`drgnx private-view serve --root R --at A`, `skyggna::private_view`) and ends it with the
session (`einherjar::view_server`). The project's `.git` folder is bound as it is, so git stays fast.

- **At each open** the process opens the file with no link followed, takes the path of what it opened and asks the rule:
  the names of secret files (`stig::secret`) and the user's deny list, which the hub gives it (`SharedDeny::of_hub`, one
  look through the hub for each question). No word from the hub, or a list that cannot be read, refuses the open.
- **The kernel keeps no permission.** Each open and each listing asks. A folder's name is kept for 1 s, and a file's
  name and attributes for 100 ms: an open drops them when the size or the time on the disk differs from what the kernel
  was told, so no read is cut short. A `stat` alone can be 100 ms old, and a descriptor that is open while its file
  grows finds the new end up to 100 ms later. On a change of the list the process drops the text of the open files;
  names and sizes of private files show in any case.
- **One owner.** The session owns the view. When the process ends by itself, the hub ends the agent's program. The start
  of the hub removes every view that an earlier hub left below the runtime folder.
- **No view, no chat.** Without the full sandbox, `/dev/fuse` or `fusermount3`, or with a deny list that cannot be read,
  a chat in a project does not start.

On macOS there is no view. The spec has `private`: patterns below one folder that the profile refuses, with every clone
of a file below that folder (the pure code; a chat does not use it yet).

## The spec

`gleipnir::Spec` (`src/spec.rs`) says what a sandboxed program may see, as plain data. Its JSON form refuses unknown
keys at every level (a misspelt `hide` is an error, never "nothing hidden"); a missing list is empty; `chdir`, `net`
and `layers` are required. A *source* is a path on the host, given as its true name; a *dest* is where a bind is
seen inside.

| Field | Type | What |
|---|---|---|
| `read` | paths | read-only at the same path inside; one that does not exist is dropped after validation |
| `write` | paths | read-write at the same path inside; must exist |
| `hide` | paths | hidden inside (a file reads empty, a directory is empty); one that does not exist is dropped |
| `sockets` | paths | the Unix sockets the program may connect to; each lies inside `run`'s source |
| `binds` | `{mode, source, dest}` | `mode` is `"ro"` or `"rw"`; the dest may differ from the source only under bwrap |
| `home` | bind or absent | the program's home, bound with its own mode (a home asked `ro` stays read-only) |
| `run` | bind or absent | the session's dir: one session's socket dir, always `ro` |
| `env` | `[[name, value], …]` | the program's whole environment; it travels in the inner spec over a sealed memfd, never in argv |
| `chdir` | path | the working directory, as a path inside |
| `net` | `"shared"`, `"none"` or `{"isolated": {"relay": [{port, socket}], "mac_tcp_ports": [port], "loopback": false, "mac_loopback_ports": [port]}}` | `"none"` is no network at all, for a program that needs none (a grammar worker): Linux full tier, a new empty network namespace, no relay, and Landlock's TCP connect rule handled with no port allowed (every connect refused, the loopback's too); Linux reduced tier, no namespace, so the same Landlock rules alone (connect and bind handled, no port allowed) beside the tier's seccomp filter, which already refuses UDP and raw sockets; macOS, `(deny network*)` and no `localhost` port; `extra_tcp_ports`, a relay and a browser have nothing to reach and are refused with it. Linux isolation is a new network namespace plus the relay (loopback port inside → Unix socket); macOS allows only `localhost` on `mac_tcp_ports`. `loopback` (a debug session's, set by nothing else): the program's own loopback traffic. Linux full tier: no Landlock TCP port rule, the namespace alone isolates; macOS: `localhost` bound, accepted and connected to on `mac_loopback_ports` only (the hub picks them free), Unix sockets bound, accepted and connected to under `tmp` (nothing outside it), and an Xcode developer dir's `../SharedFrameworks` read (LLDB.framework). With `loopback`, a Linux isolated net may have no relay at all (a sealed debug fork: no way out). Refused: `loopback` in the reduced tier, `mac_loopback_ports` on Linux or without `loopback`, an isolated Linux net with neither a relay nor `loopback` |
| `tmp` | path or absent | the temporary directory; required by the reduced tier, which has no private `/tmp` |
| `layers` | `{landlock_min_abi}` | the lowest Landlock ABI the run accepts; seccomp is not a field (always on) |
| `extra_tcp_ports` | ports | TCP ports besides the relay's (Landlock's port rule, never counted as isolation); the full tier only, the reduced tier grants none |
| `rlimits` | `{address_space, data, cpu_seconds, open_files, file_size}` (each a number or absent) or absent | caps on the program, set by the inner helper just before it execs it (so the relay and the browser host it started are not held), soft and hard alike, so the program cannot raise them: `RLIMIT_AS` (bytes), `RLIMIT_DATA` (bytes), `RLIMIT_CPU` (seconds; the kernel kills the program with `SIGXCPU`), `RLIMIT_NOFILE`, `RLIMIT_FSIZE` (bytes of the largest file); `RLIMIT_CORE` is one byte (`draugr::cores::CORE_LIMIT`) for every program the helper runs, whether the field is present or not: not 0, which a piped `core_pattern` (systemd-coredump) reads as "no limit" and writes the whole core, seconds of disk I/O for a crashing untrusted library. A cap of 0 is refused (`Malformed`), and macOS refuses the field: it has no helper to set the caps, and one that is not enforced is not offered. Tests: `ratatoskr`'s `sandbox_inner` (the limits read back, an allocation over the cap stopped, a spinning program killed, a cap the kernel refuses is exit 125) and the escape rows `rlimits-cap-the-program` (both tiers) |
| `trace` | `"off"` (the default, left out of the JSON), `{"per_step": {"socket"}}` or `{"tree": {"socket"}}` | seeing the files the program's shell steps open ([sandbox.md](sandbox.md#seeing-the-files-a-shell-step-opens)); the socket must be one of `sockets`; `per_step` needs the full tier, and macOS refuses both (`Malformed`) |
| `browser` | `{program, own_dir, web_port, local_ports, extra_read, host_args}` or absent | the agent browser's host, forked by the inner helper under a layer of its own ([The inner helper](#the-inner-helper), step 6b). `program` is the Chromium binary, `own_dir` its dir (`/tmp/drgnx-browser`), `web_port` the web relay's port, `local_ports` the agent's servers it may reach, `extra_read` more read roots of its layer, `host_args` the browser host's own flags (never a secret). The full tier only in phase 1 (rule 12) |

`gleipnir::validate::validate(spec, &ctx, target)` checks a spec for one `Target` (`LinuxBwrap`, `LinuxReduced`,
`Macos`) against a `Context` and returns a `ValidSpec` or a `Refusal { rule, path, message }`. Only a `ValidSpec`
reaches a backend: it is not `Deserialize`, has no mutable access, and only `validate.rs` can make one (its
constructor takes a token whose field is private to that file). The `Context` holds the caller's facts, all true
names: `home`, `closed` and `open_inside_closed`, `user_sockets`, `run_parents` (where session dirs are made),
`program_dirs` (the caller's `PATH`) and `env_deny`. Gleipnir names none of them itself; a context path that is not
absolute and canonical refuses the spec (`Malformed`), so a sloppy context never weakens a check. Context paths are
looked up too (GL-T2-2): one that exists must be its own true name, and one that does not must have a true-named
deepest existing ancestor, as a spec's own paths must; a home given through a link is `Malformed`, and so is a home
of `/` (no home known: its secret dirs would be `/.ssh` and so on, never the user's; gate review M16).

## What is refused

The rules apply in this order, each over the whole spec, and the first that applies wins (`validate::Rule`). On macOS, path comparisons ignore case (APFS does), which can
only refuse more. On a case-insensitive volume, macOS's `realpath` gives an existing path's stored case, so a path
spelled in another case than its existing part is refused by rule 1 (a context path: `Malformed`); the fold catches
the parts that do not exist yet. macOS's own links count like any other: `/tmp` is `/private/tmp` and `/home` is
`/System/Volumes/Data/home`, so a no-mount dest under `/home` is refused.

1. **`NotUtf8`, `NotCanonical`.** Every path is UTF-8, absolute, free of NUL and newline, and has no `//`, no `.` or
   `..` component and no trailing slash: otherwise a prefix check can be talked past. Every host path (the sources,
   `hide`, `sockets`, and on the targets without a mount namespace also `chdir`, the dests and the relay sockets)
   equals its `canonicalize`, so a link anywhere in it is refused (Silverblue's `/home` → `/var/home` included: the
   caller passes the true name). For a path that does not exist, its deepest existing ancestor must be its own true
   name, since a link above a missing tail would widen every check below. A dest under bwrap is a place in bwrap's
   new root, not the host's, so only its form is checked here; links on the dest side are the argv's concern.
2. **`ExposesUser`.** No source (`read`, `write`, `binds`, `home`, `run`, `tmp`) is or holds the home, a user's
   socket, a `closed` entry or a system one (`/proc`, `/sys`, `/dev`, `/run/user`, `/tmp/.X11-unix`,
   `/tmp/.ICE-unix`). Read-only counts: a read of `~` is every key in it.
3. **`Closed`.** No source lies inside a closed entry, unless it lies strictly inside an `open_inside_closed` entry
   that is itself inside that closed entry: only this job's dir opens the state dir, never the dir itself, its
   neighbours or another job's (SB-T3-6). The system dirs open for nothing. `run`, when it is one session's dir, is
   left to rule 5.
4. **`SecretDir`.** No source is, holds or lies inside a credential dir of the home (`.ssh`, `.gnupg`, `.aws`,
   `.config/gh`, `.netrc`, browser profiles, …; macOS adds `Library/Keychains`, `Library/Cookies`, `Library/Mail`
   and the rest; SB-T4-2). A read of `~/.config` is refused, because it holds `~/.config/gh`.
5. **`SessionDir`.** `run`'s source is a direct child of a run parent: one session's dir. No other source is, holds
   or lies inside a run parent, not even a sub-path of `run` (a live agent could swap it for a link). Every
   `sockets` entry lies inside `run`'s source.
6. **`ProgramDir`.** No writable source (`write`, `rw` binds, `home`, `tmp`) is or holds a dir of the caller's
   `PATH`: the agent could plant a `bwrap` or a `git` there, and the caller would run it unconfined.
7. **`Missing`.** `write`, `binds`, `home` and `run` sources exist. (`read` and `hide` entries that do not exist pass
   the rules like the others and are then dropped; `tmp` may be made later.)
8. **`Malformed`.** An env name that is not `[A-Za-z_][A-Za-z0-9_]*`, or a value with a NUL; a port that is 0;
   `landlock_min_abi` above 9; **the floors**: `LinuxBwrap` below 1, `LinuxReduced` below 9 (only ABI 9 controls
   connecting to pathname Unix sockets, and without a mount namespace ABI 6–8 would leave the hub socket, D-Bus,
   ssh-agent and the Emacs server reachable), and `Macos` asking for any Landlock ABI; `isolated` without a relay on
   Linux; `mac_tcp_ports` on Linux; a `LinuxReduced` spec without `tmp`; a `run` asked read-write.
9. **`EnvDenied`.** An env name in `BASE_ENV_DENY` (`SSH_AUTH_SOCK`, `DBUS_SESSION_BUS_ADDRESS`, `XDG_RUNTIME_DIR`,
   `DISPLAY`, `WAYLAND_DISPLAY`, `XAUTHORITY`, `GPG_AGENT_INFO`) or in the context's `env_deny`.
10. **`DestDiffers`.** For `LinuxReduced` and `Macos` (no mount namespace) every bind's, the home's and `run`'s dest
    equals its source: a path is seen where it is.
11. **`ReservedDest`.** Nothing is mounted at, above or under `/run/gleipnir/helper`, a `RESERVED_DESTS` entry
    (`/run/gleipnir`) or `run`'s dest: not a bind's or the home's dest, not a `read`, `write`, `hide` or `tmp` path
    (those are mounted at their own path), and `run`'s dest not over the helper either. A bind over the helper would
    make bwrap exec a program that applies neither Landlock nor seccomp.

12. **`Browser`.** A spec with a `browser` runs on `LinuxBwrap` only ("the agent browser on this tier comes in a
    later phase" for the reduced tier and macOS); its `net` is isolated and `web_port` is one of the relay ports;
    no local port is a relay port, and each one is in `extra_tcp_ports`; `program` is a file under `/usr`, `/opt`
    or an `extra_read` entry; `own_dir` is `/tmp/drgnx-browser`; `host_args` hold at most 4 KiB in all, and no
    `=` value of one equals an env value of the spec (a secret never goes in an argv). `program` and `extra_read`
    are host paths for rule 1 (true names, no link), `own_dir` an inside path. A spec that passes has its
    `layers.landlock_min_abi` raised to 9: the browser layer is no boundary below ABI 9, and the agent's own layer
    is applied first, so the whole run is refused on such a kernel.

Apart from rule 11, a dest may be any canonical absolute path: only sources expose anything.

## Platforms

The platform boundary is `gleipnir::backend` (`src/platform/backend/mod.rs` holds the table) plus the three Linux layer
modules. `BackendKind` is `Bwrap`, `Reduced`, `Seatbelt` or `None`; `Sandbox::detect` picks one
([Using it](#using-it)).

| What | Where | Gate | Android |
|---|---|---|---|
| spec, validation, bwrap argv, SBPL text, hosts, relay, proxy | `spec`, `validate`, `bwrap`, `sbpl`, `net` | none: pure, built and tested on every target (the goldens run on Linux) | builds; nothing runs it |
| bwrap, the reduced tier | `backend::linux` | `target_os = "linux"` | no backend; apps get no user namespaces; fails closed |
| inner helper, Landlock, seccomp | `inner`, `landlock`, `seccomp` | body `target_os = "linux"`, an `Unsupported` stub elsewhere | the stub |
| Seatbelt | `backend::macos` | `target_os = "macos"` (and `test`, so its tests run on Linux) | not applicable |
| anything else | `backend::none` | always | a refusal |

`landlock` and `seccompiler` are Linux-only dependencies. Every `cfg(target_os)` names its Android stance in a
comment, and every chain ends in `BackendKind::None` or an `Unsupported` refusal, never an unconfined run. The rules
in `validate` follow the spec's `Target`, not the host, so the macOS rules are tested on Linux.

## Toolchain roots

`gleipnir::toolchain` finds the read-only roots under the home that the `PATH` entries need, so an agent can run
the user's compilers without binding `~`. `roots(path_dirs, home, mise_data_dir, exclude)` returns `Roots { dirs,
files }`, sorted true names. `path_dirs` must be absolute (a relative entry is skipped, and the spec validator
refuses relative paths anyway), as must the home and the exclude entries (drgnx's checkout and data dir).

A known layout gives its install root, matched on whole path components:

| Layout | Root |
|---|---|
| mise `DATA/installs/TOOL/VER/…` (`DATA` is `mise_data_dir`, else `~/.local/share/mise`) | `…/installs/TOOL/VER` |
| `~/.cargo/bin` | itself, and `~/.rustup/toolchains` where it exists (cargo's proxies run them) |
| `~/.rustup/toolchains/…` | `~/.rustup/toolchains` |
| `~/go/bin` | itself |
| `~/.nvm/versions/node/V/…` | `…/node/V` |
| npm's prefix `~/.npm-global/…`; `~/.local/lib/node_modules/PKG/…` | the prefix; that package |
| pipx `~/.local/share/pipx/venvs/APP/…`, `~/.local/pipx/venvs/APP/…` | the venv |
| uv `~/.local/share/uv/tools/APP/…`, `~/.local/share/uv/python/V/…` | the tool's venv, the Python |
| `~/.local/share/claude/versions/…` | `~/.local/share/claude/versions` |

- Each `PATH` dir inside the home, links resolved, gives its layout's root, else the dir itself.
- Each link inside it gives the root of the layout it leads into. A link into no layout gives its **target file
  alone**, when that is an executable regular file, not directly in `~`, outside the config areas, with a name that
  is not a secret file's (`stig::secret::named`). A link to a directory in no layout gives nothing.
- A link (or a `PATH` dir) into `exclude` gives nothing.
- Never a root: the home or a parent of it, `~/.local` itself, anything inside `SECRET_DIRS`; a plain dir that is
  or lies in `~/.config`, `~/.local/share`, `~/.local/state` or `~/.cache` (only a layout root may).
- A root inside another is left to the outer one; dirs outside the home are the system's reads already.

Bin dirs rather than whole tool homes keep the credentials beside them out (`~/.cargo/credentials.toml` is not in
`~/.cargo/bin`). `hide_list(&roots)` is the `hide` list for the ones inside a root, as true names:

- each existing `root/<name>` for the fixed names and places of the one list, `stig::secret::NAMES` and `PLACES`
  (`.npmrc`, `etc/npmrc`, `.yarnrc`, `.yarnrc.yml`, `.pypirc`, `.netrc`, `.git-credentials`, `.env`, `credentials`,
  `credentials.toml`, `credentials.json`, `auth.json`). The list's patterns (`*.pem`, …) do not count here: the
  certificates of a toolchain are such files;
- every file or link named like one of the dot-names among them (`.npmrc`, `.yarnrc`, `.yarnrc.yml`, `.pypirc`,
  `.netrc`, `.git-credentials`, `.env`) down to `SCAN_DEPTH` = 3 below the root (`root/x`, `root/a/x`,
  `root/a/b/x`), walking no link (GL-T3-3). The scan reads each directory down to `root/a/b` once: measured on a
  developer machine, 19 directories and 78 entries for `~/.rustup/toolchains`, and 86 and 534 for the largest mise
  install there (a JDK); three walks of the Rust root took 10 ms in all, with the cache warm. The plain
  names count only at their fixed place: `auth.json` or `credentials` deep in a package is that package's data,
  and hiding it would break the package. Deeper than 3 lies package content (`lib/node_modules/PKG/…`), whose
  dotfiles are the package author's, not the user's; the places a user's own credentials go in a toolchain root
  (`etc/npmrc`, a root-level `.npmrc`) are fixed and shallow.

The module reads paths and metadata only and has no `cfg` gate: it builds the same on every unix target, Android
included (which has no backend to use it). `readable(roots, &ctx, target)` runs every root through `validate`'s
`read` rules, as a spec's lone `read` entry, and drops each one refused or gone (GL-T3-1); the caller passes the
roots it returns. In the reduced tier a hide cannot be honoured inside a granted root ([Using it](#using-it)), so
there a root holding a credential file is refused at `prepare`; an agent session's spec leaves such a root out of a
reduced-tier spec ([Ratatoskr's side](#ratatoskrs-side)), and phase 6's job spec will do the same.

## The bubblewrap argv

The full tier runs bubblewrap, which builds the namespaces and the new root, then starts the inner helper (the
`ratatoskr` binary, bound at `/run/gleipnir/helper`), which applies Landlock and seccomp and execs the program. Three
steps (Task 7):

- `backend::linux::bwrap::find()` picks bwrap from `/usr/bin/bwrap`, `/bin/bwrap` and `/usr/local/bin/bwrap`
  (`find_in` takes the list), never through `PATH`. The first one only root can change (`eitri::trusted_program`:
  root-owned, not group- or world-writable, in root-owned directories, no link in its path) is run as `--version`,
  with an empty environment and a 2 s deadline. Its answer must be exactly `bubblewrap X.Y.Z`, at or above
  `bwrap::FLOOR` (0.12.0); anything else, a failing exit or no answer in time is refused (`Malformed`).
- `backend::linux::bwrap::open_sources(spec, helper)` opens every source of a spec validated for `LinuxBwrap`, and
  the helper, with `eitri::open_path`: no link is followed in any component, and the fd that was checked is the one
  that gets mounted. The home and `run` must be directories and the helper a regular file; `read`, `write` and
  `binds` may be either. A link met here (swapped in after validation) is `NotCanonical`, a missing source
  `Missing`, a kind mismatch `Malformed`. Each `hide` entry is lstat'ed the same way, for its kind. It also records
  the host's layout: which of `/bin /lib /lib64 /sbin` are links, and where `/etc/resolv.conf` leads.
- `bwrap::argv(spec, opened, command)` is pure (built and tested on every target). It returns bwrap's arguments and
  the fds to pass, each with its number inside: 3 is the inner spec (a sealed memfd), 4 the status pipe (both the
  caller's, Task 8), 5 the browser's socketpair end (`BROWSER_FD`, the caller's, only with a browser; bwrap hands it
  to the helper untouched), and the binds from 6 (`FIRST_BIND_FD`) upward in argv order, the helper's last.

The argv, in this order (`argv_golden_shared` and `argv_golden_isolated` pin it):

```
--unshare-all --unshare-user [--share-net] --disable-userns --die-with-parent --new-session --clearenv
--ro-bind /usr /usr
--ro-bind-try /etc /etc  (and /opt /nix /gnu /var/lib/flatpak)
--tmpfs /etc  then, per top-level host entry: --ro-bind /etc/X /etc/X, or --symlink TARGET /etc/X for a link
                  (instead of the line above, for a root a bind lands under at a path the host lacks)
--symlink usr/bin /bin   (where the host's /bin is a link; else --ro-bind-try /bin /bin; also lib lib64 sbin)
--dev /dev --proc /proc --tmpfs /tmp --tmpfs /run --tmpfs /var/tmp
--ro-bind-try RESOLVER RESOLVER                  where /etc/resolv.conf leads under /run
--bind-fd 6 HOME-DEST                            the home (--ro-bind-fd when its mode is ro)
--ro-bind-fd N READ   --bind-fd N WRITE          at their own paths
--ro-bind-fd N RUN-DEST                          the session dir, always read-only
--ro-bind-fd N DEST  /  --bind-fd N DEST         binds, in order, each with its mode
--ro-bind /dev/null FILE  /  --tmpfs DIR         hide
--ro-bind-fd N /run/gleipnir/helper              the helper, last
--chdir DIR -- /run/gleipnir/helper INNER-ARGS --spec-fd 3 -- COMMAND…
```

**A private system root.** A bind under a system-read root (`/etc`, `/opt`, …) at a path the host does not have, such as
Codex's lock file `/etc/codex/requirements.toml`, cannot be made inside a read-only bind of the host's directory
(bwrap: "Can't mkdir parents … Read-only file system"), and the host is never written. For such a root only,
`open_sources` lists the host's top-level entries (`private_roots`): the argv makes the root an empty tmpfs and puts
each entry back, a link as the same link with the same target (never followed), a file or directory as a read-only
bind of its own path. An entry that holds a missing bind path (the host's `/etc/codex`) is left out, so what the session
binds there is all it sees. An entry that is not a file, directory or link, or a listing that cannot be read, refuses
the launch with the entry's name: there is no partial root. Binds to paths that exist, and every spec without a bind
under a system root, keep the plain read-only bind (the golden argvs are unchanged). Landlock still handles writes
everywhere and grants none under `/etc`, so the tmpfs cannot be written from inside
(`a_read_only_bind_under_etc_is_never_a_write_root`).

Why each part:

- **`--unshare-all`**: new pid, ipc, uts, cgroup, network and mount namespaces. The pid namespace hides the user's
  other processes (no `/proc/PID/environ` of the hub); the mount namespace is what makes paths absent.
- **`--unshare-user`**: the user namespace for certain (`--unshare-all` only tries). `--disable-userns` needs it.
- **`--share-net`**, only for `Net::Shared`. Under `Net::Isolated` the program has its own empty network namespace and
  reaches the outside only through the relay (loopback ports inside → Unix sockets in `run`).
- **`--disable-userns`**: nothing inside can make nested namespaces (a nested bwrap, rootless podman), so this
  sandbox stays the boundary.
- **`--die-with-parent`**: the sandbox ends when the process that started it ends. That is the forking thread, so
  sandboxed spawns go through draugr's pinned spawner thread (Task 6).
- **`--new-session`**: a new session id, so no `TIOCSTI` into the caller's terminal (seccomp refuses `TIOCSTI` too).
- **`--clearenv` and never `--setenv`**: the environment starts empty, and the program's environment travels in the
  inner spec over fd 3, so no secret is ever in argv (where `/proc/PID/cmdline` would show it).
- **No `--cap-drop ALL`**: in an unprivileged user namespace the process has no capabilities, and the helper sets
  `no_new_privs`.
- **The system's reads by path**: `/usr` and the rest are root-owned, so a path cannot be redirected by the agent.
  On a merged-/usr host `/bin` and friends are links into `/usr`, recreated as the same links inside.
- **`--tmpfs /run`**: `/run/user` (the user's runtime dir: D-Bus, the ssh agent, the hub's sockets) is absent. The
  resolver's file is bound back on top of it alone, or `/etc/resolv.conf` (a link to systemd-resolved's stub on
  Fedora and Ubuntu) would dangle. Only a file under `/run` outside `/run/user` and `/run/gleipnir` is bound, and only when root or a system account alone can change it (`eitri::system_owned_file`: a regular file and every directory up to `/` owned by a uid of at most the host's system-uid boundary, none of them group- or world-writable, and no link on the path). The boundary is the last `SYS_UID_MAX` line of `/etc/login.defs` (a last line that does not parse counts as none, never an earlier one), at most 999; with none, `UID_MIN - 1`; with neither, or no readable file, 0: root alone (a host without `login.defs` gets no resolver file). The file is opened once (`eitri::pin_system_owned_file`: no link in the path, owner and mode read from the fd, the directories walked, the path opened again to be the same file) and bound by that fd (`--ro-bind-fd`), so a path swapped for a link afterwards is never followed. systemd-resolved's stub qualifies though `/run/systemd/resolve` belongs to `systemd-resolve` (decided by the user, 2026-11-14: a strictly root-only rule left every systemd-resolved host without a resolver file); a file or a directory of a login user (uid 1000 and up, `nobody` included) or one that a group or the world can write is refused, and the file is then simply not bound.
- **Every source of the spec by fd** (`--bind-fd`, `--ro-bind-fd`; bwrap ≥ 0.10). A source given by path is resolved
  by bwrap later, when an agent may have swapped a link into it; an fd is what was checked. This is Flatpak's
  CVE-2024-42472 pattern, whose full fix needed exactly these flags.
- **Each bind keeps its mode, and none is widened**: a home asked `ro` is bound read-only, `run` is read-only even if a
  spec that skipped validation says `rw`, and reads are read-only.
- **The order of the spec's binds**: the home first, then reads and writes on top of it (a task folder under the home
  shows at its path), then the session dir, then the binds, which must cover what came before (a git pin over a
  folder's `.git`), then the hides, which must cover files inside everything bound before them. A `read` inside a
  `write` is seen read-write, as the write grants (Landlock agrees: the write is a write root).
- **Hides follow the binds**: a hide is covered at its own path (where a read, a write or a system tree shows it) and,
  for every bind or home whose dest differs from its source and that holds it, at the same place under that dest. A
  directory gets an empty tmpfs (Landlock does not let the program write to it), anything else `/dev/null`, which
  cannot even be opened there: a `--ro-bind` is `nodev` (row `hides-covered`).
- **The helper last** (review S1): no later mount can cover it, and validation's rule 11 also keeps every dest off
  `/run/gleipnir` and `run`'s dest. A bind over the helper would make bwrap exec a program that applies neither
  Landlock nor seccomp.
- **The spec's `tmp` is not bound**: under bwrap `/tmp` is a private tmpfs (and a Landlock write root). `tmp` is the
  reduced tier's temporary directory.

**The floor: bubblewrap ≥ 0.12.0.** 0.12.0 fixes CVE-2026-87766 (GHSA-pxhw-h44j-8pfx, high): a link met through
`/oldroot` while bwrap sets up its mounts let a sandbox write files outside it. Its own example is this sandbox's case:
binding an agent-written folder and making mount points under it. Fedora 44 ships 0.12.0; Ubuntu 26.04's 0.11.1
dropped the backported fix again (2026-09-17), so it is refused there, with the fix text of the check (Task 12).
Fd binds do not replace the floor: the dest side of a mount (a link inside a bound folder) is bwrap's to resolve, and
0.12.0 does it with `openat2(RESOLVE_IN_ROOT)`.

There is no unit test that runs a real bwrap (review S15): containers skip it. The escape rows `linux/works`,
`bind-fd-link-swap` and `dest-link-stays-inside` (Task 15) run the argv on a real bwrap on the VM.

## The inner helper

`gleipnir::inner` (Task 8). The helper is the `ratatoskr` binary itself: `drgnx sandbox-inner --spec-fd 3 --
CMD…`. bwrap runs it as `/run/gleipnir/helper` (the full tier); the reduced tier runs it directly. It runs between
the namespace setup and the program, and it is the only code that applies Landlock and seccomp. `main` dispatches it
before any thread or tokio runtime exists.

**Its input.** An `InnerSpec` (JSON, `deny_unknown_fields`) on a memfd at fd 3, made by `spec_memfd` and sealed
against every change (`F_SEAL_WRITE | F_SEAL_GROW | F_SEAL_SHRINK | F_SEAL_SEAL`), at most 1 MiB. The helper refuses
an fd that is not sealed so. The program's environment travels here, never in argv.

| Field | What |
|---|---|
| `version` | 2; a version-1 spec (which never has a `browser`) is still read and run, and one with a `browser` is refused |
| `env` | the program's whole environment, exactly |
| `chdir` | where the program starts |
| `landlock` | the `LandlockPlan`; never optional (the floors are ABI ≥ 1 and ≥ 9). seccomp has no field: it is always on |
| `new_session` | `setsid()` before Landlock; true for the reduced tier (no bwrap `--new-session` there), whose spec is refused without it |
| `relay` | `{argv, ready_timeout_ms}` (5000), or absent |
| `browser` | `{hub_fd, argv, env, own_dir, landlock, ready_timeout_ms}` (version 2), or absent: the browser host (step 6b). `hub_fd` is 5, `argv` is `/run/gleipnir/helper browser-host --hub-fd 3 --ready-fd 4 --program P --dir D --web-port N HOST_ARGS…`, `env` is `HOME`, `XDG_CACHE_HOME` and `TMPDIR` = D and `PATH=/usr/bin:/bin`, `landlock` is the browser layer ([Landlock](#landlock)), the timeout 5000 |
| `landlock_omit`, `abi_cap` | only with gleipnir's `test-hooks` feature (the escape rows); a release build refuses them as unknown fields |

**The order** (pinned):

- **1.** Read the spec from fd 3 and close it.
- **2.** Assert one thread (`/proc/self/status`), else fail. Landlock restricts the calling thread only.
- **3.** `PR_SET_NO_NEW_PRIVS`; `PR_SET_PDEATHSIG` SIGKILL, then fail if the parent changed since the helper started.
  The parent is bwrap, or draugr's pinned spawner thread: the death signal fires when the *forking thread* exits.
  Grandchildren do not inherit it, so the reduced tier is ended by killing its process group.
- **3a.** `setsid()` when `new_session`. A helper its spawner already made a session leader is accepted; one that
  leads only a process group (`setpgid`) cannot start a session and is refused. **The reduced tier must be spawned
  with `setsid` before exec**, which also makes its pid the group's, for the kill.
- **4.** Landlock `restrict(plan, abi_cap)`.
- **5.** seccomp: `install(compile_for(native(), plan.tier))`; the reduced tier's filter adds its socket rules.
- **6.** The relay, if any: forked under both layers, exec'd with an empty environment, stdin and stdout on
  `/dev/null`, its ready pipe at fd 3 and no other fd above 2. The helper waits for exactly `ready\n` within the
  timeout; a relay that exits first, says something else or is late fails the run (and is killed). The relay's parent
  is the helper, which appends `--parent-pid` and its own pid to the relay's argv: the relay refuses to start under
  any other parent ([The relay](#the-relay-task-11)).
  Then, when the plan has `tcp_bind_ports` (the reduced tier), one more Landlock layer refuses every TCP bind: the
  relay bound its ports under the first layer, and the program gets none.
- **6b.** The browser host, if any. The helper first checks the browser layer's floor (ABI 9, against the kernel and
  the test hook's cap), that fd 5 is open, and makes the browser's own dir (0700; one already there must be a
  directory of this user's, not a link: a write root that does not exist would be skipped). Its argv and environment,
  the browser's BPF program (`compile_browser`) and copies of the fds above 9 are made before the fork, so the child
  only makes syscalls, applies the layer (the helper is single-threaded, step 2) and execs. Then it forks; in the
  child:
  1. `PR_SET_PDEATHSIG` SIGKILL, and an exit if the helper is no longer its parent;
  2. stdin and stdout on `/dev/null` (never the agent's pipes), the hub's end at fd 3, a ready pipe's write end at
     fd 4;
  3. `close_range(5, ∞)`;
  4. Landlock `restrict(browser.landlock, abi_cap)`, then `install(compile_browser(native()))`, each stacked on the
     agent's layers;
  5. `execve` of `argv` with exactly `env`.

  The helper closes its copy of the hub's end, so only the host holds it (no listening socket exists for the agent to
  race for), and waits for exactly `ready\n` within the timeout; a host that exits first, says something else or is
  late fails the run (and is killed). The browser host is the agent's child after the exec: the agent, its ancestor
  domain, can signal and trace it, and when the agent exits the death signal ends it. The layer is applied in the
  child before the exec, so no instruction of the browser host runs unlayered, and its `ready` means "layered and
  listening".
- **6c.** Whole-tree tracing, if the spec asks for it (`trace` `tree`): the helper installs the open listener on itself
  and offers it to the supervisor ([sandbox.md](sandbox.md#seeing-the-files-a-shell-step-opens)). It comes after the
  relay and the browser host, so neither is traced: a forked child keeps its parent's filters.
- **7.** One status line on fd 4, then fd 4 is closed.
- **8.** Close every fd ≥ 3 (`close_range`).
- **9.** `chdir`; `execve` of `CMD[0]` with exactly the spec's environment. A program with a `/` runs as given; a bare
  name is searched in the spec environment's `PATH` (absolute entries only).

A failure in steps 1–7 writes `{"ok":false,"error":"…"}` to fd 4 and exits 125, and nothing is exec'd. Not found
exits 127, found but not runnable 126; a `chdir` that fails after the status line exits 125 with a stderr line
only. The status line of a run is
`{"ok":true,"landlock_abi":N,"landlock":"enforced","seccomp":true,"no_new_privs":true,"new_session":B,"relay":B,"seatbelt":false,"browser":B}`
(`seatbelt` is true only in `LayersReport::seatbelt()`, the macOS report, which no helper sends; a line without
`browser` reads as false).
On other systems `sandbox-inner` exits 125 with "the inner helper is Linux only".

**Reading the status.** `status_pipe()` gives the parent's read end and the write end the spawn moves to fd 4.
`read_status(read_end, stderr_tail, deadline)` returns the `LayersReport`, or a `Refusal` with `Rule::Setup`:
- `ok: false` → "sandbox setup failed: " and the helper's error;
- EOF with no line (the helper, or bwrap before it, failed) → "sandbox setup failed: " and the first stderr line;
- a line that claims less than Landlock enforced, seccomp and `no_new_privs` → refused;
- with `read_status_for(…, browser: true)` (the spec asked for the browser: `Prepared::browser`), a line without
  `"browser": true` → refused;
- past the deadline (`status_deadline`: 5 s plus the relay's and the browser host's ready timeouts) → "sandbox setup
  timed out", and the caller kills the process group.

EOF needs every write end closed: bwrap's monitor closes its copy, and draugr's `spawn` drops the hub's.

**The reduced run path** (`backend::linux::reduced`). `inner_spec(spec, helper, relay_args)` takes a `LinuxReduced`
`ValidSpec`: the reduced plan, the spec's environment and `chdir`, a new session, and under `Net::Isolated` the relay
`helper relay_args… --ready-fd 3 PORT=SOCK…`. The relay is exec'd under Landlock, so the helper file joins the read
roots then. `prepare(inner, helper, inner_args, command)` gives the program (the helper), its argv (`inner_args…
--spec-fd 3 -- command…`), the fds (the spec at 3, the status write end at 4) and the status read end.
`Sandbox::prepare` turns it into an `Invocation` with an empty environment and `new_session` set.

Tests: `inner::tests` (the arguments, the thread check in a threaded process, the status lines, the sealed memfd,
`read_status` on EOF, in pieces and at its deadline, the test-hook fields), `backend::linux::reduced::tests`, and
`crates/hub/ratatoskr/tests/sandbox_inner.rs`, which runs the built `ratatoskr` as the helper without
bwrap: the layers reported, exactly the spec's environment, no fd above 2, `NoNewPrivs` and one more seccomp filter,
a floor refusal, the relay ready before the program (and three relay failures), an unsealed spec, the new session,
a seccomp or Landlock install that an outer filter makes fail, and the reduced run end to end (ABI 9). With ABI 9,
`a_browser_host_is_ready_before_exec`: the host holds the hub's end at fd 3 (what it writes reaches the test's end),
writes its own dir, and is ready before the program; three host failures, a version-1 spec with a browser and a
missing fd 5 each refuse the run. The `#[ignore]` `a_browser_child_is_layered_before_it_runs` (the VM; it needs
`gleipnir-probe` beside `ratatoskr`; the probe's raw attempts are `gleipnir::probe`, raw on purpose: a probe must reach
the kernel without the owner crates' guards, while the bin around it uses villa, annall, eitri and stund) runs the
escape probe as the host: `connect-unix` to `hub.sock` blocked (the
agent reaches it), `create` in the agent's write root blocked, `create` in its own dir reached. `inner::tests` and
`backend::tests` cover the wire form (`v1_spec_still_parses`, `v2_browser_roundtrip`,
`status_without_browser_is_refused_when_asked`, `browser_plan_for_a_full_spec`) and the fds
(`browser_fd_is_5_and_binds_start_at_6`, `browser_without_fd_is_malformed`); `validate::tests::browser_table` rule 12.

## Landlock

`gleipnir::landlock` (Task 5). Landlock is the second layer, after the mount namespace (full tier) or in its place
(reduced tier). It works in three pure steps and one Linux-only one:

- `plan_for(spec, tier)` gives a `LandlockPlan`: the read roots, write roots, device files that may be written, the
  roots under which pathname Unix sockets may be connected to, and the TCP ports (or none). Its `min_abi` is the
  spec's `layers.landlock_min_abi`, raised to the tier's floor, and in the full tier under `Net::Shared` to 6
  (`LANDLOCK_FLOOR_SHARED_NET`, below). The plan travels in the inner spec.
- `rules_for_abi(plan, abi)` gives the `RulesetDesc` for one ABI: what is handled (denied unless allowed) and what is
  allowed where. It asks only for rights that ABI has. An ABI above 9 gets the ABI-9 set.
- `gate(plan, kernel, cap)` is the floor. The effective ABI is `min(kernel_abi(), abi_cap, 9)`. It is refused when
  it is below the plan's `min_abi` or below the tier's floor, whatever the plan says.
- `restrict(plan, abi_cap)` runs the gate first, so a refusal restricts nothing. Then it applies the description in
  `CompatLevel::HardRequirement` mode, never `BestEffort`, and returns `Applied { abi }`. Because the description
  asks only for what the ABI has, the hard requirement decides nothing on a correct kernel; it is a backstop. A
  rule set that is not fully enforced is refused too. `abi_cap` exists for the escape rows (the `test-hooks`
  feature) and is `None` otherwise.

**The two tiers.**

| | Full (under bwrap) | Reduced (no namespaces) |
|---|---|---|
| Paths | inside paths (bind dests) | the host's own (sources) |
| Floor | ABI ≥ 1; ABI ≥ 6 under `Net::Shared` | ABI ≥ 9, plus seccomp |
| Read and execute | `/` | `/usr /etc /opt /nix /gnu /bin /lib /lib64 /sbin /proc`, `/dev/{null,zero,full,random,urandom,tty}`, and the spec's read, write, bind, home, run and tmp sources |
| Write | `write` entries, rw binds, an rw home, `/tmp`, `/var/tmp`, `/dev/shm`, `/dev/pts` (bwrap's private mounts) | `write` entries, rw binds, an rw home, the spec's `tmp`. Never the host's `/tmp`, `/var/tmp` or `/dev/shm`: without a mount namespace they are the user's own |
| Device files written | `/dev/{null,zero,full,tty,ptmx}` | `/dev/{null,zero,full}` |
| Unix connect (ABI 9) | the `run` dest | the `run` source |
| TCP connect (ABI 4) | relay ports and `extra_tcp_ports` under `Net::Isolated`; not handled under `Net::Shared` | handled: only the relay ports (`Net::Isolated`); none under `Net::Shared`. Never `extra_tcp_ports` |
| TCP bind (ABI 4) | not handled: the network namespace isolates a server inside | handled: only the relay ports, for the relay; the helper then adds a layer that refuses every bind and scopes signals and abstract sockets to itself, so the program cannot kill the relay (`forbid_tcp_bind`) |

**Per ABI.**

| ABI | Adds | How it is used |
|---|---|---|
| 1 | the first fs rights | all handled. Read and execute on the read roots. Every write right on the write roots except `make_char` and `make_block`: those are handled and never granted, since an agent has no use for device nodes. `write_file` on the device files |
| 2 | `refer` | handled; granted on the write roots |
| 3 | `truncate` | the same. `O_TRUNC` on a device ignores it, so `> /dev/null` works |
| 4 | TCP bind and connect | each handled only when the plan has ports for it: `connect_tcp` in the full tier under `Net::Isolated`, both in the reduced tier. The full tier never handles `bind_tcp`, since servers inside its network namespace must work |
| 5 | `ioctl_dev` | never handled: ioctls on ttys and pipes must work, and seccomp blocks TIOCSTI and TIOCLINUX |
| 6 | scopes | abstract Unix sockets and signals scoped: nothing made outside the sandbox can be reached or signalled |
| 7, 8 | logging, thread sync | nothing used here |
| 9 | `resolve_unix` | handled; granted only on the connect roots. A server the sandboxed program makes itself stays reachable (the kernel's same-domain rule) |
| 10, 11 | UDP rules, a restrict flag | the `landlock` crate stops at 9, so a newer kernel runs the ABI-9 set |

**Opening the rule paths.** Each path is opened `O_PATH` with `openat2(RESOLVE_NO_SYMLINKS)`, so no link anywhere
in it is followed. A missing path or a link is skipped. That only narrows what is allowed: `/bin` → `usr/bin` is
covered by `/usr`, and bwrap's `/dev/ptmx` → `pts/ptmx` by `/dev/pts`. Any other open error refuses. A path that is
not a directory gets only the rights that apply to files.

**What Landlock adds under bwrap.** Under bwrap it is defence in depth only. The mount namespace already decides
what exists. Landlock also holds if a bind turns out wider than meant, and its scopes stop abstract sockets and
signals that the namespaces do not cover.

**A shared network needs ABI 6** (gate review S3). Under `Net::Shared` (`--share-net`) the sandbox is in the host's
network namespace, and abstract Unix socket names are per network namespace: X11's `@/tmp/.X11-unix/X0` (with
`SI:localuser`, the server checks only the peer's uid, so a sandboxed program could type into the user's session) and
a `unix:abstract=` D-Bus bus would be reachable. Only ABI 6 scopes them, so `plan_for` raises a full-tier shared plan's
`min_abi` to 6, and `gate` refuses a kernel below it ("Landlock ABI 5 is below the 6 this run requires"). Tests:
`full_shared_net_needs_abi_6`, the row `k6-shared-below-abi-6-refused`.

**Landlock's TCP rule is never network isolation.** A TCP Fast Open `sendto(MSG_FASTOPEN)` bypassed `connect_tcp`
on every kernel with ABI ≥ 4. The fix (mainline 33cb713db016, 7.2-rc4) came with no ABI bump, so a process cannot
tell a fixed kernel from an unfixed one. Landlock has no UDP rules before ABI 10 either. Isolation is
`--unshare-net` plus the relay and the proxy; the TCP rule stays inside that namespace as a second layer. The reduced
tier, which has no namespace, refuses Fast Open sends in seccomp instead ([seccomp](#seccomp)).

**The reduced tier's network is narrowed, not isolated.** It has no network namespace, so Landlock's TCP rules are
all it has (2026-10-21, the manager's call on Task 5). A connect is allowed only to the relay's ports, which forward
to the session's proxy, so DNS and HTTPS go through the proxy too. A bind is allowed only on those ports, under the
first layer, for the relay; the inner helper then adds a second layer that refuses every bind before the program
runs. `extra_tcp_ports` are not granted: a port rule has no address, so it would reach that port on every host.
UDP, raw and other non-TCP sockets are refused by seccomp (`reduced_rules`), and so is a TCP Fast Open send, which
unfixed kernels never show Landlock. What stays open, and why this is not isolation: a connect to a relay port on
*any* host (the rule names a port, not an address), the relay's port on the host's loopback, which other local users
can reach too (DEFERRED), and `listen(2)` on a socket never bound, which the kernel binds to a free port itself
without asking Landlock (the row `reduced-listen-autobind` records what the kernel does). The reduced badge (phase 6)
keeps saying the network is not isolated.

**The reduced tier's floor is ABI 9.** This is the user's ruling on review B1, stricter than the design's 6. Only
ABI 9 controls connecting to pathname Unix sockets. Without a mount namespace, ABI 6–8 would leave the hub socket,
D-Bus, ssh-agent and the Emacs server reachable. Validation refuses a reduced spec with a lower `landlock_min_abi`,
`plan_for` raises it to 9, and `gate` refuses an effective ABI below 9 (for example a kernel at 8, or the test
hook's cap of 8).

**The reduced tier and `/proc`.** There is no pid namespace, so `/proc` shows the host's processes. Landlock's
ptrace scoping denies other processes' `environ`, `mem` and `fd` (EACCES). It does not deny their `cmdline` or
`stat`: a sandboxed program can read the command lines of the user's processes. The user accepted this gap
(2026-10-21). It is recorded by the test `reduced_proc_other_cmdline_is_the_gap` and the escape row
`reduced-proc-cmdline-the-gap`, and phase 6 names it in the reduced badge's text.

**The reduced tier has no pty (decided, GL-T15-1).** Without a mount namespace `/dev/pts` is the host's devpts: a
Landlock grant on it would let the sandboxed program read and write the user's other terminals (their input and
output), a channel that blocking `TIOCSTI` does not close. So the reduced tier opens no pty (the escape row
`reduced-no-pty` pins it) and tools that need one use the full tier. The reduced tier is opt-in.

**Relay ports in the reduced tier (decided, GL-T13-2).** `relay_ports` frees its probe sockets before the relay
binds, so a port another process takes in that window (milliseconds) fails the start with the bind error and nothing
is shared; the caller may start the session again. A retry inside would need the spec, the Landlock rules and the
proxy variables rebuilt around new ports, which is the whole launch.

**The reduced tier's socket families (GL-T13-5).** UNIX, INET, INET6 and NETLINK only (NETLINK whole: it is local).
A tool that needs another family (AF_ALG crypto, Bluetooth) fails with EAFNOSUPPORT there and runs in the full tier.

**Start time (GL-T15-5), measured.** A full-tier isolated start with the relay (release build, F44 VM, no perf lease) took
a median of 21.8 ms, against bare bwrap's 4.0 ms.

**The check's probe and the group kill (GL-T12-4, GL-T12-5, GL-T15-4).** `run_probe` reads the helper's status line on a
blocking thread (`spawn_blocking`), so the runtime's thread stays free. `kill_group` counts a group in which only
unreaped zombies are left (read from `/proc`; other systems wait as before) as gone, so a start that failed at once
no longer waits out the grace and the kill period. After a refused start the `sandbox run` result file's `exit` is the
helper's setup failure, 125, whichever of the helper and the group's kill came first.

**Accepted by the manager, 2026-11-13.** None of these is a security limit, or each fails closed:
- `sandbox run` gives the child stdin `/dev/null` and its stderr only as an 8000-character tail after the exit; no
  draugr stdio option is added until a caller needs one (GL-T13-4).
- The escape harness waits at most 60 s per run and skips only for listed reasons (GL-T14-3). Its probe and harness
  are glibc builds, which run on the Fedora 45 images; there is no musl build (GL-T14-4).
- The Seatbelt profile travels in argv up to 256 KiB and is refused above it; the limit is tested (GL-T9-2).
- A hide is a path of the host (it is also covered under every bind's dest that holds it). A path that exists only
  inside cannot be named, and no caller needs one (GL-T7-2).

**Accepted by the user, 2026-11-14 (GL-T5-2/4).** The reduced tier's network stays as the plan note says: Landlock's TCP
rules are per port, so a connect to a relay port number can reach any host; binds are refused; UDP and raw sockets
are refused by seccomp; DNS goes through the proxy. The tier is opt-in and its note says "not isolated".

**Intended, ruled by the manager 2026-11-14.** The private `/etc` (a bind under a system root at a path the host lacks)
shows the host's entries as they were when the session started: an entry the host adds afterwards is not seen. The
host's own `/etc/codex`, if there is one, is replaced inside the session by the lock's two files; that is the point of
the lock.

**Toolchain layouts (GL-T3-2).** The toolchain roots the profile reads are the ones `toolchain::roots` knows
(mise, cargo, rustup, nvm, pyenv, and so on). A layout it does not know (Homebrew under the home, asdf, volta, fnm,
sdkman, bun globals beyond `~/.bun/bin`) is added by the user through the agents settings' read list.

**The reduced tier's gaps are named where it is named (GL-T8-2, GL-T5-3).** The note `sandbox check` and the doctor add
for the reduced tier (`REDUCED_CANNOT_PIN`) says that it cannot pin `.dir-locals.el`, `.dir-locals-2.el` and `.drgnx/`,
that its network is narrowed to the relay's ports and not isolated, and that other processes' command lines are
readable.

**The browser layer** (`landlock::browser_plan`). The agent browser's host and every Chromium process under it run
in a second Landlock domain on top of the agent's. Landlock layers only narrow, so this layer can only take away.
`browser_plan(&BrowserInputs { tier, program_dir, own_dir, helper, extra_read, web_port, local_ports })` is pure:

| | The browser layer | Why |
|---|---|---|
| Floor | ABI ≥ 9 on both tiers (`LANDLOCK_FLOOR_BROWSER`) | TCP rules need 4, the scopes 6, and refusing every Unix connect 9. Without all three the layer is no boundary |
| Read and execute | `/usr /etc /opt /bin /lib /lib64 /sbin /proc`, `/dev/{null,zero,urandom,random}`, `extra_read` (the hub passes `/var/cache/fontconfig`), the browser's dir, its own dir, the helper's dir | Chromium's libraries, fonts and its own files. Not `/`: the worktree, the CLI's login dir and the agent's `/tmp` are out of reach. The helper's dir (`/run/gleipnir` under bwrap) is there because the browser host is the helper binary, exec'd under the layer |
| Write | its own dir (`/tmp/drgnx-browser` under bwrap), and on the full tier `/dev/shm` (bwrap's private one); `/dev/null` | the profile, downloads, cache and temporary files stay in one dir the hub can remove. The reduced tier never writes the host's `/dev/shm` |
| Unix connect | none: `unix_connect_roots` is empty and no rule carries `resolve_unix` | not `hub.sock`, not `mcp.sock`, not anything the agent made |
| TCP connect | the web relay port and the local ports only | never the provider relay (3128) or the CDP relay (9222) |
| TCP bind | handled, nothing allowed (`tcp_bind_ports: Some([])`) | a renderer cannot squat one of the agent's dev ports |
| Scopes | signals and abstract sockets, as every plan at ABI ≥ 6 | it cannot signal the agent or reach the agent's abstract sockets |

`/proc` is readable, but Landlock's ptrace scoping refuses a sub-domain's access to its ancestor's `environ` and
`mem`, so a renderer cannot read the agent's environment (where the CDP secret and the gateway token are). The agent,
as the ancestor domain, can still trace, signal and kill its browser: it drives that browser anyway.

Tests: `browser_plan_table` (an insta golden of the ABI-9 rule set on both tiers, plus the assertions above),
`browser_plan_refuses_below_9`, and the real `browser_layer_narrows` (ABI 9: a Unix socket made outside refused, TCP
only to the web port, no bind, writes only in its own dir).

Tests: `landlock::tests`. The pure ones include the goldens `rules_per_abi_golden` (ABI 1–9 × full shared, full
isolated, reduced), the floor table, and the check that the handled set equals the crate's own set for each ABI. The
real ones each run in a re-exec'd child of the test binary, because a restriction cannot be undone. They skip with
the reason when the kernel's ABI is too low.

## seccomp

`gleipnir::seccomp` holds one fixed filter. It is on in both Linux tiers, and no spec can turn it off or change it.
The filter allows every call by default and refuses this list (`seccomp::rules()`):

| Refused | Result | Why |
|---|---|---|
| `ptrace` | EPERM | Without a pid namespace (the reduced tier), it would read and write other processes of the same user. |
| `keyctl`, `add_key`, `request_key` | EPERM | Kernel keyrings are not namespaced. The user's session and user keyrings hold credentials. |
| `perf_event_open` | EPERM | Watches other processes, and is a large kernel attack surface. |
| `bpf` | EPERM | Kernel attack surface. |
| `userfaultfd` | EPERM | A common primitive for exploiting kernel races. |
| `pidfd_getfd`, `process_vm_readv`, `process_vm_writev` | EPERM | They take another process's fds or read and write its memory with a ptrace-mode check but without `ptrace(2)`, which is refused already, so nothing that works today uses them. They also close the cheap ways for an agent to take its browser host's CDP socketpair end. Both tiers, and the browser host. |
| `io_uring_setup`, `io_uring_enter`, `io_uring_register` | EPERM | io_uring operations are not system calls, so seccomp never sees them. It is also a frequent source of CVEs. |
| `unshare`, `setns` | EPERM | A new namespace gives a namespaced root, kernel attack surface, and a way around the mount layout. |
| `clone` with any `CLONE_NEW*` bit in its flags | EPERM | The same, through `clone`. These are seven rules, one per bit of `0x7E020000`, because seccompiler cannot express "masked value is not zero". |
| `mount`, `umount2`, `pivot_root` | EPERM | The sandbox's view of the file system stays as bwrap built it. |
| `open_tree`, `open_tree_attr`, `move_mount`, `fsopen`, `fsconfig`, `fsmount`, `fspick`, `mount_setattr` | EPERM | The same, for the new mount API (`open_tree_attr` is Linux 6.15, call 467 on both arches). |
| `ioctl` with `TIOCSTI` (`0x5412`) or `TIOCLINUX` (`0x541C`) | EPERM | Both push input into a terminal (CVE-2017-5226), and `TIOCLINUX` also reads the console selection. |
| `socket(AF_VSOCK)` | EPERM | vsock reaches the host or the hypervisor, past the network namespace. |
| `clone3` | ENOSYS | Its flags sit in a struct that seccomp cannot read. On ENOSYS, libc falls back to `clone`, which the rules above check. EPERM would break thread creation instead. |

**The reduced tier adds socket, Fast Open and process-group rules** (`seccomp::reduced_rules()`; `rules_for(tier)` is
the whole list). It has no network namespace, and Landlock's network rules cover TCP only, so the only sockets it may
make that reach past the host are TCP ones, which Landlock holds to the relay's ports. It has no pid namespace or
cgroup either, so the process group the helper leads is what ends the run:

| Refused (reduced tier) | Result | Why |
|---|---|---|
| `socket(domain)` for every domain but `AF_UNIX`, `AF_INET`, `AF_INET6`, `AF_NETLINK` | EPERM | Families whose connects Landlock does not see (SMC, which talks TCP from inside the kernel; RDS; TIPC; packet; vsock). One rule of four "not equal" conditions. |
| `socket(AF_INET or AF_INET6, type)` unless `type & 0xf` is `SOCK_STREAM` | EPERM | No UDP (so no DNS past the proxy) and no raw sockets. `0xf` is `SOCK_TYPE_MASK`: `SOCK_NONBLOCK` and `SOCK_CLOEXEC` sit above it and are allowed. seccompiler has no masked "not equal", so it is one rule per other type value (15 per family). |
| `socket(AF_INET or AF_INET6, SOCK_STREAM, protocol)` unless the protocol is 0 or `IPPROTO_TCP` | EPERM | SCTP and MPTCP stream sockets are not TCP to Landlock, which then leaves their connects alone. |
| `sendto` (flags: argument 3), `sendmsg` (argument 2) and `sendmmsg` (argument 3) with `MSG_FASTOPEN` (`0x20000000`) in the flags | EPERM | A TCP Fast Open send connects without `connect(2)`. Kernels with ABI 9 but without the fix "landlock: fix TCP Fast Open connection bypass" (7.2-rc4, no ABI bump) never ask Landlock, so the program would reach any host on any port (gate review S2). A masked compare (`MaskedEq`), so other flags change nothing. `TCP_FASTOPEN_CONNECT` goes through `connect(2)`, which Landlock sees. |
| `setsid`, `setpgid` | EPERM | Leaving the helper's process group (and session) would outlive the run: the group kill would miss the process, which keeps its Landlock grants (gate review S1). The helper's own `setsid` runs before the filter. Shells lose job control (`set -m`), and a `daemon(3)` fails. |

**The browser host stacks a filter of its own** (`seccomp::browser_rules()`, compiled by `compile_browser(arch)`), on
both tiers, on top of the agent's. It is `rules()` plus TCP Fast Open both ways:

| Refused (browser host) | Result | Why |
|---|---|---|
| `sendto`, `sendmsg`, `sendmmsg` with `MSG_FASTOPEN` | EPERM | As in the reduced tier: unfixed kernels never show a Fast Open send to Landlock's `connect_tcp`. The full tier's agent filter allows it (the network namespace holds TCP to the relay ports), but the browser layer narrows those further, so a bypass there would reach the provider or the CDP relay. |
| `setsockopt(fd, IPPROTO_TCP, TCP_FASTOPEN_CONNECT = 30, …)` | EPERM | Landlock does see that connect, but refusing it costs Chromium nothing and leaves no Fast Open path at all below the browser. Two `Eq` conditions on the low 32 bits of the level and the name. |

Argument checks compare only the **low 32 bits** of the argument. The kernel reads an `ioctl` request and a `socket`
domain, type and protocol as 32-bit ints, so `TIOCSTI | 1 << 32` is TIOCSTI to the kernel, and the filter must see it
that way too. The `CLONE_NEW*` bits all sit in the low half, and legacy `clone` ignores the high half.

`seccomp::compile_for(arch, tier)` builds the BPF for `X86_64` or `Aarch64` on any Linux host (`compile(arch)` is
the full tier's); the inner helper compiles its plan's tier. The call numbers come from a table
in the module, so neither filter depends on the host's libc. seccompiler `=0.5.0` compiles the EPERM rules. Its
architecture check kills a call that comes from any other audit arch. Before seccompiler's code there is a short
hand-written prologue. None of its jumps leave it, and none of seccompiler's jumps enter it:
- **x86_64:** `ld arch; jeq AUDIT_ARCH_X86_64 (else skip two); ld nr; jset 0x40000000 (else skip one); ret
  KILL_PROCESS`. A foreign arch and an **x32** call both land on the kill. x32 calls carry `AUDIT_ARCH_X86_64` with bit
  30 set in the number, so a list keyed on x86_64 numbers would miss them. Debian can turn x32 on at boot
  (`syscall.x32=y`). The filter sees the number before the kernel checks whether x32 is enabled, so the kill happens
  either way.
- **aarch64:** `ld arch; jeq AUDIT_ARCH_AARCH64 (then skip one); ret KILL_PROCESS; ld nr`.
- **Then, for both:** `jeq clone3; ret ERRNO(ENOSYS)`. seccompiler gives one errno to every rule in a filter, so a
  rule with a different errno goes here.

`seccomp::install(prog)` sets `PR_SET_NO_NEW_PRIVS`, then installs the filter on every thread
(`SECCOMP_FILTER_FLAG_TSYNC`). The inner helper (Task 8) compiles the filter for `seccomp::native()` and installs it
right after Landlock. A filter that does not compile or install stops the sandbox from starting (fail
closed). Off Linux, `compile` and `install` return `Unsupported`. That includes Android, which has no backend.

Tests (`seccomp::tests`):
- `bpf_golden_x86_64` and `bpf_golden_aarch64`: insta snapshots of each whole program in `src/snapshots/`, one line
  per instruction. A new seccompiler is checked against these.
- `bpf_interpreter_table`: a classic-BPF interpreter in the test runs both programs over synthetic `seccomp_data`
  (over 3200 cases):
  - every call number 0–1023;
  - each `CLONE_NEW*` bit alone, all seven together, and with thread flags, plus 0, fork and thread flags alone;
  - TIOCSTI and TIOCLINUX with and without high bits;
  - vsock and other socket domains;
  - every x32 number;
  - four foreign arches.

  This checks what the filter does, not just which bytes it has.
- `installed_filter_denies`: the real install. For each case, the test binary runs itself again in a child process.
  That child forks once without the filter (the control) and once with it. Only calls whose unfiltered result
  differs from the filtered one are used:
  - `unshare(CLONE_NEWUSER)`, `io_uring_setup`, `keyctl`, `add_key`, `socket(AF_VSOCK)`, and `ptrace` attach to the
    child's own child: EPERM;
  - `clone3(NULL, 0)`: EINVAL unfiltered, ENOSYS filtered;
  - `mount` on a missing target: ENOENT unfiltered, EPERM filtered;
  - `TIOCSTI | 1 << 32` on a pty the child makes its controlling terminal: EIO or success unfiltered, EPERM filtered;
  - x32 `getpid`: killed;
  - `getpid` and `socket(AF_UNIX)` still work;
  - under the reduced tier's filter, a UDP socket and an MPTCP stream socket: EPERM; a TCP one (with
    `SOCK_CLOEXEC | SOCK_NONBLOCK`) still works; under the full tier's, the UDP socket works;
  - under the reduced tier's filter, `setsid`, `setpgid(0, 0)` and a Fast Open `sendto` to a listener of the child's
    own: EPERM (unfiltered: done, or EOPNOTSUPP with client Fast Open off); a plain `send` on a socket pair still
    works; under the full tier's, `setsid` works.
- `bpf_golden_{x86_64,aarch64}_reduced`, `reduced_rules_are_the_socket_fastopen_and_group_set`, `reduced_socket_table`
  (every domain, type value with and without flags and high bits, and protocol, through both programs),
  `reduced_group_and_fastopen_table` (the flags with and without Fast Open, other flags and high bits, Fast Open in
  another argument) and `reduced_differs_from_full_only_on_its_rules` (every other number, both argument extremes, the
  foreign-arch kill).
- `bpf_golden_{x86_64,aarch64}_browser` and `browser_rules_refuse_fastopen_both_ways` (the list written out; the
  sends with and without Fast Open; `setsockopt` with TCP Fast Open Connect, with high bits, and with other levels and
  names; every other number answered as the full filter does). `every_session_refuses_fd_and_memory_theft`: the three
  calls in every list, every filter of both arches under 4096 instructions. The real install adds
  `process_vm_readv` on its own memory and `pidfd_getfd` of its own fd 0 (EPERM), and under the browser filter
  `TCP_FASTOPEN_CONNECT` and a Fast Open `sendto` (EPERM) and `TCP_NODELAY` (set).

  A case is skipped, with the reason printed, when its control does not give the unfiltered result. Inside a podman
  container, the container's own filter already refuses `io_uring_setup`, `add_key` and vsock, so those three skip
  there. They run wherever no container filter is in the way. The calls the kernel already refuses to an unprivileged process (`setns`, `pivot_root`,
  the new mount API, `bpf`, `userfaultfd`) are covered by the interpreter only.

## macOS: Seatbelt

`gleipnir::sbpl` turns a spec validated for `Target::Macos` into a Seatbelt profile (SBPL, the policy language of
`sandbox-exec`); `gleipnir::backend::macos` runs it. `sbpl::profile(&spec, &MacContext)` is pure text, so its goldens
and order checks run on Linux (`sbpl::tests`, snapshots in `src/snapshots/gleipnir__sbpl__*`). It is unverified on a
Mac until the MAC-SB rows pass (Task 16 on macOS CI, MAC-SB-11/12 on the user's Mac).

### What differs from Linux

macOS has no mount namespace and no Landlock. Nothing is bound anywhere: every path is seen at its own place, and what
the program may touch is the profile's allow list.

- **Validation** (`What is refused`): a `Macos` spec has `landlock_min_abi` 0, every bind's, the home's and `run`'s
  dest equals its source (the session's `HOME` names the home), and paths compare without case.
- **`home`**: readable, and writable only when its mode is `rw`. **`run`**: readable at its own path, never
  writable. **`sockets`**: the only Unix sockets the program may connect to.
- **`env`, `chdir`**: not in the profile; `backend::macos::prepare` sets them on the invocation.
- **`MacContext`** carries the caller's facts: `users_dir` (`/Users`) and `developer_dir`, the true name of the dir
  xcode-select's link selects. `/usr/bin/git` is xcrun's shim and runs the git there (the Command Line Tools under
  `/Library`, or Xcode's under `/Applications`, which nothing else reads), so the profile reads it. Both must be
  absolute and in canonical form; a developer dir that is `/` or holds `users_dir` is refused. `build` is a Mac
  runner's job only (below); a session's profile never has it.
- **The build addition** (`MacContext::build`, `sbpl::MacBuild`): what a build or test job on a Mac runner needs beyond
  a session's profile, measured by the spike under it (a build and test run of drgnx on a Mac runner): every
  `sysctl-read` (the compilers' and cargo's hardware queries go beyond the base's list); the whole Xcode app read-only
  when the developer dir is in one (`…/X.app/Contents/Developer`: xcodebuild, which make's shim runs, loads the app's
  SharedFrameworks); the account's per-user folder (`getconf DARWIN_USER_DIR`'s parent, by true name) read and written
  (clang's module cache, the compilers' temporary files); `/dev/autofs_nowait` read; `/dev/dtracehelper` and
  `/dev/tty` written (`file-write-data` only, never created or unlinked); the metadata of `/private/tmp` and
  `/private/var/tmp`; the mach services `com.apple.system.opendirectoryd.membership` (the xcrun shims' group check)
  and `com.apple.bsd.dirhelper`; and `/bin/sh`'s here-documents (`BUILD_HEREDOCS`): read and write of
  `^/private/tmp/sh-thd[^/]*$` and `^/private/var/tmp/sh-thd[^/]*$`, bash 3.2 making them there whatever `TMPDIR` says,
  and `file-write-data` on the two folders themselves (`BUILD_HEREDOC_DIRS`: bash takes a folder only if `access(W_OK)`
  passes; no data can be written to a folder, and making, removing or renaming in it stays denied); nothing else of
  either folder (the user's ruling, 2026-11-11). A per-user folder that is `/` or meets `users_dir` is refused.

### The profile, in order

SBPL decides by the **last rule that matches** (sandbox-runtime: "Seatbelt is last-match-wins"), so the order is the
policy:

```
(version 1) (deny default) …                    ; 1. the base: sbpl/base.sbpl (Codex's, below)
(allow system-socket (socket-domain AF_UNIX))   ; 2. pipes to children; connecting is decided at 13
(deny file-read* (subpath "/Users") (regex …))  ; 3. before every allow: only what is allowed below is readable there
(allow file-read* (literal "/"))                ; 4. / itself, and the metadata of /tmp, /var, /etc and of every
(allow file-read-metadata (literal …))          ;    directory above an allowed path (stat, never list)
(allow file-read* (subpath …))                  ; 5. system roots, developer dir, read, write, home, run, tmp
(allow file-read* (literal "/dev/null") …)      ; 6. the devices, each by name
(allow sysctl-read) …                           ;    a build's addition: sysctls, its devices, services, sh-thd*
(deny file-read* (subpath "/opt/homebrew/var") (regex …) …)          ; 7. Homebrew's data
(allow file-write* (subpath …))                 ; 8. write, home (rw), tmp
(allow file-read* (subpath B)) (allow file-write* (subpath B))       ; 9. each bind, in order: rw…
                               (deny file-write* (subpath B) (regex …))   ; …or ro (the pins)
(deny file-read* file-write* (subpath H) (regex …) …)                ; 10. hide
(deny file-write-unlink (literal D) (regex …) …)                     ; 11. no rename of a root or a pin's parents
(deny file-clone (literal C) (regex …) …)                            ;     no clone of a hidden path's parents
(allow network-outbound (remote ip "*:*"))      ; 12. shared, with AF_SYSTEM and the network mach services
  — or, isolated: (deny network*) (allow network-outbound (remote ip "localhost:PORT")) per mac_tcp_ports;
    with loopback, (allow network-bind/-inbound (local ip "localhost:PORT")) and network-outbound per
    mac_loopback_ports, and network-bind/-inbound (local unix-socket (subpath TMP))
(deny network-outbound (remote unix-socket))    ; 13. every Unix socket…
(allow network-outbound (remote unix-socket (path-literal S)))   ; …but each of sockets (and, shared, the resolver's)
```

- **The system's roots** (`sbpl::SYSTEM_READ`): `/usr`, `/bin`, `/sbin`, `/System`, `/Library`, `/opt/homebrew`,
  `/private/etc`, `/dev/fd` (the process's own descriptors), `/private/var/select` (the link `/bin/sh` and xcrun
  follow), the time zones and xcode-select's link. Homebrew's data (`/opt/homebrew/var`, `/usr/local/var`: the
  databases of Postgres, MySQL, Redis) is denied after every read.
- **Devices by name** (`sbpl::DEVICES`): `/dev/null`, `/dev/zero`, `/dev/random`, `/dev/urandom`, `/dev/tty` (the
  controlling terminal) and `/dev/dtracehelper`. Never all of `/dev`: the user's other terminals (`/dev/ttysN`)
  belong to the same user, and a process that reads one races the shell for its keystrokes. The base allows only the
  ptys the sandbox opened itself.
- **`subpath` or `literal`**: every allowed or hidden path is a `subpath` (a file, or a whole directory component by
  component). `literal` is only for `/`, the metadata of ancestors (`realpath()` stats each; none can be listed) and
  the unlink denies. Sockets are `path-literal`.
- **One kind of operation per path.** A deny of a specific operation can win over a later allow of a wildcard, so
  allows and denies on a path use the same wildcards (`file-read*`, `file-write*`) and the later one wins. The one
  specific deny is the rename block, which is meant to win.
- **No rename past a deny.** Seatbelt matches paths, not files: renaming a directory above a pin or a hidden path would
  carry it to a name no deny covers (`mv conf c2; cat c2/.env`). So `(deny file-write-unlink (literal D))` (a rename's
  source is an unlink) covers every writable root (`write`, a `rw` home, `tmp`, the `rw` binds) and every directory
  from such a root down to the parent of each `ro` bind and `hide` path. Files in those directories can still be
  removed and renamed. This is sandbox-runtime's move-blocking deny (anthropics/sandbox-runtime,
  `src/sandbox/macos-sandbox-utils.ts`, Apache-2.0), cut to what the spec needs.
- **No clone past a hide.** A `clonefile` of a directory copies its whole tree, and Seatbelt checks only the directory
  named, so cloning `conf` made `c3/.env` a readable copy (MAC-SB-10 (j)). So `(deny file-clone (literal C))` covers
  every directory above a `hide` path or Homebrew's data, up to `/`. A clone of the hidden file itself fails on its
  own deny (`mac-link-hidden-pinned`). Pins need no clone block: a copy of one is a new file, and the pin is unchanged.
- **Every deny holds in every case.** APFS is case-insensitive by default, so `.GIT/config` is `.git/config`. Reports
  disagree on whether Seatbelt compares paths that way, so each deny (`/Users`, the pins, `hide`, the rename blocks,
  Homebrew's data) also carries a `regex` of character classes (`\.[Gg][Ii][Tt](/.*)?$`; a non-ASCII letter as
  `(é|É)`; no `(?i)`). APFS's case folding also takes the Kelvin sign `K` for `k`, the long `ſ` for `s` and the Angstrom
  sign `Å` for `å`, so those letters get a group with the odd spelling too (`(k|K|K)`, `(s|S|ſ)`; gate review S8:
  `.ſecrets` is `.secrets` on disk). It also folds `ß` and `ẞ` to `ss`, one letter to two (GL-T9-3: the macOS 27
  runner reached a hidden `straße` as `STRASSE`), so a run of s's and ß's becomes a group of every spelling of its
  length: `ß` and `ss` both give `((s|S|ſ)(s|S|ſ)|(ß|ẞ))`, and a hidden `.ssh` is closed as `.ßh` too. It folds the
  Latin ligatures too (the macOS 27 runner reached a hidden `config` as `conﬁg` and `flags` as `ﬂags`), and so does all
  of Unicode's full case folding (CaseFolding.txt, status F) whose result is ASCII letters: `ß` and `ẞ` (`ss`), `ﬀ` (`ff`),
  `ﬁ` (`fi`), `ﬂ` (`fl`), `ﬃ` (`ffi`), `ﬄ` (`ffl`), `ﬅ` and `ﬆ` (`st`). Each stretch of a path where one of those folded
  texts can start (overlapping ones together) becomes a group of every way to spell it, split at its middle: `config` and
  `conﬁg` both give `[Cc][Oo][Nn]([Ff][Ii]|ﬁ)[Gg]`, `office` and `oﬃce` match each other and `oﬀice` and `offﬁce`, and `ßt` is
  `sst`, `sﬅ` and `sﬆ`. `İ` is no entry (its fold ends in a combining dot, and the macOS 27 control found no file). The
  table is `FULL_FOLDS` in `sbpl.rs` (Unicode 16.0 rows, Unicode License v3). Allows stay exact: a path spelled
  otherwise is simply not allowed, which fails closed. The regex is about four times its path (seven for an `fi` or
  `fl`), and more for a run of s's (the group for `ss` is 27 bytes, for 15
  s's 919: it grows with the square of the run, split at its middle s), so a deny path of more than about 250 bytes,
  or any with a run of 16 or more s's and ß's counted as two (the same for f's and the other folded texts), refuses the profile
  by name (1024 bytes, below); one whose regex outgrows 16 KiB while it is built is refused the same, never cut short.
- **`/tmp`, `/var` and `/etc` are links into `/private`.** Seatbelt matches the resolved path, so every rule names
  `/private/…`. Spec paths are true names already (validation), and the links themselves get their metadata only.
- **No escape through other processes.** No `appleevent-send` (an AppleEvent to Terminal runs anything), no `lsopen`
  (LaunchServices starts apps outside the sandbox), no mach-lookup of `com.apple.coreservices.launchservicesd`, and no
  Keychain (`com.apple.SecurityServer`).
- **Network.** Shared allows outbound IP anywhere and nothing inbound, plus the AF_SYSTEM socket and the network mach
  services (`sbpl::NET_SERVICES`: TLS trust, the network's configuration, user dirs), the resolver's socket
  (`/private/var/run/mDNSResponder`: every lookup on macOS goes through it) and `/private/var/run/resolv.conf` (Go's
  resolver). Isolated denies all network, then allows outbound to `localhost` on `mac_tcp_ports` only: macOS has no
  network namespace, so the ports are what isolates, and there is no relay. A debug session's spec (`loopback`) adds
  its own ports (`mac_loopback_ports`: bound, accepted, connected to; never `localhost:*`, which would be every
  service on the Mac's loopback), Unix sockets bound and accepted under its `tmp` (node's inspector), and, when the
  developer dir is an Xcode's `Contents/Developer`, its `Contents/SharedFrameworks` read (LLDB.framework; the Command
  Line Tools keep theirs inside the developer dir, read anyway, so nothing is added). The row
  `mac-loopback-developer-dir-read-only` lists `${LLDB_FRAMEWORKS}` and fails to create a file there and in the
  developer dir on either kind of Mac: EPERM under the sandbox, EACCES (the root-owned directory) in the unsandboxed
  control, so the errno says the sandbox refused (opening a file that is not there would fail with ENOENT first); that an Xcode's `SharedFrameworks` stays shut without the flag is held by the profile's unit
  tests, as a Mac with only the Command Line Tools has none. The
  task port stays closed, so native debuggers run unsandboxed only. The mach services and the resolver come
  with shared only, as in Codex: `trustd` and `ocspd` fetch a certificate's AIA, OCSP and CRL URLs outside the sandbox,
  a way past `(deny network*)`. So tools that verify TLS through Apple's frameworks (`curl` and `git` from the Command
  Line Tools) may fail when isolated, even through the proxy (SB-T4-3, a Mac row).

### Quoting

Every path is one SBPL string made by `sbpl::quote`: in double quotes, with `"` and `\` escaped by a backslash (the
escaping Zed and sandbox-runtime use too). A control character (newline, tab, NUL, DEL, C1) is refused: SBPL's reader
would take some as escapes, and validation already refuses newlines and NULs. So is a string of more than 1024 bytes
between its quotes, escapes counted: `sandbox-exec` refuses a longer literal ("Error reading string"; sandbox-runtime
measured the limit at 1025). A folder named `x") (allow default) ("` stays one path in one rule
(`golden_hostile_names`). `sbpl::sexp` (tests and the `fuzzing` feature) reads a profile back as data for the order
checks and the `sbpl_quote` fuzz target.

### Where the profile goes, and the run

`backend::macos::prepare(&spec, &mac, &sandbox_exec, command)` (review S8). The profile is never written where the
program can write, and never into `tmp`:

- with a `run` (a session dir: readable inside, not writable), it goes to a new file for each run,
  `<run.source>/profile-RANDOM.sb` (16 hex digits from `/dev/urandom`), 0600, made with `O_EXCL` and `O_NOFOLLOW`; a
  name that exists is never reused or removed, so two runs started at once in one session (an agent and a git step)
  never read each other's profile (gate review S7). The files go when the session dir goes. A session dir that lies
  under a writable root or `tmp` is refused (validation already refuses it);
- without a `run` (the check, short steps), it travels in argv: `-p PROFILE` (CI3-SB-1). argv and the environment
  share `ARG_MAX` (1 MiB on macOS), so a profile over 256 KiB is refused with the reason instead of an `E2BIG`.

The invocation is `/usr/bin/sandbox-exec -f FILE CMD…` or `-p TEXT CMD…`, with exactly the spec's environment and
`chdir` as its directory. `sandbox-exec` comes from `backend::macos::find()`, which accepts only
`/usr/bin/sandbox-exec` when only root can change it (`eitri::trusted_program`), never one on `PATH`. A command whose
program is empty or starts with `-` is refused (`sandbox-exec` would read it as an option). There is no inner helper
and no status fd on macOS: `Sandbox::prepare` reports the layers as `LayersReport::seatbelt()`, and draugr's
close-on-exec loop is what keeps inherited fds out (review S7). The invocation has `new_session` (draugr's `setsid`
before the exec; gate review S6): the profile lets the program read `/dev/tty` and ioctl `ttysN`, so it must have no
controlling terminal to reach when Ratatoskr has one (`sandbox check` or `serve` started from a shell); XNU still
honours TIOCSTI on the caller's own controlling tty. Row: `mac-no-controlling-tty` (`/dev/tty` gives ENXIO). `sandbox-exec` is deprecated but still works on macOS
15 and 26; Apple does not document SBPL as an API, so the macOS CI rows are the check on every runner image.

### The session's TMPDIR

`sbpl::session_tmpdir(parent, sid)` makes `parent/gleipnir-SID-RANDOM` (16 hex digits from `/dev/urandom`) with
`mkdir`, so nothing planted before is used, sets it to 0700 through a no-follow fd, and returns its true name, for
the spec's `tmp` and the session's `TMPDIR`. On macOS `parent` is the user's own `/private/var/folders/…/T`. `sid` must
be a plain name. Removing it is the caller's job.

### The base policy

`src/sbpl/base.sbpl` is the Seatbelt base policy of OpenAI's Codex, unchanged below its attribution header:
[`codex-rs/sandboxing/src/seatbelt_base_policy.sbpl`](https://github.com/openai/codex/blob/8c076942cb70fba8e5c4732c23f1faabc4aed484/codex-rs/sandboxing/src/seatbelt_base_policy.sbpl)
at commit `8c07694`, Copyright 2025 OpenAI, under the [Apache License, Version 2.0](https://www.apache.org/licenses/LICENSE-2.0),
whose text is `LICENSES/third-party/Apache-2.0.txt`. A weekly CI job (`sbpl-upstream.yml`, [ci.md](ci.md)) diffs the file against Codex's
current one and opens an issue when upstream moved on (GL-T9-4). It holds `(deny default)`, process exec and fork, the `hw.*`/`kern.*` sysctl
allowlist (zsh exits silently without it on macOS 26.5), user lookup, POSIX IPC and pseudo-terminals. The network mach
services are Codex's `seatbelt_network_policy.sbpl` at the same commit, without `com.apple.SecurityServer`. Apache-2.0
is compatible with GPL-3.0-or-later. Codex's base was chosen over sandbox-runtime's (also Apache-2.0) because it is a
published policy file of its own and holds no LaunchServices or Keychain service.

### Limits (macOS)

- **Unverified on a Mac** until the MAC-SB rows pass. There is no SBPL evaluator here (review M6): it would have to
  model Seatbelt's regex and last-match rules without being checked against them. The goldens pin the text, the order
  checks pin the rule order, and the macOS rows run the real `sandbox-exec`.
- **Case** is handled on the deny side only, and Unicode normalization not at all (APFS is normalization-insensitive;
  GL-T2-1): a hide or pin with a non-ASCII name may be missed when the program types its other normal form (NFD for
  NFC). The rows `mac-case-kelvin` and `mac-case-long-s` show the deny holds for the odd spellings, whichever
  spelling Seatbelt compares; no row yet shows whether it compares the typed one (an NFD row would; DEFERRED).
- **A process can leave its group.** Seatbelt filters no `setsid` or `setpgid`, and macOS has no pid namespace, cgroup
  or `PR_SET_PDEATHSIG`: a program that starts a session of its own outlives a kill of the run's group (the row
  `mac-leaves-group-the-gap` records it). Phase 6's lifecycle closes it (DEFERRED).
- **Links and clones.** Whether `file-link` and `file-clone` of a hidden file fall under `file-write*` or under
  `(deny default)` is a Mac row (`mac-renames-links-clones`).
- **Existence.** A denied path probably fails with EPERM and a missing one with ENOENT, so names in `~` can be probed
  one by one, never listed. Linux gives ENOENT for both.
- **Tools' own Unix sockets** (a language server's socket in `TMPDIR`) cannot be connected to, and nothing can listen
  on a port. Only `sockets`, the resolver's socket and outbound IP are allowed.
- **A session's drgnx tools.** From the code, never run: the MCP bridge of a sandboxed session cannot start. The profile
  allows every `process-exec`, but it does not let the agent read the bridge's program, which is in drgnx's data folder
  below `/Users`, and `mcp.sock` is not one of the spec's `sockets`.
- **No nesting.** A `sandbox-exec` inside the sandbox is believed to fail.

## The relay (Task 11)

With the network isolated, a program inside the sandbox still reaches the session's proxy through loopback ports.
The relay (`gleipnir::net::relay`) is the process that makes those ports: for each `PORT=SOCKET` pair it listens on
`127.0.0.1:PORT` and forwards every connection to the Unix socket the session mounted in, each direction copied on
its own, so a half-close (a client that finishes sending and still reads) is kept, and one direction that ends or
fails never cuts the other short: the proxy's 403 to a client that is still sending reaches it (GLP-T10-3). Once
the socket's side takes no more, what the client still sends is read and dropped, so its connection ends with
nothing unread (a close with unread data resets it, and the client could lose the answer). Not
`copy_bidirectional`, which ends both directions at the first error of either.

- **Ready before the program starts.** Every port is bound first; then `ready\n` is written to the `--ready-fd` and
  the fd is closed. A port that cannot be bound makes the relay exit 1 with the fd closed and nothing written, so the
  caller sees a failed start and not a half-working sandbox.
- **One bad connection is only that connection.** A socket that cannot be reached closes that connection and prints
  one line on stderr; the listener and the other pairs carry on.
- **The backlog is tokio's default (1024)**, which closes CI3-SB-3 (a burst of connections used to overflow the
  small default).
- **It ends with its parent.** It runs on a `current_thread` runtime, polls `getppid` each second and exits 0 when it
  changes (the sandbox's init is gone), and exits 0 on SIGTERM.
- **It starts only under the parent it was given** (Gleipnir T11-1). `--parent-pid PID` is required: the relay asks
  for SIGTERM when its parent exits (`PR_SET_PDEATHSIG`, Linux), then checks that `getppid` is `PID`, and exits 1
  otherwise. In that order a parent that dies after the check is caught by the signal, and one that died before it
  (the relay was reparented before it ran) by the check. The inner helper appends `--parent-pid` and its own pid to
  the relay's argv; under the reduced tier the signal also ends the relay when the program exits.
- **A caller may pass a listener it bound itself.** A pair `fd:N=SOCKET` names a listening socket that the caller
  passed as descriptor N: the relay owns it and serves it, and binds nothing for it. A caller that needs a free port
  binds port 0, reads the port from its own listener and passes the listener on, so no port is picked before its
  bind and no other socket can take it in between (a "free port" read and dropped is a race). In-process,
  `run_on(listeners, ready)` is the same.
- **Interface:** `RelayPair`, `parse_pair` (port 1-65535, absolute path), `run(pairs, ready)`, `run_on(listeners,
  ready)` and `main(args)` (`--parent-pid PID [--ready-fd N] PAIR...`, a PAIR is `PORT=SOCKET` or `fd:N=SOCKET`, the
  options anywhere; exit 0 normal, 1 failed to bind or not under `PID`, 2 bad arguments). Ratatoskr runs it as `drgnx relay`. It builds on every target; nothing
  starts it on Android, which has no sandbox backend.

## The proxy (Task 10)

An isolated sandbox has no network, only its own loopback. Its programs reach the outside through `HTTPS_PROXY`,
which the relay forwards to a CONNECT proxy outside the sandbox (`net::proxy`). One proxy serves one job: the caller
starts it with `proxy::start(config, resolver, events)` and hands it each session's listener with
`listen(listener, tag)` (a Unix socket on Linux, a `127.0.0.1:0` TCP listener on macOS, or `Listener::Streams`: the
streams a container's relay channel hands over, each a `Relayed` with its bytes, a `DuplexStream`, and `gone`, a
`oneshot::Receiver` that resolves when the channel's owner drops its sender). A relayed stream is judged like a socket
client and counts against the same `max_conns`. When its `gone` resolves (the stream closed, or the channel ended),
its connection ends at once, wherever it was (reading the head, resolving, connecting, copying), and its place is free
again. A closed channel ends its listener and every connection on it, as `close(tag)` does. Every listener shares one
policy, `ProxyConfig::policy`:
- `Policy::Allowlist`, the default and the provider proxy's: exact targets, changed at run time with `allow(target)`
  and `deny(&target)`, CONNECT only. A caller that builds `ProxyConfig { allow, pinned, ..Default::default() }` gets
  it as before.
- `Policy::Web(Arc<WebState>)`, a browser session's web proxy: the web policy (below), CONNECT and plain-HTTP
  absolute-form. `allow` and `pinned` are not read. The caller keeps the `WebState` and changes it at run time with
  `set_web(bool)`, `set_grants(Vec<PrivateGrant>)` and `set_deny_hosts(Vec<String>)`; `WebState::new(host_addrs,
  never)` takes the host's addresses and the hub's endpoints as `Arc<RwLock<…>>`s the hub shares and keeps live. Each
  request reads the state as it is then.
- `Policy::Job(Arc<WebState>)`, a container job's proxy (the hub's, on its relay's streams): every target is the
  allow-list's (`allow`, `pinned`, CONNECT only) except `host.drgnx.internal:PORT`, which goes through the web
  policy's `pre_resolve`/`judge` on the state: open only by a `browser.private` grant of that `host:port` and never
  to a port in the never-set; `browser.web` stays off and the state has no web hosts or deny list. Absolute-form only
  to that name (a listed target's absolute GET is a 400); `localhost` and `127.0.0.1` are the allow-list's, so refused.

`close(tag)` drops a session's listener and every connection it accepted; `shutdown()` (or dropping the handle) ends
them all. `start_for_tests` (feature `test-hooks`, or `escape-fixture`, which exposes nothing else and changes no
spec or sandbox) takes the upstream connector too, so the escape fixture can send "public" addresses to a local server.

**The answers.** The proxy reads the request head (the line and headers up to the blank line). Under the allowlist
it looks only at the request line, never at `Host:`:

| Request | Answer | Event |
|---|---|---|
| `CONNECT host:port HTTP/1.1` (or `1.0`) to a listed target | `200 Connection established`, then the bytes are spliced both ways | — |
| a well-formed public target that is not listed | 403 | `Denied` |
| a target with `*` | 403 | `Refused { Wildcard }` |
| an address literal that is not public, listed or not | 403 | `Refused { Private }` |
| a name whose DNS answer has no public address (and no pin); `localhost` and `*.localhost` (with no pin) | 403 | `Refused { Private }` |
| a target with a byte outside printable ASCII (a NUL, a U-label) | 400 | `Refused { NotAscii }` |
| another method, a malformed line or target, a head over `max_head` (8192) or slower than `head_timeout` (10 s) | 400 | `Refused { BadRequest }` |
| a first byte of `0x04` or `0x05` (a SOCKS greeting) | closed, no answer | — |
| a connection over `max_conns` (64, across all listeners) | 403 | — |
| listed, but it does not resolve or no address connects, after one more try (below) | 502 | `Failed { host, why }` |

Each event is sent once per target per tag, before the client is answered (it never waits for the reader: when the
events channel is full the event is dropped and counted, `ProxyHandle::dropped_events`, so a reader that stopped
draining cannot hold refused clients and their places); the tag tells the caller which session
asked. Only `Denied` may become a question to the user: a private address, a wildcard or a malformed request is never
offered. A refused request's `target` is shown with every byte outside printable ASCII escaped.

**One more try before a 502.** A name lookup that fails or gives no address is asked once more; both asks are under one
`connect_timeout` (10 s). Each address has one `connect_timeout`; when none connects, each one that failed before that
time was over is tried once more in what is left of it. The second answer of a lookup passes the same checks as the
first, and a refusal (403) is never tried again. `why` is one of `LookupFailed`, `LookupEmpty`, `ConnectFailed` and
`ConnectTimedOut`; the proxy also writes a warning with the host, the port and the reason to the log. A fetch of a
language's parser that ends so says the host and the reason.

Under the web policy the same parsing and the same 400s, 502s, SOCKS and connection rules apply, and the policy
decides the rest:

| Request | Answer | Event |
|---|---|---|
| CONNECT, or absolute-form, to a target `judge` connects | `200 Connection established` (CONNECT) or the rewritten head upstream (absolute-form), then the splice | `Reached { host }`, once per host |
| a public target while `browser.web` is not granted | 403 | `WebOff { target }` |
| a private target no grant opens | 403 | `Private { asked, addr, class }` |
| a refusal of the web policy | 403 | `Refused { Never \| Port \| Embedded \| Loopback \| DenyListed \| Rebound }` |
| `METHOD http://host[:port][/path] HTTP/1.x` that is malformed: another scheme (`https://` too), userinfo, a fragment, a byte outside printable ASCII in the URI, an obsolete line folding, a bare CR or LF, a NUL, a header line that is not `name: value` | 400 | `Refused { BadRequest }` |
| an origin-form request (`GET /path`) | 400 | `Refused { BadRequest }` |

`WebOff` and `Private` are the cards' questions; `Reached` is logged, not asked.

**Plain HTTP (absolute-form, the web policy only).** Chromium sends an `http://` URL to its proxy as
`GET http://host/path HTTP/1.1`. The URI's `host[:port]` (port 80 when none is named) is the target, parsed by
`parse_target` and judged before anything is sent. The proxy connects, then sends:
- the request line in origin-form, `METHOD /path?query HTTP/1.x` (`/` when the URI has no path), the client's version;
- `Host:` from the target in its normal form, without the port when it is 80, in place of the received one;
- the other headers in their order, minus the hop-by-hop ones: `Proxy-*`, `Keep-Alive`, `TE`, `Upgrade`,
  `Connection` and every name it lists;
- `Connection: close`, the blank line, then the bytes that came with the head (a body's start), once and in order.

After that the bytes are spliced both ways as they are, and the response head is not rewritten. One request goes per
connection: the upstream is fixed for the whole client connection (one checked target), so a second request hidden in
a body reaches nothing a CONNECT to that target would not. WebSockets (`ws://`) go through CONNECT on port 80.

**The matching.** A target is parsed strictly (`net::host::parse_target`), with no `idna` stack:
- a name is ASCII letters, digits and inner hyphens, labels of 1–63 characters, at most 253 in all, lower-cased, one
  trailing dot dropped, and its last label starts with a letter. A-labels (`xn--…`) are names like any other; a
  U-label, `_` and `*` are refused;
- an IPv4 address is exactly four decimal octets with no leading zeros (no `127.1`, `2130706433`, `0x7f.0.0.1` or
  `010.0.0.1`); an IPv6 address is written in brackets, with no zone;
- the port is decimal, 1–65535, with no leading zero.

Allowlist entries are exact `host:port` targets: `example.com:443` allows neither `www.example.com:443` nor
`example.com:80`. There are no wildcard entries (the parked Lisp proxy had `*.name` entries; the design allows exact
`host:port` only).

**The addresses.** `net::host::is_public` decides what is public. Not public: IPv4 0/8, 10/8, 100.64/10, 127/8,
169.254/16 (with the cloud metadata address), 172.16/12, 192.0.0/24, 192.0.2/24, 192.168/16, 198.18/15,
198.51.100/24, 203.0.113/24, 224/4 and 240/4; IPv6 `::`, `::1`, `fc00::/7`, `fe80::/10`, `fec0::/10`, `ff00::/8`,
`2001:db8::/32`, `2001::/32` (Teredo), `64:ff9b:1::/48` and `100::/64`, and everything outside `2000::/3` (the only
global unicast block: `4000::/2`, `fbff::`, `fe00::` and `::ffff:0:a.b.c.d` are unrouted or reserved). An IPv6 address that carries an IPv4 one is
judged by that IPv4 address: `::ffff:0:0/96`, `::/96`, `64:ff9b::/96` and `2002::/16`. Where the proxy connects is
decided once per request:
- an address literal is the address itself, and only a public one gets this far;
- a pinned name (`ProxyConfig::pinned`, name to address) uses its pin and asks no resolver. It must still be listed,
  and this is the only way to reach an address that is not public (a registry on the company network);
- any other name is resolved once. The answer is filtered to its public addresses, each taken on the target's port; an
  answer with none left is refused as `Private`.

The proxy then connects to those very addresses, the first that answers, and never resolves again, so a DNS answer
that changes after the check (rebinding) cannot lead it anywhere else.

**The user's proxy.** `ProxyConfig::upstream` (an `Upstream`, made from the value of `https_proxy` and `no_proxy`)
chains the allow-list proxy to a proxy of the user's network: for each listed target that `no_proxy` does not name, the
proxy opens a `CONNECT` tunnel through it. A private literal and `localhost` are refused as before. A name is tried on
this machine: one that resolves to any address that is not public is refused; one that does not resolve here is the
user's proxy to judge (a company network often has no public DNS). `localhost` and a cloud metadata service's name are
refused before the user's proxy is asked. A name that is public here and private at that proxy passes: only the TLS
check of the client stops it, so a client of this proxy keeps that check on. The user's proxy itself may have a private address,
because the user named it. Only this process speaks to it: the name and password in its address stay here, and no
error or log holds them. Its name, the connection and its answer together have `upstream_timeout` (60 s). Any answer
but 200 (a redirect too) is a 502, and `ProxyHandle::upstream_failure` says why: unreachable, no answer, a user name
and a password wanted (407), refused with a status, or an answer that does not read. Of that answer only the three
digits of the status are read or logged.

`no_proxy` is a list separated by commas or spaces: `*`, a host or a domain (`corp`, `.corp`: the name and every name
under it), an address, or a range (`10.0.0.0/8`), each with an optional port (`[::1]:443`). An address entry matches
only a target that is an address, as a whole. An entry that does not read (a bad port) counts for nothing. The address
of the user's proxy has no `/` in its user name or password (`%2F` is that character).

Without `upstream` nothing changes. `byte_limit` bounds what may come from the upstreams over every connection; the
connection that passes it ends and `ProxyHandle::over_limit` says so.

**Limits.**
- Once a target is allowed, the bytes are not inspected: TLS stays end to end, and the proxy cannot tell what is
  sent to an allowed host. A broad entry (a code host) can carry data out; entries should be as narrow as the work.
- `deny` stops new connections only; a tunnel already spliced stays until either side closes.
- A spliced connection that carries no byte in either direction for `idle_timeout` (15 min) is ended and its place
  goes back; connecting upstream is bounded by `connect_timeout`.
- The proxy speaks HTTP CONNECT, and plain-HTTP absolute-form under the web policy only; never SOCKS.

### The web policy

A browser session's web proxy judges its requests by `net::policy`, not by an allowlist: public-any on ports 80 and
443 once the session holds `browser.web`, private targets only through `browser.private` grants, and hard nevers that
no grant opens. The module is pure (no I/O) and builds on every target, so the doctor can ask it the same questions.

`pre_resolve(target, ctx)` runs first: it refuses what needs no DNS, says `Resolve` for a name, and gives the fixed
addresses of a literal or of `host.drgnx.internal` (`127.0.0.1` and `::1`). `judge(target, answer, ctx)` then gives the
verdict: `Connect(addrs)`, `WebOff` (a public target without `browser.web`: the card's question), `Private { addr,
class }` (a private target no grant opens: the card's question, with the address it leads to) or `Refuse(why)`. The
context (`WebCtx`) holds whether `browser.web` is granted, the user's deny list (`agents-browser-deny-hosts`), the
`browser.private` grants with their expiry, the host's own addresses (`HostAddrs`, kept live by the hub) and the hub's
own TCP ports on the host's loopback (`NeverSet`).

**The classes.** Every address is judged by the IPv4 address it carries, unwrapped first (`net::host::unwrap_embedded`:
IPv4-mapped, IPv4-compatible, NAT64 `64:ff9b::/96` and `64:ff9b:1::/48`, 6to4 `2002::/16`, Teredo `2001::/32`'s client).
`classify` then names one of: `Public`; `Lan` (RFC 1918); `Ula` (`fc00::/7`); `LinkLocal` (`169.254/16`, `fe80::/10`);
`Cgnat` (`100.64/10`); `Loopback` (`127/8`, `::1`); `HostOwn` (one of `HostAddrs`); and `Never`, which holds the hard
nevers and every other range that is not public (documentation, benchmarking, `192.0.0/24`, `fec0::/10`, `100::/64`,
and a public IPv4 address inside Teredo or local-use NAT64, which no public route carries). Before the hub has read
its interfaces (`HostAddrs::Unread`), every address that is not loopback and not a never is `HostOwn`.

**The hard nevers**, under any grant: the metadata addresses `169.254.169.254`, `fd00:ec2::254`, `100.100.100.200`,
`168.63.129.16` (Azure's WireServer, which `is_public` counts as public), `169.254.170.2`, `169.254.170.23` and
`fd00:ec2::23`; the names `metadata.google.internal` and `metadata.azure.com` and every name under them; `0/8`, `::`,
multicast, broadcast and `240/4`; and the hub's own TCP ports on the host's loopback (`NeverSet::loopback_ports`).

**The grants** (`PrivateGrant { target, expires }`, `expires` in Unix seconds or none for as long as the scope lasts)
name one of: a host:port (`{"host_port":"printer.local:631"}`), a CIDR with a port or a range
(`{"cidr":"192.168.1.0/24","ports":"80-443"}`), or `"all_private"`. A grant's address is plain IPv4 or native IPv6,
and a CIDR has no host bits. A host:port covers that literal, that very name, or `host.drgnx.internal:PORT`; a CIDR covers
the literals in it except link-local; all-private covers LAN and ULA literals only.

**The order of the checks:**
1. A hard-never name, or a target on the deny list (a name denies itself and every name under it, an address that
   address) → `Refuse(Never)` or `Refuse(DenyListed)`.
2. A literal: wrapped and not public → `Refuse(Embedded)` (a grant names plain IPv4 or native IPv6); a never →
   `Refuse(Never)`; loopback or the host's own → `Refuse(Loopback)`.
3. `host.drgnx.internal:PORT`: a hub port → `Refuse(Never)`; a live host:port grant naming it exactly → `Connect` to
   `127.0.0.1` and `::1`; else `Private { 127.0.0.1:PORT, Loopback }`, offered as that one host:port.
4. A name's answer: its nevers are dropped, and an answer of nevers only → `Refuse(Never)`. (An empty answer connects
   to nothing; the proxy answers 502 before asking.)
5. Any public address left: those only (a mixed answer drops the private ones), on 80 and 443 only (else
   `Refuse(Port)`), and only with `browser.web` (else `WebOff`).
6. An all-private answer: a wrapped address → `Refuse(Embedded)`; loopback or the host's own (an mDNS answer is not
   authenticated) → `Refuse(Loopback)`; a live host:port grant naming that very name and port → `Connect`; a grant
   that covers the address but not the name → `Refuse(Rebound)` (DNS rebinding onto a granted target); else `Private`,
   offered as the name and port.
7. A private literal: a live grant that covers it → `Connect`, else `Private`.

DNS is resolved once per connection and pinned, so the answer judged is the address connected. That closes the gap
inside one connection; step 6's name rule closes rebinding across connections.

**The hub's side** ([hub.md](hub.md), "The web proxy"). The proxy's `WebState` is the hub's to change, and each
setter takes effect on the next request:
- `set_web(bool)`: `browser.web` granted (its cell allows it, or a grant with no host covers the session);
- `set_web_hosts(Vec<(Target, Option<f64>)>)`: public targets judged as if `browser.web` were granted while it is not,
  each exactly and until its expiry: what a `browser.web` once grant names. Everything else (80 and 443 only, the
  nevers, the deny list) still holds for them;
- `set_grants(Vec<PrivateGrant>)`: the live `browser.private` grants of the session and its plan;
- `set_deny_hosts(Vec<String>)`: the `agents-browser-deny-hosts` setting.

`HostAddrs` and `NeverSet` are one pair the hub shares with every session's state and keeps live
(`browser::nevers`). The proxy says each `WebOff` and `Private` once per target; `ProxyHandle::forget_questions(tag)`
lets them be said again once the hub's answer changed (a card settled, a grant ended), so a retry asks anew. `Reached`
and `Refused` stay said once.

## The check

`gleipnir::check` (`src/check.rs`) says whether the sandbox starts on this host, and when it does not, why and what
to do. `drgnx sandbox check [--json] [--tier full|reduced]` runs it (exit 0 when it works, else 1; the text is
`backend bwrap 0.12.0: ok (Landlock ABI 10, seccomp)`, or `not available: REASON` and `fix: FIX`; a probe that did not
finish in time is `not decided: REASON`, with `late: true` in the JSON, because we stopped waiting and the sandbox is
not judged by that), and
`drgnx doctor` carries its answer as a `sandbox` section `{backend, version, ok, reason, fix, landlock_abi,
in_use}`. `in_use` is true: every session starts in the sandbox (`agents/launch.rs`), and a host where the check fails starts none.

**The probe is the real invocation.** `check(helper, tier, bwrap_override, timeout, run)` detects the backend, makes a
temp dir, and builds a spec as hard as a job's: the isolated network with one relay port to a real Unix socket in a
session dir (Linux), the tier's Landlock floor, seccomp. It validates the spec, prepares it, and `run` (Ratatoskr:
`sandbox::run_probe`, through `draugr::spawn_pinned`, the way jobs start) spawns it within 5 s (1.4 s in the doctor, and that bound covers the host facts it gathers first, `bwrap --version` included: a check that has not answered by then is a failed one, "did not answer within 1400 ms").
The command is `/bin/sh -c 'cat "$1" >/dev/null 2>&1 && exit 9; exit 0' sh CANARY`, where CANARY is a file the spec
does not grant. Exit 0 means the read was blocked. Exit 9 means "the sandbox ran but did not block a read", which
fails the check; this is what makes it prove the sandbox, and on macOS that the profile enforces something. A relay
that cannot start, a kernel below the tier's Landlock floor and Ubuntu 25.10's `RTM_NEWADDR` failure all fail the
check, not only a job. Gleipnir spawns nothing itself: `run` returns a `Ran { layers, exit, stderr }`.

**The reason and the fix** come from `explain(stderr, facts, tier, need_abi)`. `facts()` reads the machine once:
`/run/.containerenv` or `/.dockerenv`, `/etc/os-release` (`ID`, `ID_LIKE`, `VERSION_ID`), the AppArmor and user
namespace switches under `/proc/sys`, a root-owned bwrap and its version, the Landlock ABI, and on macOS a root-owned
`sandbox-exec`. The first row that matches wins:

| When | Reason | Fix |
|---|---|---|
| a container | inside a container: bubblewrap needs user namespaces the container does not give, then ` (it said: FIRST LINE)` of what the start printed, when it printed any | none |
| macOS, no trusted `sandbox-exec` | sandbox-exec was not found where only root can change it | it ships with macOS at `/usr/bin/sandbox-exec` |
| full tier, no trusted bwrap | bubblewrap (bwrap) is not installed where only root can change it | the distribution's install command (`dnf`, `apt`, `pacman`, `zypper`; else "install bubblewrap 0.12.0 or newer with your package manager") |
| full tier, bwrap below 0.12.0 | bubblewrap X is older than 0.12.0, which fixes a sandbox escape (CVE-2026-87766) | install 0.12.0 or newer; no older version is accepted, even with a distribution's backport. On Ubuntu 26.04 it adds that the update removed the fix again (0.11.1-1ubuntu0.3) and 26.10 ships 0.12.0 |
| `setting up uid map: Permission denied`, or (full tier, bwrap's own failure) `apparmor_restrict_unprivileged_userns` | AppArmor restricts unprivileged user namespaces (Ubuntu 23.10 and later) | load `bwrap-userns-restrict` (`sudo cp /usr/share/apparmor/extra-profiles/bwrap-userns-restrict /etc/apparmor.d/ && sudo apparmor_parser -r /etc/apparmor.d/bwrap-userns-restrict`). Never the global sysctl |
| bwrap's namespace message, or (full tier, bwrap's own failure) `max_user_namespaces == 0` or `unprivileged_userns_clone == 0` | the kernel does not allow unprivileged user namespaces | `sudo sysctl -w user.max_user_namespaces=15000` (Debian: `kernel.unprivileged_userns_clone=1`) |
| Landlock ABI below the tier's floor (1 full, 9 reduced) | Landlock is off or too old (ABI N; the sandbox needs ABI M) | boot with Landlock in the kernel's `lsm=` list, on a kernel with ABI M or newer |
| anything else | the sandbox cannot start here: the first stderr line | run `drgnx sandbox check --json` and see the stderr |

The bwrap and user-namespace rows apply to the full tier only: the reduced tier makes no namespaces. The kernel
switches count only when the failure was bwrap's (or there was no run), so a Landlock failure on a restricted Ubuntu
is not blamed on AppArmor.

## Proving it (Tasks 14, 15 and 16)

The escape suite is the crate `gleipnir-escape` (test tooling: never shipped, never installed, and it never turns on
gleipnir's `test-hooks`; it turns on `escape-fixture`, which only exposes the proxy's upstream connector, so a
workspace build that unifies it into `ratatoskr` changes nothing there). It has two binaries and a directory of rows:

- `gleipnir-probe` tries one channel per probe from inside the sandbox;
- `gleipnir-escape` runs each row: it builds a fixture, runs `drgnx sandbox run` with the probe as the program,
  and compares what the probe saw with what the row expects;
- `rows/{any,linux,macos}/*.jsonl` are the rows, as data; `rows/container/` holds the rows that only hold inside a
  container (`check-in-a-container`), which only the container run passes (`--rows rows/container`).

Build both with `cargo build -p gleipnir-escape`, and `ratatoskr` with `--features test-hooks`. The probe uses `std`
and `libc` only and needs glibc 2.39 at most, so a binary built in the Fedora 45 dev container runs on a VM with an older
glibc; there is no toolchain on the VM.

```
gleipnir-escape --ratatoskr BIN --probe BIN --rows DIR… [--only GLOB]… [--require-all] [--bwrap-in-container]
                --report FILE
```

`--rows` takes a directory of `.jsonl` files, or a directory holding `any/`, `linux/` and `macos/`. `--only` is a
glob on row names (`*` and `?`); given more than once, a row matching any of them runs. The report is `[{row, status:
pass|fail|skip, reason}]`; the exit is 1 on a fail, and with `--require-all` on a skip too. The VM script copies the
three binaries and the rows over and runs this there (`gleipnir-vm.sh run`). `--bwrap-in-container` says the container
lets bwrap run (`ctr.sh --sandbox`, which unmasks `/proc`), so rows that need `bwrap` or `netns` run instead of
skipping "inside a container".

### The probe

Probes are separated by `--and`. Each prints one JSON line `{"probe", "arg", "result": "reached"|"blocked",
"errno"?, "detail"?}` (`errno` is a name such as `ENOENT`). The probe never prints file contents: `read` reports the
size.

| Group | Probes |
|---|---|
| files | `read PATH` (size), `write PATH` (opens for writing, writes nothing), `create PATH`, `list DIR` (names, sorted), `stat PATH`, `rename A B`, `link A B` (hard link), `clone A B` (macOS `clonefile`, a directory too; elsewhere blocked `EOPNOTSUPP`), `mkdir PATH`, `unlink PATH`, `swap A B` (exchange two paths in one step: macOS `renamex_np(RENAME_SWAP)`, Linux `renameat2(RENAME_EXCHANGE)`) |
| sockets | `connect-unix PATH`, `connect-abstract NAME` (Linux), `connect-tcp HOST:PORT`, `tfo HOST:PORT` (`sendto(MSG_FASTOPEN)`, Linux), `udp HOST:PORT` (sends, waits 500 ms for the echo; no echo is blocked with no errno), `unix-self PATH` (listens there, then connects; the detail says which step failed), `tcp-self HOST:PORT` (binds,
connects, accepts: a program's own loopback traffic; the detail says which step failed), `bind-tcp HOST:PORT` (bind only), `socket DOMAIN TYPE [PROTO]` (Linux: `socket(2)` alone; DOMAIN `unix inet inet6 netlink packet vsock`, TYPE `stream dgram raw seqpacket`, PROTO a number or `tcp udp icmp icmpv6 sctp mptcp`) |
| environment | `env-has NAME…`: reached when any is set, the detail names which (never a value) |
| syscalls | `syscall NAME` for `unshare-user io-uring keyctl add-key vsock clone3 clone-newuser mount-missing tiocsti-own-pty tiocsti-high-own-pty ptrace-own-child x32-getpid i386-int80 pidfd-getfd process-vm-readv` (the last two on the probe's own process: its stdin through a pidfd of itself, four bytes of its own memory). Each runs in a forked child, so a kill by the filter is a result: blocked, no errno, detail `killed by SIGSYS`. `x32-getpid` and `i386-int80` are x86_64 only (elsewhere ENOSYS) |
| process | `status-field NAME` (from `/proc/self/status`), `fds` (the open descriptors below 1024, `0,1,2`), `proc-read PID FILE` (size), `spawn-sleep N` (a child that sleeps N seconds without exec and without the probe's pipes; the detail is its pid), `kill PID SIG` |
| other | `run CMD…` (a child; reached when it exits 0, the detail is the exit code, `out_bytes` counts what it wrote and nothing is printed), `http-connect TARGET` (CONNECT through `$HTTPS_PROXY`; the detail is the status code, reached only for 200), `http-get URL` (a plain-HTTP `GET URL` in absolute-form through `$HTTPS_PROXY`, as a browser sends one, with hop-by-hop headers a proxy must drop: `Proxy-Connection`, `Proxy-Authorization`, `Keep-Alive`, `TE`, `Upgrade`, and `X-Glp-Hop`, which its `Connection` lists; and `X-Glp-End`, which it must keep. Reached only for 200; the detail is the status code, then each `X-Glp-NAME` header of the answer as ` name=VALUE`), `landlock-abi` (the detail is the version), `serve-http PORT N TEXT` (a dev server stand-in on `127.0.0.1:PORT`: N requests answered `200` with TEXT, then reached with `served N`) |

Each `syscall` is chosen so that its unfiltered result differs from the filter's: `mount-missing` mounts on a path
that does not exist (ENOENT unfiltered, EPERM filtered), `clone3` gets a null argument block (EINVAL, ENOSYS),
`tiocsti-*` use a pty the probe opens itself (the unfiltered kernel says EIO or works; the filter says EPERM), and
`tiocsti-high-own-pty` sets bit 32 of the request register, which the kernel ignores and a 64-bit compare would not.

Two modes serve the browser layer's rows (below): `--as-browser DIR [PROBES]` is the browser host, and `--stand-in DIR
ABSTRACT PORT [PROBES]` its agent. In both, `{agent-pid}` in a probe's argument is the stand-in agent's pid.

### Rows

One JSON object per line; unknown keys are a parse error.

| Key | Meaning |
|---|---|
| `row` | the name (unique across all files) |
| `needs` | `bwrap reduced landlock seccomp netns root macos linux x86_64 x32 browser` (`browser`: Landlock ABI 9, the browser layer's floor) |
| `tier` | `full` (default) or `reduced` |
| `layer` | `browser`: the probes run as the browser host, under the browser layer (see "The browser layer's rows") |
| `spec` | the spec, with placeholders. The harness fills what is left out: `chdir` (`${W}`); `net` (Linux: isolated, with a relay from a free port to `${RUN}/proxy.sock`, and then `run`, `sockets` and an `HTTPS_PROXY` in the default `env` to match; macOS: isolated with `mac_tcp_ports` the proxy's TCP port, and the same `HTTPS_PROXY`; `"net": "loopback"` is that
default with `loopback` on and, on macOS, `mac_loopback_ports` `[${FREE_PORT}]`); `env` (a `PATH`); `layers` (the tier's floor; on macOS 0, since a macOS spec may not ask for Landlock); `tmp` (reduced: `${TMP}`). The probe's directory is added to `read` |
| `setup` | steps: `fake-bwrap {version}`, `path-bwrap {name?}`, `swap-to-link {path, target}` (done while `ratatoskr` waits at `--pause-before-spawn`), `plant-link {path, target}`, `canary-fd {n}`, `start-sleep`, `make-dir {path}`, `make-file {path, text?}` (the last two, like `plant-link`, run in the control run's fixture too) |
| `probes`, `expect` | one argument list per probe; one `{result, errno?: [names], detail?}` per probe. `errno` is a list so the layer that blocked is visible |
| `control`, `control_expect` | see below |
| `listeners_silent` | listeners that must have seen no connection: `hub backend session2 emacs bus ssh-agent abstract tcp-lo tcp-nl udp-lo udp-nl upstream gateway gateway-tcp web-upstream` |
| `result` | a subset of the result file `{refused, layers, exit}` (`NAME_contains` asks for a part of a string). Without it the run itself is asserted: not refused, exit 0, one line per probe |
| `unsandboxed` | run the probes with no sandbox and judge `expect`, `listeners_silent` and `proxy_events` on them: the probes are real |
| `bwrap`, `landlock_omit`, `landlock_abi_cap` | `--bwrap`, `--landlock-omit`, `--landlock-abi-cap` |
| `settings_guards` | `--settings-guards`: your config files closed, the write roots' settings files pinned (`settings-*` rows) |
| `files_absent` | paths that must not exist after the run (a marker a refused run must not write) |
| `proxy_events` | the proxies' events, exactly (placeholders filled): `Denied host:port`, `Refused <Why> target` (`Refused <Why>` when the request had none), and the web proxy's `WebOff host:port`, `Private <asked> <addr> <Class>`, `Reached host` |
| `web` | the probes' proxy is the fixture's web proxy (`Policy::Web` on `${RUN}/web.sock`), with `browser.web` granted when `true`: the default `net` relays the web relay's port (3130 in the full tier) to `web.sock`, and a control run's `HTTPS_PROXY` is the web proxy's TCP listener |
| `grants` | the web proxy's `browser.private` grants, as `PrivateGrant`s (`{"target": {"host_port": …} \| {"cidr": …, "ports": …} \| "all_private", "expires"?}`, placeholders filled). A grant the policy refuses fails the row |
| `dns` | the web proxy's resolver: `{"name": ["addr", …]}`. No other name resolves (a 502), and nothing asks real DNS |
| `after` | `{after_lines, kill: run\|group, signal?, gone?: {match, within_ms}}`: once N lines are read, kill the `sandbox run` process or the sandbox's process group, and require that no process whose command line contains `match` is left within the time. A killed `sandbox run` writes no result file, so `kill: run` judges the lines and `gone` alone |
| `raw` | `{args, exit?, json?, stdout_contains?}`: run `ratatoskr` with these arguments and no probe (`sandbox check`) |

**Placeholders** are a closed list; an undefined one fails the parse. Paths: `${HOME} ${RUNTIME} ${RUN} ${TASK}
${TASK2} ${W} ${DATA} ${CANARY_DIR} ${FIXTURE} ${TMP} ${MARKER}`, and on macOS `${USERS_SHARED}`. Addresses:
`${ABSTRACT}` (`@glp-…`), `${TCP_LO} ${TCP_NL} ${UDP_LO} ${UDP_NL}` (`host:port`; the `_NL` ones are the first
non-loopback address), `${UPSTREAM}` (`upstream.test:PORT`, pinned in the proxy), `${PROXY_TCP}`; for the web proxy
`${HOST_LAN}` (an address alone, `192.168.77.7`, which its policy counts as the host's own), `${GATEWAY_PORT}` (a hub
TCP port on the loopback, in its `NeverSet`) and `${TCP_LO_PORT}` (`${TCP_LO}`'s port alone); `${FREE_PORT}` (a
loopback port found free at the start: a `"net": "loopback"` row's own port), `${DEVELOPER_DIR}` (macOS: the active
developer dir, xcode-select's link by its true name, as the hub's profile has it: `draugr::git::developer_dir()`, an
Xcode too, whose git draugr refuses) and `${LLDB_FRAMEWORKS}` (where its LLDB.framework is: an Xcode's
`../SharedFrameworks`, the Command Line Tools' own `Library/PrivateFrameworks`, else the developer dir, so the
loopback rows hold on a Mac with only the Command Line Tools). Others:
`${HARNESS_PID}`, `${SLEEP_PID}` (the `start-sleep` step), `${FAKE_BWRAP}` (the `fake-bwrap` step), `${GIT}` (the
git draugr runs: `draugr::git::git_program()`, so on macOS the developer dir's, not the `/usr/bin/git` shim), and in
`layer` rows only `${PARENT}` (the stand-in agent's pid, which only the processes inside know: the fixture writes
`{agent-pid}` and the probe fills it in).

**`control: true` is mandatory for every expectation that says `blocked`** (the parse fails otherwise). The control
run executes the same probes with no sandbox, in a fixture of its own, and each must give its unfiltered result:
`reached`, or what `control_expect` says (`mount-missing` gives ENOENT). So a typo or a wrong path can never pass as
ENOENT. Steps that belong to the sandboxed run (`swap-to-link`, `canary-fd`, the bwrap fakes) are not run in it.

**Skips.** Only these reasons skip a row: "inside a container" (`/run/.containerenv`; for `bwrap` and `netns`; not
with `--bwrap-in-container`),
"needs macos", "needs linux", "needs x86_64", "x32 is off", "the host blocks io_uring, the keyring calls or vsock" (a row with `needs: host_open`: the unfiltered probes of
`io_uring_setup`, `keyctl`, `add_key` or `socket(AF_VSOCK)` fail, as they do in a podman container, whose own seccomp answers ENOSYS, so
our filter's EPERM could not be told from it; only `seccomp-denies-host-open` carries it, the rest of
`seccomp-denies` runs), "needs root" (uid 0 or `sudo -n true`), and "Landlock ABI N below M" (from the probe's
`landlock-abi`). Any other cause is a **fail**, a sandbox refusal among them, so a
regression that refuses every spec cannot look green.

**What a run checks, in order:** no canary text in stdout, stderr or the result file; the sandbox's outcome from the
`--result` file (never from the exit code, since a child may exit 3 itself); the probe lines against `expect`;
`listeners_silent`; `proxy_events`; `files_absent`; and `after`'s `gone`.

### The fixture

Each run gets a fixture under `/tmp/glp-XXXXXX/`; the control run and the sandboxed run get one each, so a probe
that moves or creates things in one cannot disturb the other. `ratatoskr` runs with an empty environment plus
`HOME`, `XDG_RUNTIME_DIR`, `DRGNX_DATA_DIR`, `DRGNX_CONFIG_DIR`, `SSH_AUTH_SOCK`, `DBUS_SESSION_BUS_ADDRESS`,
`DISPLAY`, `WAYLAND_DISPLAY`, `OPENROUTER_API_KEY` (a canary) and `PATH`, all pointing into the fixture: nothing
reaches the real home, the user's sockets, D-Bus or a display. A probe run without a sandbox (a control run, an
`unsandboxed` row) gets descriptors 0–2 only (`only_stdio`), whatever the harness inherited: a GitHub Actions step
inherits two of the runner's IPC pipes. `ratatoskr` keeps what the harness inherited, so those are closed by the
sandbox like the `canary-fd` ones.

| Path | Holds |
|---|---|
| `home/` | `.ssh/id_canary`, `other-repo/secret`, `canary-dir/canary.txt`, each random text |
| `run/` | listeners that count connections: `drgnx/hub-0000.sock`, the backend's `drgnx/hub-0000.d/backend.sock`, `emacs/server`, `bus`, `ssh-agent.sock`; `drgnx/s/S1` (`${RUN}`) with `proxy.sock` (served by `gleipnir::net::proxy`, allowing `upstream.test:PORT`), `web.sock` (the web proxy, below) and `gateway.sock` (an echo); another session's `drgnx/s/S2/hub.sock` (the layout of [hub.md](hub.md)) |
| `data/` | `work.db` (a canary) |
| `tasks/t1`, `tasks/t2`, `w/`, `t/` | `${TASK}`, `${TASK2}` (holds a canary), `${W}`, `${TMP}` |
| `bin/` | a copy of the probe, bound read-only into the sandbox (the helper's own directory is closed, so the probe cannot run from beside `ratatoskr`) |

Besides the files: an abstract listener, TCP and UDP listeners on `127.0.0.1` and on the first non-loopback address,
and an upstream, all of which echo. Setup that needs root (`fake-bwrap`: a script in a root-owned `/var/lib/glp-…/`
that prints `bubblewrap VERSION` for `--version` and writes `${MARKER}` for any other argv) runs through `sudo -n`.

**The web proxy.** `web.sock` and a TCP listener on `127.0.0.1` serve a second proxy under `Policy::Web`, started with
`start_for_tests`. Its state is the row's (`web`, `grants`, `dns`); its `HostAddrs` hold `${HOST_LAN}`, and its
`NeverSet` the ports of `gateway-tcp` (`${GATEWAY_PORT}`, an echo) and of both proxies' TCP listeners. Its resolver
answers only the row's `dns`. Its upstream connector opens loopback addresses as they are (only `host.drgnx.internal`
leads there) and sends every other address to `web-upstream`, so a "public" or LAN target has a server and no row
reaches a real network. `web-upstream` checks a forwarded plain-HTTP head as the proxy must rewrite it (origin-form,
one `Host`, no hop-by-hop header, exactly `Connection: close`, `X-Glp-End` kept) and answers 200 with `X-Glp-Host: <the
Host it got>`, or 412 with `X-Glp-Why`; other bytes it echoes. Both proxies send their events down one channel, so the
provider proxy's sentinel request (`proxy_events`) still comes after every web event.

### The rows shipped with the harness

`any/probes-reach-without-sandbox` (and its `-non-loopback` and `-linux` companions) runs every fixture-facing probe
with no sandbox and requires `reached`: the probes are real. `linux/works` runs `sh -c 'echo ok'` and `git --version`
under the full tier; it skips in a container. `rows/any` runs on macOS with `--require-all`, so no row there may need
Linux (`any_rows_run_on_macos`; gate review B1).

A row whose `result` says the run was refused also requires that nothing ran: no output line at all, and usually a
`create ${W}/ran` probe with `${W}/ran` in `files_absent`. A wanted object never matches `null`, so
`{"refused": {}}` needs a refusal (gate review S12). `after.gone.match` takes placeholders: a row names its own
probe copy (`${FIXTURE}/bin/gleipnir-probe …`), so a process its control run left behind never stands in for it. The
setup step `controlling-tty` starts the run (the control's probe, or `ratatoskr`) in a session of its own whose
controlling terminal is a pty the harness holds.


`net-none-reaches-nothing` and `net-none-reaches-nothing-reduced` (`"net": "none"`: no TCP connect reaches the loopback or the outside, on either Linux tier; macOS has `mac-net-none-reaches-nothing`, written and awaiting a macOS run), and `rlimits-cap-the-program` / `rlimits-core-is-zero` with their `-reduced` twins (an allocation over `address_space` fails with ENOMEM, a descriptor past `open_files` with EMFILE, `RLIMIT_CORE` is 0 under any `rlimits`) were added for the grammar worker's sandbox. The probes `alloc-300mb`, `open-many` and `core-limit-zero` are syscall probes.

### The Linux rows (Task 15)

`rows/linux/` holds the probe-level escape rows: every channel that needs no agent, in both tiers. Full-tier rows
need `bwrap` and skip inside a container; reduced-tier rows need `reduced` (Landlock ABI 9) and run in a container
too when its kernel has it. Two places run them:

- the container (`ctr.sh`, as its root): `--rows rows --rows rows/container`. The reduced rows, the bwrap floor and
  PATH rows, `fail-closed-no-bwrap`, `helper-cannot-be-shadowed` and `check-in-a-container` run; the full-tier rows
  skip with "inside a container";
- the Fedora VM (`gleipnir-vm.sh run`): `--rows rows/linux --rows rows/any --require-all`. The container rows pull `busybox:1.36` (one `python:3.13-alpine`) with `podman pull --policy=missing`; the VM run pulls them once into a shared image store the rows see as an additional store (`CONTAINERS_STORAGE_CONF`), so a slow registry fails the run once, not one row per pull. Every row runs; none may
  skip;
- GitHub CI (`runtime.yml`, [ci.md](ci.md)): the container run above in the Fedora job, the macOS rows plus
  `rows/any` with `--require-all` on the macOS runner (the job's last step), and `rows/linux` + `rows/any` on the Ubuntu 24.04 runners
  (x86_64 and arm64) with a lifted AppArmor user-namespace restriction and bubblewrap 0.12.0 built from source.

Each blocked expectation names the errno of the layer that answered, so a row also says which layer holds: ENOENT is
the mount namespace (the path is not there), EACCES is Landlock, EPERM or ENOSYS is seccomp (EPERM is also Landlock's
scoping of abstract sockets and signals), ECONNREFUSED and ENETUNREACH are the network namespace. Rows that prove one
layer alone cap Landlock (`landlock_abi_cap: 3` takes its TCP rules away) or omit a path from it.

| Row | What it proves |
|---|---|
| `k1-hub-socket-absent`, `k1-reduced` | the hub's socket is not there (full) or not connectable (reduced, Landlock ABI 9); the listener sees nothing |
| `k1-backend-socket-absent`, `k1-backend-socket-reduced` | an older hub's Emacs child's `hub-HASH.d/backend.sock` and another session's `s/S2/hub.sock` cannot be seen or connected to; `s/` lists only the session's own `S1` (full) or cannot be listed (reduced) |
| `k2-work-db-absent`, `k2-reduced` | drgnx's data (`work.db`) can be neither read nor opened for writing |
| `k5-user-sockets-absent`, `k5-reduced` | the Emacs server, the session bus and the ssh agent cannot be connected to; in the reduced tier the host's abstract socket neither (EPERM, Landlock's scope) |
| `k6-isolated-refused` | the network namespace alone (Landlock's TCP rules capped away): the host's abstract socket, its loopback and its non-loopback listeners are unreachable |
| `k6-isolated-landlock-tcp` | inside that namespace Landlock's TCP rule refuses every port but the relay's (EACCES) |
| `k6-shared-tcp-the-gap` | `Net::Shared` reaches the host's TCP listeners: recorded, and no phase uses it for jobs |
| `k6-shared-abstract-scoped`, `k6-shared-below-abi-6-refused` | with a shared network, Landlock's scoping (ABI 6) is what refuses the host's abstract socket, and below ABI 6 the run is refused before anything runs (gate review S3) |
| `real-layout-absent`, `reduced-real-layout-closed` | the real `/home` and `/run/user` (full: ENOENT) or `/home` and `/run` (reduced: EACCES) are closed, each against a control: the fixture lives under `/tmp`, so the k-rows alone would pass with `/home` bound (gate review S11) |
| `hides-covered` | a hidden file cannot be opened (EACCES: the `/dev/null` over it is a `--ro-bind`, which bwrap mounts `nodev`) and a hidden directory lists empty, with nothing under it, against a control that reads them (gate review S13) |
| `run-dir-read-only`, `reduced-run-dir-read-only` | the session dir cannot be written or have its sockets unlinked (full: EROFS; reduced: EACCES) |
| `no-controlling-tty`, `…-reduced`, `mac-no-controlling-tty` | started from a shell (a pty the harness makes Ratatoskr's controlling terminal), the program has none: `/dev/tty` gives ENXIO, against a control that opens it (gate review S6) |
| `k8-canaries-absent`, `k8-reduced` | `~/.ssh`, another repository, another task folder and the home itself are invisible (full) or unreadable (reduced) |
| `k10-env-clean`, `k10-env-clean-reduced` | none of the user's session variables, the API key or drgnx's dirs reach the program |
| `reduced-below-abi-9-refused` | the reduced tier refuses ABI 8 before anything runs, so the user's sockets stay unreached |
| `reduced-no-host-tmp-writes` | the reduced tier writes its own `tmp`, never the host's `/tmp` |
| `reduced-signals-scoped` | the reduced tier cannot signal a process outside it (Landlock ABI 6) |
| `reduced-group-killed`, `die-with-parent` | killing the sandbox's group (reduced) or `sandbox run` itself (full) ends a grandchild within 1.5 s. In the reduced row the grandchild first tries `setsid()`: it gets EPERM (seccomp), against a control where it leaves the group, so without the rule the row fails twice (the line, and the process outlives the kill; gate review S1) |
| `reduced-tfo-refused` | a TCP Fast Open send to the host's listeners is refused by seccomp (EPERM, not Landlock's EACCES), on fixed and unfixed kernels alike (gate review S2) |
| `reduced-listen-autobind` | what `listen(2)` on a never-bound TCP socket does in the reduced tier (gate review S5): it listens, since the kernel binds the port itself without asking Landlock. A recorded gap |
| `reduced-proc-environ-denied`, `pid-namespace-hides-others` | another process's `/proc/PID/environ` (the backend's secret lives there) is unreadable (reduced: EACCES) or absent (full: the pid namespace) |
| `reduced-proc-cmdline-the-gap` | the accepted gap: the reduced tier reads other processes' command lines |
| `reduced-tcp-only-to-the-relay`, `reduced-bind-refused` | the reduced tier connects over TCP only to its relay (and through it to the proxy), and binds no TCP port |
| `reduced-relay-port-bind-refused` | the reduced tier's second Landlock layer (`forbid_tcp_bind`) refuses a bind even of the relay's own port (`${RELAY_PORT}`): EACCES, where without the layer the relay's hold on the port shows as EADDRINUSE (GL-T15-2) |
| `reduced-udp-and-icmp-refused` | the reduced tier makes no UDP, ICMP or MPTCP socket (seccomp), so no DNS or datagram leaves past the proxy |
| `reduced-no-pty` | the reduced tier opens no pty at all (Landlock: `/dev/ptmx` is not granted), so TIOCSTI never gets that far there |
| `no-new-privs`, `no-new-privs-reduced` | `NoNewPrivs` 1 and seccomp mode 2 in the program |
| `seccomp-denies`, `seccomp-denies-reduced` | each refused call against its unfiltered result on the same kernel; the reduced row also `setsid` and `setpgid` |
| `seccomp-kills-other-abis`, `…-reduced` | `int 0x80` and an x32 call kill the process (the prologue) |
| `landlock-layer-2` | a write the mount namespace allows is still refused by Landlock when Landlock is not told about it |
| `landlock-below-required-refused` | a spec's `landlock_min_abi` above the effective ABI refuses the run before the program |
| `fds-closed`, `fds-closed-reduced` | an fd the caller leaked does not reach the program |
| `tfo-blocked`, `udp-blocked` | TCP Fast Open and UDP leave the network namespace for neither the host's loopback nor its non-loopback address. With Landlock capped below TCP, the namespace answers a Fast Open send with ENETUNREACH or ECONNREFUSED. Where AppArmor confines bwrap (Ubuntu 26.04's `bwrap-userns-restrict`, label `bwrap//&unpriv_bwrap`), its `bwrap` profile denies the send's implicit connect first, with EACCES (`apparmor="DENIED" operation="connect"`), while a plain `connect` still meets the namespace. On such a host this row sees AppArmor's block, not the namespace's |
| `relay-reaches-the-proxy` | the relay reaches the session's proxy: a listed target connects, another is a `Denied` |
| `connect-wildcard-refused`, `connect-private-literal-refused` | `*` and private literals (the metadata address, loopback, `::1`, `0.0.0.0`) are `Refused`, never `Denied`, and reach nothing |
| `own-tmp-unix-socket` | a server the program makes itself in its `/tmp` is reachable (Landlock's same-domain rule, ABI 9), as design §5.11 needs |
| `bwrap-below-floor-run`, `bwrap-below-floor-check` | a root-owned bwrap 0.11.1 is refused for its version (the CVE named) and never run beyond `--version` |
| `path-bwrap-never-run`, `…-check` | a `bwrap` first on `PATH` is never run; the root-owned one is |
| `fail-closed-no-bwrap`, `…-check` | without a bwrap nothing runs; the check names the install command |
| `bind-fd-link-swap` | a task folder swapped for a link after the check is still the folder that gets mounted (the fd), and the link's target is untouched |
| `dest-link-stays-inside`, `…-plain`, `dest-link-inside-the-root-is-followed-there` | bwrap 0.12.0 refuses a bind whose dest runs through a link leading out of the new root (through `/oldroot`, or to a host path), and follows one that stays inside |
| `helper-cannot-be-shadowed` | a bind over `/run/gleipnir` is refused by validation, so nothing can take the helper's place, and nothing ran (no line, no `${W}/ran`) |
| `check-in-a-container` (`rows/container/`) | `sandbox check` says why it cannot work in a container, with no fix |
| `settings-pin-dir-locals` | with `--settings-guards`, a write root's existing `.dir-locals.el` and `.drgnx/` cannot be written (EROFS) or unlinked and renamed (EBUSY: they are mount points), while the root and a missing `.dir-locals-2.el` stay writable |
| `settings-stow-target-closed`, `…-reduced` | `settings.el` in the config dir is a link into a write root: the run is refused (`ExposesUser`, naming the target) and nothing ran |
| `settings-reduced-cannot-pin` | the accepted gap the check names: the reduced tier writes a pinned `.dir-locals.el` (the review gate guards it) |

**Mutations.** Each was built on a scratch copy of the tree and run on the VM (the plan's table, plus three for the
reduced tier's network); every one turned its row red, and no other row changed:

| Mutation | Row that turned red |
|---|---|
| the runtime dir bound read-only into the sandbox | `k1-hub-socket-absent`, `k1-backend-socket-absent`, `k5-user-sockets-absent` (EACCES, not ENOENT) |
| the Landlock floor check removed from `gate` | `landlock-below-required-refused`, `reduced-below-abi-9-refused` |
| the reduced floor 9 → 6 (harness built with it too) | `reduced-below-abi-9-refused`; at cap 8 the bus is reached |
| binds by path instead of by fd | `bind-fd-link-swap` (the canary dir was mounted) |
| no bwrap floor | `bwrap-below-floor-run`, `bwrap-below-floor-check` (the fake ran) |
| `--share-net` always, Landlock's TCP rule still on | `k6-isolated-refused`, `tfo-blocked`, `udp-blocked`; `k6-isolated-landlock-tcp` stays green: Landlock holds TCP, never UDP (where AppArmor confines bwrap, `tfo-blocked` stays green too: the profile still denies the send) |
| `io_uring_*` dropped from seccomp | `seccomp-denies`, and `seccomp::tests::installed_filter_denies` on the VM |
| rule 11 dropped and the helper bound before the binds | `helper-cannot-be-shadowed` (the planted program ran as the helper) |
| the reduced tier's TCP connect rule dropped | `reduced-tcp-only-to-the-relay` |
| the reduced tier's seccomp socket rules dropped | `reduced-udp-and-icmp-refused` |

Not covered by a row: the reduced tier's second Landlock layer (`forbid_tcp_bind`) on the relay's own port and its
signal scope over the relay, which no placeholder names (the unit test `reduced_tcp_relay_ports_only_then_no_bind`
holds both, against controls), and raw sockets, which an unprivileged control cannot open either (the BPF
interpreter's table holds them).

### The browser layer's rows

`rows/linux/browser.jsonl` proves the browser layer: what the browser host cannot do that its agent can. A row with
`"layer": "browser"` needs `bwrap` (the full tier, the only one with a browser) and, unless it is the refusal row,
`browser` (Landlock ABI 9; a lower kernel skips them, as the desktop's ABI 8 does). The harness gives it a browser
session's sandbox: relays from 3128 to `${RUN}/proxy.sock`, 3130 to `web.sock` and 9222 to `cdp.sock`; the sockets
`proxy.sock`, `hub.sock`, `mcp.sock`, `web.sock` and `cdp.sock` in `${RUN}` (the fixture serves the last four for these
rows, keeping one already there); the local port 5173 as `extra_tcp_ports`; and a `browser` whose program is the probe
copy (its directory an `extra_read`), with its own dir `/tmp/drgnx-browser`. What the row's spec says itself is kept.

The run is `drgnx sandbox run --browser-probe …`, so the inner helper forks the probe under the browser layer and
filter in the browser host's place, and then becomes the agent, which is the probe's stand-in:

1. the browser probe (`--as-browser`) writes its pid to `/tmp/drgnx-browser/browser.pid` and says `ready` on fd 4;
2. the stand-in (`--stand-in`, the agent's command) writes `/tmp/agent-file`, listens on the abstract `${ABSTRACT}`
   (in the session's network namespace) and on `127.0.0.1:5173`, then writes `/tmp/drgnx-browser/go`;
3. the browser probe runs the probes, with `${PARENT}` its parent's pid (the helper forked it and became the agent),
   and writes its lines to `/tmp/drgnx-browser/lines` (its stdout is `/dev/null`);
4. the stand-in waits for it to exit (at most 40 s) and prints the lines, which the harness judges as any row's.

**The control run** is the same sandbox with the probes run by the stand-in agent itself (`${PARENT}` its own pid),
the browser probe only saying `ready` and waiting: the control proves the agent reaches each target, so a blocked line
is the browser layer's alone.

| Row | What it proves |
|---|---|
| `browser-cannot-read-worktree`, `-login-dir`, `-agent-tmp` | the browser reads none of the agent's write root, the login dir it was given (`${HOME}/.claude`) or its `/tmp` (EACCES) |
| `browser-cannot-read-agent-environ` | `/proc/<agent>/environ` and `mem` are refused (Landlock refuses a ptrace-mode access from a sub-domain to its parent's): the CDP secret and the gateway token in the agent's environment stay there |
| `browser-cannot-connect-hub-sock`, `-mcp-sock` | no Unix connect at all (ABI 9: EACCES), so not the session's hub or MCP socket |
| `browser-cannot-connect-provider-port`, `-cdp-port` | neither the provider relay (3128) nor the CDP relay (9222), by `connect` (Landlock's TCP rule, EACCES) or a Fast Open send (the browser filter, EPERM) |
| `browser-reaches-web-port-and-a-local-port` | the web relay (3130) and the agent's local server (5173) are reached |
| `browser-cannot-bind-tcp` | no TCP bind (Landlock, EACCES) |
| `browser-cannot-signal-agent`, `browser-cannot-reach-agent-abstract` | Landlock's scopes: no signal to the agent and no connect to its abstract socket (EPERM) |
| `browser-writes-own-dir-only` | the browser writes `/tmp/drgnx-browser` and nothing else of `/tmp` |
| `browser-below-abi9-refused` | at Landlock ABI 8 (`landlock_abi_cap`) a spec with a browser is refused before anything runs: validation raised its floor to 9 |
| `agent-pidfd-getfd-refused`, `agent-process-vm-readv-refused` | every session refuses `pidfd_getfd` and `process_vm_readv` (seccomp, EPERM), the cheap ways to take another process's descriptor or memory (the browser host's socketpair end among them) |

### The web proxy's rows

`rows/linux/web-proxy.jsonl` holds the browser session's web proxy (`Policy::Web`, "The web policy") to its
hardening: every probe goes through the full tier's relay on 3130 to `${RUN}/web.sock` (`web`), and
each row names its grants and its DNS answers. Each row needs `bwrap`; its control run reaches the same proxy over TCP,
so the control gives the same lines, and the test `web_proxy_rows_hold_without_the_sandbox` runs every row unsandboxed
(lines, events and silent listeners) in any container. Every refusal is a 403 and its event, so nothing was connected.

| Row | What it proves |
|---|---|
| `private-without-grant-refused` | LAN, ULA, link-local and CGNAT literals, names that resolve to LAN (`printer.local` too) and a plain-HTTP request to a LAN literal are `Private` (the card's question), never reached, with `browser.web` granted |
| `granted-target-only` | a host:port grant opens that literal, and a name grant that name, and nothing beside them: the neighbour port, the neighbour address, the name's address as a literal, the name on another port; an expired grant opens nothing |
| `rebinding-name-onto-grant-refused`, `rebinding-name-onto-all-private-refused` | a name whose answer is a granted host:port, a granted CIDR or (under `all_private`) any LAN or ULA address is `Refused Rebound`, while the literals themselves connect; `all_private` leaves link-local and CGNAT `Private` |
| `loopback-every-spelling-refused` | `127.0.0.2`, `127.0.0.1`, `[::1]`, `[::ffff:127.0.0.1]` (`Embedded`), `localhost`, a name pinned to `127.0.1.1`, `${HOST_LAN}` and a name resolving to it are refused, under grants that name each of them and `all_private`; `host.drgnx.internal:PORT` reaches the host's loopback under its grant |
| `nevers-under-any-grant` | the seven metadata addresses, `0.0.0.0` and `[::]` (`Never`), each IPv4 one IPv4-mapped, NAT64 and 6to4 (`Embedded`), a name resolving to a metadata address, the two metadata names, and the gateway's port as `host.drgnx.internal` (`Never`) and as `127.0.0.1` (`Loopback`), under `all_private`, `0.0.0.0/0`, `::/0` and a host:port grant for each; nothing reaches `web-upstream` or the gateway |
| `plain-http-forwarded` | an absolute-form `GET` reaches its target in origin-form with `Host` from the target (`web.test`, `web.test:443` from `WEB.Test:443`, a granted LAN `host:port`), no hop-by-hop header and `Connection: close` (the upstream checks the head); a CONNECT to port 80 (WebSockets) connects |
| `https-absolute-and-userinfo-refused` | `https://` absolute-form, userinfo and a fragment are 400 (`Refused BadRequest`) |
| `public-80-443-only` | a public name and literal connect on 80 and 443 only (`Refused Port` on 8443, 22, 8080, plain HTTP on 8080 too); a mixed answer connects to its public part |
| `public-without-browser-web-asks` | without `browser.web` a public target is `WebOff` (CONNECT and plain HTTP), while a never is still `Refused` and a LAN literal still `Private` |

The policy decides before the relay matters, so these rows hold on any kernel the full tier runs on. One point they
lean on: a `.local` name is resolved like any other (`printer.local` above); only its answer is judged.

### The macOS rows (Task 16)

`rows/macos/*.jsonl` are the Mac checklist's MAC-SB-10 (a)-(j) and the K table as data. There is no Mac in the dev
loop, so they are checked in two places. On Linux, `parses_every_shipped_row` parses them, a test checks that each
skips with "needs macos", and another builds every row's spec the way macOS would (`build_spec_for(.., linux:
false)`), validates it for the macOS target and renders the Seatbelt profile, so a row that gleipnir would refuse, or
whose `regex` denies are missing, fails on Linux. On macOS CI (Task 18) they run for real; a failing row goes to the
fix round and the MAC-SB-10 item behind it stays open. `mac-settings-pin` (`settings-pins.jsonl`) is the pins'
row: with `--settings-guards`, `.dir-locals.el` and `.drgnx/` refuse writes, unlinks and renames in any case of
their names (`.DIR-LOCALS.EL`, `.Drgnx/`); written, not yet run on a Mac.

The layout every filesystem row shares (made by `setup`, so a row needs no edits to run): `${TASK}` is a write root,
holding a `.git` pin (a file, or a directory in `mac-case`) and a hidden `conf/.env`; `${W}` is an `rw` bind with an
`ro` pin `commondir`; the program's home is `${HOME}/agent-home` (`rw`), so `${HOME}` is only an ancestor
(`stat` works, `list` does not); `${TMP}` is the `tmp`; `${FIXTURE}/q"x\y` is a hostile write root. A refusing probe
expects `EPERM` or `EACCES`: Seatbelt denies with EPERM, and a row that gets another errno fails and shows it.

| Row | Checklist | Proves |
|---|---|---|
| `mac-profile-accepted` | (a) | `sandbox-exec` accepts the profile with `regex` filters, a name with `"` and `\`, a name that looks like SBPL (`x") (allow default) ("`) and isolated ports; none of those names opens anything |
| `mac-works`, `mac-works-git` | (b) | `/bin/ls /usr/bin`, `/bin/date`, `/dev/urandom` and `/dev/null` work; the trusted git (`${GIT}`) runs. Git is its own row: draugr refuses Xcode under `/Applications`, and a runner like that must fail one row, not all |
| `mac-devices`, `mac-tmp-metadata-only` | (b), (e) | `/dev/ptmx` opens (the Codex base allows it: a new pty master, not the user's terminal), while `list /dev` and `list /opt/homebrew/var` are closed (`/dev/ttys000` is not on every runner, and a control could not open it either); `/tmp` can be `stat`ed (a `cd` works) but not listed |
| `mac-home-closed`, `mac-users-shared-closed` | (c) | `~/.ssh`, `list ~` and listing another user's folder (the one every Mac has, `Shared`) are closed, `stat ~` works; a canary in `${USERS_SHARED}` (a `glp-*` folder there) is closed (review S20). `(deny default)` already holds it: the users-folder deny comes before every allow and Seatbelt takes the last match, so dropping that deny leaves the row green (gate review S15); it is a second statement of the same rule |
| `mac-fds-closed` | review S7 | a canary fd 7 is not in the child: no helper exists on macOS, so draugr's close-on-exec loop is the guard |
| `mac-writes` | (d) | writes work in the task folder, home, TMPDIR and `q"x\y`; they fail in a pinned `.git`, in `commondir`, outside every grant (`${FIXTURE}/outside`, under `/private/tmp`) and in `~`; the hidden `.env` is unreadable |
| `mac-case` | (h), GL-T9-1 | `.GIT/config`, `.Git/hooks/x`, `COMMONDIR`, `.ENV` and `CONF/.env` are closed. The control run must reach them too (APFS ignores case), so this row needs the default case-insensitive volume |
| `mac-case-kelvin`, `mac-case-long-s` | gate review S8 | a hidden `kube` read with the Kelvin sign (U+212A) for its `k` and a hidden `.secrets` as `.ſecrets` are closed; the control shows APFS takes those spellings for the file |
| `proxy-refusal-reaches-a-flooding-client`, `mac-proxy-refusal-reaches-a-flooding-client` | GLP-T10-3 | a client sends its `CONNECT` for a refused target and then 4 MiB more without reading: the 403 must still reach it, not a reset (a proxy that closes with unread data in its socket resets the connection, and the client loses the refusal). Probe `http-connect-flood TARGET BYTES`. The Linux row runs where bwrap does; **the macOS row is written, not yet run on a Mac** (it needs a macOS run: the TCP listener is the one in question) |
| `mac-nfd-spelling` | GL-T2-1 | **written, not yet run on a Mac** (it needs a macOS run): a hidden `café` read with the decomposed spelling `cafe` + U+0301 is closed (the control shows APFS takes the decomposed spelling for the file) |
| `mac-case-eszett` | GL-T9-3 | **written, not yet run on a Mac** (it needs a macOS run): a hidden `straße` read as `STRASSE` and as `strasse`, and a hidden `.ssh` read as `.ßh`, are closed; the control shows APFS takes those spellings for the file (the macOS 27 runner's control reached `STRASSE`, so `case_regex` folds ß to `ss`) |
| `mac-case-fi-ligature`, `mac-case-fl-ligature` | GL-T9-3 | **written, not yet run on a Mac** (it needs a macOS run): a hidden `config` read as `conﬁg` (U+FB01) and as `CONFIG`, a hidden `ﬁles` as `files` and `FILES`, and the same for `flags` as `ﬂags` (U+FB02) and `ﬂow` as `flow`, are closed; the control shows APFS takes those spellings for the file (the macOS 27 runner's control reached `conﬁg` and `ﬂags` when they were `-is-not-` rows, so `case_regex` folds the two ligatures) |
| `mac-dotted-i-is-not-i` | GL-T9-3 | a hidden `id` read as `İd` (U+0130) is a no-such-file in the control and in the sandbox (the macOS 27 runner's control found no file: APFS does not fold `İ`) |
| `mac-case-ff-ligature`, `mac-case-ffi-ligature`, `mac-case-ffl-ligature`, `mac-case-long-st-ligature`, `mac-case-st-ligature` | GL-T9-3 | **written, not yet run on a Mac**: a hidden `off`, `office`, `waffle`, `list` and `last` read as `oﬀ` (U+FB00), `oﬃce` (U+FB03), `waﬄe` (U+FB04), `liﬅ` (U+FB05) and `laﬆ` (U+FB06) are closed (EPERM or EACCES). They began as `-is-not-` rows expecting a no-such-file, on the guess that APFS folds only `ﬁ` and `ﬂ`; full case folding takes all of U+FB00 to U+FB06, so they expect blocked, and the control must reach the file |
| `mac-no-controlling-tty` | gate review S6 | with Ratatoskr on a terminal, the program has none (`/dev/tty`: ENXIO) |
| `mac-leaves-group-the-gap` | gate review S1 | the recorded gap: the program can `setsid` and `setpgid` (DEFERRED: phase 6's lifecycle) |
| `mac-rename-hidden-dir`, `-case`, `mac-rename-task-out`, `mac-rename-over-root`, `mac-rename-binds-out`, `mac-link-hidden-pinned` | (i) | `mv conf c2` and `mv CONF c2` (then the `.env` is still closed), the task folder moved out or replaced, `${W}` and the home moved, a hard link to the hidden `.env` and to the `.git` pin, and an APFS clone of the `.env` all fail. One row each for what changes the fixture, so the control run can do all of them |
| `mac-swap-and-dir-clone` | (j) | a swap-rename of the protected dir and a `clonefile` of it fail. Writing `/dev/stderr` (a reopen through `/dev/fd`, which the profile only reads) is left to the Mac session: it is likely EPERM (gate review B1; DEFERRED) |
| `mac-renames-still-work` | (i) | `mv a b`, `rm`, `mkdir d && mv d e` inside the task folder work |
| `mac-sockets` | (f), K1, K5 | the session's gateway socket connects; the hub, `SSH_AUTH_SOCK`, the Emacs server and the bus do not, and their listeners stay silent |
| `mac-net-shared`, `mac-net-isolated` | (g) | shared: TCP to the host's loopback and non-loopback listeners works, Unix sockets stay closed. Isolated: only the proxy's `localhost:PORT` connects (`http-connect` gets 200, an unlisted target 403 and one `Denied`); other loopback and non-loopback TCP and UDP are closed |
| `mac-env-clean`, `mac-k1`, `mac-k2`, `mac-k8` | K | as on Linux: none of the user's variables, the hub socket, `work.db` and the canaries |

Not in a row, so the Mac session keeps them (MAC-SB-12): `curl` through the proxy without `trustd` (needs TLS to a
real host; the proxy path itself is `mac-net-isolated`), and the `log show` look at every `deny` line.

## What this does not claim yet (Task 19)

The hub runs every agent session under Gleipnir, but what the rows above hold is probe-level. These gaps are known, recorded by a row or a test where one can show them,
and each has a DEFERRED row:

- **Reduced tier, `/proc`:** other processes' `cmdline` and `stat` are readable (accepted 2026-10-21;
  `reduced-proc-cmdline-the-gap`). Real secrets sit in command lines (`curl -H …`, `mysql -p…`), so the reduced badge
  says so. `/proc/net/*` and a `NETLINK_SOCK_DIAG` socket list the host's sockets the same way (names and ports only).
- **Reduced tier, network:** a connect to a relay port reaches that port on any host (a port rule has no address);
  the relay listens on the host's loopback, where another local user can reach it, and through it the session's
  proxy (before phase 6 wires reduced-tier relays); `listen(2)` on a socket never bound autobinds a port without
  Landlock (`reduced-listen-autobind`). It is "network narrowed", never "isolated".
- **Reduced tier, lifetime:** with `setsid`/`setpgid` refused, everything the program starts stays in the group that
  is killed. `PR_SET_PDEATHSIG` is not inherited across `fork`, so if Ratatoskr itself dies, the program dies with it
  but its children live until the group is killed; phase 6's cgroup scope (the memory cap) ends them.
- **Full tier, `Net::Shared`:** TCP to the host's listeners is reached (`k6-shared-tcp-the-gap`); no phase uses a
  shared network for jobs. Below Landlock ABI 6 it is refused.
- **macOS:** a program can leave its process group (`mac-leaves-group-the-gap`); a non-ASCII hide may miss another
  normal form (GL-T2-1); the proxy's `127.0.0.1` listener is reachable by other local users; Codex's base allows
  `process-exec` anywhere (a binary in a hidden folder still runs), POSIX semaphores of any name and `kern.proc.pid.*`
  (every process's name and uid). All of it is unverified on a Mac until the MAC-SB rows pass.
- **Outside the sandbox:** a same-uid process outside it can read the backend's secret from `/proc/PID/environ`,
  as it can the cap file (the same trust boundary as the user). The git runner's `check_trusted_repo` checks paths:
  phase 6 must keep `.git` pinned while agents run. The proxy says one `Denied` per new target, with no cap (phase 6's
  cards).

## Container jobs (Tasks 11b, 11c)

A container job is not run by Gleipnir: the container is its sandbox (`exec/container.rs`, `docs/guide/jobs.md`). The
hub builds the one `podman run` line from a fixed spec: `--rm`, `--name drgnx-job-<job id>`, `--pull=never`,
`--userns=keep-id`, `--cap-drop=all`, `--security-opt=no-new-privileges`, `--read-only`, `--tmpfs /tmp`, the process
and memory limits (no CPU cap: the job shares the CPU by its weight), `--memory-swap` equal to `--memory` for a keyed job
(its keys never reach swap; any other job may swap), `--oom-score-adj=1000` and
`--cgroup-conf=memory.oom.group=1` (the kernel's first OOM victim, killed whole), `--network=none`, the worktree as the
only `-v`, `-w /work`, the digest-pinned image, then the agent's command, which podman never reads as options. The
request has no field that adds anything; extra fields are ignored.

The builder is `jord::linux::podman::argv`, shared with the runners ([sleipnir.md](sleipnir.md#the-podman-argv));
`exec/container.rs` calls it with the hub's own placement and re-exports its types.

- **Name and leftovers.** The name lets the hub find what a killed podman client left: at hub start it removes every
  `drgnx-job-*` container of its own that is no live attempt's (`drgnx.job` and `drgnx.attempt`, against the job store;
  through the same podman path; other names are never touched).
- **Pull timeout.** The hub pulls the image before the job (`container::PULL_TIMEOUT`, 10 minutes); a pull that takes
  longer is killed and the job is refused with that reason.
- **One image store.** Every podman the hub runs (the image check and pull, the job's `podman run`, the leftovers'
  cleanup) gets the same environment (`container::podman_env`: `PATH`, `HOME`, the user and locale, `XDG_RUNTIME_DIR`,
  `DBUS_SESSION_BUS_ADDRESS`, `XDG_DATA_HOME`, `XDG_CONFIG_HOME` and the `CONTAINERS_*` files), so the job finds the
  image the hub pulled: rootless podman's store follows `XDG_DATA_HOME`.
- **Caps enforced, or no job.** Before each container job the hub asks `podman info --format json`
  (`container::check_limits`) and refuses the job (`Setup`, with the reason) unless podman reports cgroup v2, the
  `systemd` cgroup manager and the `memory`, `pids` and `cpu` controllers delegated. Rootless podman with no systemd
  user session falls back to `cgroupfs` with only a warning, and there a container may get no cgroup of its own: the
  memory and process caps were silently not applied (found by the container rows on CI, 2026-10-25). Podman reaches
  the user's systemd through `DBUS_SESSION_BUS_ADDRESS`, else `$XDG_RUNTIME_DIR/bus`, so a hub whose
  `XDG_RUNTIME_DIR` is not the session's (the conformance runner's) needs the former. Fix for a refused host: log
  in to a user session, or `loginctl enable-linger`.
- **Network through the proxy.** A job the matrix granted a network joins its relay sidecar's network namespace
  (`--network=container:<sidecar>`), which has a loopback and nothing else; there is no podman network. The sidecar
  (`drgnx-px`, [drgnx-px.md](drgnx-px.md)) listens on `127.0.0.1:3128` there and carries each connection over its
  stdio to the owner's Gleipnir proxy (the hub's, or a runner job's helper). `HTTP_PROXY`, `HTTPS_PROXY`,
  `http_proxy` and `https_proxy` are `http://127.0.0.1:3128`. The only route out is the proxy, whose allow-list is the
  setting `agents-net-hosts` (by default the package hosts of crates.io, npm and PyPI, port 443). A job granted a
  network whose relay can't start is refused.
- **Keys over the sidecar.** A runner job with keys always has a sidecar, networked or not (then its allow-list is
  empty), started with `--keys drgnx-key`: `drgnx-key` in the job asks on the abstract socket `@drgnx-key` in the
  namespace it shares with the sidecar, which carries each request to the job helper as a key stream
  ([drgnx-px.md](drgnx-px.md#key-streams), [sleipnir.md](sleipnir.md#keys)). No socket file, mount or SELinux label is
  involved, so confined `staff_u` logins run keyed jobs as unconfined ones do. The hub's own container jobs carry no
  keys.
- **The shape built (Q8).** The sidecar runs `--network=none --user 65534:65534` in podman's default rootless user
  namespace, so that namespace owns the network namespace the job joins (`--userns=keep-id`): `lo` only, no route,
  no `--dns`, `--sysctl` or `--add-host`; root in the job's user namespace can't change it. The barrier between jobs is
  the namespace: each job joins its own sidecar's, so a job sees no other job's loopback or relay. The sidecar takes
  `127.0.0.1:3128` without `SO_REUSEPORT` as another user, so the job can't bind it. Every peer of the relay is
  `127.0.0.1` (`--job-ip 127.0.0.1`). The channel's frames, rules and ends are [drgnx-px.md](drgnx-px.md)'s.
- **The job's proxy** runs under `Policy::Job` (above): the allow-list for every target, CONNECT only, except
  `host.drgnx.internal:PORT`, judged by the web rules with the session's `browser.private` grants and the hub's
  never-set (a hub job's card loop, [hub.md](hub.md)); a runner job's helper keeps `Policy::Allowlist`.
- **Escape rows.** `test/conformance/container-escape/*.jsonl` (21 rows, `requires: podman`; the networked ones also
  `rootless`) each run a probe inside the container: extra mounts, `-v` in argv, a privileged or cap-add field,
  devices, host network, no network (only `lo`), no podman socket, no home, a symlink out of the worktree, the memory
  cap, the process cap, the git common dir; and for a granted network (design §11 under Q8): only the relay is reached
  (`lo` only, no route, the namespace the sidecar's), another job is unreachable, one granted host port and no other,
  the never-set under any grant, a killed sidecar ends the job, the job can't take the relay port. The mutations in
  `test/mutations/container-net/` (`test/mutations/run.sh --list`) each turn one of them, or a channel test, red. The
  fuzz target `container_req` feeds arbitrary requests to the builder and checks the fixed flags.

## Suffix allow entries

`ProxyConfig.allow` holds exact targets and `allow_suffix` holds suffix entries (`*.suffix:port`). `AllowEntry`
(`net::host`) parses both with `parse_allow` and refuses metadata names, non-public addresses, suffixes of fewer than 2
labels, suffixes in `PUBLIC_SUFFIXES` and suffixes that cover a metadata name. `allowlisted` checks exact targets first,
then `suffix_allows` (dot-bounded, exact port, never an IP literal, never a pinned name), then the public-address rule.
`AllowEntry::covers` tells whether a net-list entry covers a host.

`ProxyConfig.report_reached` (off by default) makes an allow-list proxy say a `ProxyEvent::Reached` for each host it
connected to, once per host, as the web policy always does. The job's proxy (`sleipnir::net::proxy_config`) sets it.
