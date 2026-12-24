# The terminal

The terminal's engine is libghostty-vt, Ghostty's terminal library (MIT), linked statically into the `drgnx-term` worker
through the crate `crates/hub/ghostty-vt-sys`. This page covers building the engine, the worker, the hub's
methods and the editor's side.

## Building the engine

libghostty-vt is written in Zig. **Zig is a build tool only**: it builds one static library, nothing Zig is installed
with drgnx, and nothing is downloaded by a build script.

- **Pins:** `crates/hub/ghostty-vt-sys/pin.toml` names the libghostty-vt release (1.0.x), the Zig minor it needs
  (0.17.x) and the sha256 of the two signed tarballs (the source and its dependency packages). `NOTICE` in the same
  directory lists every package built from them with its licence; a test checks it against `pin.toml`.
- **Getting the tarballs:** `crates/hub/ghostty-vt-sys/fetch.sh` downloads them into `tarballs/` (or
  `$GHOSTTY_VT_TARBALLS`), checks the sha256 and, when `minisign` is installed, the signature. The offline bundle carries
  the same two files. A build with the files missing stops and says so.
- **What the build does:** it checks the sha256 of both tarballs against `pin.toml`, unpacks them into `OUT_DIR`, and runs
  `zig build --system <deps> -Doptimize=ReleaseFast -Dcpu=baseline -Dtarget=<the Cargo target>` with a fresh, empty
  `ZIG_GLOBAL_CACHE_DIR` (a non-empty cache can crash Zig 0.17, and an empty one proves nothing else was used). It then
  links `libghostty-vt.a`. The build takes a few minutes on first use and is cached in the target directory.
- **Zig:** a `zig` 0.17.x on PATH (or `ZIG`); nothing installs it for you. CI's images get the same pinned Zig from
  `test/container/zig.sh` (see [the runtime](runtime.md#zig)); a missing or other Zig stops the build with a message
  naming 0.17.x.
- **Your own library:** `GHOSTTY_VT_LIB=<dir holding libghostty-vt.a>` links that instead and runs no Zig. At run time
  `ghostty_vt_check()` compares the library's `ghostty_build_info` with the pin.
- **Features:** `ghostty` (default) builds and links the engine; with it off the crate is empty, which is how a target
  whose link row does not pass yet (Android) builds its consumers. `no-simd` passes `-Dsimd=false` (no simdutf and no
  Highway, so no C++): the fallback if the symbol rows fail, and much slower.

### The link rows

`cargo test -p ghostty-vt-sys --test link_rows` (run it through the cargo wrapper, in a container):

| Test | Proves |
|---|---|
| `links_and_creates_a_terminal` | a terminal is created, written to and formatted back through the static library |
| `no_duplicate_compiler_rt_symbols` | the archive's compiler_rt cannot clash with Rust's `compiler_builtins` |
| `no_libstdcxx_reference` | the binary references no libstdc++ symbol and needs no C++ runtime library |
| `builds_offline` | the crate builds in a network namespace of its own, from the pinned tarballs |
| `notice_matches_pin` | `NOTICE` names both tarballs and every package built from them |

The macOS row (`aarch64-apple-darwin`, a cross-compile from Linux and the real link on the Mac lane) and the Android row
(`cargo check --target aarch64-linux-android -p ghostty-vt-sys`) run in the release's CI pass.

## The worker

`drgnx-term` (crate `crates/hub/glugg`) runs one terminal: the PTY master, the program on it, the engine's
`Terminal` and `RenderState`, and the key and mouse encoders. The engine's objects are not thread-safe, so the worker
has **one thread**: a poll loop over the PTY, its socket and the socket's listener (`src/run.rs`). libghostty stays out
of the hub's binary, and an engine crash ends one terminal, never the hub or the editor.

```
drgnx-term --socket PATH [--cols N] [--rows N] [--cell W,H] [--window N] [--dir DIR] -- PROGRAM [ARGS...]
```

The hub starts it; it runs PROGRAM on a new PTY (a new session whose controlling terminal is the PTY, `src/pty.rs`)
with the worker's own environment, and serves the hub on PATH. Without the `ghostty` feature the binary refuses to start
(exit 78) and the library builds only the parts that need no engine.

**The grid keeps the window's width.** The workbench owns pane sizes, so the worker refuses DECCOLM, as xterm does by
default and the other modern terminals do: mode 40 (allow 80 ⇄ 132 columns) stays off, and with it off the engine
ignores mode 3 (DECCOLM) and neither resizes nor clears. The C API cannot lock a mode, and a program sets one with
`CSI ? … h`, where `CSI ? 40 ; 3 h` sets 40 before 3 in the same sequence; so `Engine::write` holds each `CSI ? … h`
until it ends (it may span writes) and writes it without 40. A request for 40 alone writes nothing.

**The wire** (`src/proto.rs`) is one JSON object per line, tagged by `t`. The hub sends `attach {view, class, hub,
env_epoch}`, `env`, `key {key, mods, text, unshifted}`, `text`, `paste`, `focus {in}`, `mouse {kind, button, col, row,
mods}`, `resize {cols, rows, cell_px}`, `ack {version}`, `resync {model?}`, `config {config: [[name, value]…]}` and
`close {signal}`. The worker sends `hello {proto, pid, shell_pid}` on every connection, `patch {patch}` (a whole
[`rodd` patch](hub.md#rows)), `model {model}` (a whole `view-model` event: Find's matches, "The editor's side"),
`title`, `cwd`, `bell`, `notify`, `progress`, `clipboard-write`, `prompt` (OSC 133) and `exit {code, signal}`. A new
connection replaces the last (a restarted hub); until it attaches nothing is drawn,
and its attach starts with a reset. The hub going away never ends the program.

**Frames** (`src/frame.rs`, a pure clock the tests drive with fake time):

- A frame goes **at once** when a key went to the program in the last 50 ms (the echo); otherwise at most one per
  16 ms while output flows.
- While the program holds its output (mode 2026, synchronized output) the frame waits until it lets go, at most 150 ms.
- **One patch in flight:** nothing is drawn until the editor acknowledges the last patch (`ack` of its version);
  changes accumulate in the engine meanwhile. An attach, a `resync` or a new hub clears the slot and sends a reset.

**Rows** (`src/rows.rs`, `src/worker.rs`):

- The worker owns the view's patches: versions, row keys and styles. A row's key comes from the worker's monotonic
  counter when the row first reaches the editor, and never changes while the row lives (the engine's row identity
  follows the row through scrolls).
- A frame reads the screen's dirty rows. A row whose content equals what was sent is not sent again.
- **Scroll is insert-only:** rows that scroll off the top of the primary screen stay in the buffer as its newest
  scrollback; the patch inserts the new bottom rows. A row that changed after it was sent and scrolled off within one
  screen's height is replaced; one that scrolled further unseen (a flood) leaves the buffer and comes back with the
  backfill.
- The buffer keeps at most `--window` rows above the screen (`drgnx-term-scrollback-lines`; the engine's scrollback also has a byte ceiling,
  `scrollback-bytes`, 64 MB by default, since libghostty-vt's own default is one page); older rows are removed
  from its start, and no other row's key changes.
- **Resets:** an attach, a `resync`, a resize (the lines rewrap) and a switch between the primary and alternate screens.
- **Flood mode:** while output flows, patches carry the screen only. After 100 ms without output the rows above the
  screen the buffer lacks are **backfilled newest first**, in patches of at most 40 kB of rows, each inserted after the
  row the buffer holds above the gap.

**Styles** (`src/style.rs`): each distinct cell style gets an id once; a patch carries the styles its rows name that
were not sent yet (a reset: all, the table starting again). The 16 palette colours go as `{ansi: N}`, the rest of the
256-colour palette and direct colours as `{rgb}` (program data). A row has one character per cell, trailing default
blanks dropped; a wide character's second cell is a stop at the next column's pixel, so columns keep their place
whatever width the editor's font gives the character. A glyph wider than its two cells would still push its row right
up to the next stop, so the terminal's buffer replaces the hub-fed rows' fit guard (an ellipsis before the first stop,
for labels) with its own (`drgnx-view-patch-guard-function` = `drgnx-term--cell-guard`): the wide cluster before each
stop is measured once per cell width (`drgnx-term--cell-scales`, 4,096 entries) and, when wider than two cells, drawn
smaller by a `(height F)` display over all its characters (so a joined emoji stays one glyph). A guard per stop with
a scale was chosen over rescaling the emoji font (`face-font-rescale-alist`): that is global, names a font, and would
shrink emoji in every buffer; the scale here is measured from the glyph actually drawn, in this buffer only. Grapheme
clusters are one width as Unicode gives it by default (`drgnx-term-grapheme-width-method` "unicode": mode 2027 on, as
Ghostty does), so 👩‍💻 is two cells; a shell whose line editor counts code points (wcwidth) can misplace its cursor on
such a line, which "legacy" avoids. The cursor's column in `term` is an index into the row's text.

**Input:** a key name maps to libghostty's key (letters, digits and US-layout symbols by character, named keys, else
unidentified with its text; `src/keys.rs`) and is encoded from the terminal's modes (kitty keyboard flags,
modifyOtherKeys, DECCKM). Without the kitty flags, Ctrl+I, Ctrl+M and Ctrl+[ send tab, return and escape as
xterm does (the encoder would send them as CSI u, which shells do not read). A repeat or a release (`action`) is
encoded as itself only while the program set the kitty flag "report event types" (2; `term` then says `key_events`);
otherwise a repeat is a press and a release sends nothing. Paste is bracketed when the program asked (mode 2004); mouse events are encoded only while the
program tracks the mouse; focus reports only when it asked (mode 1004).

**Effects:** the engine's replies to the program (device and mode reports) go back to the PTY; bell, title, working
directory (OSC 7), clipboard writes (when `clipboard-write` allows; denied otherwise), notifications, progress
(OSC 9;4) and prompt marks (OSC 133) go to the hub.

**Logging:** stderr, at `DRGNX_TERM_LOG` (default `info`). **Nothing logged carries the program's bytes or the text
typed**, only counts; a malformed message from the hub is logged by its position, never its content.
`tests/logging.rs` runs a real PTY at trace level and checks the log.

### The worker's tests

`cargo test -p glugg` (through the cargo wrapper, in a container): `tests/worker.rs` drives the worker with a fake
clock (frames, flood and backfill, the in-flight patch, mode 2026, row keys through scrolls, resizes and eviction, the
kitty, DECCKM, paste and mouse encodings, styles and wide cells); `tests/logging.rs` checks the log.

### vttest

`tests/vttest.rs` runs vttest (Thomas Dickey's VT100/VT220 test program) on a real PTY of 80 × 24 under the worker's
run loop, walks its menus with a key script and compares eight screens with their goldens in
`test/conformance/vttest/`. Each golden holds the screen's 24 rows as the editor gets them, then each row's style runs
with the style spelled out. A step types its keys and waits for text that only the next screen shows, plus one of
vttest's prompts, and then until the worker is quiet: an echoed digit or a half-drawn screen is never taken. A wait that
runs out prints the screen it saw.

| Golden | vttest | What it holds |
|---|---|---|
| `cursor-movement` | 1, first screen | the border of `*` and `+` and the frame of `E` around the text |
| `scroll-regions` | 2, up to the first scroll test | rows 12–13 as a region scrolled down |
| `character-sets` | 3 → 8 | US ASCII, British and DEC line drawing in G0 and G1 |
| `reports` | 6 → 3 | DSR 5 (`CSI 0 n`, "terminal OK") and DSR 6 (the cursor's position) |
| `insert-delete` | 8, up to the staggered column | insert and delete line, insert mode, delete character |
| `double-width` | 4, first screen | the double-width and double-height lines in 80 columns |
| `colours` | 11 → 6 → 2 | the 8 × 8 foreground/background matrix, bright off and on |
| `vt52-exit` | 7, to the screen after VT52 mode is left | the identify reply and the cursor report in ANSI mode |

vttest must be installed: the test images carry it (`test/container/base/Containerfile`, `test/container/rust-packages.sh`),
runtime.yml's macOS job installs Homebrew's, and without it the test fails, it never skips. `UPDATE_VTTEST_GOLDENS=1` writes the goldens instead of comparing.
They were recorded from the worker and checked by eye against what vttest says each screen should show. Where they
differ, the golden keeps what the worker does and the row below records the difference: it is fixed in the engine or the
worker, never in the golden.

| Screen | vttest expects | The worker |
|---|---|---|
| `double-width` | the double-width and double-height lines (DECDWL, DECDHL) drawn twice as wide | the rows carry no line size: they are drawn at normal width |
| `vt52-exit` | VT52 mode (`CSI ? 2 l`): the rectangle of `*` and `!`, then the identify reply `ESC / Z` | libghostty-vt has no VT52 mode: the VT52 sequences print as text, and the identify request gets the ANSI reply (`CSI ? 62 ; 22 c`) |
| 132-column screens (menus 1, 2 and 4) | DECCOLM switches to 132 columns when the terminal allows it | DECCOLM is refused, as in xterm's default: the grid stays at the window's 80 columns and vttest's 132-column lines wrap |
| `vt52-exit` | the cursor report after leaving VT52 mode read as `CSI 1 ; 1 R` | vttest reads that reply and the identify reply up to a Return, so the script's Return shows as `<13>` in them and vttest calls the cursor report unknown |

## The hub's methods

The editor talks to its terminals through the hub (`runstav/src/methods/term.rs`, routed by
`holl/src/term/methods.rs`); ids are values, never object keys.

| Method | Params | Answer |
|---|---|---|
| `term/open` | `dir`, `command?`, `env` (the program's whole environment, `[[name, value]…]`), `cols`, `rows`, `cell_px?`, `class`, `window?`, `config?`, `memory_max?`, `tasks_max?` (the scope's limits) | `{id, view}`; the view is `term:<id>` and its first patch a reset |
| `term/config` | `id`, `config: [[name, value]…]` (`scrollback-lines`, `scrollback-bytes`, `clipboard-write`, `cursor-style`, `enquiry-response`, `title-report`, `grapheme-width-method`, `detached-keep`, `colours`, `remote`, `image-storage-limit`, `image-file-medium`, `image-max-bytes`, `image-disk-max`, `image-fps`) | `true` |
| `term/key` | `id`, `key`, `mods`, `text?`, `unshifted?`, `action?` (`press`, the default, `repeat` or `release`) | `true` |
| `term/text`, `term/paste` | `id`, `text` | `true` |
| `term/focus` | `id`, `in` | `true` |
| `term/visible` | `id`, `visible` (a window shows the terminal) | `true`; animations advance only while one does |
| `term/mouse` | `id`, `kind`, `button`, `col`, `row`, `mods` | `true` |
| `term/resize` | `id`, `cols`, `rows`, `cell_px` | `true`; the next patch is a reset |
| `term/scroll` | `id`, `to: "bottom"`, or `delta` / `prompt_delta` from `from` (a row key; default the cursor's row) | `{key}` of the row to show, or none |
| `term/fetch` | `id`, `before_key?`, `max_bytes?` | `{version}` of the backfill patch sent now (none: nothing missing) |
| `term/search` | `id`, `query`, `dir?` (`up`, `down`) | `{found, held, model}`: every match, those in rows the buffer holds, and the version of the view's model that holds these (a `view-model` sent first: list `matches`, newest first for `up`, nodes `KEY:COL` with fields `key`, `col`, `len`, at most 20,000; none with no editor attached) |
| `term/text-range` | `id`, `from_key?`, `to_key?` | `{text}`; with no `from_key` from the oldest row the engine holds |
| `term/close` | `id`, `signal?` | `true`, then `term/exit` |
| `term/list` | | `[{id, pid, running, cwd, title, old, mine, orphaned, detached_at?, command, place?}…]`; 200 ms per worker, a silent one counts as running, one that ends before it answers is not waited for (its question goes with it); `mine`: it draws for this connection's session |
| `term/session-end` | `keep?` (ids) | how many terminals of this connection's session were closed (a clean editor exit); those in `keep` detach and run on |
| `term/attach` | `id`, `cols`, `rows`, `cell_px?` | `{id, view}`: an orphaned or detached terminal now draws for this session, from a reset; refused for one another live session has |

**Events**, to the connection of the editor session that opened the terminal: `term/exit {id, code, signal}`,
`term/title`, `term/cwd`, `term/bell`, `term/notify`, `term/progress`, `term/clipboard-write`, `term/clipboard-read {id, req, primary}` and `term/prompt` (the OSC
133 marks, for notify-on-command-finish). `term/detached {ids}` goes to every live session when terminals detach. The
view's `view/env`, `view/ack` and `view/resync` go to the worker. An env with `rows_in_sja: true` (the editor holds the
rows in Sjá) sends the worker's patches on as the raw `view-model` line `{view, rows: PATCH}` instead of `view-patch`;
the last env decides.

Where this differs from the design's sketch: the view id is the hub's (`term:<id>`, so an adopted terminal keeps
it), `class` names the display class its patches are for, `term/scroll` takes the row it counts from (the editor owns
its window's position), `term/fetch` answers with the version of the patch it sent (the rows themselves come as a
`view-patch`, in order with the others), and `term/session-end` is the clean-exit door. The engine keeps at least
10,000 lines whatever the window (`scrollback-bytes` is the ceiling), so search and copy reach above the window.

**Tests:** `domr --only 'term/*'` (`test/conformance/term/`: open and echo, resize, fetch, search, text-range, live
scrollback, list, close, exit), `runstav`'s `term_protocol_uses_no_ids_as_object_keys`, the worker's
`scroll_by_prompts_rows_and_to_the_bottom` and `search_and_text_range_read_beyond_the_window`, and the systemd row
`tests/term_scope.rs` (`worker_survives_hub_restart_under_kill_mode_mixed`, `cgroup_memory_limit_reaches_scope`) in a
fake runner:

```
cargo test -p ratatoskr --features fleet --test fleet --no-run && cargo build -p glugg
test/runners/fleet.sh up --runners 1
test/runners/fleet.sh host <the term_scope binary> worker_survives_hub_restart_under_kill_mode_mixed
```

## Lifetime

A terminal's worker outlives the hub that started it (`crates/hub/holl/src/term/`, the worker's
`src/{scope,registry,child}.rs`).

**Spawn:** with a user systemd, the worker runs in a scope of its own, `systemd-run --user --scope --unit
drgnx-term-<id>`, with `MemoryMax` and `TasksMax` from the `linux-cgroup*` settings: a hub unit stopped with
`KillMode=mixed` kills its own cgroup, not the scope. Elsewhere the worker gets a process group of its own. The worker
binds `<state>/term/<id>.sock`; its stderr goes to `<state>/term/<id>.log`. The hub finds the binary at
`DRGNX_TERM_BIN`, else beside its own. The process, its start time and its record are one step on a blocking thread. It
runs to its end also when the hub stops in the middle, so the next hub has a record of each worker that runs.

**Start** (`term/start.rs`): `term/open` waits for the first of three events. The folder's watch says that the socket
came, and the worker says its hello: the terminal is open. The worker's process ends: the answer comes at once, with
the exit status and the last line of the worker's log. Or 20 s of real time pass (`START_WITHIN`): the answer is "the
terminal did not start in 20 s". The connection that asked reads no other call during this wait, so the limit is also
the longest time that a worker that hangs holds up its editor. (The request waits inside its serving step, under which
the test clock stands still, so the limit is on the real clock.) The worker's last line loses each value of the
terminal's environment and each word of its command before it is told or logged: they can hold keys. The hub's log has
one warning with the time (`took_ms`) for a start that failed, and for one that took 5 s or more.

A start that fails ends its worker: SIGTERM to the worker's group, then SIGKILL, only when the pid still has the recorded
start time. The shell leads a group of its own and hears SIGHUP when the worker's terminal closes, as at `term/close`.
Then the record and the socket go. A worker that did not end keeps its record, so the next hub finds it.

**Registry:** `<state>/term/<id>.json` holds the unit, the worker's pid and start time, the shell's pid, the view
(`term:<id>`), the display class, the cwd, the editor session, the command, where the editor showed it (`place`) and
when it was detached (`detached_at`, ms since the epoch). It is written by a rename, and goes with the terminal. No
screen text is written anywhere: the screen and scrollback live in the worker's memory.

**Trust:** the boundary is the user's uid, as for tmux. `<state>/term/` is made `0700` (narrowed when found wider,
refused when another user's: nothing in it is adopted), each socket is `0600` (`glugg::run::listen`), and the
worker checks every connection's peer uid (`SO_PEERCRED` on Linux, `getpeereid` on macOS), dropping another user's
unread.

**Adoption:** at the hub's start (in the background), each record's worker is checked: by its unit (`systemctl --user
is-active`) when there is one, then by its pid and start time (a reused pid is not it). A live one is connected to
again; a dead one's record and socket go. The worker's hello carries its `term` protocol: another major version
marks the terminal "from before the update" (its program keeps running; the hub sends it nothing but `close`, and
`term/list` shows it as old). A newer minor version is adopted as it is. The records are read before this hub can start
a terminal, so its own starts are never among them. An adopted terminal whose session has a connection already gets no
grace: that session lives.

A record with no shell's pid is a start that no hub finished: the hub stopped, or was killed, between the worker's
process and its hello. Its scope can be not registered yet, so only its process says whether it runs. It has the time of
a start (`START_WITHIN`) to say its hello, in a task of its own, so the other terminals do not wait for it. Then it is
adopted, and its record gets the shell's pid. The record of a start also holds the first settings of the terminal until
its worker has them, so the hub that adopts it gives them. A worker that ended, or that does not serve by then, ends as
at a start that fails, and its record goes. A worker whose start was finished is never ended for a hello that does not
come.

**Session end:** an editor's `hello` names its editor session. When the last connection carrying a session closes, its
terminals are **orphaned** at once (the worker is told `detach`: it draws nothing) and wait 60 seconds for a hello with
that session (a dropped socket, a hub restart); then they are **detached**: `detached_at` goes into the record and
every live session hears `term/detached {ids}`. Neither ends the program. A clean editor exit (`term/session-end`) ends
the session's terminals at once, but those it names in `keep`, which detach at once (their record keeps no session).
A terminal draws on the subscribed connection of its session (the editor's `drgnx-hub-session`): until one subscribes
again, an adopted terminal or one whose editor dropped its socket draws nowhere; the subscription re-attaches it
(after the grace too), and its next patch is a reset. A terminal that is adopted after its session subscribed draws on
the newest such connection at once, from a reset too. A hello alone (the editor's call connection) moves nothing. A
hub restart while terminals are detached changes nothing: the records say so, and the grace does not start again.

**Reattach:** `term/attach` takes an orphaned or detached terminal into the asking connection's session (never one
whose session has a live connection: no stealing between two editor instances), writes the record, and sends the worker
`resize` with `redraw` (when the size is unchanged the worker sends the program's group SIGWINCH itself, so a
full-screen program draws its screen again) and `attach` (a reset: the screen, then the backfill).

**Lifetime alone:** the worker ends its program (SIGHUP) after `detached-keep` (from `term/config`, hours; default 24,
0 never) with no editor attached, counted by the worker itself from the first moment it was told `detach` or lost its
hub, so no hub or editor needs to run. A new worker counts from its start until its first attach.

**Program running:** the worker answers `status` from the shell's OSC 133 marks (C: a command's output started, D: it
ended), else from whether the shell has a child: Linux `/proc/<pid>/task/<pid>/children`, macOS `proc_listchildpids`.

**Tests:** `cargo test -p holl --lib term::` (fake workers on the socket: adoption by pid and start time,
the protocol versions, orphaned at once and detached after the grace with `term/detached`, an attached terminal not
offered, a detached one surviving a hub restart, a clean exit that keeps some; and starts that fail: the reason with no
key in it, the end of the worker and its shell, the time of a slow one; and starts that no hub finished: a worker that
serves late, one that never does, one that ended, a call that is dropped), `drgnx-term`'s `tests/running.rs`
(both ways of telling a program runs; the socket's mode and another uid's connection dropped, the latter as root, as in
the test container) and `tests/worker.rs` (`detached_keep_ends_a_worker_with_no_client`, on the fake clock).

## Remote terminals

A terminal opened for a remote folder has its worker local and its program one `ssh` command. `term/open`'s `remote`
(a host prefix such as `/ssh:host:`) goes into the registry (`registry.rs`) and `term/list`, so a reattach knows its
host, and the worker sends direct image data only (see Images). The client builds the command; the hub keeps no ssh
state of its own.

## Images

One image model, kitty's, in the engine: libghostty-vt keeps kitty images and placements, scrolls, clips and deletes
them, plays their animations and bounds their memory. It knows no other protocol, so the worker folds the other two
into it (`crates/hub/glugg/src/image.rs`, `gallery.rs`):

- **Cut out.** `Cutter` reads the program's output for a sixel (`DCS P1;P2;P3 q`, no intermediates: `DCS $ q`
  DECRQSS and `DCS + q` XTGETTCAP go to the engine untouched) and iTerm2's `OSC 1337 ; File=` (with `MultipartFile`,
  `FilePart`, `FileEnd`; other `OSC 1337` keys go on), wherever the reads split them. A sequence over
  `image-max-bytes` is dropped to its end; an escape inside one cuts it short.
- **Decoded off the worker's thread.** A cut-out sequence goes to one helper thread; the output after it waits in the
  worker (at most 1 MB, then the loop stops reading the PTY, the kernel's back-pressure) until the helper answers, so
  the engine sees the bytes in order. Keys, frames and acks go on meanwhile. Sixel is decoded with `icy_sixel` after
  its size is bounded from the data (repeats, bands and raster attributes counted, nothing allocated); iTerm2 images
  (PNG, JPEG, GIF) with `image` under its `Limits`, sized as `width`/`height` ask (cells, `px`, `%`, `auto`, the
  aspect kept unless `preserveAspectRatio=0`); `inline=0` (save a file) is refused. Kitty PNGs are decoded by the
  engine through `GHOSTTY_SYS_OPT_DECODE_PNG`, the `png` crate. Every decode refuses an image over the **decode cap**
  (the smaller of `image-storage-limit` and a quarter of the scope's `memory.max`) or with a side over 16,384 px before
  allocating its pixels; a refused image draws nothing and logs one line, never its bytes.
- **Re-emitted** as a kitty command, `a=T,f=32` (RGBA, direct, chunked), `C=0` (the cursor moves past the image and
  scrolls at the bottom row) and `q=2` (the program gets no answer to a command it did not send). After a sixel the
  worker adds CR LF and CHA back to the column the image started in: xterm's sixel scrolling.
- **Media.** Direct data always; temporary files (the engine's `tty-graphics-protocol` name rule, in the temp
  directory) and shared memory on a local terminal; any file only with `image-file-medium`, off by default as in
  Ghostty. A remote terminal (`remote` in its config) gets direct data only: a program on another host never makes the
  worker read a local file. A local terminal where you ran `ssh` by hand keeps temporary files and shared memory, as
  kitty does: a program on that host can make the worker read (and delete) a matching file in the temp directory.
- **Drawn.** Each frame the worker reads the render state's placements (the screen and a screen's height above it). For
  each it renders one **canvas**, the placement's cells (`cols × cell_w` by `rows × cell_h` device pixels) with the
  source rectangle scaled to the placement's size at its cell offset, PNG-encoded on the helper thread from a copy of
  the pixels, once per (image, generation, geometry, cell size), and written by a rename into `<socket>.img/` beside the
  worker's socket in the user's term directory (directory `0700`, files `0600`). Until it is written the rows show
  nothing; a refused canvas shows its alt.
- **Rows.** A row a placement covers carries a text property `drgnx-term-image` `[FILE X Y W H ALT]` on the cells it
  covers (the row padded to them; kitty placeholder cells, U+10EEEE, are blank): its rectangle of the canvas, one cell
  row tall. Where placements overlap, the higher z wins. The client draws those cells as a slice of the canvas; where
  it cannot draw a PNG or FILE is `""`, the first row shows ALT, `[image 640×480]`.
- **File lifetime.** A file lives while a row the editor holds names it: when the last such row is replaced, trimmed or
  removed and the editor acked that patch, it goes. Over `image-disk-max` the oldest file no screen row shows goes and
  the rows above the screen that named it are sent again showing the alt. The directory goes with the worker.
- **Scrolling.** Rows keep their images after they scroll (a scroll only inserts rows). A row that scrolled past
  unseen in a flood comes back by the backfill with the slices it was last drawn with (the worker remembers them for
  the last 4,096 engine rows; a slice whose file went shows its alt); a placement never drawn comes back blank.
- **Animation.** Each frame calls `ghostty_kitty_graphics_animation_tick`; the next frame is due when it says, at most
  `image-fps` a second, and only while a window shows the terminal: the editor sends `term/visible` from the same
  window-change hook as the resize.
- **Layers.** A slice is drawn instead of the cells' text, so an image under the text (`z < 0`) shows as if on top.

The worker's tests (`tests/images.rs`) draw a kitty PNG, a sixel (the text after it in order) and a sized iTerm2 image
and read the canvases back; DECRQSS still answers and `inline=0` is refused; a remote terminal's temporary file is
refused and the file medium is off; a canvas goes after the ack that dropped its last row and the directory with the
worker; over `image-disk-max` a row above the screen shows its alt; an animation's next frame is due only while
visible; a row that scrolled past unseen comes back by the backfill with its image. `image.rs`'s own tests cut sequences split at every byte, bound sixels before decoding and size iTerm2 images.

## Settings

The worker takes its options as one `term/config` at `term/open` and again when a setting changes: the rows of
`WorkerConfig` in `crates/hub/glugg/src/worker.rs` (scrollback lines and bytes, the clipboard, the enquiry answer, the
image limits and `remote`) are the list. The scope's `memory_max` and `tasks_max` shape `term/open`.

