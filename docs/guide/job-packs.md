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
keep = { from = "{build}", paths = ["test-runner"] }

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

## Rows and parsers

A stage's `parser` is one of `exit`, `regex:PATTERN` (named groups `name` and `verdict`), `tap`, `junit`. Without
one the exit code decides. The runner knows no tool: a test tool's output is read as a JUnit report (most tools write
one, or have a reporter for it) or by a `regex:PATTERN` over its lines; the old `libtest` and `libtest-json` parsers are
refused with this advice. To run only some rows (a requeue after a lost machine), the stage names `select = "args:TEMPLATE"`
(one argv item per row: `{name}` is the row's name; the tool's own exact-match flag goes in the stage's `run` before the
argv item `{rows}`). The old `libtest-exact` and `nextest` dialects are refused the same way.

## Limits need a reason

`timebox`, `stall` and `silent` each need a `why`: a limit nobody explains becomes a mystery.

A job that sits at its memory cap with almost no CPU for five minutes ends as `infra: thrash` (not red, not rerun):
it is swapping its own pages, and more time would not help. Nothing to configure.

## Where `/tmp` lives

A job's `/tmp` is a memory-backed folder by default, which counts against its memory cap. A stage that writes a lot
there sets `tmp = "disk"`: `/tmp` is then a folder of the job's own on the runner's disk, removed with the job.

## Stages on the host

A stage with `host = true` runs on the runner's machine with no container (a benchmark that needs the real hardware).
It runs only on your own runners, and only after you allow it: `drgnx jobs allow PROJECT host STAGE`. Until then the
job waits and `jobs why` names that command. It may not use artifacts or keys.

## Presets

A stage may name a `preset`: a toolchain's defaults as data. A preset says which commands the image needs (`tools`),
the build-output folders the tool writes (`[outputs.NAME]`: its `path`, how a borrowed folder reaches the tool through
`point` as an env var, argv items or a bind mount, whether the tool trusts mtimes, when reuse is safe, how to trim),
its caches (`[caches.NAME]`), where `{jobs}` goes (`jobs-env`, `jobs-flag`), how its units are listed and selected
(`[units]`) and how its results are read (`[results]`). A stage's own fields win over its preset's, field by field, and
the resolved preset is part of the stage's key: a change to a preset is a change to the key. A stage that names no
preset uses `plain`, which adds nothing.

Built in (one file each, shipped with the hub):

- `cargo`: one reused `target` folder through an env var; the package registry and a compiler cache as caches; units
  from the workspace's path dependencies.
- `npm`, `pnpm`, `yarn`: a reused `node_modules` (a bind mount), only when the lockfile's hash matches; units from the
  workspaces.
- `go`: no output folder (the build cache is the output); a compiler cache and a module cache; units from the package
  list; `{jobs}` goes to `-p`.
- `python`: a reused virtual environment, reused only for the same lock files; `{jobs}` goes to `-n`.
- `gradle`, `maven`: the build folders per module, no mtime trust; units are the modules.
- `cmake`: the build folder through `-B`; a compiler cache.
- `zig`: the two cache and output folders through flags.
- `plain`: nothing, results by exit status.

A preset may also give `unit-from-argv`, a regular expression over a process's command line whose captures name the
unit it works on in `drgnx jobs peaks` (`cargo`: the crate and its kind; `cmake`: the source file). Without it a
process's unit is its first path argument.

A project adds its own under `.drgnx/presets/NAME.toml` (same schema); one of the same name as a built-in wins and
`jobs pack show` lists it. Adding a language is adding a file.

### Reused output folders

The output folders a preset declares are **pooled** on a runner: a job borrows a folder an earlier job built in, so
the tool rebuilds only what changed (a gate never borrows an author's folder, and a folder tied to lock files is
reused only for the same lock files). When every folder is in use the job waits, and `jobs why` says which output.
A stage that must always build from scratch sets `outputs-pool = false`. A job with keys always gets fresh folders.

## Your own overlay

The project setting `jobs-overlay` names a folder on your machine with its own `jobs.toml`. Its entries are added to the
repo's pack, and one of the same name replaces it. A job from the overlay runs only on your own runners: the overlay's
files never go to a cloud or shared machine.

## Gates read the base

An author's run reads the pack from your tree as it is. A gate reads it from the base commit, so a branch cannot loosen
its own gate.

## Not built yet

Matrices, sync, sparse checkouts, shards, bisect, fetch artifacts, the `ktap` parser, macOS stages and git-URL inputs are
reserved: a pack that uses one is refused with "not built yet (after launch)" and its line.

## drgnx's own pack

drgnx builds and tests itself with this file: `.drgnx/jobs.toml` in this repository. Its toolchain is an `image` artifact
(the container `test/container/Containerfile.rust` builds, keyed by the files its tag hashes), `CARGO_HOME` and sccache
are named caches, and the stages are `fmt`, `clippy`, `build`, `nextest` (the `junit` parser and `select = "args:{name}"`), `doctest`, `deny`, `xtask` and `measure` (the timing lane). Two pipelines: `quick` (`fmt clippy build`) and
`full`. It names no machine; the timing stage's island is the `{island}` the runner fills in, and anything that pins a
stage to one of your machines goes in your overlay (`ratatoskr jobs pack show` marks what the overlay adds or replaces).
Run it with `ratatoskr jobs check WORKTREE quick` ([jobs](jobs.md)).
