# Runners

A runner is a machine that runs the hub's jobs: your desktop, a cloud machine, a Mac. You add one with
`drgnx runner add HOST --trust mine` and list them with `drgnx runner list`. Your own machine runs light jobs too;
it is the runner `local`.
What runs on them is [jobs](jobs.md): `drgnx jobs` shows the live ones and starts your project's checks.

## Pause a runner

```
drgnx runner pause NAME      # no new job goes to NAME; `local` is this machine
drgnx runner resume NAME     # NAME takes jobs again
```

A paused runner gets no new job and no build or copy of an artifact. The jobs that run on it when you pause it run to
their end. Its health checks wait too, and `resume` makes the next one due at once. A job that only the paused runner can
take waits, and `drgnx jobs why J` says `NAME: paused by user (drgnx runner resume NAME)`. A job that may not go
to the paused runner (you fixed it to another machine, for example) does not wait for the `resume`. `drgnx runner
list` shows `paused by user: no new job (drgnx runner resume NAME)` under the runner. For this machine,
`runner pause local` is the same as `runner switch --jobs off` ([jobs](jobs.md), "This machine's switches").

`pause`, `resume`, `set`, `bench` and `unbench` change one runner, and one change of a runner runs at a time. When a long
change runs (an upgrade, for example), they wait 45 s for it, then say that nothing was changed and name it. Run the
command again when that change has ended.

The pause is kept in the runner's record with who paused it, so a restart of the jobs service or of the hub keeps it. `runner unbench` is a different
command: it clears the strikes of a runner that its failed health checks benched.

## When a job is slowed, shed or frozen

A runner may have other programs on it: yours, or another agent's. The `runners/list` answer has a `load` for each runner
(what drgnx jobs need and the jobs it froze). Each runner watches the pressure on its machine (the time its programs
wait for memory, CPU and disk) and keeps it under the targets of the setting `jobs.sizing.control`
([settings](settings.md)). The targets depend on the machine: a dedicated machine, a shared machine you are away from, and
a shared machine you use now (present). Over a target, the runner does one thing at a time, to the job of lowest priority
that started last:

- **Hold:** it takes no new job.
- **Slow:** it gives the job the least CPU. The job goes on, more slowly, and its memory gets no limit. The slow ends
  when the pressure is under the target, or the memory is no longer short, for two windows (4 s).
- **Freeze** (the machine has swap): it pauses the job and moves as much of its memory to swap as the machine needs. The
  job goes on by itself when the memory has room for it. Builds and code checks are paused before test jobs of the same
  priority. A job near its end is left alone, unless it uses more memory than its start was planned with (`need` in
  `jobs why J`). The time of a pause does not count against the job's time limit. If the job fails after a pause, it runs once
  more, and that run is not counted as a fail or a retry. After `freeze-max` (10 minutes) the job goes on, whatever the
  memory; only when you are present is it stopped. While a job is paused for memory, the runner starts only jobs that are
  more important.
- **Shed** (dedicated, or you are away): when no pause can help, it stops the job, which goes back to the queue (`shed`;
  `jobs why J` says so). After `evict-max` sheds (2) no runner sheds that job again.
- **Kill** (you are present and there is no swap): it stops one job, as for a shed.

The memory pressure of the machine (`mem-some-system`, `mem-full-work`) slows, sheds or freezes a job only when the
memory is short: when the memory free for jobs is less than `cache-margin-mib`. With memory free, the pressure only means
that programs read files again from the disk; then the runner takes no new job for a while, but it touches no job that
runs. The pressure of your own session (`mem-some-user`, `cpu-some-user`) always counts.

A job never moves to another runner while it is frozen. A health check job of the hub is never slowed, shed or frozen.

A job that does not fit on a runner now never slows, pauses or stops a running job, whatever its priority. The hub
keeps the room of that runner for it: the running jobs go on to their end, and a new job starts there only when it
fits beside them and the kept job still fits after it, or when it has a higher priority than the kept job. So the kept
job starts when the jobs before it have ended, at the latest. `jobs why J` names the runner and, for each job that it
waits for, its usual and longest time.

A job that needs more than a runner has even when the runner is empty keeps no room there: other jobs go on, and
`jobs why J` says what is missing (memory that other programs hold, the ceiling for one job, or the disk). The job
gets its room when that changes.

On a dedicated machine, or one you are away from, a disk that stays full of work for 30 seconds pauses one job too, when two
or more run (`disk-freeze` in `jobs.sizing.control`): the job that uses the disk most, of the jobs of the lowest priority. When
another program fills the disk, no job is paused. The job goes on when the disk is calm, or after 10 seconds when the pause did
not help. A full disk never stops a job.

`jobs why J` says why a job is paused and what it waits for, for example `paused by its runner: the memory was short (memory
pressure 22%); it goes on when its memory fits again`.

The jobs of a machine share its CPU and its disk by priority: a job gets at least twice the share of one of the next
priority when both want it, and all of it when it is alone. A job that a more important one waits for counts as that one.

While you are present on a shared machine, the runner's jobs get the least CPU and disk time (weight 1 of the runner
slice): your programs go first. When you are away, or on a dedicated machine, the weight is 100 again. A change of mode
changes only these weights; it sets no memory limit and stops no job.

## Add a Mac

A Mac runner runs stages with `os = "macos"` and jobs that ask for macOS, with the Mac's own tools. Each job runs under
the macOS sandbox (Seatbelt).

A Mac runner cannot do these things:

- containers, images, artifacts and fetch stages: a Mac job runs on the host;
- keys: a Mac runner never gets one;
- recorded keys and output keys: they need Linux;
- `git = "ro"`, `inputs`, `uses` and `outputs-mode = "scratch"` on a Mac stage ([job packs](job-packs.md), "Stages on a
  Mac");
- pause a running job when the machine is short of memory;
- tell that you are at the machine: a Mac is always `away`;
- show a GPU series.

To add one:

1. Use a Mac with Apple silicon and macOS 15 or newer, with 40 GB free on the volume of the runner's folder.
   `runner add` refuses a Mac with less.
2. In your own account on the Mac, install the Command Line Tools (`xcode-select --install`), Homebrew, and mise
   (`brew install mise`).
3. Create a standard account `drgnx-runner`. Allow it in Remote Login. Add the hub machine's public SSH key to its
   `~/.ssh/authorized_keys`. Do this in System Settings (Users & Groups, then General, Sharing, Remote Login), or in a
   terminal from an administrator account:

   ```
   sudo sysadminctl -addUser drgnx-runner -password -
   sudo createhomedir -c -u drgnx-runner
   sudo systemsetup -setremotelogin on
   ```

   `sysadminctl` asks for the new account's password. If Remote Login allows only some users, add the account to them:
   `sudo dseditgroup -o edit -a drgnx-runner -t user com.apple.access_ssh`.
4. Give the hub the Mac program. drgnx does not yet ship it, so build it on a Mac, from the same commit as your hub,
   with Rust installed:

   ```
   cargo build --release --locked -p sleipnir --bin sleipnir
   ```

   Run `drgnx runner add` once. It refuses and names the file that the hub lacks. Copy
   `target/release/sleipnir` from the Mac to that file on the hub machine. Do this again after each hub update.
5. Run `drgnx runner add drgnx-runner@HOST --trust mine`. It checks the Mac and names each thing that is missing,
   with the command that repairs it.

To run jobs as an administrator or as your own account, add `--allow-admin` or `--allow-own-account`. The refusal
says what the job can then reach.

A Mac has no image, so name the tools a project needs in its settings: `runners.mac-tools` (Homebrew packages, which you
install on the Mac) and `runners.mac-toolchains` (`rust@1.95`, which `runner add` and `runner check` install into the
runner's folder). Both `jobs run` and `jobs check` ask a Mac for them, and a job waits, naming what is missing, until
one has them. A tree that pins a toolchain (`rust-toolchain.toml`, `mise.toml`, `.tool-versions`) that the settings do
not name is refused before a Mac stage starts, so that no other `cargo` or `node` of the Mac runs it.

## One hub for each account

An account on a machine has one drgnx runner. A second hub that uses the same account is refused: its runner does not
start, and `drgnx runner list`, `drgnx jobs` and `drgnx doctor` name the folder and the process of the runner that has
the account. The rest of that hub works. To use a machine from two hubs, add it to each hub with an account of its own.

This is also so for your own machine, whose runner uses your account: while a second hub runs under your login, its own
runner is off.

The refused hub does not try again by itself, so that a restart or an update of the first hub keeps the account. When
the first runner has ended, run `drgnx runner resume NAME` (`local` for your own machine) on the second hub.

On a Mac, drgnx does not see the second hub. Keep to one hub for each account there: two hubs remove each other's files.

## The host key

When you add a runner, drgnx checks the machine's host key first. If your own `known_hosts` already knows the host,
the key must match, and nothing more is asked. If your `known_hosts` has another key for it, the add is refused and
both fingerprints are shown. If no key is known, `drgnx runner add` shows the fingerprints and asks you to confirm
them. Without a terminal, it refuses and prints the command to run again with the fingerprint:
`drgnx runner add HOST --trust mine --pin SHA256:...` (`--pin` can repeat). drgnx keeps the confirmed key with the
runner and uses only that key for the runner. If the key changes later, the link is refused with the old and the new
fingerprint, and nothing pins the new key by itself: check the change, then remove the runner and add it again.
The probe goes through your ssh configuration, so a machine behind a jump host works.

## What a stage writes

A stage sees your tree at `/work` as it was when the check froze it. It may write anywhere in it: a lock file, a
`junit.xml` at the top, `node_modules` in every package, a second build folder. Each run of a stage writes into a layer
of its own on the runner's disk, so nothing it writes reaches your tree, another stage or what the next check reuses;
the layer is removed when the stage ends and counts against the stage's `disk_gib`. The build folders your toolchain's
preset declares (`target`, `node_modules`, `build`) are kept between runs on that runner and shared by the stages of
one toolchain, so a test stage finds what its build stage built. A stage whose preset names a report (`junit.xml`) and
that ends without writing it says so in its log, naming the file; it fails when it must show rows (`min_ran`), and
otherwise its exit code decides (a build or a lint of that preset never writes the report). A stage that must change your tree says `writes` in the
project file and gets a private copy whose changes come back.

## Upgrades

`drgnx update` ([installing and updating](update.md)) upgrades the runners one at a time at its end, or leaves them
to their next link with `--runners later`. A runner that cannot be upgraded is named, and takes no jobs until
`drgnx runner upgrade NAME` works. A runner on another runner protocol than the hub stays linked, takes no job, and its
row says `old protocol N (hub M): drgnx runner upgrade NAME`.

A runner runs the hub's own build of its program (the bundle). After you upgrade the hub, the hub copies its bundle to
each runner the next time it links it, checks every file, and starts the runner's service from it. The runner's
trust, profile, features, island and IO limit stay as they were, and nothing needs adding again. If the copy fails
(the runner's disk is full, say), the runner keeps running its old bundle, and `drgnx runner list` shows an
`old bundle:` line saying why. Fix the cause, then run `drgnx runner upgrade NAME` to copy it again now. The old
bundle's folder goes at the runner's next cleanup.

While the hub copies a bundle (on a slow link it can take a while), the runner's state in `drgnx runner list` is
`copying the bundle (2 of 3, 41 MB of 120 MB)`: the file it is on, and the megabytes of the files already in. `drgnx
runner check NAME` answers at once with that state instead of waiting for the copy; only `drgnx runner upgrade NAME`
waits for it.

Before v1, an upgrade may delete the hub's stores and start them empty. The queue and history then start empty: jobs
queued at the upgrade are lost (start them again), and the hub learns what each runner holds from that runner's next
hello, so an artifact a runner holds is not built again (`already-present`) and nothing is rebuilt to find out. Run history starts empty too (each project keeps its own): the first runs of a stage get its
project file's time box, and later ones the box their own history gives.

`drgnx runner upgrade NAME` never kills a running job. No new job goes to the runner while it swaps. On a runner whose
user lingers (the usual case), the running jobs stay in their units: the old `serve` ends, the new one starts from the
new bundle, takes the running attempts back from their folders (one `serve` at a time holds the runner's lock), and the
hub sees them again at its `hello`. Nothing waits for them. The new bundle's copy must end before an attempt's grace (10
minutes) runs out. On a runner without linger the jobs end with the link, so the upgrade waits for the ones running, up
to 30 minutes. If any still run after that, the upgrade is refused and names them, and the runner keeps its old bundle
and takes jobs again. Stopping the command (Ctrl-C) puts the runner back the same way.

A restart of `serve` that the hub makes itself is planned: `runner upgrade`, the new bundle that an update gives,
`runner check`, `runner set` with a new island or IO limit, and `runner feature`. A link lost during such a restart
is never a strike against the runner, however often it is lost, and it never benches the runner.

A runner you just added, or one with a new bundle, takes no job until its health check passes: the check runs at
once, and the list shows `unproven: its health check runs` meanwhile. When the check fails, the list says why
(`unproven: its health check failed: …`); fix it and run `drgnx runner check NAME`, or wait for the next check five
minutes later. A runner that passed is checked again only on an event: a new link, a failed job that counts as a strike
against it, `drgnx runner check NAME`, or `drgnx runner resume NAME`. A paused runner is not checked. A check
whose test container ran out of time while the machine was over its memory, CPU or IO target proves nothing: it is no
strike, and the runner is checked again when its pressure is under the target, after five minutes at the latest.

## Disk

Every runner keeps its own disk in order. drgnx removes only what it made there and recorded, and never anything in
use: a running job's folder, its checkout and build folder, what a queued job will need, or what you pinned.

- **Below 80 GB free** the runner removes what has gone unused longest: finished job folders and outputs, then build
  folders unused for a day, then checkouts and caches unused for three days (recordings: 30 days), then images older
  than the newest two of each name.
- **A finished job's own build folders go when the hub collects its result.** A job that could not use a shared build
  folder built in folders of its own (`outputs/NAME` in its job folder); no later job reads them, so they are removed at
  once. The job's log, result and records stay for their keep time.
- **Below 20 GB free** no new job starts there, and a running job that keeps filling the disk is stopped as
  `infra: disk`, never a red test. It runs again elsewhere or later.
- **Your quota.** To cap what drgnx keeps on a machine, put this in its `runner.conf` (in the runner's folder):

  ```toml
  [disk]
  quota_gb = 200
  ```

  Over the quota drgnx removes whatever isn't in use or pinned, what is cheapest to make again first, until it is
  under. What a queued job needs and what you pinned stay, even over the quota. When everything that may go would
  still leave it over the quota (or over `total`, or over a kind's `max`), drgnx removes nothing that a job could use
  again, because that would lose work and gain nothing. It tells you instead: `drgnx runner disk NAME` names the
  biggest item that stays, what holds it, and the biggest part of a build result, which is the one to remove or to raise the
  limit for. An image that a job built as an artifact stays as long as
  that artifact stays, and goes with it. Each runner decides what to remove from its own disk; the hub only tells it
  what to keep, and the runner tells the hub which artifacts it is about to remove first.
- **Build output.** The folders a toolchain writes (cargo's `target`, a `node_modules`, a CMake build folder) are kept
  as the results of builds: a result is closed when its build ends, and the next build starts from it, so a second worktree
  rebuilds only what differs. A result is a stack of parts, one for each build. When a stack has 8 parts
  (`disk.stack-max`), the runner makes one flat folder of it, without the units that the last build did not use (the preset's
  `prune` rule). It is made of links, so no file is copied, and jobs run on meanwhile. The disk plan then
  removes the older parts when the disk needs room, and never one that a job uses or that a waiting job needs. The first start after the
  update removes the folders of the old output pool. `runner.conf` `[outputs]` is no longer read.
  `drgnx runner disk NAME` lists them.
- **Compiler caches.** sccache and ccache keep themselves at their cache's share of the disk: the runner sets
  `SCCACHE_CACHE_SIZE` or `CCACHE_MAXSIZE` for the job, and the tool removes its own oldest entries. A cache that is
  still over twice its share goes whole between jobs. A job's private caches (every cache of a job with a network) go
  when the job ends.
- **Slots and IO.** Several worktrees of one project each get their own checkout on a runner, as many
  as the free disk holds (at most 16; `[slots] max_slots = N` lowers it). No job starts while the machine's IO
  pressure (`full`, over the controller's 2 s window) is above the runner's limit: `drgnx runner add HOST --io-pct N` or
  `drgnx runner profile NAME --io-pct N` sets it (1 to 100; without it, the role's). IO priority needs the
  `io.cost` controller: `sleipnir setup io --root <runner folder>`, as root, turns it on, and the runner says when the
  disk has none.
- **On battery.** A runner takes jobs on battery too. `drgnx runner profile NAME --battery-ok off` pauses that: no
  job starts there until mains power is back, and `jobs why J` names the battery. It applies at once, stays over a
  restart and an update, and `--battery-ok on` ends it. For this machine use `drgnx runner switch --battery-ok off`.
- **A role and a reserve for you.** A runner is `dedicated` (only jobs run there) or `shared` (a person works at it too,
  and the jobs give way). A machine added with `runner add` is `shared`; one that drgnx starts in your cloud is
  `dedicated`; `--role dedicated|shared` sets it, and `drgnx runner profile NAME --role shared` changes it at
  once, with no restart. Any runner can keep memory and threads free: a shared one keeps 4096 MiB and 4 threads by
  default (`--reserve-mib`, `--reserve-threads`, and `--away-reserve-mib` for when you are away); a dedicated one keeps
  none (`--dedicated-reserve-mib`, `--dedicated-reserve-threads`). You can set the reserves of both roles on any
  machine; the role in use picks which apply. A reserve is at least 1024 MiB (or 0). The flags write the machine's
  `jobs.sizing` keys (`reserve-mib`, `reserve-threads`, `away-reserve-mib`, `dedicated-reserve-mib`,
  `dedicated-reserve-threads`; `[jobs.sizing.machine.NAME]`, see `docs/guide/jobs.md`), and that setting is the one
  place the value lives. The hub sends the role and the keys to the runner in a `machine` frame at each link and at
  each change, also when you edit the settings file: a running runner takes the new value with no new link.
- **Presence.** On a shared machine, drgnx knows whether you are there. You are there when you have a session at the
  machine that is active, not locked and not idle: a graphical or text-console login, or an SSH login with a terminal.
  The hub's own SSH login has no terminal, so it never counts. `drgnx runner list` shows `present` or `away` on the
  machine's line, from the runner's last report; a machine that cannot tell (no `gdbus` or `busctl`, no system bus, a
  Mac) is always `away`. While you are away the runner keeps the away reserve (`--away-reserve-mib`) or, if larger,
  what your own session uses (`app.slice` and `session.slice`). A change shows at once: nothing asks on a timer. The
  mode does not yet change which jobs start.
- **Retries.** The counts of tries (a bundle copy, an attempt that could not start, the strikes that bench a runner,
  the health checks that cannot tell) are `jobs.sizing` keys, listed in `docs/guide/jobs.md`. The one count only the
  runner decides, how often the end of an attempt may fail, is `[retry] end_tries = N` in `runner.conf` (5 by default).
- **Removal is gentle.** While the disk is busy (IO pressure above 20 %) the runner waits, up to a minute, before
  each removal.
- **Your laptop** runs light jobs only and keeps 2 GB of memory for you. When your apps need memory, no job starts;
  when the machine runs short, drgnx stops its newest job and runs it again later.

See and steer it from a terminal:

| Command | What it does |
|---|---|
| `drgnx runner disk [NAME] [--json]` | each runner's free space, what drgnx keeps, your quota, btrfs's unallocated space, the floors `S`, `F_low` and `F_high` and the most drgnx may keep, the use per kind (with its budget, and how much may go now), and, with NAME, the 256 biggest items with their size and state: `active`, `idle`, `evictable`, `pinned`, its reason, its value per gigabyte (`(prior)` until a cost is measured), cost, uses and style |
| `drgnx runner reclaim NAME [--dry-run]` | removes now what is unused as long as its kind's max-age (a kind with no max-age is never taken) and not pinned or in use; `--dry-run` only lists it. The answer is the whole list and its `total`: a dry run is asked page by page, and a real order whose list was cut says how many it removed |
| `drgnx runner disk-why NAME ID` | says why an item (its id from `runner disk`) is in its state: the state and its reason, the step and the setting that planned it, a refusal, and the `disk.*` settings that name it |
| `drgnx runner pin NAME ID on\|off` | keeps an item (its id from `runner disk`) whatever its age, or lets it go again; a pin of yours holds even over your quota, where a queued job's need does not |
| `drgnx runner net [NAME] [--json]` | each runner's network as its last probe read it: every interface with its kind (`ethernet`, `wireguard`, `tun`, `bridge`), state and MTU, each address with its class (`lan`, `cgnat` for a tailnet, `public`, ...), the overlay tool its name suggests (a guess), and notes: a tunnel that is down, a tunnel MTU that leaves no room for its header. It reads facts and changes nothing |

A folder in the runner's folder that drgnx didn't make or record is listed and kept. On a btrfs disk `runner disk`
also shows the unallocated space, since the free space it reports may not all be usable.

`runner disk` shows every file system the runner's folders live on, by its mount and type, with what its adapter
reads: ext4's error count, xfs project quotas, zfs pool fullness and snapshots, bcachefs's rebalance, f2fs's cleaning,
apfs snapshots, and tmpfs as memory. A quota that is smaller than the free space is the limit; free inodes below a
tenth, a disk that flipped to read-only and a network file system are marked. The number `ours`
and the limits (`total`, the quota, the budgets) count the bytes that the disk gave, after compression, so they agree
with `df`. On a disk that compresses, a second line says the count before compression, and the size of one item or one
kind reads `~`: it is an estimate, because the file system says its use only as a whole. On another btrfs disk the sizes
read `≤`: shared extents may be counted twice. On a disk that also holds other data, the used bytes can be more than the
count; the count is taken then.

- **btrfs:** under 32 GiB unallocated warns, under 16 GiB is an alarm. Neither removes something nor holds a job: a btrfs
  disk can have much free space inside its chunks with little unallocated. You get a notice at most once a day while
  unallocated is under 16 GiB, or while over 50 GiB of data chunks sit unused and btrfs's reclaim counters have not
  moved for an hour, and one line when it clears. The notice names the command to run, for example
  `sudo btrfs balance start -dusage=50 /srv`; drgnx never runs it, nor anything with `sudo`.
- **A read-only disk** holds every job. When the disk is writable again, the jobs go on at the next free-space check, 30
  minutes at the latest (with `disk.check` at `auto`). **A network file system** is shown and holds nothing.
- **Merged work goes first.** What a merged or retired worktree left (slots, build dirs, outputs) is removed before
  anything else, at any age; an integration worktree's never.
- **Hosted and ephemeral storage.** In `runner.conf`, `[disk] hosted = true` scales the floors to the disk (a seventh
  of it stops work, two sevenths start cleaning) and logs the notices instead of asking you; `[disk] ephemeral = true`
  pins nothing, since the disk may vanish.
- **`is measured`** in `drgnx runner disk` stands where the runner has not read a size yet. The limits on what drgnx keeps
  are judged with the sizes that are known.
- **Below `clean-below`, the cleaning goes first.** The runner starts no new job until its cleaning pass is done, and a
  removal does not wait for a quiet disk. Over that floor a removal waits while the disk is busy, but not while drgnx keeps
  more than the limit you set (`total`): then it removes down to the limit at once, also while jobs run. It never removes what
  a job uses, what a queued job needs, what you pinned or what was used in the last 15 minutes; if the rest cannot meet
  the limit, the report names what holds it.
- **A build result that is stuck** has a line of its own in `drgnx runner disk`, with the reason: until it is repaired, a build
  there may start from an older result.

## Watching a runner

Every runner samples itself: its CPU, memory, pressure, disk and network, and each running job's CPU, memory and IO,
once a second (kept 14 days), and as fast as every 5 ms while you watch.

| Command | What it does |
|---|---|
| `drgnx runner top [NAME] [--every MS]` | a live view of the machine, its slots and its jobs, redrawn until you end it (the first ready runner without a name) |
| `drgnx runner telemetry NAME [--since 1h] [--level runner\|slot\|reservation\|job] [--ids A,B] [--step MS] [--json]` | the stored history, with each window's lowest and highest value kept so a short spike still shows; `--json` for scripts |

A line `not read: DAY.bin` says that the runner could not read that day's file, so its part of the history is not there.

To change the rates, put this in the runner's `runner.conf`; it applies within a second, with no restart:

```toml
[telemetry]
store_ms = 1000      # the width of a stored point
live_min_ms = 5      # the fastest a viewer may ask
disk_every_s = 60
gpu = true           # off: the GPU is not read
```

On an NVIDIA machine drgnx reads the card through the driver's own library (nothing to install), on an AMD card
through the kernel's files: utilisation, memory used and total, temperature and power, for all the cards together. A
runner with no GPU, no driver, or a Mac (not yet), shows no GPU series and says nothing is wrong.

## The link to a runner

`drgnx runner list` adds a line for a runner the hub has heard and read the clock of:
`ping 24 ms · skew -0.35 s (±12 ms) · heard 5 s ago`. The ping is the round trip of the last check, the skew is the
runner's clock minus the hub's (and how sure that is), and heard is when any message of the runner last came (in minutes
after two minutes). A runner the hub has not heard since it started has no such line. When the runner's last report of
its free memory and CPU was read more than 2 s ago (a busy machine answers late), a second line says how old it is:
`ready 7 s old`. When one of the runner's own calls (an admission, a start, a sync, a read of the machine) has run for
60 s or more, a line names it: `serve's `start` (j1.1) runs for 75 s`. The hub's log gets one warning for each such
call. When the runner's machine gives it no file watches (the limit of watches or of open files is used up), the
runner looks at its jobs' folders every 100 ms, which costs CPU. A line says so: `file watches unavailable: REASON;
pump falls back to a 100 ms look`, and the hub's log gets one warning. Raise `fs.inotify.max_user_watches` or
`fs.inotify.max_user_instances` on that machine.

## A proxy

drgnx does not put the proxy variables (`HTTPS_PROXY`, `HTTP_PROXY`, `ALL_PROXY`, `NO_PROXY`, in either spelling) into the
environment of the process that keeps your runners: their address can hold a password. Your jobs, the calls to a cloud and
your cloud credential command get them from your shell's environment. `ssh` does not get them. When your `ProxyCommand`
needs a proxy, name the proxy in the command itself, in `~/.ssh/config`:

```
Host build-box
    ProxyCommand nc -X connect -x proxy.example.com:3128 %h %p
```

A runner that does not connect, while your environment has a proxy, says so in its message.

## When the jobs service does not answer

The queue of jobs and the links to the runners are in a process of their own, the jobs service, which the hub starts and
keeps. When it ends, your sessions, your files, your edits and the search go on. The hub starts it again by itself, in some
seconds. A question at that time gets the error `unavailable`: it never means that there is no job.

**Your jobs go on**, on a runner and on this machine, and the service takes them back at its start. A job that waited in
the queue still waits, and `drgnx jobs why J` says "the jobs service restarted". Two kinds of job on this machine cannot
go on, and end as `infra`:

- a job with keys: the socket that gave it the keys went with the service;
- a container job with the network: its way to the network went with the service.

The work of such a job can be half done. drgnx does not start it again by itself, because a command that runs a second time
can do harm. Look at what the job wrote, then start it again.

`drgnx jobs check` that follows a check waits for the service and goes on with the same check. A call that starts or
stops something, and that had reached the service when it ended, is not made again by itself: nobody knows whether it was
made. `drgnx jobs` shows it.

When the service ends again and again within a minute, the hub leaves it down and tells you why. The jobs that run go on.
`drgnx services restart runners` then starts it again, with no restart of the hub.
A `jobs check` that follows a check, a `jobs log -f` and the live view of `drgnx jobs` then end with the exit 75 (no
result) and name that command.

While the service is down, nobody looks at the time box of a job that runs on this machine. On Linux with systemd, systemd
ends the job one minute after its time box. A Mac has no systemd: there the job goes on until the service runs again, and is
then ended at once.

## Keys

A job names the keys that it needs, and each name must be on your list `runners.job-keys`. The hub keeps the values in its
memory only. Before a job gets one, the hub looks at the list again. When you take a name off the list while a job waits for
that key, the job ends with `key not delivered` and the reason. When you have not given the key yet, the job waits and
drgnx asks you for it.

`runners.origin-key` names the deploy key that a runner of yours fetches a private commit with. It is never a variable of
a job. When it cannot be used, the commit goes from the hub's machine, and a notice and the last line of the log say why.
A file in a repository can set neither of the two. A runner with the trust `shared` gets no key.

`drgnx runner audit` shows which key was given for which job (`lease`, with the reason when it was refused), sent to
which runner (`sent`), and read by the job (`use`). It never shows a value.

## Memory peaks

Every runner job records its biggest processes by memory peak, sampled from its cgroup every 50 ms and read once more
as each process ends, so a short-lived compiler shows too. `drgnx jobs peaks [JOB] [--top N] [--cursor C] [--over 3G]` lists them
biggest first, by command and the unit it worked on (the first path on its command line), for one job or for every job. `--over 3G` lists only the units above that size. The hub also learns a stage's expected
memory from the p95 of its last 10 runs' peaks, so the declared memory is only the first guess.

## What the disk can do

Jobs that read and write much help each other only up to a number; one more then makes all of them slower. Each runner
measures, minute by minute, how long its jobs waited for the disk. The hub learns that number for each machine from these
figures and **applies it**: it gives a machine no more such jobs than the number at one time. A job that reads and writes
little (under 1,000 MiB in most of its last runs) is not counted and does not wait. The number starts at 6, moves by one,
and is never under 6: with fewer at one time the jobs take longer in all (in a replay of 447 jobs the mean time was
366 s at 3, 242 s with no limit and 233 s at 6). A job that waits says it in `drgnx jobs why J` ("the disk limit: 6 disk
jobs of its priority or higher run or wait for a place, and the disk takes 6 well at one time"), and the machine's line
in `drgnx jobs` says the number and how many jobs wait. A job that has no earlier run counts as a disk job. A job that
you started with `--force` does not wait for this limit.

A more urgent job does not wait for a less urgent one: only the jobs of its priority or higher count. While a more urgent
disk job waits, one place is kept for it, and while it waits for the limit, its memory too: a less urgent job starts
beside it only when it fits beside that memory or usually ends within a minute.

To switch the limit off for a kind of machine, set `disk-limit = false` under `jobs.sizing.control.dedicated`, `away` or
`present` (or under the machine's own `control`). The figures are recorded all the same.

`drgnx jobs disk [--days N]` shows for each machine whether the limit acts, with its number, and what the figures say: how
many such jobs work well together, how often a limit would have let a job wait, and how long the same jobs would have taken
with other limits.

It also shows how often the rule that pauses a job at a full disk would start to hold: today's rule (15 windows of 2 s in a row)
and, for comparison only, 12 of the last 15 windows. The second rule is not in use. A start is not a pause: the rule can hold
and find no job to pause.

The figures of a report need seven days with enough load within the last 30 days. A
day counts when five or more such jobs started beside three or more others and all of them have their figures; the days
need not follow each other. Until
then the report says TOO LITTLE and how many days there are. It also says on how many measured minutes the figures
stand, how many runs lack their figures and why, and which were paused by hand and count in no figure. A restart of the hub,
or a sleep of its machine, takes the figures of the jobs that run at that time, so such a day may not count.

## Projects

A runner takes only jobs of a **registered project**. You register a repository once (`drgnx jobs project add
PATH`, which prints the id), through the hub's methods:

| Method | Params | Does |
|---|---|---|
| `jobs/project-add` | `{path, name?}` | registers the repository `path` is in |
| `jobs/project-list` | `{}` | the registered projects: id, name, origin, root commits, send mode |
| `jobs/project-remove` | `{id}` | forgets a project and its clones |
| `jobs/project-send` | `{project, mode}` | sets the project's send mode (`all`, `heavy`, `none`) in its project-local settings |
| `jobs/move` | `{job, machine}` | pins a waiting job to a machine |
| `jobs/force` | `{job}` | starts a waiting job past the soft holds |
| `jobs/pause`, `jobs/resume` | `{job}` | holds a queued job or freezes a running one; queues or thaws it again |
| `jobs/priority` | `{job}` or `{tag}`, `{priority}` | sets the scheduler priority of live jobs |

The hub records the repository's root commits (every one: a repository may have several), its origin URL and the name
(default: the folder's), and gives the project an id. Every clone and worktree of that repository is that project: the
hub maps a clone (by its git folder, which all its worktrees share) to the project the first time it sees it, by the
same origin and a shared root commit, and afterwards checks the mapping with one object lookup, so a clone deleted and
replaced by another repository at the same path is looked up again. A fork with another origin is another project (its
caches are not the upstream's). Refused: a shallow clone (`git fetch --unshallow` first: its cut-off commit would look
like a root), the same repository a second time (`… is project "NAME" (ID) already`: checked before the name, so a
copy of a registered repository is told which project it is), and a name already taken by another history. A
project's identity is its root commits: a copy whose first commit differs (other files, another date) is another
history, even under the same name. `drgnx jobs project remove ID` forgets one. Only you register or remove
projects; an agent's connection is refused.

A check on your own runner takes your changed files and the new files that git does not ignore, also those on your
private list.

**`fuse`** gives a job the device `/dev/fuse` and no other right, for tests that mount a file system of their own (with
`sandbox`, which lets the job make the namespace for the mount). It is off until you turn it on for one project on one
`mine` runner: `drgnx runner feature NAME fuse on --project P`. The risk: the job reaches the kernel's FUSE code.

Feature opt-ins (`sandbox`, `udmabuf`, `render`, `kvm`, `fuse`, `build-net`, `ptrace`, `nested-containers`; `ptrace`,
`nested-containers` and the others are only for a `mine` runner) and allow-lists (`drgnx jobs allow PROJECT image|tool|host|net|build-net VALUE`: what a project's jobs may pull
or run; an image digest not on the list makes its job wait and say the command that allows it) name a project by its
id. Budgets, caches and fairness do too. This machine is the runner `local`, a program of its own (`sleipnir serve`) that the hub's jobs service keeps: if it stops, the service starts it again, and
after 4 stops inside 60 seconds it stays down, with a notice, until you run `drgnx services restart runners` or the hub restarts (see [When the hub stops answering](hub-stops-answering.md)). 

**A job on this machine when the hub or its jobs service stops.** A job that was started here goes on, and the next start
takes it over with its time box and its stall limit. If the job ended before that, it keeps its own result; only a job
that left no whole result, or one from before a restart of the machine, ends as `infra`. (A power cut can lose files
that the job wrote, so a result from before it is not safe to keep.) If the time box ends while no
hub runs, systemd ends the job (and podman its container) one minute later, and `drgnx jobs why J` says that the time box ended while the jobs service was down.
A Mac has no systemd: there the job goes on until the jobs service starts again, and is then ended at once. A job that was only
about to start when the jobs service stopped has not run any of its command, and starts again from the queue.

**Building images with the network: one consent per project.** An image built from the tree (a stage's toolchain
image) reaches the network while it builds. `drgnx jobs allow P build-net mine` lets every `mine` machine (this one
and your own runners) build P's images so; `mine` is the class's one value. A `my-cloud` or `shared` runner needs its
own grant, `drgnx runner feature NAME build-net on --project P` (`runner feature local …` is this machine's own).
A machine's owner may keep its builds off the network whatever you allow: `build-net = "off"` under `[features]` of its
`runner.conf`. Without a way to build, an image build waits saying which command allows it.

A machine whose owner mounted the file-system matrix offers it to the tests of build results with
`fs-matrix = "PATH"` under `[features]` of its `runner.conf`. `test/runners/fs-matrix-setup.sh DIR` in the source tree
makes the mounts in a folder of your own (it asks sudo for each mount unit and prints the command first) and prints that
line, with `PATH` set to `DIR/mnt`; `--status` says what is there, `--remove` takes all of it away. A stage that asks for the
`fs-matrix` feature is placed only on such a machine. An ext4 mount must have no `lost+found` folder: the runner mounts
the matrix with podman's `z` relabel, which cannot open that root-owned folder (the setup removes it; `--status` says
whether it is there).

**Containers inside a job: `nested-containers`.** A stage that names it (`features = ["nested-containers"]`) runs its own
podman containers, for example a fleet of fake runners. Its job is id 0 of its own user namespace, which is your user on
the machine: `--user=0:0` in place of `--userns=keep-id`, the capabilities CHOWN, DAC_OVERRIDE, FOWNER, SETUID, SETGID,
SETFCAP, SETPCAP, SYS_ADMIN, NET_ADMIN, KILL and SYS_CHROOT (its podman unpacks image layers in a chroot) inside that
namespace only, and the `sandbox` arguments. SETPCAP is there because the job's own podman takes capabilities away from
the containers it starts. It permits three things (capabilities(7)): to drop a capability from the bounding set, to add
one from the bounding set to the inheritable set, and to change the securebits flags. It cannot add to the bounding set,
so it gives the job no capability in that namespace that is not in this list. `no-new-privileges`, the default seccomp
profile and "no network" stay. The job's tree is a layer of its own, for this job as for each other: what it or its
containers write in `/work` goes away with the job, and the source under it is not changed. What it gets read-only (its
artifacts, `/work/.git` and the git objects) is a read-only file system of its own over the runner's folder, so the job
cannot make it writable. It does not get the gate's part of a compiler cache (`/cache-gate`). Everything it starts is in
its own cgroup, so its memory and CPU caps cover it. It is off by default:
- the machine offers it only when its podman is rootless, it has cgroup v2, unprivileged user namespaces (and no AppArmor
  rule against them), 65536 ids for your user in `/etc/subuid` and `/etc/subgid`, a kernel of 5.13 or later, and a
  runner folder on a file system that overlay mounts. The runner list shows `nested-containers`, or
  `nested-containers-no:WORD` with the reason (`off`, `root`, `cgroup-v1`, `userns`, `apparmor`, `subuid`, `kernel`,
  `overlay`), and a job that waits for it says the same. drgnx never changes a setting of the machine to get it;
- a machine's owner turns it off with `nested-containers = "off"` under `[features]` of its `runner.conf`;
- you allow it for one project on one `mine` runner: `drgnx runner feature NAME nested-containers on --project P`.
  A shared or my-cloud runner refuses it. As with `jobs allow`, P is the project's name or its id (`jobs project
  list`); the hub keeps the id, which is what a job carries. A text that names no registered project is refused.

The risk: root in a user namespace reaches kernel code (mounts, network devices) that a plain job does not, and a bug
there can let a job become root on the machine. Allow it only for a project you trust. An artifact never gets it.

Each runner also offers the bundle it runs from (`<folder>/bin/<version>/`, the release you installed) as the
`installed-bundle` feature: a stage that asks for it gets that folder read-only at `/installed-bundle`, with
`DRGNX_TEST_INSTALLED_BUNDLE` naming it. You need not allow it per project, as it is the runner's own. The install gate
(the `install-gate` stage) uses it to start the last release's `serve` on the state the new one wrote.

A job works in a layer over the checkout of your tree. On a file system that mounts no overlay it gets a copy of the
checkout in place of the layer: one that shares its blocks where the file system clones files (btrfs, xfs with
`reflink=1`), else a full copy. A full copy costs time and disk for each job, so `runner list` and `runner disk` say so
("each job copies the whole tree"), and that jobs build cold there: put the folder on btrfs, xfs (`reflink=1`) or a file
system that overlay mounts in a user namespace. An artifact that a job uses `cow` is copied for the job in the same way,
and the artifact itself is not changed. Only `nested-containers` needs an overlay: `runner feature` refuses it on such a
runner, and a job that asks for it waits with the reason.

**A stage's image by digest needs one allow.** A stage whose toolchain is an image by digest runs in that image, and only
when the digest is on the project's `image` list. Earlier releases ran such a stage in `runners.image`, with no question. So
after this release a project with an image by digest waits once for `drgnx jobs allow P image sha256:DIGEST` (the
row names it), and its first check runs every stage again: records from an image that did not run do not count. The
image must be on the runner ([job packs](job-packs.md#the-image-of-a-stage)). `drgnx jobs allow P image any` allows
every image of P ([jobs](jobs.md)).

**Base images are artifacts too.** A Containerfile line `FROM REPO@sha256:DIGEST` makes that base an input of the
image's build: it is copied from a machine that has it, or pulled where its digest is on P's `image` list (else the row
names `drgnx jobs allow P image sha256:DIGEST`). No base is pulled by hand. A `FROM` by tag is no input. When the
base is there, the build starts from it (`podman build --from`), so only the first `FROM` by digest is the base.

**A changed download script needs one allow.** A job that may use the network waits once more when a script that it runs changed,
at a gate too, until you allow it: `jobs why J` names the script and the command. After this release a networked entry that
is new or changed from the base's and runs a script asks once, also when you allowed it before
([job packs](job-packs.md#the-net-allow-class)).

**Artifacts go where the job runs.** drgnx first picks the machine for the job that uses an artifact (a stage and its
toolchain image, a build and its fetched packages), then makes the artifact present there: it is already there, or it
is copied from a machine that has it (the hub relays the bytes; a lost link resumes where it stopped), or it is built
there, whichever is faster by what drgnx has learned of each link and build. While that happens the job's row says
`inputs: …` with each way and its time left. When no machine may make an artifact, the row says why and the command
that allows it (for example the `build-net` feature above). A gate uses only a gate's build of an image or a command;
an author's job uses either; fetched packages are shared by both. A job's
project comes
only from this registry, never from its folder's name or from what its job pack says (a pack whose `project` is not the
registered name is refused). A job whose tree is in no registered project still runs on this machine as before; it never
goes to a runner, and while it waits its row says so, with the command that registers it (or, for a shallow clone or a
clone that matches two projects, what to do). Such a job whose artifact this machine can't make (no podman here, or no
`build-net` for it) says so on its row, with the command that allows it.
