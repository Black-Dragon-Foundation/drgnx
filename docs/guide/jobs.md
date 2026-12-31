# Jobs

`drgnx jobs` is how you run and watch your project's builds and tests on your machines. It reads the project's
`.drgnx/jobs.toml` ([job packs](job-packs.md)) and starts each stage as a job the [runners](runners.md) place. Not to be
mixed up with `drgnx job`, which runs plan jobs (an agent working through a plan's tasks).

```
drgnx jobs                      # live jobs and machines, refreshed; --once prints one frame
drgnx jobs why J                # what job J waits for, and what that waits for
drgnx jobs reads J [--unit U]   # why each unit of J has a record or has none (recorded keys)
drgnx jobs log J [-f]           # J's log (-f: follow it until it ends)
drgnx jobs stop J               # J stopped; one still queued (an artifact's build too) never starts; one on a
                                    # runner that can't be heard stays stopping until the runner is back and told, or its grace ends
drgnx jobs --history STAGE      # how long STAGE ran on each machine, its p95 and its highest peak memory
drgnx jobs peaks [J] [--top N] [--cursor C] [--over 3G]   # the biggest processes by memory peak, by command and unit; one page of 200 (N up to 1000); the answer names the --cursor of the next page and how many lines follow
drgnx jobs disk [--days N]      # what the last days (30, or N fewer) say of each machine's disk, in plain words
drgnx jobs checks [--limit N]   # the open checks and the last ended ones, one row each, stage by stage
drgnx jobs debug WORKTREE STAGE[=ROW] [--config NAME]   # a debug session in a job of STAGE on a runner
```

## Checks

```
drgnx jobs check WORKTREE [tag=NAME] [full=1] [image=REF] [STAGE[@PRIORITY]...] [--wait|--detach] [--out DIR] [--fresh] [--image REF] [--role gate] [--priority urgent|gate|author|background]
```

`full=1` is `--fresh` (`full=0` is no flag, any other value is refused) and `image=REF` is `--image REF`: the words the
`drgnx-check.sh` shim takes. `--image NAME@sha256:HEX` runs every stage (and every artifact it uses) in that image
instead of the project file's; a reference with no digest is refused, and the image is part of each job's identity, so
a run in another image is never joined to or answered by a run in the project's. `prune` alone (`jobs check WT prune`)
prunes the pass records like `jobs records prune`, and `wincheck` is run on its own.

A stage word is a stage of the project file, `STAGE=ROW,ROW` (only those rows, for a stage that names a `select`
dialect), or a pipeline (`quick` is `fmt clippy build`). A stage named twice runs the rows of both (`conformance=a/*
conformance=b/*` is `conformance=a/*,b/*`); two different expressions (`nextest='test(x)'`) for one stage are refused.
The worktree is frozen once; every stage runs on that
snapshot, whatever you edit meanwhile.

- A stage that another check already runs on the same tree is **joined**: the answer says `joined job J (started by
  you at 13:46 UTC)`. An author's pass of the last day on the same tree is **reused**. `--fresh` runs everything again;
  timing runs are never joined or reused.
- `--wait` (the default) follows the stages and writes `summary.txt` (`STAGE rc=N`, `rc=no-result` for a stage that
  never reported) and one log per stage into `--out` (default `.claude/tmp/check/TAG/`). A stage's log is there as soon
  as the stage ends, so a red stage's log can be read while the others still run, or after you stop the check. It
  exits 0 when every stage passed, 1 when one failed and 75 when one had no result. When the tree does not compile, the
  exit is 1, also for the stages that did not run for that: such a stage has `rc=no-result` and the line `STAGE: not run:
  the tree does not compile (stage S)`, where S found it (`jobs why` names its job too). `--detach` starts and returns.
  When you use a tag (or an `--out`) again, the `summary.txt` of the earlier check goes at the start, with the log of
  each stage that it named. So a log in the folder is of the check that you follow, and a stage that did not run has
  no log.
  After the `rc=` lines, `summary.txt` has what the hub says of a stage, as `STAGE: WORDS`: its listing of units failed,
  no test ran with its filter, or its run made no pass record. For a stage that counts tests it says how many ran, as
  `nextest: 812 tests ran; 11188 tests in the records of 90 units; no test in 1 unit: mal`. A check
  with no stage has no result (exit 75), and the summary says that nothing ran; a pipeline with no stage is refused. Then
  it has the phase times of the check, one row for each line, as `phase WHO NAME
  start=EPOCH secs=S.S` (`start` is the time of day in seconds since the epoch, `secs` the length). `phase check check`
  is the whole check, `phase STAGE stage` one stage, and `phase STAGE NAME` each phase of that stage's job: the hub's
  (`queued`, `held-inputs`, `held`, `starting`, `running`, `stopping`) and its runner's (`checkout`, `outputs-borrow`
  with its part `outputs-probe`, the look at what the disk can share, `launch`, `setup`, `command`, `results-write`, then
  `outputs-release`). A job's result goes to the hub before the
  merge of its output folder's layer: the runner merges it after the result. A job that runs what that stage built (a
  follower) does not wait for that merge: it reads the build's layer over the folder. It waits ("the folder of its output
  waits for a merge") only while the merge runs, or while another job waits for the merge. A job whose
  stage shares that folder (`outputs-share`) and finds no other build of the share waits the same way while the
  folder merges or gets its write bits back, and starts from it when that ends: it does not build everything again in
  an empty folder. A job that waits for a folder is in the queue: it holds nothing on the machine, and another runner
  may take it. A newer runner may write a name that this client does not know; it is
  shown as it is. `jobs why` shows the rows of one job as `phase NAME start=… secs=…` lines. The container's start is
  part of `command` until the container reports ready, and the release of the output folders comes after `result.json`,
  so it has no row. `drgnx update` prints its steps the same way (`bundle-check`, `store-keep`, `hub-stop`,
  `hub-start`, `runner-copy`, `canary`) and adds them as `phases` to its `--json` report.
  The files a stage's `outputs` made (job-packs.md, "Stages that change the tree or make files") are copied to
  `OUT/STAGE/` as soon as the stage ends, with its log.
- `--wait` ends with the check's own result, or with exit 1 when every stage left waits for you alone (a `jobs allow` the
  project lacks, or a machine that refuses until you act): it prints each stage with the command that ends the wait, and
  writes the same lines to `summary.txt`. A stage held for an input whose build waits for you counts too, and its wait
  text (`jobs why`) names the build and the command. Run the command, then run `jobs check` again. It never gives up on a clock: a hub that is busy (it makes an
  artifact, it freezes a tree) answers late, and the command waits for as long as the hub's watchdog holds the hub
  alive. If the hub goes away, the command ends with exit 75 (no result) and says so; the check is in the hub's store.
  `drgnx jobs checks` shows where it stands. Run the same `jobs check` command again, without `--fresh`, to wait for
  it: the stages that still run are joined, so no second run starts. (The same wait holds for `jobs log -f` and
  `jobs green`.) Press Ctrl-C to stop waiting; the check goes on in the hub.
- A stage that uses an artifact runs where it is cheapest to run with its artifact present: where the artifact is,
  or where a copy or a build of it is faster than waiting (see [Runners](runners.md), "Artifacts go where the job
  runs"). While its artifact is made present, its row says `inputs: …`. If the machine that held it is gone, the stage
  waits for another way, never for that machine.
- A job that only you can place ends at once, and so does your check: this machine refuses it (an image build without
  `build-net` for its project, say) and every runner refuses it for a reason only you end (benched, a missing feature, a
  login, trust). The end names every machine with the command that ends its refusal: `local: not granted (drgnx jobs
  allow P build-net mine); desktop: benched (drgnx runner unbench desktop)`. With no runner
  at all it says `drgnx runner add HOST`. A runner that is only away for now (unreachable, draining) keeps the job
  waiting, and the wait names each machine the same way.
- A wait that may never be met ends after an hour (the setting `jobs.wait-limit`, in seconds: `drgnx settings set
  jobs.wait-limit 7200 --level user`; a change applies to the next wait), or after the job's own time box when that is
  shorter: a machine that never comes back, a priority that stays ahead, a refusal no card of yours answers. It ends
  as infra, naming each machine with when it was last heard from. A job queued behind others (a machine full, the
  head of the queue holding its room, a drain) waits as long as they run: each of them has its own time box, so the
  wait ends when they do, and the job then runs.
- The hub keeps every job in one store (`jobs.db`), so a restart reads back exactly what waited and what ran. The
  jobs queued when you upgrade to this store are not carried over: start them again.
- Waits are announced: `--wait` says why a stage waits when the wait starts, when its reason changes to another kind, and
  every five minutes while it lasts; a job that waits ten minutes is also said so, once. The hub keeps each job's waits
  (14 days) and `jobs why J` lists them: `waited 12 min for: …`. Waits of one kind that follow each other (a job offered and sent back
  again and again) are one line: `waited 3 s for: … (37 times)`.
- A runner asks for its jobs: a runner whose controller has room says so (a `pull`), and the hub gives it the first job
  in the queue's order that fits. A job that no runner can take yet waits with the words of the runner's state: `no room`
  with the need and what is free, the machine's ceiling for jobs when the memory is free but the jobs there may not take
  more (`needs 2091 MiB; the jobs there take 10500 MiB, and the machine's ceiling for jobs is 12288 MiB`), or the reason
  its controller holds (a pressure, a settle, a mode change). The job that
  waited longest (the head) is drained for on one runner only, after 6 s.
- One machine never runs two attempts of a job side by side. When the hub stopped an attempt there (you started the job
  again, the machine gave no answer, or it was away for so long that the job went back to the queue, and it comes back with
  the attempt still running), the job says `waits until its last attempt has ended there` for that machine, for 2 minutes at
  most. Another machine that is free takes the job at once.
- Each attempt has its own log. A job that goes back to the queue says `waits until the hub has put the log of its last attempt
  aside` for a moment. It stays there longer only when the hub's disk does not answer; you can stop the job meanwhile.
- No stage words: the project file's `default-pipeline` runs. A file without one asks you to name the stages.
- A stage ended because what it needs (an artifact, another stage) failed shows `setup rc=1` first in `summary.txt`, and
  the stages after it `rc=no-result`.
- `--role gate` marks a merge gate's run: the project file is read from the base commit, nothing is reused. Only you may
  ask for it; an agent's check is an author's.
- **Priority.** Each stage goes with one of four priorities: `urgent` (the scheduler's P1), `gate` (P2), `author` (P3) and
  `background` (P5). A stage takes the first that is set of: its own word (`STAGE@PRIORITY`, for example
  `conformance@urgent`, or the word of a pipeline that holds it, `quick@gate`), `--priority` of the request, its
  `priority` in the project file (its own, else `[defaults]`), and the role's: `gate` for a gate's check and `author`
  for an author's. A stage that another stage needs (an input build such as `deps-cargo`, a stage before it) goes with
  the highest priority of the jobs that wait for it. Your own connection may ask for `urgent`; an agent's session is judged by the permissions matrix row `job.urgent`, which is allowed for the manager under the Balanced and Autonomous presets and never for any other agent (never for every agent under Cautious), so a worker's check goes
  up to `gate`, and a project file may name `gate`, `author` or `background` only. A priority moves a job ahead in the
  queue; it never stops a job that runs. A stage that joins a job another check already started lifts that job to its
  own priority when that is higher. Waiting still ages a job up one step an hour.

## The live view

`drgnx jobs` (and `--once`) show each job's priority, and the worktree and the tag of its check, after its text
(`[gate, runners2, tag ad-gate]`), and each waiting job's place under it, in the order the scheduler reads: priority
first, then the shortest expected job (`3rd of 7 (priority gate, then shortest first); the head is x1h, it needs 8000
MiB`; fairness between projects moves a job a little at placement). The expected time of a job is the one on the
machine it waits for (the machine whose refusal holds it), and the head's need is what that machine said it lacks; the
list and the scheduler use one order. Under a machine it shows its notes: how much of a btrfs is unallocated (no job waits
for it; `runner disk` shows more, and the balance command when one is due). A job that waits for disk space says "the disk is below its
floor"; while a disk pass runs, it adds the step of the pass and how much it frees (`step 2, freeing 12.5 GB`).

When no machine can take a job because of a missing device, `jobs why` names each machine and what it lacks:
`desktop: no /dev/kvm; local: no /dev/kvm, gpu`.

A stuck job's stop leaves a report, `<hub state>/reports/<time>-<job>.txt`, and sends one notice that names the job, the
rule and the report. Under this machine the view also shows the parts of build results (each with its size and how
long it has been idle: `output part:JOB.1.target: 2048 MiB, idle 3d`). A job that runs in the hub's own process tree (a
session's, a sealed or keyed one, a server) starts only when this machine's runner `local` has room for it by its
controller's last state, the same room that runner gives its own jobs; while it waits, `jobs why J` names what the
controller says (its state, or the memory the job needs and the memory free for jobs). The laptop's own rules hold
(light jobs only, and no job on battery when you set that pause). `jobs why J` says when a job started on battery.

Your servers (a job you start with no time box) run on this machine at once and
take none of its job slots. They are jobs like any other: they show in the jobs list as running, waiting on you ("the
user stops it"), and `stop` ends them. After a restart of the hub or of its jobs service, a server whose process still runs is watched again; one
whose process is gone ends as infra (`the jobs service restarted: the server … was gone`), so you know to start it again.

`jobs why J` shows the wait chain, then the job's own lines: what it waited for and how long, its sizing, what its
output folders started from and its phase times. An ended job keeps those lines. A line such as `attempt 1 outputs:
target o1 (warm; the folder of its stage closest to its source; 3 files differ from what it was built from)` names the
folder the job built in and how far that folder's last build was from the job's tree; `cold` means that the folder was
new or empty.

A job that ended always says how. `jobs why J` names the reason and prints the last lines of the job's log, for a job
that failed on a step (`ended red: step 2 of 3 failed, exit 7`), a fetch artifact's download that did not reach its
hosts (`ended red: fetch failed (step 1 of 1, exit 6; hosts github.com:443)`), a tree that does not compile (`ended red:
the tree does not compile`), a stage that stopped, or did not start, because another stage of its check or a job it needs
found that (`ended stopped: not run: the tree does not compile`), a time out, a stop, a lost runner, an
infra end and the rest. The download of a fetch or an image artifact is a job of its own, kind `input`, in the list and
for `jobs why` like any job. The list never shows a job as running once the hub has ended it, even in the moment before
its summary is written, and a hub that starts again writes the summary of every job the last hub left ended without
one. A job whose runner cannot be heard shows `runner unreachable since 14:02Z`: its attempt runs on until the
runner's grace ends, then the job ends as `runner lost`.

When the saved data of one job is damaged, the hub still starts and the other jobs go on. The damaged job is not in the
list. `jobs why J` says `set aside`, with the reason, for that job and for a job that waits for it; the hub's log says it too.
The hub does not delete the damaged data. Stop a job that waits for it, because the wait does not end.

A running job whose stage names a test reader (`progress = "nextest"`, see "Rows and parsers" in the job packs guide)
shows how far its tests are: `120/400 tests, 2 failed`. `jobs why J` adds the tests that run slow, with `slow`, and the
ones on a retry, with `retry N`. Only tests that nextest calls slow show as running: it prints no line when a test
starts. A job that shows no life for `jobs.quiet-minutes` minutes (10 by default; a change applies at once) shows
`quiet since 14:02Z` in the list and in `jobs why J`. Life is CPU use above the guard's floor, new log output and test
progress; the hub reads each with its own clock. A job on this machine that no slice guards (a plain job with no
systemd slice) has no CPU reading, so only its output counts. `jobs history NAME` also shows the usual time, `p50 N min`:
the median of the last ten runs, from three runs on.

A stage that uses a compiler cache whose pack entry has a `stats` key (see "Caches" in the job packs guide) says how the
cache did: `jobs why J` prints `compiler cache: 812 hits, 40 misses (95%)` for the ended job. A job that used no cache, or
whose cache answered and missed nothing, prints no such line. The counts never change the verdict: a stats command that
fails, or prints what the reader cannot read, leaves the job with no counts.

### The checks list

`jobs checks` lists every open check and the last ended ones (`--limit N`, 1 to 200; the setting `jobs.checks-shown`
gives the default, 20). Each row names the check, who asked (a session's id, or `user`), its project, whether it is open
or ended, and the pipeline's stages in order, each as `name word`. The word is `pass`, `red`, `red-infra` (the machine
or the hub failed it, not the job), `running` (with a percent when its tests say it, and the seconds it has run),
`waiting` (with the seconds its history expects), `cached` (an earlier pass answered it) or `not-asked` (the check left
the stage out). A `*` marks the stages of the critical path: the chain of stages, by what each needs and how long each
takes, that sets the time of the check. The same rows are a change on the bus: a change of the job store names the checks
it opened or whose stages ended.

### This machine's switches

```
drgnx runner switch                                   # show them
drgnx runner switch --battery-ok on|off               # on (the default): jobs start on battery too (flagged in their records); off: they wait for mains power
drgnx runner profile local --heavy-until 2h           # laptop-only mode: heavy jobs may run here for 2 h (a day at most); 0 ends it now
drgnx runner switch --jobs on|off                     # off: this machine takes no job at all; on is the default
```

The most memory one job is given here is no switch: it is the machine's key `jobs.sizing.machine.local.max-job-mib`
("More machine keys", below), the same key as on every runner.

Your own connection changes them. An agent's session is judged by the permissions matrix row `runner.switch`, which is never for every agent by default (the `agents.matrix` setting can allow it for a role); `runner bench` and `runner unbench` use the row `runner.bench` in the same way, and the hub logs a WARN line that names who did it. The laptop keeps its 2 GiB for you in
laptop-only mode, and every try reads the current switches, so a change reaches jobs already waiting.

With `--battery-ok off` no job starts here while the machine is on battery, and `jobs why J` names the battery as the
reason of the wait. The pause stays over a restart and an update, until you switch it back. An older hub paused
by default: who wants the pause switches it on once after the update. For another machine the same
option is `drgnx runner profile NAME --battery-ok on|off`.

With `--jobs off` every job goes to a runner, and no build or copy of an artifact is made here. That includes a light
job of a project whose send mode is `heavy` (the default), which stays on this machine only while this machine can take
jobs. It can not when its jobs are off, when its own runner is benched or not ready, and when it is on battery with
`--battery-ok off` (a battery is a normal state, never a fault: a health check that finds the machine on battery waits
for the mains and benches nothing, and every bench is logged as a warning with its reason): in each of these states a light job goes to a runner, as with `--jobs off`. When no machine can take
a job in the states it has now (for example `local` is benched and the only runner is away), the job waits and says why
for each machine (`local: its runner is benched`, `desktop: away since 14:02Z`), and `jobs check --wait` prints that at
once. After a restart of the jobs service, a runner's machine counts as one that could take a job until its probe answers: a job
that needs something of it waits (`desktop: the hub waits for the answer of desktop`) and does not end with `no machine
can take it`. A machine that cannot take a job now is never given a copy of the job's image or artifact: the copy waits for the machine's state, because a copy of a large image takes minutes of two machines, and the job runs on the machine that holds it or waits with the reason. The send mode `none` still keeps every job here, so a job of such a project waits for this machine. A job that you fixed to
this machine (`jobs run --machine local`, a pack pinned here) waits and never starts: `jobs why J` says `local: paused
by user (drgnx runner resume local)`, and the job starts at the next try after you switch jobs on.
`--jobs off` is the pause of the runner `local` ([runners](runners.md), "Pause a runner"): `runner pause local` and
`runner resume local` do the same. `drgnx jobs` shows the machine as `jobs off`, and `status` and `doctor` list a
`jobs-off` part. All the switches are kept in this machine's runner record, so a restart of the jobs service or of the hub keeps them (a laptop-only
mode that has run out by then is over). Your own servers (a job you start with no time box) are not jobs for it. A
language server is not a job: [language servers](servers.md).

## How a job is sized

A job is given the memory, the cores and the `{jobs}` its own earlier runs showed it needs ([job packs](job-packs.md),
"Memory, cores and `{jobs}`"). A stage whose key has no runs at all starts under the settle rule: on a machine that is
away or dedicated, at most one such start goes in each settle window, so the controller sees what the first one does
before the next; on a machine that is present its estimate is half the machine's ceiling (`jobs why` says `no rows`).
Nothing is reserved for it. A run that ends `oom` goes back to the queue; its estimate is cut to the largest one that a machine admits when it is
empty, so it can still start there. It ends `oom` for good when the re-runs the setting allows are used, or, with `smart`,
when the run held its own cap and no machine that may take the job (one that is busy, away or paused too) gives more
(`needs more than the machine gives`, with the cap, the ceiling and what the run held). An end the kernel
caused for a crowd of jobs, not for this job's own limit, is `contention-oom`: it goes back to the queue against
`evict-max` and teaches no cap. A job a runner stopped to make room for another (it was `evicted` before) is `shed`.

The setting `jobs.sizing` is one table (user level; a repository's `.drgnx/settings.toml` may only make the rules
safer: fewer retries, a higher `owed-share`, a larger `cache-margin-mib`, a shorter `freeze-max`). Every key is optional, and
`[jobs.sizing.machine.NAME]` puts the same keys over the table for one machine:

```toml
[jobs.sizing]
oom-rerun = "smart"     # "off", "once" or "smart"; `oom-rerun-max = 3` bounds smart
freeze-max = "10m"      # the longest pause of a job

[jobs.sizing.control.away]        # the runner's controller: dedicated, away or present
slow = { mem-some-system = 5.0 }  # each stage (hold, slow, shed, freeze): signal = percent
```

What a runner does when a machine's memory gets short ([runners](runners.md), "When a job is slowed, shed or frozen")
comes from these keys:

| Key | Default | What it sets |
|---|---|---|
| `control` | the design's table | per machine kind (`dedicated`, `away`, `present`), the targets of each stage (`hold`, `slow`, `shed`, `freeze`: signal names such as `mem-some-system` with a percent), `runner-weight`, `disk-freeze` (below) and `disk-limit` (`false` switches off the [limit of the disk jobs](runners.md), "What the disk can do"; the limit is never under 6 jobs, because with fewer at one time the jobs take longer in all) |
| `freeze-max` | `10m` | the longest pause of a job: after it the job goes on (on a machine that you use now, it is stopped) |
| `near-end` | 0.9 | a job past this share of its usual time is acted on only when no other job runs, until it runs longer than nearly all its earlier runs (their p95); but when the memory is short, a job that uses more than its start was planned with (`need` in `jobs why J`) can be paused, never stopped |
| `cache-margin-mib` | 1024 | the memory over a job's need kept for the file cache (a frozen job goes on only with this much more free) |
| `owed-share` | 1.0 | the share of the young jobs' growth still to come that a runner keeps back from new jobs |
| `history` | see below | how many past runs each estimate reads (a project may not change it) |
| `link` | `{ ping-s = 10, lost-s = 45 }` | the hub's link to a runner: a ping every `ping-s` seconds each way, and a link with no frame for `lost-s` seconds (at least twice `ping-s`) is lost; a change applies at the next link (a machine's own) |
| `store` | `{ depth-max = 256, age-max-s = 30, ask-bound-s = 30 }` | the job store's writer: new starts wait while more than `depth-max` batches or a batch older than `age-max-s` seconds are not written, and go on at half of both; an ask that waits on the writer ends after `ask-bound-s` seconds (a machine's own) |

`disk-freeze` of `dedicated` and `away` says when a full disk pauses a job: `{ over = 70, windows = 15, under = 40, fall = 10,
look = 5 }`. The IO full pressure is at `over` percent or more for `windows` windows (2 s each) with two or more jobs that run. The
paused job goes on under `under` percent, or after `look` windows in which the pressure did not fall by `fall` points.

`[jobs.sizing.history]` sets what the estimates read; each count is at least 1:

| Key | Default | What it sets |
|---|---|---|
| `default-minutes` | 10 | the time a job with no history at all is expected to take |
| `last-runs` | 5 | the runs the median time, CPU and disk need are taken over |
| `expected-runs` | 10 | the runs the expected memory (p95) is taken over |
| `window` | 20 | the newest rows of a run mode that each figure of the key's estimate reads |
| `cpu-limit-runs` | 10 | the fewest cold passes a learned CPU limit is read from (fewer: the pack's maximum stands) |
| `cpu-cold-kept` | 20 | the cold passes of a key and machine that the history keeps for the CPU limit |
| `cpu-limit-floor-s` | 120 | the least a learned CPU limit is, in CPU seconds |

`jobs why J` shows the sizing of a job's key, from the same figure that its grant holds: `estimate for a cold run: memory
p95 17000 MiB, wall p95 600 s, parallelism 6` (or `unknown`), the `need` (`need: 17000 MiB (the memory p95 of its key)`;
on a machine that can pause a job, `need: about 12000 MiB (three of four runs of its key stay under it), up to 17000 MiB`;
or the job's declared minimum while there is no estimate), the `no rows` line while its key has no runs at all, the
`warm mode` (earned when the key's newest 5 runs on the machine were all warm, `warm-hits`), and one `oom re-run` line
for each attempt that ended `oom`. For a job that waits, the figures are those of the machine that can pause it, if there is
one. A stage whose tree crossed a size bucket has no runs under its new key: its figure is the one of the same stage on the
nearest tree size on that machine. Until the new key has 8 runs, its p95 is the larger one of the two, and its usual need is
read from its own runs together with those on trees of near sizes (up to four times larger or smaller). So one large run does
not make each later run ask for that much. The `need` line names the runs that the figure was read from.

The keys `cold-runs`, `heavy-units`, `keep-warm` and `keep-for` are gone (the history keeps what the estimate reads):
a table that still has one gets the answer of any key that is no sizing setting.

A project's own `.drgnx/settings.toml` may set `jobs.sizing` too, but only to make the rules safer; a lower `owed-share`,
for one, is ignored and the hub's log names it.

The keys `cap-margin`, `reserve-margin`, `warm-reserve`, `hold-margin`, `hold-floor`, `probe-start`, `unit-mib`,
`light-cap`, `oom-bump`, `free-share`, `settle`, `danger-settle`, `probes` and `heavy-share` are gone: each machine's
controller replaced them. A table that still has one is refused with the key's name (`jobs.sizing.cap-margin: the
machine's controller replaced this key …: remove it`).

The table `merge` does nothing now: a build starts from the result of an earlier build, and nothing merges. A table that still
has it keeps its other keys, and the hub shows one line that names the old key (`jobs.sizing.merge is an old key that does
nothing now …: remove it`). The next version does not know the key. The same is true for
`disk.kinds.output.max-folders`.

A key that is no sizing setting (a typo like `owed-shar`, in the table or in a `[jobs.sizing.machine.NAME]` table) is
refused when you set the table, and the error names it (`machine.desktop.evict-mx: not a sizing setting`). A table set
before that check keeps its other keys: the hub passes the unknown key over.

**Free for jobs.** Each machine has one number for the memory its jobs may still use: *free for jobs* = available −
floor − reserve − owed (the growth still to come of its young jobs). The machine's controller computes it, and every view
shows that number: `drgnx jobs`, `runner top`, `runner list` and the `no room` words of `jobs why`. `drgnx jobs`
shows each machine as `desktop: dedicated · away · filling, 3 running · need 24.0 GiB · free for jobs 18.5 GiB`: its role, its
mode, and what its controller does (`filling`, `holding: …`, `slowing: …`, `shedding job X: …`, `freezing job X: …`).
`drgnx jobs --wide` adds the terms: `free for jobs = available A − floor F − reserve R − owed O MiB`.

When a controller holds, `jobs why J` names the signal, its value and the target of the mode: `memory pressure 6.2 %
is over the away target 5 %`. A shed or a freeze writes one log line on the runner and sends one notice (`job X was
shed on desktop: …`, `job X was frozen on desktop: for a waiting job of priority 1`); the job's row says it too.

**Waiting for the disk.** When a running job waited for the disk 25 % or more of the last 10 seconds, `jobs why J` says
so, which other jobs move the most on that disk (at most two), and what drgnx does: over your disk limit (`total`) it
removes old results, under it no job is paused. While it removes for the limit, the machine's line of `drgnx jobs` says
`disk 12 GB over its limit, removing old results`.

**Retry counts.** Each count of "how many times again" is one key of this table (drgnx settings are TOML files, not
YAML). Each is read by the one part that owns the retry, at the moment it decides, so a change applies to the next
decision with no restart. A machine's own key (`[jobs.sizing.machine.NAME]`) wins over the user's, and a project's table
may only lower a count (fewer retries are safer); a higher one is ignored and the log names it.

| Key | Default | What it bounds |
|---|---|---|
| `oom-rerun-max` | 3 | the `oom` re-runs of one job (`oom-rerun = "smart"`) |
| `evict-max` | 2 | the sheds of one job by its runners' controllers (`shed`) and its ends by a crowd's OOM (`contention-oom`); after them no runner sheds it again, and its `oom` ends it at once |
| `infra-setup-max` | 2 | how many times a job whose attempt could not start (`infra: setup`, for example a slow podman), or an artifact build that was killed on its runner (`infra: killed`), goes back to the queue before the next such end fails it; no strike for the runner until then |
| `stall-max` | 1 | how many times an artifact's build runs again after the progress guard stopped it as a stall |
| `build-again-max` | 2 | how many times a build runs again when its result is lost before the stages that need it could start; one more loss ends those stages `infra` with each reason |
| `strikes-to-bench` | 2 | the runner's strikes, in a row or within one hour, that bench it |
| `unknown-checks` | 3 | the health checks in a row that cannot tell, before the runner is held with that reason (never a strike) |
| `bundle-tries` | 3 | the tries in a row a file of the runner bundle gets, each from where the last stopped |

`runner.conf` on a runner holds the one retry that only the runner can decide, because it has no hub in reach: under
`[retry]`, `end_tries = 5` is how many times the end of an attempt may fail before the runner gives the attempt up.
The reconnect waits, the retry pause of a health check and the grace of an attempt are timers, not counts, and stay as
they are.

**More machine keys.** These are the machine's own too (a project never sets them): `away-reserve-mib` (default 1024:
what a shared machine keeps for its user's working set while the user is away; the reserve of that mode is the larger of
it and the user's need), `dedicated-reserve-mib` (default 0) and `dedicated-reserve-threads` (default 0): what a
dedicated machine keeps for you, in both modes, so you can reserve on both kinds of machine; `max-job-mib` (default none:
the most one job may hold) and `runaway-margin-mib` (default 256: how far a job's own memory limit stays under the work
slice's). The machine's one ceiling for a job is `MemTotal − floor − the largest reserve`, never above `max-job-mib`; the
runner sends it to the hub, and the mode (present or away) never moves it. A job whose least memory is over a machine's
ceiling never goes there: `jobs why` says so for that machine (`it needs at least 24576 MiB; the machine's ceiling for one
job is 16384 MiB`), and the job runs on a machine whose ceiling covers it.

**The reserve for the user.** A machine keeps memory and threads free for the person at it. The keys are the machine's
own (`[jobs.sizing.machine.NAME]`; a project never sets them): `reserve-mib` (at least 1024, or 0 for none) and
`reserve-threads` (set at the top of the table they are refused, and so is a count above 4294967295). A light runner, such
as the hub's own machine, keeps the value you set in place of its 2048 MiB. A project table that does not decode is
ignored alone and said once in the hub's log: your values and the machine's hold. Removing a runner takes its two keys
out. Without them the role's own holds: a `shared` machine keeps 4096 MiB and 4 threads, a `dedicated` runner
keeps none (its floor alone; `dedicated-reserve-mib` and `dedicated-reserve-threads` above give it one). Either role may
be given a reserve; the memory comes out of the budget and the threads out
of the cores that admission and the jobserver pool count (at least one stays). `drgnx runner profile NAME … --reserve-mib
N --reserve-threads N` writes these two keys, so the flag and the setting are one value. For a desktop that keeps 2048
MiB and 2 threads:

```toml
[jobs.sizing.machine.desktop]
reserve-mib = 2048
reserve-threads = 2
```

The machine the hub runs on is the runner `local`: its reserve is the same two keys under `[jobs.sizing.machine.local]`,
read when its process starts (a changed value reaches it at its next start).

The signals are `mem-available`, `mem-fall`, `psi-full`, `psi-some` and `app-psi`. A trigger that may evict (`up-to`
pressure or danger) needs `for` above 0. A key the hub does not know, or a value it cannot read, is named in the
hub's log and the defaults hold.

## Who holds what

The hub keeps a graph of the runners' resources: runner, slot, job, stage, reservation, output-folder lease, cache,
image, artifact and disk item, with the edges `runs_in`, `holds` (a reservation, an output folder), `uses` (an image, a
cache, an artifact), `waits_for`, `stored_on` and `evicts` (an eviction order not yet answered, to each item it would
remove). Each change of an edge is kept for 14 days, so you can ask about a past time. An agent reads the same graph
with `work op=graph_neighbors` (`id: runners:` for all of it, `runners:job:ID` for the part around a node).

```
drgnx runner why J [--at SECONDS]       # J's wait chain to its root: "waits for memory: job:a reserves 8000 MiB until …"
drgnx runner uses PATH|IMAGE|CACHE      # who holds or uses it now
drgnx runner graph [--around NODE] [--depth N] [--at SECONDS]   # JSON: nodes and edges
```

## Green

```
drgnx jobs green WORKTREE|COMMIT [--run [--wait]] [--tag T]
drgnx jobs records prune
drgnx jobs records forget STAGE [--project P]
```

`records forget` drops every pass record and every recorded manifest of the stages named STAGE (the name in the project
file), so the next check runs their units again. The hub finds the stage identities from the jobs it keeps: a pass
record always has its job there, so the jobs name each identity that has rows, also for a project that is no longer
registered. `--project P` (a project id) limits it to one project. It prints one line for each project with the count of
passes and manifests dropped, and exits 1 when the hub has no job of a stage with that name (a wrong name is never "0
dropped"). Only the user's connection may use it.

(`jobs output` is below, after this section.)

`green` asks whether every unit of every stage in the project file's `[gate]` has a [pass record](job-packs.md#pass-records)
at that tree, each within its `max-age`. It prints `MISSING stage unit` for each that does not and exits 0 (green), 1
(something is missing) or 2 (it could not ask: no hub, no project file, no `[gate]`, or the tree's keys could not be
built). A stage that was never recorded is never assumed green: if no gate check listed its units at this tree yet (a
new tree), green prints `MISSING stage` for the whole stage and exits 1. Give a worktree. `--run` runs only the stages
with a missing record (a cached check), the stages missing whole too, and returns at once. `--run --wait` follows that
check to its end (its summary in `.claude/tmp/check/TAG/`), asks again and exits with that answer: 0 when the run made
the tree green. `--wait` needs a worktree. Green reads the same overlay as a check does (the `runners.jobs-overlay` setting), so it asks for the keys the
check wrote; a gate's check keeps its records to the gate's `max-age` as well, so a stage green finds too old runs again
instead of being skipped on the record green will not take. A stage with `key-paths` (conformance's groups) is asked for
its whole-tree record, which a green full run writes along with every unit's; an edit to one group's scenarios leaves
the stage's units to rerun but the whole-tree record is then missing until a full run. A gate check (and so `--run`)
of such a stage whose whole-tree record is missing, or older than the stage's `max-age`, runs every unit and writes the record, so `--run` makes what green
asks for and never loops on `MISSING`. A record is of one architecture:
green asks for this machine's, and a record a runner of another architecture wrote does not count.

## Recorded keys: what a traced stage caches

Recorded keys are off until after v1: a check that uses a stage with `trace = true` is refused (job packs, "Recorded
keys"). This section says how they will work.

A stage with `trace = true` (job packs, "Recorded keys") has its reads recorded: the runner notes each file that each
unit of the stage reads, and the hub keeps the manifest of a unit's reads. For such a stage the manifest is the unit's
pass record, and nothing else is: it has no declared key. Before a job, the hub asks the runner for the units of the
stage. It leaves out each unit that has a manifest whose files all hold in the job's tree (the same content, the same
mode, the same directory lists, a path that was absent still absent) and that was taken on a machine with the same
fixed part: the stage's entry, the platform, the architecture, the toolchain, the artifacts it uses and the values of the
machine facts that the stage names (`facts`). A unit with no such manifest runs again.

A unit gets a manifest only when everything about its recording is known. A unit whose recording lost something has no
manifest and runs again in the next job: a read the recorder could not follow, a compile whose reads its listing does not
hold, data that passed from one unit to another, or machine facts that changed during the job. A listing of the runner
that differs from the hub's makes the stage untraced: it runs whole, with no recording. A runner whose machine facts
the hub does not know yet gets no lookup, so every unit runs, and the job records the facts that it measured.

`jobs check` prints, under the stage's line, one line when units have no record:

```
warning: nextest: 3 units not recorded, they run again (cross-unit 2, escape 1): drgnx jobs reads J
```

A traced stage whose end the hub cannot read a recording from says why, in the same line and in `jobs reads` (`recording:
not recorded (ForeignMachine)`; the warning spells it `foreign-machine`). The reasons are `did-not-end` (a timeout, a kill or an infra stop), `foreign-machine` (a
result row names a machine that is not one of your runners), `no-plan` (the hub holds no listing for the job),
`no-recording` (the result has no recording) and `bad-recording` (it does not read). A runner that could not trace the
stage says its own reason (`untraced (no-handoff)`). A runner is named by its record: `drgnx runner list` shows the
name that its result rows carry.

`drgnx jobs reads J [--unit U]` lists them: for each unit that it has a record (with its entries) or the losses
with their paths, and the calls the recorder could not answer in time; then the recorder's calls by kind and the
histogram of its answer times. `jobs green` takes the manifests of a traced stage under the facts of any of your own
runners of the architecture; with no runner's facts known it prints `NOTE stage: no runner's facts are known` and the
stage's units are missing. `jobs.manifests-per-key` (default 4) is how many manifests one unit keeps for one fixed part.

A unit that can never be recorded (its tasks run in a mount view that the recorder cannot resolve: the sandbox units)
has no manifest, but it is green when it ran and passed at exactly this tree. This pass is kept by the whole tree id,
never by a manifest, and it needs no runner facts. `jobs reads` says `green by its manifest` or `green by the whole-tree
pass` for each unit, and `jobs green` prints `NOTE stage unit: green by the whole-tree pass` for each unit that is green
by that rule. When a traced stage has passed units and the recorder has no reads for any of them, `jobs check` and the hub
log print a warning that names the stage and says that every unit runs again.

## Output

```
drgnx jobs output WORKTREE STAGE [--path]
```

`output` prints the folder that holds the files `STAGE` returned (its `outputs`, job-packs.md) in the job whose pass
answers the stage at the worktree's tree: the same pass a check would reuse. It prints the folder and exits 0. With no
pass (the stage never ran at this tree, or its job folder is gone) it exits 1 and says which command makes one:
`drgnx jobs check WORKTREE STAGE`. A file the stage made executable stays executable. The stage's pass is keyed by
its own `inputs` when the project file names them, so an edit outside them keeps the pass. The `xtask-bin` stage of drgnx
is used so: the commit hook runs `$(drgnx jobs output WORKTREE xtask-bin --path)/xtask-out/xtask`.

The pass records are not shared with the shell's result store (`~/drgnx-builder/results`): its keys differ, so the first
check after the flip runs cold.

## Following a log

`drgnx jobs log JOB -f` prints a job's log as the hub pushes it: nothing is polled, each byte is printed once, and
the command ends with the job (exit 0). If the hub no longer holds the start of the log, the first line is
`── earlier lines removed ──`. The log shows as it is written, for a job on this machine and for a job on a runner.

When the jobs service or the hub ends and comes back meanwhile, the view waits and goes on at the next byte. `ratatoskr
jobs` and `drgnx runner top` go on too. When the service is down
([Runners](runners.md#when-the-jobs-service-does-not-answer)), `jobs log -f` and `drgnx jobs` end with the reason and the
exit 75. Run the command again when the service runs.

## Controls: move, force and send mode

Three commands let you, or an agent, decide where a job runs and whether it waits. All three name who did it: the job's
record (`jobs why J`) and one WARN line of the hub say `user`, or `agent NAME (session SID)`.

- `jobs move J --machine M` pins the waiting job J to machine M. A machine that cannot take it (podman, architecture,
  disk, trust) refuses with the reason. A job that runs is not moved: the command is refused and its reason names
  `--restart`. `jobs move J --machine M --restart` stops the attempt that runs and queues the job again on M; the job's
  record notes the restart: who asked, when, the attempt it ended and the machine it ran on.
- `jobs start J --force` offers the waiting job J to a machine past the soft holds: a pressure over its limit and the
  battery. The hard limits still hold: a machine that has no podman, the wrong architecture, no disk or no trust still
  refuses, and the job still runs in its container with its memory limit (the machine's ceiling less the runaway
  margin), under the machine's controller. The room that a machine keeps for another job still holds, and so does the
  runner's own room check: a runner that has less memory free than the job needs (for example "needs 512 MiB; -5551 MiB
  free") refuses it again, and `--force` says so in its reply.
- `jobs pause J` holds a queued job (placement skips it; `jobs why J` names who paused it) or freezes a running job's attempt
  (the cgroup freezer; the paused time is not run time, so neither its time box nor the stall guard ends it). A job that waits for other jobs can be paused too: it keeps the jobs
  it still waits for, a need that passes while it is paused leaves that list, and a need that fails ends it.
  `jobs resume J` queues it again (or holds it for the jobs it still waits for) or lets the attempt go on. An ended job,
  or one that starts or is offered, is refused with its state. A runner that predates the `freeze` frame ignores a pause of a
  running job there; the job stays running. A job on a runner is paused when its runner says so: until then `jobs pause`
  answers that the runner is asked to pause it. `jobs` shows a job that stands still as `paused`, with the reason (your
  pause, or its runner's for a pressure or a more important job), not as `running`.
- `jobs priority J|tag=T urgent|gate|author|background` sets the scheduler priority of a live job, or of every live job of
  the check tagged T. A running job keeps running; only the queue's order changes.
- `jobs project send ID heavy|all|none` sets what a project may send to a runner. It is written to the project-local
  settings of the project (the key `runners.send`), so it stays across a restart: every job start reads that file
  itself, also when no session has served the project since the hub started. `jobs project list` shows it. The project's
  jobs that wait already go by the new mode at once. A wider mode does not send away a waiting job that the old mode
  kept here before its files were frozen for a runner, or before the `machines` row was asked for its session: start such
  a job again.

Your own connection always may. An agent's session is judged by the permissions matrix: the rows `job.move`,
`job.force` and `job.send-mode` are allowed for a manager and a worker under the Balanced and Autonomous presets, asked
under Cautious (the usual matrix card) and never for a chat. The `agents.matrix` setting blocks one for a role, a named
agent or a project, and an allow cell for a role opens a row that is never ([Settings](settings.md)).

## Other commands

```
drgnx jobs run [--light] [--machine M] [--mem MIB] [--wall MIN] [--feature F] --image NAME -- CMD...   # one container job
drgnx jobs pin add|rm ID | drgnx jobs pin list     # keep an artifact (by key) or a disk item through the disk guard
drgnx jobs artifacts [--kind K]                        # key, kind, size, holder, last use
drgnx jobs pack show [WORKTREE] [--overlay DIR]        # the project file; what your overlay adds or replaces
drgnx jobs pack lint FILE                              # file:line: reason, for each refusal
drgnx jobs pack schema                                 # what this hub's pack reader knows, as JSON (the install contract)
drgnx jobs retire NAME...                              # git worktree remove (never --force), then let go of its pins
drgnx jobs project add PATH [--name N]                 # register the repository PATH is in; prints its id
drgnx jobs project list                                # the registered projects: id, name, origin
drgnx jobs project remove ID                           # forget project ID and its clones' mappings
drgnx jobs project send ID heavy|all|none            # PROJECT's send mode, kept across a restart (the list shows it)
drgnx jobs move J --machine M [--restart]              # a waiting job goes to machine M (local or a runner); --restart also moves a running one
drgnx jobs start J --force                             # a waiting job starts past the soft holds
drgnx jobs allow PROJECT CLASS [VALUE] [--rm]          # add (--rm: remove) VALUE in PROJECT's image|tool|host|net|build-net list; no VALUE: list it
```

A `build-net` entry has one value, `mine`: every `mine` machine may build PROJECT's images from the tree with the
network ([Runners](runners.md)).

PROJECT is the name or the id of a registered project (`jobs project list`). The hub keeps an allow-list under the
id, and its answer names the id, so a list added by the name is the list the jobs of that project read. A PROJECT that
is no registered project is refused, and nothing is stored. Features still name a project by its id.
An `image` entry is one digest, `sha256:<64 hex>`: the image's platform digest, or the index digest that lists it
(which allows every platform it lists). A repository or a tag is refused. The hub checks a job's image against the list
before it places the job, and the runner checks the same list again before it pulls.

`drgnx jobs allow PROJECT image any` allows every image of PROJECT: the ones its stages run in and the ones its
artifacts pull. No job of PROJECT waits for an image permission then, also when a branch or a later change of the job pack
names a new image, so use it only for a project whose pack you trust. The command warns you once, `jobs allow PROJECT
image` lists the entry, and `drgnx jobs allow PROJECT image any --rm` ends it (the digests on the list stay). Only you
can add it: a project's file, an agent and a job cannot. It opens the permission and nothing else: an image is still named
by its digest, a job still runs in the image of its key and no other, and a stage whose image has only a tag records no
pass.

A `net` entry is `host:port`, `*.suffix:port` or `NAME@HASH`. A suffix entry covers the names under it and never the
bare name: `*.huggingface.co:443` lets `cdn-lfs.huggingface.co:443` through, not `huggingface.co:443`; add the bare
name as its own entry. `NAME@HASH` is your approval of a new or changed networked entry NAME of the job pack, with the content
of the scripts that it runs: when a script changes, drgnx asks again and names the script; a changed lock file asks nothing
([job packs](job-packs.md#the-net-allow-class)). Take the value from the job's line in `drgnx jobs`. When you add
`NAME@HASH`, the list takes out every other `NAME@…` entry of that project in the same write, because only the newest
hash is the one in the pack; the command says `replaces NAME@OLD` for each one it took out. Entries of other names, and
host entries, stay.

The allow-lists survive an update, `drgnx update --back` and an automatic rollback (exit 6). A back or a rollback
puts the old `runtime.db` in place, and then writes the current lists into it, so no entry you allowed is lost
([Update](update.md)).

When the hub cannot read a list that it kept (a damaged row in `jobs.db`), nothing on that list is allowed. `jobs why J` of a
job that waits for it says that the list cannot be read, and so does `jobs allow PROJECT CLASS`. Set the list again: the
first `jobs allow PROJECT CLASS VALUE` starts a new list. `--rm` on such a list is refused.
