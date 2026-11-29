# bin/drgnx check

> **Retired (the Emacs framework).** `bin/drgnx check` and its tiers are gone. The checks are
> `tooling/drgnx-check.sh <worktree> STAGE...` (`fmt`, `clippy`, `build`, `nextest`, `conformance`, ...) and
> `tooling/drgnx-green.sh`, described in `AGENTS.md`. The page stays only until its remaining parts are moved or deleted.

Build, then every test tier, in one command — in parallel wherever that is safe — with one summary at the end.

```sh
bin/drgnx check                # everything
bin/drgnx check --no-perf      # skip the perf tier (the slowest, and it needs a quiet machine)
bin/drgnx check --no-gui       # build and the unit suite only
bin/drgnx check --jobs 6 --shards 4
bin/drgnx check --leaks        # the unit shards with the leak census on (see below)
```

It runs in phases:

1. **Build.** An error stops everything.
2. **In parallel:**
   - the unit suite in `--shards` shards (4), each running its test files one after another, every file in an
     Emacs of its own (as `bin/drgnx test` does — see [harness.md](harness.md#one-emacs-per-test-file)), with one
     merged summary per shard;
   - the test/ui session;
   - the terminal tier (`bin/drgnx test --tty`: Emacs sessions in private tmux servers, every file in an Emacs of its
     own), when tmux is installed; not with `--no-gui`;
   - the live tests in shards, each in the unit suite's sandbox (`drgnx-run-ert-batch`: a temp HOME and drgnx dirs,
     a dead session bus, no display, the provider keys unset), its files in one Emacs. The sessions they start run
     detached (no systemd user manager answers there), and `test/live/jobs-systemd-test.el` skips. With a user manager, check
     starts each shard in a `systemd-run --user --scope` (`MemoryMax=4G`, no swap), so those sessions share its cgroup cap. A live test that
     needs the user's ELPA reads it from `DRGNX_USER_ELPA` (named before HOME is swapped), never from `~`. Every shard's
     C environment (the dead bus, no display) comes from `drgnx-test-env-outer` (`docs/develop/harness.md`, "One test
     environment"); `bin/drgnx test --ui` runs its live half the same way, in a child Emacs, never in its own process.

   GUI jobs (each starts headless Emacs sessions; the terminal tier counts as one) run no more at a time than free memory allows: 1 GiB each beyond
   1.5 GiB kept free, at least one, at most four.
3. **The unit tests tagged `:timing`, alone.** They assert how long something takes (`:tags '(:timing)` on the
   `ert-deftest`); `bin/drgnx test` still runs them with the rest. This job keeps one Emacs for every file
   (`DRGNX_TEST_ONE_PROCESS=1`): its 16 tests would cost less than an Emacs for each of the ~140 files.
4. **The scenario tier, alone.** Its scenarios hold frame budgets; a frame from the daemon in under 500 ms failed
   at 514 ms next to the parallel phase.
5. **The bench, alone.**
6. **Perf, alone.** It gates allocation, CPU and rows per command, which a busy machine does not move
   ([perf.md](perf.md)); wall clock is reported with a calibration. Exit 0 or 1, like every job.

Every job runs with SIGPIPE ignored (`trap '' PIPE`), as `bin/drgnx test` and the hub do: a hub served inside a
test Emacs that does not ignore it is killed (exit 141) by a write to a client that left. A test that needs it
skips where it is not ignored (`drgnx-hub-test--sigpipe-ignored-p`). At most `--jobs` (8) jobs run at once; a value that is not a whole number above 0 is refused (exit 2). Each job writes
its log to `~/.local/state/drgnx/check/<time>/<job>.log`. Its stdin is empty, so a stray prompt reads end-of-file
instead of waiting.

**Ending early.** A job that overruns its time limit, or every running job when the run itself is interrupted
(SIGTERM, or C-c in a terminal), gets TERM on its whole process group. It then has 25 s (`drgnx-check-grace`) to clean up before KILL: a session's stop takes 18 s at the very most.
Jobs run with `DRGNX_UI_STOP_ON_EXIT=1`, and so do the `bin/drgnx test --ui/--scenario/--bench/--perf` tiers: a
test process ended that way stops the harness sessions it started on its way out. A session whose Emacs is slow to
exit is finished by systemd. `bin/drgnx ui start` sessions are meant to outlive the command and are never stopped
like this.

The summary lists every job — ok, FAILED (exit N), TIMED OUT or skipped — with its time and log, then
the wall time against the time the same jobs take one after another. The exit status is 0 only when all passed.

Shards are balanced by how long each test file took last time (`check/durations/<8 hex of the checkout's path>.eld`, one per checkout, kept
from the shards' per-file times, each including its Emacs's start; the old shared `check/durations.eld` is read as a
fallback until a checkout has its own, and never written). Sessions started at the same moment never share a name:
- within one state root, a name is claimed by creating its run directory;
- across roots, a unit name another session holds (systemd: "already loaded", "has a fragment file" or "already exists") is passed over for the next one.

The `ui` job runs with `DRGNX_UI_TEST_TIMEOUT=300` (the session test's own default is 110 s): next to the parallel
shards a session boots slower, and the test's own settle waits are not cut short by the shorter limit.

Tests that run in parallel must not depend on machine-wide state another test may share:
- A check of "no process like this one is left" uses a marker only this test's process has, such as a random sleep
  length.
- A test of name choice stubs `drgnx-ui-unit-active-p`, because real units belong to the live shards running
  alongside.

## Pass records

The hub's equal of `tooling/drgnx-cache-lib.sh` ("the same test never runs twice on the same code") for any toolchain,
in `forseti::passkey` (pure: keys, plans, which units a run may record) and `ratatoskr::runners::records` (the store,
`pass_records` in `runtime.db`, migration 17). A stage with `split = "units"` has one record per unit; the user-facing
rules are in `docs/guide/job-packs.md`, "Pass records".

- `unit_keys` hashes the stage, its options, the platform, the resolved entry's hash, the stage's global files, and the
  files of a unit and its dependency closure. The order of the file listing never matters.
- `plan` says what a stage does about its records: `Off` (no keys: everything runs, nothing is recorded), `Cached`, or
  `Run { select, record }`. A filtered stage never skips and never records; `--fresh` runs everything and records.
- `recordable` turns a finished run into records: a pass records every unit asked for; a red run records only the units
  whose rows all passed (`unit_rows` groups rows by the text before `::`).
- `Records::put` refuses a record from a machine that is not the user's own; `lookup` counts a hit; `prune` drops what
  was unused for `PRUNE_DAYS`. The queue's `record_units` records only for a `Pass` or `Red` verdict (never a timeout,
  an out-of-memory kill, a crash, an eviction or an infra stop: their rows are half written) and returns at once when
  any row of the merged result names a machine that is not `mine` (an earlier attempt on a shared runner).
- The key's platform text is `toolchain|env stamp|artifact keys`, and `UnitCache::with_arch` adds the runner's
  architecture where the hub keys a runner's listing (`units_listed`); `jobs green` keys for the hub's own
  architecture. A gate's `UnitCache.max_age` is the smaller of the stage's `record-max-age` and the gate's `max-age`, so
  a gate's check never skips on a record green would refuse.
- `UnitCache::whole_key` (a stage with `key-paths` only) keys the stage as one unit over every input; `recordable`
  adds the record `.` at that key when a passing run recorded every unit, and `gate_keys` is what green asks for.
- `ratatoskr jobs green` (`runners::green`) asks the records about the project file's `[gate]`; the gate is read from the
  base commit like a gate's pack.

**Listing the units (the runner lists, the hub keys).** The hub plans and submits a stage as before, with the stage's
`[units]` command in its pack entry (`runners::unitcache::UnitCache`, in `PackJob.units`) and the frozen tree's file
listing (kept in memory only). Before `start` the hub sends `units-ask` with that command (empty for a stage that lists
no units: its one unit is the project). The runner runs it in the stage's own container, at the start of the job, and
answers `units` with its output (or an `err`). The listing is always the generic `lines` format, `NAME DIR DEP…` a line:
no reader is named after a tool, and a project's file writes its listing as a `lines` command. The hub reads it, keys
every unit (`forseti::passkey`), looks up the records of `mine` machines in one pass, and answers `units-plan`: the
command to run in place of the job's own (the units without a record, rendered through the stage's selector dialect), or
`skip` when every unit has a record (nothing runs and the attempt passes without `min-ran`), or nothing when the cache is
off for the job (the listing or the keying failed, or the stage was filtered): the runner runs the job whole and
nothing is recorded. A requeued attempt's remaining-rows command (`Suite::expand` of the rows still to run) is replaced
by the unit plan's: the plan, not the row list, says what runs. At the job's end the passed units are recorded (`unit_rows`, `recordable`); the unit list is kept
with the tree's key (`pass_units`), and `jobs green` keys the gate's stages from it. A tree no run listed has no unit
list, so `jobs green` answers "no answer: run the check" (exit 2), never green. Jobs the hub runs in process (the local
runner) run whole, with no records.

## Lints on the source

Some rules are kept by unit tests that read the source (`test/unit/lint-buffers-timers-test.el`): an internal
` *…*` buffer is made with `inhibit-buffer-hooks`; the workbench starts no wall-clock timer on a follow path; and
timers go through the layer.

**Timers go through the layer** (`drgnx-lint/timers-go-through-the-layer`). For every `.el` under `core/` (except the layer, `core/drgnx-timer.el`), `modules/` and
`wb/`, `(drgnx-lint-timers--violations FILE)` lists `(LINE . FORM)` for each lambda, closure or `apply-partially` as
the function of a timer start, and each raw `run-at-time`, `run-with-timer`, `run-with-idle-timer`, `timer-set-time`
or `timer-set-idle-time` unless its delay is the literal `0` and its repeat nil or absent. The number of violations
must equal the file's entry in `drgnx-lint-timers--not-yet` (`(FILE COUNT)`, 0 when absent):

- more: "above: a new raw timer, use `drgnx-timer-*`";
- fewer: "below: lower the count in `drgnx-lint-timers--not-yet`".

The counts can only fall: a batch that migrates a site lowers its file's count in the same commit, and the list ends
empty. A branch merged later that adds raw timers adds its files' counts in its merge commit. The rule itself is in
[core.md](core.md#timers).

**Process callbacks run inside the guard** (`test/unit/lint-guard-test.el`). For every `.el` under `core/`, `wb/` and
`modules/`, read with the Lisp reader, a site is a `make-process`, `make-network-process`, `make-pipe-process` or
`make-serial-process` form with a `:filter` or `:sentinel` value, or a `set-process-filter` or `set-process-sentinel`
call, whose callback is not `(drgnx-guard-wrap …)`, `nil`, `#'ignore` or `#'internal-default-process-sentinel`
(`drgnx-proc-start` wraps its own). Each site is `(FILE CALL DEFUN)`, DEFUN the definition holding it.

- `drgnx-lint/process-callbacks-are-guarded`: a site with no row in `test/lint-guard-allowed.eld` fails, naming the
  file, the definition and the call ("wrap it: `(drgnx-guard-wrap #'FN "LABEL")`", [core.md](core.md#no-prompts-in-automatic-paths-drgnx-guardel)).
- `drgnx-lint/no-stale-guard-allowlist-entries`: a row with no site left (or more rows than sites), or a malformed
  row, fails.
- `drgnx-lint/the-guard-lint-sees-each-form`: the scanner on a scratch checkout, one string per form.

**Views subscribe on the events connection** (`drgnx-lint/views-subscribe-on-the-events-connection`,
`test/unit/lint-view-connection-test.el`). The hub sends a view's env, model and rows to the connection that asked, and
the editor's env goes out on its subscribed connection (`drgnx-hub--events`), not the call connection
(`drgnx-hub-call`). The lint fails on a `drgnx-hub-call` whose method is a literal `.../subscribe` or `view/...` in
`core/`, `wb/` or `modules/` (one allowed row: who is here's old path); use `drgnx-work-client--call` or
`drgnx-hub--call-on drgnx-hub--events`. The view tests' mock hub records the connection a call took, so a subscription
on the wrong one fails there too.

**Automatic-path messages are notices** (`drgnx-lint/echo-messages-only-fall`, `test/unit/lint-echo-test.el`). For
every `.el` under `core/` and `wb/` it counts the text `(message "drgnx` against `drgnx-lint-echo--counts`, one count
per file, each with its reason (a command's reply, a process with no notice model, the recorder's last resort). A file
with more than its count fails ("post a notice (`drgnx-notify`) instead"); a file with fewer fails too, so the table
is lowered in the change that converts a site and can only fall. Notices: [core.md](core.md#notices-drgnx-noticeel).

A row is `(:file F :form CALL :near DEFUN :why WHY :until TASK)`, one per site (two sites of one call in one
definition are two equal rows). TASK is `"runner"` (the hub-protocol sweep moves the site to
`drgnx-proc-start`); the modules have no rows left, core and `wb` only the runner's. The list only shrinks: the change that wraps a site deletes its row in the same commit; a branch
merged later that adds a site adds its row in its merge commit.

## Skips are listed, and some must not happen

A run prints `Skipped (N):` with each skipped test and its reason, and its JSON summary holds them as `:skipped`, a
vector of `(:name N :reason R)` (the reason is the `ert-skip` message; the files' summaries are merged). A test that
skips is not a pass nobody sees.

- **`DRGNX_TEST_NO_TIMING=1`** leaves out the tests tagged `:timing` (they assert wall-clock bounds: a hung child
  given up on, a lock waited for, a cost in milliseconds) and lists them as skipped, reason `wall clock: not run in
  CI` (a selector naming a test no file defines lists none, and the run fails with "matched 0 tests"). A shared
  runner is not a place to judge them; `bin/drgnx check` runs them alone (job 3 above). The tests that
  bound a child or a lock *outside* drgnx (a real hung `git`, a lock held by another process) keep a generous wall
  bound and carry the tag; a give-up that is a `drgnx-timer-*` timer is tested on virtual time instead
  (`drgnx-test-with-clock`) and needs no tag.
- **`test/no-skip.eld`**, `((PLATFORM NAME…)…)` with PLATFORM a `system-type` (`gnu/linux`, `darwin`), lists tests that
  must run on that platform because the CI image installs what they need. In a run **without a selector**, or one that
  selects a class alone (`(tag :det)`, `(tag :cond)`, `(tag :timing)`: the pre-flight's runs), a listed test that
  skipped fails the run: `NAME must run on PLATFORM but skipped: REASON`. With any other selector it is ignored (a
  narrow run may not have the tool). `DRGNX_TEST_NO_SKIP=FILE` names another list (the runner's own tests).
- **`DRGNX_NIDHOGG_STRICT=1`**: a test that needs a Nidhogg primitive calls `(drgnx-test-require-nidhogg PRESENT
  WHAT)` (`harness/run-ert.el`) instead of `skip-unless`. Without the primitive it skips; under
  `DRGNX_NIDHOGG_STRICT=1` it fails, `DRGNX_NIDHOGG_STRICT=1: this Emacs has no WHAT`. Set it for runs on Nidhogg's
  integration line, where a skip would hide a stale build; `bin/drgnx test --container` passes it into the container.
  The runner adds one rule for Sjá: under `DRGNX_NIDHOGG_STRICT=1`, in an Emacs with no Sjá (`nidhogg-view--call` and
  `nidhogg-views`), a test that skipped with a reason naming a Sjá primitive (`nidhogg-view-…`, such as
  `skip-unless (fboundp 'nidhogg-view-rows)`) fails the run: `DRGNX_NIDHOGG_STRICT=1: skipped for Sjá, which this
  Emacs has not: REASON`. In an Emacs with Sjá such a skip had another reason (no display) and stays a skip.
- **`DRGNX_TEST_STRICT_FACES=1`**: a hub row that names a face which is no face and is not in `etc/ui/faces.eld`
  (a stale name; a known face of a module that is off is not one) is counted by `drgnx-view-patch--face` in
  `drgnx-view-unknown-faces`. A test file whose Emacs ends with any counted is an unexpected result, `file NAME:
  unknown faces: A (n), B (m)`; GUI sessions run the same runner, so a GUI row's file fails the same way. Outside a
  test run nothing is counted. The check runner's strict runs set it; `bin/drgnx test --container` passes it in.

## A flake is a result (`DRGNX_TEST_RERUN`)

With `DRGNX_TEST_RERUN=1` (CI sets it), a test file with an unexpected result runs once more in a fresh Emacs, the whole
file so that order effects stay. A test that failed first and passed on the rerun is **flaky**: the summary's `:flaky`
holds `(:name N :file F :condition C)`, the run prints `Flaky (N):`, and the run **fails** unless `test/flaky.eld` lists
the test. A test red on both runs is an ordinary failure (the rerun does not hide it); the rerun's result is the
file's.

`test/flaky.eld` entries are `(NAME :reason STRING :stress STRING)`: the cause, and the stress run
(`bin/drgnx test --stress`: the command and its result) that the commit adding the entry quotes. A listed flake
prints `flaky (listed: REASON)` and passes. `drgnx-lint/flaky-entries-have-a-reason-and-a-stress-run` checks every
entry; a flake without a cause is fixed, not listed. A `det` test's flake fails the run whatever the list says, and so
does a whole-file flake (`file NAME`: its Emacs hung or died) of a file that holds a `det` test, by its class line or
a test's own `:det` tag: that test may be what hung. `DRGNX_TEST_FLAKY=FILE` names another list (the runner's own tests).

**The list is read-only.** It takes no new rows and only empties: `drgnx-lint/flaky-list-takes-no-new-rows` holds its
entries to a constant in `test/unit/lint-test.el` (today empty). A gating test that fails on its rerun is not
listed; it moves to a pattern in which it cannot observe an order it did not choose (`orders`, `gated` or `handshake`,
`docs/develop/harness.md`, "Test patterns").

## Stress (`bin/drgnx test --stress N [--load K]`)

`DRGNX_TEST_SELECTOR='"^drgnx-ai-embed/"' bin/drgnx test --stress 20 --load 8` runs the selected tests 20 times, each run
a plain unit run (a fresh Emacs for each file, as CI runs it; the rerun is off, so a flake shows), while 8 busy loops
(`sh -c 'while :; do :; done'`) take the CPUs. The loops are killed with the command, on every exit, by their exact pids.
It takes the heavy lease and needs `DRGNX_TEST_SELECTOR` (without one it exits 2: `--stress needs DRGNX_TEST_SELECTOR`).

It prints `stress: 20 runs at load 8: 19 passed, 1 failed` and, for each test that failed, how often. The summary gains
`:stress (:runs N :load K :failures [(:name N :count C)…])`. Exit 0 only when every run passed. With `--ui`, `--tty` or
`--scenario` each repeat is one session of that tier and the failed tests are counted from its `FAILED` lines.

A flake row in `DEFERRED.md` closes only with a stress run (the command and its result, quoted in the fixing commit
and in a `test/flaky.eld` entry if it stays) or with a named cause.

## The leak census (`--leaks`)


`bin/drgnx test --leaks` (and `bin/drgnx check --leaks`, for the unit shards and the timing job) turns on a census of
what the tests leave behind: `DRGNX_TEST_LEAKS=1`, read by the runner (`harness/run-ert.el`), which every per-file Emacs
and every shard inherits. It combines with `--one-process`. It is **report only**: the exit status is the tests'.

- **Around every test** the runner reads the cheap fingerprint (`drgnx-modules-fingerprint`: timers, processes,
  buffers, `features`, the hooks drgnx touches, `global-mode-string`, the alists a mode writes into, drgnx's
  registries; [harness.md](harness.md#the-fingerprint)) before and after; every difference is a leak of that test.
- **Around every test file** it reads the full fingerprint, which adds every hook variable (a bound symbol named
  `…-hook` or `…-functions`; never a keyword such as `:after-hook`, bound to itself) and every advised function
  (about 10 ms), and compares the file's start with its end. What a test was already named for is not said twice. An
  advice or a hook outside the listed ones shows only here, so its line names the file, not the test (`(file)`).
- A **timer a test left pending is cancelled** after it (and reported), so it cannot fire inside the next test; a
  layer timer ([core.md](core.md#timers)) is cancelled by its key and reported by it, so the layer forgets it too
  (`drgnx-run-ert/layer-timers-are-reset-after-a-test`). `ert-kill-all-test-buffers` runs after each file.
- Each leak's **source** is the file that defined the function, advice or timer function (`symbol-file`), or that
  provided the feature; inside the checkout it is relative to it.

The runner prints the leaks at the end and puts them in the results JSON as `:leaks`, a vector of
`(:test :file :what :source)`; the per-file summaries are merged (see [harness.md](harness.md#one-emacs-per-test-file))
and `check --leaks` merges the shards' (each leak once) and prints the same block after its summary.

```
Leaks (2)
  drgnx-browser/opens  browser-test.el  hook window-buffer-change-functions +drgnx-browser--fill  [modules/tools/drgnx-browser.el]
  (file)  layouts-test.el  advice ignore +drgnx-layouts--probe  [modules/ui/drgnx-layouts.el]
```

A line reads: the test (`(file)` for the per-file scan), the test file, what changed (`+` appeared, `-` gone; the kind
first: `hook`, `timer`, `advice`, `feature`, `buffer`, `process`, `registry`, `auto-mode`, …), and in brackets the file
that defined it. No brackets: it could not be told (a lambda). A hook function that stays on a global hook is the
cheapest to find: its brackets name the module that forgot to remove it, its test names the test that set it up.

**The allowlist** `test/leaks-allowed.eld` holds what is not a leak: Emacs's own timers and hooks, and deliberate
fixtures. Each entry is `(:what REGEXP :source REGEXP :why STRING)`: a leak whose line matches `:what` and whose source
matches `:source` (leave `:source` out for any) is not reported. Always say why. `DRGNX_TEST_LEAKS_ALLOWED` names
another file (the runner's own tests use it). State the harness keeps across a file's tests is not allowlisted: it
goes on `drgnx-run-ert-file-end-hook`, which runs before the per-file scan (the GUI harness closes its virtual pointer
there). An error while the census reads a fingerprint is a line of the report (`census error: …`), never an error of the run.

With the census off (the default) the runner loads nothing, advises nothing, and the summary has no `:leaks`.

## The order of the tests (`--shuffle`, `--find-polluter`)

A test that passes only after another one — it relies on a hook, a variable or a feature the other left — is a leak
that the census can name only when it also shows in the fingerprint. Two flags of `bin/drgnx test` find the rest.

```sh
bin/drgnx test --shuffle             # a random order, from a seed made for this run
bin/drgnx test --shuffle=4711        # the same order again
bin/drgnx test --find-polluter drgnx-foo/fails-sometimes [FILE…]
```

**`--shuffle[=SEED]`** (`DRGNX_TEST_SHUFFLE=SEED`) runs each file's selected tests in a random order the seed fixes.
SEED is a word of letters, digits, `.`, `_` and `-`; without one the command makes a number. The runner prints the
seed when it starts and again after a failure (`drgnx: shuffle seed 4711 (the same order again: …)`), and writes it to
the results JSON as `:seed` (a string; only a shuffled run has it). The order of one file comes from the seed and the
file's base name, so it is the same whether the file runs in its own Emacs (the default) or with the others
(`--one-process`); the files themselves keep their (name) order. The shuffle has a small generator of its own (not Emacs's
`random`, whose sequences differ by C library, OS and Emacs version; the global `random` state is not touched), so a seed
gives the same order on any machine for the same test names; a test added or renamed changes the orders. It combines with `--leaks`, `--one-process` and a name selector.
Technically the runner turns the selected tests into a `(member …)` selector — ERT keeps the order of that.

**A name selector and the prefilter.** `DRGNX_TEST_SELECTOR='"^drgnx-foo/"'` (a Lisp string: an Emacs regexp, so `\|`
for alternation, never `|`) starts an Emacs only for the test files that can hold a matching test. The runner reads each
file's top-level forms, and the first argument of every form whose head ends in `deftest` (`ert-deftest`, a file's own
`…--deftest` macro) is a test name; a file with a computed name is always kept. So a test must be defined by such a
form with its full name spelt out: a macro that builds the name, or a `dolist` around `ert-deftest`, hides the test from
a name selector. A full run (no selector) fails on each test its file's index lacks (`unindexed test NAME in FILE: the
selector prefilter cannot see it`), and a string selector that matches no test fails the run (`DRGNX_TEST_SELECTOR … matched 0 tests`).
So does a bare symbol (ERT's selector for one test) that no loaded file defines: the run selects nothing and writes
its summary, where ERT alone signals `ert-test-unbound` and a GUI session would wait out its limit.
A tag selector, `(tag :timing)`, keeps the files whose plain `ert-deftest` forms name the tag in a quoted `:tags`
list, and every file that may hold it otherwise (its own `…--deftest` macro, an `ert-deftest` inside another form, a
computed `:tags`); any other selector keeps every file.

**`--find-polluter TEST [FILE…]`** answers "which test before TEST makes it fail?". TEST is a test name; FILEs are test
files or directories (none: the file under `test/unit` that defines TEST). The tests before TEST are those a one-Emacs
run of the files would run first — name order, or the shuffled order when `--shuffle=SEED` comes first. It runs, each
time in a fresh Emacs with the runner's sandbox (one process, no census), the tests before TEST and then TEST:

1. TEST alone. If it fails, it prints `TEST fails alone` and stops: nothing before it matters.
2. TEST after all the tests before it. If it passes, `TEST passes after all N tests before it`, exit 1: this order does not
   break it (try `--shuffle`, or name more FILEs, since a polluter in another file is only seen when that file is loaded).
3. Otherwise it halves the list — first half, then TEST; the half that makes TEST fail is kept, else the other — until one
   test is left, and prints `likely polluter (unconfirmed): NAME` with the files it loaded and a command that checks the pair
   (`DRGNX_TEST_SELECTOR='(member NAME TEST)' bin/drgnx test --one-process`: that loads the default `test/unit` suite, so
   it needs NAME and TEST there).

That is at most ⌈log₂ N⌉ + 2 runs for N tests before TEST (listing the tests first is one more Emacs that runs none).
It assumes one polluter: two tests that must both run before TEST are not told apart, and the second half is not
re-run to confirm, so the answer is a lead, not a finding (a flaky TEST misleads it too): check the pair as printed. Exit status: 0 when it names a polluter or TEST fails alone, 1 when
TEST passes after all of them, 2 when it cannot run (no such test or FILE — it says so and prints the usage —, an Emacs that timed out; `DRGNX_TEST_FILE_TIMEOUT`
applies to each run). `--find-polluter` takes the rest of the command line, so flags go before it.

The runner's own side: `DRGNX_TEST_ORDER_IN=FILE` (the names to run, one a line, in that order — a whole suite's
names would not fit in the environment) and `DRGNX_TEST_ORDER_OUT=FILE` (write the names in run order, run none) are
what the bisect's Emacsen are given; they are not for people (the runner reads them first and removes them from the
environment of the tests, so a runner a test starts is a normal one).

## Orders (`bin/drgnx test --orders`)

A test in the delivery gate (`docs/develop/harness.md`, "The delivery gate") fixes the order of the hub's lines for
each connection, and across connections the order its schedule gives. `--orders` asks whether the test also holds when
two lines released one after the other, from different connections, arrive the other way round.

```sh
bin/drgnx test --orders [--container]                       # every gated file
bin/drgnx test --orders --only test/unit/delivery-gate-test.el
DRGNX_TEST_GATE_SWAP=3 DRGNX_TEST_ONLY=test/unit/delivery-gate-test.el bin/drgnx test   # one K again
```

A gated file is one whose `;; test-pattern:` line (an exact line within the first 15) names `gated`. For each such
file the command runs the file once with `DRGNX_TEST_GATE_SWAP=0`; each `drgnx-test-gated` run then prints
`drgnx-gate-swap-pairs: N`, the number of adjacent pairs of released lines from different connections it met, and the
command goes on with K = 1, 2, … up to the largest N any run of the file printed so far (a swap can meet more pairs
than the unswapped run did), one run per K. A file's loop stops at its first red, prints the run's output and the K, and the command exits 1.
Without `--only`, the files run `DRGNX_ORDERS_JOBS` at a time (default: the CPUs), each file's Ks still in sequence and
its output printed whole when it ends; the other files finish, so one run names every red file. A file takes about 4 to 23 s
per K, nearly all of it its tests, so in sequence the files outran CI's 20 minutes.
A run that prints no count is red too (a run that swapped nothing proves nothing), and so is a run at K ≥ 1 in which a
test skipped that ran at K = 0 (the runner's `Skipped (N):` list): its swap went unexplored.

K counts the pairs of one `drgnx-test-gated` body, from 0. Lines are paired within one release (one wait's batch, or
`drgnx-test-deliver-all`): the gate never holds a line past the end of the batch, so a client that waits for it is not
stalled, and a pair never spans a wait of the client. A connection's own lines never change order. `DRGNX_TEST_ONLY`
(a file, relative to the checkout) narrows any `bin/drgnx test` run to that file. CI runs `--orders` in the
`hub-chaos` job ([Hub chaos](ci.md#hub-chaos)).

## The host lease

Every worktree on a machine runs tests, and a dozen runs at once starve each other (and the machine). `bin/drgnx lease`
keeps them to what the memory and cores carry, across all checkouts. **The lease is Linux-only, by decision:** it rests
on `flock` and bash 4's `{fd}>` redirections, which macOS does not ship (bash 3.2), and it exists for a development host
that runs many worktrees at once, not for a Mac that runs one checkout. There it is off (see "Off" below), with no
fallback lock, and the lease tests skip on it (`drgnx-lease-test--available`): a statement, not a gap.

    bin/drgnx lease light|heavy|exclusive [--wait SECS] -- CMD…
    bin/drgnx lease status

- **Where:** `$DRGNX_LEASE_DIR`, else `$XDG_RUNTIME_DIR/drgnx/lease` (mode 700). Locks are `flock` files `host`,
  `light-1..L`, `heavy-1..H`; the kernel drops a lock when its holder dies, so a killed run frees its slot.
- **Slots:** L = max(1, min(cores/3, (RAM GiB − 4)/2)), H = max(1, (RAM GiB − 8)/4). `DRGNX_LEASE_LIGHT` and
  `DRGNX_LEASE_HEAVY` override; `lease status` prints the numbers.
- **Classes:**

  | Class | Holds | Memory cap |
  |---|---|---|
  | light | `host` shared, one `light-k` | `MemoryMax=2G` (L is sized at 2 GiB per light slot) |
  | heavy | `host` shared, one `heavy-k` and one `light-k` | `MemoryMax=4G` |
  | exclusive | `host` exclusive | none |

  The cap is a `systemd-run --user --scope` when a user manager answers, and none otherwise
  (`DRGNX_LEASE_CAP=off` turns it off).
- **Holding:** the lease's bash takes the locks and CMD inherits the descriptors, so the command itself holds the
  slot: killing the lease's bash (the OOM killer, a scope kill) does not free it while CMD runs, and a daemon CMD
  leaves behind keeps it until that daemon ends. CMD gets `DRGNX_LEASE_HELD=CLASS:K`; a shell that leaks
  `DRGNX_LEASE_HELD` silently turns leasing off.
- **Waiting:** a slot is polled every 2 s (`DRGNX_LEASE_POLL`, for tests). Light and heavy wait `--wait SECS`, else
  `$DRGNX_LEASE_WAIT`, else 1800 (30 minutes: a queue of test runs; longer is a hung holder, and `drgnx test` and
  `drgnx check` end with the same message instead of blocking); on timeout the exit status is 75 and the holders are
  printed. Exclusive only polls (`--wait`, default
  600) and never blocks the others, so nothing deadlocks; on timeout it prints `wall clock not judged: host busy`,
  runs CMD anyway and sets `DRGNX_LEASE_BUSY=1` (a perf run then judges no wall clock).
- **Status:** `lease status` prints one line per live holder (class, slot, pid, worktree, command, since) and removes the
  files of holders whose pid is gone.
- **Off** (CMD runs directly, no cap): `CI=true`, `DRGNX_LEASE=off`, no `flock` on PATH (macOS), bash older than 4,
  no lease directory, or `DRGNX_LEASE_HELD` set (a nested call).

**Which command takes which class.** You do not call `lease` yourself: `bin/drgnx` takes its own lease and re-runs
itself inside it (the child has `DRGNX_LEASE_HELD` set, so everything it starts takes nothing again).

| Command | Class |
|---|---|
| `test` (also `--one-process`, `--leaks`, `--shuffle`, `--find-polluter`) | light |
| `test --ui`, `--tty`, `--scenario`, `--bench`, `--perf`, `--soak`, `--container`, `--podman`, `--install`, `--bootstrap` | heavy |
| `test --perf --ab`, `check` | exclusive |
| an interactive `drgnx ui start` or MCP `ui_start` | light, while the session lives (`docs/develop/harness.md`) |

The tests are `test/unit/bin-lease-test.el`; they use a temp lease dir and unset `DRGNX_LEASE_HELD` and `CI` for the
`bin/drgnx` they start.
