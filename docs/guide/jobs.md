# Jobs

`ratatoskr jobs` is how you run and watch your project's builds and tests on your machines. It reads the project's
`.drgnx/jobs.toml` ([job packs](job-packs.md)) and starts each stage as a job the [runners](runners.md) place. Not to be
mixed up with `ratatoskr job`, which runs plan jobs (an agent working through a plan's tasks).

```
ratatoskr jobs                      # live jobs and machines, refreshed; --once prints one frame
ratatoskr jobs why J                # what job J waits for, and what that waits for
ratatoskr jobs log J [-f]           # J's log (-f: follow it until it ends)
ratatoskr jobs stop J
ratatoskr jobs --history STAGE      # how long STAGE ran on each machine, and its peak memory
ratatoskr jobs peaks [J] [--top N] [--over 3G]   # the biggest processes by memory peak, by command and unit
```

## Checks

```
ratatoskr jobs check WORKTREE [tag=NAME] STAGE... [--wait|--detach] [--out DIR] [--fresh] [--role gate]
```

A stage word is a stage of the project file, `STAGE=ROW,ROW` (only those rows, for a stage that names a `select`
dialect), or a pipeline (`quick` is `fmt clippy build`). The worktree is frozen once; every stage runs on that
snapshot, whatever you edit meanwhile.

- A stage that another check already runs on the same tree is **joined**: the answer says `joined job J (started by
  you at 13:46 UTC)`. An author's pass of the last day on the same tree is **reused**. `--fresh` runs everything again;
  timing runs are never joined or reused.
- `--wait` (the default) follows the stages and writes `summary.txt` (`STAGE rc=N`, `rc=no-result` for a stage that
  never reported) and one log per stage into `--out` (default `.claude/tmp/check/TAG/`). It exits 0 when every stage
  passed, 1 when one failed and 75 when one had no result. `--detach` starts and returns.
- A job that waits ten minutes is said so, once.
- `--role gate` marks a merge gate's run: the project file is read from the base commit, nothing is reused. Only you may
  ask for it; an agent's check is an author's.

## Green

```
ratatoskr jobs green WORKTREE|COMMIT [--run] [--tag T]
ratatoskr jobs records prune
```

`green` asks whether every unit of every stage in the project file's `[gate]` has a [pass record](job-packs.md#pass-records)
at that tree, each within its `max-age`. It prints `MISSING stage unit` for each that does not and exits 0 (green), 1
(something is missing) or 2 (it could not ask: no hub, no project file, no `[gate]`, or the tree's keys could not be
built, for instance because no check of the gate has run at this tree yet: run the check). A stage that was never
recorded is never assumed green. Give a worktree. `--run` runs only the stages with a missing record (a cached
check).

The pass records are not shared with the shell's result store (`~/drgnx-builder/results`): its keys differ, so the first
check after the flip runs cold.

## Other commands

```
ratatoskr jobs run [--light] [--machine M] [--mem MIB] [--feature F] --image NAME -- CMD...   # one container job
ratatoskr jobs pin add|rm ID | ratatoskr jobs pin list     # keep an artifact (by key) or a disk item through the disk guard
ratatoskr jobs artifacts [--kind K]                        # key, kind, size, holder, last use
ratatoskr jobs pack show [WORKTREE] [--overlay DIR]        # the project file; what your overlay adds or replaces
ratatoskr jobs pack lint FILE                              # file:line: reason, for each refusal
ratatoskr jobs retire NAME...                              # git worktree remove (never --force), then let go of its pins
```
