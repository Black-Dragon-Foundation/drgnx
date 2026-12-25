# sleipnir: the runner

`crates/hub/sleipnir` is what runs jobs on a machine: the hub's own (local) machine, the user's other machines
over SSH. It is a library, shared by the hub and the runners, and the `sleipnir` binary (its modes: `serve`, `job-exec`, `job-helper`, `bench`, `git-receive`, `credential-helper`), with `drgnx-key` beside it.
The scheduling decisions are [`forseti`](forseti.md)'s; sleipnir reads the machine for them and carries them out.

**"The hub" in this page** is the hub's jobs service (`ratatoskr service runners`): the process that has the queue and the
other end of each runner's link ([hub.md](hub.md#the-hub-and-its-jobs)). The local runner's `serve` is its child. The hub
itself never talks to a runner. When the jobs service ends, by a crash, a kill or a restart, a runner sees only that its
link ended:
- `serve` ends with its input, and the attempts go on in their units, with their time boxes and their progress guards.
- What an attempt writes stays in its folder. The next link gets it from the offset that the job store has.
- The next `hello` is answered with the list of the attempts that the runner has, those that ended meanwhile too, and the
  job store decides each: it goes on, its result is taken, or it is let go.
- A runner that cannot be reached at that time keeps its attempts for their grace
  ([the attempts](hub.md#runners-attempts)).

A keyed attempt on a runner goes on too. The new process of the service has no values, so it leases them from the hub again,
and it takes the attempt's log in only when it can mask them.

## Features

| Feature | What | Dependencies |
|---|---|---|
| `linux` | the executor, the whole runner contract | `sync`, `jord`, `hofr`; blocking, never tokio |
| `sync` | a job's inputs, the hardened git, checkout slots, mirrors, bundles, blobs, caches, the disk guard | std, rustix, `sha2`, `secrecy`, `forseti`, `jord`; blocking, never tokio |
| `runner` (default) | the binary's modes, the job helper's proxy | all of the above, `gleipnir` and tokio (the proxy only) |
| `test-hooks` | test-only entry points | compiled away otherwise |

The hub–runner protocol is a crate of its own, `crates/hub/hofr` (the frames, their wire and `PROTO_VERSION`; "The
protocol" below). `linux` needs it: the probe's `Facts` and `Missing` are the protocol's types, since `hello-ok` and
`probe-result` carry them.

The host layer is a crate of its own too, `crates/hub/jord`: what the hub and the runners ask of the machine, with no
pool, slot or attempt in it. In this page `linux::X` and `darwin::X` are its modules (the probe, the units and slices,
the pressure files, the network, the podman argv, the mounts, a Mac's toolchains and attempt processes), but for these,
which are the run of a job and stay here: `linux::{jobexec, disk, peaks, contract}` and
`darwin::{jobexec, proxy, sandbox, stage}`. The podman argv takes paths and plain values; a caller checks them first
where the pool or a slot decides. `sleipnir::linux::contract` gives the host's contract what only a runner knows (its
pool's probe of the runner folder, its recorder's key facts) and adds the per-unit view of its bundle.

jobq depends with `default-features = false, features = ["linux", "sync"]`, so no async runtime reaches it. The
Android check builds `--no-default-features --features sync`, and CI builds jobq's shape static too
(`x86_64-unknown-linux-musl`, in `runtime.yml`'s `agent-containers` job; [ci.md](ci.md)).

**Platforms.** systemd and the cgroup files are a desktop-distro fact: `linux::probe`, `linux::reserve` and the
executor's systemd parts are `target_os = "linux"` only. Android (`target_os = "android"`) has no user manager to run
jobs under, so it gets none of them, and a runner there refuses every job rather than run one unconfined.

## The machine probe (`linux::probe`)

`Probe` holds where it reads (`/proc`, `/sys`, the user manager's cgroup, the runner folder), so tests point it at
fixture trees; `Probe::system(name, slice_root, folder)` is the real machine.

- **`user_session_need_mib(b)` and `swap(b)`**: the user's session need is the `need` of `app.slice` and `session.slice`
  under the user manager, added (memory adds, pressure does not); `swap` reads `SwapTotal` and `SwapFree` from
  `/proc/meminfo` (zram and swap files count; `Swap::usable` is total and free above zero).
- **`pressure_read(b, work, jobs) -> PressureRead`**: the controller's look: the `total` counters of the system's
  memory and IO files, the work slice's, the user session's two slices, `system.slice`'s memory `some`, and each job
  slice's. `control_link::Windows` turns them into the shares of a 2 s window; `MemSomeOutside` is the larger of the
  user session's and `system.slice`'s (sibling files: PSI does not add), and it, not the system's file, makes the
  controller's memory row (forseti, "Our own slow is not machine pressure").
- **`machine(now, limits) -> MachineState`**: `MemTotal` and `MemAvailable`; PSI `avg10` of system memory and CPU
  `some` and IO `full`, and the user's apps' memory `some` (`app.slice/memory.pressure`) when the limits read it
  (the `shared` role); disk free and size of the runner folder's filesystem (`statvfs`); mains power; and the boot
  id. Another program's memory is only the lower `MemAvailable` (below). What runs is the scheduler's to fill in. In a
  `test-hooks` build only, a `test-machine.json` in the runner folder (`{psi, disk_free_gb, disk_total_gb,
  mem_available_mib, on_ac}`, each optional) stands in for those figures: a fake runner shares its host's pressure
  files, memory, disk and power supplies, so the fleet rows set a quiet machine on mains power instead of admitting
  on the host's load (or refusing a job on a `shared` machine because the host shows a battery). A file that doesn't
  parse is an error, never the host's figures; the limits judging the figures are the role's, unchanged.
- **`cgroup(slice) -> CgroupStat`**: `memory.current`, `memory.stat`'s `file`, `anon`, `kernel` and `shmem`, `memory.peak`,
  `memory.events`'
  `oom_kill` and `oom_group_kill`, `cpu.stat`'s `usage_usec` and `memory.pressure`. A slice's cgroup is found the way
  systemd nests it: each `-` opens a level, so `drgnx-runner-work-a3f.slice` is
  `drgnx.slice/drgnx-runner.slice/drgnx-runner-work.slice/drgnx-runner-work-a3f.slice` under the user manager.
- **`psi_trigger(b, path, kind, stall_us)`** arms a kernel PSI trigger; `wait(timeout)` wakes when it fires. Its text
  is `trigger_spec`: `<some|full> <stall_us> 2000000`. The window is always `PSI_WINDOW_US` (2 s): the kernel accepts a
  trigger from an unprivileged user only when its window is a multiple of 2 s (`psi.rst`). `arm_or_fallback(b, system,
  fallbacks, kind, stall_us)` arms the system file (`/proc/pressure/memory`); where the kernel refuses it, one trigger
  on each cgroup file of `fallbacks` in its place (none arms: an empty list). This is the one trigger code of the crate.

### The runner contract

`contract(probe, podman) -> Result<Facts, Vec<Missing>>` is what `ratatoskr runner add` and every `hello` check. A host
that lacks any item is refused with the whole list, each with its fix. `Facts.key_facts` holds the runner's key facts
(`kernel`, `cpu`, `memory`, `gpu`) in the text of a recording (`helper::facts::collect`, one function for the probe and
the recorder), so the hub can build the fixed part of a traced stage's key before a job runs. A Mac runner sends none.

| Item | Fix shown |
|---|---|
| a login other than root (uid 0) | add the runner as an ordinary user |
| a login not confined as SELinux `user_u` (`user_t`, read from `/proc/self/attr/current`: `linux::confined`) | map the login to another SELinux user (`semanage login -m -s staff_u LOGIN`), or a subuid range plus a local policy module letting `user_t` run `newuidmap` |
| a systemd user manager | log in, or `loginctl enable-linger` |
| rootless podman ≥ 5 | install or upgrade podman; connect as an ordinary user |
| cgroup v2 | the unified hierarchy (the default on current distributions) |
| podman on the systemd cgroup manager | `cgroup_manager = "systemd"`, with a user manager running |
| `memory pids cpu` delegated to the user | a `user@.service.d/delegate.conf` drop-in, then log in again |
| git | install git |

A login without a PAM session (Tailscale's SSH gives the runner neither `XDG_RUNTIME_DIR` nor
`DBUS_SESSION_BUS_ADDRESS`) still reaches the user manager: every tool the runner runs (`tool::tool_env_os`) gets
systemd's `/run/user/UID` and its `bus` when the variables are missing and the folder is there
(`stig::Env::user_session`); a set value is kept.

There is no reduced mode. A `user_u` runner that passed once (its login remapped later) is refused at each job's start
too: the attempt ends `infra: setup` with the same reason. Linger is a fact, not a refusal: without it, jobs end when the link drops, and the runner
list says so. The facts: architecture, OS (`ID VERSION_ID`), cores, memory, disk free, podman's version, linger, the
Landlock ABI, a graphical session, a battery, whether `memory.swap.max` can be set, and whether systemd writes
cpusets. The battery is the machine's own: a supply whose `scope` is `Device` (a wireless mouse) counts neither as a
battery nor as mains power.

**cpusets.** A user manager started before `cpuset` was delegated accepts `AllowedCPUs=` and never writes the
slice's `cpuset.cpus`, while `user@.service`'s `cgroup.subtree_control` still lists `cpuset`. So the probe judges by
doing it: it sets `AllowedCPUs` on its own `<root>-probe.slice`, reads `cpuset.cpus` back, and stops the slice. When
the read-back fails, the executor writes the delegated files itself (below). `systemctl --user daemon-reexec` on the
host (the user's call) makes systemd do it again.

## Two schedulers on one machine

jobq and a runner, or two hubs, can share a machine. No file is shared between them (the allocator design, step 8):
another program's memory counts only through the lower `MemAvailable` that the controller reads, and each `serve`
admits on its own controller's `state` frame. The hub's own machine runs a `serve` as well, so the hub has no admission
of its own.

**Process start times (`linux::procstart`).** A process is the one that a record names only while its start time
matches (`alive(pid, start_time)`, by `/proc/<pid>/stat` field 22, so a reused pid does not match). On a Mac the start
time is `proc_pidinfo`'s (microseconds since the epoch).

## A Mac runner (`darwin`)

A Mac with Apple silicon, in a standard account of its own (`drgnx-runner`), runs host jobs under Seatbelt; no
containers, no keys. Its probe (`darwin::probe`) reads the machine once into a `Raw` (`read`, macOS only: `sw_vers`,
`sysctl`, `pmset -g batt`, `dseditgroup`, `xcode-select -p`, `/usr/bin/clang --version`, one `brew list --versions`,
`statvfs` of the runner root, and Gleipnir's check of `/usr/bin/sandbox-exec`); the rest is pure and tested on
fixtures on Linux.

**The Mac contract** (`contract`), refused with the whole list: macOS 15 or newer; Apple silicon
(`hw.optional.arm64`, so a Rosetta shell passes); a root-owned `sandbox-exec`; the standard (non-admin) account `drgnx-runner` (`id -un`, `dseditgroup`): another
account only with `--allow-own-account`, an administrator only with `--allow-admin` (each refusal names its flag and
what it exposes), root never; the
Command Line Tools answering, with a full Xcode's licence accepted (`clang`'s refusal names it, its own item); `mise`
from Homebrew; 40 GB free on the runner root's volume. **Facts**: `os` `macos 15.6`, `arch` `aarch64`, cores (`hw.ncpu`), memory, disk,
battery; the Linux-only fields false. **Features**: `arch:aarch64`, `host-jobs`, `xcode-clt`, and `brew:<name>@<major>.<minor>`
for each Homebrew package at its newest installed version (and `brew:<name>` alone), `tool:<name>@<version>` for
each toolchain record under the root, and `account:admin` / `account:own` for an account taken by an allowance (the
runner list shows what it exposes; a Linux runner's `account:admin` is a login in `wheel` or `sudo`). The boot id is `kern.bootsessionuuid`.

**Toolchains** (`darwin::tools`, `sleipnir tools --root DIR PIN...`). The hub runs it at `runner add` and
`runner check`, as the runner account and outside any job (mise downloads from hosts a job isn't granted). For each pin
(`rust@1.95`) the user's Homebrew `mise` runs `install` and then `env --json` in the root, with mise's data, state,
config and cache folders all under the root, and the HOME mise runs with (`<root>/tools/home`) too, so nothing lands in the
account's home and a tool that keeps its own home in `$HOME` keeps it there. No language is special: what a pin exports
(`CARGO_HOME`, `GOPATH`, …) is whatever `mise env` reports for it. The record `<root>/tools/env/<pin>.json` keeps the folders mise put on `PATH` and its other variables (never
mise's own or the job's). It prints the outcomes and the features as JSON. A job placed with `tool:` features reads
`<root>/tools` (never writes it), gets each record's folders first on its `PATH` and its variables where the job sets
none; a feature without a record fails the launch with its name.

**Attempts** (`darwin::attempt`, `darwin::jobexec`, `darwin::sandbox`; `serve::platform::DarwinPlatform`). launchd
takes no job from an ssh login (its Background session refuses `launchctl bootstrap user/<uid>`), so `launch` starts
`sleipnir job-exec <dir>` with `setsid`, in a session of its own that outlives the link (on a `shared` machine at nice 10,
which every process of the job inherits: Linux's CPU and IO weights of 20), and writes
`job-exec.pid` (`<pid> <start time>`, atomically); its own early errors go to `job-exec.log`. The attempt is active
while that pid has that start time (a reused pid is not), and `kill` is SIGKILL to its process group (job-exec and
whatever stayed in it); a process that left the group is the watchdog's to find, by session and marker. However a
job ends (by itself, its timeout, a kill reason), job-exec kills what is left of it once the result is written: the
session and the marked processes the watchdog's scan finds, then its own group. job-exec
runs the command only as `/usr/bin/sandbox-exec -f job.sb …` and refuses anything else (a keyed job, a helper other
than its proxy, a bare command) as `infra: setup`, so a job never runs unconfined. `job.sb` is Gleipnir's profile of the attempt's
spec (`darwin::sandbox::spec`): it reads the source and the runner's programs (`<root>/bin`), writes only `HOME` and
`TMPDIR`, both inside the attempt folder (and the source when the job writes its tree; never the attempt folder
itself, whose `job-exec.pid`, `kill_reason` and `result.json` are job-exec's), `PATH` the brew shim's folder,
then Homebrew's and the system's (after its toolchains'), the marker
`DRGNX_RUNNER_ATTEMPT`, Homebrew read-only (`HOMEBREW_NO_AUTO_UPDATE` and the like; `HOMEBREW_NO_INSTALL_FROM_API`, so formulae load from the
installed kegs instead of a JSON API fetch, which needs the network and a lock in Homebrew's var; its cache, logs and temporary
files in the attempt's tmp: a configure asks `brew` where a package is), and no network but its proxy's (below). Every job a Mac runner takes is a
build or a test, so its profile has Gleipnir's build addition (`darwin::sandbox::mac_context`: the developer dir and
the account's per-user folder, `getconf DARWIN_USER_DIR`'s parent, by true name; docs/develop/gleipnir.md, "The build
addition"); a per-user folder that can't be resolved refuses the launch. The timeout is read on `CLOCK_MONOTONIC`, `caffeinate -i -w` keeps the Mac
awake while the job runs, and the verdict comes from `forseti::classify` like Linux's. A Mac has no pause, live
resize, CPU weights or keys: those methods answer none or refuse.

**Lent output folders.** A Mac has no mounts, so each folder the output pool lends an attempt is a symbolic link at the
output's path under the source (`darwin::sandbox::link_pooled`), with the folder writable in the profile and the
variable of an `env` output naming the link. A real folder at that path moves into the attempt folder (the link hides it,
as a mount does). The links go when the attempt ends (`attempt_ended`), and a launch removes any that an earlier attempt
left, so no job writes into a folder that was not lent to it. A folder under a layer is refused: a Mac has no overlay.

**A Mac job's network** (`darwin::proxy`). A job the hub grants hosts (its `net_hosts`) gets Gleipnir's CONNECT proxy
with that allow-list (`crate::net`, shared with Linux's job helper: no metadata service, no address that isn't public,
connections only to public addresses), served by its own job-exec on a loopback port for the job's life; a Mac has no
network namespace and no relay sidecar. `launch` checks the list, writes it to the attempt's `net.allow`, binds
`127.0.0.1:0` and the same port on `[::1]` (skipping a port already taken there) and starts job-exec with both
listeners kept open (every other descriptor is close-on-exec), naming the descriptors and port in `job.json`'s helper.
The port is in the job's profile as its only network (outbound to `localhost:<port>`) and in its `HTTP(S)_PROXY`
variables, `NO_PROXY` the loopback names. job-exec takes the listeners only if they are on `127.0.0.1:<port>` and
`[::1]:<port>`, makes them close-on-exec again so the job never holds them, serves the first on a thread of its own and
holds the second (never accepting) for the job's life: Seatbelt's `localhost` is both loopbacks, so no other process can
listen there for the job to reach. A Mac without an IPv6 loopback has no `::1` listener to pass. The `::1` port is never
let go between `launch` and job-exec: a process another thread of `serve` forks meanwhile holds copies of the
descriptors until it execs, so a check-then-bind again in job-exec could find its own port taken and refuse a good job.
A proxy that can't start fails the job `infra: setup`, and a refused request is logged in
`job-exec.log`. Binding in `serve` means no other process can take the port between the profile and the proxy. The
loopback is the whole Mac's: while the job runs, another local process could reach the job's allow-listed hosts
through the port, and nothing else.

**Homebrew in a job** (`darwin::brew`): offline and read-only, Homebrew can't name a package's prefix. `brew --prefix
--installed NAME`, which Emacs's configure asks for libgccjit, loads the formula from the JSON API (a download, under a
lock in Homebrew's var) or, with `HOMEBREW_NO_INSTALL_FROM_API`, from the homebrew/core tap (a `git clone` into
Homebrew). So a Mac job's `brew` is the runner's shim: `<root>/bin/brew-shim/brew`, a link to the runner's `sleipnir`
(the launch makes it, `brew::ensure_shim`), first on the job's `PATH`; `sleipnir` started as `brew` is the shim. It
answers the offline queries from the prefix's folders: `--prefix`, `--prefix [--installed] NAME…`
(`/opt/homebrew/opt/NAME`; with `--installed`, one that is missing fails) and `--cellar [NAME…]`. What needs the network
or writes Homebrew (`install`, `upgrade`, `update`, `tap`, `uninstall`, `fetch`, `link`, `cleanup` and the like) fails
at once with a message naming the shim. Everything else (`ls`, `list`, `--version`, `config`, a query with an option the
shim doesn't know) runs the real `/opt/homebrew/bin/brew` with the read-only environment above; if it fails, a line
naming the shim follows brew's own error, so no call fails silently.

**The memory cap** (`darwin::memwatch`): no kernel enforces a Mac job's grant, so job-exec's watchdog does. Every
500 ms it lists the processes and takes the job's: job-exec's session less job-exec (a job-exec that leads no session,
a test or a hand run, starts the command in a session of its own and takes that), plus processes of the runner's user
outside it born after the command that carry `DRGNX_RUNNER_ATTEMPT=<hub>/<job>/<attempt>` (`KERN_PROCARGS2`). It sums
their `ri_phys_footprint` (`proc_pid_rusage`; the resident set on Linux, where the rows run). Past the cap, the
grant less 192 MiB (the overshoot the spike measured at this tick, rounded up; never under half the grant), it
SIGKILLs every one: the verdict is `oom` (the kill counts as the job's own OOM, never `red` and never `infra`), and
`result.json`'s `mem_overshoot_mib` records the peak past the grant for every Mac job (none on Linux, where the kernel
caps it). A Mac has no job helper (no keys; job-exec serves the proxy), so job-exec also runs the disk watch (`linux::disk`,
every 10 s, `disk-start` written before the command): below the floor, the running job that grew most is stopped
`infra: disk` (a job over the result of a build only below half of the floor). **The sweep**: setsid loses launchd's group cleanup, so a Mac's `cleanup` (at start and after each job)
first SIGKILLs the runner user's processes whose marker names this hub and an attempt that no longer runs
(`memwatch::strays`); another hub's are left alone.

**Machine-wide pressure** (`darwin::pressure`): a Mac has no PSI, so `DarwinPlatform::pressure` answers the
kernel's own event instead (a `DISPATCH_SOURCE_TYPE_MEMORYPRESSURE` source, the level read once at start; no polling),
and the controller's look takes it in place of PSI, as memory `some` of the system: *warn* is 3 %, *pressure* 6 % and
*critical* 20 %, so the controller's targets hold starts on it. A Mac can neither slow nor freeze a job, so *critical*
has a rule of its own (`Signal::MemCritical`): each window it ends one job, the first of the rank and never a
protected one, and it asks for no other until that job is gone and one full window more has passed. While the job stays,
each window asks it again; after four windows the log names it as not ended, and another job may be ended. Linux's platform
answers none and keeps PSI (`the_platforms_pressure_event_holds_the_offers`).

## The podman argv

`linux::podman::argv(req, caps, runner_args)` is the one builder of a `podman run` line, used by the hub's own container
jobs (`exec/container.rs` calls it with `RunnerArgs::local(owner_tag)`) and by the runners. It is pure and builds on every
target, so a hub on macOS uses it too. Fixed for every job: `--rm`, `--pull=never`, `--userns=keep-id`,
`--cap-drop=all`, `--security-opt=no-new-privileges`, `--read-only`, `--tmpfs /tmp`, the pids and memory limits
(the pids limit is one per MiB of the memory cap, at least 512: `podman::pids_for`), and `--cpus` only for the bench
(`Caps.cpus`). A runner's job, and a container job on the hub's machine, has no CPU quota: it shares the CPU by
the runner slice's `cpu.weight` and its jobserver tokens (the allocator design, 5.3.4); its grant's cores size only its
`{jobs}` (the installed c42 gave every job `--cpus 1`),
`--memory-swap` equal to `--memory`, `--oom-score-adj=1000`, `--cgroup-conf=memory.oom.group=1`, `--network=none`, a
digest-pinned image from the allow-list, and the command after the image, where podman reads no options. Every job container
carries its owner's labels (`drgnx.owner=<tag>` on a hub, `drgnx.runner=<hub id>` on a runner, and `drgnx.job=<id>`:
on a runner the attempt's run id `<job>_<n>`, which also names its container and its sidecar), so
a sweep finds exactly its own; `RunnerArgs.job_labels` turns them off. A granted network (`Caps.proxy`, a `JobNet`
naming the job's sidecar) replaces `--network=none` with `--network=container:<sidecar>`: the job shares the relay
sidecar's loopback-only network namespace, and gets the proxy variables (`HTTP_PROXY`, `HTTPS_PROXY`, `http_proxy`,
`https_proxy` = `http://127.0.0.1:3128`; `NO_PROXY`, `no_proxy` = `localhost,127.0.0.1,::1`) and nothing else: no mount,
no `--dns`, no `--sysctl net.*` (crun refuses them in a joined namespace), no entrypoint. `argv` refuses a sidecar that
is not the one `net_names` gives this job.

`net_names(ra, job)` gives the sidecar's name, `drgnx-px-<tag>-<job>` on a hub and `<prefix>-px-<job>` on a runner (a
runner prefix that could reach the hub's `drgnx-job-` or `drgnx-px-` names, or another runner's `…-px-` sidecars, is
refused), and the labels. `sidecar_argv(names, ra, image, keys)` is the sidecar's line: `run -i --rm --pull=never
--log-driver=none --detach-keys= --user 65534:65534`, no capabilities, read-only, 32 pids, `128m` memory and swap, one
CPU, `--ulimit core=1` (no core: below), `--network=none`, never `-t` (a tty would rewrite the frames' bytes), and
`--listen 127.0.0.1:3128 --job-ip 127.0.0.1` after the image, plus `--keys drgnx-key` for a job with keys ("Keys").
A job with keys always gets a sidecar, with network or without (then its proxy's allow-list is empty). `--detach-keys=` stays: podman scans a piped stdin for its detach sequence, and a match
would close the channel. The sidecar runs in podman's default user namespace (no `keep-id`).

On a runner (`RunnerArgs::runner(prefix, hub_id, slice)`) the container is named `<prefix>-<id>`, labelled
`drgnx.runner=<hub id>` (the runner removes only containers with both), and placed with `--cgroup-parent=<job slice>`:
without it, podman puts a container started from a unit under `user.slice`, outside the job's slice. Its mounts are
exactly this set (`RunnerMounts`), nothing else:

| Mount | Inside | Mode |
|---|---|---|
| the source: the slot, through the attempt's own layer (`linux::overlay`), or a writer's private copy | `rw` from the runner's own mount point `tree.work.mnt` ("The job's own mounts"; `rw,Z` for a `writes_tree` copy; `ro,z` with no layer) |
| each output the stage's preset declares | `/work/DIR/PATH` where the tool writes it whatever its point, for a layer and for a private copy alike (`forseti::outputs::contract`; an `Env` point's variable is set to that path); none for a stage with no outputs | `rw,Z` |

**The job's own mounts** (`linux::ownmount`; fix/c53-volatile, the user's option B of 2026-12-22). Every writable layer
of a runner job is mounted by the runner itself, never as podman's overlay volume (`-v SRC:DST:O,upperdir=U,workdir=W`):
the attempt's layer over its source (`/work`), each output folder's layer (`/outputs/NAME`) and each `cow` use. podman's
volume mounts with no `volatile`, so its unmount at the container's end runs the kernel's `ovl_sync_fs`: a sync of the
whole upper file system, every job's dirty pages, on the job's path (the proof of 2026-12-22 on the desktop: 1013 ms and
Dirty from 1.1 GB to 8 kB for one plain unmount; 3.2 ms and Dirty unchanged with `volatile`).
- `podman::own_mounts` lists the layers (lowers, upper, work); the container is made with `podman create` (not `run`),
  and each layer's `-v` is its mount point, `WORK.mnt` beside its work folder (`ownmount::point`), bound in `rw` with no
  relabel.
- job-exec makes each mount point, for podman refuses a create whose bind source is not there (the first jobs after the
  install of 2026-12-22 ended so, and no test ran the create with real podman). Then it runs the create, reads the container's `MountLabel` (`podman inspect`), mounts each layer
  (`podman unshare mount -t overlay -o lowerdir+=…,upperdir=…,workdir=…,userxattr,volatile,context="LABEL"`), then runs
  the command, `podman start -a NAME` (after a download phase, if the fetch has one). The files carry the container's
  private SELinux pair, as podman's own volume gave them (`context=`; a container with `label=disable` has no mount label
  and the mount carries none). When the command has ended, job-exec unmounts each layer before it reads the results
  (`JobExec::own`; `jobexec::container_start` makes the command and what comes before it). The units listing and a build
  phase do the same before the job (`ownmount::before_the_job`), over the job's own output and `cow` layers: the job
  mounts those again, so each gets a new, empty work folder when the command has ended (`ownmount::renew`). The upper
  keeps what the command wrote.
- A mount option's value has at most 255 bytes in the kernel, and its error names no option: a longer path is refused
  with the path (`ownmount::options`).
- Durability is not the mount's: a layer that a merge keeps is made durable by the quiet-band sync, and one that no sync
  covered goes at a reboot ("Known durable"). A work folder is mounted once: the kernel
  refuses one that a `volatile` mount used and a crash left (`work/incompat/volatile`), and `ownmount::mount` refuses a
  work folder that is not empty before any process runs.
- Unmounts by record, when job-exec died before its own: a layer of a job that did not end well, at its release
  (`Pool::release_layer`); every open layer whose job is gone, at a restart (`stack::unmount_dead_views`); the
  attempt-local layers (source, `cow`) of an attempt that the cleanup reads as ended (`Remove::Mount`, from podman's
  `/proc/self/mountinfo`, `cleanup::own_mount_points`).

Tests: `an_own_layer_unmount_writes_no_dirty_pages` (a real kernel: a 256 MB write, `Dirty:` across the unmount),
`the_own_mount_option_is_volatile_and_carries_the_label`, `a_layer_work_folder_is_mounted_once`,
`a_runner_jobs_layers_are_its_own_mounts_bound_in`, `a_restart_unmounts_the_own_mount_of_a_layer_no_job_holds`,
`the_cleanup_unmounts_the_own_mounts_of_an_ended_attempt`, `the_mount_points_are_there_when_the_container_is_made`,
`a_layer_is_mounted_again_with_a_new_work_folder`, `a_path_longer_than_a_mount_option_is_refused`. The unit tests put a
mark in place of the mount and never run podman; the whole path with real podman (create, mount, start, exit status,
unmount, and a command before the job) is `runner_host`'s `fleet_a_stage_writes_its_tree_in_its_own_layer`, a row of the
`fleet` stage. The fake runner has no SELinux, so the label is proven only on a machine that enforces it.

**The read-only views of a `nested-containers` job** (`podman::roviews`, `OwnMount` with no `upper`). Such a job is root of
podman's own user namespace, so its mounts are not locked: with SYS_ADMIN it takes the read-only flag off a bind mount
(`mount -o remount,bind,rw`), and other jobs read the same folders. So each read-only bind of the argv builder goes
through `roviews::Binds`, which for this job gives the mount point of an overlay with no upper folder. The kernel makes
such a file system read-only, and no flag of a mount changes that.
- The option is `lowerdir+=FOLDER,lowerdir+=WORK,ro,userxattr`: the kernel mounts no overlay without an upper folder on
  fewer than two lower ones, so the view's empty work folder is the second. The views are `ro/N.mnt` in the attempt
  folder. They are mounted, recorded and unmounted as the layers above are: at the end, at a stop and at a restart.
- The folders: the artifacts (`/art/NAME`, and `/work/AT`), `/work/.git`, `/gitobjects`, the installed bundle, the
  view's table, and a source with no layer. One file (`drgnx-key`, `drgnx-view`) is a view of a folder with only a link
  to it. An `image` use needs none: podman mounts it as an overlay with no upper folder itself.
- The lower folder of a mounted overlay may not change (the kernel's overlayfs page: the behaviour is then undefined). A
  committed artifact and a release's bundle never change. The mirror's objects do, so the job gets a copy of them, made
  as the mirror's one writer (`Mirror::fixed_objects`; a clone on btrfs and XFS, else a copy of the bytes, some 90 MB for
  drgnx). `/cache-gate` changes too, and is not mounted for such a job.
- A job that has no folder for its views is refused; it never gets plain binds.

Tests: `a_nested_jobs_read_only_mounts_are_views_with_no_upper_folder`, `a_nested_job_does_not_see_the_gates_cache`,
`a_nested_job_with_no_folder_for_its_views_is_refused`, `a_view_is_an_overlay_with_no_upper_folder`,
`no_remount_makes_a_view_writable` (a real kernel, with a plain bind beside it that does become writable),
`a_view_of_one_file_has_a_folder_of_its_own`, `a_fixed_copy_of_the_objects_outlives_a_repack_of_the_mirror`. With real
podman, in the `fleet` stage: `runner_host`'s `fleet_a_nested_job_writes_no_read_only_folder` (the job as `serve` starts
it, its folders read outside it) and `nested_job`'s `no_write_passes_a_read_only_view` (a nested container with
SYS_ADMIN), both with `tests/data/write-read-only.sh`.

**A stage's own layer** (`linux::overlay`; hub.md, "Runners: the tree a stage writes"). A container attempt that does
not write its private copy mounts the slot as the read-only lower layer of the runner's own overlay (below), with the
upper and work folders `tree.upper` and `tree.work` in its attempt folder (the units listing gets its own `units.*`).
What the stage writes (a lock file, a report, a
second build folder, pnpm's per-package `node_modules`) lands in the upper folder; the slot, the next stage and the cache
keys never see it. The preset's report (`Derived::report`) is read where this attempt wrote it, before job-exec removes
the layer: the upper folder; or, under an output that has a layer over it (a lent folder, whose own files are only the
lower layer and may hold an earlier job's report), that layer's upper folder; or, under an output the stage writes
directly, the output's folder, from which `overlay::clear_stale_report` removed an earlier job's report at the attempt's
start. An old report is never read. A report the preset names and the stage did not write makes a pass red, the
log saying which. The layer counts in the attempt folder's growth, so the disk watch stops a job past its `disk_gib`
(`disk-cap`, `disk::over_cap`) whatever the free space. Removal opens folders left at mode 0 and removes the kernel's
`work/work` (a sub-uid's, mode 0, in a rootless overlay) with `podman unshare rm -r`. Checked on podman 6.2.0,
rootless, SELinux enforcing.
| each cache the suite declares | its own absolute path, never under `/work`, `/outputs`, `/tmp` or `/run/drgnx` | `rw,z` (jobs that run at once share a cache folder: `Z` would take its SELinux label from the others) |
| `drgnx-key` | `/run/drgnx/key` | `ro,Z` |

An image build's package cache (`/var/cache/drgnx-build`) and a session's worktree (a container job with no runner) are
`rw,z` too: builds and jobs that run at once share them, and `Z` would take the label from the others. Every folder a
job mounts is in its live set for the disk pass and the hub's pins (`sync::cache::mounted_item_ids`: the declared caches,
a networked job's private ones, an author's gate partition, an image build's cache), so none is removed while it runs.

A keyed job (`KeyMounts.vars`, each `(key name, variable)`) runs as `drgnx-key exec NAME=VAR… -- CMD`: `drgnx-key` is
the entrypoint, with or without network.
The argv names the keys and variables only; a name or variable that isn't plain is refused. The job's request has no
field to put anything around the command.

`check_limits(podman, env, limit)` asks `podman info` and refuses container jobs unless the caps hold (cgroup v2, the
systemd manager, `memory pids cpu` delegated); `limits_enforced(info)` is its pure half. It answers the parsed
`podman info`, which `linux::netcheck::net_ready(info)` reads for a networked job: podman 5.0 or newer and rootless
(on macOS, the machine's podman; its rootless connection is checked where the hub picks it), each refusal in the
design's words ("Networked container jobs need podman 5.0 or newer; this host has `4.9.4`.", "drgnx runs containers
rootless; this podman is rootful."). A job without network never runs it.

Opt-in features (`podman::Feature`: `Sandbox`, `Udmabuf`, `Render`, `BuildNet`, `Kvm`, `Ptrace`; `Feature::parse`/`name`
use the placement names, `build-net` for `BuildNet`; `Ptrace` → `--cap-add=SYS_PTRACE`, for debugger and tracer tests,
and the hub offers it only on a `mine` runner whose user enabled it for the project, as for `sandbox`): `ContainerReq.features` is what the job asks, `RunnerArgs.allowed` what the
user allowed for its project (`serve --feature PROJECT:FEATURE`, repeatable, from the registry record's
`enabled_features`; `LinuxPlatform::start` keeps the ones of the job's `spec.project`), and `argv` maps each asked
feature only if allowed, else refuses it: `Sandbox` → `--security-opt=unmask=ALL` and `--security-opt=label=disable` (`podman::SANDBOX_ARGS`: bwrap
mounts a `devpts` in its new namespace, which SELinux's confined container refuses; the capabilities stay dropped),
`Udmabuf` → `--device=/dev/udmabuf`,
`Kvm` → `--device=/dev/kvm`, `Render` → `--device=` `RunnerArgs.render_node` (`Probe::render_node`, checked against
`/dev/dri/renderD<digits>`; none: refused). `BuildNet` is refused on every `podman run`: it belongs to an artifact
build. The probe adds `udmabuf` to its device findings; the hub offers `render`, `sandbox`, `udmabuf` and `kvm` to a
job only on a `mine` runner that has them enabled for the job's project (`queue::advertised`). `kvm` is a fact on a `mine` runner (serve gets `*:kvm`); elsewhere `podman::allowed_for` allows it for a project only when the hub's row and the runner's own `runner.conf` (`[features] kvm = ["P"]`, `podman::kvm_projects`, reported in the probe as `kvm-for:P`) both name it. The registry's record holds the opt-ins as `enabled: {(feature, project)}`; `forseti::ProjectId` is the project key (the tree's folder name until the project registry).

## The executor

### The slice tree (`linux::slices`)

```text
<root>.slice                 MemoryHigh / MemoryMax (the cap); shared: CPUWeight=20 IOWeight=20
  <root>-work.slice          AllowedCPUs
    <root>-work-<id>.slice   one attempt (ID: its run id `<job>_<n>`): accounting, stop, kill
      <unit>.service         job-exec (OOM score 900), with the podman client and conmon
      libpod-<ctr>.scope     its containers (OOM score 1000, memory.oom.group=1)
```

`ensure_tree(root, profile)` starts the tree (`drgnx-runner` on runners; jobq uses its own root);
`set(unit, props)` changes properties with `set-property --runtime` only, so nothing outlives a reboot;
`job_slice(root, id)` names an attempt's slice (ID: its run id, `JobRef::run_id`; a `-` would make a child slice, so
the run id joins the job and the attempt with `_`); `stop(slice)` stops an attempt with everything in it.

`set_cpus(manager, slice, cpus, by_systemd)` pins a slice's CPUs; every running and new container under it follows at
once. Where the probe found that systemd doesn't write cpusets, it also writes the delegated files directly: `+cpuset`
into each ancestor's `cgroup.subtree_control` from the user manager down, then the slice's `cpuset.cpus`
(`direct_cpus`). systemd keeps that write when it realizes the tree again.

### A job's unit (`linux::unit`)

Each attempt is a transient user service in its job slice: `unit::start(UnitReq)` runs `systemd-run --user --collect`
with `OOMScoreAdjust=900`, `OOMPolicy=kill`, `MemorySwapMax=0` for a keyed job only (`UnitReq::keyed`: its keys never
reach swap; any other job may swap, approved by the user 2026-12-21), `RuntimeMaxSec` and `StandardOutput=append:` /
`StandardError=append:` the attempt's log, optionally `BindsTo=` another unit. The unit outlives its starter (the
runner's `serve`, jobq's daemon, a dropped link), and nothing passes through a pipe that could break. Its environment
(`--setenv`) is visible in `systemctl show`, so no secret ever goes there. `stop`, `active` and `list(prefix)` read and
end units.

### job-exec (`linux::jobexec`)

The unit runs `sleipnir job-exec <attempt folder>`, which reads the folder's `job.json` (`JobExec`) and runs the job's
command **inside its own service**, so the podman client and conmon land there too, at job-exec's OOM score. The
containers sit beside it in the job slice at 1000.

- **What the wait loop waits on** (`linux::jobwait`). Not a 100 ms tick: the command's end (a pidfd), a file made in the
  attempt's folder (the scheduler's `kill_reason`) and a write of the slice's `memory.events` (an OOM kill counted) wake
  it, through one `poll`. Each wake it reads what it always read, so a missed word costs one bound, never a verdict.
  The bounds with no event: the time box (a deadline the spec sets), the progress guard's reading (`period_s`; a stalled
  job writes nothing; no bound while the job is frozen, as the guard does not read then, `jobexec::wait_bound`) and a look at the job's memory every second (`PEAK_EVERY`; the kernel says no word when
  `memory.current` grows). Where there is no pidfd (a kernel before 5.3), the loop looks every 100 ms and says so once.
  On macOS the same `Wait` uses a kqueue (`mod macos`): `EVFILT_PROC` with `NOTE_EXIT` for the command's end and
  `EVFILT_VNODE` for a watched file, and the `until` deadline is the `kevent` timeout. `kvedja`'s `OsWake` uses the
  same `Wait`, so it wakes on the same events. The desktop has no Apple target: clippy does not check this code until the
  macOS CI.

- **Why 900 and not 1000.** The job slice holds the service and the containers side by side, and systemd has no slice
  property for `memory.oom.group`. At equal scores the kernel picks by size, and it has killed job-exec first, which
  then never writes a verdict. At 900 job-exec is still above every process of the user's, and a container goes first.
  The job slice is one OOM group all the same: `slices::start_whole_kill` starts the slice and writes
  `memory.oom.group` into its cgroup (a failure is told and the job starts), so when the kernel's OOM acts in the
  slice it ends the whole job, never one process of it, and never a program of the user's.
- **An OOM takes the whole job.** job-exec watches the job slice's `memory.events`; when `oom_kill` (or
  `oom_group_kill`) grows, it writes the verdict `oom` and then stops the whole job slice, with the job's other
  containers and itself in it. The verdict follows `memory.events` only (the job slice's and the work slice's, read once
  at the end): the job's own `oom` grew is `oom`, and its row's peak is the cap live then (`memory.max` read at the end);
  an `oom_kill` with no `oom` of the job, while the work slice's `oom` grew, is `contention-oom` (a crowd's stop: no
  censored row, the peak is the need); a SIGKILL with neither is no `oom` (it names its killer), and a `memory.peak`
  over `memory.max` alone says nothing. The timeout does the same with `timeout`. conmon goes with the slice, so podman's
  `--rm` never runs for those containers: they stay exited, labelled, for the runner's cleanup at the job's end.
- **Keyed jobs.** Before a keyed job's command starts (and so before its first key), job-exec reads its own service's
  `memory.swap.max`; anything but `0` refuses the job as `infra: setup`, and the command never runs.
- **The folder.** `offsets.json` records where each state dir's `check.log` stood at the start (only this attempt's
  part is read). A scheduler that kills a job writes the reason first (`kill_reason(dir, reason)`; `evicted` for an
  eviction), and the reason names the verdict. `result.json` is written by rename.
- **A kill reason stops the job.** When a reason appears while the command runs (the controller's shed, a cancel,
  the helper's disk watch), job-exec ends the command, writes the verdict the reason names and stops the job slice.
- **The helper.** A spec with `helper` (`HelperSpec { root, keys, hub_allow, container }`; every runner job has one)
  gets `sleipnir job-helper` started after the swap check and before the command, inside job-exec's own service, and
  waited for by its `ready` line. It ends when job-exec closes its stdin, and with the unit in any case (below).

The verdict is `forseti::classify` over what job-exec saw: the kill reason, `oom_kill`, the exit code or signal, the
timeout and the row parser's judgement. The helper's `key-timeout` record (a key request that got no key) makes it
`infra: key not delivered`, never the job's own failure; a written kill reason still comes first. A scheduler that
pauses or evicts a job first leaves `disturbed` in its folder (`jobexec::disturbed(dir, why)`): the result says
`disturbed: true` (its time is no fair sample), and a red becomes `Suspect`, to be run again undisturbed.

### The progress guard (`linux::progress`)

Whether a job still makes progress, as pure policy over readings once a minute (`Reading`: the log's size, the slice's
`cpu.stat usage_usec` and `io.stat` bytes, the rows parsed). Progress is output (new log bytes or a parsed row), CPU at
or above `cpu_floor` (10 %) of one core over the minute, or new IO bytes. The rules, first hit wins: **stall** — no
progress of any kind for `stall_s` (20 min); **silent** — no output for `silent_s` (45 min), whatever the CPU (a
livelock); **wall** — `wall_s` since the start, `wall_limit(pack max, p95)` = `min(pack max, 3 × p95)`, or the pack's
maximum without history (the hub offers a runner the job's time box capped this way over its runs there, else
elsewhere, `forseti::estimate::of`'s `wall_p95_s`, which reads passes only: a red says nothing of how long a pass takes);
**cpu** — the slice's CPU time since the job's last row at or over `cpu_s`, armed only from the first row (the stretch
before it, a build warm or cold, is no work comparable across runs: the stall and silent rules guard it), the limit
from ten cold passes of the key on that machine (`forseti::history::cpu_limit`, `max(3 × p95, 2 × max, 120)`, with the
count of runs it read as `cpu_runs`; a cold pass built its output folder from nothing, `reuse` none: a warm pass is less
work and counts for nothing). A row is the report's progress: a stage that passes rows, whatever CPU
its rows take (a shard whose per-row hubs end and leave their CPU in the slice), is never stopped by this rule. A job
that selects rows (`STAGE=ROWS`) gets no CPU limit: its runs chose different rows, so they are not one amount of work.
A stop's verdict reason is `stuck (<rule>)`, so `forseti::classify` makes it
`infra: stuck (<rule>)`: never red, never rerun (but an artifact's build that stalls is run once more, below); the log
gets `=== stopped as stuck (<rule>, <N> min): not a test result`; a cpu stop names what it read: `=== stopped as stuck
(cpu, N min): U CPU s since its last row, over its limit L CPU s from R runs of its history:
not a test result`, and `stuck.txt` starts with the same words (a wall stop with "past its wall of N min", a thrash
stop with its minutes at the cap; only stall and silent say "no progress for N min").

Output that says again what the last reading said is no progress for **stall** (the proof run 10f: `rustup` hung 20 min
on a download that stood still, and `mise` printed its progress line every minute with the same bytes, so the log grew
and the job was never idle). `Reading.last_line_sig` is the signature of the log's last line (`tail_sig`: no terminal
escape, no spinner glyph, no space at the ends; 0 when unknown, and then growth counts, as it did). A log that grows by
the line it showed before does not move `stall`'s clock; CPU and IO still do. It still counts for **silent**, which asks
only whether the job writes. The guard reads on a clock because a peer that stands still sends no event.

An artifact's build (`Kind::Build`, restartable) whose attempt ends `infra: stuck (stall)` goes back to the queue once
(`Requeue::Stalled`, `Job.stalls` counted in the store's transaction, `transition::stall_retry`): its log is kept as
`log.N` and the next attempt starts afresh. The second stall ends it. A stage or a command is not rerun.

A fourth rule, **thrash**, catches a job that is alive but going nowhere: its cgroup at or above 95 % of `memory.max`
(`Reading.mem_current`, `mem_max`), `memory.events` `max` climbing, and CPU under 2 % of the wall time, for 300 s. At
that cap the kernel reclaims the job's own pages, so IO is refaults and does not count as progress (the rule's window
starts at the previous reading and resets the moment any condition fails). It ends as `infra: thrash` with the same
`stuck.txt`; the log gets `=== stopped as thrash (5 min): not a test result`.

Two hosts share `progress::read` (a slice that can't be read counts a whole core, so such a job only goes silent) and
`progress::stuck_report` (`stuck.txt`: the rule; the slice's processes with state and CPU seconds; `podman top` of
each `libpod-<id>.scope`; the log's last 60 lines; `memory.events`). They read every `period_s`: once a minute, or a
quarter of the shortest limit when that is shorter (the host rows' test settings, at least once a second).

- **job-exec** (`JobExec.stall_s`/`silent_s` from `JobSpec.derived`, none: the defaults) watches the job slice and the
  attempt's and state dirs' logs in its wait loop. On a stop it writes `stuck.txt`, appends the log line and writes the
  kill reason `infra: stuck (<rule>)`, which ends the command and stops the slice. Its wall is the timeout, which
  ends the job first as `timeout`.
- **The hub** (`exec::Runner::guard`) watches its own jobs' `drgnx-job-<id>.slice` and `log`, as one more arm of the
  job's watch; a stop writes the same report and line, `why` = `infra: stuck (<rule>)`, and ends the process group
  (the slice goes at the job's end). Only jobs with a time box that name a limit, run a container or run a test suite
  are guarded (`guard_of`).
- **The deadline.** Both hosts put `DRGNX_JOB_DEADLINE` (epoch seconds: start plus the time box) in the command's
  environment; the shared argv passes it into a job's container (`-e DRGNX_JOB_DEADLINE`, value from the podman
  client's environment).

### The pool: the one cgroup writer (`serve::pool`)

A running job's memory cap never moves (the allocator design, 5.4). The cap is a fixed guard, the machine's ceiling less
`runaway-margin-mib`, and nothing grows, shrinks or lowers it; the page cache that fills a job's cap is the kernel's to
reclaim, and `memory.low` is set on no slice. What is left of live resizing:

- **One writer.** The cgroup property names (`MemoryMax`, `MemoryHigh`, `MemoryLow`, `CPUWeight`, `IOWeight`, the files
  `memory.max`, `cgroup.freeze` and the like) are written in `serve/pool.rs` and in no other file of the crate or of
  `jord` (the source scan in `tests/one_writer.rs` reads both; reads in `linux/probe.rs` are allowed). A change is an `Order`;
  `Serve::pool_write` sends it to the control class, off the event loop, so a blocked write never stalls the loop
  (`pool_writes_run_off_the_event_thread`). `slices::ensure_tree` only creates the slices.
- **The start limits** of a job slice (`pool::job_limits`: `MemoryMax`, `MemoryHigh` off, the weights) are applied by the
  platform before the job starts, so a job never runs unguarded; the job slice is made with no memory property of its own.
- **CPU and IO weight** (`pool::weight_of`): 100, 50, 20, 10 and 5 for P1 to P5, on the job's slice for its whole life. A job
  alone gets the whole machine whatever its weight. The top is 100, as systemd writes a larger `IOWeight` to BFQ at
  another ratio. The priority is the effective one: a job that a more important one waits for (its `needs`, a check that
  joined it) counts as that one. The hub says a change with the frame `priority`, `Serve::priority_told` writes the weights
  again, and the rank reads the same figure.
- **Slow.** The controller's slow of a job is one pool order (`Order::JobSlow`): `CPUWeight=1`, and no memory property.
  The unslow gives the weight back and sets `MemoryHigh=infinity`, which takes off the limit an older `serve` set. The
  priority weights leave a slowed job alone.
- **The runner slice's weights** (`<root>.slice`, the allocator design 5.3.6) are the mode's `runner_weight`: 1 while a
  person is at a shared machine, 100 away and on a dedicated one. The pool writes them (`Serve::pool_runner_weight`,
  `Order::RunnerWeights`) at the first look of a `serve` and at each change of mode (the controller's `RunnerWeights`
  action), only when they differ from the last write; a hello writes none, and a change of mode writes no memory limit.

A runner in `fill` asks for a job with a `pull` (the version of its last `state` and its free-for-jobs figure, from the
same formula as the state's on the attempts as they are now: an attempt admitted since the last look counts its owed
room, so the pull after an `admit` never says that room is free; the answer to the offer stays the `admit` only); the hub
answers with a `job` (the first job of its order that fits), or with `no-job`. `job-waiting` tells the runner when a
queued job could run on it, on change and after each `hello-ok`. The head of the queue that waited `head-wait` (6 s)
reaches ONE runner, chosen by the hub by the earliest finish, as `no-job` or `job` with `head.drain_here`; the
controller there drains for it (`Reason::Drain`), and every other runner keeps pulling. The controller never refuses a
`job` (it learns of it); the runner's `refuse` is only for what no pull can know: an output folder in use, the slot
family, the lock or the disk. CPU weights follow the jobs: a P1–P2 job that waits for CPU since the last `ready` makes
the P4–P5 jobs yield at the next one.

## The job helper (`helper`)

```
sleipnir job-helper --dir D [--hub-allow FILE]
```

One per attempt, owning what the job may use and must never keep. job-exec starts it inside the job's unit (so in
its slice, capped at no swap), and it reads job-exec's pipe: when job-exec ends, or the unit stops, the helper goes
with it. Nothing outlives the job, so no daemon is left behind, and `serve` may end with the link while it runs. It:

- sets `PR_SET_DUMPABLE=0` and `RLIMIT_CORE` 1 (soft and hard) first: no core dump (a piped `core_pattern`, as
  systemd-coredump's, ignores a limit of 0 but honours 1, and with `fs.suid_dumpable` 2 dumps a process that isn't
  dumpable), and no other process of the user can read its memory or `/proc` files. Its children inherit the limit
  (so the sidecar's `--ulimit core=1` is not a raise, which crun would be refused);
- takes the job's keys from `serve` on `D/helper.sock` (0600, this user only) and answers the job's requests for them
  through the job's relay sidecar ("Keys" below);
- with `--hub-allow`, or for a job with keys, starts the job's relay sidecar (`helper::net::Relay`: `podman` with the
  `job.json`'s `helper.sidecar_argv`, named `helper.net.sidecar`, `<prefix>-px-<id>`), waits for its `READY` before its
  own `ready` line, and runs Gleipnir's CONNECT proxy on the relay's proxy streams (`Listener::Streams`, `max_conns`
  128) with the hub's allow-list (empty for a job with keys and no network), and the key answers on its key streams
  (`owner::run_keyed` with `net::KeyServer`). A relay that ends before the job writes `kill_reason` `infra: proxy: <reason>` (the sidecar's exit code
  and its meaning, its last stderr line), removes the job's container, then stops the sidecar; at the job's end the
  helper removes the job's container before the sidecar. An
  entry naming `metadata.google.internal`, `169.254.169.254`, `fd00:ec2::254` or any address that isn't public is
  refused, no name is pinned, and the proxy connects only to public addresses, so a listed name that resolves to
  `169.254.x` gets `403` too. (The agent browser's `METADATA_NEVER` replaces this list once both are on one line.)
- watches the runner folder's disk every 10 s (`linux::disk`, which a Mac's job-exec runs itself). Below the stop floor (the policy's
  `forseti::disk::policy::DiskPolicy::stop_floor`) the job that grew most since its start is stopped: its helper writes
  `kill_reason("infra: disk")` and kills its container. A job's growth is its attempt folder's size less its size
  when its helper started (`disk-start`), and what it wrote in its own parts under `parts/`; every helper sums the same
  running attempts, so only one acts per reading and they agree which. A job that starts from the result of a build is
  stopped only below half of the floor, and after every other job (`forseti::disk::hold::to_stop`): admission lets it
  start there too, and its end frees the result. The line in the job's log gives the free space and the floor. In a test build the floor reads the folder's `test-machine.json` too.

Its socket appears at once (bound under a temporary name, then renamed); then it writes `helper.pid` and prints
`ready <pid>`. Its own messages go to `D/helper.log`, never a key's value.

### The recorder and the reducer (`helper::record`, `recorder`, `reduce`, `tables`, `facts`)

Recorded keys are off until after v1. `serve` refuses a job with a `trace` spec (one that an older hub queued) before its
command runs: `infra: pack`, "recorded keys are off until after v1". This section says how the recorder works when it is on.

A traced container stage (`HelperSpec.record`) has a recorder in its helper (recorded keys). The runner decides that a stage
is traced in `serve::platform::linux`: the stage has a `trace` spec, no `no_trace` reason, no network and no keys, the
kernel answers `SECCOMP_GET_NOTIF_SIZES` (`njosn::probe::kernel`), and the job's own podman arguments hold
`--cap-drop=all`, `--security-opt=no-new-privileges` and `--read-only` and add nothing (`podman::trace::access_args_ok`).
Else the stage runs as before and the recorder says why it recorded nothing (`Outcome::Untraced(reason)`).

- The runner mounts the shim `drgnx-njosn` and the helper's socket `njosn.sock` read-only into the container, and the
  command runs behind the shim: `drgnx-njosn record --nonce N -- CMD`. The shim installs the filter, sends its listener fd
  number with the nonce, and the helper takes the fd with `pidfd_getfd` (a peer with another nonce is refused). The helper
  starts its answering threads before it answers `ready`, so no call waits for a listener that is not there. A shim that
  is not served exits with 125 and the command does not run; with no helper at all the command runs untraced.
- The state of a recording is one type (`Recording`: waiting, recording, ended) with one writer (`transition`, called by
  `Shared::apply`). Every end has a reason; a recording is `Complete` only when no loss was seen. A helper that ends before
  the job gives `infra: recorder`, and the result has no recording.
- The events go as JSON lines to `reads.jsonl`. A write error keeps the queue drained and ends the recording
  `Incomplete([Writer])`.
- At the end the reducer reads the file and the stage's tables (`drgnx-trace/` in the first output folder) and gives one
  `Recorded` in `result.json`: reads by unit, the stage-wide reads, the compile audit, the facts and the counts. A read the
  recorder could not see, resolve or attribute is a typed loss, never a silent gap. `docs/develop/njosn.md` has the
  filter and the events.
- Rules of the reducer (audit 2026-12-18; correctness before hit rate):
  - A build tool's read (a task of no unit) is always a stage-wide input. A file that some unit's `.d` lists is still one:
    the lists no longer remove reads. Cost: cargo stats every source, so a size-changing edit of any source misses every
    unit of the stage.
  - A call that writes also reads. An open for read and write reads the old content; a creating or truncating open and each
    change call (`utimensat`, `chmod`, `truncate`, `unlink`, `mkdir`, the source of a `rename`) read the path's existence.
    Only for the tree: the job's outputs and scratch are not tracked content.
  - A path that the stage wrote and a unit read is a `CrossUnit` loss, not a dropped read. A read of the build step's
    outputs by a task of no unit is never stale; a unit's read of an output the step names (`outputs.tsv`) is not either.
  - A program that is not in `exec-units.tsv` by its path is found by its file name when exactly one entry has that name
    (the run step executes copies of the build step's binaries).
  - A compile counts only when its program matches the preset's `compile-exe`; a caching wrapper does not.
  - A dep file is found in the job's own layer, then in the borrowed lower layer (`RecordSpec.lowers`). Its relative
    lines are the workspace root's; a `rerun-if-changed` line is its package's. Both have `..` taken out.
- The recorder's version is a hash of njosn's sources and of the reducer, tables, facts and recorder here. It is the
  `recorder` fact of every recording and part of the fixed part with a hash of the preset's `[trace]`: a fix of the
  recorder makes every old manifest a miss. A stage that names a fact the machine could not say has no fixed part.
- At the end of a job the recorder waits at most 3 s (one poll, woken by the kernel's `POLLHUP`) for the last traced task,
  so a server that the build started does not lose the recording. A task that never ends makes the end a stop.
- A trusted compile verdict never replaces an untrusted one at the same key.
- Batch 2b rules: a unit with no row in `unit-edges.tsv` is incomplete (`UnauditedCompile`), not a unit with an empty
  closure. A unit that runs a program of `output-units.tsv` whose compile unit is not in its own closure is incomplete
  (`CrossUnit`): it reads another package's code through it. The reducer reads the calls in the order of their numbers,
  and njosn takes a call's numbers before the call goes on, so two answering threads cannot turn the order of a write
  and the read that follows it. Calls that went on unread and a listener that ended with an error are a `Writer` loss.
  `/run` and `/var/tmp` (the tmpfs that `--read-only` leaves writable) are scratch, like `/tmp`. The cache folders stay
  artifacts: cargo's registry is read by every compile, and its content is fixed by `Cargo.lock`, which is a stage
  input. A tree's `TreeIndex` keeps each directory's children, so the check of a `Dir` entry costs that directory, not
  the whole listing.
- Losses (design 15.3, 2026-12-21):
  - A path that did not resolve (`UnreadPath`, or `PidInvisible` with a path) is placed by its text, with `.` and `..`
    taken out, when it is absolute (or relative to a known folder) and no link that the job made is on its way. Under the
    image, an artifact or `/proc`, `/sys`, `/dev` it is no loss. Under the job's scratch and outputs it is a read there
    (the write log decides, as for a resolved read). Under the tree it is a read of its owner, and each folder on the way
    (also one that a `..` took off) is a `Stat` read. A relative path with no folder, a path behind a job-made link, a
    path through a kernel link to a task's folder or descriptor (`/proc/<pid>/cwd`, `root`, `fd/N`, `/dev/fd`,
    `/dev/stdin`…; njosn does not follow those) and a path under no mount stay losses. njosn gives a relative path that
    did not resolve with its base (the working directory or the dirfd's target), so it can be placed. A write that did
    not resolve is placed only where no later read depends on its log (the image, `/proc`, and the outputs of a task of
    no unit).
  - A read under `.git` of an object by its name (a loose object, a pack, its `.idx` or `.rev`) that is there is no
    loss: the name holds the content. A ref, a listing and an absent object are still `GitDir`.
  - A task's unit is found from all the events before the reducer reads the first one: the unit of the program that the
    task ran, else its parent's. A task that ran the programs of two units, and its subtree, have no certain owner: their
    reads are stage-wide, so a change misses every unit (never a wrong hit). A loss of a task that is not known stops the
    stage.
  - Only a stage loss of the closed list `LossReason::stage_wide` stops every unit (`leidangr` adds it to each unit's
    losses). `StaleOutput` and `UnauditedCompile` are not in it; every other reason is.

## Keys

A key reaches a job without touching disk (design 6.6):

1. The hub sends one `key` frame per key after `started`. `serve` hands each to the attempt's helper over
   `helper.sock` (`helper::keys::hand`: `key NAME LEN` and the bytes), now or, while the helper is still coming up, at
   its next tick; until then it is only in `serve`'s memory. A key for an attempt that hasn't started here is dropped
   and only its name is said.
2. The helper takes only the names the job's spec lists, and holds each value in a `Locked` buffer: an anonymous
   mapping, `mlock`ed and `MADV_DONTDUMP`, zeroed and unmapped when it goes (at the job's end, or when the store is
   cleared). A test build's probe (`keys::probe::last_zeroed`) reads the buffer just before it is unmapped.
3. `drgnx-key` (errors `villa`, output `annall`, the exec `draugr`, no tokio, so its static build starts in any image;
   built with `--features std-owners`) asks on the abstract socket `@drgnx-key`
   (`DRGNX_KEY_SOCK` names another: `@NAME` or a path):
   - `drgnx-key exec NAME=VAR… -- CMD` reads each key into VAR, in its own environment only, and execs CMD;
   - `drgnx-key get NAME` writes one key to stdout.
   The job's sidecar (`--keys drgnx-key`) binds that name in the network namespace it shares with the job, before its
   `READY` (a name already taken exits 2, so a job can never squat it first), and carries each connection to the
   helper as a key stream (docs/develop/drgnx-px.md, "Key streams"): one request of at most 512 bytes, one answer. An
   abstract name lives in its network namespace only, so no other job, no other namespace and nothing on the host
   reaches it, and no file, socket label or SELinux rule is involved: it works the same for an unconfined user and a
   confined `staff_u`. The helper builds each answer (`keys::answer`: `ok LEN` and the value) in a `Locked` buffer,
   sends it, and zeroes it; px zeroes every buffer a key stream's bytes pass through.
   A request waits for its key up to 60 s. When it doesn't come, the helper records the name in `D/key-timeout`
   first, then answers `timeout`, and `drgnx-key` exits 75; `result.json` reads the record as `infra: key not
   delivered`. A name the job doesn't list is refused at once (exit 64).
4. Each delivered read is a line in `D/key-use` (the name and the time); `serve` sends each line once as a `key-use`
   frame (`key-use.sent` counts them, across reconnects).
5. Podman's argv, its stored config and `podman inspect` show the names only. Neither `podman run --env` nor podman
   secrets are used: both end up in podman's stored config or in files.

`serve` gives every keyed job its own copy of the bundle's `drgnx-key` in its attempt folder, since each container
relabels what it mounts (`Z`). The job helper owns the channel of every keyed runner job (a keyed command job on the
hub's machine asks the hub's own key socket, docs/develop/hub.md "Keyed jobs here", with the same request and answers:
`keyline`, built on every target); the hub's own keyed container jobs read theirs through their sidecar as a runner's
do (`ContainerReq::keys`, here or on a runner), and their network goes through the
hub's `JobNetwork` (docs/develop/hub.md). A sidecar's image is imported from the bundle's
`drgnx-px-<arch>-linux-musl` (tagged by content) when `serve` launches it; under Q8 `serve` creates no network.

## The runner bundle

`bash xtask/runner-bundle.sh [--arch x86_64|aarch64]` builds `sleipnir`, `drgnx-key`, the recorder `drgnx-njosn`, the view wrapper `drgnx-view` and the relay sidecar `drgnx-px` (kept in the bundle as `drgnx-px-<arch>-linux-musl`) static (Rust's
self-contained musl targets, release) into `target/bundle/<arch>/`, and checks each with `file`. The host's
architecture is the default; `install.sh` builds that one, and CI's container lane builds both. `ring` (the TLS of
`bifrost`'s client, which `sleipnir` downloads with) compiles C for the musl target: when no `CC_<triple>` is set and
no `<arch>-linux-musl-gcc` is installed, `xtask/runner-bundle.sh` uses zig's C compiler through a small wrapper in
`target/` (it drops cc-rs's `--target=<rust triple>`, which zig does not know). `tests/bundle_host.rs`
(`#[ignore = "bundle"]`, with `DRGNX_TEST_BUNDLE` and a musl image in `DRGNX_TEST_FOREIGN_IMAGE`) checks each binary
is static and runs `drgnx-key` in an image of another libc. `xtask/runner-bundle.sh --check` runs clippy
(`-D warnings`) on the same packages and targets instead of building, for the check script's `ship` stage.

The files of the bundle are one list, `files` in `crates/hub/leidangr/src/runners/bundle.rs` (a Mac bundle is `sleipnir`
alone). The hub's copy to a remote runner (`registry::copy_bundle`) and its install for its own runner (`here::install`)
both take their files from it, and a test keeps it equal to the `for b in ...` line of `xtask/runner-bundle.sh`. The
folder `<root>/bin/<version>/` is named by a hash of every file's name and content, in list order, so a change of any one
file (not `sleipnir` alone) is a new folder, and a runner whose bundle lacks a file of the list is upgraded.

### The install gate

The `bundle` stage builds the bundle of both architectures and needs nothing that only an install gives. The
`install-gate` stage (`test/jobs/install-gate.sh`; it needs `bundle`, so its folder starts from the one `bundle` left)
builds this machine's bundle, then
runs leidangr's row `runners::registry::install_gate` (`#[ignore = "install-gate"]`) over it. The row copies the
bundle with the hub's own copy code (`Registry::upgrade_bundle`, so `copy_bundle`) into a temporary runner folder that holds the
state files the last installed release wrote (`test/runner-state/root/`, scrubbed; `@ROOT@` is the folder), checks that
every file came whole, starts the copied `sleipnir serve` on it over pipes and fails when its `hello-ok` or probe names a
state file it cannot read, and starts each helper once (`drgnx-key` with no key socket ends 75, `drgnx-njosn` with no
recorder runs its command, the relay sidecar says its version). Then it starts the last release's `serve` on the folder
the new one used: the stage asks for the runner feature `installed-bundle` (the folder the runner's own `serve` runs
from, `serve::installed_bundle`, mounted read-only at `/installed-bundle`, `DRGNX_TEST_INSTALLED_BUNDLE`), and the row
fails without it, never skips. `test/runner-state/RELEASE` names the release the
files came from; the install step takes new files and moves the pin at each install (`test/runner-state/README.md`).

### Memory peaks (`linux::peaks`)

job-exec samples the job's cgroup tree (`cgroup.procs` of the slice and every folder below it) every 50 ms from a
`saman` thread and reads each process's `VmHWM`, comm and argv from `/proc`; a process gone by the next sample keeps
its last reading as its peak (the exit-time read). `Sampler` is pure. A process is a record by `(comm, unit)`: the unit
is what the preset's `unit-from-argv` regex captures from the joined argv (its non-empty groups joined by `:`), else
the first argument that is a path (`unit_of`); nothing in the core names a tool. The biggest 20 go into `result.json`
as `peaks`, MiB, biggest first. The hub writes them to a `peaks` file in the job's folder when the runner's result
arrives; `jobs/peaks` reads those files (no migration). The pattern travels as `Derived.unit_from_argv` →
`JobExec.unit_from_argv`; one that does not compile is warned about and the plain rule used. The hub looks for the
pattern in the stage's entry and not in its preset, so no job gets one yet and every peak uses the plain rule. A Mac job samples nothing.

### `result.json` (`jobs::result`)

`ResultJson { verdict, step?, infra, counts { ran, passed, failed, skipped, crashed }, rows [{ name, verdict, attempt,
machine }], failing, machine, grant, wall_s, cpu_s, mem_peak_mib, peak_with_cache_mib, io_mib, written_mib, disturbed,
log }`. The CPU time is the job slice's (`cpu.stat`).

**What a job writes (`io_mib`, `written_mib`).** `io_mib` is what the job read and wrote on the disks, `written_mib` the
part it wrote. The kernel counts a byte at each device of a stack: an encrypted disk gives two equal lines in `io.stat`,
and compressed swap in memory (zram) a third. `probe::io_stat`, the one reader of that file, counts the real disks only
(`/sys/dev/block/MAJ:MIN` tells a virtual device); a cgroup with virtual devices only counts the busiest. Results of
runners before this change hold about twice the bytes on such a machine, so a stage's expected MiB/s falls as new rows
come in. The page cache writes later, so bytes that the kernel writes back after the job's end are not in its result.

At each attempt's end `serve` writes one line (`serve::disk_line`): the bytes read, the bytes written, and each layer the
job ran in with the bytes its upper folder takes at the close and its end. `kept for a merge` is a good layer; `dropped`
is one that no merge takes (the job did not end well, it wrote nothing, or it was a scratch view). A merge then says
which layer it took (`layer lK merged`), and one line for each good layer beside its chain, which the merge loses
(`good layer lK dropped`, with its size): the folder and layer names are the ones of the attempt's line, so a lost layer
leads to the job that built it. Tests: `a_stacked_devices_bytes_count_once`, `each_disk_counts`,
`a_machine_with_virtual_devices_only_counts_the_busiest`, `the_result_says_what_the_job_wrote`,
`the_line_names_reads_writes_and_each_layers_end`, `an_attempt_with_no_figures_says_so`,
`a_merge_names_the_good_layers_it_leaves_out`.

**The memory peak (`mem_peak_mib`)** is the job's non-reclaimable memory, one definition on every OS
(`forseti::HistRow::mem_peak_mib`): never its page cache. On Linux it is `anon + shmem + (kernel − slab_reclaimable)` of the job
slice's `memory.stat` (`CgroupStat::need_bytes`, the job's `need`; `shmem` is counted although `memory.stat` puts it in
`file`, because nothing reclaims it without swap, and the reclaimable slab is not, because the kernel takes it back), and the most of it that any look at the slice found. The looks are job-exec's own, every
`TICK` (100 ms) while the command runs, the ones that also watch for an OOM: no timer of its own. cgroup v2 has no file
for the peak of memory without the cache (`memory.peak` and `memory.current` both count file pages, and a cargo build
writes GiB of target files), so the peak must come from readings. The biggest per-process peak (`peaks`) is a floor for it,
for a spike between two looks. `memory.peak` stays in the result as `peak_with_cache_mib`, for diagnosis only; sizing never
reads it. On a Mac the peak is the most of the sum of the job's processes' physical footprint (the watchdog's scan, which
also writes the attempt's `mem-now` file, the job's current use for `ready`), with the largest child's `ru_maxrss` as a
floor: physical footprint has no page cache, so a row from either OS means the same. The same figure is the job's current
use that the controller (`current_mib`) and admission (`held_beyond_use`) read, so a job with a big cache is never "over its
reserve" by its cache.

`step { index, of, exit, signal, tail }` is there for an attempt that did not pass: the step that ended it, the exit or
the signal, and the last 20 lines (4 KiB) of its output. A command or a fetch artifact with more than one step runs a
script that writes `drgnx-step N of M` to stderr before each step (`artifact::command::container_argv`); `judge_run`
takes the last mark in the log as the step (1 of 1 where there is none) and leaves the marks out of the tail. The hub
reads it into the job's typed failure (`docs/develop/hub.md`, "Runners: the job store").

### Row parsers (`jobs::parse`)

| Parser | Reads |
|---|---|
| `exit` | no rows: the exit code decides |
| `regex:PATTERN` | one row per match; the pattern's named groups `name` and `verdict` (`pass`, `fail`, `skip`, `crash`) |
| `tap` | TAP's `ok` / `not ok` lines, `# SKIP` and `# TODO` directives; `Bail out!` is one anonymous crash, never a pass |
| `junit` | JUnit XML (nextest, pytest, gotestsum, Gradle, CTest): the row is `classname::name`; `<failure>` fails, `<error>` is a failure of class `error`, `<skipped>` skips; `flakyFailure` and `rerunFailure` give no verdict, and a flaky pass keeps its excerpt |

The parser is a name, never a default: a job without one has none. A row repeated inside one report keeps its worst
verdict; the same row from two sources (`merge`) is an error. The fixtures are written in the tools' shapes
(`parse/fixtures/`), not captured from a run.

`judge(parsed, expect)`: a failed row is red, a crashed one a crash; fewer rows than `expect.min_ran`, or more skips
than `expect.max_skipped`, is `suspect` (a set that silently ran nothing never passes), and the `exit` parser can't
claim `min_ran` at all.

### Test progress (`jobs::testrun`, `serve::testfeed`)

A stage's `progress` names a reader of its test output (`jobs::testrun::READERS`; the hub's pack check,
`vordr::jobs::PROGRESS`, holds the same list). `serve` feeds the attempt's log to the reader as it sends it, and sends a
`tests` frame (`hofr::TestProgress`: counts, the total and the running tests) when the progress changed: at most one a
second, the last state of the second wins, and one more when the attempt ends. A hub that reattaches at a log offset
gets the log's start read again, so the progress is never stored. The frame is the whole progress, not a change.

The one reader is `nextest`: the human status lines of cargo-nextest 0.9.152 (the version `test/container/mise.toml`
pins; the fixture in `jobs/testrun/` is assembled from real runs). The choice, and what it cannot do:

- The default status level prints no `START` line, so a test is "running" only once nextest calls it `SLOW` (after 60 s).
  The counts (`PASS`, `FAIL`, `SIG*`, `TIMEOUT`) and the `Starting N tests (K tests skipped)` line are exact.
- The recap of the failures after `Summary` counts nothing a second time.
- A `TRY n FAIL` line says the test runs again as attempt n+1; the `TRY` formats are from nextest's documentation, not
  from a capture (CI retries are 0).
- JUnit is no choice: nextest writes it at the end only.

job-exec writes the `active` file (the time, in milliseconds) at each guard reading in which the job used CPU above the
guard's floor; `serve` sends an `active` frame when it changes. A job-exec cannot send frames: it is a process of its own.

### Cache hits (`jobs::cachestats`)

A cache of a pack may name a `stats` command and a reader (`jobs::cachestats::READERS`; the hub's pack check,
`vordr::jobs::STATS_READERS`, holds the same list). The one reader is `cache-json`: the JSON of sccache 0.19.0's
`--show-stats --stats-format json` (the fixture in `jobs/cachestats/` is hand-written from that version's documented
shape, not captured), whose `stats.cache_hits.counts` and `stats.cache_misses.counts` it sums over the languages. A
count it cannot find makes no stats; hits and misses both zero make none either (no cache was used).

The tool keeps its counts in a server process that ends with the container, so the stats command runs in the stage's
own container, after the stage's own command: `cachestats::attach` (the one place `launch` and the repository pack's
own test, `every_stage_of_the_repos_own_pack_passes_the_runners_setup`, take it from) wraps the argv with
`cachestats::wrap_argv`, which makes it `sh -c SCRIPT drgnx-stats ARGV…`, and adds the folder as an output. `podman::argv`
takes `/drgnx-stats` as an output path besides `/outputs/…` and `/work/…`; any other refused path is the job's own fault
(`Refusal::job`: `infra: pack`, never a strike), while a refusal caused by the runner's own state is `infra: setup`.
The script runs the job (`"$@"`), keeps its exit code, runs the stats command (in `timeout 10` where the image has it)
into `/drgnx-stats/cache-stats.json`, removes the file when the command failed, and exits with the job's code. The folder
is `<attempt dir>/cache-stats`, an extra `OutputMount` of the plan (`serve::platform::linux`, `launch`); an artifact's
build gets none. job-exec reads the file after the job ended into `ResultJson.cache`; a missing or unreadable file is no
stats, and the verdict is not touched. The hub takes `cache` from the `Finished` frame's result (`queue::cache_of`) into
the job's `End.cache` (`Event::Verdict`), and `jobs/why` and the stage row carry it as `CacheHits {hits, misses, rate_pct}`
(`job::cache_hits`).

## Sync

`sleipnir::sync` gets a job's code to a runner without letting the job get code run outside its container.

### Inputs, frozen at submit (`sync::capture`)

`capture(repo, extra)` reads the user's worktree on the hub and returns `Inputs`:

- `commit` and `tree`: `HEAD` and its tree;
- `manifest`: the overlay, every uncommitted change against `HEAD` (staged, unstaged, untracked and not ignored,
  deletions), from `git diff --no-renames --raw -z HEAD` and `git ls-files -o -z --exclude-standard`;
- `extras`: the declared gitignored inputs (`inputs.extra`), a directory taken whole.

Each entry is a file `(path, mode, sha256, size)` or a deletion. A link is an entry with mode `120000`, hashed over
its target. Paths are raw bytes throughout: a name with a space, a newline or bytes that aren't UTF-8 arrives
exactly, or the capture is refused naming it.

The capture refuses, naming the path:

- every missing extra, all at once (`SyncError::Missing`);
- a submodule, or a nested repository (`ls-files` names only its directory);
- a path with a `.git` component, in any case;
- anything that is neither a file nor a link.

`input_key(&inputs)` is sha256 hex over the tree id, the manifest and the extras, so a rewrite with the same bytes
keeps the key and a change of content or mode doesn't. The hub's freeze (`leidangr::runners::sync::freeze`) drops
the lock's protected paths (`las::PROTECTED_RO`: `.claude`, `.envrc`, `mise.toml`, …) from both lists first: they reach no job, so a check's own
`--out` folder is no input and leaves the key alone.

Git runs here as everywhere in sleipnir: hardened, with no global config. The user's `core.excludesFile` is still
honoured: it is read as data from their global config files (and the repository's) with `git config --file`, and
passed to `ls-files`. Files the user ignores never enter the overlay. `capture_home::capture::a_globally_ignored_file_never_enters_the_overlay`
(`tests/capture_home.rs`; it runs its body in a child of the test program that has its own `HOME`) checks this through
the real `~/.gitconfig` lookup.

### The hardened git (`sync::git`)

`Git { git_dir, work_tree }.cmd(args)` is the only constructor for a git command in sleipnir. Every command gets:

- `GIT_DIR` and, unless the repository is bare, `--work-tree`;
- `-c core.hooksPath=/dev/null -c core.fsmonitor=false`;
- `GIT_CONFIG_NOSYSTEM=1` and `GIT_CONFIG_GLOBAL=/dev/null`;
- `-c transfer.fsckObjects=true`;
- no inherited `GIT_*` variable, and `GIT_TERMINAL_PROMPT=0`.

So git never discovers a `.git` a job planted, never runs a hook or an fsmonitor program, and reads no config a job
or another program could have written. The test `git::every_command_is_hardened` puts a recording `git` first on
`PATH`, sets hostile `GIT_*` variables in the test process, and checks every command a capture and two slot updates
run.

### Slots (`sync::slot`)

A slot family is a `SlotFamily`: project, trust (`forseti::JobTrust`, hashed as its word: `public`, `private`,
`private+keys`), toolchain, cone and role (an author's run or a gate's: a gate never takes an author's slot or build
dir). It names no worktree: two worktrees of one project share a family. The family's id is 32 hex digits of the
key's hash, and the family has instances `<id>-<n>`, each one checkout held at one tree's inputs. An instance's three
directories are siblings under the runner folder:

| Path | What | Jobs see it |
|---|---|---|
| `slots/<id>-<n>/` | the checkout | read-only (a writer gets a private copy) |
| `slots-git/<id>-<n>/` | its git dir: index, config, `used`, `worktree`, the locks; objects come from the mirror (`objects/info/alternates`) | never |
| `slots-target/<id>-<n>/` | the older layout's build folder: no job writes it any more; the guard removes what is left | never |

`lease(root, key, inputs, worktree, limit, move_to)` picks the instance, in order: one already at `inputs` (the
same tree shares it); the one `worktree` last leased (its build dir is warm); a new instance while the family has
fewer than `limit`; the least recently used one no job reads. A job with no worktree (a commit-only job) takes the
least recently used free instance first, then a new one. It moves the instance with `move_to` under its update lock
and returns the number, the paths and the read lock (`hold`). `None`: every instance is read at other inputs and the
family is at its limit; the job waits and holds nothing (`wait_for` names the job it waits for, and `serve` refuses
the offer with `WaitReason::State{dir, holder}`). `slot_limit(free_above_floor, slot_p95, build_p95, max_slots)` is
`free ÷ (slot + build)` clamped to 2 and `max_slots` (`runner.conf` `[slots] max_slots`, 16 by default); the sizes are
`Register::p95(kind)` (`st_blocks`, never `du`), and an instance not sized yet counts as 1 GiB.
The holders `serve` gives `wait_for` at an offer are every attempt it knows that reads a slot of the family: a started one
by the instance it leased, and an admitted one that has not started by its input key (it leases its instance once its
inputs are synced). So two offers at other inputs that come before either starts do not both pass: the second waits at its
offer, and the hub offers it again.

The hub names a job's slot by its family (`SlotFamily::of(spec).id()`, in `slot:<id>` and `build:<id>` pins); the runner's
register items are the instances, and a pin on a family covers its instances (`forseti::disk::names`).

`update(paths, mirror, commit, overlay)`:

1. checks the commit id and every overlay path and mode before anything changes; git itself only warns and skips a
   path it won't store, so this check is ours;
2. deletes, never follows, every `.git` in the slot (a directory, a file or a link);
3. builds the wanted index in a temporary index: the commit (`read-tree`), the overlay's blobs (`hash-object -w`
   from the blob store) and its entries (`update-index -z --index-info`), then `write-tree`;
4. refreshes the slot's index, so a file whose stat changed but whose bytes didn't (a touch, an SELinux relabel) is
   not rewritten;
5. moves the checkout with `read-tree --reset -u` and detaches `HEAD` at the commit.

Git rewrites only the files whose content changed, with the current time, and removes deletions. Every other file
keeps its mtime, so cargo rebuilds exactly what changed. Git also replaces a link a job planted where a directory
belongs, rather than write through it. The git dir's `info/attributes` unsets `text`, `ident`, `filter` and
`working-tree-encoding` for every path, so the slot holds exactly the bytes captured.

`private_copy(paths, dest)` copies the slot for a job that declares `writes_tree`. It clones each file where the
filesystem can (`CopyKind::Reflink`: `FICLONE` on Linux, APFS `fclonefileat` on a Mac) and copies it otherwise
(`CopyKind::Plain`). Files keep their mode and mtime,
links are copied as links, and `dest` must not exist.

`Locks::of(paths)` takes `flock`s on files in the git dir, so they hold across processes and go with a process that
dies:

- `read` is shared and marks the slot used;
- `try_update` (a move, the disk guard's eviction) is exclusive, `None` at once while anyone reads;
- `target` is exclusive, for a job that builds into the target dir (`try_target`: `None` instead of waiting).

`hold(paths, inputs, move_to)` is a job's read lock on its slot at its input key: the slot's git dir records the key
it holds (`inputs`, written under the update lock after `move_to`, removed before it); a slot at other inputs is
moved only when `try_update` gets it, so a slot any job reads (a job of another hub on the same root too) is never
moved under it, and the answer is `None`. A lock can't turn from exclusive to shared in one step on Linux, so after a
move the slot is read and checked again. `serve` holds its job's lock from the checkout until the result is there;
the job's job-exec takes its own at its start (`hold_for_job`, on the slot the attempt's `slot-hold` names:
`write_job_hold`), and refuses to run, `infra: setup`, when the slot moved meanwhile (its `serve` gone before
job-exec started). A job that writes the tree reads its own copy, so its hold ends after the copies.

Locks can't be handed to job-exec: a systemd-run unit inherits no file descriptor. A lock belongs to its open file description, which a
child forked by another thread shares until it execs. So a `Held` ends with an explicit unlock: a close alone leaves
the lock with that child, and a `try_update` a moment later (the next step of `hold`) would read a free slot as one that a
job reads, and end the attempt with "every slot of its family is in use".

`register(reg, paths, key, n, now)` puts the instance's slot (`slot:<id>-<n>`, at `slots/<id>-<n>`) in the disk register
on lease, and touches it on every use. A slot owns its checkout only: build output is the stage's declared outputs
(`forseti::outputs`), never a slot's folder. The `slots-target/` folders of the older layout are removed by the guard.

A job whose pack says `git = "ro"` (`Derived::git_ro`) gets a git dir outside the slot (`slot::git_ro`, in the attempt's
folder): `HEAD` at the commit, a copy of the slot's index, the mirror's objects by `objects/info/alternates` and its
packed refs and tags, every file mode 0444 (folders stay removable). It is mounted read-only at `/work/.git`, with no
`GIT_*` variable, so `git describe` and `git status` work from any folder of the source and no job can change history.
The alternates name `/gitobjects` (`slot::GIT_OBJECTS_INSIDE`), where the container mounts the mirror's `objects`
folder read-only: a host path is not in the container (`slot::GitRo` carries both paths to the mount; a
`nested-containers` job gets a copy of its own, "The read-only views"). What keeps those
objects valid while a job reads them: the runner never prunes or repacks a mirror, only fetches and receives into it
(git's own gc keeps every object a ref reaches, and a reader re-reads the pack list); the disk guard may remove a mirror
only after 3 days unused (the mirror kind's `KindPolicy::idle_s`), and a mirror is in the register from the moment `Mirror::ensure` makes it (`mirror::used`, so a mirror that a sync
made and no job used yet is no `unknown` folder), and a checkout stamps its use the same way when it makes the dir. Every job gets `GIT_NO_LAZY_FETCH=1`, a switch. No job's environment carries `GIT_DIR`, `GIT_WORK_TREE` or any other
variable that names a repository (they reach every child: a test's `git init` in a temp folder wrote into the read-only
dir, 375 tests of the proof run of 2026-12-13): the git dir is mounted read-only at `/work/.git`, where git finds it from
any folder of the source. Its mountpoint is made in the attempt's own layer (the overlay, or the private copy), so a
`git = "ro"` job without one is refused.

### The listing check (`sync::listing`)

A traced job (recorded keys) carries `derived.listing_digest`, the digest of the hub's frozen listing. After the
checkout, `serve::work::checkout` computes the digest of the slot's files (`slot::tree_files`: `git ls-files -s`, with
the git modes) and compares the two (`listing::check`). A mismatch is `NoTraceReason::ListingMismatch`, kept in
`Meta::no_trace` and in `job.json` (`JobExec::no_trace`): the recorder makes no recording, and the job still runs. A
runner of another trust than `mine` never gets the overlay's protected paths, so its slot differs and its job is not
recorded. A slot of the old hub has no digest and no check.

### The jobserver and IO as budgets (`linux::jobserver`, `linux::io`)

A job's parallelism is sized twice: once at its start (`{jobs}` comes with the grant from the offer's estimate:
`forseti::grant::grant_for`, run on the runner's own machine; `Attempt::jobs` expands `{jobs}`, and `result.json` carries it back as `jobs`), and while it runs by the machine's
jobserver. Each job whose preset says `jobserver = true` (the `cargo` preset does: `Derived::jobserver`, set in
`leidangr::runners::check`) has its own fifo (`<root>/jobserver/<job>/pool`, `serve/pool.rs`), mounted at
`/jobserver` (`rw,z`), with `MAKEFLAGS` and `CARGO_MAKEFLAGS` naming it (`--jobserver-auth=fifo:/jobserver`). One fifo
per job, so `serve` knows which tokens each job holds and can steer them to the job that finishes the check soonest. What
`serve` keeps of such a job is one entry of `Serve::pool_jobs` (its measured unit peaks, its first cap, its measured
parallelism, its fifo, its tokens), made at its admission and dropped, with its folder, at its end. On every look,
after the controller's step, `serve` shares the controller's token total (the allocator design, 5.3.4, approved by the
user 2026-12-21: the free cores, the work slice's cpuset less the mode's reserve threads; our own CPU contention never
lowers it) with `forseti::alloc::share`: work-conserving, each job's measured parallelism first (its first share, not a limit: the
tokens left go out evenly past it, so a lone build holds them all), ordered by
priority, then the jobs that wait for it (`Derived::dependents`, counted by `leidangr` from the `needs` graph), then the
time one more token saves (from the key's `wall_p50`); every job that is not frozen keeps its first process, and a
frozen job holds no token. There is no other count of cores (no `cores − Σ expected`). A rise writes tokens; a fall reads back only the tokens in the fifo and leaves the rest owed until the jobs
return them, so no work is killed.

The tokens do not move the cap. A job's memory cap is the fixed guard of its start (see "The pool: the one cgroup writer"):
nothing raises or lowers it, so a burst of processes meets the job's own limit, never a cap that waits for a raise, and a
fall of the tokens takes the free ones back from the fifo (a token a running `rustc` holds returns when it ends, and the
next sizing counts it). `tests/jobserver_cargo.rs` runs a real build against a pool that grows mid-build.
The pool's count lives in the `serve` that owns it; the fifo's content is what is free. There is no count file: the
kernel drops a fifo's content when no process has it open, so a file could not say which tokens a job holds and which
are lost. A `serve` started again (`Pool::open(dir)`) drains the fifo and counts none; at its hello, when a running job
takes part in the jobserver, it takes each job's pool over at once (`Serve::pool_adopt`), without waiting for a new job,
and writes its own tokens by the budget. A token that such a job returns later is in the fifo beyond the count; the next
size takes it as the pool's and trims the pool to its target, so the pool is over its target only while those jobs
hold tokens, never after they return them. A job that is killed, ends by its time limit or is killed for memory never
returns its tokens: when a size finds no job that takes part alive (`Pool::set_target_shared`, `jobs_hold` false), the
count is what the fifo holds (`Pool::recount`) and the size writes the rest, so each kill makes the pool no smaller.
A job that takes part returns its parallelism in its result, `parallel`: `tokens` (`[seconds, tokens that exist]` at each
look where they changed, at most 64), `peak_rustc` (the most `rustc` processes its cgroup ran at a look: the
`cgroup.procs` of its slice and the cgroups under it, read by `comm`), `samples` (the looks) and `jobs` (the `{jobs}` it was
sized with). A look is the jobserver's size on a `ready`. With these a proof shows whether cargo followed the pool, or a
`-j` or a `{jobs}` overrode it. The count is in memory (`serve/parallel.rs`): a `serve` that restarts counts again. The
record is in the `finished` frame's result and in the attempt's `result.json` on the runner (`serve/pump.rs`, `finished`),
the file a proof reads.

IO is a budget too. Each running job's `IOWeight` follows its priority (`pool::weight_of`, the figure of its CPU weight),
set through systemd like the CPU weight. Weights act only under `io.cost` or BFQ: `linux::io::probe` reads which
the runner's disk has (the longest mount point in `/proc/self/mountinfo`, the partition's disk in `/sys/class/block`),
`report` says so in words, and a disk with neither is reported, never silently ignored. `sleipnir setup io --root DIR`
(as root) turns `io.cost` on for the disk under DIR. IO pressure is the controller's: the runner's `--io-pct` is the
`IoFullSystem` share of its dedicated and away hold sets (the 2026-12-21 utilization audit, M1); there is no IO
bandwidth count and no `io.max` cap. The IO hold is a control loop with a band (`Targets::hold_band`, in
`jobs.sizing.control`; 5 points dedicated and away, 0.5 present): a hold for IO that holds ends only under its target
less the band, so a start does not go in on every dip, and its reason names that lower edge. It never holds on an away
or dedicated machine where no job of ours runs: that IO is not ours, and a hold would only leave the machine idle
(work-conserving). On an away or dedicated machine it holds no light job (forseti.md, the start rule). A job that runs
is never touched by a hold. Test:
`control::tests::the_io_hold_holds_a_new_job_within_its_band_and_never_an_idle_machine`.

### The escape rows

Each row plants into the slot what a job could write, syncs a new commit and overlay, and checks that the marker the
planted program would write is absent and the planted `.git` is gone:

| Test | The plant |
|---|---|
| `slot::a_planted_post_checkout_hook_never_runs` | a repository at `slot/.git` with every hook git may run on a checkout |
| `slot::core_fsmonitor_in_a_planted_config_never_runs` | `core.fsmonitor` in `slot/.git/config` |
| `slot::a_planted_core_hookspath_never_runs` | `core.hooksPath` at hooks the job wrote |
| `slot::a_dot_git_file_in_the_slot_is_deleted_not_followed` | a `.git` file and a `.git` link naming a git dir outside the slot, which stays unchanged |
| `slot::a_planted_link_never_leads_a_write_outside` | links where a directory and a file belong |

All are `[D]`: temp repositories and real git, no clock, no waits.

### Mirrors (`sync::mirror`)

`Mirror::ensure(root, repo_id)` is the runner's bare mirror of one repository, `<root>/git/<id>/`. It is made with no
template (so it has no sample hooks) and its config gets `core.hooksPath=/dev/null` when it is made and whenever the
value differs, besides the hardened git's own `-c`. A repository id is letters, digits, `.`, `_` and `-`, at most 64,
and never starts with `.` or `-`. Jobs never see a mirror; slots borrow its objects through `objects/info/alternates`.
Refs land under `refs/origin/` (the origin's branches and tags) and `refs/hub/` (what the hub sent).

**One writer.** A mirror has one writer at a time: `Mirror::writer(root, id)` waits for the exclusive `flock` on the maker's
lock of the register item `mirror:<id>` (`locks/mirror%3A<id>`, `guard::lock_rel`; `eitri::claim::hold`), and
`try_writer` takes it only when it is free. Every write of the mirror takes the `Writer` as its argument: the init and
the config of `ensure_with` (`ensure` reads, and takes the writer only when it must write), `fetch_bundle`,
`fetch_origin`, and
`git-receive`, which takes it before its exec, so `git receive-pack` holds it to its end. Attempts of other trees sync
at once (the `serve-sync` class has two workers), and every bundle carries the one ref `refs/hub/job`: without the
writer, two fetches raced on `refs/hub/<hub>/job` and the second ended `infra: setup` ("cannot lock ref", gate
c47-all2 of 2026-12-21). The disk engine sees a mirror that a writer holds as live (`guard::claim_live` probes
`locks/<item>`).

A mirror gets its objects three ways (design 6.2):

- **`fetch_origin(url, cred)`**, at the runner's own bandwidth. The URL is `https://` with no user or password in it,
  `ssh://`, or `user@host:path`; never a local path, `file://`, a remote helper (`ext::`) or anything starting with
  `-`. Git is told the same (`protocol.allow=never`, then `https` and `ssh` only; plain `http` only under
  `test-hooks`), and any configured credential helper is reset. The fetch writes no `FETCH_HEAD`.
- **A bundle** (below).
- **The hub's `git push`.** Its `--receive-pack` is `sleipnir git-receive --root ROOT REPO`, which execs `git
  receive-pack` on the mirror REPO names (its id, or its path under `ROOT/git/`, never anything else), through the
  hardened git. No hook runs, whatever the mirror's config says, and every object received is checked.

`has_commit(commit)` answers whether the mirror holds a commit, for the hub's choice between these.

**The origin's credential** (`sync::cred`) is a token or deploy key the user named for the project. It is held only in
`serve`'s memory and never written to a file:

- `OriginCred::Https(token)`: for one fetch, a socket in `<root>/run/` (mode 0700, the socket 0600) hands the token
  to `sleipnir credential-helper SOCKET get`, which git runs as its only helper and which prints it to git's pipe.
  The socket and its thread end with the fetch.
- `OriginCred::SshKey(key)`: a per-fetch `ssh-agent` (with a 600 s key lifetime besides) gets the key on stdin from
  `ssh-add -`; git's ssh is pointed at it with `IdentityAgent`, and the agent is killed after the fetch, whether it
  went through or failed, and when the key couldn't be loaded.

### Bundles and blobs (`sync::bundle`, `sync::blobs`)

When the mirror lacks more than 8 MiB, the hub sends one git bundle in 1 MiB chunks. `bundle::Receiver::open(root,
repo, BundleRef { sha256, size })` appends them to `<root>/bundles/<repo>.<sha256>.part`, under an exclusive lock, so a
leftover process from a dropped link and the reconnect's receiver never write at once. The file survives a drop, and
`offset()` (its size) is where the hub resumes. A partial of another bundle of the same repository goes when no
receiver holds its lock (a stale one); one that a receiver holds is another attempt's bundle and stays.
`append` refuses bytes past the declared size. `finish()` checks the size and the sha256, then fetches the bundle's
refs into `refs/hub/` with every object checked. A bundle that fails either check never reaches the mirror, and its
file is removed.

`blobs::Store` is the overlay's content-addressed store, `<root>/blobs/<sha256 hex>`. `missing(hashes)` names the
blobs the hub must send (each once); `put(sha, bytes)` keeps a blob only when its bytes hash to its name, written
aside and renamed. It is the `Blobs` a slot update reads.

**The frames** (`sync-have`, `sync-need`, `blob`, `bundle {offset}`, `origin-fetch`) map onto these calls:
`Store::missing`, `Mirror::has_commit` and `Mirror::ref_tips` answer a `sync-have`, `Receiver::offset` and `append`
take a `bundle`, and `fetch_origin` serves an `origin-fetch` ("serve" below). `sleipnir sync-bundle` (`test-hooks`
only) takes one bundle on stdin and announces `at OFFSET` after every chunk, for the fleet row.

## Artifacts (`artifact`, `serve::platform::artifacts`)

An artifact is a build output a later job uses; the runner builds it itself and the hub only schedules the job.

- **The store** (`artifact::store`): `<root>/artifacts/<project>@<variant>@<kind>@<key>` (the variant: `gate`,
  `author` for a `command`, or `any` for a `fetch` and an `image`; artifact placement spec §9.1). A build writes
  `<maker>/part`, in the folder of its maker (an attempt's job folder `jobs/<job>.<n>`, or a copy's folder
  `imports/<name>`; runner disk owners design, rule R2): a part belongs to its maker, never to its key, so two makers of
  one key have two parts and none removes another's, and a part left by a crash goes with its maker's folder (the
  guard's removal of a folder that holds a part sweeps the blobs). `commit` makes the files read-only, takes a shared
  claim on the part (`eitri::claim`), adds the artifact item as `Making` (rule R1: the entry before the rename), renames
  the part, and then the item is `Kept`; so a part is never visible as an artifact and a
  committed key is never written again. A commit registers a `DiskItem` (`artifact:<variant>:<project>:<key>`, kind
  `Artifact`, private-keys trust) with the disk register, and its content digest (`content_digest`: `sha256:` over a
  manifest of every entry in path order, its mode, size and file hash); the hub pins the ids its queued jobs (pinned)
  and running jobs (active) use (`forseti::artifact::item_ids`), so the guard never plans them out from under a job.
- **The blob store** (`artifact::blobs`): `<root>/blobs/<sha256>-<mode octal>`, one file per content and mode, with
  one writer (`share` and `sweep`). `commit` links each regular file of the part to its blob before the rename (the
  commit hashes every file already, so no pack names a package): a file whose blob is there becomes a link of it
  (a new name beside it, renamed over it), a file with no blob becomes the blob (a link named `<blob>.part`, renamed
  into place). The mode is in the name, as a hard link shares its mode. The new blobs' data is flushed after the walk,
  eight `fdatasync`s in flight at once (one after another left the device at queue depth one: 35,120 new blobs took
  167.7 s). A failure of the sharing is a warning: the artifact stays whole, not shared, every file's data is flushed,
  and no digest is recorded (a share that stopped between a link and its rename may leave a side name that the hash
  did not read). A serve killed in a share leaves a side name `<file>.drgnx-link` in the part; the resumed commit
  removes each such name whose `<file>` is beside it (`blobs::clear_dead_sides`) before it reads the tree, so neither
  the artifact nor its digest holds one, and a job's own file of that suffix with no file beside it stays.
  The runner's own names leave no trace in the times of a job's folders: after each link, each removal of a side name
  and the write of a fetch's record, the folder has its modified time back (`blobs::keeping_time`). A tool that reads a
  folder's time (cargo's `rerun-if-changed` on a vendored folder) then sees no change. Times are no part of the digest.
  A linked file has the time of its blob, which is the time of the first artifact that held it. The store is one `Blobs` item of the register (id `blobs`): sized by its walk,
  pinned, `Style::Never`, never removed by age or budget. A blob goes only by the removal event: `guard::empty` of an
  `Artifact` item, and the guard's restart, call `sweep`, which removes each store entry with link count 1 (a part
  that an artifact file holds has count 2, so a sweep never breaks a commit in progress). Each byte is sized once, at the
  holder that its removal frees (`eitri::tree_blocks_links`): an `Artifact` item counts the files with link count 1 or
  2 (a copy alone, or a copy and its blob), the `Blobs` item counts the others (link count 3 and up: two copies or more;
  and a blob no copy holds). So a copy's size is what its eviction frees, and `class_of(Blobs)` is `Artifact`: the
  store's bytes count in the artifact class budget, and the plan evicts the copies (it never names the store).
- **The download asks the store first** (`artifact::files::fetch_with_store`, `blobs::find`): a line of the list whose
  SHA-256 the store holds (a blob of that name whose bytes hash to it) is a copy of the blob (a reflink where the file system has them, else the bytes; never a hard link, because the part
  is mounted `rw,Z` and a shared inode would be relabelled and writable for every job) and makes no request; a copy
  that fails is a download. The store's own links (`blobs::share`) are made only from committed folders, which reach
  containers `ro,z` or as an overlay lower layer. The others are downloaded. A fetch whose preset has `[fetch.list]` has the hub's list in `derived.fetch.list` (made by
  `vordr::list::list_text` from the frozen tree's lock files, a field of `FetchKeep`): the runner writes it to the
  attempt's `download-list` file and runs `sleipnir files-fetch --list-file F --store ROOT … -- COMMAND`, where COMMAND
  is the container's `podman run` of the fetch's `steps`. The download runs through a proxy of its own; when it has
  passed, the process becomes COMMAND (`draugr::exec`), which has no network. The resolving fetch has no list.
- **An image has an owner at every moment** (rule R4): a job folder that built one records its id (the iidfile) on its
  item before anything else, and the end of a build that does not commit (the key is present, the job failed, the label
  does not fit) drops it; the guard's removal of a job folder reads the iidfile first. An image import's item names the
  image (`image::archive_id`, read from the archive before `podman load`) before podman has it. The guard removes an
  image only when no register entry names it (`guard::drop_image`: the `image:<id>` item first, then `podman image
  rm`; "no such image" counts as removed), and at the start of `serve` it removes the images with the label
  `org.drgnx.artifact` that no entry names.
- **An image artifact is one item**: its folder holds `image.json`, and its podman image is a part of the item
  (`Register::image_of`), removed with it. Its digest is `sha256:<image id>`. Register version 3 made the change: a
  version 2 register is stepped forward at its first open (a `fetch`'s gate and author items fold into one `any` item,
  the gate's kept; an image's `image:<id>` item joins its artifact).
- **Presence has one owner: the runner's store.** `Store::begin` (and `resume`) of a key that is committed answers
  `Begun::Present`. A key names its content, so a second build of it is the same artifact: it is used as it is, never
  committed again, and the job passes with `reason: already-present` in its result (`ArtifactEnd::AlreadyPresent`),
  never infra. A command build of such a key writes a spare folder of its attempt's. This is the case after the hub's
  own view was lost (an upgrade that drops it rebuilds what the runners hold), and the hub's view follows the passes.
- **What the hub hears** (protocol 3): the `inventory` frame after `hello-ok` lists every artifact in the register as
  `{project, key, variant, kind, digest, bytes}`, and a passed build sends `committed {project, key, variant, kind,
  digest, bytes, cost_s}` before its `finished`. The hub keys copies by project, key, variant and machine, so one
  project's artifact never serves another's job.
- **Copies** (`artifact::export`, `artifact::import`, `serve::copies`; artifact placement spec §6.2): the hub relays an
  artifact from one runner to another. The source makes the artifact's stream a staging file under `exports/` (a
  folder's tar, entries in path order with their modes and times and no owners, and the target keeps the times, so a
  build that reads the copy sees no change where none was; an image's `podman save --format
  oci-archive`), on a thread, as its own register item `export:<variant>:<project>:<key>` whose folder is
  `exports/<name>/{claim,stream.tar}`: the item is `Making` before the first byte, the maker and each copy that reads
  the stream hold `claim` shared (the guard never removes a stream a copy reads), and a second maker that finds a live
  one is answered `copy-busy` (never an error of the source: the hub plans the copy again). The artifact and the file
  are held (`Held`) while the copy reads them. The staging file is named by the artifact's key, which names its content,
  so a file of an earlier copy that is as long as its register item says is used again: the same key is saved once (an
  image's `podman save` takes minutes). It stays at rest after the copy, and the disk guard may remove it alone. It
  sends `export-chunk`s from the offset the hub asks, and only with credit: at most four chunks (`outbox::EXPORT_WINDOW`,
  4 MiB) of `export-chunk` frames wait in the link's queue, and the link's writer tells the loop (`Event::Drained`) each
  time it takes one, so the next chunk is read on that event: no timer, and a hub that reads slowly never fills the queue.
  The target answers `import-begin` with what it has (`import-part`), or with `imported` at once when it already holds
  the artifact whole with the digest the hub names (for an image, podman has its id too): the hub's relay ends the copy
  on that frame, the source is never asked and no byte moves. Otherwise it writes each chunk at that offset into
  `imports/<name>/stream` (a lost link keeps it). The copy is a register item `import:<variant>:<project>:<key>` before
  its first byte, with its folder `imports/<name>/{claim,stream,part/}` and `claim` held shared by the copy; an
  `import-begin` that finds a live claim of another process answers `copy-busy`, one that finds this serve's own stale
  copy takes it over, and `copy-cancel` releases the item, so the guard may remove the folder. At the stream's end it unpacks or loads the stream and commits; the commit
  reads every file once (`store::hash_tree`: the content digest, which must be the source's, the blob store's names and
  the register's digest come from that one pass), flushes the data of each file that became a new blob (`fdatasync`,
  its own pages only) and commits the renames with `eitri::commit_metadata`, never a `syncfs` (c53: one commit waited
  201 s for a build's dirty pages); `imported` carries the digest (read from the register), or why not
  ("no room" for a full disk). `copy-cancel` ends either
  side; the target answers it with `imported` and an error ("cancelled"), which is what ends a stopped copy at the hub.
- **`command`** (`artifact::command`): the steps run in order in one container job whose `{out}` is the part folder; a
  non-zero step stops the rest and nothing is committed. `keep = { from, paths }` copies only matching regular files
  (no `..`, no absolute path); `from` is a folder of the build (`"."` is all of it) and `paths` are globs of its files
  (`"**"` is all of them). A `keep` that copies no file fails the build: an empty artifact is a fault of the entry. The job's verdict decides: `Platform::artifact_done` commits on a pass and drops the
  part otherwise (a commit that fails turns a pass into `infra: artifact`).
- **`image`** (`artifact::image`): the key is `image_key` over CI's tag rule (`image_tag`, a port of
  `test/container/image-tag.sh`, proven equal by a test that runs the script) and the entry's `tag-inputs` files. The hub
  asks the registry for this tree's tag only: with a digest the runner pulls by digest (`guard::check_pull`, repository on
  the project's allow-list), without one it runs `podman build --pull=never --layers --label org.drgnx.artifact=<key>`
  (`podman::build_argv`; `--network=none` unless the runner allows `build-net` for the project; a runner whose
  `runner.conf` says `[features] build-net = "off"` drops that grant in `podman::allowed_for` and its probe lists
  `build-net-off`). A base the Containerfile names by digest is the build's input used as `base` (placement spec §11
  M2): `image_job` finds it in the store and passes its image ID as `--from=<id>` (a copied image has no repository
  digest for the `FROM` line to find). The pull or build line
  is `artifact::image::job_argv`, which the hub's own machine runs too for an image it builds. The store folder holds
  `image.json` (the image ID, built, pulled or copied). An image runs **by ID**, and only when its label names the key
  (`ImageRef::Id`; a pulled or copied image is proven by the pull's digest or the import's check), so a registry's older
  image under another tag never runs for a newer key.
- **Toolchains are images by digest.** `Derived::toolchain` is the platform digest (`toolchain_identity`): it is in the
  key and in the slot family, and no host path is mounted for a tool.
- **Placeholders** (`artifact::expand`), expanded on the runner where the paths are: `{src}`, `{out}`, `{build}` (an
  artifact build's build folder), `{out:NAME}` (a declared output's path inside), `{art:NAME}` (`/art/NAME`, read-only), `{cache:NAME}`, `{gate:NAME}`, `{input.NAME}`, `{jobs}`, `{deadline}`,
  `{island}`, `{prev}` (a fetch build's copy of its newest earlier folder) and `{key:NAME}`. An unknown or unset one is refused by name and nothing expands to an empty string; `{{`
  and `}}` are literal braces. The refusal is the pack's (its error's detail is `infra::PACK`): the attempt ends
  `infra: pack` (`forseti::classify::cant_start`), which is never a strike against the runner. `vordr`'s pack lint
  refuses `{build}` and a bare `{out}` in a stage before any job is made: a stage writes to its preset's outputs. A key is only the whole value of an environment entry and goes through
  `drgnx-key exec NAME=VAR`: its value is in no argv, stamp, evidence or log.

## Disk and caches

### Caches by trust and role (`sync::cache`)

Every writable cache a job declares (a pack's `[[caches]]`, as `forseti::CacheSpec`) is a folder
`<root>/cache/<project>/<trust>/<role>/<name>/`, the trust being the job's (`public`, `private`, `private+keys`) and the
role its author's or gate's. So a job never reads a cache that a job of another trust wrote, and a **gate never reads
what an author's run wrote**: an author's job writes its own partition and also sees the gate's, read-only, at
`/cache-gate/<name>` (`{gate:NAME}`, `Mount::gate_ro`; not for a job with `nested-containers`, "The read-only views"); a
gate sees only its own. Each word
of the path is one component: letters, digits, `_`, `-` and `.` (not first) stay, and every other byte is `%XX`. So
no two words share a folder, and none leaves its parent.

`mounts_for(job, outputs, suite_caches)` gives the job's mounts, all read-write. One output mount per declared output
comes first (none for a stage that declares none), at the path `forseti::outputs::inside_of` names, the same for every
job:

- `public` and `private` jobs build into the attempt's output folders (`jobs/<id>/outputs/NAME`);
- a `private+keys` job gets fresh ones in its own job folder. A keyed release job never runs what an unkeyed job's
  build script left.

How the tool finds an output: it is mounted at its default path, and the runner sets the variable of an `Env` point to
that path (`forseti::outputs::contract`); `{out:NAME}` is the same path. A pack never has to name it, and a stage that
declares `outputs` (files that come back) still gets its pooled folder where its tool writes (the install-bundle fault of
2026-12-19: the folder stayed empty). An artifact build also gets its build folder (`{build}`, `/outputs/build`).

Then comes one mount per declared cache, by its `Sharing`. `shared` (cargo home, ccache) is one folder for the project's
jobs of that trust and role. `locked` is the same folder, and the hub lets one job hold it at a time (it waits as
`state`). `private` (dnf and other package caches) is `<name>@<job id>`, one per running job, since two runs on one dnf
cache fail. A cache's budget is its `budget_gib` (`CacheSpec::budget_bytes`; the default of a `compiler` kind is
`forseti::disk::COMPILER_CACHE_GB`, 15); none means only its age and the floor decide. A cache's `env` variables are set
in the job, and its `readonly_env` ones only for an author, pointing at the gate's partition. `register(reg, job, suite_caches, mounts, now)` puts each cache in the disk register with
its budget (`cache:<path under the runner folder>`).

An **image build** (`podman build` of a recipe) gets one more cache, `image-build`: a `shared` folder of the project's
trust and role, mounted at `/var/cache/drgnx-build` (`BUILD_CACHE_INSIDE`) and registered like the others, with no budget
of its own (its age and the floor decide). The recipe's scripts keep dnf's and mise's downloads there, so a package is
downloaded once per runner, not once per image key and role; the build steps hold `flock` on the folder's `lock` file, so
two builds on it wait for each other. A package in it is named by its checksum, which dnf and mise check, and the image's
key does not read the folder. A gate's build never reads an author's folder.

### The output pool (`sync::outputs`)

A stage's declared outputs (`forseti::OutputDecl`, from its preset) are **pooled** by default: a job borrows a folder
that an earlier job built in, so the tool rebuilds only what differs. A stage opts out with `outputs-pool = false`
(`Derived::unpooled`); a `private+keys` job always gets fresh folders; a stage that declares no output holds none.

The folders are `<root>/pool/<project>/<trust>/<role>/<toolchain>[~<lock hash>]/<output>/oK`, K up to the disk policy's
`max-folders` (6 by default; `runner.conf` no longer sets it) a stage in a partition. Each holds `data/` (what the tool sees), `hold` (its lock), `seed` (the lock of the copies that read it) and
and no record file: its record is in the register entry (see "One record per folder"). Partitions keep a gate away from an author's folders, a toolchain from another's, and a lock-keyed output
(`reuse = lock`, a `node_modules`) to the same lock files (the hash of their blob ids, `lock_hash`).

`select` gives a job the closest build of its share or its own stage, or says that it waits for one; a job starts empty
only when its share has no build at all (see "One choice" below). The runner's
result carries the `lend` fact; the hub keeps it as `Job::lends` (`job::Event::Lent`) so `jobs why` names it after the
attempt ends.

- **Borrow.** `<partition>/lock` is taken, briefly, by every borrow and trim. A folder is held while anyone holds a
  shared lock on its `hold` file: `serve` from the borrow, and the job's `job-exec` for its whole life (`hold_for_job`,
  named in the attempt's `pool-hold` file), so a restarted `serve` frees nothing a running job uses. A
  stage takes its own folder only when no folder of its `outputs-share` is closer to the job's tree: after an edit, `build`
  builds the new tree in its folder, and `nextest` and each `conformance-N` start a new folder as a copy of that one
  instead of building the same delta again in their older folders. A stage never takes the folder of another stage: that stage
  would lose its warm folder, and the taker would build in the other's variants (before this rule, more than a third of
  the borrows of one machine's day took a folder of another stage). So `max-folders` bounds the folders one stage holds (its jobs that
  run together), not the partition. A new folder starts as a reflink copy of the closest folder of its `outputs-share`:
  its files keep their times and the copy takes the source's manifest, so the borrow touches only the files that differ
  and cargo's fingerprints decide what builds. Only a reflink is made, never a copy of bytes, and never of a folder a job
  holds. **A copy is a read:** it takes the folder's `seed` lock shared (while it holds `hold`, which it then lets go),
  so several new folders may copy one folder at once, and each takes the folder of its own share, never the folder of
  another share because a sibling holds the best one. A job that writes (a borrow, a trim, the guard's removal) needs
  `hold` and `seed` both free, so no copy sees a folder change. **The way a new folder starts follows what the file system does**, never its name: the runner probes with a real clone and a real mount (`sync::share`, the `share` facts of the probe), and `forseti::share::choose` picks. The overlay is asked first (the user's rule: overlay, then clone, then copy): a file system where a rootless kernel overlay in a user namespace mounts starts the job as a **layer** over the idle folder (below), also where it clones. One that cannot overlay but clones clones. One with neither copies the bytes when the folder is at most `disk.share-copy-cap` (default 2 GiB; the runner's disk policy carries it to `Pool::with_copy_cap`), else the folder starts empty; `runner disk` then notes that jobs on this machine build cold. macOS keeps `clonefile`. A new or empty folder is a **cold** borrow, one with
  earlier work in it a **warm** one (`Lease::borrow`). Several outputs are borrowed in name order, all or none.
- **One choice.** One pure function (`sync::choice::decide`) decides, one time for each borrow, for both kinds of lease. It
  reads every folder of the partition as its record says (`Pool::read_folder`), with the **distance** of each build in it:
  how many files of the job's tree differ from what it was built from. Its rules:
  1. A **source** is a build whose own source is known, in a folder of the job's `outputs-share` or of its own stage. It is
     *now* (a folder's files, or a good closed layer that takes a stack) or *soon* (the folder merges, is pruned, owes its
     walk, takes no stack before its merge, or its job did not let it go yet). A folder that a job writes in, one of
     another share, and one whose content nothing says are no source. An older closed layer than the newest counts only
     where it takes a stack, because the merge takes the newest and drops it; a layer that a layer at least as close is
     built on does not count, so no job goes below the top of a chain.
  2. The closest source that is *now* is used, whichever stage of the share built it. An equally close folder of the
     stage's own is taken before a copy or a stack.
  3. The job waits for a closer source that is *soon* in two cases: it is the build of the job's own tree (distance 0), or
     nothing is *now*. A merge can cost more than the compile of a few files, and always less than building everything.
  4. A job starts empty only when there is no source, now or soon: in the stage's own folder, in one that no stage claimed
     (`Pick::Free`), or in a new one.
  5. A scratch lease needs no place. A `Keep` lease needs a folder of its own or room for one more; a stage with no room
     uses its own ready folder also when another source is closer, waits when that folder is *soon*, and with a job in each
     of its folders the answer is `OutputBusy`. A free folder that no stage claimed, or one of the stage's own with nothing
     known in it (its last job ended badly), is room for a copy: the source is copied in its place (`Folder::spare`; one
     rename, `guard::set_aside`), so also a stage with no room never starts empty beside a source.

  Before it, the offer's check and the borrow had each a rule, and a merge that started between them gave a job an empty
  folder (desktop, 2026-12-22: 6 of 18 conformance shards compiled 701 to 1,114 crates again; `nextest` did so in 11 of 16
  checks because any free folder won, at any distance). Tests: `sync::choice::tests`, `sync::outputs::choice_tests`,
  `sync::outputs::closest_tests`.
- **Every wait for a folder is in the hub's queue.** The choice needs the checkout's file list, so the offer does not ask the
  pool: the start does. When the choice says that the job waits (`MergeWaiting` names the folder, `OutputBusy` the output),
  the start gives the job back (`serve::give_back`): it lets go of the slot, closes the attempt (`Release::GivenBack`) and
  sets its folder aside, because the next offer has the same attempt number: one rename to `trash/<n>`, an item of its own
  (`guard::set_aside`), whose files the guard's class removes after the look (`guard::empty_aside`; a runner start does it
  too). Then the runner sends `refuse`, after its `admit`, and owes one look of the settle. A look reads each folder
  that a refusal named, after its walks, and says `outputs-free` with the names of those that a job can use now or that are
  gone: one time each, and also for a folder that came free before the refusal went. A folder that is free on record, or
  owes its walk, but is still held by its last job's `job-exec` has one waiter on that lock file (`Serve::wait_output`), and
  the end of that process owes the look. This holds also for a folder with nothing known in it: the job waits for that
  process and does not start empty beside it. A folder whose prune has no end on record and that no process holds is
  recorded as interrupted and walked by the look, so its next job does not take it for a whole build.
  **A look leaves no folder without an event.** Each folder that it leaves as it was has one `outputs::Left`, and one
  `match` with no wildcard (`Serve::settled`) starts the event of each: `Held` (a process holds the lock file: the waiter),
  `Change` (this runner's own merge, prune or walk: its end owes the look) or `Failed` (a file error: the deadline). A new
  reason does not compile until it has its event. A look whose act on a folder met a file error (the folder's lock, the end of its
  walk or of a layer that cannot be recorded, or a merge that is owed, below) sets the runner's one deadline (`Serve::look_again`, 60 s, one-shot), because
  no event says that a disk works again; the first look with no such error ends it, so an idle runner has no such timer. A
  waiter whose thread cannot start sets the same deadline, because no event would come for its lock. The
  `settle` frame then says `wait` with the reason `file-error` and the error's words for the folder, and `jobs why` shows
  them to the user. A refusal with `OutputBusy` names no
  folder and ends at the next end of an attempt here; when one ended since the start call went (`Serve::ends`), or none is
  left, that end may be past, and the runner says `outputs-free` with no name after the refusal. The wait ends on that
  event, with no timer. The hub's hold is the queue's, so a stop ends the waiting job at once, another runner may take it, and a restart of `serve` loses no wait. A given-back attempt
  whose folder stayed (a file error) loses it at the job's next offer (`Ctx::given_back_gone`). Tests:
  `serve::platform_tests::give_back`, `a_job_waits_for_its_shares_folder_that_settles_and_the_settles_end_says_so`.
- **The order of use** is the register's: each release gives the item the register's next use number (`used_seq`, one
  counter in `register.json`, a file with none reads 0; the register keeps its own version and `reconcile`, not
  `urdr::schema`, so the field needs no step; an entry of an older runner has no number, so its last-use time orders it).
  **The register reads forward and backward**: a field that a build adds has `#[serde(default)]`, and a test
  (`a_new_field_of_the_register_parts_has_a_default`) fails when a part gains a required field; a change of the fields
  needs a new `VERSION` and a row of the table in `the_fields_of_the_register_file_are_the_ones_its_version_names`. A file
  of a newer build (a downgrade) is read as far as this build can: unknown fields are ignored, an entry of a shape it does
  not know is kept as it is and written back, and the newer version number stays. A stored policy or partition cost of
  another shape is dropped (the hub sends the policy again). A register that cannot be read at all is named in the
  `hello-ok` and every `probe-result` (`missing`), and each offer is refused with the error. The newest folder of a stage
  and the toolchain used last are read from it, and
  a folder's record (in the register entry) holds no clock.
- **A new folder copies only a folder of its own share** (a stage with no `outputs-share` is its own share; a job of no
  stage copies the folder of its worktree): a folder of another share holds output the job never reads. A borrow is **warm**
  only when the folder has files, the record of the source they came from, and the share of the job.
- **A scratch lease** (`sync::outputs::scratch`, `outputs-mode = "scratch"`). A follower stage (the tests that run what
  `build` built, an artifact built in `build`'s share) owns no folder: its job runs over the newest folder of its share and
  everything it writes is dropped at its end, whatever the verdict (`Pool::release_scratch`). The way is the borrow's
  (`forseti::share::choose`, overlay first for every stage, then reflink, copy, cold): a layer over the folder that is
  removed and never merged, or a new folder with the mark `scratch` that `select` never lends and the end removes with its
  register item, or an empty marked folder when the share has none. A follower leaves the partition, the register and the
  viewed folder as they were. At the runner's start (`guard::restart` calls `trash_unfinished`) a marked folder that no job holds (`hold` and `seed` both free) is
  removed; a layer is on its folder's record, which the restart settles. A crash leaves nothing, and a second restart acts on none.
- **A folder as a lower layer: the shared lower** (`sync::outputs::layer`; review `docs/specs/drgnx/2026-12-19-output-folder-life-review.md`,
  section 10). On a file system with overlay, **every job of a pooled output runs as a layer**, the first one too: the job's
  container mounts the folder's `data` as the lower of the runner's own overlay ("The job's own mounts"); `U` and `W`
  are in the folder's own `layers/lK/`, so every rename of the merge stays on one file system. A job never writes in the
  folder's `data` in place; the folder changes only by a merge, at a moment when no layer is open, so a second job of the stage
  takes a layer over the same warm folder, not a new cold one. A folder that no job has yet (the first of a stage) is made cold
  and lent in place, as without overlay; where the file system has no overlay the lend is the old one (`Lent`, one job, in place).
  - *The record* (`forseti::disk::folder`, the one writer `Register::folder_event`). A folder with layers is `Shared`; its
    `layers` list holds each layer as `Open { owner, over }` (`over`: the closed layer a view stacks on, below) or
    `Closed { source, good }` (open ones in the order they began, closed
    ones after them in the order they closed). `LayerOpen` is written under the partition's lock in the same step that takes the
    layer (`Pool::layered`), so no release merges a folder before the layer is on record. The folder keeps its owner and content.
    The lease holds the layer's own `lock` (shared; the job's `job-exec` takes it too, `Lease::hold_path`).
  - *Close and merge.* At the job's end `LayerClose` records `good` (the job ended well and wrote something besides its used
    list) and the source record. When no layer is open: the **newest good closed layer** (by close order) is merged
    (`MergeBegin`, renames only: a whiteout deletes the lower entry, an opaque directory replaces it, a directory that is not
    in the folder moves whole, a directory that is merges into it, a file or link replaces; `MergeEnd` with the job's source
    record as one unit), the other layers are finished with no copy, and the folder owes its walk (`Settling`: the files keep
    the modes the job's tool gave them). With none good, `LayersDropped`: the layers are finished and the lower stays as it
    was. A failed merge trashes the folder. **The merge unlinks nothing** (desktop, 2026-12-21: the unlinks of GBs of replaced
    test binaries and of the other layers held the folder in `Changing(Merge)` for 75 to 211 s while every job of its share
    waited): a lower entry that the layer replaces or deletes is renamed into the merged layer's `old/`, and at the end, under
    the partition's lock, every layer folder is renamed to `layers/gone-<name>-<k>`. Their files are deleted after the
    folders are free, by the call `gone` on the guard's class (`Pool::remove_gone`, at the idle I/O class of
    `draugr::ioclass`, which has no effect under the block scheduler `none`), started at the settle's end after
    `outputs-free`. A crash leaves `gone-*` folders that no record names; the restart's `sweep_layers` removes them.
    **The merge is never in a job's release time** (P6 step A, 2026-12-20,
    `docs/specs/drgnx/2026-12-20-p6-early-layer-design.md` in the org folder). **The renames of a merge do not sync**: on
    btrfs each directory sync waits for the tree log and a device flush, and a synced rename syncs both its folders
    (desktop, 2026-12-21: a merge of 1,059 entries spent 238 s in about four syncs per entry, under IO pressure of 52 %).
    After the renames, one **commit of the directories they changed** makes them durable, and only after it returns is
    `MergeEnd` recorded, under the partition's lock. The merge collects each directory a rename changed (both sides of
    the rename, each once: `Moved::dirs`), and `eitri::commit_metadata(dirs)` commits them in the way of the file system
    (`fstatfs`, `eitri::commit_way`): on btrfs one transaction commit (`BTRFS_IOC_START_SYNC` and `WAIT_SYNC`, which
    covers every rename of the transaction); on xfs, and on an ext4 whose superblock says it has no `fast_commit`
    (read from `/dev/block/MAJ:MIN` at each commit, `eitri::fast_commit_of`), one `fsync` of the directory changed last
    (the journal commits the renames before it in order); on an ext4 with `fast_commit` (a fast commit writes only the
    inodes an fsync names), on one whose superblock cannot be read, and on any other file system, an `fsync` of each
    directory in order. It is never
    a `syncfs` of the whole file system, so it does not wait for the data other jobs wrote (2026-12-22: a merge's
    `syncfs` waited for every build's dirty pages). Its log line names the directories, the way and the seconds.
    Tests: `a_merge_names_the_directories_its_renames_changed`,
    `a_merge_commits_its_directories_and_never_syncs_the_file_system`, `the_commit_way_follows_the_file_system`,
    `ext4_takes_one_fsync_only_when_fast_commit_is_known_off`, `the_superblock_says_whether_fast_commit_is_on`. A crash before that leaves `Changing(Merge)`, which the restart trashes whole;
    a sync that fails is a failed merge. The log line of each merge (`layer lK merged`) gives the seconds of its parts
    (renames, lock, end), the count and seconds of each kind of call (`readdir`, `stat`, `xattr`, `chmod`, `rename`,
    `set_times`, `sync`: `MergeCalls`), and the machine's IO pressure (`/proc/pressure/io`, `some` and `full` avg10) at
    the merge's begin and end. No rename replaces a file (the lower entry is set aside first), so btrfs' flush on a
    rename over a file does not apply. Tests: `a_merge_counts_its_calls_by_kind`,
    `a_merge_records_its_end_only_after_its_sync_returns`. The release only closes the layer, and the
    job's result goes to the hub at once. `Pool::settle_layers` runs every merge that waits, after the result, on the class
    `serve-settle` of its own (`Serve::settle_folders`, before `settle_writable`; the hello calls it too, for what a restart
    left), never behind the guard's removals, and the serve's log names each merge's time (`outputs-merge`). A settle asked
    while one runs is owed (`settle_due`) and starts when that one ends (an event, no timer); a settle its class refuses is
    owed again and starts at the next call's end (`settle_refused`), never lost. A `pong`'s slow call says its time in its
    class's queue (`queued_ms`) apart from its time on its thread (`age_ms`), and the hub's WARN says both. The attempt's
    `lend` names how its own layer ended at the release (`layer_end`: `closed`, or `discarded` with `layer_why`
    `not-finished` or `no-evidence`).
  - *Links in a layer.* A link of the job's output merges as a link: `eitri::fs::place_link_unsynced` moves it with the
    same text, never followed (eitri's one rename of a link; every other rename refuses one), and a lower link that the
    layer replaces is set aside as a link the same way. Before any rename the merge checks every link of the layer (and of
    each layer of a chain, before the first layer moves): one whose text is absolute (`LinkOut::Absolute`) or climbs out
    of the folder by its `..` parts (`LinkOut::Climbs`) fails the merge with `LinkRefused` (its path, target and reason),
    so nothing of that output is shared, never a part of it. The check walks the layer's directories by the entries' own
    types (`d_type`; a `stat` only where the file system gives none), follows no link, syncs nothing, and reads each
    link's text once (`MergeCalls::readlink`). Tests: `an_output_link_merges_as_a_link_and_the_next_one_replaces_it`,
    `a_link_out_of_the_folder_is_refused_with_its_reason`, `place_link_moves_a_link_as_a_link_and_refuses_the_rest`.
  - *Locks hold record steps only* (desktop, 2026-12-21: a 62 s merge held the partition's lock, an offer's check waited on
    it, and the runner pulled nothing for minutes). The partition's lock is held for record steps, never across files:
    `finish_layers` takes it for `MergeBegin` (or `LayersDropped`) and lets it go; the renames run with no lock, because the
    record (`Changing(Merge)`) keeps every borrower and every new layer off the folder; it takes the lock again for
    `MergeEnd` (which owes the walk) and the renames to `gone-*`, as one unit. A release walks its own upper for the evidence
    before it takes the lock. An offer asks the pool nothing. Tests: `sync::outputs::lock_hold_tests`.
  - *Merge waiting.* A folder with a good layer closed takes no new layer over its files (`Folder::merge_waiting`): a job of
    its share **stacks** on that layer's chain while the chain is under its stack bound (the settle scheduler's rule 2,
    `Pool::closed_layers`) and no job waits for the merge. At the bound, or where no stack mounts (a probe's `stack_max` of
    0), overlapping jobs cannot keep the merge away: the one choice gives the next job another source, or the wait
    `MergeWaiting { output, folders }` (`jobs why`: "the folder of its output waits for a merge"; `folders` names the folder
    it waits for: the hub's demand). A **follower** of the folder's share (a scratch view: the tests that run what `build`
    built) goes by the same rules.
  - *A layer's owner is its lock; one step ends it* (desktop, 2026-12-21: a stopped attempt's layer stayed `Open`, the good
    layer beside it never merged, and every build of the share waited `merge-waiting` until the runner restarted). The lease
    holds the layer's `lock` and the job's `job-exec` holds it too; `Pool::layered` takes it before `LayerOpen`, under the
    partition's lock. The kernel lets it go at every end of the attempt: a release, a stop or a cancel, a launch that
    failed, an end given up. The release writes only the
    good close (with its evidence, while it holds the lock). Every other close is the one step `Pool::close_gone_layers`,
    in each look of the settle (`Pool::settle_facts`) and before each merge (`Pool::merge_folder`): under the partition's lock, every open layer whose lock no process holds (the test
    of `live_layers`, which the restart uses too) closes as not good, and the folder's layers then merge or drop as above.
    A drop also makes the folder lendable, so the next look says `outputs-free` for it when a refusal named it. The settle is
    owed whenever an attempt leaves the live map (`Serve::forget`, the one way out of it) and whenever a job is given back;
    a settle with nothing to end says nothing, so this never loops. A layer whose lock a process holds and that no lease
    here owns (the job's `job-exec` outlived the lease, or a restart did not take the attempt up) has one waiter on its lock
    file (`Serve::wait_output`): the end of that process owes the look that closes the layer. Tests:
    `a_layer_with_no_lease_here_ends_when_its_job_lets_go`,
    `a_dropped_leases_layer_closes_at_the_settle_and_the_waiting_merge_runs`,
    `a_layer_held_by_its_job_stays_open_and_closes_at_the_settle_after_the_job_ends`,
    `a_layer_just_opened_is_held_before_it_is_on_record`.
  - *The parts of a merge are timed*: the serve's log line of each merge names its renames, its wait for the partition's
    lock and its end steps apart, so a slow merge says which part was slow.
  - *A view over a build before its merge* (P6 B, `sync::outputs::stack`). A follower does not wait for the build's merge:
    its view **stacks on the build's closed good layer** (`Folder::view_stack`: the newest good one, while the folder waits
    for its merge and no writer waits). The pool mounts a read-only overlay of the two
    (`lowerdir+=layers/lK/upper,lowerdir+=data`, lower folders only, so read-only) at the view's own `layers/lM/lower`,
    in podman's user and mount namespace (`podman unshare mount`), and that is the lower of the view's own layer mount
    (`Lease::pooled`, "The job's own mounts"). The record names the stack: `LayerOpen { over: lK }`,
    written under the partition's lock (`Pool::open_view`), so no merge begins and no drop removes `lK` while
    the view is open (the merge waits for every open layer). The mount comes after the lock is let go (`Pool::mount_view`),
    and what the file system does (the probe's real clone and real overlay mount, `share::probe`) is asked before the lock:
    no borrow of the partition waits for a process (audit, `select`). A stack that does not mount closes the view as not
    good, under the lock again (its layer folder stays until the settle drops the folder's layers: every layer on record
    has its folder), and the choice runs again with no stack: the job waits for the merge. The view's release unmounts the stack before its `LayerClose`; a restart unmounts the stacks
    of the open views it closes, read from the record before it closes them (`stack::unmount_dead_views`). **Writers first:**
    a job that must wait for the merge (`MergeWaiting`) records `WriterWaits` on the folder, so no
    new view stacks on it and the merge begins when the open views end; `MergeBegin` and a restart end the wait.
  - *The settle scheduler* (spec of record, approved by the user 2026-12-22: "just give the builder the full dynamic
    design"; pure core `forseti::settle`, the first loop of the control-loops standard and its shared types in `styri`;
    executor `serve::merges`). Desktop, 2026-12-21 18:52 UTC: one job ran
    with 14.7 GiB free while three builders waited for `target` merges that ran one after the other in register order
    (o12: 241.7 s). The settle no longer merges every waiting folder in one call. It is built as the controller is
    ([forseti.md](forseti.md), "The controller"), in five named parts:
    - **Facts** (`settle::Facts`, built by `serve` from one look, never kept): each pool folder's record (phase, layers,
      the chain of each closed layer, its learned rates, below); the merges in flight (the executor's calls, their
      folder and kind); the **demand**; the machine's IO pressure; and the last merge's `MergeCalls` figures. **One
      signal source:** the IO pressure is the controller's own look (`control_link::Last::pressure`, the share
      `Signal::IoFullSystem` of the last 2 s window), never a second read of `/proc/pressure`; the merge's log line
      gives that share at the merge's start and end, read on the owner. The **demand** has one owner, the hub: its holds of this runner's jobs
      (`busy_held`, `MergeWaiting`). A refusal for `MergeWaiting` names the folders whose merge would let the job start
      (`WaitReason::MergeWaiting { output, folders }`, from the borrow), and when the demand read from `busy_held` changes the hub sends the frame `demand`
      at its next pass (`Queue::demand_of`, told as `job-waiting` is; protocol 21): per folder, the highest effective priority of the jobs
      that wait for it, the most `dependents` (the critical path: the jobs of its check that wait for that job) and
      the count of waiting jobs. The frame replaces the last one whole, so `serve` keeps no list of its own that can
      go stale.
    - **Step** (`settle::step(state, facts, event, targets, settings) -> (state, actions)`): one pure function, no
      clock, file or I/O. Events: `Look` (a demand frame, a layer closed, a start that waits, a controller look that
      moves the quiet band's answer), `MergeEnded { folder, tally, prior }`, `MergeYielded`, `MergeFailed`, `Restart`.
      The state is the budget only (`limit` and the `Reason` of its last change); it holds no folder state. The events
      of the merges that ended since the last look wait for the next look's facts and are stepped in order at its end;
      the budget follows each, and the actions come from the last step (the look's).
    - **Targets and settings** (the table `jobs.sizing.merge`, a machine's own too, each key with a default; the
      retry-counts rule): `io-target` (the IO full share, percent, under which the budget may grow; default 30),
      `quiet` (a band of two levels, `{ enter = 10, leave = 20 }`: a merge with no demand starts under `enter` and
      yields at `leave`, so it does not flap at one level), `rise-pct` (a per-call time this much over the folder's
      learned rate counts as a rise; default 50), `step` (default 1), `max` (default 4), `stack-max` (default 8) and
      `drain-at` (default: half the stack bound, at least 2). They reach the runner in the `machine` frame's sizing,
      as `jobs.sizing.control` does; a project may not change them (`SizingSettings::only_safer`).
    - **Actions** (`settle::Action`, each a `styri::Decision` with its `Reason`, whose code and words the runner's log
      gives for each decision): `Merge { folder, demanded }`, `Yield { folder }`, `Drop { folder }`,
      `Drain { folder }`, `Limit { n }`, `Sync` (rule 6).
    - **The view** (`settle::view`, the frame `settle`): after each step the executor keeps, per folder, the last
      decision and its reason (`settle::Why { folder, action, reason, words }`): a folder the step decided takes that
      decision, a running merge keeps the decision that started it, and any other folder that has layers or demand says
      `wait`: a folder that a job waits for and whose merge may run waits only because `max` merges run
      (`Reason::AtMax`), every other with the budget's reason. Only folders that are open or demanded are in it, so it is bounded by the
      folders, never by the history. `serve` sends it whole when it changes and after each `hello-ok`; the hub replaces
      its copy (`Runner::settle`) with each frame and drops it when the link goes, so `jobs why` never says a decision
      of a dead link. `jobs why` of a job held for `MergeWaiting` adds, per folder it waits for, that runner's
      decision and its words ("the merge of F on R: wait (4 merge(s) run, the most at once (`max`))").
      Tests: `the_view_holds_the_last_decision_of_each_open_or_demanded_folder`,
      `the_settle_view_goes_whole_at_each_hello_and_on_change`,
      `jobs_why_says_the_settle_decision_of_the_folder_a_job_waits_for`.
    - **Executor** (`serve::merges`): the look is one call on the class `serve-settle` (the owed walks, then
      `Pool::settle_facts`); its end runs the step on the owner; a merge (or a drop) is one call per folder on the
      class `serve-merge` (`Ctx::merge_one`, `Pool::merge_folder`), a yield sets that call's stop flag, and its end
      owes the next look, which does the merged folder's walk and says `outputs-free` for it. Its record steps take the partition's lock
      and let it go. The schedule has one owner, the pool's record plus the executor's calls; nothing else holds folder
      state. Nothing blocks the serve loop (the stall rule): the step and the start of a call run on the owner; the
      look and the merges run on their classes.

    The rules of `step`:
    1. **Demand first.** A folder that a waiting job needs is merged first, in the order: the highest priority of its
       waiting jobs (P1 first; a gate's bulk before an author's before the rest), then the most `dependents`, then the
       most waiting jobs. Equal demand goes by cost (rule 4). Such a merge is demand, so the IO budget (rule 3) never
       holds it: up to `max` merges run for waiting jobs, whatever the pressure (desktop, 2026-12-22: a build waited for
       a merge on "IO full 32.7 % reached its target" while 40 % of the CPU was idle). One that starts over the budget
       makes a running housekeeping merge yield, so the merges come back to the budget.
       Test: `a_demanded_merge_does_not_wait_for_the_io_budget`.
    2. **No wait where a stack can stand.** A new job of the folder's stage (a writer) no longer waits for the merge of
       a good closed layer: it takes a layer **stacked on the newest good closed layer** (`LayerOpen { over }`, as a
       view does), mounted as the read-only overlay of that layer's chain under the job's own upper. The mount names
       each lower relative to the pool folder, one `lowerdir+=` option for each (`lowerdir+=layers/lN/upper,…,
       lowerdir+=layers/l1/upper,lowerdir+=data`, the top first), and the mount tool runs with the folder as its working
       directory (`stack::mount_args`; `serve` itself never changes its directory). The kernel's mount API takes each
       option string of at most 256 bytes; one `lowerdir=a:b:c` of absolute pool paths (about 150 bytes each) passed that
       at a depth of 2 and the mount failed (desktop, 2026-12-22: the probe said 2, the drain mark 1). A failed mount
       says its errno, its count of lowers and its option's length. The chain of a layer is the layer and, through `over`, the layers below it. A stack stands
       while its depth (the chain's length plus one) is under the folder's **stack bound**: the lower of what the file
       system can mount and `stack-max`. What it can mount is the probe's, never a constant: `share::probe` mounts
       real stacks of growing depth (2, 4, … 64) on the pool's file system, in the same process as its overlay probe,
       with the options built by the same function as the real stack's (`stack::stack_option`,
       `share::stack_probe_options`), until the mount refuses (the kernel's limit on a mount's options
       among them), and the facts carry `ShareFacts::stack_max` (0: no stacking). The probe's writable overlay has the
       option of a job's layer (`ownmount::options`), so the probe says what a job's layer gets, and it is `volatile`:
       without that word its unmount writes every waiting page of the file system, and each borrow waits for the writes of
       the other jobs (desktop, 2026-12-24: borrows of up to 144 s while a build wrote). A borrow probes once for all its
       outputs, and the time is its phase row `outputs-probe`. **A probe that failed is not a file
       system that stacks nothing** (desktop, 2026-12-22: 42 settle lines of one day said "at the stack bound 0" where
       stacks mounted): the kernel's refusal of the mount is an answer (the script's exit 32), but a folder that could
       not be made, a process that made no progress, a namespace that did not start or a depth that was not printed is a
       failure. It goes to the log with its step and cause ("share probe: … it failed, so …"), and `Probed::stack` is
       none. Then `stack-max` alone bounds the stacks in the scheduler, and a borrow tries the stack on a closed layer
       (that layer is the proof that overlays mount here); a stack that does not mount becomes the wait for its merge.
       `stack-max` (default 8) bounds it further because a deep overlay slows every lookup in the job: each name is
       looked up in each lower until it is found, so a stack of 8 lowers can cost up to 8 lookups for each file
       the tool opens. **Drain mark** (no starvation): a busy folder may always have a layer open, so its merge
       never runs unless something asks for it. A chain whose depth reaches `drain-at` is a merge trigger only: as soon
       as no job holds the folder, its merge runs as demanded work (`Reason::DrainMark`, after the folders a job waits
       for), and new writers still stack on it up to the bound. At the bound, `step` gives `Drain { folder }`
       (`Reason::StackBound`: "is at the stack bound N: no new layer stacks on it until its merge"): the folder takes
       no new stacked layer, and a new writer takes another free folder of the same key, or a new one in its share, or
       waits as demand with that reason in `jobs why`. The drain is a fact of the
       record (the chain's depth against the bound), so it holds no state of its own. A stack mount that fails at the borrow closes the layer as not good, as
       a view's does, and the job waits. `MergeWaiting` (and `WriterWaits`) stay only where no stack can stand: a file
       system with no overlay or a bound of 0, or a chain at the bound. The merge then runs when no
       layer is open on the folder (no lower may change under a mounted overlay).
    3. **A disk budget, not a fixed count.** Merges that no job waits for (a folder at its drain mark too) run in
       parallel up to `limit`, which counts every running merge. `limit` starts at 1. At each
       `MergeEnded` (and each `Look`), it grows by `step` (up to `max`) when the IO full share is under `io-target`
       and no per-call time of the last merge rose (rule 4's rates, by `rise-pct`); it falls by one (never under 1)
       when either rose. Events only: no timer re-reads the pressure.
    4. **Cheapest useful work first.** A folder's cost is the entries of its chain (counted by the release's walk of its
       upper, `LayerState::Closed { entries }`) times its learned seconds per entry: per call kind, the calls per
       entry times the seconds per call, from the folder's last merges (`Folder::rates`, an average that each
       `MergeEnd` writes through `Register::folder_event`, its one writer), plus one commit for each layer of its chain
       (the `sync` kind, `MergeRates::sync_s`). The commit is never a cost per entry: its time follows what the other
       jobs left to write, not the merge's entries (desktop, 2026-12-21: 90 s for 76 entries, 4 s for 5,276). A sync
       that rose still lowers the budget (rule 3). A folder with no rates costs its entries.
       A folder whose closed layers are all not good is dropped at once (`LayersDropped`, no renames), outside the
       budget.
    5. **Housekeeping only when quiet.** A merge with no waiting job starts only while the IO full share is under
       the quiet band's `enter` and the budget has room after the demanded merges; with no pressure file the disk counts
       as quiet. A running housekeeping merge **yields** when a demanded merge takes its slot of the budget or the pressure reaches
       the band's `leave`: the executor's stop flag ends it between two
       entries (`merge_into` checks it), it syncs what it moved, and the folder stays `Changing(Merge)` with no call: a
       **paused merge**. A paused merge keeps every borrower off its folder, so a demand for it resumes it first,
       ahead of other demand of the same priority (it is half done). Else the next quiet look resumes it.
    6. **Durable while quiet** (the reboot rule, below). When the disk is quiet, no merge runs or starts in the step, and
       folders that no job holds keep what no sync covered (`Facts::undurable`), `step` gives `Sync` with the reason
       `undurable`. The executor writes those folders' files on the class `serve-durable` (one call at a time,
       `durable::sync_durable`), then each folder's record takes `Synced`.
       **The bound:** a folder that waited 60 s (`settle::SYNC_WITHIN`, from the first look that saw it,
       or from the end of a sync that was for it and did not cover it) is synced on a busy disk and beside a merge too, alone, the one that waited longest first (`Facts::overdue`, `Sync { folder }`, reason
       `overdue`). One one-shot deadline of the loop starts that look (`Serve::sync_look`), set only while a folder waits. A
       folder whose merge runs has no turn: its end is a change. No start waits for a sync: it has a thread of its own and
       writes the files under no lock. A sync that fails is a file error of the folder (`file-error`, tried again at the
       runner's one deadline, "A look leaves no folder without an event"), and the next folder gets its turn; on this path
       there is no `syncfs`. Before the bound, 145 of 438 merges waited over 60 s, one for almost 3 hours (desktop, 2026-12-22).
       Tests: `a_quiet_disk_with_no_merge_syncs_what_no_sync_covered`,
       `a_folder_that_waited_too_long_is_synced_on_a_busy_disk_and_beside_a_merge`,
       `a_busy_disk_holds_the_sync_of_a_folder_for_a_minute_at_most`, `a_late_sync_that_fails_gives_the_next_folder_its_turn`,
       `a_sync_that_runs_delays_no_start`.

    **A merge of a chain, resumable.** `MergeBegin { id }` names the newest good closed layer; the merge moves its
    chain into the folder from the bottom (`l1` first), and records each layer done (`MergeStep { id }`, under the
    lock: the layer leaves the list, and a layer above it now stands on the folder alone). Closed layers that are not
    in the chain are finished, as the other layers are now. `merge_into` is resumable: an entry is in exactly one place
    after each rename, and a second run moves only what is still in the upper (a set-aside index starts after the
    highest one in `old/`). So a **restart resumes** a `Changing(Merge)` folder from its record (it no longer trashes
    it): the layers left in the chain are merged, then `MergeEnd`. The one sync before each `MergeStep` and before
    `MergeEnd` stays; a crash loses only renames after the last sync, and the resume redoes them. A merge that fails (an
    I/O error, not a yield) is trashed whole, as before.

    **A merge that is owed** (`Finish::Owed`). The register is one file for all the folders of a runner, so an error of it is
    never the fault of one folder. When the register or the partition's lock cannot be read, taken or written, at the begin,
    at a step, at the end or at the drop of bad layers, the folder stays as its record says. The same holds for a rename or a
    commit that says that the disk is full, over its quota or read-only. The next try starts at the layer whose step is not on
    record; it moves only what is still there, and it ends with the same folder as a merge that met no error. `serve` starts
    no merge of an owed folder before its one deadline (`Serve::look_again`), whatever look comes in between
    (`Merges::errors`, in memory only), and the hub sees `file-error`. The tries have no limit in number: each is small (it
    copies no file). A half merged folder stays `Changing(Merge)`, so no job gets it, also after a restart; a folder whose
    begin is not on record is whole and stays `Shared`. `MergeEnd` gives `Settling`: the end and the walk that it owes are one
    record. A merge call that its class refuses waits for a call's end, or for the deadline when no call runs. Tests:
    `sync::outputs::owed_tests`, `a_merge_that_cannot_be_recorded_is_tried_again_at_one_deadline`,
    `a_merge_that_its_class_refused_waits_for_an_event`.

    Tests (red first, one per rule): `settle::tests` (`demand_orders_by_priority_then_dependents_then_count`,
    `the_budget_grows_under_the_target_and_falls_on_a_rise`, `equal_demand_goes_cheapest_first`,
    `a_long_sync_does_not_inflate_the_cost_per_entry`,
    `housekeeping_waits_for_quiet_and_yields_to_demand`, `a_folder_with_no_good_layer_drops_outside_the_budget`,
    `a_demand_for_a_paused_merge_resumes_it_first`, `a_busy_folder_drains_at_its_mark_and_merges`), a
    `sim` run of the desktop mix next to the controller's (`sim::settle_run`), and in sleipnir
    `a_writer_stacks_on_a_closed_layer_instead_of_waiting`, `a_chain_at_the_bound_waits_for_its_merge`,
    `a_yielded_merge_resumes_and_ends_as_one_merge`, `a_restart_resumes_a_merge_from_its_record`.
  - *Restart story* (`guard::restart`; read from the record, never from file presence). An open layer whose `lock` no process
    holds closes as not good; then no layer open and none good: the layers are dropped and the lower stays; one good layer
    closed: the folder stays `Shared` and the scheduler's first look merges it. `Changing(Merge)` stays as it is: the
    folder is a paused merge (no borrower takes it), and the scheduler resumes it from its record (`Folder::merge`, the
    layers left in its chain); the layer folders of the chain's steps done are gone from the record. The layer folders
    the record does not name are removed (`sweep_layers`). The scheduler's budget starts at 1 (`Event::Restart`). A
    restart twice is a restart once.
  - *Known durable* (the reboot rule; the user approved it 2026-12-22). A merge commits its renames, but a job's files
    in a layer, and a folder's own files after a release, are in the page cache until the kernel writes them. After a
    power loss or a reboot a file the record names can be empty or short, and cargo would take it as valid. So a
    folder's record says what of it is **known durable**: written to the disk by a sync that the record saw
    (`Folder::durable`, one field, written only by `transition`).
    - `durable.data`: the folder's own files. `Folder::changes` counts each change of them (a lend, a release, an
      unfinished end, each merge step and end, a prune); each change clears `durable.data`.
    - `durable.layers`: the closed layers whose files are on the disk. A layer that leaves the record leaves it too.
    - `Synced { changes, layers }` is the end of a sync that the host began after it read the record: it marks the
      layers that were closed at that read and are still on record, and `durable.data` only when no change came
      between the read and the end (`changes` is still the same). What closed or changed during the sync is not covered.
      A merge moves files while a sync reads them, so each start of a merge call is a change too (`MergeBegin`, also when
      an interrupted merge goes on), and a sync that it overtook covers nothing of the folder, its layers included. A merge
      that stands still can be covered: the sync writes the folder's own files, where the moved ones are, and its layers.
      Tests: `a_sync_that_a_merge_overtook_covers_nothing_of_the_folder`, `a_merges_begin_uncovers_nothing`,
      `a_sync_of_a_merge_that_stands_still_writes_the_files_it_moved`.
    - A folder is known durable (`Folder::known_durable`) when its own files are covered (or it had no change, or its
      content is `Unknown` and claims nothing) and every closed good layer is covered. An open layer is a job's of this
      boot: no reboot keeps its job.
    - One sync makes folders durable, never one on a merge's path: the settle scheduler's `Sync` (rule 6 and its bound). It
      writes the files of the folders that owe it, and nothing else (`outputs::durable::sync_durable`): the folder's own
      files when a change came since the last sync, and each closed good layer not covered yet, by `fdatasync` (a file
      that is on the disk already costs one open), then one commit of their directories. It is no `syncfs`: that wrote
      the dirty pages of every job that ran, also what the build replaces or drops later (183 of them in one day,
      desktop, 2026-12-22). A lent folder and an open layer are left alone. Only when a file can't be read or flushed by
      itself does one `syncfs` cover that round, with a log line.
      The stop (`Serve::end`) runs none: a restart of the runner without a reboot loses no page of the cache, so what
      no sync covered stays, pending the next quiet-band sync; a sync at the stop held the runner folder for minutes
      while the next `serve` waited (2026-12-22).
    - **After a reboot** (the register's boot id, `Register::boot`, differs from the machine's at the restart pass,
      `guard::restart_on_boot`), a free folder takes the restart too:
      - **A folder whose own files no sync covered goes** (`Folder::lost_to_reboot`: a change came since the last sync, a
        job wrote in it in place, or a merge moved files in from a layer that no sync covered), whatever its content
        says. Its content becomes `Unknown { why: Reboot }`, and the restart sets the folder aside: one rename to
        `trash/<n>` (`guard::set_aside`), so the start waits for no removal; the guard's class removes the files after
        the first look (`guard::empty_aside`). No job takes a folder with that content (`Folder::is_lost`, also when the
        rename cannot be made: each look tries it again). A second power loss in between finds the same record and ends
        the same way.
      - **A closed layer that no sync covered leaves its folder**, with the layers over it. The covered files under it stay
        a build: the folder is a warm source, and only the last build is made again.
      - A folder that is known durable stays as it was. A restart of the runner alone, with the same boot id, drops
        nothing for this rule.
    - The log says it: `the restart: <folder>: <what it dropped>` for each folder that the restart changed
      (`Folder::dropped`: its content with the reason, each layer with the reason), and `<folder> goes (<size>): <why>`
      for one that a reboot lost.
    - A pass record made before the power loss stays: its job read the files from the page cache, which was whole.

    Tests: `a_reboot_drops_the_layers_that_no_sync_covered_and_keeps_the_covered_folder`,
    `a_reboot_loses_each_folder_whose_own_files_no_sync_covered`, `no_job_meets_the_files_that_no_sync_covered_at_a_power_loss`,
    `a_folder_that_a_sync_covered_is_a_source_after_a_power_loss`,
    `a_folder_lost_to_a_power_loss_goes_by_a_rename_whatever_stops_the_restart`, `a_restart_says_what_it_dropped_from_a_folder`,
    `a_quiet_sync_marks_only_what_closed_before_it`, `an_orderly_stop_marks_every_closed_layer`,
    `a_stop_runs_no_sync_and_a_restart_in_the_same_boot_keeps_what_no_sync_covered`.
  - *What ended processes leave.* A process that is killed in a write or in the file system's probe leaves its temporary
    entry in the runner folder: `.eitri-<16 hex>` (`eitri::replace_file`) or `.share-probe-<pid>-<n>` (`sync::share`). Each
    has a lock that its process holds to its end. The restart pass removes those whose lock nobody holds
    (`eitri::sweep_temps`, `share::sweep_probes`) and says how many. Test:
    `a_restart_removes_the_temporary_entries_that_no_process_owns`.
  - A scratch view over a folder is a layer on record that always closes as not good: it blocks a merge while it reads the
    folder and is removed at its end (`release_scratch`).
  - Where the merged view differs from what the job saw: a job that wrote through a hard link into the lower file in
    place (copy-up gives the layer its own inode, so the lower file stays and the layer's wins: the same view); a rename of a
    lower directory (the kernel answers `EXDEV`, no redirect is made, so the tool copies, as on any overlay). Each job sees the
    lower as it was when its layer opened.
- **The file-system matrix** (`tests/fs_matrix.rs`, stage `fsmatrix`). One mounted ext4, xfs and btrfs
  (`test/runners/fs-matrix-setup.sh DIR`) run the same life of a folder: the probe finds each one's clone (xfs and btrfs) and overlay, and
  on each the second stage runs as a layer over the build folder, which the settle after the result merges and walks. The folder with the mounts is the runner's own word: `fs-matrix = "PATH"` under `[features]` of its
  `runner.conf`. The runner then offers the `fs-matrix` feature (a job that asks is placed only on a runner that offers it), and the job gets the folder read-write at `/fs-matrix` with
  `DRGNX_TEST_FS_MATRIX` naming it (`-v PATH:/fs-matrix:rw,z`: the `z` relabel opens every folder, so an ext4 mount
  keeps no root-owned `lost+found`; the setup removes it). A test that does not find its mount fails and names it. No `nextest` profile runs
  this binary (`default-filter` in `default` and `ci`): a plain `cargo test` or the `fsmatrix` stage runs it.
  The unit tests of the merge never depend on a file mode (root ignores it). The test of a real overlay mounts it in
  the temp folder, else in the folder of the test binary, because the kernel refuses an upper folder on an overlay
  (the old check container's `/tmp`).
- **A lease across a restart of `serve`** (`outputs::again`). `lend` writes the attempt's leases to its folder before the
  job starts (`lease.json`: each folder and layer, the mtimes that the job saw, the worktree and the tree). A `serve` that
  starts again takes them up for each attempt that runs (`Ctx::lent_again`), so a pass after the restart closes its layer as
  good, with its source. It takes the `lock` first, then asks the register: the layer must be open there, or the folder
  lent. The restart's pass ran before, and it closed each layer whose job was dead. So a job that ended while no `serve` ran,
  a file that does not read, and a reboot end as before: the layer is not good. Tests: `outputs::again` and
  `a_pass_after_a_serve_restart_keeps_its_output_folder_as_built`.
- **The attempt's fact.** `lend` writes what it did to the attempt's folder (`lend.json`, `outputs::Lend`) and logs it;
  `finish` returns it in the result as `lend`, the hub keeps it on the attempt (`Attempt::lend`, in its row), and `jobs why`
  prints one line for each attempt that named it (`attempt 2 outputs: target o2 (warm; the folder of its stage closest to its source)`, or `target o4 (warm; a new folder, a copy of o2)`):
  `lent` (each folder `oK`, warm or cold, its `pick`, and `distance`: how many files of the job's tree differ from what its
  start was built from; `waited_s` when the job was given back for a folder: the seconds from the first time), `not-pooled`
  (`no-outputs`, `opted-out`, `network`, `keys`) or `private` (`pool-open`, `io`: the pool failed, so the job builds in
  folders of its own, which are gone with it). A cold build always has its reason.
- **Units a pass did not use.** A preset's `trim.prune = { used, key, dirs }` (`forseti::PruneDecl`) lets a pass clean its
  folder: the job writes to the file `used` (in the folder) the keys of every unit its tool used, fresh ones too, one a
  line; at a pass, `Pool::prune_unused` (from `release_pool`) removes every entry under `dirs` whose name holds a match of
  the regular expression `key` that the list does not name, and counts the bytes (`blocks_bytes`). It runs at the job's own
  end and reads no age, size or access time. Nothing goes when the job failed or was cancelled, wrote no list or an empty
  one, or another job still holds the folder; an entry with no key stays; the borrow deletes a list an earlier job left.
  The cargo preset names `used-units`, `-[0-9a-f]{16}` (cargo's unit hash) and `debug/deps`, `debug/build`,
  `debug/.fingerprint`, and holds the script that writes the list (`used-report`, [job packs](../guide/job-packs.md)): a
  stage with `prune = true` runs its own command through it, and a `cargo` in front on PATH reads cargo's own report
  (`--message-format json-render-diagnostics`: `compiler-artifact` and `build-script-executed` lines). The bytes freed
  are `pruned_bytes` on the folder's entry of the `lend` fact, and `jobs why` says them (`freed 412 MiB of units it did
  not use`). A folder that a new stage copied keeps only its own stage's units after its first pass.
- **Evidence (2026-12-19).** A release records the job's tree as the folder's source (`manifest`) only when the job built in
  the folder: `data/` holds an entry besides the used list that the output's prune rule names (`writers::built_here`;
  for a layer, the merged folder). A job that wrote its output elsewhere leaves no record: the folder is as far from every
  tree as can be, so the choice never takes it for a close or built folder, the next borrow is cold, and the `lend` fact
  of the attempt says `built: false` (`jobs why`). The rule names no tool.
- **Ends that are not a pass or a red.** An evicted, cancelled or infra-ended attempt keeps its folder as the job left
  it (`Pool::release_unfinished`): the manifest stays unknown, the folder counts as used by its stage and worktree. Nothing
  resets a folder.
- **The key of a lock output.** The job carries the blob ids of its lock files (`Derived::lock_blobs`, from the tree the hub
  froze; protocol 19), and `sync::outputs::keys_of(spec)` is the one source of the keys that a launch borrows.
- **Stale mtimes.** For an output whose preset says `mtime = true`, each source file whose blob id differs from the
  folder's manifest (or is new) gets mtime now at borrow, so a tool that trusts mtimes never takes old output for
  current. The converse holds too (the probes of 2026-12-15: a seeded folder, run on a checkout that git or a new slot
  instance had written later, built its 92 workspace crates again, because every unchanged source was newer than its
  output): a file whose blob id equals the manifest's gets back the mtime the folder was built against (`Meta::times`: the
  mtime of every source file as the job saw it, recorded at release), whichever checkout wrote the file since. The manifest
  and the times are cleared at borrow and written at release (`finish`, on a pass or a red): a folder a crash left, or one
  whose job ended otherwise, is touched whole at the next borrow. A fresh empty folder touches nothing. A seeded copy takes
  the seed's manifest and times with its files, so a copy of a folder at the job's tree builds nothing again. A lease
  that stacks on a closed layer (a view, or a writer under settle rule 2) sees that layer's output over the folder's
  files, so its basis is the source of that layer, the top of its chain (`Pool::stacked_meta`), never the folder's own
  older source; a layer whose source record is missing gives no basis, and every file gets mtime now (2026-12-22: a
  writer stacked on another tree's layer got the folder's times back and linked that tree's `runstav`).
  The times belong to one job, never to the slot: the slot is shared by the jobs of one tree, whose folders disagree about a
  file (equal to the manifest of one, differing from the other's), so one source cannot have both times, and the job whose
  sync ran first got the other's (F15: a check compiled one tree against another's output). A job whose pooled output has
  `mtime = true` therefore reads its own clone of the slot (`outputs::needs_own_source`; a reflink where the file system has
  them), and its sync sets the times there.
  The directories get the same care (`sync_dirs`, 2026-12-19): a tool that watches a directory (a build script with
  `rerun-if-changed=src`) takes the newest mtime of everything in it, the directory itself included, and a fresh checkout
  writes every directory at checkout time. Without the rule, each borrow of an unchanged tree ran such a script again
  (the ratatoskr and sattr build scripts) and compiled their crates and dependents a second time. After the file pass each
  directory that holds a file of the tree gets the newest mtime of the files below it, so a new or changed file (mtime now)
  moves its directory and every parent to the tree root. A directory that held a file of the manifest which the tree no
  longer has gets mtime now, with its parents. A directory with no tree file is left as it is.
- **Writers of a folder (2026-12-19).** A prune changes a folder only under `hold`, then `seed`
  exclusive: a folder that a layer or a copy reads is left as it is (`prune_unused` takes `seed` too). A layer merge changes
  a folder only when its record has no layer open, under the partition's lock. Nothing trims part
  of a folder (no `folder-cap`, no `drop-order`): the disk guard drops whole idle folders and the quota's shortfall says
  what stays. A prune or a merge that cannot finish, or a merge that replaced a folder of the prune rule, records the
  folder as unknown
  (`Unknown(Interrupted(op))` in its register record): it names no source and its next borrow is cold, so a half-removed
  folder is never warm. The plan never takes a
  cache that has a declared budget while a running or queued job of its role holds a pool folder (`PlanPins::cache_roles`).
- **Writable after the release.** A tool that copies a read-only input (a vendored crate's file) keeps its mode, and the job's
  container has no right to write over such a file, so the next build in the folder would end `Permission denied`. The
  lend changes no mode (a walk of every entry of a large folder before each job was a cost of every job). A released
  folder (no layer) is owed its walk instead: the serve records `settle-begin` (the folder is `Settling`, lent to no job
  and a source that comes soon), and after the job's result is sent and its slot is free, one call on the guard class
  (`Pool::settle_writable`) takes the folder's `hold`, makes its files and folders writable by their owner
  (`make_writable`, no link followed) and records `settle-end`; its content is as it was. The serve's log names the time
  as `outputs-writable`. A restart leaves a settling folder as it is (the hello runs the walk again), because a walk
  changes modes only. The folder of a job that died with its runner had no release, so the restart (`guard::restart`)
  records `settle-begin` for it. A layer that merged brings its files with the modes they have in the layer (one that an earlier runner closed can hold read-only copies), so the merged folder owes the walk too (`Pool::finish_layers` records `settle-begin` after the merge); a dropped layer changed nothing and owes none.
  A job can stack on a closed layer before that merge and its walk, so the release of a good layer makes the layer's own
  files writable first (`Pool::release_layer`): a layer holds only what its job wrote, no link of a file outside it. The
  walk changes files and folders only, never the overlay's record of a removed file.
- **Where results are read.** `LaunchReq::pooled` carries the leased `data/` paths; `prepare` mounts them
  (`output_mounts`). The runner reads the build output from the lease, never from the slot. A `mount` output also gets an
  empty mountpoint in the source.
- **Value.** Each folder is a register item of kind `output` (`output:<partition>/<output>/oK`). The disk engine keeps
  or removes it by its value like any other item (runner disk spec §5.1, §7): a removal takes the partition's lock and
  the folder's `hold` exclusively first, so a folder a job holds never goes. At release (`Pool::release_with`) the
  job's cost (`max(cpu_s, wall_s)` of its `result.json`; none for a disturbed job) is recorded in the register's
  `partitions` as a cold or a warm borrow: what a warm folder saves is the value the plan reads. A new folder starts
  as a reflink copy of a free folder when the file system can clone (see "Borrow"), else empty. The plan keeps the newest folder of each stage in each partition (`best_per_stage`: a
  queued pin, so it goes only at the stop floor); the quota and the budgets take the others first. Each planned folder's
  reason is `Why::Folder`: the kind of reason (the quota) and the rule of the folder order that chose it
  (`forseti::disk::FolderRule`: `empty`, `no-stage`, `not-newest`, from `removal_class`). It is a typed field of the
  `evicted` record and the plan, and the guard logs it.
- **No trim.** The release does not trim a folder (`Pool::trim`, `drop-order` and `folder-cap` are gone, 2026-12-19).
  No age or access time of a file decides; units that a passing job did not use go by the preset's `prune` list.
- **The release is timed (2026-12-19).** The end of an attempt writes the phase row `outputs-release` (the whole release of
  its folders) into the result's `phases`. A layer merge is no part of it (P6 step A): the settle after the result runs it,
  and the serve's log names its time as `outputs-merge`. A layer merge
  changes the mode of the folders it adds to or removes from and nothing else (`ensure_writable`); before, it walked the
  whole pool folder (`make_writable`), which took minutes in a folder of 50 GB.
- **One record per folder (2026-12-19, output-folder review 6.1 to 6.4).** A folder's record is the `folder` field of
  its register entry (`forseti::disk::folder`: phase `Free`, `Lent` or `Changing(op)`, content `Empty`, `Built {source}`
  or `Unknown {why}`, the owner and the trim rule). `Register::folder_event` is the one writer: it applies
  `forseti::disk::folder::transition` under the register's lock. The source of a built folder (the manifest and the
  mtimes) is an immutable file `<runner root>/sources/<sha256>.json`; it is written whole and atomically before the
  transition that names it, in the same lock hold, and `Register::open` removes the files no entry names. The pool reads
  it only through the entry's digest; a missing or unreadable file records `Unknown(SourceLost)`. Lend, release,
  unfinished, prune and merge are events; a release first frees the folder, and a pass then prunes it (a change of a free
  folder: `PruneBegin`, then `PruneEnd` or `PruneFailed`). A folder with no record (the pool before this change was wiped,
  no import) reads as `Unknown(Unrecorded)`. There is no `meta.json` and no `mark_cold`.
  A lent folder is `Held` in the item state too (step 4): the same `Register::folder_event` transition that enters or
  leaves the phase `Lent` holds or releases the item (the holder is the stage), so the plan never names a lent folder
  and `best_per_stage` reads the owner from the entry.
- **The old layout.** `slots-target/<id>` left from before is registered at a guard pass as an idle build dir (last used
  at the epoch) and removed at that pass unless a job holds it. A slot no longer has a build folder.

`runner disk` lists a folder as `pool <output>/oK`.

### The results of builds (`sync::results`)

The folders of [`forseti::results`](forseti.md): what each build made, kept under the build's name. Every attempt with
pooled outputs works on them.

- **On the disk.** A part is `<root>/parts/<job>.<attempt>.<output>/`: `files/` (what the job wrote), `work/` and `work.mnt/`
  (the overlay's work folder and mount point), `lock`, and `closed.json`. The names are short, because a mount option takes
  255 bytes. The record is `results` in `register.json` (version 7), and each part is one item `part:<name>` there.
- **A start** (`Store::start`) is one step under the register's lock: the name is checked, the locks of all parts are taken,
  the record begins and the new folder is made. No removal comes between them, and no start waits. A build (`Want::Build`)
  starts from the closest result of its share that leaves room for one more part; a stage that names no `outputs-share` is
  its own share, so a build never starts from a lint. A job over a result (`Want::Over`) gets the result that
  it names, or `StartError::Refused` with the reason. Its folder has no record and goes after its process ends.
- **The way** follows the file system: an overlay over the parts where it stacks (`Start::mount`), else a clone, else a copy.
  A build copies at most `share-copy-cap`; a job over a result has no limit, because it never starts empty.
- **An end** (`Store::end`) closes the part first (`closed.json`), then writes the source record, then the event. A build that
  passed always leaves a result. A red build leaves one when it wrote something: the next build is warm from it.
- **Nothing writes in a closed part except through a mount.** A flat folder shares its files with the parts it was made from,
  so a write past the mount changes both. `closed.json` keeps a stamp of each path with its kind, mode, time and size. The
  sync and the flat folder compare it; a result with a changed part is lost (`Gone{unreadable}`), and the log names the part.
- **The sync** (`results::sync`) covers the parts that owe one, never the whole file system, and logs its parts, bytes and
  seconds. No job waits for it. A part whose files the runner cannot read (`closed.json` has no stamp) never becomes durable.
- **The flat folder** (`results::flatten`) takes the place of a result's parts when it has `stack-max` of them, all durable. It
  is made of hard links by one thread, follows whiteouts and opaque folders, and leaves out the units that the passed job did
  not use. Its names are on the disk before the record changes. It never copies a file: ext4, xfs and btrfs all link, and where a
  link is refused (a file with the most names that its file system allows) the result stays on its parts.
- **What goes** (`results::sweep`): each part that no record names and no process holds. A held one is returned with its lock
  file, so that the caller waits for the kernel's event. A build on record as running that no process holds is cut first. The
  disk guard asks `results::let_go` before it removes a part: a needed result refuses.
- **A restart** (`results::restart`, first in the guard's restart pass) finds the builds that live by their locks.
  `Start::again` takes the locks of such a build again from the record in the attempt's folder.

**In `serve`** (`serve::results`):

- **An attempt** gets a start for each output, all or none (`Ctx::start_results`). A job with `start_from` runs over the
  result `<job>/<output>` that it names; any other job is a build. The starts go to `starts.json` and their lock files to
  `pool-hold` in the attempt's folder, before the job starts. The fact `lend.json` says what each output started from.
- **A named result that is not here** gives the job back to the hub (`refuse` with `result-gone`), and nothing of the attempt
  stays. A result of other files is `result-of-other-tree`, a fault of the hub. A build that gets no start for a file error
  builds in folders of its own.
- **A stage that may not compile** (`start_from` without `may_build`) runs with `DRGNX_NO_COMPILE=1`. The runner puts the command behind the
  script of its preset (`start_from.fresh_only`) at the launch, so also the command of a units plan; the record keeps the stage's own words. Its preset stops the tool at
  the first unit that is not fresh, and the last line of the log is `drgnx: not fresh: UNIT: REASON`. The red result is then
  `infra: not fresh`, and the hub runs the job one time as a build. The line counts only as the last one, and only for a
  stage that ran with the variable: a job can print it too.
- **The end** (`Ctx::end_results`) comes before `finished`. A stage with `outputs-mode = "scratch"` leaves no result. After it, the settle's end syncs the parts and makes the flat folders
  (class `serve-durable`), then the parts that no result has go (class `serve-guard`).
- **The hub's set** (`results`) goes on record as it comes, one call at a time, and the newest set wins. The disk plan never
  takes a part of a needed result or of a build that runs. **The list for the hub** (`held`) goes after each hello and when it
  changed.

### The disk register (`sync::register`)

The guard removes only what the register holds, never by path pattern. `<root>/register.json` is one entry per item
drgnx made under the runner folder:

```json
{"version": 1, "round": 3, "items": [
  {"item": {"id": "build:<slot id>", "kind": "build-dir", "owner": "drgnx", "machine": "", "bytes": 5368709120,
            "last_used": 1795000000, "created": 1794000000, "name": null, "budget_bytes": null, "trust": "Private"},
   "rel": "slots-target/<slot id>", "measured": 3}]}
```

`item` is `forseti::disk::DiskItem` (times in epoch seconds); `rel` is its path under the runner folder, empty for an
image (it lives in podman's store); `measured` is the `measure` round that last sized it. An artifact's entry also
keeps its content `digest`, and an image artifact's its podman `image` (version 3); a pool folder's entry carries its record (`folder`, version 4); `results` is the record of the builds' results (version 7). Every change takes
`<root>/register.lock` (an `flock`), reads the file again, and writes it whole as a new file renamed over the old one,
so a crash mid-write leaves the old register; a register that does not parse is an error, never an empty one.

- `open(root)`, `add(item, rel)` (a `rel` that is not a plain path under the folder is refused; an item already there
  keeps its creation time, so `add` is also the touch on use), `touch(id, now)`, `remove(id)`, `items()`, `get(id)`.
- `measure(budget)` sizes items, the least recently sized first, until BUDGET has passed on the installed clock
  (`stund::now`): each by its extent map (`eitri::tree_extents`; blocks where the filesystem has none) and never following a link, never `du`.
- `reconcile()` lists the folders under `jobs/`, `artifacts/`, `outputs/`, `slots*/` and `cache/<project>/<trust>/`
  that no entry stands for: each is added as an `unknown` item, reported and kept (only the one-time prune removes
  those), except a folder under `jobs/`: it is a job folder, last used at its mtime (below, "Claims"). Entries whose folder is gone leave the register (`take_gone`). A link is never followed or listed.

### The disk guard (`sync::guard`)

The policy is the register's `forseti::disk::DiskPolicy` (`Register::policy_or_builtin`: the stored one, else the
built-in one for the disk's size and profile; runner-disk spec §3), and the plan is `forseti::disk::plan` (spec §4).
Free space comes from `statvfs` (`guard::df`), never from adding up sizes.

- **`plan_pass(reg, policy, pass, pins)`** is pure over the register: it hands every entry, with its value record, to
  `forseti::disk::plan`, which orders the evictions by step (step 0 the ordered ones, then quota, budgets, total,
  age, keep-newest) and by value inside a step. An active item (`PlanPins::active`), a queued job's item and an
  `unknown` one are never planned.
- **`carry_out(reg, plan, live, df, look, policy, log)`** re-reads `df` before every eviction for the floor and
  stops the space steps once `clean_to` is met. Each removal is a trash then an empty (`trash`, `empty`): the
  register records `Trashed` before the rename, so a crash leaves a trash the next start (`restart`) empties. Before
  each removal the pace (a control loop: `forseti::disk::pace::step`, pure, with a typed reason) decides on the IO full
  share of `serve`'s one look (`look`: the last closed window of the controller's PSI windows; the guard reads no
  pressure file itself). While the share is at or above `pace_io_pct` (20 %) it waits for the next closed window
  (`DiskState::looks`, a channel that `control_link::looked` feeds), with one re-read for each window when no window
  closes (a pressure that falls sends no event), at most `pace_max_s` (60 s). It then re-checks the item and records
  a refusal, never skips it silently: one not in the register, an `unknown` one, one `live` says is in use (a running
  job, the hub's pins), a slot or build dir whose update or target lock a job holds, one whose path runs through a
  link. Every path is opened component by component under the root with `O_NOFOLLOW` (`eitri` has no tree removal;
  the guard's own walk does it with `rustix`), and below it nothing is followed: a link is removed as a link. A slot
  goes with its checkout, git dir and build dir. An image goes with `podman image rm`, never forced; one the register
  doesn't hold (one we didn't pull) is never removed; an image artifact's podman image goes with its folder. Every
  outcome (`Evicted`) goes to `log`.
- **Claims** (runner disk owners design, rule R3; `eitri::claim`). A maker or reader of an item holds a shared `flock` on
  the item's claim path (`guard::claim_path`: a pool folder's `hold`, an import's or export's `claim`, an artifact's own
  folder), and a probe (a non-blocking exclusive lock, let go at once) says live, dead or gone: the kernel ends a lock
  with its process, so "this serve started" never means "the maker is dead". `restart` reads each item by its state and
  its claim: `Making` with no live claim goes to the trash (`MakeFailed`), with a live one it stays; `Held` with a live
  claim stays, else it is released; `Doomed` is `Kept` again; `Trashed` is finished; then the blobs are swept. The
  guard's read (`Register::reconcile`, at the start and at each free-space check: the one writer of what the folder holds
  unregistered) adds a folder under `jobs/` that no item covers as a job folder, last used at its mtime, and replaces an
  `unknown` item of one; the guard removes it by the job folder's keep (the admission records a job folder before it
  makes it, so such a folder is never a live job's; desktop: a copy of the runner root while a serve ran left 9 on
  2026-12-20, and 7 health-check folders of 12-09 to 12-14 stood as `unknown`, which no rule removes). A folder under
  `git/` that no item covers joins in the same way as the mirror `mirror:<name>` (`mirror::register` records each mirror
  it makes), last used at its mtime; a mirror is touched at each job that uses it, and the mirror kind's built-in
  `max-age` (14 days) frees one that no job used since (desktop, 2026-12-22: 53 old fixture mirrors `git/<lang>-<hash>`
  stood as `unknown`). Tests:
  `a_job_folder_the_register_does_not_name_joins_it_at_the_reconcile`,
  `an_unknown_folder_under_jobs_becomes_a_job_folder_at_its_own_time`,
  `a_stray_git_mirror_joins_as_a_mirror_and_goes_by_age`. A
  removal of an item whose claim is live is refused. A folder that holds a part also sweeps the blobs when it goes, and a
  job folder that built an image names it (`Change::Image`, from the iidfile) before it moves, so `drop_image` (the
  `image:<id>` item first, then `podman image rm`) never leaves an image with no owner. `serve` takes an exclusive lock
  `<root>/serve-<hub>.lock` for its life: a second serve of one hub on one runner folder waits for it ("The start of
  `serve`").
- **Slices.** A tree removal and an empty of the trash go in slices of `DiskPolicy.slice_bytes` (256 MiB;
  `eitri::remove_tree_slice` returns `Slice {bytes, done}` and stops after the entry that passes the budget). Between
  two slices `carry_out` runs the IO pace (`pace(look, policy)`), so a large tree does not hold the disk. The
  slices go on through the podman-unshare fallback when a path is not ours to remove. `slice_bytes` is set in `resolve`
  and is not a setting.
- **No PSI.** A machine with no `/proc/pressure/io` cannot pace. `Ctx::disk_policy_for` then adds the notice
  `disk.psi` (`Platform::io_pressure_missing`), and the slices still bound each removal.
- **`carry_out_told(reg, plan, told, …)`** is what `serve` runs (artifact placement spec §7.2): before the first
  removal the hub hears the plan's artifact items and why in one `evicting` frame, and at each removal the pins the
  hub added since the plan (`pins.json`, read again) refuse it, so an artifact a job entered for meanwhile stays. A
  queued pin the plan itself took at the stop floor still goes. Every item that `evicting` announced gets an answer in the
  `evicted` frame: a pass that skips an item (its step's floor, or the quota, was met before it) answers it as kept
  (`not needed: the floor was met`). The hub's copy of an announced item stays `evicting` until that answer (or the
  next hello's inventory), and the jobs held for it wait; an unanswered item was a hold that never ended (F12).

`pull(reg, reference, allow, owner)` pulls only `<repository>@sha256:<digest>` whose digest (or the index digest that
lists it) is on the project's image allow-list, the hub's own list of digests (`check_pull`, deciding with
`forseti::image_allowed`, as the hub does before it places), and registers it as ours (`image:<id>`, named by its repository). Jobs run
`--pull=never`.

## The protocol

`crates/hub/hofr`. The hub and a runner talk over the hub's SSH sessions to the runner: the control channel (`sleipnir serve`'s stdin
and stdout) carries every job's frames, its logs and its keys; the bulk channels carry `blob` and `bundle` frames in
the same format. A test (`hofr`'s `shape`) keeps the wire's shape and the number together: it hashes the names and types of
each frame as the wire writes them, and a change of a shape without a new `PROTO_VERSION` and a new row of its table fails. The health canary
also proves the bundle: a runner that runs from a bundle without `drgnx-key`, `drgnx-njosn` or `drgnx-view` refuses the canary with
the file's name, and the health check fails with that text. `PROTO_VERSION` is checked at `hello`: a runner of another version answers with its own, and the
hub copies its bundle before it sends work. Version 6: `pins` carries `user` (the user's pins, which the runner's plan
keeps over the owner's quota; a queued job's need is `pinned` only) and the `probe-result`'s facts carry `net`.
Version 9: the attempts a runner lists in `hello-ok` carry `frozen` (`FrozenInfo`: who paused it or the load numbers of the ladder's
freeze, and the seconds of the time box left), read from the marks in the attempt's folder.
Version 11: `hello-ok` carries `ceiling_mib`, the machine's one ceiling for a job (`forseti::ceiling::machine`, computed by
`serve` from `MemTotal`, the floor, the role and the settings, and kept as it is by the hub).
Version 12: `froze` and a listed attempt's `frozen` carry the controller's figures (`need_mib`, the `signal` over its
target and its `pct`, `since_ms`) in place of the ladder's load numbers; the new frame `thawed` (runner to hub) says the
controller let a frozen job go on, with `frozen_ms`, the time it was frozen.
Version 15: the frames `fetch` and `draining` are gone (neither had both ends); `rules` has no `max_job_mib` (the
machine's `max-job-mib` key is the one store); the `machine` frame's sizing has no `probes` and no `heavy_share_pct`.
Version 16: the new frame `outputs-free` (runner to hub, `folders`): a settle of the output pool ended, and the hub gives
back the jobs it held off the runner for an output folder.
Version 17: the `disk-policy` frame's kind rules carry `idle_s`, the age at which the runner's report reads an item of
that kind as evictable (none: the kind never ages). A policy without it reads as none.
Version 27: the new frame `priority` (hub to runner, `r` and `priority`): a running attempt counts with another priority
from now on. The `state` frame says which jobs may start beside a paused one (`above`) and how much of a job a pause can
move to swap (`pause_swap_mib`); an estimate carries `mem_usual_mib`; the `machine` frame's targets carry `disk_freeze`.

**The host's network facts** (`hofr::net`, `linux::netfacts`; runner networking design §4.3). `probe-result`'s `Facts`
has `net`: one `NetFact` per interface that is no loopback: its name, kind (`ethernet`, `wireguard`, `tun`, `bridge`,
`other`, from the link type, `DEVTYPE` in `uevent` and the `bridge` and `tun_flags` entries of `/sys/class/net/IFACE`),
its addresses with prefix lengths, MTU, whether it is up, and a hint of the overlay tool its name suggests (`tailscale0`,
`wt0`, `nebula1`, `zt…`; a guess that changes no behaviour). The reader runs no program: `getifaddrs` and the kernel's
files. The hub gives each address its class. The facts are read at each probe and again at each change of the host's
network: `serve` starts `linux::netwatch` (a netlink route socket on the link, address and route groups, one thread that
waits in `poll`, a burst of messages one call; stopped by an eventfd) at the first hello, and the thread sends
`net-changed` with the new facts as a frame a thread made (`Event::Telemetry`). No interval.

**The wire** (`FrameReader`, `FrameWriter`). One JSON line per frame, tagged by `t`. A frame with bytes (`log`,
`returned`, `blob`, `bundle`) adds `"len": N` to its line, and the bytes follow the line as one chunk: a 4-byte big-endian length,
then the bytes, at most 1 MiB (`MAX_CHUNK`). A writer refuses a bigger chunk before it sends anything, and a reader
refuses one before it reads it. Any frame may carry a chunk, so a side skips the bytes of a frame it doesn't know and
stays in step. A line is at most 16 MiB (`MAX_LINE`, a `finished` frame's `result.json`). An error ends the channel.

**Version 11 (unreleased)** replaces `ready` and `room` with `state` and the offer's `sizing` with `est` (the key's estimate,
`forseti::estimate::KeyEstimate`).

**Changes between versions.** Fields a side doesn't know are ignored, fields a side misses take their defaults, and a
`t` it doesn't know reads as `Frame::Unknown`. A `refuse` frame's structured reason that this side can't read is
`None`; its `why` text still arrives. So a new hub talks to the runner it just updated while the old bundle's
attempts run to their end. The reasons a `refuse` carries are `forseti`'s `WaitReason` in its serde names (`"Busy"`,
`"Threads"`, `{"NoRoom":{…}}`): `Busy` is a full admission (an offer the runner has no place to answer). The wire names
are pinned by `forseti::model::tests::the_wait_reasons_a_runner_refuses_with_keep_their_wire_names` and the `refuse`
entries of the round-trip list (`hofr`'s `tests`). The hub's JSON-RPC shows a job's reason as text only, never this value,
so no conformance case reaches it.

**Every job frame carries a `JobRef`**: job, attempt and nonce. The nonce is 16 random bytes the hub makes when it
places the attempt, written as 32 hex digits; `Debug` shows only the first 8. A job frame without its whole `JobRef`
does not parse.

| Frame | Direction | Fields |
|---|---|---|
| `hello` / `hello-ok` | hub → runner / back | the version, the hub id; the bundle version, the runner id, the boot id, linger, the attempts in the runner's folder (`{r, state, log_offset}`, state `running`, `finished` or `lost`), what the contract finds missing (re-probed at every hello) |
| `starting` | runner → hub | `step`, in words: where the start of its `serve` is, before the `hello-ok` ("The start of `serve`"). The hub logs the first one and names the last one when it stops waiting for the `hello-ok` |
| `named` | hub → runner | after each `hello-ok`: the attempts the hub holds on this runner, whole references (the nonce included). A launched attempt of the runner that the list does not name is held for its grace (its time box, at least 60 s: the record's phase `Held { until }`) and then reaped (its unit stopped, its record closed as `HubDropped`); one the list names is taken back from a hold. A kept result (record `Kept`: it is no longer in `serve`'s memory) that the list does not name is closed as `HubDropped` in its folder, and the cleanup takes the folder; one the list names waits for its `done`. A list never touches an attempt that has not launched. The hub sends no `done` or `cancel` for an attempt it does not hold: it may only have lost its record. A hold is in the attempt's record (`attempt.json`, below), so a restart of `serve` keeps it with its deadline |
| `logged` | hub → runner | `{r, upto}`: the hub's copy of the attempt's log now ends at `upto` (the runner's offsets). The ack of the log's flow control: the runner sends an attempt's log only while the bytes sent past the last ack are under 4 MiB (`outbox::CREDIT_WINDOW`), and an `attach` (at the length of the hub's own copy) sets sent and acked to that length, so a restarted hub or `serve` starts with a whole window. The outbox queues events in order and keeps only the newest `ready`, and one `ping` stamped when it is written (`outbox::Slots`) |
| `probe` / `probe-result` | hub → runner / back | the facts (`linux::probe::Facts`; `key_facts` are the machine facts a traced stage may name, empty where none are read), what is missing, why container caps don't hold (`check_limits`), the features, the memory available now |
| `state` | runner → hub | the controller's word, on change only (protocol 11; replaces `ready` and `room`): `version` (the runner's start epoch, then a counter that only grows, restarts included; the epoch is kept in `<root>/state-epoch`), `frame` (`forseti::control::StateFrame`: the state with its typed reason, `free_for_jobs_mib`, mode, role, ceiling, the need of our jobs and the terms of the free memory: `avail`, `floor`, `reserve`, `owed`), `running` (the attempts started), `slots`, `images`, `on_battery` and `disk`. A look that changes none of it sends nothing |
| `pull` | runner → hub | the controller is in `fill` and asks for a job (protocol 11; replaces `offer`'s start): the `version` of its last state and its `free_for_jobs_mib`. It stands until a `job` answers it or a state that is not `fill` ends it (both sides end it at the same frames). When the answer of a job is out (`admit` or `refuse`) and the controller is still in `fill`, the runner pulls again |
| `job` / `no-job` / `job-waiting` | hub → runner | `job` answers a pull: the spec, its priority, the frozen input key, the expected time, the estimate of the key and the head (when it is for this runner to drain for); `no-job` carries the head only (`drain_here` on the one runner chosen after `head-wait`, none otherwise); `job-waiting` says `yes` when a queued job could run here, with `head` (`prio`, `need_mib`: the first waiting job of the highest priority that could run here; absent when none waits), on change and after each `hello-ok` |
| `priority` | hub → runner | the priority that a running attempt counts with from now on (protocol 27): sent when the effective priority of the job changes, and once for each open attempt on a new link |
| `admit` / `refuse` | runner → hub | the grant of the job that was admitted (its folder and record exist); why not (text, and `forseti`'s `WaitReason`): the checks that no pull can know (output folders, slot family, the lock, the disk). The controller never refuses a `job` |
| `rules` | hub → runner | the user's live switches of the runner: `battery_ok` (false: the user's battery pause; every runner takes it) and `heavy_until` (the end of the laptop-only mode, which only a light runner, `Config.light`, takes; the per-job ceiling is no switch: `serve` reads the machine's `max-job-mib` key from the `machine` frame); sent after `hello-ok` and at every change, from the next admission on |
| `sync-have` / `sync-need` / `blob` / `bundle` / `origin-fetch` | both | the repository's mirror id, the commit, tree and overlay manifest (paths as raw bytes); the missing blobs and commit, and the mirror's ref tips; a blob's chunk at its offset of its total; a bundle chunk at its offset, each with the bundle's hash; a fetch from the project's origin (with `cred`: through the key of that name, sent before it) |
| `start` / `started` | hub → runner / back | the image, plain variables, the allowed hosts, the pinned names (`pins`, `[[name, address]]`, none from an older hub), the row parser; the unit |
| `units-ask` / `units` / `units-plan` | hub → runner / back / hub → runner | a stage that keeps pass records per unit: before `start` the hub sends the stage's units command (empty: nothing to list); at the start of the job the runner runs it in the job's container and answers its output as `NAME DIR DEP…` lines (or an `err`); the hub keys the units, asks its records, and answers the command to run in its place, `skip` (every unit has a record: nothing runs, the attempt passes without its row expectations), or none (run the job as it is). A runner that does not know `units-ask` runs the job whole |
| `log` | runner → hub | the offset, `at_ms` (the runner's clock when it first read the bytes: a chunk sent again after a redial keeps the time of its first read, `outbox::Stamps`; 0 from an older runner, which the hub reads as its own clock), then the bytes, read from the attempt's log file, never from a pipe |
| `returned` | runner → hub | what the attempt gives back (`what`: `patch` or `outputs`), a chunk at its offset of its total, with the whole's sha256; the first chunk lists what was left out (`left`, `[[path, why]]`); `kept`: over its limit, no bytes, it stays on the runner |
| `row` | runner → hub | a test row's name and verdict |
| `key` | hub → runner | a key's name and value (below) |
| `key-use` | runner → hub | the key a job asked for, and when |
| `finished` | runner → hub | the attempt's `result.json`: the only source of a verdict |
| `cancel`, `attach`, `done` | hub → runner | stop the attempt; after a reconnect, stream its log from the hub's offset and its end; the hub has the result, so the attempt's folder may go |
| `preempting`, `idle` | runner → hub | when; since when (a cloud machine's watchdog said it is idle: the hub's idle stop reads it, runner backends design 3.4) |
| `ceiling` | runner → hub | `mib`: the machine's ceiling changed after the `hello-ok` (a new `machine` frame); the hub takes it as the runner's ceiling |
| `outputs-free` | runner → hub | `folders`: the names of pool folders that refusals named and that a job can use now, or that are gone; the hub gives back the jobs whose `merge-waiting` names one of them. No name: the attempt's end that a job refused `output-busy` waits for came before the refusal, and the hub gives back the jobs refused so |
| `demand` | hub → runner | `folders`: per pool folder that a held job's `merge-waiting` names, `{folder, priority, dependents, waiting}` (the highest effective priority of the jobs that wait for its merge, the most dependents of one of them, how many wait); the settle scheduler's demand, on change (protocol 21; an empty one only after one that was not) |
| `settle` | runner → hub | `folders`: the settle scheduler's view, whole: per pool folder that is open or demanded, `{folder, action, reason, words}` (its last decision, `wait` with the budget's reason when none; `wait` with `file-error` for a folder whose act met a file error in the last look); sent on change and after each `hello-ok`; the hub replaces its copy with each frame and drops it with the link (protocol 21) |
| `disk` | runner → hub | `forseti::disk::DiskReport`: free and total bytes, what drgnx keeps, the owner's quota, btrfs's unallocated bytes, the use per kind, the items changed since the last report and the ids gone; after `hello-ok` (all items) and after every guard pass |
| `pins` | hub → runner | `forseti::disk::Pins`: what is in use (active) and what queued jobs and the user keep (pinned); sent at every change (hello, a report, a commit, a job that enters the queue or ends); the runner keeps the last in `pins.json` and plans with it while no hub speaks to it |
| `evict` / `evicted` | hub → runner / back | the user's `runner reclaim` order (the hub sends none after a report): its number, the item ids, why; each outcome (`Evicted`), with the order's number, or none for the runner's own pass |
| `telemetry-watch` / `telemetry-unwatch` | hub → runner | a viewer's stream: its id, the level (`runner`, `slot`, `reservation`, `job`), the ids (none: all) and the rate asked, ms; the viewer under an id is gone |
| `telemetry` | runner → hub | a batch for stream ID: the rate the runner settled on, the samples (`{at_ms, level, id, values}`) and the markers (`{at_ms, id, kind, detail}`) since the last batch, batched per 16 ms |
| `telemetry-range` / `telemetry-ranged` | hub → runner / back | the stored history of a level between two epoch-ms times in `step_ms` points (0: as stored); the series (`{level, id, metric, points[{t, min, max, mean, last}]}`) and the markers |
| `ping` / `pong` | both | every 10 s: `ping` has the sender's clock (`at`, s; `ms`, ms), `pong` echoes both and adds the answerer's `now_ms`, from which the hub reads the runner's clock; `slow` names its oldest call in flight; `watch` says why it has no file watches (absent: it has them) |
| `bye` | both | a clean end: an EOF without it is `link-lost` |

**A key's value** (`KeyValue`, a `secrecy::SecretString`) has no `Clone`, and its `Debug` shows `<redacted>`.
`Frame::loggable()`, the only form of a frame a log line takes, is `None` for a `key` frame. The value serializes only
while the codec writes a frame (a thread-local flag the writer sets); anywhere else serde fails on it, so it can't
reach a log or a file by way of `serde_json`. The writer's and the reader's line buffers are zeroed after a key frame,
and the value is zeroed when the frame drops.

### The runner's own variables

The runner itself sets some variables of an attempt. They are one typed list, `ownvar::OwnVar`, in `LaunchReq.env`:
- `Island`: `DRGNX_PERF_ISLAND`, the CPUs of the timing island, for a timing job on a runner that has one. The
  placeholder `{island}` has the same value; on a runner with no island the placeholder is refused by name.
- `ViewHook`: the preset's `view-hook` variable. `ownvar::carried` refuses it, because output keys are off until after v1.

`podman::argv` writes the list after the job's own variables, and a host stage gets it in its environment. The variables of
the pack are in the job's spec, and there a name that starts with `DRGNX_` is refused. The hub cannot add a name: an
attempt whose `start` frame has an `env` ends as `infra: setup`, and its log has the name but not the value. The fake
platform asks `ownvar::carried` too, so a unit test finds what the real platform refuses.

**The image of a start.** `JobSpec::image_digest` is the one rule for the image that a job's key names; the hub picks the
image of the `start` by it (`Placement::image_of`), and `launch::other_image` refuses a `start` in another one
(`infra: setup`, before the listing and the launch, on each platform). It gives none for a job whose image is an artifact
(the ID and the label decide), for a host stage, for an image build and for a job with no toolchain. Before it makes a
container, `LinuxPlatform` asks `podman image exists` for such an image (`image_here`): the containers run `--pull=never`,
and podman's own failure would read as the job's.

### The units round trip

**A listing that fails.** `serve::listing` reads how the units command ended. Its own exit code, or a list that names no
unit, ends the attempt red: `listing failed: WHY` and the end of its error output are the tail of the attempt's step.
Exit 125 (podman could not start the container), a signal, or a failure in an empty source folder ends it as
`infra: setup`; a units command that the runner cannot expand (an unknown placeholder) is the pack's fault, `infra: pack`,
as it is for the job's own command. The job's command does not run in these cases, and the runner sends no `units`.

The three `units` frames, for a stage that keeps pass records per unit, have two phases when the stage has output keys
(`keys = "output"`, protocol 19; the guide is `docs/guide/job-packs.md`, "Output keys"):

1. **Listed.** `units-ask` carries `argv` (the units command) and `output` (an `OutputSpec`: the stage's `build` argv, the
   preset's `executables` command, the folder `lists` that this command writes for the run step, the name of the
   environment variable that puts the view program in front of each test process, and the arguments of a test listing).
   The runner answers `units` with `phase: listed` and the text, as before. The hub keys every unit by its tree (the tree
   key) and answers `units-plan`: `skip` when every unit has a record, `then: build` when one has none, or nothing with
   the reason `why` (the stage has no key here).
2. **Built.** On `then: build` the runner runs the `build` argv as the first phase of the attempt, runs the `executables`
   command, hashes each listed file and answers `units` again with `phase: built`, `programs` (a `ProgramDigest` each:
   unit, kind, path relative to its output folder and sha256) and `no_key` (a typed reason for each unit that has no
   key). The hub keys every unit by its programs (the output key) and answers `units-plan` with the command to run and
   `views` (the resolved `forseti::unitkey::UnitView` of each unit that runs, which the runner binds as they are), or
   `skip`. A filtered run gets the view of every unit and no command: it runs the job's own command, which has the
   filter, and records nothing.

**An output-keyed stage builds and lists before every run.** The run step starts the programs that the `executables`
command listed, so a run with no build phase would start the programs of an earlier job of the same folder. The runner
removes the `lists` folder first (a removal that fails ends the job as infra, and nothing runs), then runs the build and
the listing. This holds also when the job has no key: the plan says `why`, no plan came, or the runner makes no views. The job then runs whole, with no view, and records nothing. The reason is a line of the
job's log, of the hub's log and of `jobs why`. A plan that does not come in time has its own line (`no plan from the hub
in N s`). The result says with `views` that the attempt had a view table: a plan that came after the deadline gives no
record, because the tests of that attempt had no view.

The runner keeps one state for each waiting attempt (`serve::phase::Phase`, one `transition`, no I/O in it): `ParkedListed`
(waits for the plan after the listing), `Building` (the build runs on the attempt's class), `Hashing` (the container lists
and hashes the programs: the folders are overlay layers, so the container's merged view is the source) and `ParkedBuilt`
(waits for the plan after the digests). The events are the plan, the build's end, the hashes, the deadline and the stop;
each state has a reason (`reason()`), and every state ends at a pass, a red, a run or a cancel. The states are in memory:
a restarted runner has none, and the hub's attempt ends as for any lost attempt. A stage with no output keys has
no build phase: a plan with `then: build` runs its job whole. The build and the listing are inside the job's time limit;
past it the attempt ends as a timeout. A red build ends the attempt red
(its log is the attempt's log, appended at the build's end) and sends no second `units`. A cancelled build is not killed:
it runs to its end and its answer finds no state.

A frame of an older protocol has none of the new fields: `output` is `None`, `phase` is `listed`, `programs`, `no_key`
and `views` are empty and `then` is `None`, so an older runner or hub keeps the declared keys. A probe's facts carry
`view` (the runner can make a per-unit view) and `view_digest` (the sha256 of its `drgnx-view` program); a runner with
`view = false` gets the tree key only.

### The view (`view`, `drgnx-view`)

The view is a mount namespace for each test process of an output-keyed stage: it shows the process's unit only the
entries that the unit's key holds (design `docs/specs/drgnx/2026-12-21-unit-keys-design.md`, section 6). The runner
mounts the static binary `drgnx-view` (a binary of sleipnir, code in `sleipnir::view`, `view::sys` is its syscall seam)
at `/run/drgnx/view` and the table at `/run/drgnx/view.d`, and sets the preset's `view-hook` variable (for cargo:
`CARGO_TARGET_*_RUNNER`) to the binary, so each test starts as `drgnx-view EXE ARGS…`.

- **The table** has one file for each unit executable, named by the sha256 of the executable's path (`entry_name`). It
  holds the executable's sha256 and the `UnitView` that the hub resolved (the runner copies it, it computes no entry).
  `mounts.json` (`MountClasses`) says which mount points of the container are the tree (`/work`), the output folder
  (`/outputs`), the git folders, the covered cache and runner mounts, and the scratch folders.
- **The steps** (`enter`): the wrapper reads its file, hashes the executable and compares (a mismatch ends with code 1 and
  `drgnx view: EXE is not the program that was hashed`; no file: `... is no listed unit executable`). It then records
  its capability sets, uid, gid and working folder; `unshare(CLONE_NEWUSER | CLONE_NEWNS)`; writes `deny` to
  `setgroups`, then the identity `uid_map` and `gid_map`; makes the mounts private; replaces the tree and the output
  folder each by a new tmpfs that holds only the unit's entries, as read-only mounts; covers the git folders (unless
  `git = true`) and the cache and runner mounts with an empty read-only tmpfs; gives `/tmp` and `/dev/shm` a new tmpfs;
  does `chdir` to the recorded folder again (without this, `..` from the old working folder reaches the full tree);
  marks every descriptor above 2 close-on-exec; sets the capability sets back; writes the line
  `drgnx view: unit U sees only: PATHS (…)` to stderr; and `exec`s the program through the descriptor that it hashed
  (`execveat` with `AT_EMPTY_PATH`, so the program cannot change between the check and the exec). A failed step ends with
  `drgnx view: cannot make the view of UNIT: STEP: ERRNO` and code 1 (the line is for people).
- **The failure record**: the same failure is also a record for the runner. The runner mounts the attempt's folder
  `view-failures` writable at `/run/drgnx/view.f` (`DRGNX_VIEW_FAILURES` names another, for a test); the wrapper makes
  one file there for each unit, named by the sha256 of the unit's name, with one JSON line `{unit, step, error}` (the
  first failure of a unit stays, so the folder holds at most one small file for each unit). At the attempt's end
  `Pump::finished` reads the folder (at most 1000 files of 4 KiB; a file that is no record is left out) and puts them
  in the result as `view_failures`; the hub keeps no pass of those units (`unitcache::view_failures`) and says so in
  the stage's warning. No log text is parsed.
- **The hash is made once for each attempt**: the first enter of a program hashes it and leaves a record in the
  attempt's folder `view-seen` (mounted writable at `/run/drgnx/view.s`; `DRGNX_VIEW_SEEN` names another, for a test): one
  file for each program, named as its table entry, with the sha256 and the stat of the file as the wrapper read it
  from the descriptor before the hash (device, inode, size, mtime, ctime; `FileStat`). Each later enter reads the record
  and, when the sha256 is the table's and the stat is the same in every field, does not hash. A difference in any
  field hashes again: a write changes the mtime and the ctime, and a restored mtime (`touch -d`) still gives the file a
  new ctime. A program that is not the hashed one ends with code 1 and leaves a failure record of its unit (step
  `program`), so the hub keeps no pass for it and `jobs why` names it. Each hash that matches replaces the record
  atomically (`Sys::replace`: a temporary file, then a rename), so a program with a new stat and the same sha256 is
  hashed once and trusted after that; a runner with no `view.s` folder hashes at each enter. Written
  limit: a write through a shared mapping does not change the ctime.
- **The mounts** use the kernel's detached mounts: `open_tree` clones a folder, `mount_setattr` sets read-only on the
  clone only (the locked flags of the container's mounts stay as they are), `move_mount` puts it in its place. No folder
  for staging is needed. An entry that is not in the tree shows nothing; an entry inside another entry is shown with it.
- **A listing** (an argument in the preset's `view-skip-args`, for cargo `--list`) runs the checked program in the full
  mount namespace: it names the tests and gives no result.
- **The probe**: `drgnx-view --probe` ends 0 when the host lets the process make these namespaces. A runner's facts
  carry the answer (`view`) and the sha256 of the binary (`view_digest`, `view::host_probe`, run next to the runner's own
  program). A runner that answers false gets the tree key only (design M5).
- **Written risks** (design 6.6 and 6.8): the test is one user namespace deeper (`setgroups` gives `EPERM`; files of
  other host uids show as `nobody`); a program must be an ELF binary (`execveat` of a script on a close-on-exec
  descriptor fails); the container's pid namespace is shared (`/proc/<pid>/root` reaches the full tree); the loopback is
  shared. The programs are hashed at each start; `view::bench::enter_cost` (a row of `tests/view.rs`) measures the
  time of one enter and the hash rate, and computes the wrapper's share of a stage against the 3 % budget of design 6.7.

## serve

```
sleipnir serve --root DIR --prefix P --hub-id H [--watchdog DIR]
               [--allow-own-account] [--allow-admin] [--io-pct N] [--island CPUS]
```

The runner's end of the hub's control channel. On a cloud machine `--watchdog DIR` names the watchdog's folder ("The
watchdog"). `--allow-own-account` and `--allow-admin` are what the user allowed at `runner add` (kept in the runner's
record): the Mac contract reads them; Linux takes an administrator's login without them. The role and the reserve
are no flags (`--profile`, `--reserve-mib` and `--reserve-threads` are refused): the hub sends a `machine` frame
(`role`, and the machine's `jobs.sizing` keys as `sizing`) before each `hello` and at each change (`runner set`, and
every change of the settings: the hub's `apply_settings` tells the queue, `Queue::sizing_changed`, which sends the frame
on every linked session; an equal frame after the hello changes nothing), and `serve` applies it at once (`forseti::Limits::with_reserve`; a shared machine reads `reserve-mib`, `reserve-threads` and
`away-reserve-mib`, a dedicated one `dedicated-reserve-mib` and `dedicated-reserve-threads`; a memory reserve between 1
and 1023 is refused). Until one arrives `serve` is `shared` with the default keys. When the machine's ceiling changes
after the `hello-ok`, `serve` writes the pool's `memory.max` once and sends a `ceiling` frame; the hub takes its `mib`
as the runner's ceiling at once (the `oom` rule reads it), as it takes the `hello-ok`'s `ceiling_mib`. The runner's own `runner.conf` has `[retry] end_tries = N` (5): how many times an
attempt's end may fail before the runner gives the attempt up (`Platform::end_tries`). `--io-pct N` (1 to 100; `runner add|profile --io-pct`, kept in the runner's record) is the IO gate's limit:
no job starts while the machine's IO `full avg10` is above it (`forseti::Limits::with_io_pct`; none keeps the profile's;
`serve` refuses to start on a value outside 1 to 100). `--island CPUS` is the timing island (design §5.6): `serve` refuses to start unless it is whole L3 groups
(`slices::island_whole_l3` over `/sys/devices/system/cpu/cpu*/cache/index3/shared_cpu_list`) of the CPUs it may use,
with CPUs left for work. A timing job (`Lane::Timing{pinned: Some(_)}`) is admitted while no other holds the island
(`IslandBusy`; admission reads `MachineState.island`). Before it starts, `slices::island_on` starts
`<prefix>-timing.slice` on the island (an isolated partition where the kernel takes it, else root, else a plain member
with `AllowedCPUs` only, said once) and moves `<prefix>-work.slice` to the rest; the job's own slice is
`<prefix>-timing-<id>.slice`, and its environment has `DRGNX_PERF_ISLAND`, which the perf harness checks against its
`Cpus_allowed_list` before it measures. When no timing job holds the island (its end, a kill, a restart: `serve` sets it
at every start) the work slice gets every CPU back. It lives on stdin and stdout and exits at their end, at `bye`, or
after 45 s without a frame (the hub pings every 10 s, and so does `serve`). Nothing is installed or enabled: between
connections the runner has its folder and, with linger, the attempts still running in their own units. It is blocking
and threaded (`serve::frame_loop`): one thread reads frames, the main loop handles them and ticks after each event or at the nearest deadline no event can replace (`Serve::next_wait`: the ping, the link-lost bound, a held attempt's grace, a parked units plan; an idle runner wakes only for the ping), and one
writer thread (`serve::outbox`) writes the loop's frames from a bounded queue (1024 frames, a start value). The loop never
waits on the link: a full queue ends the link at once, and the attempts run on in their units. A frame for an attempt
that a blocking call holds waits for that call ("one call at a time per attempt", `serve::calls`); a `cancel` of an
attempt that has not started does not wait for the calls that bring its inputs, so a fetch that does not come back
cannot keep a stopped job. The fault names what
filled the queue (frames by kind) and whether the writer was inside a write; it does not claim that the hub did not read
(proof run 10j2: the hub's reader was current, and the logs of five builds filled the queue). The log pump is the one
producer of many frames, so it keeps to a mark: while more than half the queue is held (`Backlog::above_mark`) it makes
no pass, and the writer tells the loop (`Event::Drained`) when the queue is back at the mark. The attempts stay `dirty`
meanwhile, so the next pass sends all that grew in one chunk for each, never one frame for each change. The result rows
of an attempt's end (a nextest stage ends with about 10,000) keep to the same mark: they wait in `Serve::ending`,
`ending_step` sends them while the queue is under the mark, and `finished` follows the last row (proof run ipf7: all rows
in one loop turn filled the queue and ended the link). The `hello-ok` inventory lists no attempt whose record is closed
with the hub (it took the result, or named no such attempt): the hub forgot the job, and the runner's cleanup removes the
folder. A record closed by a swept start or a lost link is still listed (as lost). No async runtime. The platform is `Send + Sync` (its shared state behind a lock, each call's inputs owned), so a call can
run on a worker thread. `serve` keeps its own log, `<root>/log/serve-<day>.jsonl` (the newest 7), with every line it
says; its stderr (the hub's ssh session) gets only warnings, through the log's own worker. Each `ready` says when the
machine was read for it (`sampled_ms`, the runner's clock); the hub keeps it on its own clock (less the skew), and
`runner list` shows the age of a `ready` older than 2 s. (Since protocol 11 a `state` frame has no read time: the hub's
arrival time stands for it.)

### The start of `serve` (`serve::starting`)

One `serve` of a hub works on a runner folder: it holds the exclusive lock `<root>/serve-<hub>.lock` for its life, and the
kernel ends the lock with the process. The link's reader runs from the first moment, so a start sees its link's end.

- **The lock is waited for.** A new `serve` that finds the lock held waits for the first of three events: the lock (a
  blocking `flock` on a thread of its own, `eitri::claim::hold`), the end of its own input, and a one-shot deadline of
  30 s (`LOCK_WAIT`). At the deadline it is refused (`unavailable`: "another serve of hub H holds the runner folder").
  The holder is the one writer of `<root>/serve-<hub>.json` (its process and `starting`, `serving` or `ending`), which
  means something only while the lock is held: the wait's log line and the refusal name both.
- **Two that wait.** The kernel does not say which one gets the lock. One that gets it looks at its link before anything
  else, and lets it go when its input has ended.
- **A start whose link ended stops** at its next step: between two folders or items of the register's restart pass, two
  sweeps, two images. One step is not cut. What it leaves is what a crash there leaves, and the next start goes on. A
  pass that stopped does not write the machine's boot id (`guard::restart_while`), so the next pass sees the same reboot
  for the folders that are left.
- **The hub hears each step** as a `starting` frame before the `hello-ok`, so a long start is no silent link. The frame
  has the level lane of the link's writer: only the last one counts.
- **The log** has the length of the start and its longest step; at the end of a `serve`, why it ended and how long after
  the link's last word. A frame counts for the link from the moment its reader has it (`Serve::last_heard`), so a loop that stood
  still does not say "no frame" with one in its queue.

### The controller in serve (`serve::control_link`)

`serve` keeps one `forseti::control::Ctl` (the allocator design, `docs/develop/forseti.md`) and runs the pure
`forseti::control::step` for each event: it builds the `Facts` from one look at the machine (`Serve::facts`), commits the new
state and does the actions. The look is the machine read of `ready` (`Serve::looked`). The first look is the base of the
pressure windows (`Windows`): a pressure is the growth of a PSI `total` counter over a window of at least 2 s, so a read
inside a window closes none. A window or a read that closes none is the event; a change of mode is its own event.

- **The start rule is the admission's first check** (`Serve::start_check`, before the lock's checks). A job with rows starts
  at once and its p95 goes into `owed`; a job with no rows arms a one-shot settle (`Link::settle_at`, 2 s: the one deadline of
  the design, as no event can say it) and a second job with no rows waits for it (`WaitReason::Gap`). A job refused after the
  controller let it start (the lock, the disk, an output folder) ends the settle it armed (`Link::unstart`).
- **The `state` frame goes on change only**, at a version that only grows (`Link::version`, the epoch in `state-epoch`). The
  frame an offer's judging makes goes after the offer's answer (`Link::defer`, `flush_state`), so the hub reads the answer
  first. The hub's stop derives from the state: a hold for room, settle, drain, mode change or contention, a shed and a
  freeze stop the offers; a hold for a pressure holds only the jobs refused for it.
- **The clock of the controller** is the installed clock's monotonic time (`control_link::ctl_ms`), never the wall clock.
- **A machine without PSI** has no windows: the platform's own level stands for the memory some of the system.
- **A dedicated machine is always `Away`** in the controller's frame; only another role has a person's mode.

### Presence (`serve::presence`, `linux::logind`)

`serve::presence::Presence` is the one owner of the machine's mode (`forseti::ceiling::Mode`, away until told). Its one
input is `Seen`, every session of the machine; `mode_of` says present when at least one session of a person (a seat
or a terminal) is active, not locked and not idle. The platform's source calls `Platform::arm_presence` with a wake;
each call is an `Event::Presence`, and a change of the mode sets `ready_due` so a `ready` with `mode` goes out at
once. No timer runs. On Linux `linux::logind::Logind` starts `gdbus monitor --system --dest org.freedesktop.login1`
through `draugr`; a session signal makes one re-read of every session with `busctl --json` (`ListSessions`, then
`GetAll` per session; a class other than `user` is skipped), and the wake is called when the result differs from
the last. `busctl monitor` is not used: the bus allows it only to root. A host with neither tool has no source and stays
away, as does a Mac. The mode does not change admission yet (the controller combines it with the role).

### Blocking calls (`serve::calls`, `serve::work`)

The loop is the one owner of `serve`'s state, and it never waits on the machine. Each call that may block runs on a
`saman` blocking class with owned inputs (a `work::Ctx` snapshot: the config, the platform, the limits), and its result
comes back to the loop as `Event::Done`, which the owner applies. The classes (their sizes are start values):

| Class | Threads | Queue | Calls |
|---|---|---|---|
| `serve-probe` | 1 | 4 | `hello`'s attempt scan, the contract probe, the inventory, the disk report and disk event |
| `serve-sample` | 1 | 2 | `ready`'s machine read, the telemetry targets, the watchdog's files |
| `serve-admit` | 1 | 16 | an offer's admission, a grow. The owner holds the offers that arrive meanwhile (`Serve::offers_wait`) and sends one at a time, reading what runs here when its turn comes, so a burst of offers is each weighed against the ones admitted before it; a refusal for a full class says `Busy` |
| `serve-attempt` | 2 | 32 | a start (checkout, slot, launch), a units-plan launch, a setup failure |
| `serve-end` | 4 | 256 | an end of an attempt (the commit of a job that builds no artifact, and `finish`): never behind a start, and a burst of starts never refuses an end. A call that a full class refused (`Unavailable`) is retried and is not counted toward the `END_TRIES` of the end; the pool folders it lent come back to the attempt |
| `serve-commit` | 2 | 32 | the commit of an attempt that builds an artifact (hash, share with a flush of each new blob, one metadata commit, the folder's rename): minutes for a large fetch, so it never holds a `serve-attempt` thread, and every other job's end goes through |
| `serve-control` | 2 | 64 | kills, pauses, weights, IO caps, the island, keys to a helper, marks, `attach`, `done`, pins, the heartbeat, the jobserver's pool (made, sized) |
| `serve-reclaim` | 1 | 8 | the push of a paused job's memory to swap, one step at a time: a step can wait on the disk for seconds, so no thaw and no kill waits behind it |
| `serve-record` | 1 | 64 | the writes of the attempts' control records (the controller's acts, a cooldown, a shed's record before its kill): one thread, so they land in the order they were made, never on the loop |
| `serve-sync` | 2 | 32 | blobs, bundle chunks and their unpack, the sync need, the origin fetch |
| `serve-pump` | 1 | 1 | one pass over every attempt's log |
| `serve-guard` | 1 | 2 | the disk guard: the free-space check's reconcile and sizing, a pass's plan and its removals |
| `serve-durable` | 1 | 1 | the sync that covers the pool folders' files against a power loss: minutes on a busy disk, so no merge and no start waits behind it |
| `serve-copy` | 2 | 32 | artifact copies: an export's staging and chunk reads, an import's begin, chunk writes and end |

- **The owner never waits on the disk or a pipe in its steady state.** Every read or write of a file, a fifo, a
  command or the machine after the first frame is a call. Only what runs once may stay on the owner: the read of
  `runner.conf` when the telemetry sampler starts, `resume_all` at the start and at the end, and the making of the
  cleanup pass (a closure; the pass itself runs on a thread of its own).
- **A copy is held as an attempt is.** A copy's frames (`export`, `import-begin`, `import-chunk`, `copy-cancel`)
  wait for the call that holds the copy (`copy:<id>`, attempt 0), so chunks are written in order. A resume's new
  offset drops the chunks read for the old one.
- **`copy-busy`** (runner → hub, `{copy, item}`) and **`item-free`** (runner → hub, `{item}`): a runner found a live
  maker of the same stream (an export staging item) or copy (an import item), held by a maker lock
  (`locks/<item>`, `eitri::claim::take_alone`). `copy-busy` ends the copy without a failure of the source and names the
  item: the hub's copy goes to `busy` and waits. The kernel is the event: when `serve` answers busy it starts one waiter
  thread per item (not per copy) that blocks on the item's lock (`eitri::claim::wait_free`, an exclusive `flock`) and
  sends `item-free`, the one event that asks again, when it gets it. The kernel gives the lock when every holder has
  ended or died, whatever the holder is: this serve's own maker, another process, another hub's serve, or a crash; a
  maker that ended before the waiter started gives it at once, so no wake-up is lost and no timer or probe loop runs.
  A lost link or a hub restart ends a busy copy typed. Both frames are in the protocol round-trip list (`hofr`'s `tests`),
  and the relay, the copy state and the waiter (a child process that ends, and one that is killed) have their own tests.
- **A job's jobserver pool** is made with its start (the first start of a job that takes part), or at the hello of a restarted `serve` that finds the job running; the start waits for it
  and goes without it when it can't be made.

- **One call at a time per attempt.** A call for an attempt holds it: a frame for that attempt waits in the attempt's
  own queue, in order, and the owner hands it on when the call ends. Frames for other attempts, and pings, go on.
- **A full class refuses at once.** The owner turns the refusal into the frame's normal answer (an offer's `refuse`, a
  start's setup failure), never a wait. A periodic call (`ready`, telemetry, the pump, the watchdog) is skipped while
  one of its own runs. The pump is not periodic: the loop runs its tick after every event, and a call's end
  is an event, so a pass set off by its own end would never rest (40k wakes a second with one job, proof run 10i).
  Each live attempt's folder has an inotify watch (`serve::watch`, added when the attempt is live, removed when it
  leaves); a thread tells the loop which attempts' folders changed (`Event::Changed`), and a pass takes exactly those
  attempts. A pass also takes an attempt when what it reads of the loop's own memory changed (the hub attached or
  acknowledged, the attempt started, a key waits), when the last pass stopped at its chunk cap, and once a second for a
  test frame or a key that waits (no file says a second has passed). A unit that ends with no result written is
  announced by its slice's `cgroup.events` (the kernel writes it when `populated` changes): a pass finds the slice of a
  started attempt and the loop watches that file in the same inotify set (`Event::UnitChanged`); the attempt's next pass
  asks the platform whether the unit is up, and writes `infra: killed` when it is not. An attempt with no such file
  (a platform with no cgroup) asks at each pass its folder's change makes. There is no 2 s look of the units.
  Where the OS gives no file watch (the limit of watches or descriptors) the pump takes every attempt, at most once a
  `TICK`; that is loud: one error line in `serve`'s log, `watch` in each `pong` (the reason), one WARN of the hub, and
  `runner list` shows "file watches unavailable: REASON; pump falls back to a 100 ms look". Test:
  `serve::loop_tests::a_live_attempt_takes_a_pump_pass_only_when_its_folder_changes` (no pass over 30 events with no
  change, one pass for one log write, `finished` for the result).
- **Owner updates first.** A control that changes the owner's view (a pause, a weight, an IO cap, the island) sets it
  at once and sets it back when the call fails.
- **A stuck call shows.** Each `pong` names the oldest call in flight (`slow`: its label, its attempt, its age); the
  hub warns once per call past 60 s and `runner list` shows it. The loop's own beat (`serve-owner`: its start, then
  frame, tick or each kind of event by its name: a call's end, a pressure event, a folder change, …; budget 1 s) is read
  by a watchdog thread, which writes one line to `serve`'s log for each stand-still when its budget is passed ("has
  stood still in a … for 1106 ms": not its length), and the loop writes its whole length when it moves again ("moves
  again after N ms in a …"). Tests: `serve::loop_tests::the_watchdog_says_when_the_loop_stands_still`,
  `each_kind_of_event_names_itself_in_the_owners_beat`. The end of a call that held the loop past the budget names the
  call in one more line ("the end of the call `L` held the loop N ms").
- **No loop, no thread.** A `Serve` driven by hand (a unit test, no event channel) runs each call where it is asked
  for, in order.
- The hub may see `ready`, `inventory` and the disk report after `hello-ok` in any order. Key-use lines are counted
  as sent before their frames go out.

### Resource telemetry (`serve::telemetry`, `serve::telemetry_store`, `serve::telemetry_link`)

A thread of its own samples the runner (started at the first `hello` on a platform with the files; a Mac has none yet:
no series, and a `telemetry-range` is answered with nothing, never an error).

- **What it reads.** The machine: `/proc/meminfo`, `/proc/pressure/{cpu,memory,io}`, `/proc/stat`, `/proc/diskstats`
  (whole disks only), `/proc/net/dev` (the loopback aside), the free space of the runner folder (statvfs, every
  `disk_every_s`), the free for jobs of the controller's last `state` frame (`free_for_jobs_mib`, the figure the hub
  shows, never one of its own), and the GPUs where a reader exists (below). Each job: its
  cgroup's `cpu.stat`, `memory.current`, `memory.peak`, `memory.swap.current`, the three pressure files and `io.stat`.
  Each slot with jobs on it: the sum of theirs. Each job's reservation: reserved and used MiB. The files are held open
  and read at offset 0 each tick into one buffer; a rate (CPU, IO, network) is the difference of two readings over
  the seconds between. The frames a tick makes allocate; the reading does not. The slow files (the pressure averages,
  which the kernel updates every 2 s, a cgroup's peak and its swap) are read once a second, not at every tick, so a
  5 ms stream reads three files of each cgroup, not eight. Whether a device of an `io.stat` is virtual is a link in
  `/sys/dev/block`: a tick reads it once for each device, not for each cgroup, and asks again at the next tick (a number
  can come back as another device's). `a_tick_reads_each_file_and_each_device_once` counts both by the kernel's count of
  reads and the links asked for, which no load of the machine moves.
- **GPU** (`serve::telemetry_nvml`, `SysfsGpu`; the series `gpu_util`, `gpu_mem_mib`, `gpu_mem_total_mib`,
  `gpu_temp_c`, `gpu_power_w` of the runner). On an NVIDIA machine NVML, loaded at run time (`libnvidia-ml.so.1`, then
  `libnvidia-ml.so`; nothing links against it): `nvmlInit_v2`, the device count, and per card the utilisation,
  memory, temperature and power (mW). Without it, an amdgpu card's sysfs (`device/gpu_busy_percent`,
  `mem_info_vram_used` and `_total`, the card's hwmon `temp1_input` and `power1_average` or `power1_input`). All the
  cards are one reading: the busiest one's utilisation and temperature, the memory and power summed. What a card
  can't say (a card with no power sensor) has no series; no library, no driver, no card or `gpu = false` in
  `runner.conf` is no GPU series and no error. The tests give the reader a table of recorded readings
  (`telemetry_nvml::Api`) and fixture trees, so they need no card.
  **The static runner reads no NVIDIA card.** The runner bundle is a static musl binary, and `dlopen` in a static musl
  binary cannot load the driver's glibc library, so NVML never loaded there (this was so before this note too). For
  `target_env = "musl"` the NVML module and the `libloading` dependency are not built at all (`libloading` links `dl`
  statically on musl, which musl's self-contained set lacks, so the aarch64 link failed); only an amdgpu card's sysfs is
  read. The hub's own runner (glibc) keeps NVML. Another route to NVIDIA facts for the static runner is a design item of
  the runner backends (counted GPUs).
- **Rates** (`runner.conf`, `[telemetry]`, re-read every second and applied at once): `store_ms = 1000`,
  `live_min_ms = 5`, `disk_every_s = 60`, `gpu = true`. With nobody watching the sampler ticks at
  `store_ms`; a viewer asking `every_ms` gets `max(every_ms, live_min_ms)`; several viewers share one sampler at the
  fastest rate asked, each hearing at its own.
- **Storage** (`<runner root>/telemetry/YYYY-MM-DD.bin`, no migration). 96-byte records, one file a day; each day is a
  `telemetry` item in the disk register, and the disk guard removes old days by its policy: a bucket (min, max, mean, last and the sample count of one metric of one id over one `store_ms`
  window, so a 20 ms spike is still in the 1 s history) or a marker. A range merges buckets into wider windows with
  the min of the mins, the max of the maxes, the count-weighted mean and the latest last. The disk register's
  `telemetry` item (folder size, evictable with its days) is Task 28's with the disk adapters.
- **Markers** share the timeline: `admitted`, `waited` (once per wait, with the reason), `paused`, `resumed`,
  `killed`, `evicted` (a disk guard removal). `stage-start` and `stage-end` come with Task 32's job-exec stages.
- **Budget.** At 5 ms with ten cgroups a tick costs under 2 % of the interval (`sampler_cost_at_5ms_under_budget`).

### The disk guard in serve (`serve::disk`)

`serve` runs the guard (above) on its own register:

- **Admission reads the free space only.** An offer is refused only when the measured free space less the job's need and
  the need of the jobs admitted before it is under the stop floor (`WaitReason::DiskFloorStop`, `DiskNeed`), whatever pass
  runs. A pass that runs (`DiskState::pass`, `forseti::disk::pass::PassState`) holds nothing; an offer refused for disk
  starts the pass event and leaves its need in `Link::disk_waits`: the hub offers the job again only on a newer `state`
  whose disk covers it, never at a tick. The `state` carries the disk with the memory under one version (protocol 11).
- **The disk's own state is read where admission reads it, and said at events.** The Linux platform fills
  `MachineState::disk_health` from the adapters' reading of the runner folder's filesystem (`statvfs`'s read-only flag, no root),
  so an offer is refused `DiskReadOnly`. No pass can end that: the refusal is followed at once by the `disk` frame (its `fs`
  rows carry `read_only`), and every disk event after it (a job's end, an output commit) reports again until an offer is
  admitted (`Serve::health_owed`), so the hub ends its hold when a report says the disk is fine. The refused offer also arms
  the free-space check below: an idle runner has no disk event, and the check's report ends the hold there.
- **Unallocated space and a network disk only tell.** `forseti::disk::SPACE_RULES_ACT` is off, so `FsReading::health` hands
  admission no `unallocated` and no `network` (`DiskAlloc`, `DiskNetwork`), and no guard pass is forced by btrfs's
  allocation. Unallocated is not free: a btrfs with much free space inside its chunks can have 0 unallocated, and a removal
  does not always give a chunk back, so the rules would remove every cache again and hold jobs with no end. They must count
  the free space inside the chunks before they act.
- **Sizes are read at the item's own events.** An item added with no bytes, and one a job used (`Register::touch`), is
  `Measuring` until `Register::measure` reads it (a job's end, a start, a new pool folder), by its extent map
  (`eitri::tree_extents`: `FS_IOC_FIEMAP`, bounded by `ITEM_EXTENTS` and `ITEM_BUDGET`; a read that reaches a bound is
  `Unreadable`, it never stays `Measuring`). No clock reads sizes.
- **The free-space check has a timer only while something waits for disk.** It exists for writers outside drgnx, which send
  no event; a runner with no refused offer waiting, and with no job that the hub holds for its disk (`disk_mib` in
  `job-waiting`), has no disk timer (`Serve::disk_check_due`).
- **The machine read has one bounded deadline while a job waits, even with a pressure trigger.** A process outside
  drgnx's jobs that frees memory sends no event (the trigger fires when pressure rises, never when it falls), so the
  `state` that lets the hub offer the job again would never be sent (proof run ipf8b: a job waited hours for memory that was
  free). The controller's fact `waiting` is true when the hub says a job waits (`job-waiting`) or a job the runner refused
  for room is kept in `Link::waits`; while it is true and the controller is not in `fill`, it arms one re-read per window
  (`Action::ArmReRead`, `Link::reread_at`; the allocator design 5.3.8). In `fill` it arms none, and there is no other
  room timer. A wait ends with its job: the hub
  sends `cancel` of a job that no longer waits for that runner (stopped, ended, running elsewhere, moved), and the runner
  drops it (`Link::released`), reads at once and says its state. A job that ends on the runner asks for that read too.
  The controller judges each look for the refused job (`Link::next`) until it is admitted or withdrawn; the hello of a new
  link forgets the waits (`Link::forget_waits`), and a restart has none.
- **The machine read has a timer while a job refused for a pressure waits.** A pressure that falls sends no event either
  (install proof of 2026-12-16: the only job was refused for a memory pressure of 22.85 %, the figure fell to 0 within
  seconds, and nothing read it again, so the hub never offered the job). A refusal for a pressure (`WaitReason::Pressure`)
  is kept in `Link::pressure_waits`. `next_wait` and `tick` read the machine every `READY_EVERY` while one is set; the
  look whose state is no longer a hold for a pressure (`Link::pressure_under`) ends that wait, and the `state` it sends is
  the word on which the hub offers the job again. Over the limit, the beat goes on; with none refused, an idle runner has
  no beat. A pressure is the growth of a PSI `total` counter over a window of at least 2 s (`serve::control_link::Windows`),
  never `avg10`: a spike between two looks shows, and a read inside a window closes none.
- **The `disk` report is the whole item set.** The hub replaces its list by it; the runner keeps no list of what it
  reported, so no row can outlive the runner's own.
- **The quota is enforced by events only.** `why_due` also gives `Quota` when what drgnx keeps is over the owner's quota (a
  job's end, a commit, a pull); a pass the check interval's timer starts plans with no quota (the timer exists for
  writers outside drgnx, which send no event, and they do not change drgnx's own bytes).
- **An artifact copy is valued by its measured cost.** The hub's pins carry the cost of each artifact copy on the runner
  (`forseti::disk::Pins::costs`, whole seconds, from the hub's artifact table, its one holder: `Queue::disk_pins`). The
  plan, a `reclaim` and the `disk` report's values read an item's cost from there (`forseti::disk::value::with_costs`),
  in place of its kind's prior; the runner keeps no copy of its own. A copy fetched from another machine has no build
  of its own, so before this every artifact was valued by the prior, and a 0.7 GB input that cost minutes looked as
  cheap per byte as anything else.
- **A budget that cannot be met takes no live item, and says so.** Step 2 of the plan (`forseti::disk::plan::plan_noted`)
  removes what is free (not active, not pinned, not queued, not the newest pool folder of a stage, not within `min-age`),
  the items that are cheap to make again first. In one class the role that is most over its budget goes first: the quota
  is split between the roles (`forseti::disk::roles::role_budgets`) in the ratio of what their newest folders hold, so no
  setting exists. A newest folder never goes for a quota. When the free items cannot cover the bytes over the quota, the
  step takes only the dead items (`PlanPins::dead`) and none of the live ones: they would be lost for nothing, and what
  the next check needs is among them (the desktop's passes took the gate's inputs again and again for a `total` that the
  newest folders kept unmet). Steps 4 (a kind's `max`) and 5 (`total`) follow the same rule; steps 1 and 3 (free space)
  do not. Each unmet budget is a `Shortfall` (`Budget`: quota, max of a kind, total), naming the biggest pool folder that
  stays (`PoolFolder`) and the biggest item that stays (with its role) and what holds it (`HeldBy`: a running job, a queued job,
  the newest pool folder of its stage (`PlanPins::newest`, which yields as a queued job's pin does), the user's pin, the
  item's `min-age`, or the blob store); the words are `HeldBy::words`, the same on the log, in `runner disk` and in a
  job's wait text. The runner keeps the first of a pass (`DiskState::short`), tells the log
  once per holder, and carries it in the `disk` report (`quota_short`; `runner disk`, the machine block of `jobs
  status`, and the wait text of a job refused meanwhile show it). Before each removal for the quota, `carry_out` reads the
  quota from the register again, so a quota that is met by now takes nothing more.
- **An item whose folder is gone leaves the register.** A planned item at rest whose every path is missing (a folder
  removed by hand) is forgotten in the same pass (`forget_if_gone`): removed, 0 bytes freed, no ratio learns from it.
  The register (`register.json` under the runner folder, one writer: `Register::change`) is the only record of what
  drgnx keeps; a runner restart does not scan the disk for unknown folders (only `reconcile`, at a timer pass, adds
  those). `Register::forget_gone` drops every item (a pool folder too) at rest, held or planned whose every folder is
  gone, with 0 bytes freed. It runs at the start of `serve` (after the restart steps) and before each pass that plans,
  so a runner folder that moved to a disk with no pool never has its recorded bytes counted for the quota, and no real
  item goes for them. An entry whose maker is alive (its maker's lock or the folder's `hold` is held: the entry comes
  before the folder, R1) is never dropped. `reconcile` uses the same rule. The free-space timer runs only while a job or an offer waits for
  disk, so an idle runner depends on these two events.
- **Warm pool folders follow the toolchain.** The hub's pins carry `toolchain:sha256:<hex>` for each running or queued
  job (the key its pool folders are partitioned by: an image artifact's key, or a pulled image's platform digest). The
  plan keeps the newest folder of a stage only for such a toolchain, and for the toolchain each output's pool used last
  (`pool_folders`: `best_per_stage` over both, the second read from the folders' own `last_used`, so an idle runner,
  which names none, keeps what it built last). The folders of any other toolchain are dead: a new image has a new key and
  no job borrows them again. They are `PlanPins::dead`, and every step of the plan takes them before any other item,
  whatever their value; the live items keep the value order. A new image (a change of any file the image's artifact
  lists, `test/container/*`) starts a cold pool by design.
- **At the check interval** (`disk.check`, `check_interval`): `auto` checks every 60 s at or below `clean_below`,
  else in a quarter of the time the fill rate needs to reach it (60 s to 30 min); `every = S` every S seconds;
  `events` never on a timer. A timer pass runs `reconcile` (an unknown folder is reported, kept), `measure` for at most
  5 s, registers the bundles and the telemetry days, pins the job folders not yet collected and the bundles in use,
  adds the old bundles past `keep-newest`, plans, carries out, then sends a `disk` report of what changed.
- **At a job's end.** The pass runs only when it is needed (`needs_pass`: free space below `clean_below` and the next
  job's need, ours over `total`, or a kind over its budget).
- **On an order.** `evict` from the hub (only the user's `runner reclaim`) is planned again on the runner: each item
  goes through `apply`, which re-checks it (in use, not in the register, unknown) and answers in `evicted` with the
  order's number.
- **Alone.** A pass reads the pins the hub sent last (`pins.json`, with when they were learned); a runner the hub
  hasn't spoken to still meets the floor with them.
- **An image artifact's image.** A pass reads the pins through `pass_pins`: each pinned or active `artifact:` id whose
  store folder holds an image record (`image.json`) adds its podman image, `image:<id>`, to the same set
  (`image_pins`), so the quota and the floor keep the image as long as its artifact (artifact placement spec §7.2,
  §7.3). `live_ids` reads the active set the same way.

A pass runs on a thread of its own (`sleipnir-disk-guard`), so pings go on; orders that arrive meanwhile wait for it.
A trash name (`Register::next_trash`) is past both the counter and the highest `trash/<n>` on disk, so a register older
than its trash folder (a copy of the runner root while a serve ran: desktop, 2026-12-20) never gives a name twice. A
removal whose trash folder holds another removal's `<i>` moves its path to `<i>-<k>` (`move_into`; desktop, 2026-12-21:
`trash/4107` given twice, and the restart's rename failed with "Directory not empty"). Test: `a_taken_trash_name_is_not_given_and_a_restart_into_one_ends_the_removal`.
When an attempt's record closes (the hub's `done`, or a hub list that does not name it), its **scratch** goes at once on the
guard's class (`Serve::scratch_go`): what the attempt wrote for itself only, as `attempts::scratch` lists it (`tmp`, `cow`,
`ro`, `tree` with its layer and `base`, and the private folders `outputs/NAME` of its declared outputs), of a red job too.
Its log, its result, its records and what it gives back (`returned.*`) stay for their `keep`. (Desktop, 2026-12-21: private
outputs of collected jobs held 75 GiB for a day; 2026-12-25: seven `tmp` folders held 16 GB each.) The closed record is the
memory: a `serve` that starts owes the scratch of every closed attempt, and its first settle's end removes it. A removal that
the guard's class refuses is owed (`Serve::scratch_owed`) to the next settle's end; one that fails on a file is logged, and
the next start tries again. Tests: `a_collected_attempt_loses_its_private_output_folders_and_keeps_its_records`,
`the_scratch_of_an_attempt_goes_when_the_hub_collects_it`, `the_scratch_of_a_closed_attempt_goes_after_a_restart`,
`the_scratch_of_an_attempt_that_the_hub_dropped_goes`, `a_refused_scratch_removal_is_owed_and_runs_at_the_next_settle`.
An admitted attempt joins the register as a job folder; a checkout as its slot and build dir. The admission writes the
phase row `admit` into the attempt's phases (from the top of the offer's call to its written `meta`), so a job's time
from its offer to its start shows the runner's part (test: `an_admission_notes_its_phase`). `finish` adds
`disk_gib` (the folder and its build dir, measured) to the result. Admission counts the running jobs' declared need
they have not used yet (`Offer.disk_unused_gib`).

The owner caps what drgnx keeps on a machine in its `runner.conf`: `[disk] quota_gb = N`
(`platform::disk_quota_gb`); the hub's quota for the machine, when it sets one, is capped by it
(`forseti::disk::owners_quota`, the smaller). A `quota_gb` line that is no number (`platform::disk_quota_reading`) is an
unknown quota: none applies, and the policy carries the notice `disk.quota` with the raw value. On a btrfs, `statvfs` can report room the file system cannot allocate,
so the report carries btrfs's unallocated bytes too: the device sizes under `/sys/fs/btrfs/<uuid>/devices/` less the
`disk_total` of `allocation/{data,metadata,system}`, for the file system that holds the runner root
(`/proc/self/mountinfo`, the longest mount point).

### Disk health on every filesystem (`sync::fs`)

`sync::fs` (under `sync`, so the hub links it too) maps each root (`mountinfo`, or `mount` on a Mac; an overlay
follows its `upperdir`) to its mount and reads it through a `Ctx` (`/proc` and `/sys` roots, `statvfs`, the quota
lookup, outside tools), so a row drives each adapter over a fixture tree. The common readings (bytes, root-reserved
blocks, inodes, a read-only flip from `statvfs` or the mount's `ro`, the device's mean time per IO from `diskstats`,
an NVMe's hwmon temperature) come first, then the adapter of the type: `btrfs` (`allocation`: devices less every
class's `disk_total`, the reclaim counters, `dynamic_reclaim`), `ext4`, `xfs` (the directory's `statvfs` under a
project quota), `zfs`, `bcachefs`, `f2fs`, `apfs`, `tmpfs` (memory), `network`, and `provider` (the interface the
cloud runner fills). A missing file reads as unknown, never an error. A user quota (`quotactl`) is not read yet.
The levels, the btrfs notice and its 24 h memory (`NoticeMemory`), the hosted floors and `merged_ids` are pure
`forseti::disk`. `tool::limited` refuses `sudo`, `doas`, `pkexec` and `balance`: a note carries its command for the
user. Its limit, and `podman::run_limited`'s, is a **no-progress bound** (the proof run ipf11: a healthy podman took
longer than a fixed 60 s on a loaded machine and the attempt could not start): `draugr::run::run_supervised` arms its one
deadline for the window, and at its end reads the process group's work (`draugr::progress::group_work`: CPU ticks of
`/proc/PID/stat` and `rchar` + `wchar` of `/proc/PID/io`); a group that worked gets the deadline armed again, one that did
not is killed ("made no progress for N s"). A slow tool that works is never failed; the job's own time box is the only
absolute bound. On macOS `group_work` reads the group from `proc_listpgrppids` and each member's CPU time and disk bytes
from `proc_pid_rusage`; bytes of pipes and sockets are not counted there. A Mac stage's unit listing has the same kind
of bound. In `serve::disk`, btrfs under 16 GiB would plan as if below the stop floor (the floor evictions are then ordered, as
`df` doesn't show the shortage), but the rule is off (`forseti::disk::SPACE_RULES_ACT`); `apply` records `Evicted::freed` as the `df` change around each removal, and the
`Ratios` kept per kind scale what the quota counts a removal to give back. `plan_with` takes the merged set
(`Pins::merged`) first, then build output idle over two hours. A read-only tree is made writable by its owner to be
emptied. The hub stores btrfs readings in `disk_fs` (30 days) and `disk_evictions.freed` (migration 16).

### Starting, pausing and resuming (`serve`)

- **The runner folder** must be in no git work tree (`sync::git::git_above`): a git run in a cache or job folder
  would climb to a repository above it. `serve` refuses to start otherwise, naming the work tree.
- **An island needs cpuset.** `Probe::island_cpuset` reads the manager's `cgroup.controllers`; without `cpuset`
  `serve` refuses `--island` and says to add it to `Delegate=` (never a timing job on the whole machine).
- **The controller acts on one job at a time** (allocator design, 5.3.5; `serve::act`). `forseti::control::step` gives
  the acts and `serve` does them: a slow (`Order::JobSlow`), a shed (the kill with the reason `evicted`, verdict
  `shed`), a freeze (the cgroup freezer, then steps of `memory.reclaim`) and its thaw, and the one-job kill
  of a present runner with no swap. Each attempt's record of what was done to it is the file `control` in its folder
  (`jobexec::Control`: the freezes, the acts, the slow, the freeze that stands, the frozen time and the cooldown),
  written once the act took (act, check, then record: `act::acted`, whose `set_control` is the record's one writer); an
  act that failed writes nothing. `serve` keeps a write-through copy. The hub's health canary is never acted on
  (`the_controller_never_sheds_a_health_canary`).
- **A restart keeps the acts.** A `serve` that stops lets nothing go; one that starts reads each running attempt's
  `control` record, so the controller's start rebuilds the slowed and frozen jobs from it, never from the cgroups. A slow
  found there is lifted at once (`Serve::lift_left`): the new controller slows the job again if the memory is short now. An
  attempt that an earlier `serve` left paused (its `disturbed` file says `paused`) with no freeze in its record and no
  mark of the user's goes on.
- **Frozen time is not run time.** job-exec reads the record at each wake: the time box grows by the frozen time
  (`jobexec::time_box`), the progress guard skips while the job is frozen and starts again at a thaw, and the hub's box
  grows by the `frozen_ms` of `thawed`. The user's pause counts the same (`Control::held`, `paused_since_ms`): two jobs
  paused for a disk test ended `infra: stuck (stall)` after 20 minutes (desktop, 2026-12-22). systemd counts the frozen
  time too, so job-exec moves its unit's `RuntimeMaxSec` with the box (`EXTEND_TIMEOUT_USEC` through `NotifyAccess=main`,
  `unit::extend`).
- **`tmp = "disk"`** (a scheduling-only stage field) mounts the attempt's own `tmp` folder at `/tmp` (`rw,Z`) in place
  of the memory tmpfs. **`host` stages** run with no container (`Plan::Host`: argv, env and cwd expanded with the
  host's paths), in their own scope under the same guard; the hub places them only on `mine` runners whose project
  allows `host STAGE`.
- **What an attempt holds, and what ends each.** Five kinds of thing live for an attempt; each has one owner that
  ends it, and none is ended by looking at whether a file is there:
  1. Pool layers and the holds on pool folders: the lease's lock (the kernel lets it go when the attempt's processes
     end) and the settle (`Pool::finish_layers`): the attempt's one end step.
  2. Slices, units and containers: the cleanup pass, which stops only what it saw end (its owner is the live map's run
     ids; each name carries the attempt's run id). Not the end step.
  3. Slot leases (`slot::Held`): dropped with the live entry, by `Drop`; the same life, no record of their own.
  4. Scratch folders (marked `scratch`): removed at the attempt's end. One that the job's `job-exec` still holds then
     (desktop, 2026-12-21 and 22: 26 times; two folders of 17 and 23 GB stayed until the disk guard) goes when that process
     ends: the call `gone` finds it (`outputs::end_scratches`: one probe of `hold` and `seed` decides, so a folder goes or
     is named with the lock that is held), one waiter for the folder asks the kernel for that lock
     (`Serve::wait_output`), and the lock's grant owes a look, whose end removes the folder. No timer. A lease takes `hold`
     before it writes the mark, so the cleanup never takes the folder of a lease that starts; a crash between the two leaves
     an empty folder that the next cold start takes. A crash of the runner leaves the rest for `trash_unfinished` at the next
     start. Tests: `serve::platform_tests::give_back`, `sync::outputs::scratch_tests`.
  5. The job folder and its scratch: the disk register (the job folder's keep); the scratch goes when the record closes
     (`Serve::scratch_go`, on the guard class). Not the end step.

### Platforms (`serve::platform`)

`serve`'s protocol loop never calls the machine itself: everything it asks of it goes through a `Platform`, so one
loop serves every runner kind. `LinuxPlatform` is the one above (transient units in job slices, rootless podman,
cgroups and PSI); `DarwinPlatform` is a Mac's ("A Mac runner", above). What a platform answers:

| Area | Methods | Linux |
|---|---|---|
| probe and contract | `machine`, `limits`, `boot_id`, `contract`, `survives_link`, `job_runner` | `linux::probe`, linger, podman's caps check (`podman` feature), `Probe::devices` (`gpu`: a DRM render node of a real driver, not `vgem`/`vkms`, or NVIDIA's `nvidiactl` with a `nvidiaN`; `kvm`: `/dev/kvm`; each only when this user may open it read-write, by permissions alone: nothing is opened). Jobs don't get these devices yet: no `--device` goes into a job's container |
| attempts | `launch`, `active`, `kill` | `job.json`, `sleipnir job-exec` in a transient unit; the kill (`resize::kill_job`, with the pool's `KILL` writes) takes the memory limit off the job's slice, because job-exec is in that slice too and a small limit holds its verdict back, then writes `cgroup.kill` of the job's container scope; it asks `podman kill` only when no scope is there |
| caps | `current_mib`, `pause`, `unpause`, `weight_unit`, `set_properties` | the job slice's cgroup (`set_properties` takes the pool's `Order`s, the one writer), `linux::resize` |
| cleanup | `cleanup` | containers, units, attempt folders, bundles (`serve::cleanup`) |
| disk | `df`, `btrfs_unallocated`, `disk_quota_gb` | `statvfs` of the root (with `test-hooks`, the facts file's disk); `/sys/fs/btrfs`; `runner.conf`'s `[disk] quota_gb` |

**No method has a default body**, so each platform states its own answer for each. A platform that lacks a feature says
so with a type, never with a success that did nothing: an action answers an error that names why (`reclaim`,
`set_properties`, `arm_pressure`, `arm_presence`, `island` on, `artifact_done`, `pause`), and a question answers none or
false (`weight_unit`, `cgroups`, `job_procs`, `job_cgroup`, `telemetry_source`, `pressure_read`, `can_view`,
`view_classes`, `btrfs_unallocated`, `podman_df`). A Mac reads its `runner.conf` as Linux does (`OwnerConf`), says that
it has no IO pressure information, and has no cgroups, so the pool writes no runner weight there.

A platform that has no pause or CPU weights says so (`weight_unit` answers none), and the
loop skips them. The rows in `serve/platform_tests.rs` run the loop on a fake platform: hello and probe answer from
it, and an attempt goes from offer to `finished` through its `launch`, `active` and `kill`.

**`Fake`** (`serve/platform/fake.rs`, feature `fake-platform`) is that fake platform, public: the hub's tests and the
hub's own in-process runner use it. It answers the probe with the features it is given (`podman` among them), launches
an attempt as a finished one, and writes its unit rows (`Fake.rows`: the text a stage's units print, such as
`"u1 u1\nu2 u2\n"`). `platform::native(cfg)` is the machine's own platform for the build. **`serve::run_on(cfg, input,
output, make)`** runs the same protocol loop on any reader and writer (a socket pair, a pipe) with the platform that
`make` builds, so a runner needs no ssh: the hub's LOCAL runner (`hub.md`, "The local runner") is `run_on` on a thread
of the hub's process, and the cross-path test runs one gate job through it and through a second `serve`, each on a
`Fake`, and compares the verdict, the units and the history.

An attempt's container has one plan (`serve/platform/container.rs`): what the machine gives each container, the
attempt's resolved parts, and the container's request. The job, its units listing and the `Fake` all make theirs there,
so the `Fake` refuses a job that podman's arguments refuse on a real runner (an image that is not pinned by digest,
`build-net` for a job that builds no artifact), and `Calls.containers` holds the arguments. The `Fake` has no artifact
store: an attempt that uses or builds an artifact has no container there. A test's image is pinned by digest too
(`serve::TESTS_IMAGE`).

**`serve::Hand`** (feature `fake-platform`) is `serve` driven by hand, for the runner model (`testing.md`, "The runner
model"): `Hand::start(b, cfg, out, platform)`, then `frame`, `tick` and `event` (`HandEvent`: folders or units changed,
the writer drained, a pressure trigger, presence) run the loop's own steps without its thread, its link or its classes;
`end` ends it, and a restart is `end` then `start` over the same runner folder and the fake's same units. Its blocking
calls are deferred: each is in flight as on the live loop (a frame for its attempt waits behind it), and its work waits
until the driver runs it (`run_call`, on the driver's thread, off the control plane) or refuses it as a full class does
(`refuse_call`, the end gets `Unavailable`). `pending_calls` lists them, oldest first. So the driver, not threads,
decides the order of every end.

**The runner folder** (`--root`): `bin/<name>/` holds bundles (the `sleipnir` that serves names its own folder in
`hello-ok`, and runs every job-exec it starts); `jobs/<id>.<attempt>/` is an attempt's folder, its whole record:

| File | What |
|---|---|
| `attempt.json` | the hub id, the `JobRef` with its nonce, the spec, priority, grant and expected figures, the bundle its job-exec runs from, its unit, and its record (`forseti::attempt::Attempt`): the one place where the attempt is (`Admitted`, `Started`, `Held`, `Cancelling`, `Collecting`, `Kept`, `Closed`), written by `serve::attempt_step` (a hub's `done` and the restart's settle write the same record). An end's `Kept` is on the disk before its `finished` goes (`attempt_step_then`): no write of the record comes after the hub's word |
| `job.json`, `log`, `result.json`, `kill_reason` | job-exec's (above) |
| `helper.sock`, `helper.pid`, `helper.log`, `disk-start`, `disk-full.json`, `key-use`, `key-timeout` | the job helper's (above) |
| `drgnx-key`, `net-allow`, `key-use.sent` | the job's own copy of the bundle's `drgnx-key`, the hub's allow-list, the `key-use` lines sent |
| `src/`, `outputs/` | an attempt the hub synced nothing for: its (empty) source; its output folders, one per declared output |
| `tree/` | a synced job that writes its tree: its private copy of the slot |
| `base/`, `returned.patch`, `returned.tar` | a job that declares `writes`: the slot as it started from, which its changes are read against; what was sent back (below) |

**`hello`** must come first; a hub id other than `--hub-id` gets `bye`. Each `hello` re-probes the runner contract
(`missing`) and linger (logind's live answer), and lists this hub's attempts from the folder: `finished` when
`result.json` is there, `running` while the unit is active, `lost` otherwise, each with its log's length. An attempt
with no unit yet (admitted, not yet started) is `running` while this `serve` holds it: serve's own memory of what it
admitted is that state's one owner (`attempts::scan_held`), so a second `hello` in the gap between `admit` and `start`
keeps it alive, and a restarted `serve`, which holds nothing, lists it `lost`. A `ready`
follows, then one at each admission, refusal for room and job end, and at each memory-pressure event (a PSI trigger, `some 150000 2000000`, on the runner's own cgroup `memory.pressure`; `probe::arm_or_fallback`). Where the cgroup is not delegated or the platform has none (a Mac for now), one every 2 s while an attempt is started, and one log line says so; an idle runner has no periodic read (the decision of 2026-12-15): the hub gets fresh numbers by events, at the hello, at each admission, at each refusal for room (it carries fresh numbers), at each end and at each pressure event. The beats that remain (a retest, an unanswered attach, the telemetry push, the watchdog's files, the loop with no folder watch) are the DEBT rows of `serve/platform_tests/idle.rs`, each with a `// timer:` reason in `serve/wait.rs`, an owner plan and a test that it still beats. The read: the controller's `free for jobs` over the live machine
(this hub's running attempts counted; another program only through the lower `MemAvailable`), PSI, the running attempts, the slots
present (the folders under `<root>/slots`, sorted: `sync::slot::present`) and the images the attempts this `serve`
started ran in. The hub counts a start warm where both are there.

**`offer`** is admitted (`serve::admit`) by the machine's own checks (`forseti::admit::machine_checks`: the disk,
the island, the gap) on the live machine, then by the one room formula on the controller's last `state` frame
(`forseti::control::admit_room`), so the admission and the frame the hub reads never disagree; then the grant
(`forseti::grant::grant_for`). No lock and no file: another scheduler on the machine counts only through the lower
`MemAvailable` in that frame. The answer is `admit {grant}` or `refuse {why, reason}`. An offer whose folder exists is answered again from
it when it is the same placement (hub and nonce), and refused otherwise. `forseti`'s 10 s gap between starts counts from this hub's latest start in the folder, so it
holds across `serve` processes. An offer whose slot (`SlotFamily` of its project, the hub's worktree and its trust) a
running job reads at another input key is refused: a slot moves only between jobs (a job that writes the tree reads
its own copy). This check sees this hub's jobs only; the slot's read locks (`slot::hold`, at `start`) are what keep a
slot still under every job.

**Sync.** Between `admit` and `start` the hub sends `sync-have`: the repository's mirror id, the commit and the overlay
the runner's trust may get. `serve` answers `sync-need` with the overlay's blobs the store lacks, whether the mirror
lacks the commit, and the mirror's ref tips (what a bundle may leave out). The hub sends blobs (chunks of at most
1 MiB at an offset of the total; one is kept only whole and hashing to its name), a bundle (`bundle::Receiver`: a
chunk past what is held is dropped, an overlap is skipped; at its total it is checked and fetched into the mirror) or
`origin-fetch` (`Mirror::fetch_origin` in a thread of its own, so pings go on; its end comes back to the loop), and
`serve` answers `sync-need` again after each. An `origin-fetch` with `cred` names the deploy key or token the hub sent
just before in a `key` frame of the attempt: a `key` frame for a syncing attempt that hasn't started is held in memory
for that fetch only (`Live::origin_cred`), never handed to the job, and goes to `fetch_origin` as `OriginCred::Https`
for an `http(s)://` origin or `OriginCred::SshKey` otherwise; a fetch naming a key that didn't come fails the sync. A sync that fails (a bad repository id, a bundle that doesn't check, a
fetch that fails) ends the attempt `infra: setup`, with why in its log.

A check's stage always has inputs: the hub freezes them at submit, whatever runners are linked then (a hub that has just
started, a runner machine that is down), as this machine's in-process runner needs them too; a command that is not
frozen stays on this machine. A stage (a pack job that builds no artifact, `derived.expand` and no `derived.build`) that
`start` finds with no inputs synced ends `infra: setup` and is never launched: on the attempt's empty `src/` it ran and
failed as the project's own error ("could not find `Cargo.toml` in `/work`", 2026-12-20).

**`start`** of a synced attempt first holds its slot at the inputs (`slot::hold`, moving it with `slot::update` under
the slot's update lock: the mirror's commit, then the overlay from the blob store; a slot another job reads at other
inputs ends the attempt `infra: setup`) and runs the job on the slot, or on `slot::private_copy` in
`tree/` when it writes the tree; it records the slot's id in `attempt.json`. Then it writes `job.json` (the shared
podman argv, `RunnerArgs::runner(prefix, hub id, slice)`, in the job's
slice `drgnx-runner-work-<run id>.slice` (the attempt's own), which gets `MemoryMax` at its cap and no `MemoryHigh` (`infinity`),
`slices::job_props`: a job is never throttled below its cap, where a job with anon memory only and no swap would stay for
good (proof run 10j2); at its cap it ends by the kernel's OOM kill (`oom`, a larger requeue); job-exec reverts them at the job's end; no build tool's
variable is set: a job's parallelism is `{jobs}` = the grant's cores (`forseti::grant::grant_for`) in its command, and
the jobserver's tokens) and starts the unit `<prefix>-<id>-<attempt>` running `sleipnir job-exec` with
`RuntimeMaxSec` = the timeout + 60 s (job-exec's own timeout writes the verdict first). Then `started`. Every attempt gets its job helper (the disk watch); a keyed
one also its key mounts and `drgnx-key exec` (its spec's key names, each into the variable of that name), and one
with `net_hosts` its proxy, the hosts written to `net-allow` and checked first ("The job helper", "Keys"). What can't
start (no image, a parser it doesn't know, an allow-list entry that is never reached, a bundle without `drgnx-key` or
`drgnx-px` for a networked job, and for now container variables) ends `infra: setup`, with the reason in the attempt's log; it is never
run another way. The one exception to "no image" is the hub's health canary (`forseti::Kind::Canary`, command `true`)
on a runner with no image (the hub machine's own): it runs on the host in its own scope (`artifacts::canary_on_host`).
A user job with no image stays refused. `key` frames go to the helper ("Keys"), and the helper's `key-use` lines come back as `key-use`
frames. The hub sends no pins (a pin names an address on the hub machine's network; a job that needs one stays there), and
the job helper's proxy pins nothing.

**Logs** are read from the attempt's log file by offset, never from a pipe: a new attempt streams from 0, and after a
reconnect the hub sends `attach {r, log_offset}` with where its own copy ends. When the attempt has its
`result.json` and its log is all sent, `serve` sends what comes back (below), its rows (`row`) and `finished` with
`result.json`, cleans up and sends `ready`.

**What comes back** (`sync::returned`, `Serve::give_back`), for a job whose spec has `writes_tree` (the hub sets it
when the job declares `writes` or `outputs`): `changes` reads the private copy against `base/` and writes a git patch
(`--full-index` form: an `index` line with both blob ids and the mode, then the hunks) of the text files the `writes`
globs match that differ, were added or were removed; a binary file, a link and a name git would quote are left out,
each with its reason, and the copy's `.git` is never read. `outputs` makes a ustar archive of the regular files the
`outputs` globs match and of `reports/`, folders first. Each goes back in `returned` frames before `finished`; one
over its limit (16 MiB for the patch, 256 MiB for the outputs) is sent `kept`, without its bytes. Glob matching is
`forseti::artifact::glob_ok`, which the hub's `patch_ok` calls too, so both sides pick the same files. A unit that ended without job-exec's result was killed from outside: its
result is written as `infra: killed`. `cancel` moves the record to `Cancelling` and writes the kill reason, then kills the container, so
job-exec writes the verdict, which `serve` reports as `Cancelled`.

**The controller's acts** (allocator design, 5.3.5; `serve::act`, `forseti::control`). The controller holds new starts
while a pressure is over its hold target, then acts on one job at a time, the rank's first (`rank::order`: lowest
priority, youngest, acted on least; never a protected job, the health canary, one near its end or one that holds no
memory). An act names a job and goes to its newest attempt that has not ended (`Serve::live_attempt`, which the pool reads
too): the runner can still end an older attempt that the hub gave up on, and that one is no target.

The machine's memory pressure acts on a job only while free for jobs is under the cache margin (forseti, "Stages"); with
memory free it holds starts and nothing more.

- **Slow:** `CPUWeight=1` (`Order::JobSlow`; the unslow is `Order::JobWeights`), and no memory limit: a job held at a `MemoryHigh` under its need stalls
  without an end, and a kill waits for it too.
- **Shed** (dedicated and away): the kill with the reason `evicted`; the verdict is `shed`, and the hub requeues the job
  against `evict-max`. After `evict-max` sheds the job is protected: no runner sheds it again, and its `oom` ends it
  `needs more than the machine` at once.
- **Freeze** (with swap, in every mode): the cgroup freezer (`podman pause`) and a `froze` frame (`need_mib`, `signal`,
  `pct`, `since_ms`, `box_left_s`), then the push to swap (below). On a dedicated or away machine it comes before the
  shed: a job is shed only when no freeze can help. The rank here is the priority, then builds and checks before test
  jobs (`Running::test_job`: the stage's parser reads test rows, `jobs::parse::Parser::reads_rows`, so no stage name is
  known), then the youngest. A keyed job (its memory never goes to swap), a job in its cooldown and one whose lock other
  jobs share are no candidates. A present machine thaws when every pressure is under its hold target and the memory
  available is over what the thaw needs; a dedicated or away one thaws the most important paused job when free for jobs
  is over it. The thaw needs what went to swap, the growth that the job may still have, and the cache margin
  (`cache-margin-mib`). The cooldown before a
  job may freeze again doubles with each freeze (`2 × 2^(freezes−1)` windows, from the record's freeze count). The
  cooldown is the record's (`cool_until_ms`, the wall clock): the controller says it in `Action::Cool` after each thaw
  and each refused freeze, `serve` writes it, and the facts carry it back (`Running::cool_until_ms`), so a restart of
  `serve` keeps it. The runner thaws the job itself and sends `thawed` (`frozen_ms`). After `freeze-max` the job goes on
  whatever the machine says; only a present machine gives it the one-job kill. One freeze or thaw of an attempt runs at a
  time (`Link::turning`): what a look asks for again before its end is not done twice. A freeze the platform refuses
  (`podman pause` fails) writes nothing: the `control` record says the job runs, the hub hears no `froze`, and the controller hears `Event::FreezeFailed`: the
  job goes into its cooldown and no state names it frozen. A thaw the platform refuses keeps the record frozen (the
  frozen time stays out of the run time), the hub hears no `thawed`, and the controller hears `Event::ThawFailed`: the
  state names the job frozen again. A slow or unslow that cannot be done (no slice, or its properties not written)
  leaves the record as it was, and the controller hears `Event::SlowFailed` or `Event::UnslowFailed`.
- **The push to swap** (`serve/push.rs`): `memory.reclaim` of at most 1 GiB for each step, on the class `serve-reclaim`, one
  at a time. The controller asks for the next step (`Action::Reclaim`) only after a look at the effect of the last one, and
  only until free for jobs is over the cache margin and a quarter of it, so what the machine does not need stays in memory. A
  job whose step moved under a sixteenth of the ask is left alone. The thaw's log line gives the MiB in swap and the time.
  A thaw, a stop or an end drops the steps of its job; a restarted `serve` starts the push again from the look, as nothing
  of it is stored.
- **A full disk** (dedicated and away, `disk-freeze` in `jobs.sizing.control`): with two or more jobs that run and
  `IoFullSystem` at `over` (70 %) for `windows` (15) windows, the first job of the rank is frozen and nothing goes to swap. It
  goes on under `under` (40 %), or after `look` (5) windows in which the pressure did not fall by `fall` (10) points.
- **Starts beside a paused job.** While a job is frozen for memory, only a waiting job of a higher priority may start, by the
  usual start rule and priority room (`StateFrame::above`; the hub reads it in `control::holds_for`).
- **The one-job kill** (present, no swap): the kill with the reason `evicted`, of the rank's first.

**The priority room** (`docs/specs/drgnx/2026-12-20-priority-room-design.md`). `job-waiting` carries the runner's room
head: the first waiting job of the highest priority that the runner could take, with its priority and its need there
(the figure that counts there, `KeyEstimate::counted_mib`, at least the job's declared minimum). A change of the head is the controller's `Event::Head`, the one writer
of `Ctl::room_head`; the head is not stored, and the hub sends it again after each `hello-ok` (a head heard before the
first look is handed to the controller at that look). For an `urgent` or `gate` head (P1, P2), on a machine with swap,
when the start rule fails only on room (no hold target over) and the candidates can free what the head lacks (`Σ need ≥
head need + cache margin − free for jobs`), the controller slows the first candidate (a running job of a lower priority,
not protected, not near its end, not in its freeze cooldown; lowest priority, then youngest), and one window later, if
the head still does not fit, freezes candidates in rank order until their need covers the lack (`Action::Freeze` with
`for_prio`; the `control` record's `for_prio`, `froze.for_prio`, and in the hello list `FrozenInfo.for_prio`). It never
kills for priority. The room ends, and its slowed jobs are unslowed, when the head fits (the controller pulls it), goes,
changes, takes no room, or a hold target is over. What a freeze freed is only what truly left: the freeze's
`memory.reclaim` goes to the job's slice (the cgroup inside the container belongs to the container's own user, and `serve` may not write there), and the room counts the rise of free for jobs since it
acted (`RoomAct::free_mib`), never the frozen jobs' need. With no rise one window after a freeze (no swap taken, the
reclaim moved nothing) the room thaws its frozen jobs (each starts its cooldown) and ends at once, so a freeze that
frees nothing holds the machine one window, not until `freeze-max` (choice A, the user 2026-12-21). A priority-frozen
job thaws, in the reverse of the rank while the thaw rule holds, when no head of its freeze's priority or higher waits; at `freeze-max` it thaws whatever the memory, and its
cooldown starts. The hub shows it as `FrozenWhy::Priority` ("paused by its runner for a waiting P1 job; …"), and a freeze for a
pressure as `FrozenWhy::Control` ("paused by its runner: the memory was short …" or "… the disk was full of work …").

Each act is done first and written in the attempt's `control` record (`jobexec::Control`) once it took (a shed's
`killed` is written before its kill: it says the kill was asked), and a paused or killed job is marked `disturbed`. No slice has `MemoryLow` (the kernel reclaims a job's page cache first, and a cap is a fixed
guard). While it acts, the controller arms one bounded re-read (`Link::reread_at`): the calm that lets it thaw is no
event. Every `state` carries `need_mib` (our jobs' need); the hub shows them with the jobs its store holds frozen as
`load` in `runners/list`.

The user's `jobs pause` of a running job is a `freeze` frame (hub to runner: `r`, `by`): the runner freezes the attempt
and answers `froze` with `by` set; only the hub's `thaw` (`jobs resume`) lets it go. A runner that does not know `freeze`
ignores it and the job stays `running` on the hub. Both are acts (act, check, then record; `serve/act.rs`): the freezer
runs on the control class, and only once it took does the `control` record get `by_user` (the pause) or lose it (the
resume). A pause the platform refused records nothing and sends no `froze`; a resume it refused keeps `by_user`; the next
frame asks the platform again. The start's resume of what an earlier `serve` left paused is the same act. Tests:
`a_user_pause_the_platform_refuses_records_nothing_and_the_next_freeze_asks_again`,
`a_resume_the_platform_refuses_keeps_the_pause_and_the_next_thaw_asks_again`,
`a_user_pause_stands_across_a_restart_from_its_record_alone`.

**The restart story of a freeze (one rule).** Whether an attempt is frozen is the runner's fact: the `control` record in
its folder (`by_user` with who, for the user's pause; the controller's freeze with its figures) is its one store, and
both stand while the cgroup is frozen and go when it is let go. The hub's `Phase::Frozen` is the mirror: set by `froze`, ended by `thawed`, `resume` or the hub's backstop
deadline. After any loss of the hub's knowledge, the runner's `hello-ok` list decides (`AttemptInfo::frozen`,
`Event::Reattached { frozen }`); no frame tells it again.

| Event | User pause (`jobs pause`) | The controller's freeze |
|---|---|---|
| Link lost (hub sees `Detached`) | the phase keeps its start and its time box's end (`Detached::kept`); the runner holds the freeze | the same |
| Hub restart (a new link, a new hello) | the list says `frozen` with `by`: the job is `Frozen` again | the list says `frozen` with the figures: the same |
| Serve restart (the runner's process) | the freeze stands; the list says `frozen` | the freeze stands: the new controller reads the record and thaws it by its own rule |
| Its time box | stops while paused, on the runner as for a freeze; the hub has no deadline for it (`FrozenWhy::has_deadline`): it waits for the user | stops while frozen: the box grows by the frozen time on both sides; the hub's deadline is a backstop (the box left and `freeze-max`) |
| Calm memory | nothing: only `jobs resume` | the runner's thaw, then `thawed` |
| A fail after it | the job's own | the job runs once more, exempt from the retry limits and no fail (`transition::freeze_rerun`) |

A job's CPU and IO weights are written at its start, at a slow and an unslow, and when its priority changes (live resizing,
above).

**The cleanup**, at start, at every hello, at every job end and at every `done` (the hub's drop ends in a `done`), removes
only what is this hub's (`serve::cleanup::plan`, pure). It has no timer: every leak has an event, and a runner that
crashed is cleaned at its next start. Its pass (`Platform::cleanup_pass`: `podman ps`, the unit and slice lists, the
folder scan, the cgroup tree and the removals, each up to 30 s on a busy machine) reads and removes through the `Host`
trait (`SystemHost` on the machine, a fake world in the tests) and runs on a thread of its own (`serve-cleanup`), never in the
loop that answers pings and frames: a pass inline once kept a runner under load silent past the hub's 45 s. One pass
runs at a time; one asked for meanwhile runs when it ends (`Event::Cleaned`). An attempt is alive for the pass while its
record's phase counts (`forseti::attempt::Attempt::counts`: admitted, started, held, cancelling), not by its files or its
unit; the pass reads the records as they are written (`attempts::scan` settles nothing: only the `serve` that holds the
attempts does, at its hello). What it removes:

Every name of an attempt carries its run id `<job>_<n>` (`JobRef::run_id`): its slice, its container, its sidecar
and its `drgnx.job` label. Two attempts of one job never share one, so a pass that ends attempt 1 can't touch attempt 2
(gate c47-all2, 2026-12-21: one slice per job let attempt 1's cleanup stop attempt 2's slice while it ran). The reads
of one pass are seconds apart, so the plan keeps two rules: it stops only what it read as ended, never an attempt
whose folder it did not read; and it never stops what the serve's live map holds (`Owner::held`, the run ids of the
attempts whose record counts), whatever the reads say. `SystemHost` reads the containers before the slices.

- containers of its prefix labelled `drgnx.runner=<hub id>` whose `drgnx.job` attempt doesn't run, the job's
  container (`<prefix>-<run id>`) before its relay sidecar (`<prefix>-px-<run id>`): `jobs::sweep::leftovers`, the
  sweep the hub shares, over `podman ps -a --format json` (a running job's sidecar stays). An attempt keeps its
  containers (its record owns them from before they are made) while it is held; while its folder of this hub is read alive and its record names no unit yet (the listing of
  its units makes a container before the slice is up); while that folder is alive and its slice `drgnx-runner-work-<run
  id>.slice` is up (`cleanup::slices`, from `systemctl --user list-units`; when that can't be asked, the folders alone
  decide); and, with no folder of this hub read, while its slice is up or the slices couldn't be listed. A labelled
  container of a started attempt whose slice is gone is an orphan and goes. A container without the label is never touched (the user's own
  containers, whatever their name);
- this hub's ended units (named in its own attempt records) still loaded;
- the slice `drgnx-runner-work-<run id>.slice` (and the timing slice `drgnx-runner-timing-<run id>.slice`) of an
  attempt of this hub that the pass read as ended (finished or lost): systemd keeps an empty slice up until it is
  stopped (`systemctl --user stop`). A held attempt, one any hub's record shows alive and one whose unit
  `<prefix>-<job>-<n>` is active keep their slice, and so does a slice whose folder the pass did not read;
- a failed `libpod-conmon-<id>.scope` (it keeps its slice loaded) whose `Slice` is a slice of ours, whose attempt
  nothing holds, and whose container `podman container exists` says is gone (`systemctl --user reset-failed`);
- the cgroup folders under the slice of such an attempt, deepest first, after the slice is down (the pass reads again
  once a slice was stopped): podman makes them and systemd does not remove them. Each goes by `rmdir`, so the kernel
  refuses one that holds a process. An attempt with no folder and no slice loses its empty cgroups too. Nothing here is
  decided while the slice list could not be read.

Job folders and old bundles are disk items: the disk guard (above) removes them through the register, by its policy.

So two hubs on one runner, with one root and one prefix, never remove each other's containers or units, and an update
keeps the old bundle while its attempts run.

## bench

```
sleipnir bench --root DIR --image DIGEST
```

How fast the runner is, for placement's finish-time estimates; the hub records the result in the runner's registry
record. A fixed workload runs in one capped container (1 core, 512 MiB, no network, the shared argv, in its own job
slice `drgnx-runner-work-bench.slice`, named `drgnx-bench-bench`): sha256 over 256 MiB, then 128 MiB written and
synced into `<root>/bench/target`. The container times both parts itself (podman's start-up isn't counted) and prints
them with its own `memory.max` and `cpu.max`. The result, as JSON on stdout:

| Field | What |
|---|---|
| `speed` | `REFERENCE_S` (2.0 s, a current desktop core with an NVMe disk) over the measured seconds: higher is faster |
| `cores`, `mem_mib` | the cores jobs may use and the machine's memory, from the probe |
| `link_hint` | the default route's interface speed in Mbit/s when the kernel knows it; the hub measures the link itself |

The run is bounded at 120 s, start-up included: past it the bench fails and removes its container. The caps it ran
under go to stderr.

## The watchdog

```
sleipnir watchdog --provider aws|gcp --idle S --lifetime S --unattended S --root RUNNER_ROOT --dir DIR [--poll S]
                  [--poweroff-limit S]
```

A cloud machine's own end (design §6.7.6), a system unit in drgnx's image, so it works with the hub gone, asleep or
without credentials. In the image the unit (`drgnx-watchdog.service`) runs it with `--root
/var/lib/drgnx/runner` (the runner folder the image build makes, owned by the `runner` user) and `--dir
/var/lib/drgnx/watchdog` (its `StateDirectory`), so `serve` on that machine runs with the same root and
`--watchdog /var/lib/drgnx/watchdog`. Every `--poll` seconds (default 5, `watchdog::POLL_S`; the cloud settings give it
in the user data as `drgnx-watchdog-poll`, which the first boot writes to the unit's environment) it looks at three
things:

- **the jobs:** the attempt folders under `RUNNER_ROOT/jobs/` whose record is not closed: running, or a result waiting
  for the hub. It reads the folder, so it needs no `serve`.
- **the hub:** `RUNNER_ROOT/heartbeat.json`, `{contact, offer}` in Unix seconds, which `serve --watchdog DIR` writes:
  `contact` at the hub's frames (at most every 5 s), `offer` at each offer (at once).
- **the provider's notice:** AWS IMDSv2 (`PUT /latest/api/token`, then `spot/instance-action` with the token; the
  instance's hop limit of 1 is enough on the machine itself), or GCE's `computeMetadata/v1/instance/preempted` with
  `Metadata-Flavor: Google`.

What it does is `watchdog::decide(provider, limits, look)`, pure (`Look {now, booted, last_job, jobs, heartbeat}`;
times before the boot count as the boot):

| | AWS | GCP |
|---|---|---|
| no job for the idle time, counted from the last job and the hub's last offer | `systemctl poweroff`, `Why::Idle` | writes `DIR/idle` (since when); `serve` sends `idle {since}` and the hub deletes the machine |
| the unattended lifetime since the hub's last contact (or the boot), whatever runs | `poweroff`, `Why::Unattended` | nothing: the provider's `terminationTime` |
| the lifetime since the boot, whatever runs | `poweroff`, `Why::Lifetime` | nothing: the provider's `terminationTime` |

Pings alone never keep an idle machine: the hub stops a machine it has no work for by sending it no offer, so "the
idle stop through the watchdog" needs no call. It never runs `halt` (that leaves an AWS instance running); a power-off
of an instance started with `InstanceInitiatedShutdownBehavior=terminate` ends it and its volumes. On GCP a guest stop
would leave a stopped VM with a billed disk and clear its deadline, so it never powers off. The boot time comes from
`/proc/uptime`, so a restarted watchdog keeps the lifetime; its idle time counts from its own start (it can't know when
the last job ended before it). A power-off command may take `--poweroff-limit` seconds (default 60,
`watchdog::POWEROFF_LIMIT_S`; the user data's `drgnx-watchdog-poweroff-limit`); a failed or late one is tried again at
the next look; `DIR/poweroff` says why. A GCP machine never powers off, so its config names no such limit.

A notice is written once to `DIR/preempting` (the time the machine goes, Unix seconds; GCE gives none, so its time is
the moment it was seen). `serve --watchdog DIR` reads `DIR/preempting` and `DIR/idle` every 2 s and sends
`preempting {at}` once and `idle {since}` at each new value. The hub stops offering to that runner, and its attempts end
`infra: preempted` and requeue at once: neither a strike nor an eviction.

It writes only in `DIR`, its own folder (root's in the image), each file by a new temporary file and a rename, and reads
the runner's files with `O_NOFOLLOW | O_NONBLOCK`, regular files only, at most 64 KiB (`watchdog::read_small`), so a
job that plants a link or a FIFO there can't steer a root process. The metadata requests are plain HTTP with a 2 s
limit. A test build adds `--clock-file F` (the time is F's number, and the boot its first reading), `--poweroff-cmd PATH`
and `--metadata-url URL` (`ratatoskr-mock cloud`'s `/__metadata/<instance>`). Built with `runner` on Linux only; any
other build refuses the mode.

## Tests

`cargo test -p sleipnir --no-default-features --features linux` runs the pure rows: the contract's refusals from
`podman info` fixtures, the kernel's file formats, a process's start time, the argv's fixed flags and the runner mount set, the shim, the unit's properties, the parsers, `result.json` and the
kill reason's precedence. `--features sync` (the Android shape) runs sync's rows: the capture, the hardened
git, the slots and their escape rows, each with temp repositories and real git. `cargo test -p hofr` runs the
protocol's rows `[D]`: every frame round-trips, unknown fields and frames are ignored, a key frame is never loggable
or printed, chunks over 1 MiB are refused, a job frame without its nonce doesn't parse, and a property that the reader
never panics on any bytes. The default features add `serve`'s rows: admission takes its room from the controller's `state` frame and writes
nothing for another scheduler (`[D]`), the cleanup's plan matches
prefix and label only (`[D]`), the bench's readings, speed, result shape and capped argv (`[D]`), and the watchdog's
table on AWS and GCP, its notices, answers and options (`watchdog::`, `[D]`, a test clock). The bench's
runner-host row (`bench_runs_capped_and_under_2_minutes`, `[C]`) needs the default features: build `runner_host`
without `--no-default-features` for it.

`tests/fleet_serve.rs` plays the hub over real SSH to a real `serve` in the fake fleet (`#[ignore = "fleet"]`,
`test/runners/README.md`, "Fleet rows"), every row `[C]`: a new `serve` lists the running attempt after a cut
channel and reattaches it; `serve` ends at `bye` and at an EOF and leaves nothing enabled, loaded or written outside
its root; two hubs on one root and prefix never clean each other's; an update keeps the old bundle while its job runs;
the log after a reconnect comes from the file by offset, byte for byte; linger is reported at every `hello`. The
hub's `tests/fleet_runners.rs` `watchdog::a_spot_notice_requeues_at_once_with_no_strike` (`[C]`, `fleet.sh up
--runners 1 --cloud MOCK`) runs a real watchdog on a fake runner against the mock's metadata for a seeded instance:
the mock's spot notice reaches the hub as `preempting`, and the parked job's attempt requeues with no strike.

`tests/runner_host.rs` holds the rows that need a real user manager, cgroups and podman. They are
`#[ignore = "runner-host"]` and run only inside a fake runner (`test/runners/README.md`), never on a developer's
machine: build the test binary, then `fleet.sh host <binary> [FILTER]` runs it with `--ignored` in every runner (and
takes the `sleipnir` binary along for the job-exec rows). A child process such a test needs is the test binary again,
running one of the file's `child_*` entries. The rows: the fake runner's own checks (`fleet.sh s1`), the slice tree taking a container (cgroup path, cpusets both ways, the
cap, OOM scores), the cap's step ending in a kernel OOM below oomd's limit, a job in its own slice, an OOM as `oom`, a
keyed job without `memory.swap.max` 0, and a job outliving its starter.

`tests/runner_host_sync.rs` holds sync's runner-host rows, built with `--features test-hooks` and run the same way:

- `origin_fetch_with_a_token_leaves_no_file`: a fetch from a smart-HTTP origin (git's `http-backend` behind a small
  server in the test) that answers only with the token; afterwards no file under the runner folder, `/tmp` or the
  runner's home holds the token or its Authorization header;
- `push_into_the_mirror_runs_no_hook`: a push through `sleipnir git-receive` into a mirror with every receive hook
  planted, and a planted `core.hooksPath`, runs none of them; a path outside the mirrors is refused;
- `guard::a_symlink_planted_in_a_cache_is_never_followed`: links in a cache to a sentinel outside the root, and links
  where a cache or project folder belongs; after the register's plan and apply below the floor the cache is gone, the
  sentinel is untouched, and an eviction through a planted link is refused;
- `guard::never_removes_an_image_we_did_not_pull`: the fake runner's base image (not ours) and an imported image
  registered as ours, past the newest two of its name; only ours goes, and not while it is pinned; an order naming
  the base image is refused;
- `origin_fetch_with_a_deploy_key_leaves_no_file_and_no_agent`: real `sleipnir sync-fetch` children (a test-hooks
  mode taking the deploy key on stdin) fetch over `ssh://` through a fake `ssh` first on PATH, which records what the
  per-fetch agent holds, parks on a FIFO while the test scans the runner folder, `/tmp` and the home for the key, then
  runs `git-upload-pack` on a local origin. The agent holds the key, no file does, and after the fetch the agent's
  socket and process are gone; the same after a fetch the origin fails and after a key the agent can't load.

`tests/runner_host_helper.rs` holds the job helper's runner-host rows (`--features test-hooks`, default features),
each `[C]`: the helper is not dumpable (its `/proc` files aren't its user's, unlike a plain child's); the helper
started by job-exec runs in the job's unit and slice and dies with the unit; and below the floor (the folder's
`test-machine.json`) the job that grew most is stopped `infra: disk` before any other. The keyed rows (`relay_keys::`,
`#[ignore = "keys"]`, with the relay's image from `DRGNX_TEST_PX_DIR`) run on the Fedora VM gate, once as an
unconfined user and once as a confined `staff_u` one: a keyed job's command has the variable in its own
`/proc/<pid>/environ` and only `lo`, while `podman inspect` and the stored config hold the names only (and the start
cost is printed); a key that never comes is 75 with the helper's record, an unlisted one is refused; no other
namespace (none, the host's, a second job's) reaches the name; the job can neither bind the name (px in the job exits
2) nor get a key from the proxy port; and the sidecar has `RLIMIT_CORE` 1, is not dumpable, refuses the test-hooks
flags, and leaves no core when it aborts. The unit rows `[D]`: a key frame's value held in a locked buffer that is all
zeros just before it is unmapped, only listed names taken or served, the allow-list's metadata and link-local refusals
and the proxy's `403` for a listed name that resolves link-local, the disk watch's pick, the key-timeout record's
verdict, and `drgnx-key exec` in the argv with names only.

`tests/fleet_sync.rs` holds sync's fleet rows (`#[ignore = "fleet"]`), run from the fleet's harness over real SSH
(`fleet.sh test 'sync::'`, with `sleipnir`, `drgnx-key`, `drgnx-njosn` and `drgnx-view` in `/fleet/share`: a `serve` whose
bundle lacks one refuses the health check, and its runner is never ready). A row's runner root is on the fake runner's
storage volume when there is one, where an overlay mounts and the pool has layers. `sync::a_dropped_bundle_resumes_not_restarts`
sends a 10 MiB bundle, cuts the link at 40 % once the runner has announced that offset, reconnects, and checks that the
runner resumes there: at most 60 % plus 1 MiB is sent again, and the commit arrives in the mirror. Its rows
`pool_rows::waits::` [C] are the wait for a pool folder with a real `serve`, real jobs and real folders (the queue is in
the row's process): three scratches that arrive while their build's folder merges or owes its walk wait in the hub and
start from the build, by the event of the folder's lock alone; the same with a `serve` that dies between the refusals and
`outputs-free`; and a scratch folder that is still held at its job's end goes with no restart. The first two print for each
scratch the folder it started from, its wait, its refusals and the time from the lock's end to its start.

## Fetch artifacts and networked jobs

- Store kinds are `image`, `command` and `fetch`. `fetch::finish` writes `fetch.json` (key, root hash, inputs,
  `hosts_opened`, bytes). `files::fetch` downloads named files (all lines and hosts are checked first, files are
  written as `.NAME.part` and renamed all or none). `Get` streams a body into a sink, so a file is never held whole in
  memory. `ProxyGet` is its HTTP transport: bifrost's `Upstream::through` (hyper-util over rustls) sends each request
  through the job's proxy as a CONNECT tunnel and follows up to 5 redirects; the proxy allows or refuses each host.
  A `files`-preset job that calls `files::fetch` is the W2 presets' work.
- `fetch.json`'s `hosts_opened` are the hosts the job's proxy connected to: the helper appends each `Reached` host to
  the attempt's `net-reached` file, and `artifacts::done` reads it.
- `fetch.json` also holds the entry's `name` and `made` (epoch s), both from `fetch::finish`, the one writer.
  `fetch::newest` reads the store's committed `<project>@<variant>@fetch@*` folders at each call (no cache) and gives
  the newest of the same name whose key is not the one being built. For a fetch whose steps name `{prev}`,
  `artifacts::prepare` makes a hard-link copy of it at `<job>/prev` (`fetch::link_copy`; an empty folder when there is
  none) and mounts it read-only at `/art/_prev`: the disk guard may remove the original during the job, and the copy
  goes with the job's folder. A fetch that also uses an artifact named `_prev` is refused.
- `UseMount::At` mounts a store tree read-only at `/work/AT`. `UseMount::Cow` mounts it as the lower of the runner's own
  overlay ("The job's own mounts").
- `Frame::Start.net` carries the project's `net` allow entries (normal form, serde default). `net::check_launch_hosts`
  checks the job's hosts against them before launch. The proxy appends refused targets to a file that `finish` puts
  into the result as `net_refused`.
- A job with hosts gets private caches (`sync::cache::for_network`) and no pooled outputs. `Platform::attempt_ended`
  removes them. The macOS proxy does not write the refused file yet.
