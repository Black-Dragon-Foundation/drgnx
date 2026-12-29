# Testing a change

How the Rust tests run, what skips what, and the live and mock pieces behind them. The rules (how many runs, red
first, the gate) are in `AGENTS.md`, "Tests". The test harness standard (`raun`) is
[standards/test-harness.md](standards/test-harness.md).

## What runs, and where

`tooling/drgnx-check.sh WORKTREE STAGE...` runs on the desktop through the slot queue (stages `fmt`, `clippy`,
`build`, `ship`, `nextest[=FILTER]`, `doctest`, `conformance` (the three shards `conformance-1` to `conformance-3`; a row
filter names one: `conformance-2=GROUP/*`), `deny`, `xtask=standards`, `measure`). It picks the
changed crates and skips a package with a pass record at its content hash; `full=1` ignores the records. A red run or a
killed run records nothing, so the next run runs the package again. `tooling/drgnx-green.sh` exits 0 only when every
stage has a record at the tree's keys; it is the gate for `main`. A `=FILTER` stage is never cached or recorded.

The `ship` stage builds what ships, the way the release build does: `xtask/runner-bundle.sh --check` runs clippy with
`-D warnings` on `-p sleipnir -p ferja --bins --target <arch>-unknown-linux-musl`, on `-p ratatoskr --bin drgnx`
and on `-p drgnx --bin drgnx-editor`.
These packages are built alone, so they get a feature set of their own, not the workspace's (`--all-features`, with
`test-hooks`): code under `cfg(not(feature = "test-hooks"))` is compiled there and nowhere else. The stage has one
record for the whole workspace, and `drgnx-green.sh` needs it, so a tree that cannot ship is never green.

A test that hangs fails: `.config/nextest.toml` ends a test after 5 minutes (a period of 60 s, 5 periods; every
profile says it) and reports it as a timeout. That is a guard, not a time budget. A binary that truly needs longer takes
an override in that file with its name and the reason; only `hrafn::it`'s `overlay_matches_blob_diff_in_every_order` does now (15 minutes; temporary, until the git calls of its
cases go through the in-process door). A test that waits for an answer bounds its own wait (`raun`, `stund::Manual`), so a deadlock
fails in seconds with the step that did not come.

A test waits on an event (a frame, an answered `hello`, a change of the hub's bus, a file the test is given), never on
the speed of the machine, and a wait that only ends a hung run is one named constant of the test file (`HANG`). Where the
event is not there to wait on, the test fixes the order (a parameter, a held turn) and not a time. The tests that each start a hub (`ratatoskr::it`) or a
window (the `frame::` tests of `drgnx::it`) run in nextest test groups (`hubs`, `windows` in `.config/nextest.toml`), a few at a time, so
that a full run does not put dozens of hubs on the machine's cores and disk at once.

## ratatoskr's `it` runs under nextest only

The `ratatoskr` package has three test executables: the lib's unit tests, the bin's, and `it` (`tests/main.rs`, every
`tests/*.rs` as a module, a row is `<file>::<test>`). The fleet files are the only other binaries, and they build only with
`--features fleet`. Each executable links the whole hub, and eleven of them linking together (the files that had a
binary of their own: the timing, sandbox, browser, macOS and search-engine files) were the peak of the test build's
memory (A2: 19 to 22 GiB of the container; 13.7 to 14.4 GiB with them as modules).

So the files that needed "a process of their own" are modules of `it`, and nextest gives them that: it runs each test in a
process of its own. What they relied on holds there: the process-wide virtual clock that the `search_index`,
`search_engine` and `search_fresh` files install, the fd and `/proc` counts of the sandbox files, and the quiet of a timing
row. `cargo test --test it` runs the tests of one binary as threads of one process and breaks those files, so run `it`
with nextest only, or name one test: `cargo test -p ratatoskr --test it <row>` with a filter that selects one test runs
only that test.

The lanes name rows by a filter on `it`, never by a `--test` target:

| Lane | Command |
|---|---|
| a file's rows | `cargo nextest run -p ratatoskr --test it -E 'test(search_index::)'` |
| the `#[ignore]`d rows (sandbox, macOS, browser, timing) | the same with `--run-ignored only` |
| a timing row | `test/timing-rust.sh`: rows `ratatoskr it ROW` of `test/timing-rust.txt` (one test, `--test-threads 1`) |

A new test file is a `mod` line in `tests/main.rs`. `xtask/tests/test_targets.rs` fails when the package's targets are
not `it` and the fleet ones, and when a script, a doc or a source comment names a `--test` target that is a module now.

## One test program per crate

Cargo makes one test program of each file in a package's `tests/` (and of each `tests/NAME/main.rs`), and each program
links the package and all its dependencies again. So every package with more than three of them has one program, `it`,
as ratatoskr has: `autotests = false` and one `[[test]]` named `it` at `tests/main.rs`, which has a `mod NAME;` line for
each `tests/NAME.rs` (and `#[path = "NAME/main.rs"] mod NAME;` for a folder). A test's name is `<file>::<test>`; select a
file's tests with `cargo nextest run -p PKG --test it -E 'test(/^<file>::/)'`. A helper module that several files shared
(`common`, `support`, `fixture`, `scene`) is declared once in `tests/main.rs`, and the files reach it as
`crate::common`.

The rules of the move:
- nextest runs each test in a process of its own, so a test that sets the process's environment, a signal handler, a
  subreaper or a process-wide registry, or that counts the process's descriptors or threads, still has the process to
  itself. `cargo test --test it` runs the tests of one program as threads of one process: run `it` with nextest.
- A test that starts its own program again by its test name (`raun::proc::rerun_test`, `--exact NAME`) names it with
  its module: `capture_home::capture::…`, `log::child_writer`, `harness::scripted_hub`.
- A file that needs a feature is behind `#[cfg(feature = "…")]` on its `mod` line (sleipnir's `rk`, `key_bin`,
  `bundle_host`), not a `required-features` of its own.
- A program of its own stays only where it must: a global allocator (tafl's `propagate`), generated bindings that
  name their module by a path from the crate root (sattr's `nested` and `resources`: `crate::g`), a file that gives a shared helper type its own impl of a
  trait (five of mynd's files each `impl Present for common::File`), or a program that is built
  alone and run by its name (sleipnir's fake-runner programs, `test/runners/fleet.sh`; its `fs_matrix`, which the
  `fsmatrix` stage runs). Its `[[test]]` has the reason in the comment line above it.
- `.config/nextest.toml` names a module's tests by a filter on `it` (`binary_id(drgnx::it) & test(/^frame::/)`), never
  by a program that is gone.

`xtask/tests/test_targets.rs` (`every_package_has_one_integration_test_program`) fails for a package that keeps
autotests with more than three programs, for a file that is neither a module of `it`, a `[[test]]` nor a module that
a `[[test]]` loads by `#[path]` (ratatoskr's `groups/fleet.rs`), and for a
`[[test]]` with no reason above it.

## Debug information and the linker

A test build gives the workspace's own crates line tables only (`[profile.dev] debug = "line-tables-only"`), so the
test programs are smaller and link faster, and a panic or a backtrace still names its function, file and line. For full
debug information in one session, set `CARGO_PROFILE_DEV_DEBUG=full` (docs/develop/debugging.md).
`xtask/tests/build_profile.rs` (`a_backtrace_names_its_function_file_and_line`) fails when a change takes the line
tables away.

On `x86_64-unknown-linux-gnu`, Rust links with `rust-lld` by default (since Rust 1.90), so `.cargo/config.toml` sets no
linker. Other targets keep their target's default linker. `the_test_program_is_linked_by_lld` reads the `.comment`
section of its own test program and fails when the program is not linked by LLD.

## Shapes of stored JSON

A type that the hub keeps as JSON in a store row or a file is read by the next build, so a field that a change adds
without `#[serde(default)]` makes the new hub refuse the rows of the old one (2026-12-18: `missing field whole_tree`
took the runner system down). `skuld::shape::assert_required::<T>(what, &[..])` pins the list of fields that a value of
`T` cannot be read without, found from the type alone (no sample): a new field fails the test and names it. The
`jobs.db` rows are pinned in `leidangr/src/runners/job/shape_tests.rs`. The probe reads the first variant of each enum
and then each other one; a variant that it cannot read (an odd text, a tuple) is a gap in the list, marked `?place#n`.
Other stores are pinned the same way: the exec layer's `summary.json` and `pending`, the runner registry's record, a
stage's unit-cache config and a check's reused job end (`leidangr`), a job's facts, rows and evidence (`vordr`), the model
consent and install rows and the saved searches file (`muninn`), the saved budget (`stjorn`), a batch's cause (`spor`),
the key audit row (`runners/audit`) and the stage row of a job's reads. A key's name has a pattern, so its test gives
the probe a text that fits (`required_paths_with`). A column that is read
as untyped `serde_json::Value` (most of `norn`, `stjorn`, `spor` and `urdr`'s graph data) has no type to pin.
A field with a default hides its type, so such a type has its own test. An enum with an internal tag whose variants hold
enums has no place in its errors: `required_paths_from` starts from a seed that names the tag.

## The stall checks

A test fails when a task held a thread of a hub's runtime for too long, and the failure names the task. Every harness
has one:

- **In-process tests.** `raun::Sandbox` starts a `raun::StallCheck` (250 ms). It looks every 50 ms of real time at
  `saman::stall::holders`, which names the task each runtime thread polls now and reads no clock, so it works under the
  virtual clock. It fails the test, when the sandbox ends, after two looks in a row that named a holder: one late look
  is a thread that was not scheduled, two are a poll that held the thread. A suite that must be strict starts its own
  `StallCheck`. The count of looks is the judge's rule, and the tests of the check order the looks themselves (a
  check with no looking thread, one `look_now` a look, made from inside the held poll), so no clock decides how many
  looks fall in a poll.
- **Spawned hubs.** `crates/hub/ratatoskr/tests/support` and `crates/hub/conformance` give each hub root a stall file
  (`DRGNX_RATATOSKR_STALL_FILE`). The hub's detector (`eykt::stall`) writes there. A line with `stalled:` fails the test
  when its hub ends (`support::Hub::end(b)`, which every test that starts a hub calls; a hub dropped without it is
  killed and fails the test, since a drop does no blocking work) or the scenario ends (conformance). The line names the top 8 frames of each
  thread held past the threshold (`frames of THREAD: a <- b <- c`, Linux): the watchdog sends the held thread a signal
  (`SIGPROF`), and the handler keeps the return addresses. This runs only when the stall file is set, never in the
  user's hub. A thread in disk sleep takes the signal when its call returns and shows the frames that called it. The
  watchdog waits 200 ms at most; a thread that does not answer gives `no frames (the thread did not answer the signal)`.
  The handler keeps only addresses in a static array (no lock, no allocation); the unwinder's lookup is
  `_dl_find_object`, so the capture is made on glibc 2.35 and later only.
- **Blocking work.** To prove that a call waits for a blocking class as a task, hold the class with
  `raun::hold(&handle, &GIT)`, start the call on a one-worker `saman::Executor`, wait with `raun::wait_for` until
  `GIT.now().waiting >= 1`, and check that a probe task on the same pool still runs. `saman::wait::set_leave` with a
  counter shows that nothing blocked in place.

## The runner model

One property test drives the real queue owner and real `serve`s on the fake platform in one process, through a model
network and one virtual clock, in an order that the driver decides (prevention D; its code is in
`leidangr/src/runners/queue/tests/model/`). Its doors, each with its own test in `model/doors.rs` or beside its code:

- `Session::wired(runner, out)` (`leidangr`, `test-support`): a session with no transport and no task. What it sends goes
  to the channel OUT, the model network; a frame about a job still waits for its batch's ack. It ends when OUT's reader
  is dropped (the model's cut).
- `sleipnir::serve::Hand`: `serve` by hand with deferred calls (`sleipnir.md`, "Platforms").
- `saman::plane::spend` and `turn_spent`: the work meter of a control-plane turn (`standards/concurrency.md`).
- `stund::Manual::jump_wall(delta_ms)`: the time of day moves (a suspend, an NTP step) and the clock does not.

The world (`model/world.rs`) is one `TestQueue` over a temporary `jobs.db` and the runners `r1` and `r2`, each a `Hand`
on its own fake. Each link has two FIFO queues. The ops (`model/ops.rs`) are the user's submit and stop, the network's
deliver, cut and dial, a `serve`'s run or refusal of a waiting call, a restart of a `serve` or of the hub, the user's
pause, resume and restart on a runner, a machine that refuses freezes or thaws, the end or the death of a running attempt,
a clock move, a runner that is away for longer than its grace and comes back (`Away`), and the delivery of all that waits
(`Settle`).
Each op is valid in every state, so a shrink may delete any op. After each op the world comes to rest: the owner ends its batches and what each process
sent waits in its queue, and nothing crosses the network. Then the invariants are checked (`model/inv.rs`): I1, every
job that waits has a reason; I3, a stop is accepted from every live phase; I4, a second restart at once, of a `serve` or
of the hub, changes no job's phase and no attempt record (no link is up between the two, so neither hears of new work);
I5, the control plane is strict (`saman::plane::strict`), so a blocking call on `serve`'s loop fails with its name. The
calm suffix resumes every job and takes the faults away; then at each step it dials every runner that has no link, runs
every call, delivers every frame and passes every running attempt, and it moves the clock deadline by deadline to the
largest protocol bound plus a grace. Then I3 also says that each stopped job ended with no unit of it up, I2 that each
runner is in rotation or out of it with a reason, and I6 that no job's processes still stand frozen. After each op, I7
says that no detached job waits for an attempt that nothing will end: the attempt protocol holds it open, or its log is
being read. I8 says that no runner has two live attempts of one job. It counts them from the records of the runners
themselves, never from what the hub believes; only an attempt whose wait had reached its limit when the next offer went out is
not counted. Three entries, 8 cases each: `model_jobs_and_links` (the network and the calls), `model_restarts` and
`model_control` (weighted toward restarts and toward the user's control). `model_runs_a_job_to_its_end` proves that the
world runs jobs at all.

- **Read a failure.** The text holds the shrunk op list (`Op`'s `Debug` is Rust) and the trace: each op, each frame by
  its kind and direction, each call and each clock step.
- **Make a case.** Copy the shrunk list into a named test, `fn case_<what>() { run(&[Op::..., ...]) }`, with a comment
  that names the fault; it is the red test of the fix. proptest keeps the seed in `proptest-regressions/` too.
- **Add an op.** It must do nothing where it does not apply, and it must leave the world at rest. A runner change that
  adds a frame, a record or a restart path adds its op and its invariant here in the same commit.
- `model_determinism` runs one op list twice and compares the traces, so a case replays as it failed.

## Pass records for job packs

The hub's equal of `tooling/drgnx-cache-lib.sh` ("the same test never runs twice on the same code") for any toolchain,
in `forseti::passkey` (pure: keys, plans, which units a run may record) and `holl::runners::records` (the store,
`pass_records` in `runtime.db`). A stage with `split = "units"` has one record per unit; the user-facing rules are in
`docs/guide/job-packs.md`, "Pass records".

- `unit_keys` hashes the stage, its options, the platform, the resolved entry's hash, the stage's global files, and the
  files of a unit and its dependency closure. The order of the file listing never matters.
- The set of the listed units (each name and folder) is in the key of each unit, so a unit that a listing loses or gains
  moves every key of the stage: a short listing finds no record of a longer one.
- `plan` says what a stage does about its records: `Off` (no keys: everything runs, nothing is recorded), `Cached(Hits)`
  (each unit with its record: `Hits` cannot be made from no unit), or `Run { select, record }`. When no unit has a record,
  `select` is none: the stage runs whole, with the tests of a unit that the listing may have missed. A filtered stage
  never skips and never records; `--fresh` runs everything and records.
- `unitcache::unlisted`: the suites of a run's report that no listed unit owns. When there is one, the listing was short:
  the run records nothing, its row says `not recorded (WHY)`, and `jobs why` names the suites. Its verdict stays its own.
- `recordable` turns a finished run into records: a pass records every unit asked for; a red run records nothing, unless
  its stage says `keep-going = true` (its command runs every test also after a failure). Then it records only the units
  that have rows and whose rows all passed (`unit_rows` groups rows by the text before `::`; the one unit of a listing of
  one owns every row), and none when a red row has no owner.
- A unit that passed with no test in a run that counted tests is **empty**: `job_unit_pass.empty` is 1. The record of a
  stage with no report (a lint) has 0 tests too and is not empty. The record of a listing of one unit has all the tests.
- `job::passes::beside_in`: when each unit of a part run was empty in its last record, the unit with the fewest tests runs
  beside them, because a test tool that runs no test is red. It is not recorded again.
- `job::passes::counted_in` makes the line of the counts in `summary.txt`.
- `Records::put` refuses a record from a machine that is not the user's own; `lookup` counts a hit; `prune` drops what
  was unused for `PRUNE_DAYS`. The queue's `record_units` records only for a `Pass` or `Red` verdict (never a timeout,
  an out-of-memory kill, a crash, an eviction or an infra stop: their rows are half written) and returns at once when
  any row of the merged result names a machine that is not `mine` (an earlier attempt on a shared runner).
- The key's platform text is `toolchain|env stamp|artifact keys`, and `UnitCache::with_arch` adds the runner's
  architecture where the hub keys a runner's listing (`units_listed`); `jobs green` keys for the hub's own
  architecture. A gate's `UnitCache.max_age` is the gate's `max-age`, so a gate's check never skips on a record green
  would refuse.
- `UnitCache::whole_key` (a stage with `key-paths` only) keys the stage as one unit over every input; `recordable`
  adds the record `.` at that key when a passing run recorded every unit, and `gate_keys` is what green asks for.
- `drgnx jobs green` (`runners::green`) asks the records about the project file's `[gate]`; the gate is read from the
  base commit like a gate's pack.

**Listing the units (the runner lists, the hub keys).** The hub plans and submits a stage with the stage's `[units]`
command in its pack entry (`runners::unitcache::UnitCache`, in `PackJob.units`) and the frozen tree's file listing
(kept in memory only). Before `start` the hub sends `units-ask` with that command (empty for a stage that lists no
units: its one unit is the project; an output-keyed stage with an empty command gets an `err`). The runner runs it in the stage's own container, at the start of the job, and
answers `units` with its output. A command that fails, or that names no unit, is an error of the stage: the attempt ends
red with `listing failed: WHY` and the command's error output, and the stage's command does not run. A listing that the
runner could not run (its container did not start, a signal ended it, the tree is not there) ends as `infra: setup`. The listing is always the generic `lines` format, `NAME DIR DEP…` a
line: no reader is named after a tool, and a project's file writes its listing as a `lines` command. The hub reads it,
keys every unit (`forseti::passkey`), looks up the records of `mine` machines in one pass, and answers `units-plan`:
the command to run in place of the job's own (the units without a record, rendered through the stage's selector
dialect), or `skip` when every unit has a record (nothing runs and the attempt passes without `min-ran`), or nothing
when the cache is off for the job (the keying failed, the listing gave no key (`passkey::Plan::NoUnits`,
which no caller can read as `Cached`), or the stage was filtered): the runner runs the
job whole and nothing is recorded. A requeued attempt's remaining-rows command (`Suite::expand` of the rows still to
run) is replaced by the unit plan's: the plan, not the row list, says what runs. At the job's end the passed units are
recorded (`unit_rows`, `recordable`); the unit list is kept with the tree's key (`pass_units`), and `jobs green` keys
the gate's stages from it. A tree no run listed has no unit list, so `jobs green` answers "no answer: run the check"
(exit 2), never green. Jobs the hub runs in process (the local runner) run whole, with no records.

### Output keys

**Off until after v1.** `vordr::jobs::load` refuses a stage with `keys = "output"`, and a runner refuses a job that an
older hub froze with them (`Platform::output_keys`; `infra: pack`). The code and its rows stay. The rows read a pack with
`load_with_output_keys` (it lets `trace = true` pass too), the fake platform has the switch `Calls.output_keys`, and the conformance cases set
`TEST_OUTPUT_KEYS`, which only a test-hooks build reads. The real-path row of the fleet does not run.

`forseti::unitkey` (pure) holds the keys of a stage with `keys = "output"` (`StageId.output`). Each unit has two keys:
- the **tree key** `tree_key(scheme, fixed, tree, unit)`: it holds the frozen tree's id, so a hit needs the same tree and
  no build;
- the **output key** `output_key(...)`: a hash of four parts, which `KeyParts` keeps for `jobs why`:
  - the **fixed part**: `StageId::fixed_part`, with the facts that the stage names and no recorder fields;
  - the **scheme**: `scheme(view_program_digest)`, which holds `UNIT_KEYS_SCHEME` (raise it by hand in each change of
    the key rules) and the digest of the `drgnx-view` program;
  - the **view digest**: the view's entries and, for each tree file under them, the path, the mode and the blob (and the
    commit id for a view with `git`);
  - the **program digests**: the sorted `(path, sha256)` pairs of every output file that the view shows.

A compiled program holds every compile-time input, so the key needs no dependency parse.

A filtered run (`nextest=FILTER`) of an output-keyed stage records nothing and skips nothing. It builds and lists first
as every run does, and each test that the filter selects runs in the view of its unit. A declared stage is not changed by
this. When a run gets no record, `jobs why` says `no pass record for this run:` and the `Unkeyed` reason.

The view rule: `resolve_view(spec, programs, closure)` is the one source of the key and of the runner's binds. A unit's
view holds its folder, the stage files, its tree extras, its own executables, the non-test executables of the units in
its dependency closure (never of a unit outside it), the output folders of its closure and its output extras. A change
of any entry changes the key; a change of a file outside the view does not. A part that cannot be known (an output entry
with no digest, `git` with no commit id) gives no key, and the unit gets a typed `Unkeyed` reason.

The hub's side (`runners/unitcache.rs`) is two answers to a runner's `units`:
- `answer_listed` (level 1): the runner's scheme comes from its key facts (`unit-view-digest`, put there from its probe
  result; no digest: no views). Every unit with a record at its tree key: `skip`, no build. Else `units-plan` says
  `then: build`; a runner with no views gets level 1 only and runs as a declared stage over the tree keys.
- `answer_built` (level 2, `phase: built`): each unit that missed gets its view (`resolve_view` over the closure from
  the unit list) and its output key. A unit with a record at that key does not run, and only its tree row is written at
  the job's end. The units that run get their view in `views`. A unit with no key runs and writes no row of any kind; a
  run with such a unit has no views at all (the job runs as it is).

The job's end writes, for each unit that ran and passed, the row at its output key and the row at its tree key; the
parts of each output key are kept in the job's listing, and `forseti::why::miss_part` names the part that differs
(fixed, view or the programs by path). `jobs green` finds an output stage's unit by its tree key under the key facts of
each of the user's runners.

## Live notebook kernels

`notebook::kernel::tests_live` (ignored rows) start a real ipykernel, over ipc and over loopback tcp: ready, `print`,
an error, `input()` through the stdin channel, interrupt, orderly shutdown. They read the kernel's python from
`DRGNX_NB_KERNEL_PYTHON` and fail, saying where the kernel is, when it is missing. The kernel is the hash-pinned set in
`test/container/ipykernel-requirements.txt` (every wheel checked, `--no-deps`, compiled for Python 3.15). The adapter
image has it at `/opt/nb-kernel`, made with `python3.15` by `test/container/nb-kernel.sh` (its `ENV` sets the
variable), and the rows run there only ([ci.md](ci.md), "The debug adapters"). Run them in the image with
`cargo test -p holl --features holl/test-hooks --lib -- --ignored --test-threads 1 notebook::kernel::tests_live`.
**ipykernel aborts in its own teardown (SIGABRT) about one run in five**, after an orderly shutdown and after doing
everything asked of it, so the rows assert that the kernel ended by itself within the grace (not killed), not that its
exit code is 0; they print the exit status whenever it is not 0 (`--nocapture`, or the failing run's output), so a
pattern shows. The unit tests of the kernel module run under nextest (a process each: their virtual-clock rows share
process-wide state under plain `cargo test`).

## Live debug adapters

The debug adapters run live in their own image; see [debugging.md](debugging.md), "Live adapters: the image", and
[ci.md](ci.md), "The debug adapters".

## The token benchmark

`kvedja::eval::tokens` is the part of the token benchmark (agent workbench spec §7) that needs no model: the same small
fixes done once by an agent with the fallback tools only (`Arm::Fallback`: no drgnx server, no drgnx hooks) and once with
drgnx's (`Arm::Drgnx`). A task file `test/eval/tokens/NAME.toml` has `name`, `start` (the commit the agent starts
from), `brief`, `check` (the command that must pass) and `allowed` (the paths the diff may touch: a file, or a folder
with a trailing `/`; `Task::parse`). A run is `solved` only when its check passed and every changed path is allowed. The
`report` prints one line per task and arm (turns, cached input, output, tool output bytes) and a `FLAG` line for each
task where the drgnx arm took more turns than the fallback arm. Runs are replayed from recorded sessions through
`ratatoskr-mock`; a live run costs money, so `claude_part` (part (b), the user's subscription) refuses without `--live`
and never runs in a test.

The 20 task files are in `test/eval/tokens/*.toml`. Each is a merged fix of this project that a red test first showed:
`start` is the commit with the failing test (and a stub, where the fix added a function), `check` runs that one test on
the runners, and `allowed` is the crates the real fix touched (`kvedja::eval::tests` reads them all). The command:
`drgnx eval tokens tasks [DIR]` lists the task files and fails on one that does not parse; `report FILE...` prints
the report of recorded runs (each FILE is a JSON list of `TaskRun`); `claude --tasks N --model M --profile-fallback P
--profile-drgnx P [--repo DIR] [--keys-fd N] --live` is the live arm. Only the user starts it, by hand, with `--live`:
no builder, gate or test passes `--live` (without it the command refuses before it reads a task or starts anything),
and tests only replay.

The live arm has no launcher of its own. Each task, in each arm, is a scripted session through the hub's agent path
(`kvedja::agents_run::play`, the same as `drgnx agents run`), with the arm's profile (the fallback's has no drgnx
server and no drgnx hooks), in a clone of `--repo` at the task's `start` commit (`kvedja::eval::live`). The session,
its record and its token counts are the hub's: `timeline/get` (scope session) answers them, and `tokens::run_of` reads
them (the turns are the `think` steps; the cached input and the output are the rollup's). The check runs in the clone
by the shell, and `solved` takes the changed paths from git. `tool_output_bytes` is none (the report says "not recorded") until the hub records the size
of a tool's output in the step. A test replays a recorded `timeline/get` answer through `run_of`.

## The cloud mock

`ratatoskr-mock cloud` stands in for AWS and GCP in tests of the cloud runners. It reaches no real cloud: no network
beyond its own listener, no real credentials (any `Authorization` header is accepted, and a fake token is built in
pieces in tests).

```
ratatoskr-mock cloud --listen 127.0.0.1:0 --podman-remote SOCK|none --prefix P --run R [--hub ID]
                     [--image IMG | --rootfs DIR] [--network NET] [--ip ADDR] [--podman PATH] [--metadata-url URL]
                     [--run-opt OPT]... [--log FILE] [--parent PID]
```

It prints `MOCK-CLOUD-PORT N`. With `--podman-remote SOCK` each instance that reaches `running` is a container
`<P>-cloud-<id>` labelled `drgnx.fleet=<R>` on the network `fleet-<R>` (only such names are ever created or removed):
its `dnsName` is the container's name, its console is the container's `/run/fleet-console`, and with
`--metadata-url URL` (the mock as the containers reach it) it gets `DRGNX_FAKE_CLOUD_METADATA=URL/__metadata/<id>`,
which the fake runner's stand-in for cloud-init reads its user-data from (`test/runners/README.md`, "Cloud
machines"; `fleet.sh up --cloud`). Each `--run-opt OPT` (one `podman run` argument, such as `--volume=SRC:DST:ro`
with SRC on the podman host) is added to every instance's `podman run`: `fleet.sh` gives the machines what its runners
have (systemd, `/dev/fuse` and `/dev/net/tun`, `unmask=ALL`, `SYS_ADMIN`, the share and the base image), so rootless
podman runs jobs on them. The machines have the numbers 101, 102, …, and `{n}` in a `--run-opt` is the machine's, so each
can have a folder of its own. For the offline fleet: `--ip ADDR` (such as `10.91.0.{n}`) gives each machine its address,
which `DescribeInstances` gives as `ipAddress`, and `--rootfs DIR` makes the machines of a root file system (an overlay
over DIR, on the podman host) and not of an image. `none` keeps instances in memory. With `--hub ID` it models the fixture policy: tag
conditions and the explicit denies (`iam:PassRole`, `ModifyImageAttribute`, `ModifySnapshotAttribute`), answering
`UnauthorizedOperation`, and `DryRunOperation` for an allowed `DryRun`. It does not evaluate IAM in general.

**What it serves**, on one listener:

- EC2 Query (XML) at `POST /`: `RunInstances` (`ClientToken`, `TagSpecification`, spot, shutdown behaviour, IMDSv2
  options), `DescribeInstances` (filters `instance-state-name`, `instance-id`, `tag:K`, `tag-key`; the request's
  region only), `DescribeInstanceAttribute` (shutdown behaviour), `TerminateInstances`, `GetConsoleOutput` (output
  only with `Latest=true`), `DescribeSpotPriceHistory`, the image, snapshot and security-group calls,
  `DescribeSubnets`, STS `GetCallerIdentity` and the Pricing `GetProducts`.
- GCE REST at `/compute/v1/projects/…`: `instances.insert|get|delete|stop|aggregatedList|getSerialPortOutput`,
  `images.getFromFamily|insert|get|delete`, `firewalls.insert|get|delete`, `zoneOperations.get`; Resource Manager
  `projects:testIamPermissions`; Billing `services/…/skus`. `requestId` makes `insert` idempotent; a `stop` clears
  `scheduling.terminationTime`; a deadline the clock passes deletes (or stops) the instance.
- Instance metadata at `/__metadata/<id or name>/…`: IMDSv2 (`PUT latest/api/token`, a request with `X-Mock-Hops`
  above the hop limit is dropped; `spot/instance-action`; `latest/user-data`, what `RunInstances` passed) and GCE's
  `preempted` and `maintenance-event`.
- The console and serial output carry the instance's host keys as cloud-init's `write-ssh-key-fingerprints` prints
  them: the fingerprints through `logger -s -t cloud-init` (each line after a prefix such as
  `<14>Nov  6 00:00:00 cloud-init: `), between `#####` lines and `-----BEGIN/END SSH HOST KEY FINGERPRINTS-----`,
  then the public keys as they are between `-----BEGIN/END SSH HOST KEY KEYS-----`. In memory the keys are made up
  (an ed25519 and an ECDSA one, shaped like real ones) and each fingerprint is its key's SHA-256; with containers the
  image prints its real ones.

**The clock is virtual.** It starts at 2026-11-06T00:00:00Z and moves only by `POST /__mock/clock`
(`{"advance_s": n}` or `{"set": t}`), so boot delays, notices and deadlines need no sleeping.

**Knobs** (`POST /__mock/<name>`, JSON body; `times` defaults to 1):

| Knob | Body | Injects |
|---|---|---|
| `boot-delay` | `{seconds}` | instances stay `pending` that long |
| `stuck` | `{id or "next", on: "start"\|"end"}` | an instance that never leaves pending, or never finishes ending |
| `spot-notice` | `{id or "next", at or in_s}` | the notice in the metadata at that time, the interruption 120 s (GCE: the given duration) later |
| `capacity`, `quota` | `{times, provider?}` | `InsufficientInstanceCapacity` / `VcpuLimitExceeded` on `RunInstances`; in the operation's `error` on GCE |
| `fail` | `{op, status, code, message, times}` | any API error on a call (`op` is the EC2 action or GCE method; `*` any) |
| `timeout` | `{op, times}` | a call that never answers |
| `expire`, `token` | `{}`, `{accept}` | 401 (`ExpiredToken`) on every call until a token is accepted; then only that token |
| `shutdown-mismatch` | `{value}` | `DescribeInstanceAttribute` reports another shutdown behaviour |
| `no-termination-time` | `{}` | GCE ignores `terminationTime` |
| `deny-permissions` | `{permissions}` | `testIamPermissions` leaves them out |
| `prices` | `{aws\|gcp: {spot\|ondemand: {TYPE: n}}}` | the price lists; raising them mid-run makes a projection overrun |
| `poweroff` | `{id}` | the instance powers itself off (terminate or stop, as started) |
| `rotate-hostkey` | `{id}` | new host keys: in the console, and with containers in the machine's sshd (restarted on them before the knob answers) |
| `seed` | `{provider, id, tags, zone?}` | an instance the hub did not make |
| `reset` | `{}` | everything but the clock and the configuration |

`GET /__mock/resources` lists everything the mock holds (instances, images, groups, prices, operations, faults left,
and `unknown_requests`). A request the mock does not implement answers 501, is printed on stderr and listed there.
