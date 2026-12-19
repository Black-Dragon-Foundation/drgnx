# forseti: the scheduler core

`crates/hub/forseti` decides which job runs where, when and with how much. It is pure: no I/O, no clock and no
threads. Time (`u64` seconds since the epoch) and machine state are parameters, and sizes are MiB. Its shells read
the machine and carry out what it returns:

- the hub's queue, for this machine and the user's runners;
- `sleipnir`, the runner, for its local admission;
- jobq, the org folder's scheduler, which pins a tag (`forseti-v0.N`) on `main`.

It depends on `serde` and `sha2` only (`cargo tree -p forseti -e normal`; `sha2` is the result cache's key), so it
builds for every target, Android's included, and brings no runtime into jobq. Its tests are pure ([D]) or run every order of a pure core with `skuld` ([A]).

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
is light. `Derived::io_heavy` marks a job that writes the disk hard (the pack declares it): only such a job waits on
IO pressure.

`project` is a `ProjectId`: the id the hub's project registry assigned (`ratatoskr`'s `runners::projects`),
never a folder name or a pack's `:project`; empty when the job's tree is in no registered project (such a job never
goes to a runner and waits as `WaitReason::NotRegistered(why)`). `role` is `Role::Author` (the default: an agent's or
the user's tip) or `Role::Gate`; warm state and artifacts are partitioned by it, and a gate never reads what an author
run wrote.

`Job` adds the scheduler's view: its id, its own priority, when it was submitted, its state, attempt, whether it was
evicted once, disturbed, or has a blocked caller.

`MachineState` is one machine as its probe read it: role, boot id, memory total and available, PSI, disk free and
total, the running jobs' declared disk need not yet written (`disk_unused_gib`), power, the last start, the running
jobs, features, and `others`, the other schedulers' reservations.

`Limits` are the machine's thresholds, never constants in the code:

| | `Limits::for_role(Dedicated, …)` | `Limits::for_role(Shared, …)` |
|---|---|---|
| floor | 2 GiB | 1.5 GiB |
| the user's reserve | none (0 MiB, 0 threads) | 4 GiB and 4 threads (out of `cores_usable`) |

`Limits::with_reserve(mib, threads)` replaces the reserve for any role (the machine's `jobs.sizing` keys of that role;
none keeps the role's value). A memory reserve above 0 is at least `MIN_RESERVE_MIB` = 1 GiB;
0 keeps the floor alone. The memory is taken from `admit::budget`; the threads come out of `cores_usable`, which admission
and the jobserver pool count (at least one core stays).
| PSI limits (`avg10`) | memory `some` 10 %, CPU 40 %, IO `full` 10 % | memory 2 %, the user's apps 2 %, CPU 20 %, IO 5 % |
| CPU overcommit | up to 1.5 × while the jobs are mostly idle | none |
| on battery | runs | no jobs |
| disk (`Limits::disk`) | §4.8's `DiskRules::standard()`, below | the same |
| light only | no | no (the laptop as a runner sets `light_only`) |

`Limits::with_io_pct(pct)` sets the IO limit from the runner's `--io-pct` (the desktop passes 35). `Limits::fixed_slots(n)`
admits by count only, for a hub with no Linux probe (macOS). jobq fills `Limits` from its own configuration.

**The toolcheck** (`toolcheck`): `Derived::tools` are the programs a job's image must have (its project file's
`tools`). They are the job's, not its command's: each executor runs the job's final command through
`toolcheck::argv(tools, argv)`, in `serve::platform::artifacts::prepare` (every stage runs through a runner, this
machine's own included; the hub's launch of an in-place job has no toolcheck). So a command a units plan put in place of the pack's is checked too, and a
missing tool ends the job with 127 and `toolcheck: the image has no NAME`
(`a_runner_stage_whose_image_lacks_a_tool_ends_with_the_toolcheck`).

## The disk (`disk`)

The editing-model design's §4.8, as rules the runner's guard (`sleipnir::sync::guard`) and the hub's register
(`ratatoskr::runners::disk`) both read. `DiskRules::standard()`:

| rule | value |
|---|---|
| `evict_below_gb`: the guard evicts below this much free | 80 GB |
| `stop_below_gb`: running jobs stop below it (`infra: disk`, the job that grew most first); admission keeps it free after a job's need | 20 GB |
| `build_idle_s`: build output (build dirs, a job's outputs) may go after | 24 h unused |
| `other_idle_s`: everything else may go after | 3 days unused |
| `recording_idle_s`: a recording may go after | 30 days unused |
| `keep_images_per_name` | the newest 2 |
| `quota_gb`: the owner's cap on what drgnx keeps on the machine | none unless set |
| `pace_io_full_pct`, `pace_max_s`: a removal waits while IO `full` is above 20 %, at most 60 s | |

`COMPILER_CACHE_GB` is 15. Every kind of item any line keeps is reserved in `ItemKind` (the runners' `job-folder`,
`output`, `artifact`, `build-dir`, `slot`, `cache`, `image`; the streams' `stream-worktree`, `stream-log`; the
records' `records-backup`, `store-backup`, `recording`; and `unknown`, a folder nothing registered); the disk engine adds `version`, `telemetry`, `mirror` and `model` when its
callers move. `rule_of(kind)` gives each its age rule: build dirs and outputs the build age, a stream log none
(pinned), a recording the recording age, every other kind the other age.

- **`state_of(item, now, active, pinned, rules)`**: `Active` (in use) beats `Pinned` beats the age: `Evictable` once
  unused for its rule's time, else `Idle`. An active item is never evictable (`state_of_never_calls_an_active_item_evictable`).
- **`disk_fits(need, free, running_unused, warm_reuse, rules)`**: `free − running_unused − (need − warm_reuse)⁺ ≥
  stop_below_gb`. The running jobs' unused need counts as taken, and the warm build dir the job would reuse as held.
- **`classes(items, now, pins, rules)`**: per kind, the items, bytes and evictable bytes: the disk report's lines.
- The wire's shapes live here too, pure: `DiskItem`, `Pins` (the hub's `active` and `pinned` ids, `learned_at`),
  `Why` (`floor`, `quota`, `cache-budget`, `ordered: …`), `Evict`, `Evicted` (with `refused` when the guard kept it)
  and `ClassUse`.

### The disk engine (`disk::policy`, `value`, `plan`, `state`)

The runner disk design (spec `2026-12-06-runner-disk-design`) adds a pure engine beside the rules above. The old API
stays until the guard, the register and the hub move onto the engine; then it goes. The engine takes no file, clock or
thread: every size is bytes, every time epoch seconds, and a test gives both.

- **Policy** (`policy`). `resolve(T, profile, raw, caps)` gives a `DiskPolicy` for a disk of `T` bytes, and the
  `Notice`s of what it changed.
  - The defaults are a share of `T` between a lower and an upper clamp: stop floor `S` 2 % (2 to 20 GB), `F_low` 8 %
    (8 to 80 GB), `F_high` = `F_low` + 4 % (4 to 40 GB), `total` 50 % (dedicated) or 25 % (workstation), `reserve` the
    lower of 5 % of `T` and a quarter of `total`.
  - The lower clamps shrink on a disk under 56 GB (to a seventh of the disk for `S` and the gap, two sevenths for
    `F_low`), so a 14 GB hosted disk keeps its floors of 2 and 4 GB.
  - Kind shares: pool (`output`) 45 %, `artifact` 20 %, `cache` 15 %, `image` 15 %, work 5 %. A job folder, a slot and
    a build dir share the work budget, held by `job-folder` (`class_of`). Shares are soft; `max` is a hard cap.
  - The floors must stay in order, `S < F_low < F_high < T`. If they do not, the three fall back to the built-in
    values together, with one notice that names each key and where it was set. Shares over 100 % scale to 100 %, with
    one notice.
  - The owner's caps (`OwnerCaps`) only add free space: a quota lowers `total`, a floor raises `S` and the two above it.
  - `slice_bytes` (256 MiB, `SLICE_BYTES`) is the size of one slice of a tree removal. `resolve` sets it; it is not a
    setting.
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
  planned), `Known{extents or blocks}`, or `Unreadable{why}` (the read hit its bound: its blocks count and a pass may
  remove it). A filesystem without extent sharing reads `Blocks` and `shared` 0.
- **The pass** (`pass`). `PassState` is `Idle`, `Planning{why}` or `Freeing{why, step, planned_bytes}`; `step` is its
  one writer. `why_due` gives the reason a pass is due (`Floor`, `Clean`, `Quota`, `Budget`; an order from the hub is
  `Order`). The disk hold (`hold::disk_hold`) takes no pass: a pass that runs holds no job.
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
  `max-age` or `keep`. Steps 4 to 6 wait for an idle machine. Steps 2 to 6 skip an item used within its `min-age`.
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
admission has no place for an offer: the hub holds the job off that runner until the runner's next `admit`, `finished`
or newer `room` (`docs/develop/sleipnir.md`, "Changes between versions", for its wire name).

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
`the_order_never_puts_a_lower_priority_ahead`, `a_higher_priority_that_fits_is_never_held_behind_a_lower_one` (one tick
on one machine: a job that fits and is not held for the head starts, and a job that starts beside the head's
reservation is over by the head's start) and `no_starvation` (a job a minute arrives and one starts, so
higher work never stops; every job still starts within three promotions, its expected time and the backlog).

## Admission (`admit`)

The model is a partitionable slot (jobq §5.4): each machine is one pool of cores, memory and disk, and each job
carves its share at start.

- **`budget(m, limits)`**:
  - `mem = MemAvailable − floor − reserve_user − Σ ours − others`. One of our running jobs counts
    `(reserve − current)⁺` from its first second, since what it uses is already gone from `MemAvailable` and its
    reservation (at least its p95 peak × 1.1) leaves it room to grow; counting the whole reservation while young counted
    the used part twice. `others` is `count_others` over `m.others` on `m.boot_id`; the probe has
    already dropped the reservations whose process is gone. Another scheduler's job counts `max(reserve, current)`
    whole, its use included: careful, since its `current` is that scheduler's last write.
  - `cpu = cores_usable − Σ expected CPU`: a job's mean from history, or its grant's cores when it has none
    (`Expected::known()` is false).
- **`admit(job, eff, exp, m, budget, limits)`** checks, in this order, and answers the first `WaitReason` that holds
  it back:
  1. with `fixed_slots(n)`: the count alone (`Threads` at `n` running), and nothing else;
  2. a `light_only` machine refuses a heavy job (`Mode`); power: `OnBattery` when the limits say no jobs on battery;
  3. `Limits::start_gap_s` (10 s) since the last start (`Gap`), except between two small jobs: none when the job's
     history peaks under `SMALL_PEAK_MIB` (1 GiB) and so did the last started job's (`MachineState::last_start_small`,
     from the scheduler's `LastStart`). A job without history keeps the gap. The hub feeds each job's history into
     admission: its own machine's admission and the `expected` of a runner's offer both come from the job's runs there
     (else elsewhere);
  4. memory: `budget ≥ mem_min` (`NoRoom`);
  5. CPU: `budget ≥` the job's expected CPU (its `cores.min` with no history), plus `(overcommit − 1) × cores_usable`
     while the running jobs use less than half their grants on average (`Threads`);
  6. the PSI limits, each reading strictly below its limit (`Pressure` naming `memory`, `app memory`, `cpu` or `io`).
     The app gate (the user's apps' memory `some`, 2 % on a workstation) holds every job; the IO gate holds only an
     `io_heavy` job;
  7. the disk: `disk::hold::disk_hold(free, need, reserved, stop)`, the stop floor free after the job's need and the
     running jobs' unused need (`DiskFloorStop` when free space is under the floor, `DiskNeed` with the numbers when the
     need does not fit above it). It reads the measured free space only: no disk pass holds a job. The runner's policy
     sets the floor (`limits.disk.stop_below_gb` is taken from `DiskPolicy::stop_floor` at each offer).

  8. IO bandwidth: the running jobs' expected MiB/s plus this job's must fit `limits.io_device_mbps` (`runner.conf`
     `[io] device_mbps`); with no figure, or a job without IO history, nothing is counted (`IoBandwidth`).

  `eff` is the job's effective priority; none of F1's checks reads it.
- **`admit_with_need(job, eff, exp, m, budget, limits, need_mib)`**: `admit` with the memory the job needs now (check 4
  reads `need_mib`, not `mem_min`); `admit` is it with `mem_min`. The runner passes 0 and sizes the grant after
  (`grant::size_for`), so the memory is judged once, against the need of the grant.
- **The grant** is `grant::size` (see "Sizing a job" below): the need, `{jobs}`, the reserve, the cap and the cores
  come from one function of the estimate and the machine. It replaces `size`, `size_capped`, `oom_rerun` and `jobs_for`.
- **`head_protection(job, eff, machine, expected_s, reservation, now)`**: the head's reservation applied to a start
  that `admit` allows: while `backfill_ok` refuses it, the job waits as `WaitReason::HeadProtection(head)`. With no
  reservation nothing is held. (F1's version, a hold after 600 s of waiting, is replaced by backfill.)

## Sizing a job (`history`, `estimate`, `warm`, `grant`, `rerun`, `sizing`)

The design is `docs/specs/drgnx/2026-12-06-job-sizing-design.md`. A job is sized from what its key measured, never from
a timer or a count of runs.

- **Rows** (`history::HistRow`, `rq_history`): `oom`, `timeout` and `evicted` runs are kept too. `RowSizing` holds
  `censored_mem` (the true need is above the peak: an `oom` at its cap, or an eviction above the reservation), `jobs`,
  `reuse` (`none`, `other-epoch`, `same-epoch`), `predicted` (`cold` or `warm`), `warm_figure_mib`, `censored_cpu` and
  `units` (the 20 biggest unit peaks). `queue::record_run` is the one writer; it prunes with `estimate::keep` in the same
  call, so the table and the queue's list agree.
- **The key estimate** (`estimate::of(rows, RunMode, &ShedHistory, evict_max) -> KeyEstimate`, pure; allocator design
  5.2): the one formula for each figure, read from the newest `WINDOW` (20) rows of the run mode (warm: a folder at the
  same epoch, not censored; else cold). `mem_p95_mib` is the nearest-rank p95 of the `need` peak, so with fewer than 20
  rows it is the maximum; a censored row (a real OOM) is a lower bound (`max(p95, highest censored)`); a warm run with
  no warm row reads the cold rows; a cold run with no cold row is `1.5 × max(all rows)`; rows of an older `mem_basis`
  give `1.5 × max` as a lower bound until a row of the new basis in that mode replaces them. `wall_p50_s`, `wall_p95_s`
  and `cpu_p50` (median of `cpu_s / wall_s`) read the undisturbed passes of the mode; `par_peak` is the peak
  parallelism. A key shed `evict-max` times is `protected` and `mem_p95_mib = max(p95, need at the last shed)`.
  `mem_p95_mib` is none only for a key with no rows. The figures are inputs of the controller, never grants. The
  window estimate below is `estimate::window_of`; Task 10 of the allocator plan removes it.
- **The window estimate** (`estimate::window_of(&Rows, &SizingSettings)`, pure): `Known` (a cold window and its envelope, the warm
  figure, the units, the parallelism, the source: this machine, a neighbour key, another machine), `Partial` (warm rows
  only) or `Unknown` (no rows, or only disturbed ones). A *cold* row borrowed no folder at the same epoch, or is
  censored, or measured a heavy unit at 80 % of its known peak. The envelope is the biggest sample of the last
  `cold-runs` cold rows; it never falls with age.
- **The need** (`grant::need(est, n, unit_mib)`): `max(256 MiB + sum of the n biggest unit peaks, the biggest cold
  sample at jobs ≤ n)`. `grant::size(est, ctx, settings)` picks the largest `{jobs}` whose `need × cap-margin` fits
  the room, reserves `need`, caps at `need × cap-margin`, and gives the cores (the CPU share, or the key's parallelism
  when that is less). A heavy job with no cold row is a *probe*: it reserves its whole cap and takes one of the
  machine's `probes` slots (`WaitReason::Probe`); the runner refuses an offer when they are full, and the hub then keeps
  that job off that runner until a `finished` frame, a `hello-ok` or a lost link of the runner (the queue's
  `Remote::probe_held`, docs/develop/hub.md). `grant::size_for(basis, key, spec, m, limits, budget, probes)` builds the
  context from a runner's own machine and the hub's `Basis` (the offer frame's `sizing`).
- **What a running job holds follows its use** (`grant::held_mib`): one rule for a probe and for every other job. A job
  starts at its grant (a probe at its ceiling), and from the first peak told the budget counts `peak × hold-margin`
  (`jobs.sizing.hold-margin`, default 1.25), never under `hold-floor` (`jobs.sizing.hold-floor`, 2048 MiB), never under
  the peak, never over the grant. A key with history counts at least its learned p95 peak (`Expected::mem_p95_mib`) at
  the margin from its start, so a build that is known to grow is not given away while its first peak is small; a key
  with a small p95 (a cached `clippy`) holds the floor. There is no age gate (an older rule held the whole grant for
  half of the expected time, and two young jobs then held 18 GB while they used 0.5 GB, runner finding F8). The cap
  (`MemoryMax`, the grant) does not change: the hold is a view of the budget, never a limit. One window remains: a job
  that grows faster than job-exec's look (every 1 s, in 64 MiB steps) can use more than it holds for one look. The
  memory ladder covers it: the grow rule (`GROW_AT_PCT`, 85% of the cap) raises the cap, the budget counts the real
  `MemAvailable`, and the `oom` re-run follows a kill. `memory.high` is not used for this: a throttle at the hold
  livelocked a job (proof 10j2), because a throttled job cannot tell its peak. The peak is a fact of the attempt's job-exec: it writes `mem-peak` (MiB) in the attempt's folder each time
  its peak grew by 64 MiB (an event on growth, no clock), and `serve` reads it at every machine read (`work::running_of`),
  so a restart restores the reservation from the folder. `probes` is the upper bound of probes at once; how many run is
  what the budget lets in. A stage writes no memory number (a `mem` line is refused when it is planned): its spec's
  `mem_mib.max` is `ceiling::AUTO`, and `ceiling::hard(spec_max, machine_mib)` is the one ceiling, the machine's room (the
  runner's per-job figure, else its usable memory). The grant, the live grow and the `oom` re-run go up to it and not past
  it; the figure of a key is its rows (the need, times `cap-margin`). A key with no cold row and not heavy starts at
  `light-cap` (`jobs.sizing.light-cap`, 1024 MiB); a heavy one is a probe that starts at `probe-start` (`jobs.sizing.probe-start`, 11264 MiB: about the largest single process of a Rust build at `hold-margin`), never over its ceiling, and never at the whole room (a probe must not hold the machine; a miss is raised ahead of the tokens or re-run by its `oom`). Only the attempt after `evict-max` evictions keeps the whole ceiling. A key with no rows of its own reads its siblings first (`forseti::sibling_keys`: the same stage on another tree-size bucket or selection; `Rows::neighbour`), so a tree that grew across a power of two does not start blind. A clean cold run ends an older `oom` row's `peak × oom-bump` guess. The room is never more
  than `SizeCtx::reachable_mib`: what is free if all our running jobs ended (the memory the OS and the user's programs
  leave, less the floor and the user's reserve). A demand above it would wait for a room that no end of any job can make
  (proof ipf12: the machine's total less floor and reserve was 2,786 MiB above it), and every job behind it. A disturbed run (paused,
  squeezed, evicted) never enters the cold window; a censored one stays, as the lower bound it is.
- **The warm mode** (`warm::mode`, `predict`): a key earns the warm figure when its last `warm-hits` warm predictions were
  all hits; the mode is a function of the rows. `warm-reserve` is `cold`, `typical` or `auto`.
- **The `oom` re-run** (`rerun::next(mode, max, prior, want_mib, ceiling_mib)`, pure): each re-run is strictly larger than
  every earlier attempt: a larger cap first, then fewer `{jobs}` at the ceiling; else `NeedsMoreThanTheMachine`; and
  `OomRerunsUsed` when the mode's count is used. The job store carries it out (`Event::Oom`, `Requeue::Oom`,
  `Job::oom_grants`): its own counter, apart from `Job::attempt`.
- **The settings** are `sizing::SizingSettings` (`jobs.sizing.*`), with `only_safer` for a repository's file. The
  triggers are `trigger::Triggers`. The hub reads the user's table (and the machine's keys under it) and puts the
  project's own table, kept in the job's `Placement::sizing`, over it through `only_safer`: a higher `cap-margin` or
  `oom-bump`, more `cold-runs`, a longer `settle` and fewer `probes` hold; any other change is refused by name in the
  hub's log (`leidangr::runners::sizing_table::resolve`).
- **A job with no history is a probe** (decided with the design's accepted doubts): a heavy job whose key has no cold row
  reserves its whole cap, not `mem_min`, and waits until the budget holds it. A job below the heavy bar (a light one)
  reserves its `mem_max`. Both cost room until one cold run is in the history; the alternative, a small first reservation,
  made the first run of a build end `oom` at a cap taught to nobody.
- **Paused jobs resume at once when a `serve` starts**: an attempt whose `disturbed` mark says `paused` (an earlier
  `serve` left it frozen) is unpaused at the start, not one per calm tick: a frozen job never waits for a ladder that
  is gone. The one-per-tick resume is for jobs this `serve` paused.
- **The ceiling** is one function, `ceiling::machine(mem_total, floor, role, s)` =
  `min(max_job_mib, mem_total − floor − largest_reserve_mib(role, s))`. The largest reserve of the role is the one that
  enters it (shared: the larger of `reserve-mib` and `away-reserve-mib`; dedicated: `dedicated-reserve-mib`), so a
  change of mode, free memory or the user's working set never moves it; `ceiling::reserve(role, mode, user_need, s)`
  is the reserve of the moment (shared present: `reserve-mib` and `reserve-threads`; shared away: the larger of
  `away-reserve-mib` and the user's need, no threads; dedicated: its own keys in both modes). The runner computes the
  ceiling and sends it in `hello-ok` (`ceiling_mib`); the hub keeps it as it is and computes none. The `oom` ceiling of
  a re-run is `ceiling::hard(mem.max, that figure)`: a job's own explicit maximum (a user's `mem_mib`) when that is
  lower; with no figure, an automatic job has no ceiling and the re-run asks what the estimate wants.
- **`why`** (`forseti::why`) words the sizing for `jobs why`: the estimate's state and source, the need at one job and
  at the run's `{jobs}`, the grant and why, the probe slot, the warm mode with its record (each prediction a hit or a
  miss), the ladder's trigger and last step (in the machine block), and each `oom` attempt with its end.
- **The jobserver** (`jobserver::tokens(&PoolInput)`): the smaller of the CPU and the memory the machine can give the
  pool, where the memory counts the biggest unit peaks (`PoolInput::units`), less the cores a waiting P1-P2 job needs, at
  least 1. `sleipnir` keeps the fifos (`Derived::jobserver` jobs take part), one for each job.
- **The allocation** (`alloc`, pure): `share(&[PoolJob], &Room)` says how many parallel processes each pool job holds:
  work-conserving, each job bounded by `ceil(parallel)` (else the room's cores), by priority, then dependents
  (`Derived::dependents`), then the time one more token saves, with the memory of one token the job's unit peak; every
  job keeps its first process. `room_mib` is the one computation of the memory room (the budget plus what the jobs hold
  beyond their use), for the sharing and for the check of a cap raise. `pool_cap(base, tokens, units, unit_mib, hard)`
  is the cap those tokens need; `sleipnir` raises the cap before it writes the tokens. `after_waiting(room, needs)` takes
  the needs of the jobs that wait for room (the room's refusals) out of the pool's room, smallest first, as many as it
  covers: the running jobs give tokens and memory back for a job that would otherwise start only after them.

## The jobserver and IO (`jobserver`, `io`)
- `io::weight_of` (P1 1000, P2 500, P3 200, P4 100, P5 50), `io::fits(limits, running, exp)` (admission's IO check) and
  `io::steps(pressure, limit, capped, jobs)` (the live cap: the lowest-priority `io_heavy` job at half its expected IO,
  one a tick; lifted at half the limit). `Expected::io_p95_mbps` is the p95 of `HistRow::io_mib ÷ wall_s` (`rq_history.io_mib`,
  migration 15).

## Backfill (`backfill`)

Slurm's backfill, jobq §5.6 phase 3: the scheduler reserves the head job's start, and a smaller job may start before
it only if it is expected to end first.

- **`reservation(order, eff, m, running_ends)`**: the head is the first job in `order` of the highest priority there;
  no other job reserves, so a P4 or P5 reservation never holds P1–P3 work. `order` lists the jobs that could start
  but for room, each with its `Need` (`Need::of(job, exp)`: its minimum memory, its expected CPU or minimum cores, as
  `admit` checks them). `m` lists the machines that may take the head with their budgets now. On each the head's
  start is the earliest of now and the running jobs' expected ends at which it fits `budget_at`; it reserves the
  machine where that comes soonest (ties: the name first in order), as `backfill::Reservation { job, priority,
  machine, at }`. None when it fits nowhere even once every running job has ended.
- **`budget_at(m, now_budget, running_ends, t)`**: the budget at `t`: each running job whose end has come gives back
  what the budget counts for it now (its use, what it holds beyond use, its CPU). A running job with no end listed
  gives nothing back; one past its end gives it back at once. Overcommit isn't counted.
- **`backfill_ok(job, eff, machine, expected_s, r, now)`**: another machine, the head itself and a job of higher
  priority than the head's always pass; otherwise the job must end by `r.at` (`expected_end(now, expected_s)`, rounded
  up to the second). So what backfill starts has given back what it took by `r.at`, and the head's start never moves.

`no_priority_le_3_job_delayed_by_a_reservation` and `backfill_never_delays_the_heads_start` (properties) check both
rules, and that the same inputs in any machine order give the same reservation.

## Eviction and drains (`evict`, `drain`)

- **`may_evict(victim, claimant, now)`**: a P1 or P2 claimant may evict a job at least two priorities below it, and
  only one that is restartable, has run less than half its expected time, and was never evicted before. A job is
  evicted at most once.
- **`preempt_victims(claimant, m, need_mib, now, misses_2min_goal)`**: newest first, until what they free (their use
  plus what the budget held for them) covers the need; nothing when the claimant wouldn't miss its 2-minute start
  goal, or when evicting every candidate still wouldn't free enough.
- **Drains** for whole-machine runs: one starts only with no P1–P2 work pending (`drain_may_start`), pauses while P1
  work is there (`drain_paused`), is given up after 1800 s (`drain_abandon`), and may evict running P5 jobs after
  900 s (`drain_may_evict_p5`). A timing run that has started is never stopped.

## Two schedulers on one machine (`reserve`)

A hub and jobq share the laptop; a runner and jobq the desktop; two hubs may share a runner. Each writes a
`Reservation { scheduler, pid, boot_id, start_time, job, reserve_mib, current_mib, expires }` per running job
(`sleipnir::linux::reserve` keeps them as files under `$XDG_RUNTIME_DIR/forseti/` and takes `admit.lock` around
each admission).

- **`count_others(rs, boot_id, alive, own_scheduler, now)`**: Σ `max(reserve, current)` over the reservations of
  other schedulers that are on this boot, whose process is alive (pid and start time, so a reused pid isn't taken
  for it) and that haven't expired. A job written twice counts once.
- **`ladder_actor(own, own_slice_mib, others)`**: at ladder level 2 or higher only the scheduler whose slice holds
  the most memory acts; a tie goes to the name first in order. **`ladder_acts(own, ours, others)`** is the call a
  scheduler makes: every scheduler, its own included, counted by the same rule, Σ `max(reserve, current)` with a job
  written twice counted once (its own counted by use alone lost to any young job of another's, so two hubs on one
  runner each stood down at danger).

`admitted_reservations_never_exceed_the_budget` (a property) and `admissions_in_every_order_stay_in_the_budget` ([A],
every interleaving of two schedulers' admissions under the lock) check that what both reserve stays within one
machine's budget; `a_job_is_evicted_at_most_once` checks the eviction limit over repeated rounds.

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
set holds. `owed` says what the runner removes at a phase: the reservation file and the job slice once the unit is down,
the folder once the record is closed. `settle` (and `sweep` over a set) is the restart rule, read off the machine (`Seen`:
the unit is up, the result is there): an admitted attempt the serve does not hold is swept (its launch state was in
memory); a launched one whose unit is gone, or that has its result, ended and keeps its result; a hold stays with its
deadline; run twice it gives the same. The reservation files of `linux::reserve` are a projection of the records (rebuilt
at the start by removing every file of ours that no attempt holding memory names).

`RoomOut` is what a runner says of its room (pure): a `RoomView { version, free_mib, stopped, held, waits }` on each
change (a step of free memory, the stop, what is held, a refused job whose need now fits) and at each refusal for room
(`refused`, with the need the runner sized the job at). `Version` is `(epoch, counter)`: the epoch is the runner's start
and never goes back (`epoch(now, stored)`), so a restarted runner's room is newer than any of its last life. The hub
keeps one `RoomView` per runner, replaced whole by a newer version (`RoomView::take`), and offers a job where
`offerable_job(job, minimum)` says it fits. `props.rs`' sibling `attempt_props.rs` runs random sequences of admissions,
refusals, launches, ends, link loss, runner and hub restarts with the hub's frames in any order: the runner holds no
more than it has, no phase goes back, a sweep twice is a sweep once, the hub never takes an older room, a hub that has
not heard its list of attempts ends none, and a refused job is offered no more by its minimum than by the need said.

## The ladder and other programs' load (`ladder`)

`ladder::step` is one tick of the memory ladder (pure). Three rules came from the proof runs of 2026-12-14, where the ladder
evicted a build twice with 24 GB available:
- A fall of `MemAvailable` (`Signal::MemFall`) asks danger only when the memory is short (under the floor plus
  `FALL_HEADROOM_MIB`) or the system's memory `some` is over its bar.
- On a dedicated machine and on a workstation only a job above its reservation is a victim (an eviction, on a
  workstation a kill). With none above, the step is `Action::Pause` of the
  job that uses most, for `LadderWhy::ExternalLoad {available_mib, floor_mib, ours_mib, others_mib}`.
  `split_load(m)` gives ours (the running jobs' used memory) and the others' (total less available less ours).
- `StepOut.detail` is a `CauseDetail`: the signal with the numbers it read. `why::ladder_line` shows its `text()`.
`moves(frozen, runners)` is the hub's rule for a job frozen for the load: the first runner with room for its reservation,
each runner's room taken by the jobs sent to it. `thaw_due(since, now, settle_s, available_mib, floor_mib)` is the hub's rule
for letting a frozen job go on: the settle has passed and the memory available is at least the floor plus
`TIGHT_HEADROOM_MIB`. `grant::size_for` makes the attempt after `evict-max` evictions a probe.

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
  `drgnx-runner.slice`. The table has no target for the memory some of the other jobs: the controller compares it
  with the slow target of memory some of the system.
- **The start rule** (`Fill` and an open `Hold`): `Pull` when every hold target is under, `free for jobs >
  est_mib + cache_margin` and `Σ need + owed + est_mib <= ceiling`. `free_for_jobs = avail − floor − reserve − owed`;
  `owed` is `owed-share × Σ (est − need)⁺` of the jobs younger than their `wall_p95`, in every mode. Each pulled job
  counts its whole estimate in `owed` at once, so several starts in one window settle by effect. A job with no rows is
  estimated at `cache_margin(0)` (away, dedicated) or `ceiling / 2` (present), starts alone and arms a one-shot 2 s
  settle deadline (`SettleDone`). The head of the hub's queue that this runner drains blocks every other pull until it
  fits (`Hold(Drain)`).
- **Stages** (on a window event only, one job per window; the rank is `rank::order`: lowest priority, youngest, fewest
  actions; a job near its end waits unless it is alone; a protected job is never shed, frozen or killed):
  slow when a slow target is reached (`memory.high` = `memory.current` of that moment); away and dedicated shed one job
  when a shed target is reached; present freezes one job (with swap, not in its cooldown) or, with no swap, kills one
  when the freeze target is reached. `Slow` goes on to shed or freeze only after four windows and only on the others
  (the user session's signals, the memory some of the jobs that are not slowed). A slow is undone in reverse order after
  two windows under the hold targets. A frozen job thaws when the pressure is under the hold targets and `avail > need
  + cache_margin`; its cooldown is `2 × 2^(freezes−1)` windows; one frozen longer than `freeze-max` is killed once.
- **Tokens** (AIMD): once per window plus one while the work slice's CPU some is under its hold target and a job can
  use one, halved while over, at most `cores − reserve-threads`.
- **A change of mode or role** writes the runner slice weights and the token total and holds one window; it never
  slows, sheds, freezes or kills. **The bounded re-read** is armed once per window only while the state is not `Fill`
  and a job waits. A `StateFrame` goes out only when it differs from the last one sent (`Ctl.sent`).
- **No pressure file** (`psi` false): only the platform's memory signal holds and slows; nothing is shed, frozen or
  killed.
Tests: `control/tests.rs` (rules), `tests/control_props.rs` (the invariants of 6.2 over random traces), `sim::control_run`
(the desktop mix). Until the settings table carries `near-end`, `owed-share` and `freeze-max`, `Knobs::of` holds the
pinned defaults.

## Memory safety (`safety`)

The pure half of jobq §5.5's four layers; the shell writes the top slice's `MemoryHigh` and `MemoryMax` every 2 s
and reads the PSI files every second.

- **The cap.** `static_ceiling(profile, mem_total)` bounds it while no scheduler runs (dedicated `MemTotal − 3 GiB`,
  workstation `MemTotal − 8 GiB`). `cap_target(ours_used, MemAvailable, reserve_user, floor, ceiling)` is
  `ours_used + MemAvailable − reserve_user − floor`, never above the ceiling. `cap_step(high, max, target, step)`:
  raising writes `MemoryMax = target + 512 MiB` first, then `MemoryHigh = target`; lowering writes `MemoryHigh =
  target` at once, then brings `MemoryMax` down by at most one step toward `target + 512 MiB`. The step is
  `STEP_MIB`, 1 GiB per tick: the oomd spike found nothing against it (lowering `MemoryMax` past use gives a kernel
  OOM within the tick, which classifies cleanly).
- **The ladder** is `ladder::step(&LadderIn) -> StepOut` (pure; `serve` and `LocalRunner` both call it, each keeping its
  own `Ladder` state). The levels are normal, tight, pressure and danger. Each signal (`trigger::Signal`: `mem-available`,
  `mem-fall`, `psi-full`, `psi-some`, `app-psi`) has a trigger (bar, window, `for`, highest level, own `settle`) that is a
  setting per machine; a fact must hold for `FACT_FOR_S` before it counts. At tight and above the machine stops admitting,
  but only while `MemAvailable` is under the floor plus `TIGHT_HEADROOM_MIB`: pressure alone, with memory to spare, never
  stops an offer (it may still order a victim); at pressure and above its pool shrinks to its floor (`StepOut::stop_admitting`, `shrink_pool`). The ladder then does
  *one* step and waits: a dedicated machine first pauses one unpaused long build, then evicts one job (`ladder::victim`: a
  job must free `free-share` of the deficit; then the job above its reservation, the lowest priority, the most growth,
  the fewest earlier evictions, the least wall time, the newest start); a workstation kills one. The wait is `settle`
  (15 s), or `danger-settle` (2 s; 5 s on a workstation) when the cause is a memory fact. The first read after a restart
  settles once; a memory-fact danger passes through it. `ladder_acts` keeps one actor per machine.
- **The throttle** (the oomd spike): a slice over `MemoryHigh` for `over_high_s`, or its memory `full avg10` above 50 %
  for 10 s, is the `psi-full` signal's and the over-high reading's trigger of the same step, so the throttle and the
  ladder never evict in the same window.

`cap_never_exceeds_the_static_ceiling` (a property) runs the cap tick after tick from the ceiling: `MemoryHigh`
never passes it, `MemoryMax` never by more than 512 MiB, and `MemoryMax` never comes down more than a step.

## Kill classes (`classify`)

`classify(&ExitEvidence)` tells kills apart, so a kill never reads as red. First match wins:

1. we evicted it: `Evicted`. The hub does not end such a job at once: it counts the eviction on the job (`Job::evictions`,
   in the store, so a restart keeps it; `Basis::evictions` is that count) and sends it back to the queue
   (`Requeue::Ladder`, "its runner's memory ladder evicted it" in `jobs why`) with no end, so the jobs that need it keep
   waiting. The eviction that reaches `evict-max` (2 by default), and any eviction of a job that may not run again
   (`restartable` off), ends it `evicted`; the end names the count, `evict-max` and what the machine had at its last
   report (`jobs why`). A host build (an image: `podman build` run by job-exec) is stopped by job-exec when it sees the
   kill reason, never by `podman kill`. The ladder does not pick an attempt again once its kill reason is written;
2. a reason written before our kill (`kill_reason`: the disk guard, the ladder, a setup refusal, a key not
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

- **`disk_need_gib(rows, declared)`**: the p95 of `disk_gib` over the last 5 undisturbed runs that measured it, else
  the declared need: history replaces the pack's value once it has a measurement.

- **`history_key(spec)`**: the kind, then the suite (a check's stage), the dialect and the class of the rows selected
  (`dialect::class_of`: `all`, `prefix`, `alt`, `other`; two dialects never share a key) and the tree's
  size bucket (`Derived::tree_bucket`, `floor(log2(MiB))` of the frozen tree, set by the hub at submit); or else the
  command with paths normalised (the job's tree and any `.claude/worktrees/<name>` path become `{tree}`, a
  `.claude/tmp` path `{tmp}`), so one command run from two worktrees has one history. Both end with the job's project:
  two projects' stages of one name are two histories, so one's fast runs never size another's time box
  (`two_projects_with_one_suite_keep_their_own_history`). Two selections of one class
  share an expected time and memory; a tree ten times bigger keeps its own.
- **`expected(rows, other, speed_ratio, suite_default)`**: the median time of the last 5 undisturbed runs on this
  machine, with their mean CPU and the p95 of their peak memory; else the same from other machines' rows, the time ×
  the static speed ratio; else the suite's default; else 10 minutes. The last two know no CPU or memory.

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
  the hub's text adds "on the Mac, brew install NAME", and for a `tool:` feature that `ratatoskr runner check` installs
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

## The replay (`sim`)

`replay(arrivals, machines, policy)` runs past arrivals (time, job, expected figures) through a policy and reports the
makespan, the mean wait and `cache_saved_s`. `Policy::FixedSlots(n)` is a pool of n slots, first come first served;
`Policy::Capacity` starts a job where it finishes first among machines with room for its cores and memory, still first
come first served. Neither models eviction, drains or the ladder; `cache_saved_s` is the run time of repeats within a
day, never of a gate, a fresh job or a timing run, an estimate (those jobs still run in the replay).

## The result cache's key (`cachekey`)

`cache_key(KeyParts)` is the SHA-256 (64 hex digits) of the schema version (`SCHEMA`, first), then every part of the
job's key, each length-prefixed, so changing any one part changes the key (`any_key_part_changes_the_key`).
`lookup(store, key, now, Want)` answers the newest stored **pass** at most 24 h old, and nothing for a gate, `--fresh` or
a timing run, nor for a red (`Stored::red`); the verdict is judged again from the stored counts under the job's current
`expect` (`verdict_of`, the rules a parser's judge applies), so a stricter threshold never reuses an old verdict.
`is_flaky` marks a key with both a pass and a red. The store itself is the shell's.

## What cloud machines may cost (`cost`)

Pure, for the hub's cloud meter (`docs/develop/hub.md`, "Runners: cloud spend"; design §6.7.5); jobq doesn't use it.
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

## Rows (`row`)

`Row { name, verdict, class, missing, excerpt }`. A verdict is `Pass < Skip < Fail`; `class` is the failure's kind
(`error` for a JUnit `<error>`). `stage_verdict(rc)` maps an exit code to a stage's verdict: `0` pass, a number red, and
`no-result` or an empty result infra.

## Dialects (`dialect`)

A dialect turns a set of row names into the argv items that select them: `args:TEMPLATE`, the only
one (resolved by `dialect::by_name`; the old tool-named dialects are refused with that advice). There is no default: a job without a dialect cannot select rows, and a
requeue runs it whole. `{rows}` must be a whole argv item; it is replaced by the selector's items.

## Schema `artifact/4`

`artifact/4` adds the keys `hosts`, `pins`, `config`, `tree`, `refresh` and `pinned`. `period_of` parses a `refresh`
value and `period_index(refresh, now)` gives the period; `KeyInputs.period` is part of the key.
