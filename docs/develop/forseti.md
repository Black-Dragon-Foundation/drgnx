# forseti: the scheduler core

`crates/hub/forseti` decides which job runs where, when and with how much. It is pure: no I/O, no clock and no
threads. Time (`u64` seconds since the epoch) and machine state are parameters, and sizes are MiB. Its shells read
the machine and carry out what it returns:

- the hub's queue, for this machine and the user's runners;
- `sleipnir`, the runner, for its local admission.

jobq, the org folder's old scheduler, is retired. forseti depends on `serde` and `sha2` only (`cargo tree -p forseti -e
normal`; `sha2` is the result cache's key), so it builds for every target, Android's included. Its tests are pure ([D]) or run every order of a pure core with `skuld` ([A]).

## The words

- **Priority** is 1–5 (`Priority::P1` … `P5`). `Ord` puts P1 highest, so `Priority::P1 > Priority::P5` and `max`
  picks the more urgent; `number()` gives 1–5.
- **Job trust** is `JobTrust::{Public, Private, PrivateKeys}`; **runner trust** `RunnerTrust::{Mine, MyCloud,
  Shared}`.
- **Machine role** is `MachineRole::{Shared, Dedicated}`: a machine a person also works at, or one nobody sits at (the
  wire and the settings call it the role; `Role` is the job's).

"Class" names none of these.

## The model (`model`)

`JobSpec` is what a job is and needs. It carries jobq's spec (kind, weight, suite, tree, command, rows selected,
needs, inputs, features, core and memory ranges, disk, timeout, restartable, `writes_tree`, gate, expect, outputs,
state locks, pin, lane) plus the runners' fields: `project`, `role`, `trust`, `keys` (names only), `local_only` and
`writes`. `local_only` is the kind pin: set for the in-place kinds (a session's, a sealed, a keyed or a
progress-watched job, a user's server), it leaves the `Site::Local` candidate alone; every other job, a stage above
all, is offered to runners only, this machine's own (`local`) among them, so a stage is never `Site::Local`. The
queue's start is a typed `Ask` (the placement, the keys, the machine and the lane), never JSON. A job is heavy only when it is marked so: `weight: Weight::Heavy`, read by `JobSpec::heavy()`; any other job
is light.

`project` is a `ProjectId`: the id the hub's project registry assigned (`ratatoskr`'s `runners::projects`),
never a folder name or a pack's `:project`; empty when the job's tree is in no registered project (such a job never
goes to a runner and waits as `WaitReason::NotRegistered(why)`). `role` is `Role::Author` (the default: an agent's or
the user's tip) or `Role::Gate`; warm state and artifacts are partitioned by it, and a gate never reads what an author
run wrote.

`Job` adds the scheduler's view: its id, its own priority, when it was submitted, its state, attempt, whether it was
evicted once, disturbed, or has a blocked caller.

`MachineState` is one machine as its probe read it: role, boot id, memory total and available, PSI, disk free and
total, the running jobs' declared disk need not yet written (`disk_unused_gib`), power, the running jobs and features.

`Limits` are the machine's thresholds, never constants in the code:

| | `Limits::for_role(Dedicated, …)` | `Limits::for_role(Shared, …)` |
|---|---|---|
| floor | 2 GiB | 1.5 GiB |
| the user's reserve | none (0 MiB, 0 threads) | 4 GiB and 4 threads (out of `cores_usable`) |

| on battery (`with_battery_ok(false)`, the user's pause: no jobs) | runs | runs |
| disk stop floor (`Limits::disk_stop_gb`) | 20 GB, until a runner sets it from its policy, below | the same |
| light only | no | no (the laptop as a runner sets `light_only`) |

`Limits::with_reserve(mib, threads)` replaces the reserve for any role (the machine's `jobs.sizing` keys of that role;
none keeps the role's value). A memory reserve above 0 is at least `MIN_RESERVE_MIB` = 1 GiB; 0 keeps the floor alone.
The controller takes the memory reserve out of `free for jobs` and the threads out of its token total (at least one
token stays). On a dedicated machine the floor is no term of `free for jobs`: the cache margin is its one margin (M6 of
the 2026-12-21 utilization audit, the manager's call).

`io_full_pct` is the runner's `--io-pct` (the desktop passes 35), the one store of the IO target: none keeps the
controller's table value. `control::Targets::with_io_pct` puts it in the dedicated and away hold sets as their
`IoFullSystem` share (M1 of the audit, the manager's call).

**The toolcheck** (`toolcheck`): `Derived::tools` are the programs a job's image must have (its project file's
`tools`, or its preset's, and those of its caches). They are the job's, not its command's: each executor runs the job's
final command through `toolcheck::argv(tools, image, argv)`, in `serve::platform::artifacts::prepare` (every stage runs through a runner, this
machine's own included; the hub's launch of an in-place job has no toolcheck). So a command a units plan put in place of the pack's is checked too, and a
missing tool ends the job with 127 and `toolcheck: the image has no NAME`, with the image and the line to write
(`a_runner_stage_whose_image_lacks_a_tool_ends_with_the_toolcheck`).

## The disk (`disk`)

The editing-model design's §4.8, as the one `DiskPolicy` (`forseti::disk::policy`) the runner's guard
(`sleipnir::sync::guard`) and the hub's register (`holl::runners::disk`) both read. The floors scale with the
disk's size (`policy::resolve`; `policy::builtin(total, role)` is the policy with no setting and no cap); on a large
disk they are about the values of §4.8:

| rule | where |
|---|---|
| a machine cleans below this much free | `DiskPolicy::clean_below` (`FsReading::level` warns under it; about 80 GB on a large disk) |
| running jobs stop below it (`infra: disk`, the job that grew most first); admission keeps it free after a job's need. A job over the result of a build may use half of it, for its start and for its stop (`disk::hold::low`, `floor_of`, `to_stop`), because its end frees the result; so may a health check's canary | `DiskPolicy::stop_floor` (`FsReading::level` alarms under it; about 20 GB on a large disk) |
| an item reads as evictable once unused this long | `KindPolicy::idle_s`: build output 24 h, a recording 30 days, every other kind 3 days, none for a kind that never ages |
| the newest images per name are kept | `KindPolicy::keep_newest` (2 for images) |
| the owner's cap on what drgnx keeps on the machine | `DiskPolicy::quota` |
| a removal waits while IO `full` is above a bar, at most a time | `DiskPolicy::pace_io_pct`, `pace_max_s` |

`KindPolicy::idle_s` only decides what the report calls `evictable`; `max_age_s` is what removes an item at any free
space; its built-in values: a recording 30 days, a telemetry day file and a mirror 14 days. `COMPILER_CACHE_GB` is 15. Every kind of item any line keeps is reserved in `ItemKind` (the runners' `job-folder`,
`output`, `artifact`, `build-dir`, `slot`, `cache`, `image`; the streams' `stream-worktree`, `stream-log`; the
records' `records-backup`, `store-backup`, `recording`; and `unknown`, a folder nothing registered); the disk engine adds `version`, `telemetry`, `mirror` and `model` when its
callers move. The kind's `idle_s` in the policy is its age: build dirs and outputs 24 h, a stream log none (pinned),
a recording 30 days, every other kind 3 days.

- **`state_of(item, now, active, pinned, policy)`**: `Active` (in use) beats `Pinned` beats the age: `Evictable` once
  unused for its kind's `idle_s`, else `Idle`. An active item is never evictable (`state_of_never_calls_an_active_item_evictable`).
- **`disk_fits(need, free, running_unused, warm_reuse, rules)`**: `free − running_unused − (need − warm_reuse)⁺ ≥
  stop floor`. The running jobs' unused need counts as taken, and the warm build dir the job would reuse as held.
- **`classes(items, now, pins, policy)`**: per kind, the items, bytes and evictable bytes: the disk report's lines.
- The wire's shapes live here too, pure: `DiskItem`, `Pins` (the hub's `active` and `pinned` ids, `learned_at`),
  `Why` (`floor`, `quota`, `cache-budget`, `ordered: …`), `Evict`, `Evicted` (with `refused` when the guard kept it)
  and `ClassUse`.

### The disk engine (`disk::policy`, `value`, `plan`, `state`)

The runner disk design (spec `2026-12-06-runner-disk-design`) adds a pure engine beside the rules above. The old API
stays until the guard, the register and the hub move onto the engine; then it goes. The engine takes no file, clock or
thread: every size is bytes, every time epoch seconds, and a test gives both.

- **Policy** (`policy`). `resolve(T, role, raw, caps)` gives a `DiskPolicy` for a disk of `T` bytes, and the
  `Notice`s of what it changed.
  - The defaults are a share of `T` between a lower and an upper clamp: stop floor `S` 2 % (2 to 20 GB), `F_low` 8 %
    (8 to 80 GB), `F_high` = `F_low` + 4 % (4 to 40 GB), `total` 50 % (dedicated) or 25 % (shared), `reserve` the
    lower of 5 % of `T` and a quarter of `total`.
  - The lower clamps shrink on a disk under 56 GB (to a seventh of the disk for `S` and the gap, two sevenths for
    `F_low`), so a 14 GB hosted disk keeps its floors of 2 and 4 GB.
  - Kind shares: pool (`output`) 45 %, `artifact` 20 %, `cache` 15 %, `image` 15 %, work 5 %. A job folder, a slot and
    a build dir share the work budget, held by `job-folder` (`class_of`). Shares are soft; `max` is a hard cap.
  - The floors must stay in order, `S < F_low < F_high < T`. If they do not, the three fall back to the built-in
    values together, with one notice that names each key and where it was set. Shares over 100 % scale to 100 %, with
    one notice.
  - The owner's caps (`OwnerCaps`) only add free space: a quota lowers `total`, a floor raises `S` and the two above it.
  - `slice_bytes` (256 MiB, `SLICE_BYTES`) is the size of one slice of a tree removal; it also sets the most entries of one
    (`eitri::remove_tree_slice`). `resolve` sets it; it is not a setting.
  - `parse_size` reads `N%`, `+N%`, `NGB` and `NGiB`; `parse_duration` reads `Ns`, `Nm`, `Nh` and `Nd`. Anything
    else is refused.
  - `child_budgets` gives each project its part of one kind's budget: the claims scale by `min(1, (1 − u) / Σ)` while
    a project with no share has items, so one claim of 100 % cannot take the part of the others (`u`, the unset floor,
    20 %). `clamp_child` keeps a project's `max-age`, `max`, `keep-newest` and `style` inside its parent's, and says
    what it changed.
- **Value** (`value`). `value = cost_s × uses / GB`, in CPU-seconds saved per gigabyte. `uses` halves each half-life
  (`decay`) and a use adds one (`used`); a `decayed_at` in the future counts as now. With no measured cost the kind's
  prior stands in and the value is marked `prior`. `PartitionCost` keeps the last five cold and warm borrows of a pool
  partition; `saving` is the median cold cost less the median warm cost. A clone counts as neither.
- **What a removal frees** (`freed`, one rule for the quota, the budgets, the plan's bytes and the report). A seed and its
  reflink clones hold the same extents, so `st_blocks` counts them twice. An item has `bytes`, its exclusive bytes (the
  extents no other file holds), and `shared`, the bytes of its shared extents; a family (`DiskItem::family`: a seed and its
  clones) frees its shared bytes only when its last member goes. `freed(S)` is Σ exclusive of S plus the shared bytes of
  each family wholly in S; `Freeing` is the same rule one removal at a time, which the plan uses. Step 2 (the quota)
  takes a family whole or not at all, never one with a pinned or running member, and the `Shortfall` then names that
  member and its family. `Sizing` says whether `bytes` is a size: `Measuring` (made or written, not read yet: never
  for a budget until it has a size), `Known{extents or blocks}`, or `Unreadable{why}` (the read hit its bound: its blocks count and a pass may
  remove it). A filesystem without extent sharing reads `Blocks` and `shared` 0.
- **The pass** (`pass`). `PassState` is `Idle`, `Planning{why}` or `Freeing{why, step, planned_bytes}`; `step` is its
  one writer. `why_due` gives the reason a pass is due (`Floor`, `Clean`, `Quota`, `Budget`; an order from the hub is
  `Order`, job folders past their `keep` are `Aged`). The disk hold (`hold::disk_hold`) takes no pass; the runner holds its
  offers back while a `Floor` or `Clean` pass makes the disk free (`Why::cleans`). A size that is read again counts with
  its last value and one never read counts 0, so `why_due` and the plan judge every budget by a sum that is never too high.
  A model with late sizes and failing joins holds the total against the real one at each step
  (`sizes_that_come_late_and_joins_that_fail_never_make_the_total_too_low`).
- **Plan** (`plan`). `plan(pass, items, pins, policy)` returns at most `max_removals` removals, in the order of
  spec §5.3: 1 below `S` (everything not active or user-pinned, lowest value first, no `min-age`; the queued jobs' pins
  after every unpinned item, `never` items last of all), 2 over the quota (everything not active or pinned: a queued
  job's pin goes only at step 1, a user's pin never; artifact placement spec §7.2; by what an item costs to make again,
  cheapest first: outputs, job folders, build dirs and slots; other kinds; caches; images and artifacts; a cache with a
  budget last (its owner sized it: a compiler cache, the image-build cache; the plan knows no cache by name); by value
  inside a class; a quota that could not be read is none, so step 2 does not run on it and the free-space steps still
  do; the policy then carries the notice `disk.quota` ("unknown"), so the guard never hides it), 3 below `F_low` up to
  `F_high` (classes over their share first, then the same cost order as step 2 and below `S`, never under the reserve),
  4 a kind over its `max`, 5 `total` over (classes over their share first, never under the reserve), 6 what is due by
  `max-age` or `keep`. Steps 4 and 6 wait for an idle machine; step 5, the limit of `total`, runs on a busy one too, so what drgnx keeps does not stay over the limit while jobs write; `aged` gives the due items of one kind on a busy one too (the
  runner asks it for the job folders at a job's end). Steps 2 to 6 skip an item used within its `min-age`.
  Items of the kind `unknown` and active items are never named. The newest `keep-newest` items per name go last in step
  3 and never in steps 4 to 6. A project that sets its own `keep-newest` for a kind holds the newest of its own items of
  a name by its number, in place of the kind's. Each `Evict` names its step, its reason (`Why`), its value and the setting behind the
  rule. Bytes in trash count as free (`Pass::trash_pending`). `versions_to_drop` is the rule for bundle and install
  versions: the running one, every newer one and every held one stay, and of the older ones the newest `keep_newest`.
- **State** (`state`). One `ItemState` per item: `Making`, `Held`, `Kept` (with its `KeptWhy`), `Doomed`, `Trashed`,
  `Gone`. `transition(state, event)` is the only change; an exit that the diagram has not is refused, so an active item
  cannot be planned. `on_restart` gives the host's step for each state (spec §6.4). The model test
  `random_events_with_restarts_keep_the_invariants` runs random events, crashes and restarts over the plan and the
  transition.

`Verdict` is how a job ended; `Verdict::Infra` carries a named reason without its `infra: ` prefix (the `Display`
adds it). `WaitReason` is why a job waits; the runners added `Trust`, `Pinned`, `NeedsLogin`, `NeedsKeys`,
`CloudCap`, `Benched`, `Mode`, `Features`, `Matrix`, `AwaitingConfirm` and `NoRunner` to jobq's. `Busy` is a runner whose
admission has no place for a job: the hub holds the job off that runner until the runner's next `admit`, `finished` or
newer `state` (`docs/develop/sleipnir.md`, "Changes between versions", for its wire name). A runner has no `room` view
in the hub any more: the hub gives a job only for a `pull` (`control::fits` is its placement hint), and `attempt` keeps
the attempt's own state, `Version` and `DiskRoom`.

## Priority (`priority`)

- **`effective_priorities(jobs, locks, waits_on_lock, makes)`**: a job's effective priority is the highest of its own
  and of everything that waits on it. The waiters are the jobs that need it, the jobs waiting for a state lock it holds
  (`locks` are `(path, holder)`, `waits_on_lock` `(waiter, path)`), the consumers held for an input it makes (`makes`
  are `(consumer, maker)`: the build or copy of an input, `deps-cargo` for example), the user (P1, when `for_user` is
  set) and a blocked caller (P3). `ordered_priority(job, eff, now)` is the priority the order reads for a job (the
  effective one or its own promoted by its wait). A user who bumps a gate's chunk lifts the prefix build it needs to P1, and a P1 job waiting for a build
  dir lifts the P5 job holding it.
- **`check_no_cycle(jobs, new)`** refuses, at submit, a job whose needs reach a cycle, and names the cycle.
- **`promote(own, waited_s)`**: one step up per 3600 s waited, never into P1.
- **`queue_order(jobs, eff, expected, now)`** sorts by priority: the effective one or the job's own promoted by its
  wait, whichever is higher. Within P1–P4 the shortest expected job goes first, with aging: the key is
  `expected minutes − waited minutes`. P5 goes oldest first, and shortest first only within the same minute.

The properties in `tests/props.rs`: `inheritance_is_monotone` (no job falls below its own priority or below a
waiter's, and raising one job never lowers another), `a_maker_goes_with_the_highest_consumer_that_waits_for_it`,
`the_order_never_puts_a_lower_priority_ahead`, `a_higher_priority_that_fits_is_never_held_behind_a_lower_one` and
`no_starvation` (a job a minute arrives and one starts, so higher work never stops).

## The machine's own checks (`admit`)

Memory, CPU and IO pressure are the controller's start rule (`control`, below; the allocator design 5.3.3 and 5.10:
one admission path). `admit` keeps only the checks that are the machine's own rules:

- **`machine_checks(job, m, limits)`**, in this order, answers the first `WaitReason` that holds a start back: the
  timing lane; a light-only machine refuses a heavy job (`LightOnly`); `OnBattery` when the limits say no jobs on
  battery; the work disk's health (`DiskReadOnly`); the disk's stop floor: `disk::hold::disk_hold(free, need, reserved,
  stop)` after the job's need and the running jobs' unused need (`DiskFloorStop`, `DiskNeed`). It reads the measured free
  space only: no disk pass holds a job. The runner's policy sets the floor (`limits.disk_stop_gb` from
  `DiskPolicy::stop_floor`).
- **`on_battery_run`** and **`heavy_by_leave`** say whether a start ran on battery, or only because `heavy_until`
  allowed it (its record and `jobs why` say so).

There is no start gap, no budget, no CPU overcommit, no IO bandwidth count, no fixed slots and no head reservation here
(the 2026-12-21 old-code audit, C1, C2 and C6): the controller's settle, `free for jobs`, its token total and its
and the hub's room of a waiting job (`room`) replace them.

## Sizing a job (`history`, `estimate`, `warm`, `grant`, `rerun`, `sizing`)

The design is `docs/specs/drgnx/2026-12-06-job-sizing-design.md`. A job is sized from what its key measured, never from
a timer or a count of runs.

- **Rows** (`history::HistRow`, `rq_history`): `oom`, `timeout` and `evicted` runs are kept too. `RowSizing` holds
  `censored_mem` (the true need is above the peak: an `oom` at its cap, or an eviction above the reservation), `jobs`,
  `reuse` (`none`, `other-epoch`, `same-epoch`; `same-epoch` only for a warm start of a job that borrows a kept output
  folder: a job with no output folder, or a scratch one, reused nothing, so its rows are cold, one run makes its key
  known, and it is sized by its use, not as a probe; held-inputs findings, P3), `censored_cpu` and
  `units` (the 20 biggest unit peaks). `queue::record_run` is the one writer; it prunes with `estimate::keep` in the same
  call, so the table and the queue's list agree. `keep(rows, settings)` keeps exactly the rows that a reader reads: the
  memory rows and the passes that `of` reads for each mode (a censored row only inside the window), the newest
  `warm-hits` rows (the warm mode), the newest undisturbed cold passes (`jobs.sizing.history.cpu-cold-kept`, 20; the CPU limit) and
  the rows of the expected time and the disk need. So a prune never changes an estimate, the warm mode, the CPU limit
  or the expected time (a property test asserts it). The offer's guess (`predicted`) and its warm figure
  (`warm_figure_mib`) left the row and the table with the one estimator (jobs.db step 13): no reader was left.
- **The key estimate** (`estimate::of(rows, RunMode, &ShedHistory, evict_max, &Counts) -> KeyEstimate`, pure; allocator
  design 5.2): the one formula for each figure, read from the newest `window` (`jobs.sizing.history.window`, 20) rows of the run mode (warm: a folder at the
  same epoch, not censored; else cold). `mem_p95_mib` is the nearest-rank p95 of the `need` peak, so with fewer than 20
  rows it is the maximum; a censored row is a lower bound only while it is among the newest 20 rows of the key over all
  modes: a run that died of memory (`oom`, `contention-oom`) counts as `peak × OOM_BUMP` (1.5), any other censored run
  (shed by the runner) as its peak (`max(p95, highest bound)`); a warm run with
  no warm row reads the cold rows; a cold run with no cold row reads the other rows by the same rules (their p95, a
  censored row only inside the window; manager's call, 2026-12-21: a stale censored row sized every nextest at 21942
  MiB for runs that peaked at 11003); rows of an older `mem_basis`
  give `1.5 × max` as a lower bound until a row of the new basis in that mode replaces them. `wall_p50_s`, `wall_p95_s`
  and `cpu_p50` (median of `cpu_s / wall_s`) read the undisturbed passes of the mode (a mode with no pass reads the
  passes of all rows); `par_peak` is the peak
  parallelism of the passes it did not reach its grant's cores in (a pass that reached them was bound by them, as under
  the c42 one-core cap; a key with only such passes has no `par_peak`, so it takes the whole core range). A key shed `evict-max` times is `protected` and `mem_p95_mib = max(p95, need at the last shed)`.
  `mem_p95_mib` is none only for a key with no rows. The figures are inputs of the controller, never grants. It is the
  one estimate (the manager's call, 2026-12-21, after the second estimator's need line named 2304 MiB for a key whose
  grant reserved 4000): the admission, the grant, the local runner and `jobs why` all read it.
- **The rows it reads** (`queue::Core::estimate_on`): the key's rows on the machine; a key with no rows of its own
  there reads the rows of its nearest sibling on that machine (`forseti::sibling_keys`: the same stage on another
  tree-size bucket or selection; proof ipf13), so a tree that grew across a power of two does not start blind. That
  figure binds: the grant reserves it. While the key has too few runs for a usual need (below), its memory p95 is
  the one of the nearest sibling when that is larger: one small run on the new tree hides nothing. The other figures
  are the key's own from its first row.
- **The first estimate of a new key**: a key with no run of its own or of its stage takes the largest memory p95 of the
  keys whose runs did the same work (`forseti::history::work_of`: the project, the stage's preset and its toolchain), at
  most what the machine admits when it is empty. `jobs why` names that source. With no such run, the key has no estimate
  and the rule for a key with no rows holds. `rq_history.work` keeps the work of each run (`jobs.db` step 20).
- **The usual need** (`mem_usual_mib`, allocator design 5.2.1): the nearest-rank p75 of the same peaks, for a start on a machine
  that can pause a job. A bound (a censored peak, or the peak of a `disturbed` run, which a pause touched) joins the values
  only when it is over the p75 of the clean ones. A key with fewer than 8 values reads the runs of the same stage, selection
  and mode on trees of a near size (at most 2 buckets away: four times the size, or a quarter) on the machine together with
  its own, a whole key at a time and the nearest size first, until 8 values are there (`estimate::usual_beside`,
  `forseti::near_size_keys`). So one large run is its p95 and never its usual need (2026-12-28: one cold build of 28,487 MiB
  made each next build ask for the whole machine; its usual need is 13,870). With 2 runs or more of its own, the figure is at
  least the one that half of them stay under, so a tree that needs more is not hidden by its smaller neighbours. Fewer than
  8 values also with the neighbours, a protected job, a keyed job and a second try after an `oom` have none.
  `KeyEstimate::counted_mib(pause_swap_mib)` is the one place that says which figure counts: the usual one when the
  machine's `pause_swap_mib` (the free swap of a dedicated or away machine with pressure files, else 0) holds the difference
  to `mem_p95_mib`. The start rule, the admission, the room of a head, the backfill and `owed` all ask it. `jobs why` says
  which runs the figure was read from (`estimate::UsualFrom`), and reads a job that has no machine yet on the runner with
  the most `pause_swap_mib`.
- **The need** (`grant::reserve_mib(est, min_mib, pause_swap_mib)`): the figure that counts, and at least the job's declared
  minimum. The `jobs why` need line and the grant read the same `KeyEstimate`. There is no grant function, no probe and no hold (the
  allocator design, 5.7): the machine's controller admits a job against its one free figure and reads what each running
  job uses (`work::running_of`: its measured use, never a learned figure). A stage writes no memory number (a `mem`
  line is refused when it is planned): its spec's `mem_mib.max` is `ceiling::AUTO`, and `ceiling::hard(spec_max,
  machine_mib)` is the one ceiling, the machine's room. A disturbed run (one that a pause touched) keeps its row with the mark
  `disturbed`: its times and its CPU move no figure, and its peak is a lower bound inside the window, as a censored one is.
- **The warm mode** (`warm::mode`): a key is warm when its newest `warm-hits` rows on the machine were all warm runs
  (a folder of the same epoch, not censored: the rule of the estimate's mode rows), else cold with how many of the
  newest rows in a row were warm. It is read from what the rows measured, never from what an offer predicted (every
  offer predicted cold, so no key earned the warm mode).
- **The `oom` re-run** (`rerun::next(mode, max, prior, ceiling_mib, most_mib)`, pure; the allocator design 5.3.7): a
  count, and one early end. `most_mib` is given for an attempt that held its own cap (`rerun::reached`): the largest cap
  that any machine that may take the job gives it (the hub's `most_cap`). Where none gives more than the attempt had,
  `smart` ends it at once. A job that ran out of memory is offered with its estimate cut to
  `control::largest_admitted` of the machine; its history keeps the measured peak. Every job slice has the same static
  `memory.max` (5.4), so a re-run gets no larger cap on the same machine. `smart` runs
  again up to `oom-rerun-max`, then ends `NeedsMoreThanTheMachine`; the user's `off` and `once` end
  `OomRerunsUsed` when their count is used; a protected job ends `NeedsMoreThanTheMachine` at once
  (`rerun::machine_end`). The job store carries it out (`Event::Oom`, `Requeue::Oom`, `Job::oom_grants`): its own
  counter, apart from `Job::attempt`.
- **The settings** are `sizing::SizingSettings` (`jobs.sizing.*`), with `only_safer` for a repository's file. The
  controller's targets are `control::Targets` (`jobs.sizing.control`). The hub reads the user's table (and the machine's keys under it) and puts the
  project's own table, kept in the job's `Placement::sizing`, over it through `only_safer`: fewer retries, a higher
  `owed-share`, a larger `cache-margin-mib` and a shorter `freeze-max` hold; any other change is refused by name in the hub's log
  (`leidangr::runners::sizing_table::resolve`). The keys of the old admission (`cap-margin`, `reserve-margin`,
  `warm-reserve`, `hold-margin`, `hold-floor`, `probe-start`, `unit-mib`, `light-cap`, `oom-bump`, `free-share`,
  `settle`, `danger-settle`) are refused by name (`sizing_table::DEAD_KEYS`; the allocator design, step 9): the
  machine's controller replaced them, and `SizingSettings` has no field of them (the design's §5.7). The table `merge` is
  an old key too (`OLD_SIZING_KEYS`), but it is passed over for one more install and the rest of the table holds: the
  settings layer gives one problem that names it (`hattr::load::old_keys`). The fixed figure
  that remains is a constant: `estimate::OOM_BUMP`. The keys of the second estimator's prune (`cold-runs`,
  `heavy-units`, `keep-warm`, `keep-for`) went with it (2026-12-21): the settings layer refuses them as unknown keys.
- **A frozen job keeps its freeze when a `serve` starts**: the attempt's `control` record says the freeze stands, and
  the new controller thaws it by its own rule. An attempt whose `disturbed` mark says `paused` with no freeze in its
  record and no user's mark is unpaused at the start.
- **The ceiling** is one function, `ceiling::machine(mem_total, floor, role, s)` =
  `min(max_job_mib, mem_total − floor − largest_reserve_mib(role, s))`. The largest reserve of the role is the one that
  enters it (shared: the larger of `reserve-mib` and `away-reserve-mib`; dedicated: `dedicated-reserve-mib`), so a
  change of mode, free memory or the user's working set never moves it; `ceiling::reserve(role, mode, user_need, s)`
  is the reserve of the moment (shared present: `reserve-mib` and `reserve-threads`; shared away: the larger of
  `away-reserve-mib` and the user's need, no threads; dedicated: its own keys in both modes). The runner computes the
  ceiling and sends it in `hello-ok` (`ceiling_mib`); the hub keeps it as it is and computes none. The `oom` ceiling of
  a re-run is `ceiling::hard(mem.max, that figure)`: a job's own explicit maximum (a user's `mem_mib`) when that is
  lower; with no figure, an automatic job has no ceiling and the re-run asks what the estimate wants.
- **`why`** (`forseti::why`) words the sizing for `jobs why` from the same `KeyEstimate` and warm mode as the grant:
  the estimate of the run's mode (memory p95, wall p95, parallelism), the need (`grant::reserve_mib`), the no-rows rule
  of a key with no memory figure, the warm mode (earned, or how many of the newest runs in a row were warm), and each
  `oom` attempt with its end.
- **The allocation** (`alloc`, pure): `share(&[PoolJob], total)` says how many parallel processes each pool job holds
  out of the controller's token total (5.3.4: the free cores): work-conserving. Each job's first share is `ceil(parallel)`
  (else the whole total), by priority, then dependents (`Derived::dependents`), then the time one more token saves; the
  tokens left after every first share go out evenly past it. The measure (`par_peak`) is no limit: it comes from passes
  that had few tokens too, so as a limit it only fell (2026-12-24: a build ran on one token of 24 for hours). A job
  that arrives gets its first share at the next look, and the others give their tokens back as their processes end.
  Every job that is not frozen keeps its first process, and a frozen job holds none. No memory term sizes the tokens:
  memory is the start rule's alone. `sleipnir` keeps the fifos (`Derived::jobserver` jobs take part), one for each job.
- **The grant's `{jobs}`** (`grant::grant_for(spec, est_mib, guard_mib, machine_cores)`): the top of the pack's `cores`
  range, never above the machine's cores; the jobserver's tokens bound what runs (the 2026-12-21
  old-code audit, L13). A pass whose parallelism reached its tokens (`RowSizing::tokens`, `rq_history.tokens_max`) was
  bound by them and gives no `par_peak`.

## Drains (`drain`)

- **Drains** for whole-machine runs: one starts only with no P1–P2 work pending (`drain_may_start`), pauses while P1
  work is there (`drain_paused`), is given up after 1800 s (`drain_abandon`), and may evict running P5 jobs after
  900 s (`drain_may_evict_p5`). A timing run that has started is never stopped.

## Two schedulers on one machine

Two hubs may share a machine, each with an account of its own, and another program may share any machine. No file is shared between them (the allocator design, step 8): another program's memory counts only through the lower `MemAvailable` that each
controller reads, and each `serve` admits on its own controller's `state` frame (`control::admit_room`, the one room
formula). The hub's own machine runs a `serve` as well, so the hub has no admission of its own.

## One record per attempt (`attempt`)

The runner is the one admitter of memory (runners repair, batches 0b and 3), and each attempt it admits has one `Attempt`
in its `Meta` (`serve::attempts`): the one record of where the attempt is (batch 6 part 2). `Phase` is `Admitted` (counts
its whole reserve from its admission), `Started`, `Held { until }` (launched, and no list of the hub names it: kept until
the deadline, which is set once), `Cancelling { cause }` (its unit is being stopped; `Cancelled` or `Reaped`),
`Collecting` (its job ended; holds nothing; its outputs are given back), `Kept` (its result is kept for the hub) or
`Closed { why }` with a typed `Release` (`Collected`, `HubDropped`, `LinkLost`, `Swept`). `Attempt::step` is the only
change of the phase, and a bad step is an error. The hub's list (`Event::Named`) is the truth: it holds a launched
attempt it does not name and takes the hold when it names it again; only the clock past the deadline (`Event::Tick`)
cancels it, as reaped, and a reaped attempt closes as `HubDropped` when its outputs are given back. `held_mib` is what a
set holds. `owed` says what the runner removes at a phase: the job slice once the unit is down, the folder once the
record is closed. `settle` (and `sweep` over a set) is the restart rule, read off the machine (`Seen`:
the unit is up, the result is there): an admitted attempt the serve does not hold is swept (its launch state was in
memory); a launched one whose unit is gone, or that has its result, ended and keeps its result; a hold stays with its
deadline; run twice it gives the same.

`Version` is `(epoch, counter)`: the epoch is the runner's start and never goes back (`epoch(now, stored)`), so a
restarted runner's `state` and `pull` are newer than any of its last life. The hub takes a `state` or a `pull` only if its
version is not older than the last (`Remote::version`). `DiskRoom` is what a runner's disk has for jobs, and
**A full disk.** `S` is the stop floor. One rule, `disk::hold`, for the hub's placement, the runner's admission and the disk
watch; the test `a_full_disk_goes_by_its_table` reads this table:

| free space | a build (any job not named on the right) | a job over a result, a health canary |
|---|---|---|
| its need fits over `S` | starts; runs | starts; runs |
| `S` or more, its need does not fit | waits; one that runs goes on | starts when its need fits over half of `S`; runs |
| half of `S` up to `S` | waits; those that run are stopped, one at each reading (10 s), the one that wrote most first | the same |
| under half of `S` | waits; stopped | waits; stopped when no build is left |

What comes after:

- A stopped job loses what it wrote and waits (`jobs why`: "waits for space"), at most `infra-setup-max` (2) times; the next
  stop ends it `infra: disk` with the numbers. Its need is then at least what it had written, so it does not start at the
  first free byte.
- Each wait for a machine has an end: the job's time box or `jobs.wait-limit`, the shorter. A job that alone fills the disk
  is stopped, waits, and ends there with the numbers when no space comes.
- Three events give space: a result that no job needs any more (the hub's `results`), a job's end, and a pass for the room that the
  hub names (`disk_mib` in `job-waiting`: the need of the first job that it holds, over its floor). Space from outside drgnx
  gives no event: while a job waits, the runner reads the disk each 60 s and says the room.

A pass plans its removals and carries them out by the same reading (`Platform::df`). When it planned removals and its floor
was met before the first one, the runner's log says so.

`DiskRoom::hold(need_mib)` is the hub's hint that a job does not fit it (above the stop floor). `props.rs`' sibling
`attempt_props.rs` runs random sequences of admissions, launches, ends, link loss, runner and hub restarts with the hub's
frames in any order: the runner holds no more than it has, no phase goes back, a sweep twice is a sweep once, and a hub
that has not heard its list of attempts ends none.

## The controller (`control`)

`control::step(ctl, facts, event, targets, settings) -> (ctl, actions)` is the machine controller of the allocator
design (5.3): one pure function, no clock, no file, no cgroup. `sleipnir serve` builds the `Facts` from one look
(memory, the pressure shares of the last 2 s window, the running jobs with their estimates, the next job and the
head), calls `step` on each event and does the `Action`s through the pool. Times are `u64` ms from the caller.
- **States** (`State`, each but `Fill` carries a `Reason`): `Fill` pulls; `Hold` starts nothing; `Slow` slows jobs;
  `Shed` is the window after a kill; `Freeze` holds a frozen job. A restart builds the state with `Ctl::start(facts)`
  (one window of `Hold(ModeChange)`, or `Slow` or `Freeze` for the jobs the cgroups show as slowed or frozen).
- **Targets** (`Targets`, `Default` = the table of 5.3.2) are the only store of pressure limits: per stage set
  (`dedicated`, `away`, `present`) a share in percent per signal for hold, slow, shed and freeze, and the weight of
  `drgnx-runner.slice`. With PSI, the memory row of hold and slow (`Signal::MemSomeSystem`) is the maximum of
  `MemSomeOutside` (memory some of the cgroups outside the work slice: the user session's slices and `system.slice`,
  which `serve` reads as sibling files) and `MemSomeOtherJobs` (the job slices). The system's own file is not read for
  the row; the table has no target of their own for the two parts. Without PSI (macOS) the row is the platform's signal.
- **The start rule** (`Fill` and an open `Hold`): `Pull` when every hold target is under, `free for jobs >
  est_mib + cache_margin` and `Σ need + owed + est_mib <= ceiling`. While no job holds or owes memory there, the first need
  counts only up to `largest_admitted` (`StateFrame::need_here`, which the hub's hold after a `NoRoom` refusal reads too): no
  job's end gives more room, so a job whose need is over the empty machine starts alone and does not wait for ever (desktop,
  2026-12-27). A job that the runner admitted after its last state counts as there (`StateFrame::beside_a_job`). A declared
  minimum counts whole, an estimate over the ceiling is not cut, and memory that other programs hold still makes it wait.
  `free_for_jobs = avail − floor − reserve − owed`;
  `owed` is `owed-share × Σ (est − max(need, peak))⁺` of the jobs younger than their `wall_p95`, in every mode. `est` is
  the figure that counts; a job over its usual need owes up to its `mem_p95_mib`, one that was frozen before owes
  that and what it has in swap, and one that is frozen for memory owes nothing (`peak` is the job slice's `memory.peak`: a job that reached its estimate owes nothing more, also while its need
  between two steps is near zero). The token rule (5.3.4) reads a job with no `par_peak` as able to use every core,
  as the pool does. Each pulled job
  counts its whole estimate in `owed` at once, so several starts in one window settle by effect. A job with no rows is
  estimated at `cache_margin(0)` (away, dedicated) or `ceiling / 2` (present), starts alone and arms a one-shot 2 s
  settle deadline (`SettleDone`). The controller knows no waiting job but the one that it is offered: the hub keeps the
  room for a job that waits (`room`, below). `StateFrame::takes_pulls` is the one rule of the runner's pull and the
  hub's standing pull. **A light job is not held for the
  disk** (desktop, 2026-12-22: a `fmt` waited for "io pressure"): while an away or dedicated machine holds for
  `IoFullSystem`, `takes_pulls` stays true and `holds_for` lets a light job (`JobSpec::heavy` is false) with a memory
  estimate in, by the one room formula; a heavy job, and a light one with no estimate, stay held. A present machine
  holds both.
- **Stages** (on a window event only, one job per window; the rank is `rank::order`: lowest priority, a test job after a build
  or a check (`Running::test_job`), youngest, fewest actions; a job near its end (from `near-end` of its median time to its p95; past that its history says nothing of its end) waits unless it is alone;
  but a freeze at a shortage of memory names it too when it holds more than its start was given (`rank::to_pause`): the freeze
  wastes no work, and the median time is mostly the one of smaller runs; a shed, a slow and the freeze for the disk
  leave it alone; a protected job is never shed, frozen or killed; a job that
  holds no memory, because its inputs are still on their way, is never named):
  slow one job when a slow target is reached; away and dedicated freeze one job when a shed target is reached, and shed one
  only when no freeze can help (`control/pause.rs`: no swap, no candidate, or a frozen job whose push gave nothing). The
  cooldown is not a reason to shed: it only chooses between jobs of one priority (user, 2026-12-24: pause the lowest job
  before one is stopped; ruling of 2026-12-29), so a less important job in its cooldown is paused before a more important one
  that runs. A job whose freeze the platform refused is left out for the cooldown of that refusal (`Ctl::refused`); present
  freezes one job (with swap, not in its cooldown) or, with no swap, kills one when the freeze target is reached. `Slow`
  goes on to shed or freeze only after four windows and only on the others (the user session's signals, the memory row).
  **The machine's memory pressure acts on a job only at a real shortage** (5.3.5): `MemSomeSystem` and `MemFullWork`
  slow, shed or freeze a job only while `free for jobs` is under the cache margin (`cache-margin-mib`). With memory free,
  the pressure is page cache that is read again from the disk, and to end a job frees nothing that anybody waits for (the
  desktop, 2026-12-24: 312 of 318 sheds came with memory free). It still holds a start. The user session's signals always
  act, and so does the platform's signal of a machine with no pressure file. **A slow takes CPU only** (`cpu.weight` 1):
  the controller sets no memory limit on a running job, because a job held at a `memory.high` under its need stalls
  without an end. After two windows with the others under their slow targets, or with memory free, the last slow is
  undone (reverse order), whatever the hold targets say (`Ctl::under_windows` counts them). If memory is short is read from
  what the jobs hold, without `owed`. The thaw needs `freeze::thaw_need` (what is in swap, the growth still to come and the
  cache margin): present when the pressure is under the hold targets and `avail` is over it; away and dedicated, the most
  important paused job first, when free for jobs is over it. A job that is alone goes on at once. The cooldown is
  `2 × 2^(freezes−1)` windows. After `freeze-max` the job goes on with a longer cooldown; a present machine kills it once.
  Beside a job frozen for memory only a job of a higher priority starts (`StateFrame::above`, `Cx::start_above`).
  **A disk that stays full** (`Targets::disk_freeze`, away and dedicated) freezes one
  job with no push to swap, and never kills.
  The freeze count and the cooldown are the job's record's, never the controller's (`Running::freezes`,
  `Running::cool_until_ms`): each thaw and each refused freeze (`Event::FreezeFailed`) gives `Action::Cool`, which
  `serve` writes in the record. A refused thaw (`Event::ThawFailed`) names the job frozen again; a slow or unslow that
  was not done (`Event::SlowFailed`, `Event::UnslowFailed`) leaves `Ctl::slowed` as the record says.
- **What a pause for memory needs** (`Cx::pause_one`, away and dedicated). A job is frozen for memory only when all of these
  hold:
  1. The event is a window, the machine has a pressure file, the window before had no kill, and no job goes on in this step.
  2. A shed target is reached (`mem-full-work`), or the slow stage goes on to it.
  3. The memory is short: free by what the jobs hold now is under `cache-margin-mib`.
  4. The last pause does not help: free for jobs did not rise by 64 MiB since the last look, and each job paused for memory
     was asked for its memory already, or has none left to give.
  5. Two or more jobs run.
  6. The job holds memory, and it is not frozen, not protected, not asked to end, and the platform did not just refuse its
     freeze.
  7. The job is not near its end, or it holds more (with its swap) than the need that a start of it is admitted with
     (`start_need`: the figure that counts and its cache margin, the one that the room formula reads). The declared minimum
     of a job is not in this figure (`Running` does not carry it), so a job whose minimum is over its estimate can be paused
     near its end inside the room that it was given.
  8. The job may use swap, the user did not pause it, it shares no lock, and the free swap holds what is missing.
  9. It is the first such job of the rank, or the first one of the same priority that is not in its cooldown.

  When 5 to 8 leave no job, the first job of the shed list ends.
- **Tokens** (5.3.4, approved by the user 2026-12-21): the token total is the free cores, `cores − reserve threads`
  of the mode (the user's need in present mode), at least 1, where `cores` is the work slice's cpuset (a timing island's
  cores are not ours). Our own CPU contention never halves it. `step` sends `Action::Tokens` on any event whose
  total differs from the last. On a dedicated runner CPU pressure never holds a start (the dedicated hold set has no
  `CpuSomeWork`); shared and present keep it.
- **A change of mode or role** writes the runner slice weights and the token total and holds one window; it never
  slows, sheds, freezes or kills. **The bounded re-read** is armed once per window while a job waits that the runner
  could take (the hub's `job-waiting`), a job is paused, or the disk is full of work. A `StateFrame` goes out only when
  it differs from the last one sent (`Ctl.sent`).
- **The empty machine.** Each `StateFrame` says `when_empty`: available memory less the floor of a dedicated machine and
  the reserve, plus the measured memory of each of our jobs (a job with no reading counts 0, so the figure is never too
  large), and `settled`: no job of ours ran there for one whole window.
- **No pressure file** (`psi` false): only the platform's memory signal holds and slows; nothing is shed, frozen or
  killed.
Tests: `control/tests.rs` (rules), `tests/control_props.rs` (the invariants of 6.2 over random traces), `sim::control_run`
(the desktop mix). `Knobs::of` reads `near-end`, `owed-share`, `cache-margin-mib` and `freeze-max`
from the settings; `jobs.sizing.control` is the targets table.

## The room of a waiting job (`room`)

The hub keeps one `Room` for each runner: `kept` (the job the room is kept for, with its claim, since when, and the
jobs that started beside it) and `passed` (the waiting jobs that do not fit there even alone, each with what is
lacking: memory, the ceiling or the disk). `step` is its one writer; its events are a look (the runners and the waiting
jobs in the order of the queue) and a start. The rooms are not stored: after a restart of the hub the first look makes
them again.

- A job takes the room at the first look where it does not fit. It keeps it until it starts, is gone, or a job of a
  strictly higher priority wants it. One job keeps the room of one runner only, the one where it ends first.
- A job passes (`passed`) a runner when its estimate is over the ceiling, when the disk does not hold its need, or when
  its memory does not fit the empty runner and the figure of the empty runner is settled. It leaves `passed` at the
  first look where it fits. While it is passed, the runner keeps no room for it.
- `may_start` is the one answer to a pull and to a job that acts in place: the job fits now, and, when the room is kept
  for another job that is not less urgent, the kept job, the jobs beside it and this job still fit the empty runner and
  its ceiling.
- A short job fills the gap. A look says in `opens_s` when the kept job can have its memory: the time at which enough
  of the running jobs end, each at its usual time. A job that fits now, and whose own time (p95) ends before that, may
  start in the kept memory, and `jobs why` of the kept job names that time. With a running job that is over its usual
  time, is held, or has no known end, the time is not known and no job fills the gap; the same when the kept job waits
  for something else than memory. The bound holds as far as the running jobs do not end before their usual time: an
  early end makes the kept job wait for the rest of the short job, at most its p95.

Tests: `tests/room_props.rs` (the invariants over random traces and the two nights of 28 December), `tests/evening.rs`
(the replay of one evening).

## Memory safety (`safety`)

`safety::Level` is a Mac's memory-pressure level (`Normal`, `Tight`, `Pressure`, `Danger`): without a pressure file the
controller reads it as its memory row. The ceiling is one formula (`ceiling::machine`), and every job slice's
`memory.max` is static (the allocator design 5.4); the old moving cap is gone.

## Kill classes (`classify`)

`classify(&ExitEvidence)` tells kills apart, so a kill never reads as red. First match wins:

1. we evicted it: `Evicted`. The hub does not end such a job at once: it counts the eviction on the job (`Job::evictions`,
   in the store, so a restart keeps it; `Basis::evictions` is that count) and sends it back to the queue
   (`Requeue::Shed`, "its runner shed it for memory" in `jobs why`) with no end, so the jobs that need it keep
   waiting. The eviction that reaches `evict-max` (2 by default), and any eviction of a job that may not run again
   (`restartable` off), ends it `evicted`; the end names the count, `evict-max` and what the machine had at its last
   report (`jobs why`). A host build (an image: `podman build` run by job-exec) is stopped by job-exec when it sees the
   kill reason, never by `podman kill`. After `evict-max` the job is protected: the controller never sheds it again;
2. a reason written before our kill (`kill_reason`: the disk guard, a setup refusal, a key not
   delivered): `Infra(reason)`;
3. the job slice's `oom_kill` grew: `Oom` (re-run once at × 1.5);
4. an oomd line that killed or marked it (`oomd_line_matches`: systemd 259 logs "Killed …", 262 "Marked … for
   killing" and may leave the job frozen until its timeout), or the xattrs `user.oomd_kill` and `user.oomd_ooms` that
   oomd sets on a cgroup it kills (`ExitEvidence::oomd_marked`: job-exec looks once, after a SIGKILL, at the job's slice
   and the cgroups under it): `Infra("oomd/killed")`. Only that makes a kill oomd's. A SIGKILL (exit 137) with no `oom_kill` and no such line came from another process:
   `Infra("killed from outside: WHO")` when the runner found who (`ExitEvidence::killer`: for a container job, a
   `kill` event of `podman events` for its container, read by job-exec, so WHO is `podman kill of NAME`), else
   `Infra("killed from outside (sender unknown)")`. Neither is a strike: the runner did not fail;
5. SIGSEGV or SIGABRT (exit 139 or 134): `Crash`, the only verdict the crash splitter takes;
6. the timeout: `Timeout`;
7. the row parser's verdict, else the exit code; a parser's pass without exit 0 is `Red`.

The named reasons are in `classify::infra`: `runner lost`, `preempted`, `disk`, `key not delivered`, `setup`,
`killed`, `oomd/killed` and `killed from outside` (with its sender). The hub records `runner lost` and `preempted` itself; they leave no exit evidence.

## History (`history`)

Every finished run leaves a `HistRow { key, machine, grant, wall_s, cpu_s, mem_peak_mib, verdict, disturbed, at,
warm, disk_gib }` (`disk_gib`: its build dir plus outputs, measured by the runner at its end).

`mem_peak_mib` is the job's peak **non-reclaimable** memory, never its page cache: on Linux the most of `anon + kernel +
shmem` of its cgroup, on a Mac the most of its processes' physical footprint (`HistRow::mem_peak_mib`, and
`docs/develop/sleipnir.md`, "`result.json`"). `RowSizing::mem_basis` (`history::MEM_BASIS`, `rq_history.mem_basis`, jobs.db
step 3) names that definition; a row of an older one (basis 0: Linux's `memory.peak`, which counted the cache and made a
build's need 22 GiB) is ignored by the estimate, by the expected-memory p95 and by the warm record.

- **`disk_need_gib(rows, declared, counts)`**: the p95 of `disk_gib` over the last `last-runs` (5) undisturbed runs that measured it, else
  the declared need: history replaces the pack's value once it has a measurement.

- **`history_key(spec)`**: the kind, then the suite (a check's stage), the dialect and the class of the rows selected
  (`dialect::class_of`: `all`, `prefix`, `alt`, `other`; two dialects never share a key) and the tree's
  size bucket (`Derived::tree_bucket`, `floor(log2(MiB))` of the frozen tree, set by the hub at submit); or else the
  command with paths normalised (the job's tree and any `.claude/worktrees/<name>` path become `{tree}`, a
  `.claude/tmp` path `{tmp}`), so one command run from two worktrees has one history. Both end with the job's project:
  two projects' stages of one name are two histories, so one's fast runs never size another's time box
  (`two_projects_with_one_suite_keep_their_own_history`). Two selections of one class
  share an expected time and memory; a tree ten times bigger keeps its own.
- **`expected(rows, other, speed_ratio, suite_default, counts)`**: the median time of the last `last-runs` (5)
  undisturbed runs on this machine, with their mean CPU and the p95 of the peak memory of the last `expected-runs` (10);
  else the same from other machines' rows, the time × the static speed ratio; else the suite's default; else
  `default-minutes` (10). The last two know no CPU or memory. The CPU limit (`cpu_limit`) reads at least
  `cpu-limit-runs` (10) cold passes and is at least `cpu-limit-floor-s` (120) CPU seconds.
- **The counts** (`history::Counts`, the table `jobs.sizing.history`, kebab-case keys; R8 and R9 of the control-loops
  inventory): `default-minutes`, `last-runs`, `expected-runs`, `window`, `cpu-limit-runs`, `cpu-cold-kept`,
  `cpu-limit-floor-s`. `Counts::sane` makes every count at least 1 and the default time above 0. The prune reads the
  same counts, so a change applies at the next estimate and the next prune.

## Placement (`place`)

Each runner decides how much it can take (its own `admit`); the hub decides which job goes where. For each queued
job, in queue order, the hub builds a `Candidate` per machine (the local one with `local: true`) and calls `pick`.

- **`trust_ok(job, keys, runner, keys_allowed)`**, the trust table (runners design §6.6). A job that names keys is
  `private+keys` whatever its trust says.

  | Job trust | `mine` | `my-cloud` | `shared` |
  |---|---|---|---|
  | `public` | yes | yes | yes |
  | `private` | yes | yes | no |
  | `private+keys` | yes | if every key is on that runner's list | no |

- **`filter(job, c, send, machines_cell_allows)`**, the hard filters in this order: trust and the pin (`local_only`,
  or `on` naming another machine), the OS (`JobSpec.os`, default `linux`, must equal the candidate's `os`: a
  container job never places on a Mac runner, a `macos` job waits "needs a Mac runner"; the hub's own machine is
  `linux`, since a hub on a Mac runs its container jobs in podman's Linux machine; and a keyed job is refused on a
  Mac, `Trust` with the reason), features (a runner candidate offers its last probe's features, none before one: a
  Linux runner's `podman`, `gpu` and `kvm`, a Mac's `brew:`/`tool:` ones; the hub's own machine offers the job's; a refusal for
  the OS ranks before one for a missing feature, so a Mac job that a Mac lacks a package for waits on the package, and
  the hub's text adds "on the Mac, brew install NAME", and for a `tool:` feature that `drgnx runner check` installs
  it), the runner's state (benched, needs login, needs keys, awaiting the
  user's confirm, unreachable, draining or preempting), the project's send mode and the runner's accept mode (a job
  leaves only if the project sends it and the runner accepts it), and the starter's `machines` matrix cell. The local
  machine passes trust, the modes and the cell always.
- **`finish(job, c, now)`**: `wait + start + transfer + expected`. The transfer is `missing_bytes / link_bps` (bytes
  per second; 0 on the local machine, and 0 until the rate is measured). The expected time comes from `c.history`
  (the job's rows from every machine): this machine's, else another machine's × `c.speed`, the static speed ratio,
  else 10 minutes. `finish_with(job, c, now, learned, warmth)` is the same with learned placement (below); `finish`
  is it with nothing learned.
- **`cloud_counts(eff, gates_allowed, is_gate, best_own_s, cloud_s, after_s, projection_ok)`**: a cloud machine
  counts only for work someone waits on (priority 1–3, or a gate's when the project allows cloud for gates), only if
  it finishes at least `runners-cloud-after` before the best own machine, and only if starting it fits the spend
  projection.
- **`pick(job, cands, ctx)`**: the smallest finish among the candidates that pass; ties go to the local machine,
  then `mine`, `my-cloud`, `shared`. With none, `Pick::Wait` carries the reason of the candidate that came closest
  (the latest check it failed: a job pinned to a benched runner waits as `Benched`); with no candidates at all,
  `NoRunner`. `pick_with(job, cands, ctx, learned, warmth)` estimates with `finish_with` and, on an equal estimate
  and tie order, puts a warm start before the name; `pick` is it with nothing learned and no warmth known.
- **`why_here(job, cands, ctx)`**: when trust alone keeps a job here, the hub says why, in the design's words:
  "runs here: needs key `K`, which no runner may get", "runs here: N commits not on origin" (a public project's job
  whose commits the origin lacks), "runs here: project P is private; the only free runner is shared". The queue no
  longer calls it: its wait names each machine's refusal instead.
- **`filter(job, cand, send, cell, ahead)`**: a trust refusal of a job that AHEAD commits made private (a public
  project's job; `PlaceCtx::commits_not_on_origin`) says "N commits not on origin; runner R is shared", else "project
  P is private; runner R is shared". AHEAD changes the words only, never whether the runner passes.

Properties: `a_job_never_goes_to_a_runner_its_trust_forbids` over generated jobs, runners and modes.

### The disk's recording (`disk_learn`)

How many disk-heavy jobs help each other on one machine, worked out from the recorded runs. This module only computes: the
hub applies `learned` to its offers (docs/develop/hub.md, "The disk limit"), and `drgnx jobs disk` reports. No start rule or
controller of the runner reads it.
- **The facts.** The runner measures minutes (`Minute`, docs/develop/sleipnir.md, "The disk's minutes"), and the hub keeps
  one `Run` for each attempt (docs/develop/hub.md, "The recording of the disk").
- **A disk job** (`is_disk_job`): the upper quartile of its key's last runs that the hub keeps is 1,000 MiB or more; a key
  with no runs is one. The hub decides it at the start. A job called light counts from the minute in which it passed 1,000 MiB.
- **A look** (`looks`): one minute of the machine, with the disk jobs that ran and how many of them only waited (the sum
  of their waiting shares). A look teaches nothing (`Skip`) when a job was paused by hand or frozen, when the facts of a
  disk job are missing, when it holds minutes that were not measured (over 90 s in one), in a disk job's first minute, and when more than a quarter of the bytes were not from the jobs.
- **The number** (`State::after`, `learned`): it starts at 6. Three looks with under 0.75 jobs waiting raise it by one, if as many
  jobs as the number ran and one more was there or waited for a place (`mark_waited`); two looks with over 1.5 lower it by one,
  never under 6 (`LOWEST_LIMIT`: with fewer at one time the jobs take longer in all, 366 s in the mean at 3 and 233 s at 6 in
  the replay of 447 disk jobs). Nothing caps it. A look
  with more jobs than the number can only raise it. So jobs that run one by one never move it.
- **A shadow decision** (`shadows`): for each start of a disk job, what the rule would have done: start, wait because the
  number was reached, or wait because the most urgent disk job waited for over half of its time. It reads only the looks that
  ended before the start (test: `a_decision_knows_nothing_of_what_came_later`).
- **The replay** (`replay`): the recorded jobs once more with no limit, a fixed one and the learned one. The rule in it sees
  only the looks so far. The speed of N jobs together is the mean of the whole time, so it is a model and shows a
  direction only.
- **A full disk** (`Windows`, `Minute::windows`): how often the pause at a full disk (`Targets::disk_freeze`) would start to
  hold, by today's 15 windows in a row and by 12 of the last 15. The second rule is in use nowhere. Each window that closes is
  kept as the rule itself judged it (`Ctl::disk_window`, written where the count goes up): full, calm, or a job was paused in it.
  A calm window that was longer stands for as many as fit in its time, at most four. A row of windows goes on over the end of a
  minute. A pause, a minute that is missing, and a minute whose end nobody measured end it
  (test: `a_row_of_windows_goes_on_only_where_nothing_is_missing`). The windows are the machine's: all jobs of a minute carry
  the same ones, and the report takes them once (test: `the_windows_of_a_minute_count_once_for_all_its_jobs`). A minute has
  places for 32 windows; the report says how many minutes had more, and does not count them. A machine with its own `disk-freeze`
  judges by that, and the report says so from the settings of now (test: `the_disk_report_names_a_machines_own_rule_for_a_full_disk`). The report
  names no share of the time, because calm windows are counted short. Beside the starts it says in how many full windows each
  rule holds, because the second one can start less often and hold longer (test: `the_wider_rule_holds_longer_with_fewer_starts`).
  A start is no pause: the rule can find no job to pause. A real pause changes the windows after it. No rule reads the field
  (test: `what_a_window_was_is_told_and_never_read`).
- **Enough load:** seven days, not in a row, within the time asked for (30 days, as long as the rows are kept). A day counts with
  five or more starts beside three or more disk jobs, when each of these starts and every disk job beside it has its facts,
  and one minute of the day can teach (test: `a_day_without_facts_is_no_day_with_enough_load`). The report says on how many
  minutes that taught the figures stand (test: `the_load_line_says_how_many_minutes_taught`). With fewer the report says, for example, "TOO LITTLE, 5 of 7 days with
  enough load in the last 30 days", and the recording goes on. The day is the local date of the hub's machine (`Host::local_day`),
  and a start counts on its own day, though the job runs over midnight (test: `a_run_over_midnight_counts_on_the_day_of_its_start`).

### Learned placement (`learn`)

jobq §5.8 phase 3, generalised to runners (runners design §6.8.2, "with F2"). Learning changes estimates only: the
filters (trust, the pin, features, state, modes, the cell) and the cloud's terms decide as before.

- **`Ewma`**: the first sample is the average; each later one moves it by `ALPHA` (0.3) of the difference. A sample
  that isn't a positive finite number is ignored.
- **`Learned { link_bps, speed }`**: per runner and direction (`Dir::ToRunner`, `Dir::FromRunner`) the rate its
  transfers reached (`observe_transfer(runner, dir, bytes, secs)`; an artifact copy teaches both hops), and per
  `(machine, other)` how much longer `machine` takes than `other` on one history key
  (`observe_run(row, rows)`: a finished undisturbed run's time over each other machine's median of that key).
- **`expected_warm_cold(c, slot_near, images_present)`** (`expected_for(c, warmth)`): a start is warm with its slot
  present at a near key and its images present. Only the history rows of the same kind of start count while there
  are undisturbed ones, else all of them. From those rows: `c`'s own; else the machine with a learned ratio to `c`
  whose run is newest (ties: the name first in order), × that ratio; else the static rule.
- In **`finish_with`**, the learned link rate replaces the measured one when there is one.

**The cost of an input** (`place::inputs`, artifact placement spec §5.3): `make(input, machine, ctx)` is `Ready` when a
copy is present there, else the cheaper way: a copy from a machine that holds it (a copy still being built there waits
for it first), over the slower of its two hops (`relay_bps`: source to hub, hub to target), or a build there
(`may_build` says when that machine may not: no grant, no allow-list entry, its trust; `build_s` its learned time). A
copy that does not fit the machine's room is never chosen. `make_all` adds the inputs that share a link and takes the
largest of the independent ones; any input no way can make refuses the machine with its `Unreach`.

**The look-ahead** (`leidangr` `Queue::look_ahead`, at the end of each placement pass): every queued job that waits (ready
but not placed, or held for the jobs it needs) asks for its artifacts on the machine it is going to now: its own pin, else
the machine of the job it waits for (a chain of needs is followed). Each build that starts asks for its own inputs the same
way, so all the builds of a check are queued at once and each is held only for what it uses itself (the image, then what
runs in it), not one level per placement. A build that the machine cannot start now (`Unreach::CantStart`: memory or CPU in
use by a heavy stage) is queued there too and waits for its room. Each job wants its copies, so a copy is let go when the
last job that wants it ends: a stopped check leaves a build that another check also wants. It replaces the older ask when a
stage it waits for was placed.

With nothing learned and no warmth known, `pick_with` is `pick`; with no history every estimate is 10 minutes.
`rules_still_hold_under_learning` (a property) checks that, that a picked runner passes the filters and the cloud's
terms whatever was learned, and that the same inputs give the same pick whatever order they were learned in.

## Fairness (`fair`)

Within a priority, projects share by deficit round robin on machine-seconds over the last hour. `Drr::order(order,
eff, project_of, usage_last_hour_s, weights)` charges each job to its `FairOwner { project, submission }` (`submission`
is `None` until matrices ship, so a project is one flow; use and weights are the project's, by `ProjectId`) and reorders each run of one priority in the queue order (never across
runs, and P1 not at all): a project starts with its use ÷ its weight (default 1), the project with the least goes
next (on a tie, the one whose next job comes first), and each job charges it `quantum_s` (600 s) ÷ its weight. A
project that used less goes first, shares follow the weights, and one project's 400-chunk gate can't starve another
project's priority-4 work. `nothing_starves_under_fairness` bounds when each project's first job comes by the use
gaps and weights alone, however many jobs the others queue.

## Sets and crash isolation (`split`)

A suite's listed rows are cut by `chunks(rows, set_minutes, overhead_s, quiet_parallel, red_last, probes)`:

- the **probe chunk** (priority 2; parts of at most 40 names): the rows in `red_last` or `probes`, and the first
  `max(5, 10 %)` rows, in listing order;
- **the rest** in `chunk_count` near-equal contiguous chunks: `clamp(set_minutes / max(8 min, 4 × overhead), 1, rows)`,
  raised to the free parallel capacity when the machine is quiet, and to what 40 names a chunk needs.

`Chunk::selector(dialect)` is the dialect's argv items for the chunk's names (see "Dialects"), at most 40 names a chunk.
Every row is in exactly one chunk (`split_covers_every_row_exactly_once`).

Only a `crash` verdict splits (`splits`): an eviction, an OOM and an oomd kill are the machine's. `split_on_crash(chunk,
done_rows, listed)` names the suspect, the first listed row of the chunk without a result, and the rest after it
(`IsolateJob` at priority 2, `RestJob` at the chunk's). A set may spawn `max(3, rows / 10)` extra jobs
(`SplitBudget::split`, charging 1 for a lone isolated row and 2 with a rest); past that the rows are `not run (split
budget)`. `after_isolate` says whether the isolated row crashed alone (`crash`) or passed (`OrderDependent`).
`remaining_rows(listed, done)` is a lost attempt's requeue plan: the rows with no result, in order, so none runs twice
and none is dropped.

## Order-dependent crashes (`bisect`)

`bisect_plan(done_rows, suspect, budget = 4)` plans at most `budget` independent runs (they may run side by side) that
name the done row which crashes the suspect: the done rows are cut into `min(rows, 2^budget − 1)` contiguous groups
numbered from 1, and run `k` holds the groups whose number has bit `k` set, then the suspect. `find` reads which runs
crashed back into the group: a `Culprit::Row` for up to 15 done rows, a `Culprit::Group` (at most 7 rows for 100) when
more rows than four runs can tell apart. With no per-row lines there are no done rows, so `halves` cuts the chunk in two,
again until every part is one row.

## The controller's simulation (`sim`)

`sim::control_run` runs the controller over a desktop mix of jobs (the allocator's checks of 6.2). The old replay
of fixed slots is gone.

## The result cache's key (`cachekey`)

`cache_key(KeyParts)` is the SHA-256 (64 hex digits) of the schema version (`SCHEMA`, first), then every part of the
job's key, each length-prefixed, so changing any one part changes the key (`any_key_part_changes_the_key`).
`lookup(store, key, now, Want)` answers the newest stored **pass** at most 24 h old, and nothing for a gate, `--fresh` or
a timing run, nor for a red (`Stored::red`); the verdict is judged again from the stored counts under the job's current
`expect` (`verdict_of`, the rules a parser's judge applies), so a stricter threshold never reuses an old verdict.
`is_flaky` marks a key with both a pass and a red. The store itself is the shell's.

## What cloud machines may cost (`cost`)

Pure, for the hub's cloud meter (`docs/develop/hub.md`, "Runners: cloud spend"; design §6.7.5).
Amounts are USD, times seconds.

- `projection(month_spent, price_h, expected_busy_s, idle_s, running: &[RunningCost {price_h, remaining_s}])`: this
  month's spend, plus the new machine's price × (its expected busy time + the idle time), plus each running machine's
  price × what it is expected to run on until its idle stop. A start whose projection passes the cap doesn't happen.
- `cap_state(spent, cap, machine_hour) -> CapState {Under, AtCap, PastCapPlusHour}`: at the cap no new cloud work;
  one machine-hour past it, every machine stops now. `guard(spent, rate_h, check_s, cap, machine_hour)` is the state
  at the next check (the running machines' hourly total added for `check_s`), so the stop comes before the line.
- `stated_bound(Kind {Aws, Gcp}, max_machines, Hours {unattended_s, lifetime_s}, price_h) -> Bound {hub_up,
  hub_down}`: with the hub up, one machine-hour past the cap; with it down, max machines × the unattended lifetime
  (AWS: the machine's watchdog ends it) or × the lifetime (GCP: the provider's deadline does) × the price.

Tests [D]: the properties `projected_spend_never_passes_the_cap` (starts through the projection, machines running as
projected, time between the requests) and `the_bound_holds_hub_up_and_down` (machines that overrun, the guard every
60 s; then the hub gone and every machine ending by its own layer), and `the_bound_is_the_designs` (the design's
"2 machines × 2 h = about $1.64").

## Artifact keys (`artifact`)

An artifact is a job's output that other jobs use (a build, an image). Its key is a SHA-256 (schema `artifact/3`) over:
the resolved entry (toolchain and caches inlined; the 16 `SCHEDULING_ONLY` fields, among them `class`, are left out),
the image's platform digest, the tree's files that match the entry's `inputs` (path and git blob id), the overlay's
uncommitted files that match (path and sha256), the keys of the artifacts it uses, and the pack-overlay recipe files it
reads. `artifact::FIELDS` lists every field name an entry may have; `vordr::jobs` takes its allowed keys from it, so a
field is added in one place. The order of lists and of table keys never matters; a list inside the entry (steps, argv)
keeps its order. The role is not in the key: it decides the build's variant (`Variant`, `variant_of`: a `fetch` is
`any`, an `image` or a `command` keeps its role) and whose builds a consumer may use (`serving`: a gate only a gate's,
an author either, the gate's first; artifact placement spec §9.1).

`artifact::toolchain_identity` is the platform digest a toolchain image is named by (`sha256:` and 64 hex, nothing else);
`item_id`/`item_ids` give the disk register's ids (`artifact:<variant>:<project>:<key>`); `ArtifactBuild`, `Keep` and
`ImageBuild` are what the runner builds from. `caches::CacheSpec` is a named cache (`Sharing`: `shared`, `locked` or
`private`; a budget in GiB; `compiler` kind defaults to 15; `env` and `readonly_env`), `locked_state` the folders a
`locked` cache holds. `WaitReason::NotAllowed` is a pull of a digest on no allow-list of the job's project.

## Outputs (`outputs`)

A stage's build-output folders, as its preset declares them (`vordr::preset` reads the files; nothing here names a tool).
`OutputDecl` is `{name, path, point, mtime, reuse, trim}`: `point` says how the tool finds the folder (`Env(NAME)`, a
`Flag` list with `{dir}`, or a `Mount` at `path` under the source), `reuse` when a folder may be reused (`Always` or
`Lock(files)`), `trim` how the guard trims it. The hub puts the stage's declarations in `Derived::outputs`; the runner
mounts one folder per output by the one `contract(cwd, decl)` (2026-12-19): at the tool's default path `/work/CWD/PATH`
whatever the stage writes (a stage that declares `outputs` or `writes` gets the same mount as any other), plus the
variable of an `Env` point set to that path, so a script that ignores the variable and a tool that reads it both write in
the folder. The path is the same for every job, so package ids and compiler-cache keys agree across worktrees. A stage
that declares none gets no build folder. `inside_of` (`/outputs/NAME`) remains for the artifact builds only.

## Results of builds (`results`, `needs`)

What a build made has a name, `JOB/OUTPUT`, and the name stands for that one build. `Results` is the runner's record of
them; `Results::transition` is its one writer, and it takes no file, clock or thread.

- **States.** `Making` (the job writes in its own part, over the parts of the result it started from), `Ready` (the parts,
  top first; the source record; whether the job passed) and `Gone` with a typed reason. No event of one result changes
  another one. A part is a folder that nobody writes in after its job ended; it stays while a record names it. The next
  attempt of a job keeps the job's name, so its record takes the place of the one that the last attempt left.
- **Needs.** The hub sends the whole set of the results that a job needs (`needs::needed`), also of builds that did not
  start. The runner keeps the last set. A result in the set is never evicted. It can go only when its files are lost
  (a power cut, files that cannot be read) or when the user removes it. `spare` names the parts that the disk plan may
  take: those that no needed result and no running build has.
- **Mount.** A job names its result. It gets that result's parts, or a typed refusal: not ready, red, gone, another
  partition, another tree. There is no other result for it and no empty start.
- **The first stage** of a check has no name to ask for: `closest` gives the result with the fewest different files, then
  the one with fewer parts, then the newest. A result is a start only where `Depth::leaves_room` says so. One of exactly the
  depth waits for its flat folder; the result that it was built from has one part fewer and is the start until then, so no
  build is cold for the depth. A deeper one (made under a larger depth) is a start while a mount has room for one more part.
- **Restart.** A build with no process is `Gone{crashed}`. After another boot a result stays only if a sync covered each of
  its parts. The same restart twice changes nothing.
- **Durable.** A result can be used from its `Ready` event, and no job waits for a sync. A part is durable after the event
  `Synced`; `owed_sync` names the parts that owe one. A result with a part that is not durable is lost in a power cut.
- **The flat folder** takes the place of a result's parts in one event. The host makes it from durable parts only, and
  writes its names to the disk before that event; `owed_flat` names the results that owe one, the newest first: those with as
  many parts as the depth, and of the deeper ones only the newest of its place. The older deep ones are not worth a folder: the
  next builds start from the newest, and the disk plan takes the others with their parts. A cut before the event leaves the result on its parts.
  `taken_over` names the parts that only joined results have: the disk plan takes them before any other item.
- **The hub's rules** (`needs`). A check uses an earlier build only if the whole input key is the same (`built_whole`), and
  only after the runner said that it holds the result. A build that is lost runs again under a new job (`again_id`); after
  the limit (`jobs.sizing.build-again-max`) the job ends as infra with every reason (`after_loss`).
- **The name on a job.** `derived.start_from` holds the build's job, its whole key and whether the job may compile
  (`may-build`); `derived.result_key` is the whole key of the job's own outputs (`StageId::whole_key`: each file with its
  path, mode and content). A job that may not compile has its own history key (`history::NAMED`), so the memory of runs
  that compiled does not size it.

## Rows (`row`)

`Row { name, verdict, class, missing, excerpt }`. A verdict is `Pass < Skip < Fail`; `class` is the failure's kind
(`error` for a JUnit `<error>`). `stage_verdict(rc)` maps an exit code to a stage's verdict: `0` pass, a number red, and
`no-result` or an empty result infra.

## Dialects (`dialect`)

A dialect turns a set of row names into the argv items that select them: `args:TEMPLATE`, the only
one (resolved by `dialect::by_name`; the old tool-named dialects are refused with that advice). There is no default: a job without a dialect cannot select rows, and a
requeue runs it whole. `{rows}` must be a whole argv item; it is replaced by the selector's items.

## Placeholders (`placeholder`)

`placeholder::parts` is the one rule for what `{NAME}` is in a command or a variable: a lower-case word in braces, also after
a `$`; `{{` and `}}` are literal braces; any other brace is text. The runner expands with it (`sleipnir::artifact::expand`),
and `vordr` refuses an unknown name with it at the line of the pack or the preset, so the reader passes no text that the
runner reads as an unknown placeholder. `placeholder::literal_way` is the hint that both errors give.

## Schema `artifact/4`

`artifact/4` adds the keys `hosts`, `pins`, `config`, `tree`, `refresh` and `pinned`. `period_of` parses a `refresh`
value and `period_index(refresh, now)` gives the period; `KeyInputs.period` is part of the key.
