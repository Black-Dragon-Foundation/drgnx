# Job packs

A job pack says how a project builds and tests: `.drgnx/jobs.toml` in the repo. It names no language, tool or
project; everything it runs is a command you wrote.

```toml
jobs = 1
project = "hello-c"

[toolchains.gcc]
image = "registry.example/fedora:45@sha256:0123…"      # a digest, never a bare tag

[[artifact]]                                              # built once, used by stages
name = "build"
kind = "command"
toolchain = "gcc"
inputs = ["src/**", "Makefile"]                           # the files the artifact's key covers
steps = [["make", "-C", "{src}", "O={build}"]]
keep = { from = ".", paths = ["test-runner"] }          # `from`: a folder of {build} ("." is all of it); `paths`: globs of its files

[[stage]]
name = "unit"
uses = [{ artifact = "build", use = "ro" }]
toolchain = "gcc"
run = ["{art:build}/test-runner"]
parser = "tap"                                            # how its rows are read
expect = { min-ran = 1 }

[pipelines]
check = ["unit"]
```

## The format version

`jobs = N` is the pack's format version. A hub reads the present format and the one before it (now 1 and 2). A new key
that an older hub does not know raises the number. A pack of a newer format is refused with the number it needs and the
way out: "the pack needs format 3: this hub reads formats 1 and 2; install a newer hub (`drgnx update`)". It is never
refused as an unknown key.

## Scripts

A `run` or `steps` program that is longer than one line is a script in the tree, `test/jobs/<stage>.sh`, and the pack
calls it: `run = ["bash", "test/jobs/nextest.sh", "{art:hub-grammars}", "--", "{rows}"]`. The script gets the words after
its name as its arguments, so `{rows}` and the artifact paths reach it as they reach any program. A script is a normal
file of the tree: a stage reads it, and (recorded keys) its content is in the key of every unit of the stage, because a
tree file that a stage's `run` names is part of the stage's fixed key. In drgnx's own pack the `nextest` stage is one
example: its script builds the test programs with cargo (the build step, which keeps cargo's JSON messages), then runs them
with nextest from the target folder (the run step: no archive, no extract folder, the programs are written once), and writes
the tables that a recorder reads. The stage's JUnit report is written by nextest to `target/nextest/ci/junit.xml`, where
the cargo preset's `[results]` reads it.

## Rows and parsers

A job's own `env` never names a variable that starts with `DRGNX_`: the runner refuses the job (`infra: pack`). A command
that needs one exports it itself (`sh -c 'export DRGNX_X="$0"; exec "$@"' {art:NAME} …`). A stage that reads no rows
(a lint, a build) says `parser = "exit"`, so it keeps no report of its preset.

A stage's `parser` is one of `exit`, `regex:PATTERN` (named groups `name` and `verdict`), `tap`, `junit`. Without
one the exit code decides. The runner knows no tool: a test tool's output is read as a JUnit report (most tools write
one, or have a reporter for it) or by a `regex:PATTERN` over its lines; the old `libtest`, `libtest-json` and `domr` parsers are
refused with this advice. A project's own test runner is read the same way: one `regex:` pattern with the groups `name`
and `verdict` over its row lines (a skipped row counts as a skip, not as a run), for example
`regex:^(?P<verdict>PASS|FAIL|SKIP) (?P<name>\S+)`. To run only some rows (a requeue after a lost machine), the stage names `select = "args:TEMPLATE"`
(one argv item per row: `{name}` is the row's whole name; with the `junit` parser a row is `classname::name`, and `{class}`
is the `classname` the report gave it (nextest's binary id) and `{test}` the testcase name, never a split of the row's name;
a row with no reported class (a test no earlier report listed, named as `STAGE=NAME`) has an empty `{class}` and the
whole name as `{test}`; the template drops the text it wants left out for such a row with `{?P:TEXT:?}` (`P` is `class`, `test` or `expr`), which
stays only when `{P}` is not empty (`--filterset={?class:binary_id(={class}) & :?}test(={test})` selects `test(=NAME)`
alone for an unseen test, and `binary_id(=B) & test(=NAME)` for a listed one; a row's name is never split to find a
class, so name an unseen test by its path inside its binary, as nextest lists it (`dialect::tests::a_row`), never with
the binary in front). A row **names** a test (or a group of rows with a glob), so it holds letters, digits and `. _ : / + - * ?` only
(`conformance=runners/*`). A test is named by its full path as nextest lists it, `dialect::tests::a_row`: a bare `a_row`
selects nothing. To select by an
expression (nextest's filterset: `|`, `&`, `(`, spaces), write the word as the filterset itself,
`STAGE='test(/a|b/) & package(x)'` (any word that holds a `(` is one expression), or with the prefix `STAGE=expr:EXPRESSION`:
it is one row,
never split at a comma, and `{expr}` is replaced by the expression whole, as part of one argv item, never read by a
shell (quote the word for your own shell). Only a template with `{expr}` takes it; the expression is not empty, at most
1024 bytes, with no control character and no leading `-`. drgnx's nextest stage takes it:
`nextest='test(~sched) | package(=forseti)'` runs `--filterset=test(~sched) | package(=forseti)`;
the tool's own exact-match flag goes in the stage's `run` before the argv item `{rows}`). An `args:` select only fills
`{rows}` in the command, so it works with any parser, `exit` too (`STAGE=A,B` runs the command with `A` and `B` as its
rows); a stage with the `exit` parser and no `select` takes no rows. The old `libtest-exact` and `nextest` dialects are refused the same way.

A stage may also say `progress = "nextest"`. While the stage runs, the runner reads its output as cargo-nextest prints it,
and the hub shows how far the tests are (`jobs` shows `120/400 tests`; `jobs why` lists the tests that run slow, and the
ones on a retry). `progress` only shows; it never changes a verdict, and it is not part of the stage's key. A name that
is no reader is refused, with the list of readers.

A compiler cache (`[caches.NAME]`) may say `stats = { command = ["sccache", "--show-stats", "--stats-format", "json"],
reader = "cache-json" }`. After the stage's own command, in the same container, the runner runs `command` (at most 10 s,
where the image has `timeout`) and reads its output with the reader. The hub then shows the hits and the misses of the
cache for that stage (`jobs why`, the job's end). The stats run in the stage's container because the tool keeps its counts
in a server process that ends with the container. They only show: the stage's verdict is the exit of its own command,
and a stats command that fails or prints what the reader cannot read gives no counts. `command` is an argv; it names no
placeholder. `reader = "cache-json"` reads the JSON that sccache 0.19 prints (the per-language counts of cache hits and
cache misses, summed); a name that is no reader is refused, with the list of readers. A cache used by an artifact's build
gets no stats.

## Defaults, tools and wall time

- `default-pipeline = "quick"` (top level) names the pipeline `jobs check` runs when no stage word is given.
- `tools = ["sh", "cargo"]` (top level for every stage, and on a stage for its own) lists programs the stage's image must
  have. A stage that writes no `tools` has its preset's; its own list replaces them (`tools = []`: none). A cache that needs
  a program (`sccache`) adds it. Whichever machine runs the stage (this one or a runner) looks each up in the stage's image
  before its command starts, whatever command that is (a stage split into units runs only the units that need it); a missing
  one ends the job with 127 and `toolcheck: the image has no cargo` in its log, with the image and the line to write, not a
  confusing failure later.
- `wall-min = 60` is a stage's wall-clock limit in minutes (a stage's `timebox` wins when both are set). It is
  scheduling-only: it never changes a key.
- `priority = "gate"` (`gate`, `author` or `background`; also in `[defaults]`) is how soon a stage goes when the request
  names none (`jobs check --priority`, `STAGE@PRIORITY`). It is scheduling-only. `urgent` is never a file's word: it is
  the user's and the manager's, asked for in the request.

## Limits need a reason

`timebox`, `stall` and `silent` each need a `why`: a limit nobody explains becomes a mystery.

A job that sits at its memory cap with almost no CPU for five minutes ends as `infra: thrash` (not red, not rerun):
it is swapping its own pages, and more time would not help. Nothing to configure.

## Memory, cores and `{jobs}`

Do not size a stage by hand: the runner sizes it from what the stage used before.

- A stage has **no memory line**. A `mem` line is refused by name when the stage is planned: the limits are automatic.
  The ceiling of a job is the machine's room, and its figure comes from the stage's measured runs (the p95 of the need of
  its newest 20 runs of the same kind, warm or cold; while it is among the stage's newest 20 runs, an `oom` run counts as
  its peak times 1.5 and a shed run as its peak; a run that was disturbed counts for nothing). A stage with no run yet has no figure: on a machine that is away or dedicated its estimate is the cache
  margin (`cache-margin-mib`), and on a present machine half the machine's ceiling. These rules are fixed: the machine's controller replaced their
  `jobs.sizing` keys. The same stage on another tree size lends its runs first. An `oom` re-runs at once, larger, up to the
  machine's room.
- `cores` is left out for a stage that compiles: the default is one core up to the cores the machine can give, learned down
  from what the stage's runs used. A pack that names a range keeps it. An artifact's build is sized the same way: with no
  `cores` it may use the cores the machine can give, not one.
- `{jobs}` goes where the tool takes its parallelism (`-j {jobs}`, `--build-jobs {jobs}`). It is the grant's cores. A
  literal `-j 6`, `--jobs 6`
  or `--build-jobs 6` on a stage whose preset places `{jobs}` (`jobs-flag` or `jobs-env`) is refused by the pack lint:
  the number is the grant's, not the pack's.
- A preset with `jobserver = true` (`cargo` has it) puts its stages in the machine's jobserver: the runner gives the job
  the pool's fifo and `MAKEFLAGS`, and leaves the `-j {jobs}` or `--build-jobs {jobs}` of the stage's `run` out, because a
  tool that has a count of its own ignores the pool. It does so in a shell script of the `run` as well: a
  `CARGO_BUILD_JOBS={jobs}` word, and a jobs flag with `{jobs}` of a command of the script (not one after that command's
  `--`). `{jobs}` still sizes the job's memory. The job's `result.json` has a
  `parallel` record (its tokens and most compilers at once).
- The first run of a stage has no rows. Nothing is reserved for it: on a machine that is away or dedicated at most one
  such start goes in each settle window, so the machine's controller sees what it does before the next (`jobs why` says
  `no rows`). After one run the stage is sized from its own numbers. A run that ends `oom` goes back to the queue with a
  larger cap, or with fewer `{jobs}` when the cap is at its limit, and ends `oom` only when the machine cannot give
  more (`jobs.sizing.oom-rerun`).

## Where `/tmp` lives

A job's `/tmp` is a memory-backed folder by default, which counts against its memory cap. A stage that writes a lot
there sets `tmp = "disk"`: `/tmp` is then a folder of the job's own on the runner's disk, removed with the job.

## Git history in a stage

A job's source is the commit's files with no `.git`. A stage whose tools read the history (`git log`, `git describe`,
a test that reads a pin's history) sets `git = "ro"`. The job then gets a read-only git dir: `HEAD` at the commit, the
commit's index, its tags, and the runner's mirror of the repository for the objects. The job cannot change history.
Cost: a few small files for each job; no objects are copied. drgnx's own pack sets it on every stage, as its
`drgnx-check.sh` tree has the history.

Only a stage may set `git`. An artifact's build gets no git dir, and a pack that sets `git` on an artifact is refused with
its line. A build that needs another commit's source uses a `fetch` artifact that gets it.

## Stages that change the tree or make files

A job's tree is read-only. Two stage fields say what comes back from the job:

- `writes = ["GLOB", …]` makes the job run in a private, writable copy of the tree. Its changes to the files these globs
  name (`*` and `?` within a name, `**` any folders, `dir/` a folder) come back as a patch. The hub applies the patch when
  the job ends, only if each file is unchanged since the job's tree; if one changed, the patch is kept with a review card.
  A lock file, a `.git` entry and a changed file mode are never applied.
- `outputs = ["GLOB", …]` names files the job makes. They come back whole into the job's folder, and
  `drgnx jobs check --out OUT` copies them to `OUT/STAGE/`.

A runner never returns a file under `target/`: a stage that wants one back copies it out first. Such a stage changes the
tree, so it stays out of the gate and out of the pipelines. drgnx's own pack has five (the old shell's write-back stages):
`fix` (rows are rules), `lock`, `schema`, `scenes` (rows are scene names; the shots are `scene-out/`) and `xtask-bin`
(`xtask-out/xtask`; its file mode does not come back).

A check freezes its tree once, and a patch goes to your worktree, never to that frozen tree. So a stage that reads a file
that another stage of the same check writes would read the old file, also when it `needs` the writer. The hub refuses
such a check before it makes a job, and names the pair and the file: "stage `xtask-bin` reads `Cargo.lock`, which stage
`lock` of this check writes: run `lock` first (its patch is applied to your tree), then `xtask-bin`". A stage reads the
files of its `inputs` globs; a stage with no `inputs` reads the whole tree. A stage that reads its own writes is no
pair. The check's record keeps the reason (`refused` in its end), and `jobs check-state` shows it ended, with no stages.

## Where a stage runs

A stage goes to any machine its project's send mode allows. `machine = "NAME"` pins it to the runner NAME (`machine =
"local"`: this machine): it waits for that runner (while its health check has not passed, say) and never runs
elsewhere. This machine is a runner like the others, named `local`: a stage runs there through the same runner
program, with the same rows, units and history as on any other. A stage in a container runs only on a machine with
podman (this machine's own list says whether it has): with none it ends at once naming `drgnx doctor`. Only a
session's, a sealed, a keyed or a progress-watched job and your servers run on this machine outside a runner; they never
go to another.

## The image of a stage

A stage runs in the image that its key names, and so does the build of an artifact:

- `toolchain = NAME` where NAME is an image by digest (`image = "REPO@sha256:HEX"`): the stage runs in that image. The
  digest must be on the project's `image` list: `drgnx jobs allow PROJECT image sha256:HEX`. Until then the stage
  waits, `jobs why` names the command, and `jobs check` ends with exit 1 and "waits for you". The entry is per project and
  per digest, so a stage with a new image waits again. For a project whose pack you trust, `drgnx jobs allow PROJECT
  image any` allows every image at once ([jobs](jobs.md)).
- `toolchain = NAME` where NAME is an `image` artifact: the stage runs in the image that the runner built or copied. Its
  own list entry is for its base image only.
- No toolchain: the stage runs in the runners' own image, the setting `runners.image`. That image needs no list entry. Name
  it by digest: the digest is then in the stage's key, and a new image makes the stage run again. With only a tag, drgnx
  does not know which image ran, so the stage runs, records no pass, and the check says why; `jobs green` does not find
  such a stage green.

An artifact may name another toolchain than the stage that uses it; its build then runs in its own image. A runner refuses a
start in another image than the one the job's key names (`infra: setup`, with both names).

**A runner pulls no image for a stage.** When the runner does not have it, the stage ends `infra: setup`, never as a test
failure, and records nothing. The text names the image, the runner and the two ways to get it there: run `podman pull
REPO@sha256:HEX` on that machine as the runner's user and start the job again, or make the toolchain an `image`
artifact whose Containerfile begins with `FROM REPO@sha256:HEX` (the runner gets the base of an image build itself).

## Stages on the host

A stage with `host = true` runs on the runner's machine with no container (a benchmark that needs the real hardware).
It runs only on your own runners, and only after you allow it: `drgnx jobs allow PROJECT host STAGE@HASH`, where HASH is
a hash of the stage's command and environment. Until then the job waits and `jobs why` names that command, with the
value to allow. The value follows the command: a branch that changes the stage's command is a stage you have not
allowed, so a change in a pull request can never ride on an allow you gave the stage by name. It may not use artifacts
or keys.

The allow binds the command, not the code the command runs. A host stage builds and runs the branch's own code on the
runner with no container, so a command such as `cargo xtask measure` runs whatever the branch's `xtask` is. Allow a host
stage only for trees you trust, and prefer to give it to the gate role (your own merged code).

## Stages on a Mac

A stage with `os = "macos"` runs on a Mac runner, with that Mac's own tools. It has no container, so it names no
`toolchain`: a stage with both is refused. A Mac runner gets no keys.

The pass record of such a stage names the Mac's tools: the macOS version, the developer directory, `clang`, the version
of the Command Line Tools, the Homebrew packages and the toolchains in the runner's folder. The job goes only to a Mac
with those tools. A pass on Linux never answers a Mac stage.

drgnx records a pass of a Mac stage only when all your Mac runners have the same tools. It records none when two differ,
when one has not answered a probe yet, or when one does not report its Command Line Tools version. The stage still runs,
and the check says why no pass is recorded. `jobs green` does not find such a stage green.

A Mac has no containers, mounts or overlays. drgnx refuses a Mac stage that names `git`, `inputs`, `uses` or
`outputs-mode = "scratch"`. Each output folder is a link at its path in the job's source. The report is read from the
path that the stage writes.

A Mac stage cannot write its tree: it writes its temporary folder and its output folders. A build tool that writes a
lock file or a build folder into the tree fails there: commit the lock file, and point the build folder at an output
folder or at `$TMPDIR` (`CARGO_TARGET_DIR="$TMPDIR/target"`).

A Mac does not do the things in this list. The job's log has one line for each one that the stage asks for:

- a jobserver (the command keeps its own jobs flag);
- `tmp-disk`, and a disk limit for the job;
- `stall`, `silent` and CPU time limits (the time limit still stops the job);
- progress, and a unit name read from the command;
- a kept cache: each cache of the stage starts empty in each job.

## Presets

A stage may name a `preset`: a toolchain's defaults as data. A preset gives its stages the environment (`env`), the
build-output folders the tool writes (`[outputs.NAME]`: its `path`, how a borrowed folder reaches the tool through
`point` as an env var or a bind mount, whether the tool trusts mtimes, when reuse is safe, how to trim), the variable
that sets a cache's own size limit (`size-env` in `[caches.NAME]`, such as `SCCACHE_CACHE_SIZE`: the runner sets it to
the cache's share, in MiB, for a cache of that name that the stage uses), how its units are listed and selected
(`[units]`) and how its results are read (`parser` and `report` in `[results]`). A stage's own fields win over its preset's, field by field, and
the resolved preset is part of the stage's key: a change to a preset is a change to the key. A stage whose `parser` is
`exit` reads no report of its preset: the exit code decides, so the report is not looked for. A stage with another `parser`
than its preset's (a `regex:` over its log) has no report either: its rows come from the log. A stage with a `select`
reads its rows with its own `parser`, or else with its preset's. A stage with no `select` reads its rows when it names a
`parser` or an `expect = { min-ran = N }` itself; a build of a preset that has a report does not.

A stage whose rows are read passes only when it ran at least one (`min-ran = 1` is the default; `ran 0 rows, expected at
least 1`). When a filter named no test, `summary.txt` says ``STAGE: no test ran with the filter `F` ``. Two stages have no
default: one of several that got the same filter (a shard may have no test of it), and one that may run a part of its
units (a unit may have no tests). With `exit` the tool's exit code must say it. A preset cannot make an exit code for "no
tests" a pass: `pass-exits` is refused. A stage that names no preset uses `plain`, which adds nothing.

A preset also gives:

- **`tools`**: the programs that every stage of the preset needs in its image (see "Defaults, tools and wall time").
- **`[caches.NAME]`**: `kind`, `env`, `sharing` (`locked`: one job at a time) and `tool` (the program that the cache needs in
  the image). A stage's `caches` replaces the preset's list (`caches = []`: none), and may name a cache that only the preset
  declares. When the pack declares it too, the pack's fields win, and `env` merges variable by variable. **A stage that
  writes no `caches` gets only the preset's caches that need nothing of the image**: `gocache`, `ccache` and `zig-global`,
  and not one whose variables the stage sets itself. Two kinds are left out until the stage names them, and
  `jobs pack show` lists them with the line to write:
  - `sccache` (`tool = "sccache"`): it is the compiler's wrapper, so with no `sccache` in the image every build fails. Write
    `caches = ["sccache"]` when the image has it.
  - a `packages` cache (`cargo-home`, `npm`, `pnpm`, `yarn`, `gomodcache`, `uv`, `pip`, `gradle-home`, `m2`): its folder
    takes the place of the image's own packages, and a job with no network cannot fill it. Name it only for a stage that
    does not need the packages of its image; to fetch packages, use `deps = true` ("Fetching what a stage needs").
- **`jobs-env`** (a variable, or a list) and **`jobs-flag`** (words): how the tool gets the job's count of cores. They are
  used when neither the stage's `run` nor its `env` names `{jobs}`, and a variable that the stage or its toolchain sets is
  left as it is. A preset with `jobserver = true` (`cargo`) gives no count: the tool follows the machine's jobserver.
- **`point = { flag = [...] }`**: words that name an output folder (`{dir}`) to the tool, used when `run` does not name
  `{out:NAME}`. These words and those of `jobs-flag` go after the stage's own words, before a lone `--`, and only when the
  stage's first word is one of the preset's `tools`. For any other command, such as a script, the stage is refused with the
  words to write. No built-in preset uses a flag.
- **`unit-from-argv`**: how the memory peaks name a process.

`name` in `[units]` (or in a stage's `units`) and `unit` in `[results]` are refused: a row's unit is always the text before
`::` in its name. Remove them. Only a check that uses that stage or preset is refused; `jobs pack lint` names the line.

Built in (one file each, shipped with the hub):

- `cargo`: one reused `target` folder through an env var; units from the workspace's path dependencies.
- `npm`, `pnpm`, `yarn`: a reused `node_modules` (a bind mount), only when the lockfile's hash matches; units from the
  workspaces.
- `go`: no output folder (the build cache is the output); the count in `GOMAXPROCS`; units from the package list.
- `python`: a reused virtual environment, reused only for the same lock files. The count is in
  `PYTEST_XDIST_AUTO_NUM_WORKERS`, which pytest-xdist reads only for `-n auto`: write `-n auto` in `run`, or pytest uses one
  process.
- `gradle`, `maven`: the build folders per module, no mtime trust; the project is one unit. The image needs `java`, not
  `gradle` or `mvn`, so `./gradlew` and `./mvnw` work.
- `cmake`: a reused build folder, mounted at `build` (write `cmake -B build`); the count in `CMAKE_BUILD_PARALLEL_LEVEL` and
  `CTEST_PARALLEL_LEVEL`.
- `zig`: two reused folders, mounted at `.zig-cache` and `zig-out`, where zig writes with no flag.
- `plain`: nothing, results by exit status.
- `dotnet`, `git`, `files`: no output folder and no stage defaults; they exist for their `[fetch]` table (see "Fetching
  what a stage needs").

A project adds its own under `.drgnx/presets/NAME.toml` (same schema); one of the same name as a built-in wins and
`jobs pack show` lists it. Adding a language is adding a file.

### Who changes a pack

The pack and the project's presets decide which commands run on your machines. An agent's change of
`.drgnx/jobs.toml` or `.drgnx/presets/NAME.toml` through the hub (`tx commit`) is a `code.ci-config` change, as of a
shell script: under the Balanced permissions you get a card that names the files, and nothing is written until you
allow it. A branch that changes one asks you again at its merge. A paired chat never writes them. An agent's own edit
tool in its own worktree does not ask at the write; the merge asks.

A cargo configuration (`.cargo/config.toml` or the older `.cargo/config`, in the tree or in any folder of it, and a
`.cargo` folder or link) can name the program that runs a build, so it asks in the same way. So does a toolchain file
(`rust-toolchain.toml` or `rust-toolchain`, in any folder), which can name the toolchain that runs a build.

### Reused output folders

What a build leaves in the output folders that its preset declares is kept on the runner as the **result** of that build. A
result never changes. The next build of the same stage starts from the newest result of its share, so the tool rebuilds only
what changed (a gate never reads what an author built, and an output tied to lock files is read only for the same lock
files). Any number of jobs start from one result at once, and no job waits for another one's folder.
A stage that must always build from scratch sets `outputs-pool = false`. A job with keys always gets fresh folders.

Stages whose builds are alike can name one `outputs-share = "NAME"`: a build starts from the newest result that a stage of
the same NAME left, so it compiles only what its own stage adds. A stage that names no share is its own share. drgnx's
`build`, `nextest` and `doctest` share `compiled`; `clippy` and `check` share `metadata`. `jobs why` names, for each attempt,
the result that it started from.

`outputs-mode` is an old key: this version still reads it and says so in one line, and the next version refuses it. With
`outputs-mode = "scratch"` a stage starts from the newest result of its share and leaves no result. Write
`outputs-from = "STAGE"` in its place (below); from an artifact, remove it.

`after = ["STAGE"]` on an artifact: the artifact is built after those stages, and each stage that uses the artifact needs them
too. `after` is for artifacts only, and it never changes an artifact's key.

**Start from a build.** `outputs-from = "STAGE"` on a stage: it starts from the result that STAGE of the same check
built, and from no other. It needs STAGE, so you do not write `needs` for it. Both stages keep `outputs-pool` and use one
toolchain, and STAGE itself starts from no other stage. The stage runs on the machine that has the result. When the result is
lost before the stage starts, the build runs again as the stage `STAGE-again` of the check (at most
`jobs.sizing.build-again-max` times, then the stage ends as `infra` with each reason). A stage with `outputs-from` is not
expected to compile: when its tool compiles, the runner stops it and it runs one time more as a build. Write
`may-build = true` beside it when the stage must compile a part itself. Neither key changes the stage's key.

A preset says how the tool stops, in `fresh-only`: a script that runs the stage's command as its arguments, where the
runner sets `DRGNX_NO_COMPILE=1`. It stops the tool before the first unit that is not fresh is compiled, and the last line
of the job is `drgnx: not fresh: UNIT: REASON`, with a red exit. Only notes of the runner itself can follow that line. The
result cannot serve this stage, so it counts as lost and no job gets it again: the next check builds again. The `cargo`
preset does it for every command that makes cargo compile (`build`, `check`, `clippy`, `test`, `nextest`); what a test
builds itself is not stopped.

**Build scope.** `scope-from = "STAGE"` on a stage makes `{scope}` in its `run` the packages that the selector of STAGE
names (`-p A -p B`), or `--workspace` when it names none or the check is a gate; `scope-features = { PKG = ["PKG/feature"] }`
fills `{scope-features}` with the features of the packages in the scope. The rule is in docs/develop/ci.md, "Build scope".

**Stop at a compile error.** `compiles = "WORD"` on a stage says that it compiles the same code as each other stage with the
same WORD. When one of them ends red because the tree does not compile, the others of the same check stop, or do not start:
their result is the same. `jobs why` says `not run: the tree does not compile` with the stage and the job that found it. A
stopped stage is not red, makes no pass record and is no evidence for a task; the check as a whole is red (exit 1). A stage
that needs the red one does not start and ends in the same way, in a gate too. Nothing else stops in a gate, which shows
everything in one run, and nothing stops for a lint or for a test that fails; a job that another check waits for goes on.
Give code for another platform another WORD.

A preset says how a job shows this, in `[results]`: `compile-errors` is a list of plain words, and the last line of a red
job must hold one. The `cargo` preset writes that line in `used-report`, so for a stage with `prune = true`; a stage without
it never stops another, but another can stop it. Clippy ends in the same way for a lint and for a compile error, so for
clippy the line needs an error with a code (`error[E0432]`); a syntax error has no code and stops nothing.

**Removing what a pass did not use.** A stage that builds everything it ever builds in its folder sets `prune = true`
(it needs a built-in `preset` that says how its tool reports the units it used, and a `run`). The stage then runs its own
command through the preset's `used-report`, so no project pack carries the script. When the job passes, the runner
removes from the folder the units the tool did not use, counts the bytes (`jobs why`: `freed 412 MiB of units it did not
use`), and keeps the rest. A job that failed removes nothing. Do not set it on a stage that builds a part of the project
each time (a row of a split): the next job would find its units gone. The cargo preset does this for `cargo build`,
`check` and `clippy` (`used-units`, the 16-digit unit hash in `debug/deps`, `debug/build`, `debug/.fingerprint`); a
command of any other `cargo` subcommand runs as it is. Cargo names a program, an example and a C library by a path with no
hash, so the preset finds the unit by its fingerprint. When it finds none, the log says `drgnx: no unit of FILE is known, so
this job removes no unit`, and nothing is removed.

No job holds memory it does not use: the machine's controller counts what its jobs need now and the growth still to
come of its young jobs (`free for jobs`, [jobs](jobs.md), "How a job is sized").

A stage reaches its output folders through its preset (the `cargo` preset sets `CARGO_TARGET_DIR`), or by name with
`{out:NAME}`. `{build}` and a bare `{out}` are an artifact build's own folders: a stage that names one is refused with
its line. If a runner still meets a placeholder that is not set for the job, the job ends `infra: pack`, which never
counts against the runner.

A command in a language with braces of its own (JavaScript, a shell, Go's templates) can hold text that reads as a
placeholder: a lower-case word in braces, also after a `$` (`${name}`). Write each literal brace twice there: `${{name}}`
gives the command `${name}`, and `{{{{.Dir}}}}` gives `{{.Dir}}`. `${HOME}` and `{1,2}` are no placeholders and stay as they
are. A word that is no placeholder of drgnx, or one that may not stand there, is an error of `jobs pack lint` with its line. A
runner could not start such a job, so a check that uses the stage (by its name, by `needs`, through a pipeline or the gate) is
refused with the same words before anything runs. The same holds for an artifact, a toolchain, a cache or a preset of your own
that such a stage uses. The other stages of the pack work as before.

## Recorded keys: `trace` and `facts` (format 2)

**Off until after v1.** A stage or an artifact with `trace = true` is an error of `jobs pack lint`, "recorded keys are off
until after v1: remove `trace = true`". A check that uses it is refused with the same words; the other stages of the pack
work. `trace = false` and `facts` stay valid. Remove the line, and give the stage its declared keys if it needs any. An
older branch whose pack still has the line is refused too: merge the newer pack into the branch, then check it again. This
section says how recorded keys will work when they are on.

A pack of format 2 (`jobs = 2`) may set two keys on a stage.

- `trace = true`: the runner records the files each unit of the stage reads, and the hub keeps a manifest for each unit
  that passed. The manifest is the unit's pass record: the stage has no declared key (see [jobs](jobs.md), "Recorded
  keys"). `jobs check` and `jobs reads` show which units have no record and why. The stage's preset needs
  a `[trace]` table (the `cargo` preset has one), and the stage is not on the `timing` lane: the recorder's cost is in
  the numbers it would measure. An artifact may set `trace` too.
- `facts = ["kernel", "gpu"]`: machine facts that are inputs of the stage's results and are no files. The facts are
  `kernel`, `cpu`, `memory` and `gpu`. A stage names only the facts its tests depend on; a fact it does not name is a risk
  that it accepts.

A preset's `[trace]` table says how a recording maps to the preset's units: three commands that print the tables
`EXE<TAB>UNIT`, `HASH<TAB>PACKAGE_DIR<TAB>DEPFILE<TAB>BUILD_OUTPUT` and `UNIT<TAB>COMPILE_HASH` (the stage's script writes
them, because the container ends with its command; the script also writes `compile-exes.tsv`, `EXE<TAB>HASH` of the
programs that run a build script, `outputs.tsv`, the artifacts that the build step names, and `output-units.tsv`,
`PATH<TAB>HASH` of each program that the build step made: a unit that runs a program of a compile unit outside its own
closure is incomplete), and these patterns:
`compile-from-argv`, `compile-exe`, `build-script-from-exe`, `rerun-if-changed` and `build-step`, and a list
`probe-roots` (optional: folders at the top of the file system where the tool looks for its config in every parent folder
of the tree; a stat of an absent file there is no escape). The hash of a unit is
the hash in its file names (`-C extra-filename`), the one that a compile's argv carries. `compile-exe` says which program
is a compile: an `sccache` client has the compile's argv and runs no compile on a cache hit, so it is not one. A change
of the recorder, or of a `[trace]` pattern, changes the fixed part of every key: old records are no longer found.

Risks that a recorded key accepts, by design: the wall time (the recorder adds a cost to each call it watches), the
hardware facts that a stage does not name, kernel settings and live kernel patches (a `sysctl` such as
`kernel.yama.ptrace_scope` or `user.max_user_namespaces` changes no fact: the facts are read when a runner says `hello`
and when a job ends, and a fully cached stage runs no job, so it never sees such a change; a test that depends on one
must name `kernel` in `facts` and the change must come with a reboot), and the environment. A compile unit sees only the container's environment and
the values that cargo sets from files it reads. The container's environment comes from the stage's `env` (it is in the
stage's entry hash), the image (in the toolchain key) and the runner's own constant variables. So the fixed part and the
files that a unit read decide it. The named risk: a change of a runner's own constant variable (for example
`GIT_NO_LAZY_FETCH`) moves no key; the job's deadline variable changes with each job and must not change a result. The
assumption is that a unit with the same read contents and the same fixed part reads the same paths and gives the same
result.

A tree file that a stage's `run` names (a script, a config) is part of the key of every unit of that stage, whatever
the stage's `inputs` say. The rule is generic: any argv word that is the path of a file in the tree counts; words that
name no file (`bash`, `--`, `{rows}`) add nothing.

A pack of format 1 that sets `trace` or `facts` is refused with "`trace` needs `jobs = 2`".

## Output keys: `keys = "output"`

**Off until after v1.** A pack that sets `keys = "output"` is refused: "output keys are off until after v1". Leave `keys`
out, or set `keys = "declared"`. This section says how output keys will work when they are on.

A stage with `split = "units"` can key each unit by what the build made for it, in place of the declared keys
(`key-paths`, `key-whole-tree`, `key-ignore`, `inputs`). Set `keys = "output"` (the default is `"declared"`). The unit's
key holds the stage's fixed part, a scheme version, the digests of the programs that the build made for the unit and the
files of the unit's **view**: what its test processes can read. A test that reads a path outside its view gets `ENOENT`,
and the failure names the view, so a wrong hit cannot happen.

The stage keys:
- `build = ["cmd", ...]`: the build step of the job. It runs first, in the job's container; when it exits with a code that
  is not zero the job is red. It is needed with `keys = "output"`. The preset's `executables` command runs after it and
  lists the programs. Both run before every run of the stage, also a filtered one and one that gets no record: the run
  step starts the listed programs and builds nothing.
- `view-extra = { UNIT = ["path", "out:path"] }`: more entries in the view of one unit. A plain path is a tree file or
  folder; `out:path` is a file of the output folder (a program that a test starts). A test that needs a file that its
  view does not show fails with `ENOENT`: add the file here.
- `view-extra-all = ["path", ...]`: the same for every unit.
- `view-git = ["UNIT", ...]`: the units whose tests read git; the commit id of the job's tree is in their key.

By default a unit's view holds its own folder, the stage files (the preset's `stage-files`, and each argv word of `build`
and `run` that names a tree file), its own test programs and the programs of the units it depends on that are no tests.

`pack lint` refuses, on a stage with `keys = "output"`: `key-paths`, `key-whole-tree`, `key-ignore`, `key-extra-deps`,
`key-extra-files`, `key-global-dirs`, `inputs`, `trace = true` and a `[gate] max-age` of the stage; a missing `build`; and a
preset with no `[unit-keys]` table. On a stage with `keys = "declared"` it refuses `build`, `view-extra`, `view-extra-all`
and `view-git`. A value of `keys` other than `declared` and `output` is refused.

A preset gives the facts, in its `[unit-keys]` table (the `cargo` preset has one): `executables` (the command that prints
`UNIT<TAB>KIND<TAB>PATH` lines after the build), `lists` (the folder that this command writes for the run step; the
runner removes it before each build, so a run never starts the programs of an earlier job), `stage-files`,
`view-hook` (`{ env = { ARCH = VARIABLE } }`: the variable that makes the tool start each test through the view program)
and `view-skip-args` (the arguments of a test listing, which runs with no view).

drgnx's own `nextest` stage is the example. Its two steps are two scripts: `build = ["bash",
"test/jobs/nextest-build.sh", "--locked", "--features", "..."]` builds the test programs and nothing else (the preset's
`executables` command then lists them and writes the binary list and the metadata under `$target/drgnx-view`), and
`run = ["bash", "test/jobs/nextest-run.sh", GRAMMARS, MODELS, "--", "{rows}"]` runs nextest from those two files, with
no build. `view-extra = { xtask = ["."] }` shows the xtask tests the whole tree, since they read the sources of other
crates. The stage switches from `keys = "declared"` to `keys = "output"` only after the proof runs.

## Pass records

A stage that sets `split = "units"` has one **pass record** per unit (a crate, a workspace package, a Go
package): "this unit of this stage passed at this key". The units
come from the preset's `[units]`, or from the stage's own `units = { command, reader }` (`dialect` too: how a
run is limited to some units). The stage's own table replaces the preset's whole, so
a stage that writes one names its `dialect` there too. A stage with `split = "units"` that has neither is refused. The
`gradle`, `maven` and `python` presets have no command that lists units, so there the stage writes its own.

**A pass needs evidence; an empty set is never evidence.**
- A listing that fails, or that names no unit, makes the stage red: `summary.txt` says `STAGE: listing failed: WHY` with
  the command's error output, and the stage's command does not run. In a listing that is a pipe, set `pipefail`: without
  it a first program that fails gives an empty or short list, and its exit code is lost.
- A listing has no network, also when its stage has `hosts`: it runs in the stage's container with the network off. Only
  the listing of a host stage runs on the machine itself. A command that must download something to list fails there.
- The key of each unit holds the set of the listed units. A unit that a listing loses makes the stage run again.
- When no unit has a record, the stage runs whole, with no selection of units.
- When the report has tests of a suite that no listed unit owns, the run records nothing and says "the report has tests of
  X, which the listing does not name". Its verdict does not change, but `jobs green` does not find it green. A unit owns
  the suites whose name is the unit's name, alone or with `::` after it. When the listing names one unit, that unit owns
  every test of the report, whatever its suite is called: one that fails leaves the unit with no record.
- A unit with no tests is recorded as empty, apart from a unit whose tests passed. `summary.txt` names the empty units and
  says how many tests ran and how many the records of the other units hold. When only empty units changed, the stage runs
  the unit with the fewest tests beside them, so that the test tool has a test to run.
- A stage that lists its units has no `trace = true`: the pack is refused.

- The key of a unit is a hash of the stage and its options, the toolchain's identity, the keys of the artifacts the stage
  uses, the architecture of the machine that ran it, the stage's resolved entry, the stage's global files (those outside every unit's folder), the unit's own files and those of the units it uses. Files
  the stage's `inputs` do not name, and files matching `key-ignore`, never enter it. A changed or untracked file counts
  by its content. The pack file (`.drgnx/jobs.toml`) is in no key unless the stage's `inputs` name it: the stage's own
  resolved entry is in the key, so an edit of another stage's entry moves no key. A unit whose tests read the pack file
  by path needs `key-whole-tree`, else a pass record hides a red that only the edit of the file causes.
- Extras for what a lister cannot see: `key-extra-deps` (`[unit, uses]` pairs), `key-whole-tree` (units that depend on
  every file), `key-global-dirs` (folders that are global even under a unit) and `key-extra-files`.
- On a traced stage (`trace = true`, "Recorded keys" above) a unit's keys are the files it read, so the declared-key
  settings `key-ignore`, `inputs`, `key-extra-deps`, `key-extra-files`, `key-global-dirs`, `key-paths` and
  `key-whole-tree` have no use there, and `pack lint` refuses each ("its keys are the files that each unit read"); an
  artifact's `inputs` stay. A `[gate] max-age` that names a traced stage is refused too: a traced stage's record holds
  until a file that it read changes. `key-paths` and `key-whole-tree` stay on untraced stages, until the first traced
  gate passes.
- On an output-keyed stage (`keys = "output"`) a unit has two records. The first is at its tree (a hit skips the whole
  build). If it misses, the build runs once and the unit's key is made from what its tests can see: its folder, the
  stage files, its own test program and the programs it uses, and the files you add with `view-extra`,
  `view-extra-all` and `view-git`. The unit runs only if that second record misses. A unit that cannot be keyed (its
  program cannot be listed or hashed, the view cannot be made, the runner makes no views) runs and records nothing; a
  runner that makes no views uses the tree record only.
- Only units without a record run. A stage whose units have no selection `dialect`, whose `run` has no `{rows}`, or that
  sets `split-select = "all"` (cargo's clippy and build: feature unification), runs whole and records every unit that had
  none when it passes.
- A red run records nothing, because many tools stop at the first failure: a unit whose rows all passed may have tests
  that never started. `keep-going = true` on the stage says that its command runs every test also after a failure. Then a
  red run records the units that have passed tests and no failed one. It never records a unit with no row, and it records
  nothing when a test failed that no listed unit owns.
  **Nobody checks this claim.** If it is false, a unit gets a record although some of its tests did not run, and later
  checks skip it: a fault in one of those tests stays hidden until the unit's files change. The tools:
  - nextest stops at the first failure by default: give it `--no-fail-fast` before you set `keep-going`;
  - `cargo test` stops after the first test program that fails: give it `--no-fail-fast` too;
  - `go test` runs on after a failure, unless you give it `-failfast` (then it starts no new test).
- Records are written only when the job ran to its end, a pass or a red (never after a timeout, an out-of-memory kill, a
  crash, an eviction or an infra stop), and only from rows your own runners gave: a job whose result holds a row from
  a shared or cloud runner (its first attempt, lost before the rest reran on yours) records nothing. A
  gate's `max-age` (`[gate] max-age = { deny = "24h" }`) makes older records count as missing. (The stage key
  `record-max-age` is gone: `pack lint` refuses it and names `[gate] max-age`.) Records unused for 14 days are dropped
  daily; `drgnx jobs records prune` does it now. `drgnx jobs records forget STAGE` drops all records of one
  stage at once, whatever their age.
- `--fresh` ignores the records and still writes them. A stage filtered with `STAGE=ROW` is never skipped and never
  recorded.
- `key-paths` makes a unit's key narrower than its folder's closure. It maps a unit to the path prefixes it claims
  (`key-paths = { records = ["test/conformance/records"] }`): a unit's key then covers its own folder, what it claims and
  every file nobody claims, and not what another unit claims. An edit to a claimed file reruns only its unit; an edit to
  an unclaimed file reruns every unit (a unit is one folder of scenarios, for example). A stage with no `key-paths` keys as
  before. A stage with
  `key-paths` also keeps one whole-tree record (unit `.`, keyed on every input, claimed or not), written by a green run
  that recorded every unit; `jobs green` asks for that record and never for a unit's. A gate check that finds it
  missing runs every unit.
- The `[gate]` (`stages`, `max-age`) is what `drgnx jobs green` asks the records about ([jobs](jobs.md)).

## Your own overlay

The project setting `jobs-overlay` names a folder on your machine with its own `jobs.toml`. Its entries are added to the
repo's pack, and one of the same name replaces it. A job from the overlay runs only on your own runners: the overlay's
files never go to a cloud or shared machine.

## Gates read the base

An author's run reads the pack from your tree as it is. A gate reads it from the base commit, so a branch cannot loosen
its own gate.

## Not built yet

Matrices, sync, sparse checkouts, shards, bisect, the `ktap` parser, macOS stages and git-URL inputs are
reserved: a pack that uses one is refused with "not built yet (after launch)" and its line.

## drgnx's own pack

drgnx builds and tests itself with this file: `.drgnx/jobs.toml` in this repository. Its toolchain is an `image` artifact
(the container `test/container/Containerfile.rust` builds, keyed by the files its tag hashes), `CARGO_HOME` and sccache
are named caches, and the stages are `fmt`, `clippy` (every feature, `--all-features`: the one type-check, the same on
every machine), `build`, `nextest` (the `junit` parser, its report from nextest's
`ci` profile in `.config/nextest.toml`, and `select = "args:--filterset={?class:binary_id(={class}) & :?}test(={test})"`),
`doctest`, `deny`, `xtask`, `bundle` (the runner bundle for the musl target, `xtask/runner-bundle.sh --arch x86_64`: a
change that breaks that build is red; it is in `full`, not in the gate), `ship` (clippy `-D warnings` over the shipped packages for both musl targets), `registry` (the wire registry's test), `workflows` (the workflow files' check, with its tools from the `workflows-tools` fetch), `workspaces` (clippy over each workspace of its own below `crates/`: the fuzz targets, the plugin fixtures and the template), `measure` (the timing lane) and `bench-text` (the text-tree benchmark, on the timing lane). `full` has every stage but `measure` and `bench-text`. Every stage that runs cargo names the `cargo` preset, so its
`target` folder is a pooled output that stays warm between runs. No stage but `fmt` has a network: the stages that build
set `deps = true` and read their crates from the `deps-cargo` fetch; `deny` reads the advisory database from the
`deny-data` fetch; the grammars are built from the `grammar-sources` fetch (`.gitlinks`, the packs' own pins), and the
models are the `test-models` fetch (`.github/ci/models.files`, the `files` preset). A test keeps each list equal to the
pins it copies. The stages that compile give `-j {jobs}`
and no `mem` and no `cores`: the runner sizes them from their own runs. Two pipelines: `quick` (`fmt clippy build`) and `full`. It names no machine; the timing stage's island is the `{island}` the runner fills in, and anything that pins a
stage to one of your machines goes in your overlay (`drgnx jobs pack show` marks what the overlay adds or replaces).
Run it with `drgnx jobs check WORKTREE quick` ([jobs](jobs.md)).

The pack is format 2. Recorded keys (see "Recorded keys" above) are for one stage, `nextest`, with
`facts = ["kernel", "gpu"]` (its sandbox, frame and embedding tests depend on both), but they are off for now
(`trace = false`), for two reasons. A loss of a process that belongs to no unit stops every unit of the stage from
recording, so a traced run records nothing. And the tests that install their own seccomp listener fail under the
recorder's listener. Until then `nextest` keeps its declared key: `key-ignore` for the documents, and `key-whole-tree =
["xtask"]` for the xtask unit, whose tests read the hub crates' sources and the pack file. With `trace = true` the declared
key goes: a unit's pass record is then the files its tests read. The conformance shards are not traced: one `domr`
process serves every group and writes no trace tables. The timing rows (`test/timing-rust.txt`) run in the `timing-rust` stage, on the `timing` lane, never
traced (the recorder's cost would be in their numbers) and in no pipeline; `measure` is untraced for the same reason.
`clippy`, `build` and the other stages keep their declared keys.

An artifact asks for runner features with `features`, as a stage does. The `hub-grammars` artifact asks for `sandbox`: its
script loads each grammar in the parse worker's sandbox, which a runner's container allows only with that feature. A runner
without the feature refuses the build with a typed reason that names the command to grant it
(`drgnx runner feature NAME sandbox on --project PROJECT`). One feature is for a stage only: `nested-containers` (a job
that runs its own containers, [Runners](runners.md)); the pack reader refuses it on an artifact. drgnx's `fleet` stage asks
for it: it runs the fake fleet in its own containers, in its own toolchain `ci-fleet`, with its images as the artifacts
`fleet-base` and `fleet-runner-image` (`test/runners/README.md`, "The fleet in a runner job"). It is in no pipeline and not
in the gate. Its `fleet-fixtures` stage is the same with one more image, `fixture-tools`: it runs small rust, node, go,
python, cmake and zig projects on the fake fleet.

## Fetch artifacts and networked stages

A pack entry may reach the network in two ways. Both need `hosts`, a list of allowed targets (`name:port`).

- A `fetch` artifact (`kind = "fetch"`) downloads dependencies into a tree. It takes `hosts`, `pins` and `config`
  (files read from the base commit), and `tree` (the paths it makes). A script that a step runs belongs in `pins`
  ([its content is part of your permission](#the-net-allow-class)). A fetch needs hosts unless its preset is `files`.
  A path your branch deleted (with `git rm` too, not yet committed) is absent from the fetch's tree, as in your worktree.
- A stage may declare `hosts` to reach the network itself. Such an entry holds no `key`, `host` or `features`.

Other keys of a fetch artifact:

- `refresh = "7d"`: the key includes the current period, so the tree is fetched again each period.
- `pinned = "none"` needs `refresh`.
- `key-toolchain = false`: the key leaves out the toolchain's image. Say it only when you know that the image cannot
  change the data the fetch gets (advisory data, a file download); then a new image does not fetch the data again. The
  default is `true`, because a package fetch that runs the image's own tool (its version) may get other files with
  another image. Only a fetch artifact has it.
- A use may say `at = "path"` (mount the tree read-only at that path) or `use = "cow"` (a copy-on-write layer, so a
  build may write into it).
- The files of an artifact are read-only (their modes too). A step that needs a tool to write in a copy of them makes the
  copy without their modes (`cp -R --no-preserve=mode`), never `cp -a`.

A job with `hosts` gets private caches and no pooled outputs. The runner deletes its caches when the attempt ends.
The runner checks `hosts` again, not only the hub.

## Fetching what a stage needs: `deps` and the `files` preset

A built-in preset may have a `[fetch]` table: how to fetch the dependencies of its toolchain with a network, and how a
stage then uses them with none. A stage that sets `deps = true` (or a table `deps = { pins = [...], config = [...],
tree = [...] }` to replace those lists, or `deps = false` to turn it off) gets, with no more lines in the pack:

- one fetch artifact for its preset, named `deps-PRESET` (`deps-cargo`; the name has no `:`, which a mount name may
  not have). All the stages of one preset share it: two stages whose toolchain, `pins`, `config` or `tree` differ are
  refused, naming the key;
- a use of that artifact, and the environment the preset says (`CARGO_HOME`, `CARGO_NET_OFFLINE`, ...). The stage's
  own `env` value wins;
- when the preset has a `prepare`, the stage's `run` is wrapped so that the preparation runs before it, and the stage
  needs a `run`.

**A fetch that the network failed is no red.** A preset's `[fetch]` table names `net-errors`: plain words that a line of
its tool's output holds when the network failed the fetch (git's `Could not resolve host`, npm's `ETIMEDOUT`, ...). A
failed step whose last lines hold one of them ends `infra: network: LINE`, and the next job that needs the artifact
fetches it again. Any other failure of a fetch is red, and a red fetch is final for its key: the hub never runs the same
build again for another stage (the key changes when its pins or steps do). A hand-written fetch `[[artifact]]` gets the
lines of the preset it names (`preset = "git"`), or names its own `net-errors = [...]`. Name them for each hand-written
fetch: with none, a network that failed once makes a final red. A fetch reaches its hosts through the job's proxy, which
answers 502 when a listed host does not resolve or connect (curl and git: `CONNECT tunnel failed, response 502`) and 403
when a host is not in `hosts`: list the first, never the second. `net-errors` is not in the key: a change of it builds
nothing again.

**A stage that writes the preset's lock file** gets a resolving fetch instead. A preset's `[fetch]` table may name
`lock-files` (cargo: `Cargo.lock`) and `resolve-steps`. A stage whose `writes` has a glob that ends in one of those file
names (`Cargo.lock`, `**/Cargo.lock`) uses the artifact `deps-PRESET-resolve`, not `deps-PRESET`. For cargo, the plain
fetch runs `cargo vendor --locked` and fails on a lock that is stale; the resolving fetch runs the same `cargo vendor`
with no `--locked`, on its own copy of the tree, for the root workspace and each workspace below it, so the stage that
makes the lock can start. Every other stage keeps `deps-PRESET` with `--locked`.

**The key of each fetch is what changes its packages.** `deps-cargo` only unpacks the crates that the lock files list,
so its `pins` are the lock files only (`**/Cargo.lock`), with no `config` and no `tree`: a manifest edit with the same
lock is the same artifact. The resolving fetch reads the manifests, the config and the target files (`cargo vendor`
does), so a preset gives it its own lists: `resolve-pins`, `resolve-config` and `resolve-tree` (cargo: the locks and
`**/Cargo.toml`, `.cargo/config.toml` and the toolchain files, and `src/lib.rs`, `src/main.rs`, `build.rs`,
`src/bin/*.rs`). A preset that gives none uses the locked fetch's lists for both.

**`{prev}`: the earlier folder.** A fetch's `steps` (and only those) may name `{prev}`: the runner's read-only copy of
the newest earlier folder of the same entry that it holds (same project, same name, another key), or an empty folder
when there is none. The copy is the job's own (hard links), so a removal of the original during the job takes nothing
from it. `cargo` uses it: a crate whose vendored folder in `{prev}` has the same `.cargo-checksum.json` (the crate
file's own SHA-256) is copied, not unpacked, and the step prints `vendor: K kept, U unpacked`. The folder it makes is
the same, file by file, as a fetch with no earlier folder.

### A closure of packages: `closure` and `key = false`

A fetch artifact such as `deps-cargo` holds every package of the lock, so each change of the lock makes a new one, and
each artifact that uses it would get a new key with it. An artifact that builds only some of the packages names them:

```toml
[[artifact]]
name = "hub-grammars"
kind = "command"
preset = "cargo"
closure = ["ratatoskr"]
uses = [{ artifact = "deps-cargo", use = "cow", key = false }]
```

- `closure` is a list of packages of the preset's lock. The preset says how its lock is a graph of records
  (`[fetch.closure]`: the file, the array of records, the fields of a name, a version and the edges, the field that
  makes a record external, and the fields that fix its content; `cargo` reads `Cargo.lock`). The key then holds the
  external packages (name, version, source, checksum) that a walk of the edges from those packages reaches. A member of
  the tree is walked but not listed: its code is the tree's. A lock change outside the closure keeps the key.
- `key = false` on a use says that the used artifact's key is not an input of the key: the artifact must be there when
  the job runs, but the `closure` is what fixes its sources. The artifact still has the whole lock for the resolve, and
  the tool checks each package against the lock's checksum, so a wrong view is a red build, not a wrong result.
  `key = false` needs a `closure` in the same entry.
- A root that the lock has no record of is a refusal that names it. The preset must be a built-in one with a
  `[fetch.closure]` table (a preset of the project's own cannot name a closure, as it cannot name `deps`). A stage has no
  `closure`: a stage's key holds its tree files, which change with every commit.

### The download list: `[fetch.list]`

A preset's `[fetch.list]` says how its lock files are a list of downloads (`cargo` has one). The hub reads the lock
files of the frozen tree (`files`, globs: `Cargo.lock` and the nested ones) and makes one `URL SHA256 NAME` line for each
external package: `array` is the array of records, `name` and `version` name a record, `source` is the field that a
fetched record has (a record without it is a member of the tree: no line), `registry` is the one value of `source` that
`line` can download, `checksum` is the field with the SHA-256, and `line` is the template with `{name}`, `{version}` and
`{checksum}`. Several locks give one union; a package with two sums, a package of another source (git, another
registry) and a registry package with no checksum are refused, by the package's name.

The fetch is then two steps in one job: the runner downloads the list itself, through a proxy of its own (the hosts of
the fetch; a package that the runner's store of files holds already is linked, not downloaded: a lock change fetches
only the new packages), and then the preset's `steps` run in the container with **no network** (for `cargo`: unpack the
crates into the vendored folder, then give every vendored file and folder one fixed time, so that a copy made again
does not make cargo run the build scripts that watch a vendored folder again). The resolving fetch (`deps-cargo-resolve`) has no list: it needs the network for the
resolver, and runs its own `resolve-steps`.

A stage with `deps` has no `hosts`: the network belongs to the fetch. `deps` needs a `preset` and a `toolchain`. A preset
of your own under `.drgnx/presets/` has no `[fetch]` use: the pack is read before the project's presets are known, so
a `deps` is refused unless the preset is built-in. (It is stricter on purpose: the set of hosts a stage may reach then
never comes from a file of the branch.)

| Preset | Shape | Pins | Hosts |
|---|---|---|---|
| `cargo` | `vendor` (the crates of every `Cargo.lock` downloaded from the list and unpacked offline, a `cow` CARGO_HOME; the resolving fetch runs `cargo vendor`) | `**/Cargo.lock` (the resolving fetch: also `**/Cargo.toml`) | `index.crates.io`, `static.crates.io` |
| `go` | `vendor` (`go mod vendor`, `-mod=vendor`) | `**/go.mod`, `**/go.sum` | `proxy.golang.org`, `sum.golang.org` |
| `python` | `vendor` (wheels with `pip download --require-hashes`, `PIP_FIND_LINKS`) | `requirements*.txt` | `pypi.org`, `files.pythonhosted.org` |
| `npm`, `pnpm`, `yarn` | `cache` of the package manager (`npm ci`, `pnpm fetch`, `yarn install`) | `package.json` files and the lock file | `registry.npmjs.org` (`yarn`: and `registry.yarnpkg.com`) |
| `maven`, `gradle` | `cache` (a local repository or user home; `maven` has `pinned = "none"`, so give its fetch a `refresh`) | `pom.xml`; the Gradle build and lock files | `repo.maven.apache.org`, `plugins.gradle.org` |
| `zig` | `cache` (`zig build --fetch`) | `build.zig`, `build.zig.zon` | `github.com`, `codeload.github.com` |
| `dotnet` | `cache` (`dotnet restore --locked-mode`) | project and lock files | `api.nuget.org` |
| `git` | `vendor` (a shallow fetch of each commit of `.gitlinks`, no `.git`) | `.gitlinks` | `github.com` |
| `files` | `vendor` (a list of files) | the list files you name | the hosts you name |

The `files` preset has no container step. Its artifact names list files as `pins` (`URL SHA256 [NAME]` per line, `#`
comments; `NAME` is plain words with `/` between them, and the URL's last part when absent). The runner itself downloads
each URL through its proxy, checks the SHA-256, and writes `NAME` into the artifact. A URL whose host `hosts` do not
cover is refused before any download. One wrong sum fails the whole fetch and leaves no file. A stage reads the folder as
`{art:NAME}`.

The commands of the presets other than `cargo` and `files` are written to the tool's documented offline flags. Check
them against your tool's version before you rely on a stage: a stage whose tool still asks for the network fails at
once ("an offline stage with a missing package fails fast"), it does not hang.

## The `net` allow class

`drgnx jobs allow` has a fourth class, `net`, beside `image`, `tool` and `host`. A `net` value is one of:

- an exact target, `name:port`;
- a suffix entry, `*.name.tld:port`. It matches names under the suffix at a dot boundary and the exact port. It never
  matches an IP literal. A suffix with fewer than 2 labels, a public suffix such as `co.uk`, or a suffix that covers a
  metadata name is refused;
- `NAME@HASH`: a networked entry by name and its hash: 64 hex digits, and `+` parts after them when the entry runs scripts.
  It lets one version of the entry, with one content of its scripts, reach the network.

`drgnx jobs allow PROJECT net '*.hf.co:443'` prints a warning on stderr for a suffix of fewer than three labels
(it covers every name under a registrable domain); the entry is still added.

A job whose hosts are not all on the list waits for the project's allow list, and its line in `drgnx jobs` and
`jobs why` gives the command for each host.

A networked entry that is new, or that is not the same as in the base commit, waits for `NAME@HASH` too. The line says what is
new (the entry, or the path of the script), against your last permission of that name or else against the base, and the hosts
that it reaches. This holds for an author and for a gate. A gate reads the entry from the base commit, but it runs the branch's
script, so it asks when the branch changed the script. Your permission for the author's run of the same content answers the
gate.

**What counts as a script of the entry.** A file of the tree:

- that a command names after an interpreter (`bash get.sh`, `python3 get.py`), also inside the text of `sh -c`;
- that stands after the shell's `.` or `source` in that text (`. get.sh`, also after `--` or an option that starts with `-p`);
  with another option directly after it, the `.` is a folder (`find . -name Cargo.lock`), and the file is data. When a word
  that is no file of the tree stands between them (`. $LIB -x get.sh`), nobody can tell, and the file counts as a script;
- that a command names, and that is executable or starts with `#!`;
- for a fetch, that `pins` matches and that is executable, or that `pins` names with no glob and that starts with `#!`.

A file that is not text counts as a script when one of these rules must read it. A link counts with the file that it leads to. All other files are data:
a changed lock file or pin list asks nothing. A script that is only data to your entry is asked about too when a command names
it and it is executable.

**What drgnx cannot see.** Name these files in `pins`, and make them executable, so that a change of them asks:

- a script that another script starts or reads (`. lib.sh` inside `get.sh`), when no command of the entry names it;
- a path that a command makes while it runs (`"$dir/get.sh"`);
- what a build tool runs from its own file (a `Makefile`, the scripts of a `package.json`).

A fetch whose step runs a file of the tree that neither `pins` nor `config` names is refused when the check starts: the fetch does
not get that file.
