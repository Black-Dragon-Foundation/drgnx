# The drgnx harness

> **Retired (the Emacs framework).** This page describes the GUI-Emacs harness (`bin/drgnx ui`, ERT tiers), which is
> no longer in the repository. The Rust tests run through `tooling/drgnx-check.sh` and the conformance cases in
> `test/conformance/` ([testing in `AGENTS.md`](../../AGENTS.md)). The page stays only until its remaining parts are
> moved or deleted.

The harness lets people and agents run drgnx (or any Emacs configuration) in an **isolated, invisible GUI
Emacs session**, see it, drive it and measure it — without ever touching the Emacs you are working in. It is
how every drgnx UI change is developed and verified.

## Test tiers

| Command | What runs | Where |
|---|---|---|
| `bin/drgnx test` | ERT suites in `test/unit/` (batch Emacs, SIGPIPE ignored — as the hub runs: tests serve one in-process, and a write to a client that left must fail as an error, not kill the run) | the host |
| `bin/drgnx test --scenario [--config C]` | behaviour scenarios in `test/scenario/` inside a session of configuration C (default `drgnx`; `gryphn` is skipped where that config is absent) | the host (needs mutter) |
| `bin/drgnx test --container` | the batch tier in a `fedora:45` container (Emacs 31.1, drgnx's baseline); `DRGNX_TEST_IMAGE` / `DRGNX_TEST_GUI_IMAGE` use a prebuilt image ([ci.md](ci.md)) | podman, docker or nerdctl |
| `bin/drgnx test --container --ui [--compositor C]` | the GUI tier in a container (mutter renders without a GPU; sway, Xvfb and i3 are in the image too; `kwin` and `niri` run in an image of their own — see [Compositors](#compositors)), capped at 3 GB with no swap on top (`--memory 3g --memory-swap 3g`; `DRGNX_TEST_GUI_MEMORY` sets another size); every screenshot the harness takes is copied out as it is taken, to `DRGNX_UI_EVIDENCE_DIR` (default `.claude/tmp/ui-evidence/<time>` in the checkout) | podman, docker or nerdctl |
| `bin/drgnx test --container --perf [--ab-env VAR=JUDGED,REF [--n N]]` / `--soak [MIN]` / `--day [MIN]` | the perf lab, its interleaved A/B, the memory soak and the synthetic day ([perf.md](perf.md)) in the GUI image (the day is capped by `DRGNX_TEST_DAY_MEMORY`, default 6g) (same memory cap as `--ui`); results via `DRGNX_PERF_RESULTS`, workloads via `DRGNX_PERF_WORKLOADS`. `DRGNX_CONTAINER_NIDHOGG=PREFIX` (any `--container` run) runs an unpacked Nidhogg instead of the image's: it is mounted read-only (`:ro,z` on podman) at the prefix its `share/nidhogg/BUILDINFO` (`prefix=`) names, else at PREFIX, and `DRGNX_EMACS` is `<that>/bin/nidhogg`; a path containing `:` is refused | podman, docker or nerdctl |
| `bin/drgnx test --ui [--compositor C]` | GUI ERT suites in `test/ui/` inside a headless session, then live ERT suites in `test/live/` (a child batch Emacs in `drgnx-test-env`'s sandbox, as `bin/drgnx check`'s live shards: a temp HOME and state directory, a dead bus, no provider keys; it starts real sessions); `--compositor sway\|x11\|i3\|kwin\|niri` runs every session of the tier under that compositor (`DRGNX_UI_COMPOSITOR`) | the host (needs mutter, or that compositor) |
| `bin/drgnx test --tty` / `--container --tty [--fedora 45]` | the terminal tier in `test/tty/`: drgnx in Emacs sessions inside private tmux servers — see [Terminal tier](#terminal-tier) | the host (needs tmux); a container |
| `bin/drgnx test --bench` | the workbench timed against treemacs and ibuffer in a GUI session on a 25k-file project — see [workbench.md](../guide/workbench.md#performance) | the host (needs mutter); treemacs from `$DRGNX_BENCH_ELPA` |
| `bin/drgnx test --perf` / `--soak [MIN]` | input latency, frames, GC, startup and memory against budgets; the memory soak — see [perf.md](perf.md) | the host (needs mutter) |
| `bin/drgnx test --install [NAME…]` | `install.sh` end to end in fresh distribution containers: source builds on Debian 13, Ubuntu 26.04, packages on Fedora 45 and Arch; then the doctor, a second run (no-op), on Fedora packages emacs-nw installed beside emacs-pgtk (`emacs` must stay the pgtk build) and `--dry-run` (no changes) — see [install.md](../guide/install.md) | podman, docker or nerdctl; slow, network |
| `bin/drgnx test --bootstrap [--fedora 45]` | the exit test of a second machine ([second-machine.md](../guide/second-machine.md)): one command on a fresh Fedora container — see below | podman, docker or nerdctl; slow, network, 6 GB |

`bin/drgnx check` runs the build and all of these host tiers in one go, in parallel where that is safe — see
[check.md](check.md).

`harness/run-ert.el` runs a suite — a directory, or test files (a shard) — and writes a JSON summary
(`{"total","passed","failed","failures":[{"name","condition"}],"tests":[{"name","result","file","seconds"}]}`) to
`$DRGNX_TEST_RESULTS` when set; the summary is the source of truth for GUI runs, whose exit status is only
pass/fail. `$DRGNX_TEST_SELECTOR` (an ERT selector, e.g. `(tag :timing)`) picks the tests a run takes. A string selector (a regexp on
test names, e.g. `"^drgnx-ui-ui/"`) also decides which files are loaded: a run of one Emacs (`test --ui`'s session,
`--scenario`'s session, `--one-process`) loads only the files that define a test the regexp matches, as the per-file
tiers start an Emacs only for those. Before, `test --ui` with a selector ran the whole GUI tier (M12f-A3-1); the
selector is passed into the scenario session too.

### One Emacs per test file

The GUI tests (`--ui`) are the exception: one session runs them all, so a row that leaves a frame size, a window's
tab or header line, a mode or a default mode line behind breaks a later row with pixels that are merely elsewhere.
The look's rows are defined with `drgnx-look-gui-deftest` (`test/fixtures/look-gui-fixture.el`), an `ert-deftest`
that starts with `drgnx-look-gui-check-clean`: the session must be as it was before the first row (frame size, scale,
font and the parameters that move pixels, the selected window's buffer and its parameters (not the window object, which the workbench rebuilds, nor `quit-restore`, which draws nothing; the leak check names a left `clone-of`), focus, modes, themes, global hooks
and mode lines). A failure names what differs, and the row that left it puts it back in its own unwind. Rows are never
reordered or rerun to pass.

The GUI tier's report gives a FAIL line per failed row with its condition cut to 2,000 characters, saying how many were
left out (`drgnx-ui--fail-line`): a condition can hold a whole screen, and a log over 5 MB does not come back from the
desktop. Each file's session prints `ui file FILE: started` as it starts and its result line as it ends, not at the
end of the tier, so a run killed meanwhile (the slot guard) still names the file that hung. A session killed at its
timeout first writes into its `session.log` (copied to the evidence folder) where it hung: each process of its group
(PID, name, state, kernel wait, syscall), then its Emacs's Lisp backtrace after a SIGUSR2 (`debug-on-event`), or, when
its server does not answer (a loop in C), its C backtrace from gdb where the image has it (the wm image).
ERT's own report prints each string in a failure's condition cut to 2,000 characters (`drgnx-run-ert--cut-strings`;
the results keep it whole), and in a graphical session it goes to `*Messages*` only (`inhibit-message` around its
listener): a condition can be megabytes, and the echo area resizing to it never returned.

**The leak check after each file.** With `DRGNX_TEST_FILE_LEAKS=1` (the GUI tier's session sets it; `DRGNX_UI_LEAKS=0` turns
it off there) `harness/run-ert.el` reads the full fingerprint (`core/drgnx-modules-fingerprint.el`) when a test file's
first test starts and again when the next file starts or the run ends. A file that left anything behind fails as one
failure, `leak FILE-test.el`, naming each leftover (and the file that defined it): global hooks, advice, timers,
processes, buffers, features, the default `mode-line-format`, `header-line-format` and `tab-line-format`, the global
keymap (`current-global-map` and every binding in it; a prefix bound to an autoloaded keymap, like `kmacro-keymap`, is
one binding, not walked: the scan loads no library), `minor-mode-map-alist`, and the selected frame's parameters and
the frames themselves (each by its name, child frames too) and the number of root frames (not of child frames: a
pooled child frame the allowlist names, like quick help's card, would still count). A test that turns on a package
whose child frames it shows (corfu, eldoc-box, posframe, mini-frame) deletes them in its teardown; the package makes
them again. The allowlist is the census's (`test/leaks-allowed.eld`); native compilation's `Compiling:`
jobs are on it, any other process is named. It works in one Emacs or per file, in any
launcher: it reads state, not how the session was started. The fixtures `test/fixtures/file-leaks/` and the rows
`drgnx-run-ert/a-file-that-...` show it red (a file that leaks a mode-line entry, a key, a header line, a frame
parameter) and green (a file that puts everything back).

`bin/drgnx test` and each unit shard of `bin/drgnx check` run every test file in a batch Emacs of its own, as Emacs's
own `make check` does: a hook, timer, advice, feature or variable a file leaves behind never reaches the next file,
so a test cannot pass or fail because of the file that happened to run before it. Within a file, ERT still runs the
tests in name order in one Emacs. Each file's Emacs gets the runner's `load-path` and environment — the temp HOME
and XDG directories, the dead session bus, `$DRGNX_TEST_SELECTOR` (applied inside each file), the trampoline
directory below — SIGPIPE ignored as in the run's own Emacs (Emacs starts its children with the default action, which
ended a file's Emacs, exit 13 and no summary, when a test wrote to a reader that had left), and a temp directory of
its own (its `TMPDIR`, HOME, state and `XDG_RUNTIME_DIR`), removed when it
ends. Those directories are made in a short root of the run's, `/tmp/drgnx-t-XXXXXX/` (mode 0700; the caller's
`$TMPDIR` only where `/tmp` cannot be written), whatever `$TMPDIR` is, and the root goes when the run ends or is
stopped: a Unix socket's path has at most 103 bytes on macOS (104 with its closing NUL; 107 on Linux), the hub's tests
make one three levels below a file's directory (`run/drgnx/hub-HASH.sock`), and macOS's `$TMPDIR`
(`/var/folders/xx/…/T/`, 49 bytes) with two `drgnx-run.XXXXXX/` levels below it leaves no room. It writes its own
summary; the runner merges them into one, in the same shape, plus `"files"`
(`[{"file","exit","seconds"}]`). A file whose Emacs dies (a test calls `kill-emacs`), exits non-zero without a failed
test, or runs longer than `$DRGNX_TEST_FILE_TIMEOUT` seconds (default 300; it gets USR2 first, which makes its Emacs print where it hangs, a Lisp backtrace in its output,
then TERM, 5 s, then KILL, with what it started) is a failure named `file NAME-test.el`, and the other files still run. Files run one after another;
`$DRGNX_TEST_JOBS` runs that many at once (their output is then printed whole as each ends, after a `drgnx: FILE`
line; a file is over once its process sentinel has run, after Emacs has read the rest of its output, not when
`process-live-p` turns nil; the merged summary and the exit status are the same as a serial run's). `bin/drgnx test
--container` passes it into the container. CI sets it to the runner's cores for everything but the `:timing` tests,
which it runs afterwards on their own, a file at a time ([ci.md](ci.md), "Parallel files"). The files' Emacsen do not
see it: a test that runs the runner again runs its suite's files one at a time, as in a serial run. Interrupting the
run ends the files' Emacsen too.

With a name selector (a string: a regexp on test names), only the files that define a matching test (`(ert-deftest
NAME`) get an Emacs, so a narrow run stays quick; any other selector (a tag, `(not …)`) runs every file.

`$DRGNX_TEST_TIME_FACTOR` is a number of at least 1 for a machine slower than the one the budgets were measured on
(else 1, `drgnx-run-ert-time-factor`). Only the `:timing` tests that call that function multiply their wall-clock
budgets by it (today `drgnx-replace/ten-thousand-matches-stream`); the others ignore it. The budgets in the tests stay
as measured. The macOS workflow sets 2: its hosted runner drew the replace view 1.1–1.3× slower than the 16 ms
budget allows.

`bin/drgnx test --one-process` (or `DRGNX_TEST_ONE_PROCESS=1`) runs every file in one Emacs instead: for hunting a
leak from one file into another (run the files in question this way; a test that fails only here depends on what an
earlier file left). The GUI tiers' sessions, `--find-polluter` and the runner's own file children use the same mode.
A one-Emacs run makes its temp directory in the short root (`/tmp/drgnx-t-XXXXXX`), as a file's Emacs does, when the
caller's run directory is longer than 45 bytes (macOS's `$TMPDIR`): the hub's socket paths then fit. A file's own
directory in the short root (`/private/tmp/drgnx-t-XXXXXX/drgnx-run.XXXXXX/` on macOS, 45 bytes) is used as given. `bin/drgnx check`'s `unit-timing` job does not: it runs a file per Emacs, as CI does, and the
tag prefilter starts one only for the files that hold a `:timing` test (a test that scans what is loaded, as the
fingerprint's does, measures its own file's load, not every test file's). The runner unsets
the variable for the tests themselves, so a test that runs the runner gets one Emacs per file unless it sets it. The
GUI and live tiers and the tests that start an Emacs of their own keep their own runners.

`bin/drgnx test --shuffle[=SEED]` shuffles each file's tests from a seed, and `--find-polluter TEST [FILE…]` bisects the
tests before TEST down to the one that makes it fail ([check.md](check.md#the-order-of-the-tests---shuffle---find-polluter)).

### Running the whole suite locally

A full `bin/drgnx test` is green only with two binaries, which CI builds and a local checkout does not have: Ratatoskr
(`DRGNX_RATATOSKR_BIN`, built with `--features ratatoskr/test-hooks`) and huginn's `dump` example
(`DRGNX_HUGINN_DUMP`). `test/no-skip.eld` lists the tests that must run, and in a full run a listed test that skipped is
a failure, so without the binaries about 175 hub-client, agents-mirror, ai-gateway, agent-pair-hub and work tests, and
`drgnx-huginn/differential-fresh-seed`, fail with nothing but "skipped" as the reason (the huginn one prints no
per-test line). Build both (`cargo build -p ratatoskr -p huginn --examples --bins --features
ratatoskr/test-hooks` in `runtime/`), set the two variables, and run `bin/drgnx test` (or `--container`, which
mounts them). A run narrowed by `DRGNX_TEST_SELECTOR` does not hold the list. The selector is read as a Lisp string:
`DRGNX_TEST_SELECTOR='"a\\|b"'`, quotes included.

The GUI suite (`test --ui`'s session) holds every hub row to run, narrowed or not. A session inherits no
`DRGNX_RATATOSKR_BIN`, so `drgnx-ui-run-ui-session-tests` passes it explicitly: the caller's value, or else the checkout's
`target/debug/ratatoskr`. It also sets `DRGNX_TEST_HUB_REQUIRED=1`, and under that a hub fixture that finds no
Ratatoskr fails the row (`drgnx-test-no-hub`) instead of skipping it.

#### The test hub

`bin/drgnx test --ui`, `--scenario` and `--tty` (and `--container --ui` / `--scenario` / `--tty`, on the host before the container starts) give every contributor the same
hub: `test_hub` fetches libghostty-vt's pinned tarballs when they are missing (`crates/hub/ghostty-vt-sys/fetch.sh`,
as `install.sh` sets the terminal's engine up; Zig 0.17 builds it), builds `cargo build --locked -p ratatoskr -p
domr -p glugg --bins --features ratatoskr/test-hooks` (cargo builds nothing when the binaries are current) and
sets `DRGNX_RATATOSKR_BIN` to `target/debug/ratatoskr`, with `ratatoskr-mock` (the gateway tests' provider) and
`drgnx-term` (the terminal rows' worker) beside it. `--container` mounts that directory, so both siblings are seen inside.

- `DRGNX_RATATOSKR_BIN` already naming a binary: used as it is, nothing built (CI builds its own: its GUI tier fetches
  the bins its `bins-linux` job built, drgnx-term included, `fetch-test-bins`); a missing `drgnx-term` beside it is said.
- `DRGNX_TEST_CARGO`: the cargo to build with, a command run from the checkout's root that adds `--locked` and the
  manifest itself (a wrapper that builds in a container); without it, the cargo `install.sh` recorded, else the one on
  `PATH`, with the Zig `install.sh` recorded first on `PATH`.
- `DRGNX_TEST_HUB_BUILD=0`: nothing is built (the run inside `--container` gets it: the host built the hub).

A hub that does not build stops the run with the reason before any session starts.

The helpers of the hub-client tests (`test/fixtures/hub-client-fixture.el`) are a fixture so that loading them registers
no test: a test file that loaded `hub-client-test.el` whole ran its 54 tests again in its own session.
`test/fixtures/gated-hub-fixture.el` builds on them for a panel whose rows a real hub builds (the Buffers panel):
`drgnx-test-with-gated-hub` runs its body on the manual clock with a gated hub this Emacs is connected to, and
`drgnx-test-hub-settle` waits for a condition, moving the hub's clock and releasing what it wrote before each look. A
GUI row gets a hub of its own from `test/fixtures/ui-hub-fixture.el` (`drgnx-ui-hub-start`, `drgnx-ui-hub-stop`).
Batch Emacs never redisplays and a test's wait never idles, so such a test sends the panel's env itself
(`drgnx-view-env-update`) once the panel is shown.

### Native trampolines

A test that `cl-letf`s a primitive (`buffer-list`, `message`, …) makes Emacs compile a native trampoline, which it
writes to the first writable directory of `native-comp-eln-load-path` — by default the user's
`~/.config/emacs/eln-cache`, fixed when Emacs started, before the runner swaps HOME. The runner puts a directory of
drgnx's first in that list and drops the user's own eln-cache from it (so a test neither writes nor reads there), and
exports it as `$DRGNX_TEST_ELN_DIR`: every Emacs of the run (each file's, a test that runs the runner, `check`'s shards)
uses the same one, so each trampoline is compiled once. `native-comp-enable-subr-trampolines` set to a directory would not do:
Emacs looks for an existing trampoline only along `native-comp-eln-load-path`. The directory is
`$XDG_CACHE_HOME/drgnx/test-eln/EMACS-VERSION/` (`~/.cache/…`, read before HOME is swapped), kept between runs: a full
unit run compiles ~60 trampolines at ~0.2 s each, which would cost every run 12–15 s. It is drgnx's own and holds only
trampolines (~1 MB); delete it at any time. When it cannot be made, the run's temp directory (`eln/`) is used.
`$DRGNX_TEST_ELN_DIR` set from outside (an absolute path) chooses another.

Every tier checks that this held: a batch run (unit, live, terminal tests) ends by looking at the `eln-cache` of the home
its Emacs started with, and `drgnx test --ui` does the same around its GUI and live halves; a trampoline that appeared
there since the start fails the run and is named on the output.

A trampoline is compiled when a primitive is first replaced and none is in that directory yet, so inside whatever the
test has replaced so far: the compile reads and writes files and spawns an Emacs with `call-process`. A test that
stubs `call-process` (a spy that fails the test, or a fake result) and then a primitive with no trampoline yet would
catch Emacs's own compile, but only on a cold directory (a fresh container, or no other file of the run compiled it
first). The runner records every primitive before the tests and compiles each trampoline with the real ones: around
`comp-subr-trampoline-install` it puts back each primitive a test replaced and restores the test's definitions after,
with `native-comp-enable-subr-trampolines` off for those swaps, so they install nothing, and with the run's own `PATH`
and `exec-path`: a test that gives itself an empty `PATH` (the onboarding tests) would otherwise have gcc find no `as`
on a cold directory, and fail when run alone though a whole run (which shares the directory) passes.

An installed trampoline is what all native code then calls for that primitive, and `comp-installed-trampolines-h` is
what keeps it from being collected. A test that let-binds that table to a fresh one (to compile trampolines cold)
puts what it installed into Emacs's own table before it returns: dropped with the binding, the next garbage
collection unloads them and the file's Emacs dies of SIGSEGV at the next `current-time` ERT calls — no more test
lines and no summary for the file.

`/tmp` is RAM on many machines, so a test run leaves nothing there. `bin/drgnx test` (every tier) and `bin/drgnx check`
run in a `$TMPDIR` of their own — a fresh `mktemp -d` (`drgnx-run.XXXXXX`, made absolute) below the caller's `$TMPDIR` or
`/tmp`, so `temporary-file-directory` and the native compiler's libgccjit files land in it too — and remove it on every
exit: the end, a failure, Ctrl-C, `TERM` or `HUP`. The command runs in a process group of its own that the shell's trap
stops (TERM; the command then has `$DRGNX_RUN_GRACE` seconds, default 30, to end and stop what it started outside the
group — check's jobs, the GUI tiers' sessions — then KILL; a second signal does not cut it short) before it deletes the
directory. That group is a background one: a tier that read from the terminal would be stopped (none does). `bin/drgnx
test` tells the batch runner the directory in `$DRGNX_RUN_TMP`; the runner uses it as the suite's temp home but never
deletes it (only a real directory of that name owned by the user is used: empty, a symlink, another name or owner is ignored),
and makes and deletes a `drgnx-unit…` directory of its own when run standalone, also from `kill-emacs-hook`. `check`
leaves `$DRGNX_RUN_TMP` unset: each shard makes its own directory in the shared `$TMPDIR`. A harness session's `TMPDIR`
is `tmp/` in its run dir (so, without `$XDG_RUNTIME_DIR`, the session sockets' fallback directory is inside it too).
`$DRGNX_TEST_DIR` runs a smaller suite than `test/unit` (the tests of this cleanup use it). Tests still delete what they
make (`unwind-protect` and `delete-directory … t`); the directory is the net under them.

The batch unit tier never reaches the user's desktop. `bin/drgnx test` and the unit shards of `bin/drgnx check` start
Emacs with `DBUS_SESSION_BUS_ADDRESS=unix:path=/nonexistent/drgnx-unit-test` (dbus.el connects with the process's own
environment, which a Lisp `setenv` does not reach, so a test that loads it would otherwise talk to the real session bus)
and without `DISPLAY`, `WAYLAND_DISPLAY`, `SWAYSOCK`, `I3SOCK`, `HYPRLAND_INSTANCE_SIGNATURE` and `NIRI_SOCKET`; the runner
binds the same inside Emacs and gives `XDG_RUNTIME_DIR` a private directory (mode 700) in the run's temp directory. A test
that needs a bus, a display or a runtime directory sets its own with `process-environment`. Rootless podman run under that private runtime directory starts a pause process (`catatonit -P`) of its own; the runner and `bin/drgnx test` stop the ones whose `libpod/tmp/pause.pid` is under the run directory before removing it (never another). The GUI tiers run their own
session and are not changed. `bin/drgnx test --container` passes `$DRGNX_TEST_SELECTOR` into the container, and `bin/drgnx
test --ui` into the session that runs `test/ui/`, so a narrowed GUI run stays narrow. A test file that
does not read or load (an unbalanced paren) fails the run: the runner prints the file and the error and counts it as a
failure, so a broken file cannot look green.

A GUI run's ERT suite executes inside the session (`DRGNX_UI_TEST` names the suite directory), writes its
summary to `DRGNX_UI_RESULTS` and exits. mutter turns any nonzero Emacs exit code into `1`, so the runner
trusts the summary, not the code. The run is killed (whole process group) after `DRGNX_UI_TEST_TIMEOUT`
seconds (default 110; `bin/drgnx check` gives its `ui` job 300) and never leaves mutter, dbus or Emacs processes behind.
A killed run has no summary: the suite also notes each test's start and end in `DRGNX_UI_RESULTS.progress` as it
goes, and the tier prints `TIMEOUT`, the tests that ended (each failure by name), how many passed and the test that was
running when the session was killed. `drgnx-tty-session-wait` also waits on a graphical session (one row drives both);
its timeout shows the last screen of a terminal session and says a graphical one has none.

### The fingerprint

`core/drgnx-modules-fingerprint.el` is what the leak census and the module test helper read global state with.
`(drgnx-modules-fingerprint)` returns a plist of the state a test or a module can leave behind: timers (with their
repeat), processes, buffers, `features`, the default values of the hooks in `drgnx-modules-fingerprint-hooks` (Emacs's
and third-party hooks, by hand), `unload-feature-special-hooks` and every bound `drgnx-*` variable ending in `-hook`
or `-functions` (a `-hooks` name holds hook names, as `unload-feature-special-hooks` does: no hook) (found once per Emacs with one `apropos-internal`, about 10 ms, and again by every full
scan, so a new drgnx hook needs no line anywhere), the `add-function` advice on
`drgnx-modules-fingerprint-function-variables`, `global-mode-string`, `auto-mode-alist`, `major-mode-remap-alist`,
`after-load-alist`, `emulation-mode-map-alists`, `default-frame-alist`, `global-minor-modes`, what drgnx-keys holds of yours (the counts of your keys, the bindings of your map with its
auxiliary keymaps, the layers attached, the foreign layer when on, a global map other than `global-map` with no profile
applied: `keys yours +1`), and the keys of every registry in `drgnx-modules-fingerprint-registries` (data: a branch that
adds a registry adds one symbol). With a non-nil argument it adds a `mapatoms` scan of every bound `*-hook`,
`*-hooks`, `*-functions` and `*-function` variable (an alias is read once, under its base name; a value that is not a
proper list is skipped) and every advised function (`advice-mapc`), which finds what the lists miss; a diff of two
full fingerprints reads that scan instead of the listed hooks, so a leak is one line, never two.
`(drgnx-modules-fingerprint-diff BEFORE AFTER)` returns one plist per difference, `(:what "hook
find-file-hook +drgnx-blame--maybe" :source "modules/tools/drgnx-blame.el")`: `+` appeared, `-` is gone, and `:source`
is `symbol-file` of the hook function, advice or timer function (nil for a lambda, which is also why global hooks
take named functions). The census allowlist (`test/leaks-allowed.eld`) matches on the `:what` line, because `:source`
is nil for buffers, processes and lambdas. Not seen: buffer-local hooks, advice added with `advice-add` to a function
that is not defined yet, a registry value replaced under the same key, a `setq` of a function variable that is not
advised. Fields only one of two fingerprints has are skipped, so a full one compares with a cheap one.

The cheap fingerprint is meant for around every test: about 0.4 ms with drgnx, org, dired and eshell loaded (27,000
symbols; about 90 hooks), nothing that grows with the number of symbols. The full scan costs about 12 ms; run from an uncompiled
checkout it compiles its scanner once first (interpreted, the scan takes ~110 ms; a built drgnx skips that). Both only
read: no prompt, no display. The `drgnx-fingerprint/the-cheap-one-allocates-a-thirtieth-of-the-full-scan` and `…/the-full-scan-allocates-what-it-did` tests
hold the costs as allocation (no wall clock).

The census that reads it around every test, `bin/drgnx test --leaks`, is described in
[check.md](check.md#the-leak-census---leaks).

### Tests that set modules up

A test that needs a module's commands, hooks or registrations uses `drgnx-test-with-modules`
(`test/fixtures/modules-fixture.el`; a test file loads it with
`(load (expand-file-name "test/fixtures/modules-fixture" drgnx-dir) nil t)`), not a hand-made macro that
let-binds the registries the module touches:

```elisp
(drgnx-test-with-modules '(tools/browser) :strict t
  (should (plist-get (drgnx-pane-kind 'browser) :fill)))
```

The first argument is a list of module names (evaluated): their files are loaded, and so are the modules they
`:requires`, all the way down — also a required module whose file another file already loaded. A module's file is loaded only when the module is not in the table yet (a string element is loaded each time): then
a `defcustom` with a `:set` function sets the global value again, over a `let` binding around the helper, and a
function the file defines replaces a `cl-letf` stub made outside it. Set a module's own setting, and stub its functions, inside BODY. An element that is a string is a file to load instead, for a fake module a test writes to a temporary
directory. `:stages '(startup idle)` sets up every shipped module of those stages as well. The module table, report
and state are fresh, and `DRGNX_CONFIG_DIR` is a temporary directory, so the user's `modules.eld` is never read.
Inside BODY, `drgnx-modules--table` holds only the selected modules and the modules they require, not every module file that was loaded.

- **Under `--leaks`, load the libraries first.** The census reads the state around each test, so a library that the
  first test's helper loads shows its top-level registrations (rules, places, view types, config definitions) as that
  test's leaks. A file calls `(drgnx-test-modules-preload '(tools/browser))` once at its top, after loading the
  fixture. Two more causes of a leak on a test's behalf: a `with-temp-buffer` buffer runs no kill hooks
  (`inhibit-buffer-hooks`), so the timers a buffer owns outlive it (make the buffer with `generate-new-buffer` and
  kill it); and a gated hub run (`drgnx-test-gated`) enters the test clock after the helper's setups, so a timer
  they armed stays in the real list: wrap the helper in `(drgnx-test-with-clock (:allow-pending t) …)`.
- **Teardown is part of the test.** After BODY (also when BODY signals) the modules are turned off last first through
  `drgnx-module-teardown`, then `drgnx-modules-after-teardown-functions` run: every use of the helper tests the
  module's teardown too. The product's after-teardown function re-applies the keys and menus from the registry; the
  helper puts what it changed back (the applied keys, the menu items, the which-key labels, `menu-bar-update-hook`,
  `context-menu-functions`, `context-menu-mode`, and the everywhere alist's place in `emulation-mode-map-alists`,
  which the modal core keeps there even while it holds no key, and your keys as drgnx-keys records them: its tables
  of yours, the layers waiting for a parent and their hook, your map in place) before the `:strict` comparison, provided none of the keys or menus
  were applied before the helper ran (in a live session they were: then the re-application stays). A teardown problem (an undo that failed, named by its label) fails the test. A module that
  is `:teardown 'restart`, which stays on in a session, is unwound all the same (its cleanup stack, newest first):
  its record must be exact.
- **Registries come back.** Whatever happened to a variable of `drgnx-modules-fingerprint-registries` (a table, an
  alist, a keymap) is put back from a copy taken before the setups, after the module files and the libraries their
  setups load are loaded (a library's own top-level registrations, such as the panel areas, are the library's and
  stay; `drgnx-test-modules/a-librarys-registrations-stay-for-the-next-module`): tables and keymaps in place, the rest with `set` — the original object when it is still `equal` to the copy (the
  fingerprint compares list keys by identity, so a copied key would show in `--leaks` as removed and added again;
  `drgnx-test-modules/registry-keys-keep-their-identity`). It is a
  safety net for what no door recorded, not a way to avoid writing the teardown. Never `let`-bind such a variable in
  a test that sets modules up: binding the variable of a library that is first loaded inside the `let` leaves it void
  afterwards (`drgnx-test-modules/no-let-binding-trap`).
- **`:strict t`** fails the test with the fingerprint diff (the lines `drgnx-modules-fingerprint-diff` names, each with
  the file that defined the leaked function) when the state after the teardown differs from the state before the first
  setup; features are excepted. New tests use it. The state before is taken after the libraries the setups load are
  loaded — each module's `:packages` and the features its file `require`s by a quoted name — because a library's
  top level is the library's and stays loaded; so the result does not depend on which test loaded it first, and
  nothing a setup does comes before the snapshot. The timers the recorder leaves alone too — those whose function
  drgnx does not define (`drgnx-modules--undoable-timer-p`), such as Emacs's own lazy ones (undo's boundary timer…)
  and an ELPA library's — are not counted (`drgnx-test-modules/strict-skips-emacss-own-timers`,
  `drgnx-test-modules/strict-blames-no-library-top-level`).
- **`:packages hidden`** hides third-party features (those neither Emacs's own nor drgnx's) from `featurep` and
  `locate-library` while the setups run, so a module that needs a package stays out whatever the machine has
  installed. Use it only for tests of a result shape (the key snapshot): a later `require` of a hidden feature loads
  it again and runs its top level again. With one Emacs per test file this is rarely needed.
- **Own process for what cannot be undone** (evil loaded into a process, a global mode with no off path): a file in
  its own Emacs, run from a test that checks the child's result: `(should (null (drgnx-test-run-isolated FILE
  SELECTOR)))` (`test/fixtures/modules-fixture.el`) starts the runner on FILE in a fresh batch Emacs, memory-capped,
  with this run's environment (its temp directories, `DRGNX_TEST_LEAKS`, `DRGNX_TEST_ELN_DIR`); it returns nil when
  the child passed, else the child's output, and skips when the child skipped every test (a package missing).

Prefer the `ert-x` helpers over hand-written equivalents in new and touched tests: `ert-with-temp-directory` (and
`ert-with-temp-file`) for files, `ert-with-message-capture` for what a function says, `ert-simulate-command` to run a
command as the command loop would, `ert-run-idle-timers` to run idle timers now. `(require 'ert-x)`; some of the macros are in `ert`, and the `require` is harmless.

## Sessions

A session is GUI Emacs (pgtk) under `mutter --headless` inside its own `dbus-run-session`, with a virtual
monitor (default 1600×900) and a Wayland display named after the session (or under headless sway, Xvfb, or Xvfb with
i3: see [Compositors](#compositors)). Nothing is shown on your screen
and nothing talks to your own Emacs.

**Run directory** (`$XDG_STATE_HOME/drgnx/ui/<name>/`, override with `DRGNX_UI_STATE`; the `test-*` commands behind
`drgnx test --ui`, `--scenario`, `--bench`, `--perf`, `--soak` and `--day` run in a directory of their own
(`$DRGNX_RUN_TMP`, removed when they end) and keep their sessions' run directories in its `ui/`, unless
`DRGNX_UI_STATE` names a root; every session, whatever its compositor, has a private `XDG_RUNTIME_DIR` next to its
socket directory: its Wayland display and IPC sockets live there, never in the caller's. A stop removes its own
socket directory but leaves the shared per-root one above it (an empty 0700 directory, gone with the runtime
directory): a session starting in another process at that moment may be making its own directory in it. A session
id is
`drgnx-ui-N-HEX`, never reused, and another MCP client's session is refused unless adopted):

```
session.json   name, socket, size, config
init/          generated early-init.el + init.el (the session's user-emacs-directory)
out/           screenshots in progress
ready.json     written once the frame is mapped: pid, socket, emacs version, init_error, server_error
```

The **server socket** lives in `$XDG_RUNTIME_DIR/drgnx-ui/<hash of the state root>/<name>/<name>`, every
directory mode 0700 (`server-start` silently refuses anything else). It is not under the state root because
Unix socket paths are limited to ~108 bytes; the hash keeps two state roots (say, two checkouts) apart.

**Isolation**, set up by `harness/init/prelude.el` before any configuration runs:

- Everything the session writes lands in its run directory (`user-emacs-directory`), or in the state root's
  shared eln cache (`ROOT/eln-cache`: native code and trampolines compiled once for every session; starting a
  session and `reap` delete `.eln` files unused — neither read nor written — for 30 days, and directories left
  empty, so the cache of an Emacs no longer run goes too). In a built tree (`bin/drgnx build`) a session loads the
  `.elc` files and Emacs native-compiles the ones its cache lacks in the background; a warning from that compile (a
  function used without a `declare-function`) would open `*Warnings*` in a new window of the root frame, under the
  running test's feet — `bin/drgnx build` compiles each file in an Emacs of its own, as the native compiler does, so
  the build test fails on such a warning first ([core.md](core.md#build-drgnx-buildel)). An external
  configuration is only read: code directories (`lisp/`, `extras/`, `site-lisp/`, `tree-sitter/`, `snippets/`,
  `themes/`) are linked, `custom.el` is copied, packages load from its `elpa/`; history, recentf, places and
  other state files are not brought in.
- No network and no installs: `url-retrieve*`, `package-install`/`-refresh-contents`/`-vc-install`/`-upgrade*`
  and `treesit-install-language-grammar` signal an error.
- No secrets: the environment is rebuilt from an allowlist (`USER LOGNAME LANG LC_ALL PATH
  XDG_RUNTIME_DIR GRYPHN_EMACS_DIR DRGNX_UITEST_SETTLE_SCALE` + `DRGNX_UI_*`), `auth-sources` is nil.
- A session's home is its run's: `drgnx-test-env` (tier `ui`; `scenario`, `bench` or `perf` when `--scenario`,
  `--bench` or `--perf` start it, via `drgnx-ui-session-tier`) gives it `HOME=RUN/home`, the XDG directories under
  RUN, a dead session bus and no provider keys; the compositor's own variables (`XDG_CACHE_HOME`, KWin's
  `XDG_CONFIG_HOME` …) come after and win. No tier reads or writes `~`.
- Your drgnx files are never touched: a session gets its own `DRGNX_CONFIG_DIR` (`RUN/drgnx-config`) and
  `XDG_STATE_HOME` (`RUN/state`), so it neither reads `~/.config/drgnx` (keys.eld, …) nor writes
  `~/.local/state` (the key report). Caches too: `XDG_CACHE_HOME` and `MESA_SHADER_CACHE_DIR` are under `RUN/xdg/cache`
  for every compositor, so nothing (fontconfig, Mesa's shader cache) is written to `~/.cache`; they are rebuilt every start.
- No language servers: `DRGNX_NO_LANGUAGE_SERVERS=1`, so a scenario's fixture projects do not each start one (a run
  once had 12 pyrights); a test that needs a server sets it to "" in its session.
- GTK's own input method: `GTK_IM_MODULE=gtk-im-context-simple`, never the host's IM or the compositor's text-input,
  so keys compose the same in every session (the IME preedit test types through it).
- Not the login shell's environment: `DRGNX_NO_SHELL_ENV=1`, so a session keeps the `PATH` it was given
  ([shell.md](../guide/shell.md#your-path-in-drgnx)); a test that wants it sets it to "" in its session.
- Deterministic look: no startup screen, no blinking cursor, no bell, no dialog boxes.
- Safety: treemacs drag-to-move is off.
- Its own server, started (with the harness agent) by the generated `init.el` *before* the configuration's
  `init.el`, on `server-name` = the session name and `server-socket-dir` = the session's socket directory. If
  the server cannot start, `ready.json` says why (`server_error`) and `drgnx ui start` fails at once. If the
  configuration moves the server elsewhere (another name or directory — it could even take the name of your
  own Emacs server), start stops the session and fails: the harness only drives sessions it owns.
- **A configuration that asks something during init** (a minibuffer prompt) does not block `start`: after 2 s
  without `ready.json`, start asks the session whether a prompt is active and, if so, returns at once with
  `ready: {init_running: true, prompt: "…"}`. The session stays up: take a screenshot, answer with
  `ui_type`/`ui_keys`, and init continues (`ready.json` appears when it finishes).

**Configurations:** `minimal` (stock Emacs, menu/tool/scroll bars off — `harness/init/minimal.el`), `gryphn`
(the gryphn layer's config directory, `$DRGNX_GRYPHN_CONFIG` or `~/.config/emacs`), or any directory with an
`init.el`. Emacs is launched with `--init-directory` and without `-Q` (which would skip the init file).
A `minimal` session runs at drgnx's GC settings (`drgnx-gc-setup`, so timings do not include Emacs' 800 kB
default collecting every few keystrokes); a session of any other configuration brings its own.
The Emacs binary is `$DRGNX_EMACS`, else the one install.sh recorded (`drgnx-paths-recorded-emacs`), else `nidhogg`, else `emacs-pgtk`, else the Emacs that is running the harness (`drgnx-emacs-program`; never a bare `emacs`).

## A session holds a light slot

A session started interactively (`drgnx ui start`, MCP `ui_start`: `DRGNX_LEASE_HELD` unset) holds a light slot of the
host lease (`docs/develop/check.md`, "The host lease") while it lives: its unit command is `bin/drgnx lease light
--wait 120 -- <compositor command>`, with `DRGNX_LEASE_DIR` passed in the environment because a session's environment
is `env -i`. With no slot free in 120 s the session exits, and `drgnx-ui-start` fails with `no light slot free in 120 s:
HOLDERS`. Sessions started inside a leased command (`test`, `check`, `perf`) take none: `DRGNX_LEASE_HELD` reaches them
through the session's allowlist. The lease is off in CI, in the detached launcher (containers) and without `flock`.

## Driving a session

Input is synthetic but goes through Emacs' normal command loop: `harness/drgnx-uitest.el` queues events and
delivers **one per 40 ms timer tick** (`drgnx-uitest-tick`) onto `unread-command-events`. Redisplay runs
between events exactly as it does for a person typing or clicking; dumping a whole sequence at once would
skip redisplay and hide the very jank we want to see. The tick stops as it delivers the last key (a last mouse event keeps one tick more:
its pointer position stands while its command runs), so a test that ends on its last key leaves no timer; a test that
takes entries back out of the queue (a pause it no longer needs) calls `drgnx-uitest-unqueue`, which stops the tick at
once when nothing is left, so the file's leak check finds no `drgnx-uitest--tick` timer.

- **Pixels:** clicks take root-frame pixel coordinates — the same pixels as a screenshot (top-left = 0,0).
  `(posn-at-x-y x y root-frame)` turns them into the click position.
- **Targets:** instead of pixels, name a window by its buffer name or major mode (e.g. `treemacs-mode`) and
  some visible text; the click lands in the middle of the first character of the first visible occurrence —
  the middle of that glyph as drawn, so a narrow glyph in a proportional font (a `t` in the Explorer's UI
  font is half a column) is hit too. An occurrence counts only if it is not invisible (folded) and a click at the computed pixel lands on it
  (same window, same position) — text cut off at the right edge of a truncated line is skipped. A buffer that
  is not shown, or text with no such occurrence, is an error — never a click somewhere else.
- **Clicks** are `down-mouse-N` + a release; `count 2` adds `double-down-mouse-N` + `double-mouse-N`;
  `hold` waits between press and release. The release is resolved when it is delivered, the way Emacs treats
  real input: if the buffer position under the pressed pixel changed meanwhile (the text moved under a held
  button), it becomes `drag-mouse-N` from the press, else `mouse-N` — which is how a click on a moving file tree
  can turn into a drag.
- **Drags** (`drgnx-uitest-drag-events FROM TO &key button steps`) are `down-mouse-N` at FROM, `steps` (default 8)
  `mouse-movement` events on the straight line to TO, then `drag-mouse-N` from FROM to TO (or a plain `mouse-N`
  when both are the same pixel). FROM may be on any part of a window — text, header line, tab line, mode line,
  fringe, window divider — and keeps its `posn-area`, so a tab row or a divider can be dragged; the movements
  are what `track-mouse` consumers (`mouse-drag-vertical-line`, drag-and-drop code) read. Movements are sent
  even when nothing is tracking the mouse: then each runs as the `ignore` command and updates `last-command`,
  as real pointer motion does. The harness API (`drgnx-uitest-api-drag`, so `ui_drag` and the `drag` action)
  always asks for lazy events (`:lazy t`): it places each movement and the release against the layout *as it is
  when the event is delivered*, so a drag that resizes windows under the pointer behaves as with a real mouse
  (a release on the pressed text position is a plain `mouse-N`, as for a click); the pure function without
  `:lazy` makes its posns at once. One movement goes out per 40 ms tick, so `steps` is capped at 200 (about
  8 s, inside the 10 s a measurement waits). Run one with
  `bin/drgnx ui measure S '[{"drag":{"from":[401,100],"to":[601,100],"steps":6}}]'` or the MCP tool `ui_drag`.
  Every mouse event symbol the harness makes (clicks too) carries `event-kind` `mouse-click`, which Emacs needs
  to look a press on a header line, mode line or divider up under its area (`[header-line down-mouse-1]`).
  A click runs what the keymaps bind: drgnx's own `<mouse-1>` bindings (the agent panel's `agents-panel-act`, for
  one) come from the key profiles, so a UI test that clicks them applies a profile first (`drgnx-keys-use`); without
  one, `mouse-1` is Emacs's `mouse-set-point`.
- **Keys** use `kbd` syntax (`"C-x b"`, `"M-x"`, `"RET"`); typed text is one event per character.
- **Settled** = no queued or unread input and nothing visibly changed for 300 ms (`drgnx-uitest-quiet`).

In GUI ERT tests, `(drgnx-uitest-run EVENTS)` delivers the events and waits until settled: it runs a nested
command loop (`recursive-edit`), so the events execute as real commands while the test waits. Its default timeout is 5 s times
`(drgnx-uitest-settle-scale)`: the 1-minute load average per CPU (at least 1, at most 8), so a loaded machine
settles slower without a failing test; `DRGNX_UITEST_SETTLE_SCALE=N` (reaches sessions through the allowlist) sets the factor, and an explicit
TIMEOUT argument is never scaled.

## Jank report

Every input action is measured. Between `measure-begin` and `measure-end` the recorder keeps a signature of
every root-frame window — buffer, `window-start`, point, pixel edges, header-line and mode-line heights,
selected — plus the minibuffer height, and also records `window-scroll-functions` calls, redisplays and GC.
It snapshots the signatures **just before and right after every command** (`pre-`/`post-command-hook`) and
**every timer** (advice on `timer-event-handler`), and polls once per tick, so each change is attributed to its
cause: the innermost command or timer running when it happened (`command:NAME`, or `command:<lambda>` /
`command:<keymap>` for a command that is not a symbol, never its printed form; `timer:FUNCTION` — a timer
that runs inside another timer's or a command's `sit-for` keeps its own changes), or `other` when neither ran
(process output — filters and sentinels are called from C and cannot be intercepted — or redisplay). An `other`
change seen while the frame's pixel size changed is `wm:resize`: the window manager resized the frame; a resize
during a command or timer keeps that command's or timer's name. The recorder stays on the frame it began with,
even if a frame made during the measurement comes first in `frame-list` (`(drgnx-uitest-measure-begin FRAME)`
measures another frame than the root one); once that frame is deleted, nothing more is recorded. A scroll
counts only when a window's start really changes. A timer that moves point with `goto-char` inside
`with-selected-window` (no window function called) is still caught and named.
The report:

| Field | Meaning |
|---|---|
| `settle_ms` | time from the last delivered input to the last visible change (0 if nothing changed after it) |
| `layout_changes` | window edge changes, windows created or deleted |
| `collateral_moves` / `collateral` | windows that changed although the input was not aimed at them (targets = the window clicked, the selected window when the measurement starts, and any window a command moved focus to — in any frame; a window only a timer focused is collateral) — invariant I1 wants 0 |
| `oscillations` | snap-backs: a change that returns one of a window's fields (point, start, buffer, edges, header/mode-line height) to an earlier value within the measurement, even if other fields changed meanwhile |
| `chrome_changes` | header-line or mode-line height changes (I3) |
| `echo_changes` | minibuffer/echo-area height changes (I4) |
| `scrolls`, `redisplays` | `window-scroll-functions` calls, window redisplays |
| `gc_count`, `gc_ms` | garbage collections during the measurement |
| `guard_violations`, `guard` | window-moving calls made from timers or window change hooks (see Guard) |
| `timer_moves` | window changes made by timers (any window) |
| `wm_resizes` | window changes caused by `wm:resize`: the window manager resized the frame (a tiling WM halving it for a new window, a `resize` command) — counted in `layout_changes`, never collateral or an oscillation (I11) |
| `causes` | `[{cause, count}]` — every command and timer that changed something |
| `trace` | `[{t_ms, cause, window, fields, from, to}]` in order (≤ 50): what changed, when, and why |
| `settled` | false if the session did not settle before the timeout |

Reading a trace — one click on an Explorer folder in the gryphn layer:

```
+  14 ms  command:treemacs-leftclick-action   w3 (:point 36) → (:point 11)   the click selects the folder
+  44 ms  command:mouse-set-point             w3 (:point 11) → (:point 17)
+ 196 ms  timer:gryphn-workspace--on-change   w3 (:point 17) → (:point 36)   the follow snaps back
```

Start measurements from a quiet state: a leftover echo-area message that disappears on the first keystroke
shrinks the echo area and resizes every window — the report rightly counts that as layout and collateral.

## Daemon sessions and new frames

`drgnx ui start --daemon` (MCP `ui_start {daemon: true}`) runs Emacs as `--fg-daemon` under the session's
compositor: it is ready once its server is up, with no frame. `drgnx ui frame NAME` (MCP `ui_frame`) opens a
frame the way a user does — `emacsclient -c -n` with the session's Wayland display — and reports `exit`,
`output`, `client_ms` (until emacsclient returned), `visible_ms` (until the frame was mapped) and `hooks`: the
slowest of `make-frame` itself, each named function on the frame hooks (`after-make-frame-functions`,
`server-after-make-frame-hook`, …) and each hook's total run. Screenshots and state use the first visible
graphical frame; without one, capture fails with a clear message.

## The harness does not perturb the session

Code under test often hangs followers and debounces on change hooks — gryphn's Explorer follow is re-armed by
`first-change-hook` — and every `emacsclient -e` reply is printed through a temp buffer, whose first insertion
runs that hook. Without care, the harness's own polling (every 50 ms while waiting to settle) would keep
re-arming such debounces and the measurement would end before the follower ever ran: exactly the snap-back the
report should show would be hidden. So the session evaluates harness requests with
`inhibit-modification-hooks` bound to t (advice on `server-process-filter`, installed before the configuration
loads). Hooks a request installs are kept; temp buffers already skip the buffer-list and kill hooks. One
consequence: a buffer edited *through a harness request* gets no change hooks (no `after-change-functions`, so
no syntax-cache flush or jit-lock notice) — set up buffers through requests if you like, but drive the behaviour
under test with input events. A live test
installs a gryphn-shaped follower and checks that `measure` reports its snap-back.

The GUI rows run no hub, so code that asks one from a hook or a timer fails there with "Not connecting to the drgnx
hub: …/drgnx does not exist (no hub)". In a session that error also names the functions that called
`drgnx-hub--connect-socket` (`drgnx-uitest--hub-callers`, advice on it), so a row that fails on it says which caller
asked: the debug timeline's `find-file-hook` did, about one row in seven at scale 2, until it learned not to.

## Guard

`harness/drgnx-jank-guard.el` is on in every session. It records (never blocks) calls to `select-window`,
`set-window-start`, `set-window-point`, `recenter`, `split-window` and `delete-window` made **from a timer or a window change hook**
— the pattern behind "the layout jumps on its own" (invariant I9). Timer context is detected by wrapping
`timer-event-handler`; commands executed by a command loop nested inside a timer (a minibuffer opened from a
timer, a test's `drgnx-uitest-run`) are not timer code, so `command-execute` clears the flag.
`select-window` with NORECORD (what `with-selected-window` does) is a temporary selection and is not
recorded. Each entry names the function, the window and the timer's function (or the hook and its member).
Hooks run from C, so the guard wraps the global members of `window-configuration-change-hook`,
`window-size-change-functions`, `window-selection-change-functions`, `window-buffer-change-functions` and
`window-state-change-functions` when it starts, wraps later `add-hook`s to them too, and makes `remove-hook`
find the wrapped member; turning the guard off puts the originals back. Other hooks
(`buffer-list-update-hook`) are not wrapped; the workbench change bus covers those.

## Capture

`(drgnx-uitest-capture DIR)` exports the root frame with `x-export-frames` (~30 ms for 1600×900) and each
visible child frame (posframes, popups) separately — `x-export-frames` cannot put several frames in one PNG —
together with each child's parent-relative `native-edges` offset. The CLI/MCP layer composites them with
ImageMagick (`magick root.png child.png -geometry +X+Y -composite out.png`), which is pixel-exact. Capture
writes with `write-region … 'silent`, so it never puts a message into the screenshot's echo area. The PNG
covers Emacs' drawing area only (no GTK menu or tool bar).

When Glitnir (the compositor) draws the frames (`glitnir-active-p`), the child frames are already inside the root
frame's picture, so capture writes Glitnir's snapshot as `root.png` (device pixels: at scale 2 twice `width` ×
`height`) and reports no children; `ui shot` then has nothing to composite.

On Nidhogg's native Wayland shell a child frame is a subsurface that the Wayland compositor puts together, so the shell
composites the same picture for the snapshot: the root and its visible child and popup trees, at their places and in
their stacking, with their chrome, shadows and alpha, from what the tree published. That shell has no `x-export-frames`.
A floating root's surface there also holds the shell's client-side title bar and shadow margins; `drgnx-uitest-snapshot`
cuts the picture to the root's native area (`nhwl--title-bar` says where it sits), so a snapshot always starts at the
native area, as `frame-edges` counts, fullscreen or not. A child frame with an `alpha` keeps its chrome on the native
shell (the shell applies the alpha itself); under GTK, Glitnir draws such a child stock, without chrome.

### Snapshots and pixel probes

For tests that compare pixels. A snapshot is `(W H BYTES)`: `BYTES` holds W×H ARGB32 pixels, rows tightly packed,
each a 32-bit word in the machine's byte order (little-endian: B G R A). Rectangles are `(L T R B)` in device pixels
(`frame-edges` × `(drgnx-uitest-device-scale FRAME)`), right and bottom exclusive. That function is `frame-scale-factor`
under GTK, which works in logical pixels, and 1 on Nidhogg's native shells (Wayland and Naglfar,
`drgnx-pixels-device-p`), whose frames are in device pixels at any scale; sizes in logical pixels, such as a margin or
a radius, go through `drgnx-px` ([core.md](core.md#logical-and-device-pixels-drgnx-pixelsel)).

| Function | Returns |
|---|---|
| `(drgnx-uitest-snapshot &optional FRAME)` | the device buffer: Glitnir's raw snapshot when `glitnir-snapshot` is bound (W H = frame pixel size × scale), else the export |
| `(drgnx-uitest-export &optional FRAME)` | the `x-export-frames` composite decoded to the same layout; always logical pixels (1x), whatever the scale; not on the native shell |
| `(drgnx-uitest-pixel SNAP X Y)` | `(A R G B)` |
| `(drgnx-uitest-region-equal-p A B RECT &key tolerance ignore-alpha)` | non-nil when every channel differs by at most `tolerance` (default 0) on RECT; nil for different sizes |
| `(drgnx-uitest-darker-p A B X Y)` | A's pixel has the lower luma (0.2126 R + 0.7152 G + 0.0722 B) |
| `(drgnx-uitest-bare-frame)` | scroll bars, tool bar, menu bar and `blink-cursor-mode` off, so a snapshot and an export can be equal |
| `(drgnx-uitest-pointer-set X Y)` | moves the compositor's pointer to the layout position X, Y (logical pixels): `t` when it moved, `failed` when the compositor refused, `unsupported` where none can be moved (a row that needs this pointer, hover, skips there). Mutter: RemoteDesktop's relative motion, into the layout's top-left corner and out by X, Y (RemoteDesktop moves to a position only with a screen-cast stream). Sway: `swaymsg "seat - cursor set X Y"`; headless sway has no input devices, so its seat has no pointer and `cursor set` reaches no client: the first call makes a virtual pointer (`zwlr_virtual_pointer_manager_v1`, the Wayland wire protocol spoken from Lisp over the session's socket, kept open until the test file ends: `drgnx-run-ert-file-end-hook` closes it before the leak census reads the file), which gives the seat a pointer. KWin: its fake input's absolute motion (`org_kde_kwin_fake_input`, spoken the same way); KWin offers that protocol only to clients it trusts, so the session's KWin runs with `KWIN_WAYLAND_NO_PERMISSION_CHECKS=1` (`drgnx-ui-compositor-argv`, the test container only) |
| `(drgnx-uitest-frame-origin &optional FRAME)` | where FRAME's top-left corner is in the layout, `(X . Y)` logical pixels, for `drgnx-uitest-pointer-set`: Wayland never tells a client, so the pointer is put on a few layout points and where FRAME saw it gives the corner; nil when FRAME saw it at none |
| `(drgnx-uitest-pointer-available-p)` | non-nil when the session's compositor is mutter with its RemoteDesktop service on the session bus, so a real pointer can be driven |
| `(drgnx-uitest-keyboard-type KEYS)` | types KEYS, `((NAME . DOWN) …)` with NAME `Alt_L`, `Shift_L`, `Control_L`, `Super_L` or a lower-case letter, on a real keyboard whose keys go through the compositor and Nidhogg's shell: mutter's RemoteDesktop (`NotifyKeyboardKeysym`; a session of its own per call, stopped after, so the frame's focus is as before; its keyboard's first key reaches no one, so its first keys are a Shift), sway through `wtype` (a virtual keyboard sends its keymap as a file descriptor, which an Emacs network process cannot; one `wtype` per sequence, a modifier as its key and its state: `-P Alt_L -M alt`), KWin's fake input (`keyboard_key`, evdev codes). Returns the events Emacs read after the keys, until none came for half a second. `(drgnx-uitest-keyboard-available-p)` says whether the session has one (the lone-Alt row) |
| `(drgnx-uitest-pointer-move X Y)` | moves mutter's virtual pointer to the frame position X, Y: to the top-left corner, then relative motion, corrected up to four times from `mouse-pixel-position` |
| `(drgnx-uitest-pointer-click X Y &optional UNTIL TIMEOUT)` | a real press and release of the left button at X, Y through mutter's RemoteDesktop (`NotifyPointerButton` 272), then reads the key sequences the clicks make and runs their commands, as the command loop would (a nested `recursive-edit` reads no real events in a test run from the server); the keys are kept in `drgnx-uitest-pointer-keys`; it stops when UNTIL returns non-nil or after TIMEOUT seconds |

The export is decoded in Lisp (zlib and a PNG unfilter), so it needs an Emacs with zlib.

## Look scenes

`drgnx ui look-scenes OUT` draws the look's scenes and saves them as PNGs in OUT. Each PNG is named after the approved
mockup it is compared with (`window-dark-s1.png`, `palette-s2.png`, …). The command runs in a container on the
Nidhogg build under test, once with `DRGNX_UI_SCALE=1` and once with `2`.

How it works:
- It starts a session with the drgnx configuration at 1440×900 logical pixels, the mockups' window.
- It loads `harness/drgnx-look-scenes-session.el` into the session. The session makes the mockups' project at
  `~/code/drgnx` (in the session's own HOME), on branch `main`: the files the mockups name, `drgnx-gateway.el` and
  `gateway-test.el` modified, `jobs-test.el` untracked, the lock file ignored, and a shell script with a Python
  heredoc. It opens what the mockups have open: `drgnx-gateway.el` at line 216, `gateway-test.el` with unsaved text,
  `drgnx-job.el`, Magit's status and the Explorer.
- It calls each scene's `drgnx-look-scene-NAME`. The scenes, in order, are listed in `drgnx-look-scenes`.
  A scene on the editor starts the scenes' hub first (the session starts none) and waits (20 s at most, else an error)
  for the Explorer's Files rows, which come from the hub: without it the section is empty. Every scene starts from
  the frame as the setup left it (`drgnx-look-scene-begin`, called before each): the editor layout, its tiles and
  the editors' shown buffers put back from the arrangement the setup recorded, the minimap scenes' hold released and
  the setup's sticky style restored, the cards a scene leaves open (Send Run, the inbox's drop-down) closed and the
  debug session ended unless the scene is marked `:debug` (the debugging scenes share one stopped session). A scene may leave another layout, or open views inside the editor layout (the
  Work Flow's map, Detail and Rules tiles), whose `one` shape keeps the editor area as it is, and under the grid
  `delete-other-windows` keeps the editor tiles: so a layout switch alone does not reset it. After putting it back,
  begin compares the layout, the tiles, the sticky style, the minimap hold and the root's visible popups with the setup's and reports any
  difference as an error ("begin: the scene before left …"), so no scene's state reaches the next unnoticed. A scene
  in another layout applies it itself. The start page and notebook scenes report an error when their buffers
  are not shown in the editor layout. The setup writes the notebook scenes' kernelspec and its environment
  (`JUPYTER_PATH`, a short `XDG_RUNTIME_DIR`) before any hub starts, because the hub that runs the kernel is the one
  an earlier scene started.
  Once the scenes' hub runs, every step's answer checks the hub-fed views that a window of the frame shows, after a
  redisplay like the shot's. It first waits (20 s at most, `drgnx-look-scene-rows-wait`) for their rows, as the user
  does: a view the step has just shown, or whose display class the step changed (a font or scale change pairs the
  buffer anew, empty until the hub's reset), is drawn a round trip later. Then it reports an error, naming the view,
  the classes its env went out for and the version of the rows it applied, in two cases:
  - its env never reached the hub;
  - it has no applied version and an empty buffer.
  The first case also catches a view that Lisp partly draws, such as the agent panel.
  A scene that changes the theme waits (5 s at most, else an error) until no hub-fed view is drawn dimmed: its rows
  wait for the hub's reset to the new theme, and a shot taken before would show the stale shade. `window-dark`'s
  status bar has the mockup's facts: the seeded plan run counted from the hub (`1 job`), and the gateway file's two
  problems from a stand-in Flymake backend (`✕ 1 ⚠ 1`), a stand-in eglot connection (`● eglot`; no language server
  runs) and the mock agent, which works in the scenes' project and edits a file there (`● replay-… editing`). The
  mock agent's hub seeds the plan run too, so a Work scene after an agent scene finds it. `agent-panel-long` (mockup
  `agent-panel`) needs a transcript longer than its window: it allows the first turn's open permission and sends the
  mock agent a second prompt, whose turn (the script's second line) runs 17 more steps, and waits for the last of them;
  the scenes before keep the mockup's three steps, so it is drawn alone or with the others alike. It wheels the transcript both ways with `pixel-scroll-precision-mode` on and off, and
  clicks the header window's parts (through the event loop too).
  Both panel scenes also check the panel's three windows in the right area: a header window (window parameter
  `drgnx-area-part` `above`) showing the hub's `agent-panel-top/SID` view with its `p:head` row, fitted to its text
  (±1 px) and carrying the area's tab row; the transcript (the panel's main buffer, `agent-panel/SID`) without
  `p:head`; and the composer (`below`), the area's bottom window, fitted. Before the checks and the shot they wait for
  the rows the hub settles on: round trips to the hub (a `ping` on the subscribed connection, answered after every line
  sent before it) until one changes none of the three windows' texts and every `view-glyphs` ask the session has seen
  is answered (the hub's first fit of a row comes before the editor's glyph widths, its refit one round trip after the
  answer; an answer sent later than the ask, after the ping, is not covered by the ping); one more round trip that
  changes them is an error, and so is
  a hub that does not answer; its message names the buffers that changed, the windows' body widths before and after
  and the asks still open. The transcript's opening check: point at its end, and the end whole on its last line
  (under the end's row as redisplay drew it there is less space than the screen line before the start), or the whole
  transcript when it fits. `agent-panel-long` then checks, in the three windows:
  - **wheel:** the transcript wheeled up and down, with `pixel-scroll-precision-mode` on and off, moves each way while
    the header window keeps its edges, start and vscroll;
  - **clicks:** the transcript scrolled up a page, then the header window's pin button, a lens segment and a strip pill
    clicked through the event loop, each running its command; the header does not move. The picture is this
    scrolled panel.

  The three windows through a frame resize are GUI-tier rows, not scene checks: the scenes' frame is fullscreen, which
  keeps its output's size, and leaving fullscreen moves the docks and spoils the picture.
  `test/ui/agent-panel-docks-gui-test.el` leaves fullscreen for them (`drgnx-test-frame-fullscreen`), resizes through
  `drgnx-test-frame-text-size` (a size that does not take fails the row) and checks: the frame shrunk by 250 px and grown
  back, the transcript with point at its end shows its end at its bottom and the header and composer are fitted; the
  frame as short as the transcript's two lines (or its windows' least) allow, the transcript still shows its end and the
  header still holds `p:head`, fitted.
  `start-page` and `start-page-light` have no mockup: they are judged against the components' spec (buttons, keycaps, the shield). The
  three highlights scenes, `highlights-dark`, `highlights-light` and `highlights-hc`, have none either: each puts every highlight in one
  shot, judged against the mockups' tokens. The editor holds the current line, isearch's current and other matches,
  show-paren, eglot's symbol highlight, Flymake's marks, a rectangle and a region. A second group beside it holds a
  diff, so the focused card's ring shows. A row in each sidebar section is hovered. Highlights that a command makes are
  drawn as overlays in their faces, the way those commands draw them.
  Then `explorer-focused-dark`, `explorer-focused-light` and `explorer-focused-hc`, the window scene with the Explorer
  focused, so its selected row shows the focus ring and the other sections the inactive selection. The last two,
  `search-preview` and `search-sheet` (mockup `search-view`), search the project for `(gateway)--pending` replaced by
  `\1--queued` (regexp) with the third match unticked, in the dark theme, then show the first file's preview tile and
  the Replace All sheet. They need the hub: the scene starts `DRGNX_RATATOSKR_BIN` in the foreground (a session starts
  none). The hub reads code with the pack-built grammars (`test/packs/hub-grammars.sh`, handed on as
  `DRGNX_PACK_LOCK` and `DRGNX_PACK_GRAMMARS`): the session has no packs installed, so a run without them shows the
  debugging scenes no inline values, and those scenes say so. `debugging` opens the debugging mockup's `inventory.py` at line 24 with its breakpoints (18, a condition on
  22, 24, a logpoint on 25, 30 disabled) in the breakpoint column; the hub's answer is given to the column directly,
  since no session runs. The scenes share that hub, started with `RATATOSKR_SEED_SCENE=1`: the hub writes one plan
  run into its fresh store (`orch::scene`, test-hooks only). It is a running job, `scene-run`, that the runner leaves alone (no agent starts for it), with a rule pack, tasks
  in each gate state and their evidence, a held `gate` card, a batch of three with its affected groups' runs on two
  machines, and the push tiers' runs at the line's head. Every map the hub opens also shows the held task's agent,
  a seeded session that is not live ("Sonnet · search-quick", 41 min in its state, ≈$0.90, ctx 88%). `work-flow` (mockup
  `hub-orchestration`) opens the Work map on that hub, then the Flow lens beside it, in the dark theme, then selects
  the held task (its detail tile in the side panel) and opens the Rules tile below. It needs Nidhogg's view model (Sjá;
  the line, not the tarball). A map or Flow drawn without the hub's rows shows only its placeholder text, so it is an
  error of the scene, not a shot.
- **The Work map's scenes** (`work-space-dark`, `work-space-light`, `work-space-hc`; mockups `work-space-dark.html`
  and `-light.html`, the high-contrast one judged against the tokens) need the map's own seed: the hub started with
  `RATATOSKR_SEED_SCENE=map` runs the same plan run (so its held gate is a card on the strip) and, in place of the
  Flow's one agent, feeds every map it opens the mockup's graph (`test/fixtures/work-space/scene.json`, the prototype's
  asks, specs, plans, four agents with their branches, files and an overlap, two machines, plus a push and a permission
  card; the agents' minutes are counted from the hub's clock), the strip's forecast and cost chips and the first agent's
  trail (six steps and a finding, `orch::scene::map_trail`, shown by its trail view in place of the timeline's). The
  scenes show the map in the editor group beside the Explorer, its Detail in the right dock (Work is a view). The two seeds put different
  agents on the map and cannot share a hub, so these scenes carry `:seed "map"` in `drgnx-look-scenes`: a run draws
  them in a second session of their own (with its own setup), after the other scenes, and its hub seeds the map's
  graph (`drgnx-look-scene-seed`). Each selects the first agent (its chain lit, the cards off it dimmed, its detail in the side panel) and waits for its rows.
- **The tiling scenes** (`tiling`, `tiling-resize`, `tiling-full`; mockup `tiling.html`) build its six tiles
  (`drgnx-look-scene--six-tiles`): the Explorer, the gateway file's editor (current), an editor of three tabs beside
  it, the mock agent's panel in the right dock, the panel's terminal under the editors and the Work map in a tile under
  the agent. Their keys then open the switcher (`C-<escape>`), Resize Tiles with one step (`C-k r <right>`) or full
  size (`C-k C-m`), and close it after the shot. The switcher's cards are child frames the scrollbar check expects.
- It writes `NAME-sN-facts.eld` beside each shot: the themes, the fonts the chrome faces got, the windows, the
  modules, the visible child frames, `:palette` while a minibuffer is open (whether the palette floats and why: its
  category's multiform entry, the display action, the frame), and `:limits`, what the line cannot show of that mockup yet (`drgnx-look-scene-limits`). A limit is
  written down, never hidden by changing the scene. It also writes `scenes-sN.eld`, with the shots and each scene's
  errors.
- **No hub-fed row wider than its window** (`drgnx-look-scene-widths`, after each scene's shot): every window of a
  visible frame whose buffer holds a hub-fed view is measured as drawn, then narrower (by a third of its body, at
  most 300 px) and wider (300 px), and put back. At each width the env goes out at once and the rows settle: a `ping`
  round trip on the subscribed connection (the hub handles a connection's lines in order, so its patches for the env
  came before the answer), the patches drawn, again until a round trip changes nothing (10 s at most, else an error).
  Each row (a line starting at a row key) is measured with `window-text-pixel-size` (from where the invisible text
  before it starts, `drgnx-look-scene--px`: a row after a hidden line, such as the Explorer's first under its hidden
  root, starts mid screen line, and measured from its own start an image there is left out), and one wider than the body is an
  error naming the view, its buffer, its class, the width and an example. **No row cut where its full text fits:** a
  `…` at the drawn or narrow width is checked against the same row at the wide width; the text it cut off (measured
  in the buffer with its faces), less the `…`, plus the hub's 10 px slack, must not fit the px free after the `…`
  (blanks, a stop's space, the body past the row's end less what the row keeps clear there: its tail's git mark's
  place, or an always-shown control's, and its who-is-here badge; `drgnx-look-scene--kept-at-end`). A blank in a block's face (a box or a background of its own:
  a card's fill, a chip) ends the count: when the row ends in that block, only its end pad less the row's start pad in
  that face counts (the block's own padding, kept on both sides), never the px past the block. A `…` in hidden text
  is not counted (the Explorer's root row is cut as any row, but it is hidden: its name is the side bar's title). When a text follows
  on the row, the view's gap from it (10 logical px: a column's, a place's at the right edge) is not free. The `…` is measured
  with its faces as the cut text is (`window-text-pixel-size` of a char past the body's edge gives the whole
  line's). The drawn width is measured as the shot drew it, then
  again after a round trip; when that changed the rows (the shot came before the hub's refit), the shot's cuts are
  logged (`:changed-after-the-shot`) and the settled rows are checked instead. A window the frame cannot move 40 px is an error
  (`:not-resizable` in the log) unless its buffer is named in `drgnx-look-scene-widths-fixed`. What was measured goes
  to `NAME-sN-widths.eld`.

What it reads from the environment:
- `DRGNX_LOOK_ELPA`: a package directory to activate (Magit, Vertico, …). A session has no packages of its
  own, and the user's install does.
- `DRGNX_RATATOSKR_BIN`: a `test-hooks` ratatoskr with `ratatoskr-mock` beside it, for the agent panel, the Search
  and the Work space scenes. Without it, those scenes record what is missing.
- `DRGNX_LOOK_ONLY`: a regexp; only the scenes whose names match it run (`^search-`).
- `DRGNX_LOOK_THEME`: one theme for every scene, `light`, `dark`, `hc` (or a theme's name). Each scene then draws in
  it, also the scenes named for another theme (`window-light` draws dark with `DRGNX_LOOK_THEME=dark`) and those that
  set none (Magit, Org). Unset, each scene loads its own. Use it to draw a dark-only mockup's scene in light:
  `DRGNX_LOOK_THEME=light DRGNX_LOOK_ONLY='^agent-panel'`. The shots keep their names, so draw each theme into its
  own OUT. `scenes-sN.eld` records the theme (`:theme`), and each scene's facts list the themes it ran under.

Apart from the widths check, nothing in the command asserts a pixel. **A look change is done only when its scene sits beside its mockup at scales 1
and 2, someone has looked at both, and the remaining differences are written down.** `test/unit/look-scenes-test.el`
checks that every mockup has a scene and that the project is set up correctly.

## Emacs-side API

Functions the CLI and MCP server call through `emacsclient -s <session socket> -e`; each returns JSON text. Each is sent
as `(drgnx-uitest-api-as "ID" FORM)`, which evaluates FORM only when the session's own id is ID and otherwise returns
`{"refused": "this session is S, not ID"}`:

| Function | Returns |
|---|---|
| `(drgnx-uitest-api-state)` | `frame {width,height}`, `windows [{id,buffer,mode,edges,body,start,point,line,header_h,mode_line_h,selected}]`, `minibuffer_h`, `children [[l,t,r,b]]`, `busy` |
| `(drgnx-uitest-api-screenshot DIR)` | `root`, `width`, `height`, `children [{path,x,y}]`, `windows` |
| `(drgnx-uitest-api-click X Y &optional BUTTON COUNT HOLD-MS)` | `x`, `y`, `window` (id, or null when the pixel is on no window) |
| `(drgnx-uitest-api-click-target BUFFER TEXT &optional BUTTON COUNT HOLD-MS)` | same; errors if not on screen |
| `(drgnx-uitest-api-drag FROM-X FROM-Y TO-X TO-Y &optional BUTTON STEPS)` | `from`, `to` (`x`, `y`), `window` (id of the window pressed on, or null), `area` (`header-line`, `right-divider`, … or null for text) |
| `(drgnx-uitest-api-keys KEYS)`, `(drgnx-uitest-api-type TEXT)` | `queued` |
| `(drgnx-uitest-api-status &optional QUIET-MS)` | `busy`, `settled` |
| `(drgnx-uitest-api-measure-begin)` / `(drgnx-uitest-api-measure-end)` | `ok` / the jank report |

Window ids (`w1`, `w2`, …; `mini` for the minibuffer) are stable for a window's lifetime. Input functions
only queue; callers poll `status` until settled.

## CLI

`bin/drgnx ui COMMAND` runs the controller (`harness/drgnx-ui.el`) in batch Emacs — no other runtime needed.
Output is JSON on stdout; errors go to stderr with exit status 1. Arguments and output are UTF-8 whatever the
caller's locale (without a UTF-8 locale Emacs passes the arguments on as raw bytes; the CLI decodes them).

```sh
bin/drgnx ui start [--config minimal|gryphn|DIR] [--size 1600x900]   # → {"name":"drgnx-ui-1-3f9a0c", …, "ready":{…}}
bin/drgnx ui start --compositor sway --monitors 2 [--daemon]         # see Compositors
bin/drgnx ui wm drgnx-ui-1-3f9a0c                       # the session's own sway/i3 tree (read only; kwin/niri: name only)
bin/drgnx ui ls                                  # sessions of this state root
bin/drgnx ui state drgnx-ui-1-3f9a0c                    # frame, windows, child frames
bin/drgnx ui shot drgnx-ui-1-3f9a0c [out.png]           # screenshot, child frames composited
bin/drgnx ui click drgnx-ui-1-3f9a0c 300 200 [--button 1] [--count 2] [--hold-ms 300]
bin/drgnx ui click drgnx-ui-1-3f9a0c --buffer treemacs-mode --text README.md
bin/drgnx ui keys drgnx-ui-1-3f9a0c "C-x b"             # kbd syntax
bin/drgnx ui type drgnx-ui-1-3f9a0c "hello"
bin/drgnx ui measure drgnx-ui-1-3f9a0c '[{"keys":"C-x 2"},{"x":10,"y":10}]'
bin/drgnx ui stop drgnx-ui-1-3f9a0c | bin/drgnx ui reap
bin/drgnx ui look-scenes OUT                     # the look's scenes as PNGs (see Look scenes)
```

Input commands wait until the session settles and print the jank report. `click` takes X and Y as non-negative
integers (pixels) and fails on anything else, never clicking at 0,0 instead. In `measure`, each action is
delivered before the next one is resolved, so a click after `C-x 3` is aimed at the layout the keys produced. An
action `{"pause": SECS}` (`(:pause SECS)`) waits SECS seconds with no input before the next action is sent, so a
workload can let a typing pause run out between keys. An action that fails (a bad key, a target not on screen)
ends the measurement — the session's recorder stops — and the error names it: `action 2 (:keys "bad"): …`; later
actions are not sent. `bin/drgnx` passes arguments after `--`, so options Emacs itself knows (`--title`, `-nw`, …)
cannot be swallowed by Emacs.

## Ownership and cleanup

**Session ids are never reused.** A session's id is `drgnx-ui-N-HEX` (`drgnx-ui-test-N-HEX` for a test tier's own
session): N, for people, is one above the highest of `ROOT/counter`, the names in the state root and the runtime
directory's Wayland displays, and the tombstones in `ROOT/ended/`, and is written back to `ROOT/counter`; HEX is six hex digits
from the pid, the time and a counter. Uniqueness is the hex and the claim: the run directory `ROOT/<id>` claims the
id (creating it fails when it exists, and the next id is drawn). Ids used to be the lowest free `drgnx-ui-N`, so a
stopped session's name came back for the next start — and agents in other worktrees, sharing the state root, twice
drove each other's sessions. Now an id names one session only. **Address only a session you started** (the id
`ui_start` / `ui start` returned); never type an id you did not get that way, such as `drgnx-ui-1`. The socket's
directory is the id without `drgnx-ui-` (a socket path holds 108 bytes).

A **tombstone** says when a session ended: `stop` writes `ROOT/ended/<id>.eld`,
`(:ended "2026-10-18T22:44:07+0530" :reason stopped :by PID :worktree DIR)` (reason `stopped`, or `reaped` for
`reap`), before it removes the run. Tombstones older than 7 days (`drgnx-ui-tombstone-days`) are pruned by `start` and
`stop`; a pruned id is only unknown, never reused. The **owner** is in session.json: `:id` (the name) and
`:owner (:kind K :worktree DIR :pid PID :client TOKEN)`, K being `cli`, `mcp` (the MCP server), `test` (a test tier's
session, and any session started under `DRGNX_TEST_ISOLATED=1`) or `check` (`DRGNX_CHECK=1`, which `bin/drgnx check`
gives its jobs, wins over `test`). Each MCP server makes a random 16-hex-digit token when it starts and `ui_start`
records it as `:client`. `drgnx ui ls` and `ui_list` show each row's `owner` and `yours` (this MCP client's token, or,
for the CLI, a `cli` session of this checkout).

Every command that takes an id checks it first (`drgnx-ui-own-session`), in this order, and refuses (an error
starting `refused`) with:

| Refusal | Why, and what to do |
|---|---|
| `harness upgraded: ids are drgnx-ui-N-xxxxxx; start a new session (drgnx ui start)` | a legacy `drgnx-ui-N` id (or a session started before the upgrade, which does not know `drgnx-uitest-api-as`): start a new session. `reap` still stops legacy ones, so it cleans them up |
| `<id> is not a drgnx harness session (drgnx-ui-N-HEX)` | not a session id at all (`server`, a path, …) |
| `<id> ended at TIME (stopped\|reaped); ids are never reused: start a new session` | the id's tombstone exists: that session is gone for good |
| `no harness session <id> (see ui_list)` | no run directory: a typo, a pruned tombstone, or another state root |
| `<id>: its session.json names another session` | session.json (the session's Emacs can write it) does not match the id or run directory the harness computed |
| `<id> belongs to another client (KIND, WORKTREE, pid PID); pass adopt: true to drive it` | an MCP tool addressed a session another MCP client started (`ui_list` shows `yours`). Pass `adopt: true` to drive it anyway; the adoption (`:client`, `:at`) is appended to `:adopted` in session.json. The CLI has no client token and is not checked |
| `<id> has no live socket (stopped or crashed? see ui_list)` | the session is not running; `stop` it |
| `this session is S, not ID` | the session's own check: every form `drgnx-ui-call` sends is `(drgnx-uitest-api-as "ID" FORM)`, and a session answers only when its id (`DRGNX_UI_NAME`, `drgnx-uitest-session-id`) is ID, so no socket path reaches another session |

Only sessions this harness created can be addressed. A name must match `drgnx-ui-N-HEX`, its run directory must
exist under the state root (`$DRGNX_UI_STATE`, default `$XDG_STATE_HOME/drgnx/ui`), and its socket must be the
one the harness assigned; the `name` and `run` in its session.json must be the ones the harness computed (the
session's Emacs can write that file, and a forged name would point frames and WM calls at another session). Anything
else — `server`, another Emacs's socket path, `../…` — is refused, so the user's own Emacs can never be driven. `emacsclient` is always called with `-a false`, so a missing socket can
never make it start a new Emacs daemon (as `ALTERNATE_EDITOR=""` would).

`stop` first asks the session's Emacs to exit (`emacsclient --eval (kill-emacs)`, up to 5 s — its exit hooks run, so
the layout is saved as on a real exit), then ends the session and removes its run and socket directories and mutter's
Wayland socket. It only ever
stops what belongs to the current state root: a systemd unit only if its command line names this root's run
directory (unit names are global — another checkout may run a session of the same id, however unlikely), a detached process group only if
one of its members names the run directory (a stale `pgid` file may point at a reused id; ids 0 and 1 are never
signalled), or its leader is the process the launcher started (its start time from `/proc`, kept in `pgid-start`:
the leader execs `timeout`, which as the session's leader stays in the group, and an exec'ing process's command line
reads empty for an instant), and a Wayland display only when no process serves it any more. `reap` does that for every session of the
current state root — run directories, plus live units whose command line points into it — and leaves sessions
of other state roots alone. Units also end on their own after 30 minutes (`RuntimeMaxSec=1800`) and are
capped at 3 GB (`MemoryMax`). A detached session (no systemd: a container, or `DRGNX_UI_LAUNCHER=detached`) has the same time cap, from `timeout -k 10` (also `DRGNX_UI_MAX_RUNTIME`), and a 16 GB virtual-memory `ulimit` (generous on purpose: a GL stack maps a lot; it is a limit per process, not a cap on the whole group like `MemoryMax`). A systemd stop kills what is left after 10 s (`TimeoutStopSec`; systemd's default is 90). A test process that is ended (`DRGNX_UI_STOP_ON_EXIT`) first tells all its units to stop without waiting (`systemctl stop --no-block`), then stops each session in turn, so the stops overlap (that `kill-emacs-hook` entry is there only while the process has a session of its own, so a test file that merely loads `drgnx-ui` for its progress clock leaves no hook behind); one session takes 18 s at the very most (asking Emacs to exit: 8 s, then the unit: 10 s), within the 25 s `bin/drgnx check` gives an ended job. The slow exit seen under load (more than 45 s) was not reproduced on a quiet machine; this bounds it, it does not explain it. A failed `drgnx test --ui` or `--scenario` run keeps its run directory
(`drgnx-ui-test-N-HEX`, or the older `drgnx-ui-test-PID-N`, with `session.log`) for debugging, for 7 days: `reap` and the next test run delete older
ones.

## Containers

`harness/drgnx-env.el` tells where drgnx runs; `bin/drgnx doctor` prints it:

```
environment              host            # or podman, docker, kubernetes, containerd, lxc, …
container runtime        podman          # for --container test runs
session launcher         systemd         # or detached (process group, no systemd unit)
```

- **Inside a container** (detected from `KUBERNETES_SERVICE_HOST`, `/run/.containerenv`, `/.dockerenv`,
  `$container`, or `/proc/1/cgroup` mentioning kubepods/libpod/docker/containerd) there is usually no systemd
  user session, so sessions are launched **detached**: `setsid` makes a new process group whose id is kept in
  `RUN/pgid`; `stop` sends it TERM, then KILL after 2 s. Liveness is `kill -0 -PGID`. A launch that fails stops
  its group at once, and `stop` treats a run directory with a `pgid` file but no recorded launcher (a start that
  failed before saving it) as detached. On a host without a
  systemd user session the same happens. `DRGNX_UI_LAUNCHER=systemd|detached` overrides the choice.
- Where `XDG_RUNTIME_DIR` is unset (typical in containers) sessions use a private `/tmp/drgnx-ui-<uid>`
  (mode 0700) for their Wayland displays and sockets. An existing one is used only if it is a directory (not a
  symlink) owned by the user with mode 0700; anything else is an error — `/tmp` is shared, and another user could
  have made the name first.
- **Container runtime on the host:** `--container` uses `$DRGNX_CONTAINER` if set, else the first of
  `podman`, `docker`, `nerdctl` on `PATH` (Rancher Desktop provides `docker` in moby mode and `nerdctl` in
  containerd mode). `--podman` is short for `DRGNX_CONTAINER=podman … --container`.
- **GUI tier in a container:** `test/container/Containerfile.gui` (fedora:45 + `emacs-pgtk mutter sway i3
  xorg-x11-server-Xvfb xrandr xprop emacs-lucid dbus-daemon mesa-dri-drivers ImageMagick procps-ng util-linux`, ~2.15 GB),
  run with `--memory 3g --memory-swap 3g` (6g for `--perf --ab-env`, which runs two sessions; `DRGNX_TEST_GUI_MEMORY`
  overrides). mutter falls back to a surfaceless software renderer, so no GPU is
  needed. The container needs `--security-opt seccomp=unconfined --security-opt label=disable`: GTK loads icons
  through glycin, whose `bwrap` sandbox cannot create namespaces under the default policy, and Emacs aborts.
- **Window managers' image:** `--compositor kwin` and `--compositor niri` run in `drgnx-test-wm:TAG` (TAG: `test/container/image-tag.sh`, a hash of the Containerfile and every file it
  copies, as for every local test image, so worktrees with other inputs never share a tag), built from
  `test/container/Containerfile.wm` (fedora:45 + `emacs-pgtk kwin niri sway dbus-daemon mesa-dri-drivers procps-ng
  util-linux`, ~2.3 GB; `kwin_wayland` and `sway` lose their `cap_sys_nice` file capability, which the container does
  not grant), with the same cap and security options. A KWin run gets `/dev/udmabuf` (never `/dev/dri`): KWin 6.8's
  virtual backend composites only on a render device, and udmabuf gives it Mesa's llvmpipe on any machine; without
  it KWin answers no frame callback and the presenter holds every packet after its first commit, so a host without
  `/dev/udmabuf` is refused (exit 2, with the reason). `DRGNX_UI_COMPOSITOR=kwin|niri` without `--compositor` picks it
  too. `DRGNX_TEST_WM_IMAGE` uses a prebuilt one (`DRGNX_TEST_GUI_IMAGE` does not apply: that image has neither).
- **A local run builds an image only when it must.** `bin/drgnx test --container` takes the image `NAME:TAG` (TAG as
  above) from the local store when it is there; else pulls `ghcr.io/black-dragon-foundation/NAME:TAG` (CI's copy of the
  same tag; anonymous, `DRGNX_TEST_IMAGE_PULL_TIMEOUT` seconds, default 180) and tags it as `NAME:TAG`; else builds it.
  Stderr says which: `image: NAME:TAG (local|pulled|built)` (`test/container/image.sh`). `DRGNX_TEST_IMAGE_PULL=0`
  never pulls (offline). A prebuilt override (below) skips all of it and prints `(prebuilt)`.
- **A branch's Nidhogg is mounted, never baked.** `DRGNX_CONTAINER_NIDHOGG=PREFIX` (an unpacked Nidhogg build) mounts
  it read-only at the prefix its `share/nidhogg/BUILDINFO` names and runs it as the Emacs, in every tier (batch,
  `--ui`, `--scenario`, `--perf`, `--soak`, `--day`, `--tty`) and in the image the tier uses without it. To test a
  branch's Nidhogg, build it (or take CI's tarball), unpack it and set the variable; no image
  is built per prefix, so a run costs no image build and leaves none behind.
- **Image builds are capped** like the runs: with podman, `podman build --memory 3g --memory-swap 3g`
  (`DRGNX_TEST_BUILD_MEMORY` sets another size; docker's buildx ignores `--memory`, so it gets none). A prebuilt image
  override (`DRGNX_TEST_IMAGE`, `DRGNX_TEST_GUI_IMAGE`, `DRGNX_TEST_WM_IMAGE`) must be an image reference (letters, digits,
  `._/:@-`, not starting with `-`): anything else exits 2 before a container runs.

## Compositors

A session runs under one of six compositors (`drgnx ui start --compositor C`, MCP `ui_start {compositor}`, or for a
whole test tier `bin/drgnx test --ui --compositor C`, which sets `DRGNX_UI_COMPOSITOR`; the default is mutter). Each
has `--monitors N` monitors of the session's size, side by side; each runs inside the same systemd unit (or detached
process group) with the same caps (`MemoryMax=3G`, `RuntimeMaxSec`) and the same `env -i` allowlist.

| Compositor | What runs | Emacs | What it isolates |
|---|---|---|---|
| `mutter` | `dbus-run-session -- mutter --headless --wayland --no-x11 --virtual-monitor WxH…` | pgtk, full screen | its Wayland display (named after the session) in the session's own runtime directory |
| `sway` | `dbus-run-session -- sway -c RUN/sway.conf` with `WLR_BACKENDS=headless`, `WLR_HEADLESS_OUTPUTS=N`, `WLR_RENDERER=pixman`, `WLR_LIBINPUT_NO_DEVICES=1` (no GPU, seat or input devices) | pgtk, tiled (no `--fullscreen`), on `HEADLESS-1` | a runtime directory of its own (`$XDG_RUNTIME_DIR/drgnx-ui/<hash>/<name>-xdg`, mode 0700) for sway's IPC socket (pinned there with `SWAYSOCK=…/sway-ipc.sock`) and its Wayland display; XWayland is off, so no X display in the shared `/tmp` |
| `x11` | `dbus-run-session -- sh -c SCRIPT`: `Xvfb :N -noreset -auth RUN/Xauthority -displayfd 3 -screen 0 (N·W)xHx24`, one `xrandr --setmonitor XVFB-k` per monitor | the X11 build (`$DRGNX_UI_X11_EMACS`, else `emacs-lucid`) with `--no-x-resources`: it reads no `~/.Xdefaults`, `$XENVIRONMENT` or app-defaults | its own bus and runtime directory (as sway); a display `:N` reserved for it; only clients with its cookie (`RUN/Xauthority`, `XAUTHORITY`) can connect; no `WAYLAND_DISPLAY` |
| `i3` | the same, then `i3 -c RUN/i3.conf` (no bar, no borders), focused on `XVFB-1` | the X11 build, with `I3SOCK` set as i3 sets it for its children | as x11, and i3's IPC socket in the session's socket directory (`ipc-socket` in the config) |
| `kwin` | `dbus-run-session -- kwin_wayland --virtual --width W --height H --output-count N --socket wayland-1 --no-lockscreen --no-global-shortcuts --exit-with-session "EMACS ARGS"` (outputs `Virtual-0…`, side by side), with `XDG_CURRENT_DESKTOP=KDE`, `KDE_FULL_SESSION=true`, `XDG_SESSION_TYPE=wayland` | pgtk, placed by KWin; KWin exits when it does | its own bus (KWin's scripting API, which the adapter uses, is on it) and runtime directory (as sway); no XWayland; `XDG_CONFIG_HOME`, `XDG_DATA_HOME` and `XDG_CACHE_HOME` (and `MESA_SHADER_CACHE_DIR`) under `RUN/xdg/`, so KWin never reads or writes `~/.config/kwinrc` or `kwinoutputconfig.json` — the session's Emacs gets them too (fontconfig, GTK settings), so a kwin session reads less of `~` than the others |
| `niri` | the sway session with one output, whose config runs `niri -c RUN/niri.kdl` instead of Emacs; niri (its winit backend, a window on sway: niri has no headless backend) spawns `sh RUN/niri-session.sh` | pgtk, without sway's `SWAYSOCK`/`I3SOCK` (Emacs must see niri); after it, `niri msg action quit` ends niri and sway | as sway; `xwayland-satellite { off; }`, so no X display in the shared `/tmp`; `XDG_CACHE_HOME` and `MESA_SHADER_CACHE_DIR` under `RUN/xdg/cache`, so niri's GL writes no shader cache to `~/.cache`. **One output only** (`winit`): `--monitors 2` is refused |

### Size and scale

`DRGNX_UI_SIZE=3840x2160` sets the monitor size in device pixels (a size given to `ui start --size` or `ui_start`
wins; default 1600x900). `DRGNX_UI_MONITORS=2` gives a session that names no monitor count (a whole test tier's) that
many monitors. `DRGNX_UI_SCALE=2` puts every monitor at that scale, `DRGNX_UI_SCALES="1 2"` gives one scale
per monitor (a count other than the monitors' fails with "scales need one per monitor"); in Lisp,
`(drgnx-ui-start nil size nil nil monitors compositor SCALES)`. Scale 1 is the default and changes nothing. The
scale is applied before Emacs starts, and `ui start` then waits up to 10 s for the root frame to show the first
monitor's scale, else stops the session and fails with `scale S not applied`.

A row that needs a monitor of its own size names it at scale 1 through `(drgnx-ui-size-at-scale "1400x800")`, which
multiplies it by the tier's scale (the largest of `DRGNX_UI_SCALES`, else `DRGNX_UI_SCALE`): the same logical monitor
at every scale. A bare `"1400x800"` at scale 2 is 700×400 logical pixels, below mutter's smallest scaled monitor, so
`gdctl` fails with "Scale 2.0 not supported by mode" and the session never becomes ready.

A test that puts a frame on another monitor (sway: `swaymsg '[title="T"] move to output HEADLESS-2'`, the frame made
with a `title`) waits for that frame's paint first (`drgnx-test-wait-presented :frame`): a new frame becomes a
compositor window only when it is drawn and presented, so a wait that only reads process output leaves it unmapped
and the move finds no node
(`drgnx-ui-rows-fit/a-view-in-two-classes-shows-each-its-own-rows`, scales 1 and 2).

| Compositor | How the scale is applied |
|---|---|
| `mutter` | `gdctl set --logical-monitor [--primary] --monitor Meta-k --scale S --x X --y 0` per monitor, run (retried) in front of Emacs; X is the sum of the monitors' logical widths (W / S). mutter 50 takes fractional scales on its headless virtual monitor. `gdctl` is a Python script that needs `python3-gobject-base` (in `Containerfile.gui`); when all 50 tries (10 s) fail, the session's log gets `scale not applied: gdctl set failed 50 times: ERROR` and Emacs never starts, so `ui start` fails with it |
| `sway` | `output HEADLESS-k scale S` in `sway.conf`, positions in logical pixels |
| `kwin` | `kscreen-doctor output.k.scale.S` per output, run (retried) by `RUN/kwin-session.sh` in front of Emacs; never `kwin_wayland --scale`, the windowed mode's scale, which on the virtual backend multiplies the outputs' size and leaves their scale at 1 (KWin 6.7) |
| `x11`, `i3`, `niri` | refused: they have no monitor scale |

The wait condition: GTK 3 knows only integer scales. At an integer S the root's `(frame-scale-factor)` is S; at a
fractional S it is `(ceiling S)` and the monitor's `geometry` in `display-monitor-attributes-list` is (W / S) ·
`(ceiling S)` (R12: 2880×1800 at 1.25 gives 4608×2880), within one logical pixel. Nidhogg's native shell has the exact
scale: the factor is S and the `geometry`'s size is the monitor's mode, W × H. The session's tests see
`DRGNX_UI_SESSION_SIZE` and `DRGNX_UI_SESSION_SCALES` (the latter empty at scale 1). The 125 % matrix is 1920×1080,
2560×1440, 2560×1600, 2880×1800 and 3840×2160 at `DRGNX_UI_SCALE=1.25`.

The configs are generated per session: `sway.conf` (one `output HEADLESS-k resolution WxH position X 0` per monitor,
`default_border none`, `exec` of the session's Emacs followed by `swaymsg exit` — sway lives as long as Emacs, as mutter
does with `--`) and `i3.conf`. Nothing is included: never `~/.config/sway`, `~/.config/i3` or `/etc/sway`. The X11
session's shell ends i3 and Xvfb when Emacs ends, and they die with that shell even when it is killed (`setpriv
--pdeathsig KILL`). Why `emacs-lucid` and `-noreset`: the GTK X11 build sees one monitor under Xvfb, and without
`-noreset` Xvfb drops the monitors when the last client (`xrandr`) disconnects.

**Paths.** The harness writes its paths into the WM configs and shell lines as they are, so they must stay plain: for
sway, the Emacs binary, the run directory and the init directory must not contain quotes, `$`, backslashes or newlines; i3's socket
path, KWin's session command (the Emacs binary, the init directory: KWin splits it at spaces) and the path of
`niri-session.sh` (in niri's config) may hold only letters, digits and `-_./+@%:=,`. A session whose paths do not qualify fails to start and says why.
The socket paths must also fit a socket address: the session's runtime directory is short
(`$XDG_RUNTIME_DIR/drgnx-ui/<hash>/<name>-xdg`), and sway's socket path is refused above 100 bytes.

**X displays.** A number is picked from `:90` up: free when no X lock or socket has it and `make-directory` of
`$XDG_RUNTIME_DIR/drgnx-ui/x11/N` succeeds (atomic, shared by every state root of the user; the directory names the
session that holds it). One whose session is gone is taken over under a lock (`x11/.lock`, made with
`make-directory`, waited for at most 2 s, taken over when older than 10 s), and is checked again under it: of two starts
that found it stale, only the first gets it. Xvfb is ready when it writes the number to
`RUN/xvfb.ready` (`-displayfd`); if it exits first (another X server took the number after all), the session ends and the
start reports it.

`stop` also removes what a killed compositor leaves: the session's runtime directory once no process names its run
directory, and for x11/i3 — only for the display the harness reserved for that session, never a number session.json
merely names — the X socket and lock once the session's own Xvfb (`RUN/xvfb.pid`) is dead, had listened on that number (it wrote
it to `RUN/xvfb.ready`; an Xvfb that failed to bind owned nothing) and if they are yours; then the reservation, which a
start that fails after taking it also gives back at once. `ui frame` opens the frame on the session's own display (`WAYLAND_DISPLAY` and `XDG_RUNTIME_DIR` of the
session's runtime directory — sway's display, KWin's `wayland-1`, or niri's, the one its IPC socket
`niri.wayland-N.PID.sock` names, never the sway niri runs in — or `DISPLAY=:N` and its `XAUTHORITY`), never the caller's. Its emacsclient gets nothing else of the
caller's but the allowlist: server.el gives a frame its client's environment and drgnx reads the window-manager
variables from the frame first, so a caller's `SWAYSOCK`, `NIRI_SOCKET`, `XDG_CURRENT_DESKTOP` or session bus would
point the frame at the caller's desktop (a kwin session's frame opened from GNOME would read as GNOME); without them
the frame falls back to the session's own. A `test --ui` session runs in a
transient scope (`systemd-run --user --scope`, `MemoryMax=3G`) where there is a systemd user session, stopped when the
run ends, so nothing it started outlives it.

**`ui_wm`** (`drgnx ui wm NAME`) reads the session's window-manager tree, read only: `swaymsg -s SOCK -t get_tree -r` or
`i3-msg -s SOCK -t get_tree`. SOCK comes from the harness's own state, never from session.json — sway's pinned
socket in the session's runtime directory, i3's `ipc-socket` from the i3.conf it wrote — and must be a socket of yours
(not a symlink); the tools run without the caller's `$SWAYSOCK`/`$I3SOCK`, so it can never read your desktop's WM. A
failure quotes the tool's stderr, read to its end (a pipe of its own: it may still hold output after the tool exited). Tests may also send the session's WM a command with `drgnx-ui-wm-command` (not offered by
the CLI or MCP). Under KWin and niri `ui_wm` answers `{wm: "kwin"}` or `{wm: "niri"}` and reads no window list (KWin
has no tool; its scripting API is on the session's private bus): their live tests ask Emacs which monitor a frame is
on (`frame-monitor-attributes`, from the compositor's Wayland output events).

**Running them:** on a host with sway (or Xvfb, `xrandr`, `emacs-lucid`, i3) `bin/drgnx test --ui --compositor C` works
as it is; elsewhere a session start fails with `sway is not installed here: run bin/drgnx test --container --ui
--compositor sway` (likewise `Xvfb …`, `i3 …`), and that command runs the tier in the GUI image, which has all of them.
The live tests of the backends (`test/live/drgnx-compositor-test.el`, `drgnx-wm/…`) each run only in their compositor's
tier: `DRGNX_TEST_SELECTOR='"^drgnx-wm/"' bin/drgnx test --container --ui --compositor sway` (then `x11`, `i3`).
`kwin_wayland` and `niri` (and sway, for niri) are needed on a host; elsewhere `--compositor kwin|niri` runs in the
window managers' image. Their live tests are `test/live/drgnx-wm-other-test.el`: under KWin (two outputs) a
command's move to monitor 2 and back with Next, and a restore that puts the aux window back on monitor 2; under niri
(one output) detection, the output list, a restore's placement, a command's move and the refusal of an output niri
does not have — the move between two outputs cannot run there.

## Real-tool tests

A live test drives an external program drgnx only wraps, so it skips on a machine without it:
`test/live/mermaid-live-test.el` (the Markdown module's mermaid job renders a two-node diagram with a real `mmdc`: a
PNG through the module's job, an SVG through the same command line). `test/container/Containerfile.tools` has what it
needs: fedora:45 with Nidhogg, Node with `@mermaid-js/mermaid-cli` and Fedora's `chromium-headless`. The `mmdc` on its
`PATH` is a wrapper that adds a puppeteer config with `--no-sandbox` (Chromium cannot sandbox as root in a container).
The debug adapters run live in their own image (debugging.md, "Live adapters").

The image is large (Chromium): build it with at least 3 GB of memory free, and cap the build and every run:

```
podman build --memory 3g --memory-swap 3g --jobs 1 -t drgnx-test-tools:f45 -f test/container/Containerfile.tools test/container
podman run --rm --memory 3g --memory-swap 3g -v "$PWD:/src:ro,Z" -w /src drgnx-test-tools:f45 \
  emacs --batch -Q -L harness -L core -L wb -l harness/run-ert.el -f drgnx-run-ert-batch \
  test/live/mermaid-live-test.el
```

The runner gives the tests a temporary home, so nothing reaches `~`. `bin/drgnx test --ui` and CI do not build this
image; there the test skips.

## The second-machine exit test

`bin/drgnx test --bootstrap [--fedora 45]` (45 is the only Fedora drgnx supports) proves what [second-machine.md](../guide/second-machine.md)
promises: on a machine with nothing of drgnx's, **one command** brings back the configuration, the locked packages and
the provider keys, and ends in a green doctor. It makes a snapshot of the working tree, as `--install` does, and a
fixture configuration (`test/fixtures/bootstrap/config/` with this tree's `etc/drgnx.lock.eld`) as a git repository,
cloned `--bare` beside the snapshot. Two containers follow, each with a memory cap (no swap beyond it):

1. **The keys** (`fedora:N` + `age`, 3 GB, `test/bootstrap/make-secrets.sh`): an age identity, a key bundle of one
   `openrouter` key (built at run time) encrypted to it as `secrets.age` and committed into the bare repository, and a
   second repository whose `secrets.age` is locked with a passphrase (typed on a terminal made by `script`).
2. **The second machine** (a fresh `fedora:N`, 6 GB, `test/bootstrap/in-container.sh`): as root it adds only what a
   desktop has, plus Nidhogg's release (`sudo`, a user `tester` with NOPASSWD, `dbus-daemon`, `gnome-keyring`, `libsecret`, `script`) and
   checks that `tester`'s sudo works (if it does not, the container runtime is at fault: the run stops there and
   prints the evidence: the error, `/etc/shadow`, the capabilities and SELinux state); as
   `tester`, in a D-Bus session whose login keyring is unlocked with a password on stdin
   (`gnome-keyring-daemon --unlock --components=secrets`, which works headless), it runs
   `install.sh --yes --config … --identity …` and checks:
   - exit 0; `~/.config/drgnx` is the fixture (`git status --porcelain` shows at most `drgnx.lock.eld`, which the first sync completes); every package in the data dir's
     `elpa/` is a `NAME-VERSION` the lock pins (the minimal preset installs some of them, not all), and every package
     the configuration needs (its modules' packages and what they require, read by `drgnx-pkg`) is there;
   - `secret-tool lookup host openrouter.ai service drgnx` prints the key, and the key is nowhere else under `$HOME`,
     `/tmp` or `/src` (the keyring's own store aside); age was installed by bootstrap, after the announced line;
     the output's doctor step is `ok`; no rc file mentions drgnx (`--yes` never writes one);
   - a second `drgnx bootstrap … --yes` exits 0 with no `changed` row;
   - without a session bus the keys step is `skipped` ("no keyring");
   - **the real terminal:** age is removed, the config dir and the key are deleted, and `drgnx bootstrap --config
     …config-pass.git --step preflight --step config --step keys` runs on a pseudo-terminal (`script`) with a
     stand-in `sudo` that asks for a password on `/dev/tty`. The test types `y` twice (the key import, the age
     install), the sudo password and the age passphrase when each prompt appears (`test/bootstrap/pty-run.sh`), and
     checks that the hand-back to `bin/drgnx` ran both, the key is back, and neither password reached the screen.
     The driver answers the prompts in order, each only when it shows up after the previous reply was typed (a
     question that mentions a passphrase is not age's prompt), and never hangs: a prompt (or the end) that does not
     come within `PTY_STEP_TIMEOUT` seconds (300) stops the command, and the test fails naming what it waited for,
     with the screen printed above.

Nidhogg is not built here: container 2 unpacks the pinned release for its Fedora (`test/container/nidhogg.sh`, the CI
images' script, sha256-checked) as root before `tester` runs `install.sh`, which finds it and keeps it. Building Nidhogg
from source in a container (30-60 minutes) is what `--install` tests. A test never touches your home: the snapshot, the fixture
repositories and the log live in a fresh `mktemp -d` directory under `$TMPDIR` (`/tmp`), and the run refuses to start
if that is under `$HOME`. Each container is named (`drgnx-bootstrap-PID-keys`, `-machine`) and runs within an hour
(`timeout -k 30`); it is removed by name after its run and on any exit of the test, Ctrl-C or a time-out included
(the container's bash ignores the TERM podman forwards), so none is left running. `--install` does the same
(`drgnx-install-PID-NAME`). The directory is removed after a green run; after a failure it is kept and the run prints the
log's path (`fNN.log`) and its last lines. A doctor row other than OK, or a WARN other than `security`, is a gap
to fix in the code that owns it; the green list is never widened for this test. The weekly `Bootstrap` workflow runs it
([ci.md](ci.md)).

## MCP server

`bin/drgnx ui mcp` serves the harness as MCP tools over stdio (`harness/drgnx-ui-mcp.el`, batch Emacs — no
other runtime). Register it with an agent, e.g. Claude Code:

```sh
claude mcp add -s user drgnx-ui -- /path/to/drgnx/bin/drgnx ui mcp
```

| Tool | Arguments | Returns |
|---|---|---|
| `ui_start` | `config` (minimal, gryphn, a directory), `size`, `daemon`, `monitors` (virtual monitors of that size, for multi-window tests), `compositor` (`mutter`, `sway`, `x11`, `i3`, `kwin`, `niri`; default mutter or `$DRGNX_UI_COMPOSITOR`) | the session (name, socket, ready) |
| `ui_wm` | `session` | read only: `{wm: "sway"\|"i3", tree}` — the session's own WM tree (`get_tree`); `{wm: "kwin"\|"niri"}` (no tree); `{wm: "none"}` under mutter and bare X11 |
| `ui_frame` | `session` (a daemon session) | `{exit, output, client_ms, visible_ms, hooks}` |
| `ui_stop` | `session`, `adopt`? | `{stopped}` (another client's session needs `adopt`) |
| `ui_list` | — | sessions of the state root, each with its `owner` and `yours` |
| `ui_state` | `session` | frame, windows, minibuffer, child frames, busy |
| `ui_screenshot` | `session`, `path`? | an image block (PNG, child frames composited) + path and window map |
| `ui_click` | `session`, `x`+`y` or `buffer`+`text`, `button`?, `count`?, `hold_ms`? | jank report |
| `ui_drag` | `session`, `from_x`, `from_y`, `to_x`, `to_y`, `steps`? (1–200, default 8), `button`? | jank report; bad or missing coordinates are an error, never a drag from 0,0 |
| `ui_keys` | `session`, `keys` (kbd syntax) | jank report |
| `ui_type` | `session`, `text` (a newline is the Return key) | jank report |
| `ui_wait` | `session`, `quiet_ms`?, `timeout_ms`? | `{settled}` |
| `ui_measure` | `session`, `actions` (list of `{keys}`, `{type}`, `{x,y}`, `{buffer,text}`, `{drag:{from:[x,y],to:[x,y],steps?,button?}}`) | one jank report |
| `ui_diff` | `session` (diffs against the state the previous `ui_state`/`ui_diff` saw), or `a` and `b` | `changes`: `{window, field, old, new}` (also a field only one of the states has), windows `added`/`removed` |
| `ui_record` | `session`, `action` (`start` / `stop`) | `stop`: the jank report of everything between (input, timers, redisplays) |
| `ui_perf` | `session`, `workload`, `audit`? | a perf workload's numbers: input latency, GC, frames, redisplay ([perf.md](perf.md)) |

Every tool that takes `session` also takes `adopt` (boolean): see the refusals under [Ownership and cleanup](#ownership-and-cleanup).

A typical agent loop: `ui_start` → `ui_screenshot` (look) → `ui_click`/`ui_keys` (act; read the jank report) →
`ui_screenshot` (check) → `ui_stop`. Every tool resolves its session through the ownership rules above, so a
call naming `server` or another Emacs's socket returns an error starting with `refused`. Failures are tool
results with `isError`, never a crashed server (a reply that cannot be written as JSON becomes a JSON-RPC error
-32603 for its request). `harness/drgnx-ui-mcp.el` also has a small client
(`drgnx-ui-mcp-client-start/-request/-tool/-stop`) used by the tests and handy for scripts.

## Known limits

- Changes made by process filters and sentinels (e.g. asynchronous git status in a file tree) are attributed to
  `other`: Emacs calls those from C, so they cannot be wrapped. Commands and timers are always named.
- The guard sees window moves from timers and from the window change hooks above, not from other hooks
  (`buffer-list-update-hook`, …) — the workbench change bus covers those. A hook member added buffer-locally is not wrapped.
- Input is synthetic (no real pointer hover or OS-level drag yet); clicks target the root frame.
- Compositors: mutter, sway, Xvfb, Xvfb with i3, KWin and niri (see Compositors); niri has one output only (it runs
  nested, as a window of a headless sway); Hyprland has no session backend (not packaged in Fedora).
  macOS needs a different capture backend (`x-export-frames` exists only on Cairo builds).
- A GUI run's exit status is only pass/fail (mutter); `results.json` has the details.

## Scenario tier

Scenarios are ERT tests named `drgnx-scenario/…` in `test/scenario/` that state how the UI should behave (VS
Code's behaviour is the reference) and run inside a session of the configuration under test. They use only the
harness API and a per-configuration **driver** (`test/scenario/drivers/<config>.el`: how to open the Explorer,
open a file, find a row, …); a configuration without a driver skips them.

**The hub.** On a Nidhogg with Sjá the Explorer's rows are the hub's listing, so `bin/drgnx test --scenario` (and
`--container --scenario`, on the host) builds the test hub as the GUI tier does (`test_hub`, below) and the session
gets `DRGNX_RATATOSKR_BIN`. A session starts no hub (`DRGNX_NO_HUB_START`): drgnx's driver runs that binary in the
foreground once (`serve --foreground --parent-pid`, ended with the session), connects, and before a scenario acts
waits for the hub's rows of the new fixture's root with the editor's file revealed (30 s, setup only: the error names
the root, the file and the rows drawn). Without a hub binary the driver says so instead of drawing nothing.

**Screenshots.** `--container --scenario` mounts the evidence folder as `--container --ui` does
(`DRGNX_UI_EVIDENCE_DIR`, default `.claude/tmp/ui-evidence/<time>`): every screenshot the harness exports is copied
there, and a scenario may copy its own (the Source Control one names a file per step and scale).

**Known reds.** `test/scenario/known-red.eld` lists, per configuration, scenarios expected to fail
(`((gryphn drgnx-scenario/explorer-click-stays …))`). Such a scenario counts as expected only if it fails an
assertion made with `drgnx-scenario-check`, which carries the jank report's trace — so every known red explains
itself. A known red that *errors* (missing fixture, broken driver, timeout) or unexpectedly *passes* makes the
tier fail. Output:

```
scenarios on gryphn:
  red (known)  drgnx-scenario/explorer-click-stays: a single click on a folder must keep the selection on it; …
                 +13 ms  command:treemacs-leftclick-action  w9 point 55 → 30
                 +44 ms  command:mouse-set-point  w9 point 30 → 36
                 +196 ms  timer:gryphn-workspace--on-change  w9 point 36 → 55
  green        drgnx-scenario/explorer-follow-override
  green        drgnx-scenario/frame-from-daemon-fast (median 431 ms <= budget 500 ms …)
results: …/drgnx/ui/scenarios/gryphn.json
scenario tier: as expected in 64.9s
```

What can never pass as a known red: a measurement that did not settle within its timeout (an error that lists
the last changes), a failed setup precondition (`drgnx-scenario-require`), an error of any kind, a failure of a
bare `should` (only `drgnx-scenario-check` failures carry an explanation and trace), and for the frame scenario
a frame that never appeared. Scenarios wait for 1 s of quiet (`drgnx-scenario-quiet`): configurations under test
may follow up to ~0.7 s later. The last results of each configuration are kept in
`$XDG_STATE_HOME/drgnx/ui/scenarios/<config>.json`. A configuration directory that does not exist fails the tier
(exit 2); only a missing `gryphn` configuration is skipped.

A suite with a `frames.eld` (`((budget-ms . 500) (frames . 3))`) also gets `drgnx-scenario/frame-from-daemon-fast`,
run by the controller after the in-session suite: frames are opened in a daemon session of the configuration with
`emacsclient -c`, and the median time-to-visible must stay within the budget (it can be a known red like any
other scenario; when red, the first frame's slowest hooks are listed).

Helpers (`harness/drgnx-scenario.el`): `drgnx-scenario-check OK EXPLANATION REPORT`,
`drgnx-scenario-require OK WHAT`,
`drgnx-scenario-expected 'NAME` (for `:expected-result`), `drgnx-scenario-with-fixture (ROOT [KIND])` (a fresh
git repo, removed afterwards with its file and dired buffers and the Explorer roots in it; fixtures of yours older than a
day — a run killed at its timeout — are deleted when the next is made), `drgnx-scenario-load-driver`. The results file adds `tests` (every test with its
result) and `known_red` (name, summary, trace) — see [scenarios.md](scenarios.md) for the scenarios themselves.

## Terminal tier

`test/tty/` tests drgnx in a terminal. They run in batch Emacs under `drgnx-run-ert-batch` (temp HOME and XDG
dirs) and drive the session through `harness/drgnx-tty-session.el`:

- **Session:** a run directory prepared as for a GUI session (`drgnx-ui-prepare-run`: generated init, its own server
  socket), named `drgnx-tty-PID-N`. Its Emacs runs in a pane of a **private tmux server**, `tmux -L drgnx-tty-PID-N
  -f /dev/null`, with `TMUX_TMPDIR` in the run directory, so the socket is under it too. The run directory is under
  `$DRGNX_UI_STATE` when that is set, else under a short private directory of its own, `tUID` in the temp directory
  (`drgnx-tty-session-state-root`, not the GUI sessions' `$XDG_STATE_HOME/drgnx/ui`): a Unix socket path holds about 107
  bytes, and `RUN/tmux-UID/NAME` with a 7-digit PID twice in NAME passed that under a long home or a test run's nested
  temp directories. Without `:daemon` the pane
  runs `emacs -nw`. With `:daemon`, window 0 runs `emacs --fg-daemon` and window 1 runs `emacsclient -t`.
  `drgnx-tty-session-client SESS :env ENV :args ARGS` opens more clients, each in its own window, with extra
  variables (`TERM=…`) and emacsclient arguments (files, `-e FORM`). `drgnx-tty-session-pty-start` opens a client
  under Emacs's own pty that never answers a query: a silent terminal. `:keys PROFILE` (`vscode`, `emacs` or `vim`)
  writes the session's `keys.eld` with that profile. A session with Emacs also gets `face.eld` with the start page dismissed ("Don't show this again"), so an empty editor keeps showing `*scratch*`, which the tests look at. `drgnx-tty-session-tmux SESS ARGS…` runs any tmux command on the
  session's server.
- **Isolation:** every program runs under `env -i` with the GUI harness's allowlist. HOME, `XDG_CONFIG_HOME`,
  `XDG_DATA_HOME`, `XDG_CACHE_HOME` and `XDG_STATE_HOME` are in the run directory, and `TMUX` is unset. Every tmux
  call names the server (`-L`) and passes `-f /dev/null`, so neither `~/.tmux.conf` nor `/etc/tmux.conf` is read and
  the user's tmux server is never used (a test checks every call). The server gets `set-clipboard on`, `extended-keys on`, `window-size
  manual`, `status off`, `mouse off` (the application gets the mouse bytes) and `default-shell /bin/sh`. `:options`
  adds more tmux commands for one test.
- **Nested (tmux inside tmux):** `:nested LINES` runs a second private tmux in the pane (`tmux -L inner -f
  RUN/inner.conf`, its socket under `RUN/inner-tmux`, which `TMUX_TMPDIR` names) with Emacs in it, the way drgnx runs in
  real life: Emacs gets the inner tmux's own `TMUX` and `TERM`. `inner.conf` is `default-terminal`, `status off`
  and `default-shell /bin/sh`, then LINES; the inner tmux keeps tmux's own defaults (`set-clipboard external`,
  `extended-keys off`, `focus-events off`) unless LINES change them, so a test says what it turns on. Keys, the screen
  and the clipboard go through the outer server, which is the inner tmux's terminal; `drgnx-tty-session-inner-tmux`
  runs a command on the inner server, and `drgnx-tty-session-stop` kills it first. With `:command`, that command runs in
  the inner tmux instead of Emacs (to see the bytes tmux passes on). Not with `:daemon`.
  The inner server is not under the outer server's time budget: it ends when Emacs (its only pane) ends, and
  `drgnx-tty-session-stop` and the sweep of sessions whose runner died kill it (its command line names the run
  directory).
- **Cleanup:** `drgnx-tty-session-stop` asks Emacs to exit, kills the tmux server and anything still running from the
  run directory, then ends every process whose environment names the run (`DRGNX_UI_RUN`), such as the hub that
  `ratatoskr ensure` detaches and that keeps writing into `drgnx-data`, and waits until they are gone (an error after
  10 s). Only then does it remove the run and socket directories. `drgnx-tty-session-with` stops the session even when
  the test fails, and `kill-emacs-hook` stops any session a test left running. A runner killed with SIGKILL runs
  no hook, so two more things cover it. The server runs as `setsid timeout -s TERM -k 10 BUDGET tmux … -D` and ends
  after `$DRGNX_TTY_MAX_RUNTIME` seconds (default 1800) with everything in it. Each start also sweeps the sessions
  whose owner is dead: the PID in `drgnx-tty-PID-N` is no running Emacs. It kills their processes, found by name in
  any state root, and removes their run and socket directories (the run directory from the process's
  `DRGNX_UI_RUN`, or the current state root). Processes in another PID namespace are left alone: a container's
  sessions carry the container's PIDs, which mean nothing to a host sweep.
- **Input is raw bytes:** `drgnx-tty-session-send` uses `tmux send-keys -H`, one argument per byte. A test proved
  this delivers every byte unchanged; `paste-buffer -r -d` showed ESC as `^[`. Keys are encoded the way a kitty
  keyboard protocol, modifyOtherKeys or legacy terminal sends them (`drgnx-tty-session-key`): characters, RET, TAB,
  ESC, DEL, and the arrows, Home, End, PgUp, PgDn and F1–F12 with modifiers as xterm sends them. Text given as a
  multibyte string goes as UTF-8. Mouse input uses
  SGR reports on 1-based cells (`-click`, `-wheel`, `-drag`).
- **Module stages first:** every module stage that ends applies the keys again (`drgnx-keys-apply`), so a row that
  binds a key, or sends C-g, first waits for the daemon's stages: `drgnx-tty-session-wait-stages` (the GUI tier's
  `drgnx-test-wait-stages`) waits until no idle step is pending, then reaches the once-only stages still armed
  (first input, first file, first graphical frame). Its 30 s are progress time (next item), so a step that holds
  the daemon for seconds never ends it; when the time runs out the error gives the cause: the idle steps still
  pending, or that the daemon stopped answering, with its last answer and what /proc says the process does (state,
  wait channel, CPU time).
- **Waits count progress, not wall time:** every wait of the tier (an answer on the socket, `drgnx-tty-session-wait`,
  the screen waits, a tmux call, a new client's frame, kitty's waits, `drgnx-ui-call` for any session, a session's
  start until its `ready.json`, and the agent panel replay fixture's waits on its hub) runs on a
  progress clock (`drgnx-ui-progress`): its time is the time the session's processes (those whose `DRGNX_UI_RUN`
  names its run, plus the emacsclient or tmux the wait runs) slept, read from `/proc/PID/schedstat`. A process that
  runs, or that waits for a CPU on a loaded machine, is making progress, so CPU starvation (four test files at once on
  a busy builder) never fails a wait, while a session blocked on something that never comes (a prompt, a lost key)
  fails at the wait's time as before. Time while one of them is in uninterruptible sleep (state D: waiting on the
  disk, e.g. btrfs's `wait_current_trans` while a loaded machine commits) is not counted either. A cap of ten times
  that time (at least 60 s) of wall time ends a wait whose processes never stop running or stay on the disk; the error
  says which ended it, and a no-progress error names each watched process with its state and wait channel. `drgnx-tty-session-key-barrier` does it before binding `<f7>`.
  A row that binds a key of its own uses one no key profile claims (`<f7>`; never `<f9>`, VS Code's breakpoint key),
  or a keymap of its own on `emulation-mode-map-alists`.
- **C-g only when the row is about C-g:** C-g typed into a terminal is Emacs's interrupt whenever the daemon is not
  waiting for input (a redisplay, a timer, the test's own eval): it quits whatever runs and never reaches a popup's
  map as a key. A row that only needs a popup closed closes it by a call in that frame (the mixed rows:
  `transient--emergency-exit`, `corfu-quit`). A row that tests C-g itself sends it after
  `drgnx-tty-session-input-barrier` and judges it by what ran (`kx-seen`), not by a screen a quit could leave as it
  was. Every eval leaves Lisp behind it (its connection's sentinel, a redisplay), so a C-g sent right after one can
  land in it. The barrier's eval only arms a timer in the daemon, which waits until no server connection is left, no
  native compilation runs and no timer is due within 1 s (a repeating one: within 0.25 s, since one that repeats every
  second is always due within 1 s). So the quiet it promises is a margin, not a lock: at least 0.25 s before a
  repeating timer runs (1 s before a one-shot), in which the C-g must reach the key reader after the title, which
  tmux's round trip of milliseconds does with room to spare. The barrier stops JIT native compilation from taking more files, so it waits only
  for the compilations already running (a cold eln cache would otherwise keep it busy for minutes); the rest of the
  row runs without JIT compilation. It then writes a window title, and the barrier returns when tmux reports that
  title. The stage wait keeps the same rule (`kx-unsettled`), on its idle steps; on a timeout both say what was still
  to run, by timer function or drgnx timer key. Process output can still run Lisp in that moment, which no form sees coming: such a C-g is a
  quit, and the row fails by name instead of passing. A row about a quit makes one on purpose: a timer that keeps
  the daemon busy until `quit-flag` is set (`drgnx-tty-popups/completion-popup-goes-on-a-quit`).
- **Output:** the screen comes from `capture-pane` (`-screen`, `-find`, `-wait-screen`, `-quiet`; `-find-below` and
  `-wait-screen-below` look only under a heading's line, for a text shown in two places). The paste buffer
  shows what OSC 52 copied (`-clipboard`), and `-pane-flags` reports the pane's mouse and key modes. The inner Emacs's
  state comes through its socket (`-eval`, `-wait`).
- **kitty, the exit test** (`test/tty/kitty-test.el`): a real terminal emulator instead of tmux.
  `drgnx-tty-session-kitty-start :size WxH :env ENV` starts a drgnx daemon under headless mutter (`drgnx-ui-start`;
  ENV goes into its environment through `drgnx-ui-session-extra-env`, kkp's directory in `EMACSLOADPATH` for
  example). It then starts kitty on that display (`WAYLAND_DISPLAY` is the session's name) as `kitty --config NONE -o
  allow_remote_control=socket-only -o enable_audio_bell=no --listen-on unix:RUN/kitty.sock -o initial_window_width=Wc
  -o initial_window_height=Hc -e emacsclient -t -s SOCKET`. kitty's `TERM` is `xterm-kitty`, HOME and the XDG
  directories are in the run directory, and the bus is the session's own. Headless mutter has no keyboard: no window
  gets the focus, so kitty cannot own the clipboard and `wl-paste` fails ("This seat has no keyboard"). So a batch
  Emacs on the session's bus first opens a mutter remote-desktop session and presses Shift once, which gives the seat
  a virtual keyboard. That Emacs stays running until the session stops, because mutter drops the keyboard when it
  leaves. Keys go through kitty's own encoder (`-kitty-key`, `kitten @ send-key ctrl+shift+p`). Bytes such as SGR
  mouse reports go as they are (`-kitty-text`, `send-text`). The screen is `get-text --extent screen`
  (`-kitty-screen`; `drgnx-tty-session-screen` and the waits use it for a kitty session), and the clipboard is
  `wl-paste -n` on the session's display (`-kitty-clipboard`). `drgnx-tty-session-kitty-stop` ends kitty and the
  keyboard's Emacs (their command lines name the run directory), then the daemon (`drgnx-ui-stop`). Each test skips
  without kitty, kitten, mutter, `dbus-run-session` or `wl-paste` (`kitty not installed: run bin/drgnx test
  --container --tty`); `DRGNX_TTY_KITTY` names a kitty off `PATH`. kitty is installed only in the tty image. Never
  install it on the host. `send-key` has no keyboard layout, so kitty reports no shifted key: Alt+Shift+P arrives as
  `M-S-p`, not `M-P`. It also bypasses kitty's own shortcuts.

Run it:

```
bin/drgnx test --tty                          # on the host (needs tmux)
bin/drgnx test --container --tty              # in a Fedora 45 container, Emacs 31.1
```

`bin/drgnx test --tty` is `drgnx-run-ert-batch` on `test/tty`, every file in an Emacs of its own like the unit tier,
SIGPIPE ignored, in a temp directory of its own; the environment is the caller's (the sessions start theirs with
`env -i`). `DRGNX_TEST_SELECTOR` narrows it. In a container the image `drgnx-test-tty:TAG` (`test/container/image-tag.sh`) is built from
`test/container/Containerfile.tty` with `--build-arg FEDORA=NN`; the image has tmux, plus kitty and mutter for the exit
test. It runs with the GUI tier's security options (`seccomp=unconfined`, `label=disable`) and `--memory 3g
--memory-swap 3g`; with `DRGNX_TEST_JOBS` of 3 or more, 1.5 GB a file (`6144m` for 4: four files at 3g met the cap
dozens of times a run and swapped, and their waits timed out at random; they peak near 4.4 GB), and
`DRGNX_TEST_TTY_MEMORY` sets another size.
`DRGNX_USER_ELPA` (a directory holding the pinned kkp, and corfu, unpacked) is mounted read-only as `/elpa`, so the
kkp tests and the kitty exit test run there too; without it they skip. Every `--container` tier mounts it the same
way, so the batch tests that load a package (the extras teardown) run in a container too.
A GUI session inherits `DRGNX_USER_ELPA` too (`drgnx-ui-keep-env`), so the GUI tests that load packages (code
editing, the editor rows, magit's ediff) find them there. The magit row (`drgnx-ui-grid-ediff/magit-ediff-stays-in-one-tile`)
puts magit and its dependencies from it on the load path; without magit it fails, unless `DRGNX_TEST_ALLOW_NO_MAGIT=1`
(which sessions inherit as well) lets the run go without it.
`DRGNX_TEST_TTY_IMAGE` uses a prebuilt image. The tier gets the test hub ([The test hub](#the-test-hub)): a session
starts none by itself, so a test that reads hub-fed rows (the Explorer's folders and git letters, the Open section)
starts one in its session with `drgnx-tty-session-hub` (`ratatoskr serve --foreground` on the session's runtime
folder, connected, ended with the session's Emacs); the others see the Explorer's "Waiting for the hub" line.
`drgnx-tty-session-explorer-heading` (a line starting with the Files section's chevron) says the sidebar is drawn.
`bin/drgnx check` runs the tier as the `tty` job (a GUI job for the memory
accounting, in the parallel phase) when tmux is installed; `--no-gui` leaves it out. The `Terminal tier` workflow runs
the two container runs nightly ([ci.md](ci.md)).

## One test environment

`harness/drgnx-test-env.el` is the only place that says what a test may see. `(drgnx-test-env TIER RUN &key display
config)` returns the strings for `process-environment` (`"K=V"` sets, a bare `"K"` unsets); TIER is `unit`, `live`,
`ui`, `scenario`, `bench` or `perf`, RUN the run's private directory.

Every tier gets:
- `HOME`, `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `XDG_STATE_HOME`, `XDG_CACHE_HOME`, `DRGNX_CONFIG_DIR`, `DRGNX_DATA_DIR`
  and `TMPDIR` under RUN, and a private `XDG_RUNTIME_DIR` (RUN/run, mode 700);
- `DRGNX_TEST_ISOLATED=1`, `DRGNX_NO_HUB_START=1`, `DRGNX_HUB_PARENT_PID` (the hub ends with this Emacs);
- `DRGNX_EMACS`: the Emacs the run is on, so a test's `bin/drgnx` or child Emacs runs that one, whatever PATH holds
  and wherever it lives (macOS CI's `Nidhogg.app` is under HOME, where the scan below would drop a caller's value);
- a dead session bus (`drgnx-test-env-dead-bus`), and no provider key or agent home
  (`drgnx-test-env-provider-variables`).

Also unset: `drgnx-test-env-ambient-variables` (the SSH agent, `GPG_AGENT_INFO`, the caller's `XAUTHORITY`, the system
`XDG_DATA_DIRS`/`XDG_CONFIG_DIRS`, git's global configuration and ssh command, `EMACSLOADPATH`, the Claude Code
socket and token) and every other variable of the caller that holds a path under the real HOME (found by a scan; the
only exceptions are `PATH`, `PWD`, `OLDPWD`, `DRGNX_USER_ELPA`, `DRGNX_RATATOSKR_BIN`, the Ratatoskr the client's
tests run, which macOS CI builds in the checkout under HOME, and `DRGNX_HUGINN_DUMP`, huginn's dump example for the
differential test; `drgnx test` finds `target/debug/examples/dump` without the variable once
`cargo build -p huginn --example dump` has built it, and the test is on the must-run list, so a full run without it fails). `GNUPGHOME` is RUN/gnupg (mode 700). The unit
runner also binds `user-emacs-directory` to RUN/emacs, so nothing under `~/.emacs.d` or `~/.config/emacs` is written.
`DRGNX_USER_ELPA` (the real `~/.config/emacs/elpa`, read-only) is the deliberate exception: tests that load packages
read it and never write it. `TMPDIR` the runner reads before it fakes anything (its own run directory is made there).

The display and compositor variables (`drgnx-test-env-desktop-variables`) are unset, except in the GUI tiers (`ui`,
`scenario`, `bench`, `perf`), which get only the `:display` strings of the harness compositor. `:config` is an external
configuration directory whose code directories (`drgnx-test-env-config-links`) are linked into RUN/config. Packages
stay readable, read-only, through `DRGNX_USER_ELPA`.

The unit runner (`drgnx-run-ert-batch`) calls it for `unit` and adds only its own variables (the native-compilation
directory, the runner's switches), and makes the result the top-level `process-environment`, as the startup
environment is in a user's Emacs: TRAMP gives a remote process only what differs from the top-level value, so a
let-bound test environment put ~1.7 KB of variables and unsets on every remote command line. The mock TRAMP method
(`test/fixtures/tramp-mock.el`) fails any command line over `drgnx-tramp-mock-line-max` (1000 bytes): TRAMP's shell
reads from a terminal, a macOS terminal takes 1024 bytes per line (MAX_CANON), and a longer line never runs there
(TRAMP waits for ever), so Linux runs catch what would hang on macOS. `drgnx-test-env-outer` is the part a parent sets in a child's C environment before
Emacs starts, because dbus.el reads that one: the dead bus and the desktop variables unset. `bin/drgnx` repeats those
lines in bash for the unit tier, and a test (`drgnx-test-env/bin-drgnx-matches-it`) fails if they drift.

## Test classes

A test file's class is the comment line `;; test-class: det` (or `cond`, `timing`), an exact line within its first 15
lines; a test's own `:det`, `:cond` or `:timing` tag wins over its file's class. `run-ert.el` turns the file's class
into an ERT tag after loading the file, so `(tag :det)` selects the class. Files that no class applies to (their Lisp is
deleted or replaced by a plan) are listed in `test/class-exempt.eld` as `(FILE :why STRING)`.

- **det**: no real time. No `sleep-for`, `sit-for`, async process, raw timer, `drgnx-test-pause`,
  `drgnx-test-proc-await-exit`, `accept-process-output` with a time, or `float-time` deadline outside
  `drgnx-test-with-clock`, directly or through a function of the same file. A synchronous `call-process` is allowed.
  A det test failing and passing on the rerun fails the run, whatever `test/flaky.eld` lists.
- **cond**: waits on conditions; no fixed pause (`sleep-for`, `sit-for` above 0). `drgnx-test-pause` stays allowed as
  the window for what must not happen, and says what that is (`(drgnx-test-pause SECS "WHY")`), in every tier: one
  with no reason is a settle, which waits for its condition instead (`drgnx-test-wait`; a wait for a frame is
  `drgnx-test-wait-presented`). A pause that only has to last long enough (past a delay) can never be too short.
- **timing**: may assert elapsed time; no other class may `should` over a wall-clock comparison.

`test/unit/lint-test-classes-test.el` has a lint for each rule. It reads the files (never loads them) and sees:

- every `ert-deftest`, those a test-defining macro makes included: a top-level form whose head ends in `deftest` is
  expanded with the file's own macro of that name or the one another test file defines
  (`drgnx-platform-test--deftest`, `drgnx-work-db-writer-deftest`), and a form that makes no test fails the lint;
- the file's helpers, called or passed by name (`#'h`, `'h` to `funcall`, a hook or a timer);
- a clock read through a time of nil (`(time-less-p nil END)`, `(time-add nil 2)`, `format-time-string` or
  `decode-time` with no time), which stays real inside `drgnx-test-with-clock` on the advice path;
- a timed `accept-process-output` by its seconds or its milliseconds;
- the `*-isolated.el` files under `test/unit/isolated`, which a `-test.el` file runs in an Emacs of its own.

Every test file has a class, so
`drgnx-lint-classes--all-classified` is set and a file without one fails; a row for a file that is gone fails always.

`NIDHOGG_TEST_CLOCK` and `NIDHOGG_TEST_SEED` pass into the container; a failed run prints the seed.

### Scripted peers

`test/fixtures/peer-fixture.el` gives a test a process whose input it writes itself (`drgnx-test-peer-make`,
`-write`, `-calls`, `-close`): the filter runs once per write, after the write has fully arrived; no child process, no
sleep, no timer. It is Nidhogg's `nidhogg-test-peer` (Nidhogg 31.1-nidhogg.5 and later ship it). `scripted-process.el` (a `sh` on a
FIFO) stays for tests that need a real child's exit.

### Held children

A test that asserts something about a real child while it runs holds it: `drgnx-test-with-held` (in
`test/fixtures/held-fixture.el`) puts a stand-in for the program first on `exec-path` that waits for one line of its
standard input before it runs the real program, and `drgnx-test-release` sends that line. Asking a real program to be
slow is no hold: on a fast machine a `git status` of one file ends before the test looks. Code that closes the run's
standard input at once (`process-send-eof`) would let that stand-in go, so `drgnx-test-with-held-gate` holds on a FIFO
instead (`drgnx-test-held-gate`), and `drgnx-test-release-gate` lets the run go. A test that asserts how a
child ended waits for the sentinel (or the done flag it sets), never for `process-status` to read `exit`: Emacs can
mark the child exited on SIGCHLD before its last output and its sentinel have run.

### Gated children

A test that races several child Emacsen against one file (the lock and write tests) starts them all with
`drgnx-test-gate-form` first in their work and `:connection-type 'pipe`, then calls `drgnx-test-gate-open` (in
`test/fixtures/gate-fixture.el`): it waits until every child has said it is loaded and idle at its gate, then sends each
one line, so they start together because the test saw them ready, not because a clock reached a time the children were
told. A child that never reaches its gate fails the test with the processes' states.

### Announce and park

A test that needs a real child to be in a known state (before it signals it, or asserts what it holds) does not guess
a time: the child says the state, then waits for the test. `test/fixtures/handshake-fixture.el` is that handshake. A
child prints a line `DRGNX-STATE: NAME` on its standard output and, after each one, reads a line `GO` from its
standard input; between the two it is parked.

- `(drgnx-test-child-start :name N :command (PROGRAM ARG…) [:shim t] [:group t])` starts it. `:shim`/`:group` wrap a
  third-party binary in `test/fixtures/handshake-shim.sh`: it runs the binary as one job in its own process group
  (`set -m`), announces `RUNNING` once the job is started, forwards TERM, INT, HUP, USR1 and USR2 to the group, and
  announces `STOPPED` only once the job and every process of its group are gone (zombies do not count). It parks after
  each: at `RUNNING` it waits for `GO` before it waits for the job, so `STOPPED` comes only after the test's `GO`, and
  it exits only after the `GO` that follows `STOPPED`. The binary itself cannot park and runs on meanwhile; the parked
  process, the one the test signals, is the shim.
- `(drgnx-test-child-await PROC STATE)` waits (through `drgnx-test-wait`) for the announcement; the child is then
  parked (`drgnx-test-child-parked-p`). `(drgnx-test-child-go PROC)` sends `GO`.
- `(drgnx-test-child-signal PROC SIG)` signals a parked child only, and never twice the same SIG before a new
  announcement; otherwise it signals an error naming the rule. This is the substitute for a pidfd: a parked child is
  alive and not yet reaped, so its pid cannot belong to another process.
- A child Emacs loads the fixture with `-l` and calls `(drgnx-test-child-announce STATE)`.

A handshake test file carries `;; test-pattern: handshake`. [Gated children](#gated-children) are the same idea for
child Emacsen that only need to start together.

### The audit: what a deterministic test really runs

A static lint cannot see through macros and fixtures. `DRGNX_TEST_AUDIT=1` records, for each `:det` test, the real-time
primitives that execute while it runs (`sleep-for` and `sit-for` above 0, `accept-process-output` with a timeout above
0, or with none on a live process, `make-process`, `start-process`, network and serial processes; not a pipe process,
which starts no child and opens no socket: a stand-in connection is no real time) as
`drgnx-audit: TEST PRIMITIVE` lines in the output; a value other than `1` is a file the rows are also appended to. A
wait under `drgnx-test-with-clock` is virtual and does not count; a process or a socket started there does. `DRGNX_TEST_AUDIT_ALL=1` audits every test (for a run before files carry a class).
`DRGNX_TEST_AUDIT_FAIL=1` makes each such `:det` test fail the run. All three are off by default. The primitives are
advised only while an audited test runs, the two fixture test files (`clock-fixture-test`, `wait-fixture-test`) are not
audited, and the three variables are read once and removed from the environment, so no other test (or a child it starts)
sees the runner's switches. CI's `unit` and `no-lisp-writes` jobs ([ci.md](ci.md)) and `bin/drgnx test --preflight`'s
`det` step run with the audit on and failing.

A `cond` test is audited for `sleep-for` and `sit-for` only (with the audit failing, a real sleep fails it): it may wait for events and
start processes, never wait on time. Only those two primitives are advised for it, so a test that stubs another one is
not disturbed. A `sleep-for` or `sit-for` that is a poll for an event is an event wait and not recorded: Emacs's own `epg-wait-for-completion` (gpg's exit),
and the harness's pause between two looks (`drgnx-ui--poll-pause`: a file, a lock, a session group's end; `drgnx-file--sleep`: the file lock;
`drgnx-perf--await-present`: a paint), named in `drgnx-run-ert--audit-event-polls`. A `cond` test that really sleeps on time is listed in
`test/audit-cond-allowed.eld` (a reason and the slice that moves it to a virtual clock; `drgnx-lint/audit-cond-register` keeps the list
honest, and it only shrinks); the list is empty.

The audit also holds the patterns to their tools (`test/unit/run-ert-audit-test.el` has a row for each). With the audit
on, the tests tagged `:gated` and `:handshake` ([Test patterns](#test-patterns)) run with these advised, again only
while they run, and each failure names the test and carries one of these messages:

- `gated test saw a hub line the gate did not release`: a line reached `drgnx-hub--client-batch` while
  `drgnx-test-gate--releasing` was nil. The gate's own connection (the barrier and the clock) has its own filter, and a
  line the gate delivers runs with the flag bound, so neither counts.
- `gated test opened a hub connection outside the gate`: `drgnx-hub--open` ran while `drgnx-test-gate--active` was nil.
- `handshake test signalled a child that was not parked`: `signal-process`, `interrupt-process`, `kill-process`,
  `quit-process`, `stop-process` or `continue-process` took a process for which `drgnx-test-child-parked-p` is nil (or
  a pid). `drgnx-test-child-signal` signals only a parked child, so a test that goes through it passes.

The two gated checks hold every test of a gated file, also one that never enters `drgnx-test-gated`, unless
`test/gate-exempt.eld` lists it. `DRGNX_TEST_GATE_EXEMPT` names another register, for the audit's own tests
(`run-ert-audit-test.el`) only: it is honoured for a test whose file lies outside the checkout, in the register's own
directory, so no run of the checkout's tests (CI's included) can swap the register. A gated file's tests against a fake hub
(`test/fixtures/fake-hub.el`, the client's lying peer) run outside the gate by design and are listed; a test that is
not converted yet is listed too, as such. Their messages are kept until the test ends and recorded unless it never
entered the gate (a watcher on `drgnx-test-gate--active` notes the entry) and is listed. A row is `(TEST-SYMBOL :why
STRING)`; see [Test patterns](#test-patterns) for what holds the register.

Without `DRGNX_TEST_AUDIT_FAIL=1` they are only reported as `drgnx-audit:` lines.

**Event waits.** A `drgnx-test-wait` waits for an event (a child's output, a socket) and measures nothing:
`drgnx-lint/event-waits-are-bounded-and-measure-nothing` (every non-`:timing` test file) fails a wait whose `:secs` is
`nil`, 0 or over 300 (a deadline is a failure message, never a hang), a predicate that reads the wall clock (an elapsed
wait hidden in an event wait), and a result compared against a duration or a clock reading. What depends on time moves to
the clock fixture or the hub's `__test_advance`; a real "did not happen" window is `drgnx-test-pause` with its reason.

### Test patterns

A `cond` test file names how its tests keep a race out, on a `;; test-pattern: P…` line within its first 15 lines,
beside `;; test-class: cond`. P is one or more of `orders`, `gated` and `handshake`, space-separated (`;;
test-pattern: handshake gated`); the line is exact, like the class line. A pure test is class `det`, not a pattern.

- **orders**: the test explores every order of a pure core (`drgnx-test-every-order`, [Every order](#every-order)).
- **gated**: the test runs the real hub through the delivery gate (`drgnx-test-gated`,
  [The delivery gate](#the-delivery-gate)).
- **handshake**: the test drives a real child that announces its state and parks (`drgnx-test-child-*`,
  [Announce and park](#announce-and-park)). The GUI, terminal and live tiers use it too: the compositor's numbered
  presented and shown states and the terminal's visible states are the announcements. A file that cannot meet that
  stays in the register below, with its reason.

`run-ert.el` reads the line (`drgnx-run-ert--file-patterns`, a list of the symbols `orders`, `gated`, `handshake`; nil
when there is none) and tags each of the file's tests `:orders`, `:gated` and `:handshake` after loading it, so
`(tag :gated)` selects them.

**The register.** `test/pattern-pending.eld` lists the `cond` files that have no line yet. A `cond` file with no line
that is not listed fails `drgnx-lint/every-cond-file-has-a-pattern-or-is-pending`, and a listed file that has a line, or
is gone, fails `drgnx-lint/pending-rows-only-shrink`: the register only shrinks, and every new `cond` file carries a
pattern. `drgnx-lint/the-registers-equal-their-constants` holds the rows equal to a snapshot constant in
`lint-test-patterns-test.el` (`drgnx-lint-patterns--pending-allowed`): a row added fails, and so does a row removed
from the register but left in the constant, so a shrink edits both and a removed row cannot come back. A row is a file
name, or `(FILE :why STRING)` for a file that cannot meet a pattern. The register being empty is the end of the
migration.

**The gate-exempt register.** `test/gate-exempt.eld` lists the tests of `gated` files that never enter
`drgnx-test-gated`: `(TEST-SYMBOL :why STRING)`, one row per test. Those against a fake hub are pure against a lying
peer and stay; the others say "not converted". The audit holds every other test of a gated file to the gate
([The audit](#the-audit-what-a-deterministic-test-really-runs)); a listed one is skipped. The register only shrinks:
`drgnx-lint/gate-exempt-rows-name-tests-in-gated-files` fails a row that names a test that is gone or not in a gated
file, and `drgnx-lint/gate-exempt-only-shrinks` holds the rows to a constant in `lint-test-patterns-test.el` that
only loses entries; `drgnx-lint/the-registers-equal-their-constants` holds the two equal, as for the pattern register.
`drgnx-test-gate-unnamed-ok` is a stopgap until the hub's agent-session tasks run on its clock:
`drgnx-lint/gate-unnamed-ok-only-where-listed` lets only the two agents-mirror test files and the Say it test file bind or set it.
`drgnx-test-gate-waiting-ok` (origins a barrier may find inside a real wait) is fenced the same way by
`drgnx-lint/gate-waiting-ok-only-where-listed`: only the gate's own test binds it; a file that keeps a job running
through a barrier on purpose is added by the owner's decision. A process
marked `:drgnx-test-peer` is one the gate never waits on for the code under test ([The delivery
gate](#the-delivery-gate)); `drgnx-lint/test-peer-only-from-fixtures` lets only the fixtures (`test/fixtures/`: the
mock LLM, a handshake child) and two test files mark one: the gate's own tests, and the hub the hub-client tests start
(`drgnx-lint-patterns--peer-allowed`).

**The rules.** `test/unit/lint-test-patterns-test.el` reads the files that name a pattern (it never loads them) with
the class lints' reader: test-defining macros are expanded and the file's own helpers are followed; a fixture macro
is a plain form.

- **handshake** (`drgnx-lint/handshake-tests-signal-through-the-fixture`): no `signal-process`, `interrupt-process`,
  `kill-process`, `quit-process`, `stop-process` or `continue-process` (the fixture signals a parked child through
  `drgnx-test-child-signal`); no `process-live-p`; no `sleep-for`, positive `sit-for` or timer as a marker; no timed
  `accept-process-output` outside `drgnx-test-wait`. A `drgnx-test-child-signal` comes after a
  `drgnx-test-child-await` in body order (an argument counts before its call, a helper where it is called); a call
  inside `should-error`, which the test expects the fixture to refuse, counts as neither.
- **gated** (`drgnx-lint/gated-tests-call-the-hub-inside-the-gate`): in a test that calls `drgnx-test-gated`, no
  `drgnx-hub-call`, `drgnx-hub-call-sync`, `drgnx-hub-connect` or `drgnx-hub-disconnect` outside its body, in the test
  or a helper it calls from there.
- **gated** (`drgnx-lint/gated-asserts-follow-deliver-all`): in the body, every `should`, `should-not` and
  `should-error` comes after a `drgnx-test-deliver-all` or `drgnx-test-hub-advance` at the same or an outer level: a
  delivery in a `let` binding or an argument counts for what follows; one inside a branch (`if`, `when`, `cond`,
  `and`, a loop, a lambda) counts only inside it. An assertion after the macro needs no delivery: the gate fails a
  body that ends with a step or a pause left, so by then the client has seen every line the schedule names, and the
  lines no step named were dropped, never delivered. A wait after the macro would let the hub's lines reach the client
  ungated, and the audit fails that.
- **orders** (`drgnx-lint/orders-tests-declare-their-kinds`): `drgnx-test-every-order` has a non-empty `:kinds`: a
  quoted list, a `list` of something, or a named constant.

#### Every order

Code whose correctness depends on the order of its inputs is split into a **pure core** (a step function: no process,
timer or clock) and a thin shell that does the I/O. `drgnx-test-every-order` (in `test/fixtures/orders-fixture.el`)
runs the core in every order its inputs can arrive in, so an ordering bug fails at write time instead of flaking later.
It is the Lisp half of the `orders` pattern and keeps the same rules and bound as the Rust helper `skuld`
([runtime.md](runtime.md#every-order-skuld)).

```elisp
(drgnx-test-every-order
 :kinds '(data eof closed)                        ; the declared kinds: every one must be produced
 :sources '((socket (data "a") (eof)) (client (data "b")))
 :edges '(((client . 0) . (socket . 1)))          ; a claim the shell keeps; its own test checks it
 :init #'my-core-new                              ; () -> STATE
 :step #'my-core-step                             ; (STATE EVENT) -> (STATE . RAISED)
 :check (lambda (state order) (my-core-wrong state order)))   ; nil, or a failure string
```

- **The inputs are a partial order:** `:sources` is `((NAME . EVENTS) …)`, each source in its own order; `:edges` is
  `(((SRC . I) . (SRC2 . J)) …)`: SRC's I-th event happens before SRC2's J-th, a SRC named or numbered. Each edge is a
  claim about the shell; the task that owns the shell tests it with peers (`drgnx-test-peer-*`).
- **Kinds:** `:kind-of` maps an event to its kind (default `car`). An event whose kind is not in `:kinds` fails, and so
  does a declared kind that no order produced, external or raised ("the author forgot the EOF" cannot pass).
- **Effects re-enter:** the RAISED events a step returns are fed, depth first, before the next external event (a
  sentinel `delete-process` runs at once, a hook a filter runs), at most `:reentry-depth` (64) deep.
- **The bound:** every order while there are at most `:exhaustive-max` (20,000; two sources of 8 events give
  C(16,8) = 12,870); above that, every order within `:delays` (2) delays of the natural one. The natural scheduler
  takes the lowest-numbered source whose next event is enabled, and a delay skips the source it would take, once. Two
  chains of 9 events have 48,620 orders, so they run the 55 within two delays. `drgnx-test-every-order-count`
  (`&key sources edges cap`) counts the orders exactly up to `cap`.
- **The result** is `(:orders N :mode exhaustive|(delay-bounded K) :kinds-seen KINDS)`. A bad order fails through
  `ert-fail` with `(:order I :of N :mode MODE :events ORDER :fed FED :message MESSAGE)`; `:check` gets the external
  order, `:fed` adds the raised events.
- **No vacuous pass:** a cycle in the edges ("the edges form a cycle"), no events ("no order to run"), an unproduced
  kind, deep re-entry ("re-entry deeper than 64") and an edge naming a missing event or source each fail with
  `(:message …)`, the same messages as `skuld`.

The helper has no process and no clock, so a test of a core is `det`. `test/unit/orders-fixture-test.el` checks it
against skuld's known answers (12,870 for 2×8, 1,680 for 3×3, 1 with the edge that puts one chain first, 63,063,000
for 4×4, binomials, the cap) and brute force over every interleaving for what an exhaustive or delay-bounded run visits
(55 for 2×9 under two delays; three sources; edges), each once.

#### The delivery gate

A test of the hub client against the real hub cannot choose when the hub's lines arrive, or in which order two
connections' lines do: the delivery gate (`test/fixtures/delivery-gate-fixture.el`) makes that the test's choice. It is
the client half of the `gated` pattern; the hub half is Ratatoskr's test clock and sequencer ([hub.md](hub.md#test-hooks)).

```elisp
(drgnx-test-with-ratatoskr root :gated t          ; the hub with its test clock and sequencer; not connected
  (drgnx-test-gated '((sub-1 :answer "subscribe")
                      (:pause "stop")
                      (sub-1 :eof)
                      (call-1 :answer "gateway/editor-token"))
    (drgnx-hub-connect)
    (drgnx-test-wait (lambda () drgnx-hub--events))          ; the waits release the schedule
    ...                                                       ; stop the hub while the token answer is held
    (drgnx-test-gate-continue "stop")
    (drgnx-test-deliver-all)                                  ; only now does the test assert
    (should-not drgnx-hub--editor)))
```

- **Connections.** Each connection `drgnx-hub--open` makes inside the body is gated and named in open order: `sub-N`
  for a subscription, `call-N` for the others. `(drgnx-test-gate-conn NAME)` is its process.
- **Lines, not chunks.** What Emacs reads is split into whole lines and held per connection; each line reaches the
  client's own filter in a call of its own. A connection's end (its sentinel) is held after its lines, and while it is
  held the connection reads as open (`process-status`), so no close is seen before the data. The client's own
  `delete-process` runs the client's sentinel at once and drops what was held; `set-process-sentinel` and
  `process-sentinel` on a gated connection reach the client's sentinel behind the gate's.
- **Gated connections hand parsed lines to the client's batch function.** The gate replaces the connection's filter
  (`set-process-filter`), which turns Nidhogg's reader off, so the gate cuts the lines itself and delivers each one as
  the reader would (`drgnx-test-gate--read`: parsed to plists and lists, a `view-model` line to
  `drgnx-view-model-line` whole, the rest as a batch of one for `drgnx-hub--client-batch`, inside the connection's
  guard). Every hub connection is framed in the client ([hub.md](hub.md#the-clients-core)); the reader's own rows are
  `hub-client-frame-test.el`, the rows of `hub-client-shell-test.el` (whose peers use `drgnx-test-peer-send`), and
  `hub-client-framed-test.el`, which runs the client against the real Ratatoskr (a subscription and a burst of calls;
  `handshake`, waiting on the hub's answers).
`NIDHOGG_WORKERS` (for example `+nidhogg-workers-treesit`) is passed into the test container, so a run can set the
switches for the whole suite.
- **The schedule** is given up front: `(CONN :answer METHOD)`, `(CONN :event NAME)`, `(CONN :line)`, `(CONN :eof)`
  and `(:pause LABEL)`. A step releases its connection's lines up to its own, in order: the gate reorders lines across
  connections, never within one. A connection's challenge and the answers to its first `ping` and its `hello` are
  released by themselves, at the first wait after they fall due, in the order the client caused them.
- **Release inside every wait.** Every `accept-process-output` inside the body, also deep inside the code under test
  (`drgnx-hub-call-sync`, `drgnx-onboard--until`), and every poll of `drgnx-test-wait`, releases what is due up to the
  next pause. A step is due once its connection is open, and an answer once its call has gone out; the gate then waits,
  for real (failing after 30 s), for its line. A timed wait with nothing to release is a zero-length look and a virtual
  advance by its timeout, so the run does not depend on how fast the hub was. Lines no step names stay held until
  `drgnx-test-deliver-all`.
- **A pause holds everything,** handshake lines included, until `(drgnx-test-gate-continue LABEL)`. A wait in the code
  under test while paused, with a line held or a call out, fails the test at once, naming the pause, the next step and
  the waiting function: it would only end at a deadline. The test's own `drgnx-test-wait` just looks, so the test can
  wait there for what it set up (`(drgnx-test-gate-held NAME)`: the held lines, then `:eof`).
- **Past the last step,** a timed wait in the code under test that would move virtual time while a call is out whose
  answer the gate holds (one no handshake rule or `(:answers …)` releases) fails the test the same way, naming the
  calls and the waiting function: the jump would take the code to its deadline, and it would take its timeout path for
  an answer the hub gave. Release that answer with a step, or `(:answers METHOD)`.
- **The body's end.** A body that ends with a step or a pause left fails the test, naming the steps: the order the
  schedule names never happened (a call never made, a misspelt method, a pause never continued).
- **Stamps.** Each line the client writes on a gated connection gets `"__seq": N`, counted across connections in the
  order written, and the hub serves them in that order. The gate waits for each new connection's challenge as it
  opens, so the hub knows a connection before any later line is stamped.
- **`(drgnx-test-deliver-all)`** sends `__test_barrier` on the gate's own connection and waits for the marker it
  writes on each open connection, so everything the hub wrote by then is held; then it releases the remaining steps
  (pauses skipped) and every held line in connection open order, and repeats while the client sent more. It returns
  the marker, or nil once no hub answers (a test that stopped the hub). A barrier answer with `unnamed` > 0 (the hub
  wrote from a task without an origin), one whose `waiting` names an origin `drgnx-test-gate-waiting-ok` does not
  list (a job's watcher still inside its wait after the barrier waited 5 s for it; a blocking call or store answer is
  waited for to its end, and one that never ends fails through `drgnx-test-gate-block-secs`: docs/develop/hub.md, "The
  sequencer and the barrier"), or a step that cannot be met fails the test.
  Assertions come after it (the
  lint `drgnx-lint/gated-asserts-follow-deliver-all`). `(drgnx-test-hub-advance MS)` moves the hub's clock
  (`__test_advance`), then delivers all; `(drgnx-test-hub-advance MS t)` only moves it, for a test that lets the hub
  end first (restart-when-idle: what the hub held is written before its connections close, and the gate holds it). A
  test of a real agent child (the agents mirror's) binds
  `drgnx-test-gate-unnamed-ok` to t: the child's turns are tasks the hub cannot name, their writes are held and
  released at the barrier like the rest, and the test waits for what the agent did as a condition (a look is a
  `drgnx-test-deliver-all` or `drgnx-test-hub-advance`), never a deadline. Every step must be met by the time a
  delivery runs, so such a test asks the hub with `drgnx-hub-call` and waits for the answer, not with `-sync`.
- **Time.** The body runs on the manual clock (entered, pending timers allowed, when none is active): client timers
  fire only when the test advances virtual time, never because real time passed while the gate waited.
- **Real I/O under virtual time.** The code under test often waits on a virtual-clock loop (`float-time` and a timed
  `accept-process-output`) for real I/O. Who answers decides the rule:
  - **A real child of this Emacs** (a curl to a provider, a version read), or a **network client** the body opened
    (url.el's connection to the mock LLM; not a server, not the gate's connections), is outside the gate's control.
    A timed wait in the code under test, with nothing to release, while such a child of the body is alive, moves no
    virtual time. It is a real look of up to 50 ms instead, so the loop asks its condition again once output came or
    a child ended. The loop's deadline is reached only when no such child is alive, so the answer counts however slow
    the machine is. A child that has ended counts as alive until Emacs has read the rest of its output: Emacs sees the
    exit at once but reads the output later, and that read takes the process out of `process-list`
    (`delete-exited-processes`). So a child that prints and exits at once is still waited on for real, and its output
    never arrives through a look that moves virtual time. No output and no end for `drgnx-test-gate-block-secs` (30 s) of real time fails the test, naming
    the children and the waiting function. A deadline never passes silently. Processes there before the body began,
    and peers the test drives (`(process-put PROC :drgnx-test-peer t)`: a hub the test starts, the mock LLM
    (`drgnx-ai-test-mock-llm`), a handshake child; a server's accepted connections inherit its mark), are never waited
    on. Their timed waits stay virtual. Only fixtures mark peers (the lint `drgnx-lint/test-peer-only-from-fixtures`).
    Which comes first, a child's output or a hub line a step releases, is real time's choice, not the schedule's:
    each real look that hands the client a child's output adds `(:child . PROCESS-NAME)` to the transcript, so a
    test (or a failure) sees where it fell. A child whose order matters announces and parks (below).
  - **The hub, and the jobs it runs**, write hub lines (`exec/start`'s answer, `exec-done`, a notice). These come
    through the schedule or `drgnx-test-deliver-all`, never through real time, and a real look never releases one.
    A job's end is written by the hub's job task, so the hub's sequencer holds it until a barrier. A step that names
    such a line (`(sub-1 :event "exec-done")`) does not block inside the code under test: once the step is due and
    its line is not there, the gate asks the hub for a barrier (at most every 0.2 s), and until the line comes each
    timed wait is a real look that moves no virtual time (`drgnx-test-gate--await`). So a product loop that polls
    for a job's end (onboarding's `drgnx-onboard--until`) goes on running its own timers and calls, but its
    deadline does not pass. The barrier writes into the gate's queues, never to the client, and the step still
    decides when the client sees the line. The step's line not there after 30 s of real time since it fell due fails
    the test. In `drgnx-test-deliver-all` such a step is waited for the same way.
  - **`(:answers t)`** (or `(:answers METHOD…)`), anywhere in the schedule, releases every answer (or those
    methods') like a handshake line: at the first wait after its call goes out, in the order the client sent them.
    Answers are written in the serving step, in `__seq` order, so this keeps the run deterministic, and the steps then
    order only the events, lines and ends. A flow that makes many calls (onboarding: `exec/start`, `exec/get`,
    `exec/log` each virtual second, `exec/stop`) uses it, plus one `(sub-1 :event "exec-done")` per job that ends
    while the code waits, in the order the jobs end. Such a test subscribes before anything starts a job, so every
    job's end reaches it (`drgnx-ai-onboard-test--subscribe`).
  - **A child whose order matters** against the hub, or against the test, announces and parks
    ([Announce and park](#announce-and-park)).

  The audit's rules are unchanged: a real look reads a gated connection into the gate's queue, never into the
  client's filter.
- `(drgnx-test-gate-transcript)` lists the deliveries so far, `(NAME . LINE)`, `(NAME . :eof)` or `(:child .
  PROCESS-NAME)` (a real look handed over a child's output), and
  `drgnx-test-gate--releasing` names the connection while the gate hands a line over. Hub chaos (`DRGNX_TEST_HUB_CHAOS`)
  leaves gated connections alone.
- **Swap.** `DRGNX_TEST_GATE_SWAP=K` hands the K-th adjacent pair of lines released together from different connections
  over the other way round, and each gated run prints `drgnx-gate-swap-pairs: N` (`drgnx-test-gate-swap-pairs` in the
  body); `bin/drgnx test --orders` runs a file for every K ([check.md](check.md#orders-bindrgnx-test---orders)).

`test/unit/delivery-gate-test.el` checks the gate against the real hub, among others that a connection's answer can be
held past another connection's end (the forget-on-disconnect order) and that one schedule gives one transcript in
twenty runs.

## Frozen tests

A test of code that a plan replaces carries `:frozen` in its `:tags` (within the first 8 lines of its form). It is left out
of every run, CI included, unless `DRGNX_TEST_FROZEN=1` (`harness/run-ert.el`). Its file stays in
`test/class-exempt.eld` for the class check. `test/frozen.eld` is the register, one row per file:
`(FILE :by "PLAN-OR-DESIGN:LINE" :since DATE :tests (NAME…) :keep (NAME…))`. `:tests` are the frozen tests; `:keep` are the
tests of the same file that stay on because they guard against data loss or a security hole (an agent's link, a remote
name, a revert); they are never tagged. `drgnx-lint/frozen-tests-are-registered` fails a `:frozen` test with no row, a row
that names a file or a test that is gone, and a `:keep` test tagged `:frozen`. A row ends when the replacing plan lands:
its tests take over, the frozen tests (or the whole file) are deleted, and the row and the file's `class-exempt.eld` row go
with them.

## Virtual time

`test/fixtures/clock-fixture.el` runs Emacs's own timer lists on a clock the test moves, so no test waits in real time
for a timer. Load it with `(load (expand-file-name "test/fixtures/clock-fixture" drgnx-dir) nil t)`.

```elisp
(drgnx-test-with-clock ()                 ; or (:allow-pending t), (:auto t)
  (run-at-time 1 1 #'tick)
  (drgnx-test-advance 3)                  ; tick ran at 1, 2 and 3
  (run-with-idle-timer 0.2 nil #'step)
  (drgnx-test-idle 2.5 :input-at 1.0))    ; one pause; you type 1 s into it
```

- **Two clocks, one API.** In a batch Emacs with `NIDHOGG_TEST_CLOCK=1` (`drgnx-test--core-p`; it also needs `/proc`,
  see below), the body runs on Nidhogg's test clock (Nidhogg `.5` on), started at entry and stopped at the end;
  `bin/drgnx test`'s unit tier sets the variable. On a system without `/proc` (macOS), where that clock cannot run, the
  clock reads and the timers' stamps are advice, as described below (`drgnx-test--advice-clock-p`). Anywhere else (a
  Linux Emacs with `NIDHOGG_TEST_CLOCK=0`, an interactive one) `drgnx-test-with-clock` refuses to start: there is no
  advice of `float-time`, `current-time`, `timer-relative-time` or `timer--activate` beside the core clock.
  What differs on Nidhogg's clock:
  - every read of the time is virtual: `time-since`, `(time-subtract nil ...)` and `format-time-string` too, and
    `(float-time nil)`. `drgnx-test-real-time` reads `/proc/uptime` then, because nothing else in Emacs stays real
    (`nidhogg-test-clock--readings` has a real monotonic clock only on a manual clock). File times stay real.
  - a timer due at the frozen time, a zero delay, is ripe for a real wait, so `(funcall drgnx-test--accept nil 0.02)`
    can run it; on the advice nothing fires in a real wait. `drgnx-test-clock-horizon` is 0, and delays are not rounded.
  - the pause is still advice (`current-idle-time`, `input-pending-p`): a batch Emacs has no idle state in C. So are
    the waits of a manual clock, because Nidhogg's manual clock keeps a wait's own timeout real and moves no time in
    it: the fixture's `sleep-for`, `sit-for` and `accept-process-output` are what move it.
  - `drgnx-test-advance` and `drgnx-test-idle` move the clock with `nidhogg-test-clock-advance`, one timer at a time
    and with the timer list out of its sight, and run the timers themselves: C's loop would never come back from a
    timer that re-arms with no delay, where the fixture stops at `drgnx-test-clock-max-runs`.
- **`:auto t`** starts the clock with AUTO: a wait, now Emacs's own, moves the clock once nothing can run, straight to
  the earliest deadline, and a wait with no deadline for a process that can never answer signals
  `nidhogg-test-clock-deadlock`. A real child
  process holds the clock while it lives. `drgnx-test-advance` and `drgnx-test-idle` work as ever. `drgnx-test-wait`
  stops at each timer to look at its PRED and fails at once when nothing can run, with the clock's state under `:clock`;
  `drgnx-test-pause` is virtual seconds. The advice layer ignores `:auto`, so a test that uses it also has to pass on
  manual waits, or `skip-unless` `drgnx-test--core-p`. Manual stays the default: about 350 `drgnx-test-advance` calls
  rely on time standing still in a wait for a process. The `core-timer*`, `core-gc*`, `core-notice*` and `core-surfaces-run`
  tests, `gc-census` and `uitest-input`, and one file of each other area, run on `:auto t` already.
- **The macro.** The body runs with `timer-list` and `timer-idle-list` bound to nil, so every timer it starts, whoever
  starts it, lands in lists of its own and the real ones are untouched. `float-time` and `current-time` without an
  argument return virtual time (with an argument they are Emacs's own); `current-idle-time` is nil outside a pause and
  the pause's length inside one; `input-pending-p` is nil, or t from `:input-at` on. Virtual time starts at the real
  time (`drgnx-test-clock-now` is the virtual seconds since entry). On the advice, a timer made at virtual *v* with
  delay *d* is due at *v* + *d* plus 10^6 s (`drgnx-test-clock-horizon`), so a real wait never finds a virtual timer
  ripe, also after an advance. `run-at-time` and `run-with-timer` stamp a delay with `timer-relative-time` from now,
  which the advice counts from the virtual clock, never a real read: however long a slow machine takes between that
  stamp and the timer's activation, the delay holds exactly. A timer stamped from the real clock some other way (an
  absolute time, `(time-add nil D)`) is moved by a `:before` advice on `timer--activate`, which takes stamp minus real
  now as the delay and rounds one of 2 ms or more to the millisecond (right while under 0.5 ms passed since the stamp).
  Before the lists are swapped, the macro advises and unadvises each primitive the advice layer advises once, on scratch lists: Emacs 31
  compiles a native advice trampoline on the first `advice-add` of a primitive, and logging that compile arms
  `undo-auto--boundary-timer`. That timer, and any like it armed during the body, is cancelled by the macro (it is
  Emacs's, not the code under test's), so it never counts as pending.
  Nesting is an error. The times a test passes (`SECS` of advance and idle, `:input-at`) are snapped the same way: a
  number within a microsecond of a whole millisecond is that exact millisecond, so `run-at-time 0.3` then
  `drgnx-test-advance 0.3` always fires (0.3 is not exact in binary). `(float-time nil)` is the real time, `(float-time)`
  virtual. A real-stamped timer with a delay over 500,000 s is not moved; idle timers are never moved (nothing runs
  them in a batch real wait; the `--ui` tier has a real command loop).
- **`drgnx-test-advance SECS`** moves virtual time forward, running each wall timer that comes due, in order, repeats
  included (a timer is run by `timer-event-handler` while still on the list: popping it first makes the handler treat
  it as cancelled).
- **`drgnx-test-idle SECS`** is one pause: every idle timer is a candidate again, as when Emacs goes idle; each runs
  once, in time order, the pause clock moving to its time (a repeating idle timer runs once per pause). A one-shot a
  timer arms at `(time-add (current-idle-time) D)` runs again while due within the pause. Wall timers due in the
  pause run too. From `:input-at` the pause ends and `input-pending-p` is t until the call returns. More than 1,000
  firings in one pause is an error (a busy loop).
- **The end.** A timer still pending when the body ends fails the test, naming the layer's timers as `(KEY OWNER KIND)`
  (`drgnx-timer-pending`, when the timer layer is loaded) and then the raw functions; `:allow-pending t` allows it.
  Then `drgnx-timer-reset` runs, when bound. The timer layer's seams (`drgnx-timer--now`, `drgnx-timer--idle-time`,
  `drgnx-timer--input-pending-p`), when defined, follow the same clock, pause and input.
- **What stays real on the advice:** `time-since`, `(time-subtract nil ...)` and `format-time-string` with no time read
  the real clock; a test of code that uses them uses real time. A test whose code names a file or a key by today's
  date holds the day instead, so the test's read and the code's never fall on two sides of midnight
  (`drgnx-watchdog-doctor-test--on-one-day` in `test/unit/watchdog-doctor-test.el`). `drgnx-test-real-time` is the real time as a float, for
  waits and reports, on both clocks. `sleep-for` and `sit-for` move virtual time by their argument and a timed
  `accept-process-output` that finds no output by its timeout (a zero-length look; a real wait only on a real child),
  each running the timers that come due, so no wait moves virtual time by how long the machine took
  ([core.md](core.md), "Testing: time, waits and processes").
- **The contract with the timer layer** ([core.md](core.md), Timers): the layer's three seams follow the virtual
  clock; a delay counts from the virtual start; one `drgnx-test-idle` call is one pause; pending layer timers are named
  and cleared at the end.

## Child-frame packages

Tests of child frames against real packages (the compositor's popups, the popup perf workloads) use posframe, corfu,
eldoc-box, company-box, which-key-posframe, transient-posframe, vertico-posframe and mini-frame, pinned in
`test/container/childframe-packages.eld`, with what they need (company, dash, vertico, frame-local): `(NAME VERSION
:repo URL :commit COMMIT :tree TREE)`, the upstream git repository, the commit the ELPA build named, and the git tree
hash of that commit. `bin/drgnx childframe-elpa DIR` (`test/container/childframe-elpa.sh`) fetches each commit into the
new directory `DIR/NAME-VERSION`; a fetched commit whose tree differs from its pin is refused and leaves `DIR` absent.
A commit never moves and no archive's bytes are involved, so nothing here goes stale. The checkouts are the
repositories' files, with `extensions/*.el` (corfu, vertico) copied beside the rest as the ELPA tarballs have them, and
without generated `-autoloads.el` or `-pkg.el`: the tests `require` the libraries.

```sh
bin/drgnx childframe-elpa /tmp/childframe-elpa
DRGNX_CHILDFRAME_ELPA=/tmp/childframe-elpa bin/drgnx test ...
```

`(drgnx-uitest-childframe-packages)` puts the pinned packages from `DRGNX_CHILDFRAME_ELPA` on `load-path` and returns
their names, or nil when the variable is unset or the directory lacks one, so tests `skip-unless` it, as the modal
tests do with `DRGNX_MODAL_ELPA`. A session inherits the variable (`drgnx-ui-keep-env`). The tests of the command
point `DRGNX_CHILDFRAME_PINS` at a pins file naming local repositories.

In a container the GUI tier has them in its image: `Containerfile.gui` runs `test/container/childframe-elpa.sh`, which
checks the twelve commits out to `/opt/childframe-elpa`. `bin/drgnx test --container --ui` points
`DRGNX_CHILDFRAME_ELPA` there (a host directory in the variable is mounted read-only instead) and sets
`DRGNX_CHILDFRAME_REQUIRED=1`, so a chrome, parity or extra row that finds the packages missing fails
(`drgnx-uitest-require-childframe-packages`) instead of skipping, narrowed run or not. A pin is bumped on purpose:
edit its line in `test/container/childframe-packages.eld` (commit and tree) and the pins' sha256 written in
`Containerfile.gui` (`drgnx-ci/the-gui-image-bakes-the-pinned-child-frame-packages` fails otherwise); the Containerfile's
hash is the image's tag, so `Test images` builds a new image.

`test/ui/childframe-chrome-test.el` holds the compositor's four popup scenarios (`drgnx-ui-chrome/…`: corfu with
popupinfo, posframe shown and hidden 100 times, eldoc-box beside corfu, a popup at the right and bottom edge). Each
skips unless Glitnir (the compositor) is active and the packages are present, so on a stock Nidhogg a run reports them
as skipped. Active, they set `child-frame-chrome` to drgnx's defaults and `glitnir-debug` to `verify`, and compare
snapshots in device pixels: inside a popup away from its corners equals the Glitnir-off picture, a corner pixel equals
the no-popup picture, 4 px outside the right edge is darker than the no-popup picture, and after the hide the popup
plus its shadow margin equals the no-popup picture.

The same file holds the rest of the design's §3.4 package matrix, as `drgnx-ui-chrome/<package>-<check>`, each at
scale 1 and 2 with the verifier on:

- posframe: move, border colour following the `child-frame-border` face, reuse after hide, `delete-frame` mid-show,
  and the resize row (`posframe-resize-draw-count`: GTK's draws of the root per
  `set-frame-size-and-position-pixelwise`, the number that decides whether MP-23 is built);
- which-key-posframe and transient-posframe (centred), and the which-key and transient defaults (pixels equal Glitnir
  off's);
- corfu: typing 200 characters, first and last row highlighted under the corners, popupinfo's z order, the right
  edge, click and wheel;
- eldoc-box: at point, top right, scrolling under it, theme switch; company-box: candidates and documentation, scroll,
  delete while visible;
- vertico-posframe and mini-frame: typing and the cursor blinking under the corners; `display-buffer-in-child-frame`;
- generic: geometry parity right after each call, focus, parent resize and fullscreen, and a decorated or `alpha`
  child frame equal to Glitnir off.

A cut corner is a pixel that is not the popup's square corner and not lighter than the picture beneath (the popup's
own shadow may darken it). The child-frame packages' dependencies (company, dash, frame-local, vertico) come from the
same `DRGNX_CHILDFRAME_ELPA` directory. Two rows are not green on Task 34's build: `generic-decorated-child-is-off-pixels`
(Glitnir does not look at `undecorated`, so a "decorated" child still gets chrome) and the skipped
`company-box-delete-while-visible` (pgtk crashes in `pgtk_clear_frame_selections` when company-box kills the buffer
of a deleted frame). `DRGNX_UI_TEST_TIMEOUT` must be raised for a whole run (the matrix takes about 15 minutes at one
scale).

Besides the chrome probes, each shown-popup check compares everything outside the popups and their shadow margin with
the Glitnir-off picture. The chrome checks fail on a build without Glitnir's chrome; the geometry, focus and
off-pixel checks hold on any build.

`test/ui/childframe-extra-test.el` holds the design's §10.3 additions, with the matrix's helpers. Some need a session
of their own kind and skip in any other, so the file runs once per kind (`DRGNX_TEST_SELECTOR` narrowed to the test):

| Test | Session |
|---|---|
| `fractional-1-5`: the core rows (the four scenarios above) at 1.5, with the root's scale checked as GTK 3 shows it | `DRGNX_UI_SCALE=1.5` (e.g. `DRGNX_UI_SIZE=2880x1800`) |
| `fractional-1-25-u1` … `-u5`: the core rows at the 125 % setups | `DRGNX_UI_SCALE=1.25` and `DRGNX_UI_SIZE` 2560x1440, 1920x1080, 2560x1600, 2880x1800, 3840x2160 |
| `kwin-core-rows`: the core rows under KWin | `--compositor kwin` (the window managers' image), scales 1 and 2 |
| `nested-make-frame-visible`, `focus-taking-child` (vertico-posframe, mini-frame), `ime-preedit-in-child`, `shadow-beside-scroll-bars-and-tool-bar`, `xwidget-under-popup` (skipped: Nidhogg builds no xwidgets yet) | any mutter session; run at scales 1 and 2 |

The IME test types through mutter's RemoteDesktop service (`NotifyKeyboardKeysym` on the session bus), so the keys go
through GTK's input method like a keyboard's. Mutter's built-in keymap is "us", which has no dead keys, so the composed
sequence is `gtk-im-context-simple`'s own: Control+Shift+U, `e9`, Space gives "é", with the preedit shown in
mini-frame's child frame meanwhile (pgtk passes key presses, not releases, to the input method, so the modifiers stay
held until the Space).

## Modal tests

Loading evil cannot be undone in a process (its hooks and advice stay), and ERT runs tests by name, so the tests that
load evil live in `test/unit/isolated/*.el` — no `-test.el` suffix, so the main run skips them — and run in a fresh
batch Emacs: `modal-isolated-test.el` has one test per file (`drgnx-evil/own-process`,
`drgnx-modal-fixture/own-process`) that starts the runner on it (`drgnx-test-run-isolated`, above; memory-capped,
the child's output in the failure). To run one file directly: `bin/drgnx`'s runner command with the file as the
argument and `DRGNX_TEST_SELECTOR='"^drgnx-evil/"'`.

The tests of modal editing run against the real evil. They load it from a package directory named by
`DRGNX_MODAL_ELPA` (`test/fixtures/modal-elpa.el`): evil, goto-chg and evil-collection (and annalist, for an
evil-collection that needs it) as the directories `drgnx sync` makes. The fixture only reads that directory.
`drgnx-modal-test-with-evil` puts those packages on `load-path` for its body; without the variable (or with a
directory lacking one of them) the test is skipped with the message "evil is not available: set DRGNX_MODAL_ELPA to a
package directory with evil, goto-chg and evil-collection", so a checkout without evil still passes.

To get exactly the pinned packages without `drgnx sync`, run `test/container/modal-elpa.sh DIR` in a container: it
downloads evil, goto-chg, evil-collection and kkp from MELPA and vertico, compat and orderless from GNU ELPA, checks each tarball's sha256 against `etc/drgnx.lock.eld`
and unpacks them into DIR. Pass DIR as both `DRGNX_MODAL_ELPA` and `DRGNX_USER_ELPA` (the real-kkp tests read the
latter). Or build the directory yourself, once, in temporary directories (never your own configuration):

```sh
S=$(mktemp -d); mkdir -p $S/config $S/data $S/state $S/cache
echo '(:packages (evil evil-collection))' > $S/config/packages.eld
DRGNX_CONFIG_DIR=$S/config DRGNX_DATA_DIR=$S/data XDG_STATE_HOME=$S/state XDG_CACHE_HOME=$S/cache \
  systemd-run --user --scope -q -p MemoryMax=3G -p MemorySwapMax=0 bin/drgnx sync
ln -sfn "$S/data/elpa" "$S/modal-elpa"
DRGNX_MODAL_ELPA="$S/modal-elpa" bin/drgnx test
```

The first sync installs the known-good lock (every locked package), so it takes a few minutes and about 1 GB of
disk; the versions are the ones in `etc/drgnx.lock.eld`. `bin/drgnx test --container` passes it on: the directory is mounted read-only at `/modal-elpa` and
`DRGNX_MODAL_ELPA=/modal-elpa` is set inside. In a container you run by hand, do the same
(`-v …/data/elpa:/elpa:ro -e DRGNX_MODAL_ELPA=/elpa`).

The success list of Vim keys runs end to end in the live tier (`bin/drgnx test --ui`, second half), not in the GUI
tier's shared minimal session: evil and drgnx's startup cannot be undone in one Emacs, and later GUI tests would run
under them. `test/live/drgnx-modal-ui-test.el` (`drgnx-ui-modal/…`: editing, the leader, panels, the state indicator
and cursor, inputs, the mixed stack) and `test/live/drgnx-modal-daemon-test.el` (`drgnx-live-modal/…`: `:q`, `ZZ`,
`:qa` in a daemon that keeps running) each start a session of config `drgnx` per test. `test/fixtures/modal-session.el`
loads evil there from `DRGNX_MODAL_ELPA` (a session inherits it), starts the engine with `drgnx-modal-engine-start-now`,
applies the key stack, and presses keys through the harness queue (`drgnx-ui-measure`, one event per 40 ms tick); each
test prints a line summing its jank reports. A test whose views need the hub (the Explorer's rows, the terminal) says
`:hub t`: the session starts the test's Ratatoskr (`DRGNX_RATATOSKR_BIN`, with `drgnx-term` built beside it) as an
install does and subscribes; without the binary the test skips, or fails where the hub is required
(`DRGNX_TEST_HUB_REQUIRED=1`). Screenshots (`modal-normal.png`, `modal-visual-line.png`,
`modal-explorer.png`, `modal-explorer-leader.png`) go to `$DRGNX_TEST_SHOTS` when set — the UI evidence of a run —
else to the run's temp directory. To run only these: `DRGNX_TEST_SELECTOR='"^drgnx-\\(ui\\|live\\)-modal/"'` with
`bin/drgnx test --ui` (the GUI half still runs all of `test/ui`).

A live test that compares pictures of the windows waits first for the start page (`drgnx-ui-wait-start-page`): it comes
from a 1 s idle timer after the session is ready, so an earlier picture has `*scratch*` where a later one has the page.
`test/live/drgnx-popup-test.el` also fails when a measured step did not settle (the report's `:settled`).
A failure's condition is printed as text, never as raw bytes (`drgnx-run-ert--printable`: control characters and bytes
as `\xNN`), so `grep` never calls a log binary.
