# Fake runners and the fleet harness

Tests that need machines to talk to over SSH run against containers that act as runners: Fedora 45 with `sshd`,
systemd as PID 1, the user `runner` (lingering, with the `memory pids cpu` controllers delegated to its user manager)
and rootless podman inside. A fleet is N of them plus one harness container on one podman network.

```
fleet.sh up --runners N [--max-sessions K] [--no-linger | --no-linger-on I] [--sshd-opt OPT]... [--cloud MOCKBIN]
            [--base-tar FILE --runner-rootfs DIR --hub-rootfs DIR]   # offline (the `fleet` stage, below)
fleet.sh exec I -- CMD...      # in runner I (1-based), as `runner`, with its user manager's environment
fleet.sh check I               # runner I's controllers are delegated as the caps need (`up` checks every runner)
fleet.sh put FILE...           # copy files to /fleet/share in every runner (read-only there)
fleet.sh test FILTER           # $DRGNX_FLEET_TEST_BIN --ignored FILTER, in the harness
fleet.sh host BIN [FILTER]...  # a runner-host test binary in every runner, as `runner`, with --ignored
fleet.sh s1                    # build sleipnir's runner-host tests and run the fake runner's own checks
fleet.sh check-linger          # ssh in, start a unit, ssh in again: the unit is still active
fleet.sh status | down
```

`fleet.sh` starts podman itself, so a slot script must not wrap it in the dev container. Put `--container` first (the
slot scripts read it as "this command handles its own containers"; `fleet.sh` drops it):

```
DRGNX_FLEET_PREFIX=bld-fleet $HEAVY test/runners/fleet.sh --container up --runners 2
```

Containers are named `$DRGNX_FLEET_PREFIX-<run>-r<i>` and `...-hub` (`<run>` is the worktree's name, or
`DRGNX_FLEET_RUN`); `down` removes only those and the network `fleet-<run>`. The keys, the ssh config and the
harness's HOME live under `.claude/tmp/fleet/<run>/`.

## What the runner container needs

Found by the spike (rootless podman as the outer engine):

| Flag | Why |
|---|---|
| `--systemd=always` | systemd runs as PID 1 and gives `runner` a user manager |
| `--cap-add SYS_ADMIN` | without it the inner `newuidmap` gets EPERM writing a uid_map (rootless podman inside cannot start) |
| `--security-opt unmask=ALL` | without it the inner crun cannot mount `/proc` ("mount `proc` to `proc`: Operation not permitted") |
| `--security-opt label=disable` | as `ctr.sh` |
| `--device /dev/fuse`, `--device /dev/net/tun` | fuse-overlayfs storage; slirp4netns |
| `--memory`, `--memory-swap` | runners 3g and 4g: 1 GiB of swap, which a paused job's memory goes to; harness 2g and no swap |

The image also needs `newuidmap` and `newgidmap` made setuid (a rootless image build drops their file capabilities), a
subuid and subgid ranges for `runner` inside the 65536 ids the outer container maps (`1:999` and `1001:64535`: every id
but 0 and its own, so an inner container's uid 65534, the relay sidecar's, is mapped), and the
`/etc/systemd/system/user@.service.d` drop-in `Delegate=memory pids cpu cpuset io`.

A container started by `podman run` inside a unit lands under `user.slice`, not under the unit's slice, unless it is
given `--cgroup-parent=<slice>`; `a_capped_container_runs_in_a_transient_slice` pins that.

## When `up` returns

`up` waits on announced states, never on time: the runner's system bus answers (`busctl --watch-bind=yes` waits for its
socket; before that, `systemctl --wait` fails at once), the system has booted (`systemctl is-system-running --wait`; the
base image is loaded by then), and `runner`'s own user manager says it is running (`systemctl --user
is-system-running --wait`). Then `check I` must pass for every runner, or `up` fails naming it:

- `runner`'s user manager is `running` (or `degraded`);
- `user@1000.service`'s `cgroup.subtree_control` hands `memory pids cpu` to its units;
- rootless podman, as `runner`, is on the systemd cgroup manager and sees `memory pids cpu`.

On a failure it prints where the controllers stop: the runner's root `cgroup.controllers` and
`cgroup.subtree_control`, and the user manager's `cgroup.subtree_control`. Runners have been seen (about 1 boot in
70) that booted with the user manager running and the base image loaded, yet with no controller delegated to the user
manager (its `cgroup.subtree_control` empty, and no `pids` for system services), for their whole boot: waiting never
changes that state, so `up` refuses such a runner instead of handing it to tests whose caps would then fail.

## Runner-host tests

`sleipnir`'s `tests/runner_host.rs` holds the rows that need a real user manager, cgroups and podman
(`#[ignore = "runner-host"]`): the fake runner's own checks (what `fleet.sh s1` runs), the slice tree, job-exec and
OOM. They run only inside a runner:

```
cargo test -p sleipnir --no-default-features --features linux --test runner_host --no-run   # in the dev container
fleet.sh host target/debug/deps/runner_host-HASH [FILTER]...
```

`host` copies the binary (and the `sleipnir`, `drgnx-key` and `drgnx-term` binaries beside its `deps/`, which the job-exec,
key and terminal rows start) into `/fleet/share` and runs it in every runner with `--ignored --test-threads=1`
(`DRGNX_TERM_BIN` names the terminal worker). The hub's `tests/term_scope.rs` runs this way too: a terminal's worker
outlives its hub's unit under `KillMode=mixed` (docs/develop/terminal.md).

## Fleet rows

Rows that play the hub (`#[ignore = "fleet"]`, `sleipnir`'s `tests/fleet_serve.rs`) run in the harness and reach
the runners over real SSH:

```
cargo test -p sleipnir --features test-hooks --test fleet_serve --no-run   # in the dev container
fleet.sh up --runners 2 --no-linger-on 2
DRGNX_FLEET_TEST_BIN=target/debug/deps/fleet_serve-HASH fleet.sh test --test-threads=1 serve::
```

The hub's transport rows (`ratatoskr`'s `tests/fleet_link.rs`) and its runner rows (`tests/fleet_runners.rs`)
are gated the same way, by the `fleet` feature:

```
cargo test -p ratatoskr --features fleet --test fleet_link --no-run      # in the dev container
cargo test -p ratatoskr --features fleet --test fleet --no-run   # fleet_runners:: and fleet_registry::, fleet_sync::, fleet_keys::, term_scope:: are rows of it too
```

`fleet_real_path::` (same binary, built with `test-hooks`) starts the real hub binary: `target/debug/drgnx`, copied
beside the test's `deps/` with the bundle binaries. It adds `r1` with `runner add` and runs one check through `jobs
check` (docs/develop/ci.md, "The real-path row"). The fleet's hub and runners are containers on one kernel, so they
share its boot id, by which `runner add` refuses the hub's own machine: the row's hub takes `DRGNX_TEST_HUB_BOOT_ID`
(read by a test-hooks build only) and stands for another machine. Its second row runs a small project with output keys
(`keys = "output"`) whole, filtered, whole again, and with a filter that names no test: the filtered runs record nothing,
and the last one is no pass. That row does not run while output keys are off (until after v1): the hub refuses its pack,
and the `fleet` stage lists it as NOT RUN with this reason. It does not cover a stage's
`prepare`, cargo's listing of programs or nextest. Its third row closes the link with `runner bench` and `runner remove`
on an sshd with `MaxSessions 3` (it reads the settings that `fleet.sh` gave sshd from `/fleet/sshd.conf`): each step after
a close finds the sessions free. Another row runs one stage on two presets of a small project that differ in one program:
with the programs that the image has, the stage runs and finds the preset's cache mounted where its variable says; with one
more, the job ends before its command, and its log names the program, the image and the line to write. The row
`a_stage_lists_its_units_on_a_real_runner` runs a stage with `split = "units"` and declared keys: the units run and have
records, the same tree again runs nothing, a change in one unit runs that unit, a listing that fails is red and the command
does not run, and a listing that loses a unit runs whole and records nothing. It does not cover cargo's own listing.

`test` copies the programs of the runner bundle that it finds beside the test's `deps/` into the share and tells the rows
where the share is (`DRGNX_FLEET_SHARE`); `put FILE...` copies them from any other place. Each `ratatoskr` row installs the
whole bundle into its own runner root (`<root>/bin/test/`): the list is `fleet_root::programs`
(`crates/hub/ratatoskr/tests/support/fleet_root.rs`), and a row fails at once when the share lacks one of them, because a
`serve` with a part of the bundle refuses the health check. The root is on the runner's storage volume where there is one.
A runner's `/proc/pressure`, `/proc/meminfo`, disk and power supplies are the host's, so each row also writes
`test-machine.json` into its root: a quiet machine with room (and, for a `workstation` runner, on mains power), whose
figures the `test-hooks` build admits on (`sleipnir.md`, "The machine probe"). A busy or nearly full host never
refuses a row's job; a row that wants the runner busy or full rewrites the file.
Runner 1 lingers and runner 2 (`--no-linger-on 2`) doesn't. The rows can't be root in a runner, so a row that turns
linger on writes `enable-linger` into the share: the image's `fleet-linger.path` sees it and runs
`loginctl enable-linger runner`. A row that turns it off writes `disable-linger` (`fleet-nolinger.path`), and removes
the file once `loginctl` says so. The share is every runner's, so either file turns linger on or off on all of them.
Each service stays active once it ran (`RemainAfterExit`), and the other one stops it (`Conflicts`): a oneshot that
ended would be started again and again while its file is there, until systemd's start limit fails the path unit and
the next request is never heard.

## The link drills

`ratatoskr`'s `tests/fleet_drills.rs` holds the drills: rows that break the hub's link to a runner mid-job (a
master told `-O stop`, the connection frozen 3 minutes under a keyed job with a network grant, `serve` stopped 5
minutes, the hub restarted with and without the editor, a changed host key, linger turned off between two `hello`s) or
let the runner's own guards stop a job (disk below the floor), and four jobs over one link's three
sessions. Each proves its outcome from state: the job's attempts in the hub's `runtime.db`, the queue's rows, the
runner's own log and attempt record, no key bytes on the runner, the job's proxy's answers. `drills.sh` runs every row
5 times on a fleet of 2 runners with `--max-sessions 3`, through the heavy slot (`test` shares the relay sidecar
`drgnx-px-<arch>-linux-musl` too, for the networked job):

```
cargo test -p ratatoskr --features fleet,test-hooks --test fleet_drills --no-run   # in the dev container
cargo build -p sleipnir --features sleipnir/test-hooks --bins
cargo build -p ferja --bin drgnx-px --target x86_64-unknown-linux-musl --target-dir target/fwd
cp target/fwd/x86_64-unknown-linux-musl/debug/drgnx-px target/debug/drgnx-px-x86_64-linux-musl
DRGNX_FLEET_TEST_BIN=<the binary> $HEAVY test/runners/drills.sh --container [--times N] [--timing] [FILTER]
```

It prints one line per run and `ROW PASSED/N` per row, keeps each run's log under `.claude/tmp/drills/`, and exits 0
only when every run passed. The rows play the hub with its own parts (the transport, the link session, the queue on a
`runtime.db`); the time a cut or a suspend lasts is the queue's clock moved on, never a wait. `--timing` adds the
fleet throughput row (a 40-job set on 2 runners within 0.6 × its wall on 1), a timing row the timing lane only names.

The same file's `net::` rows are a networked runner job's: it reaches only the hosts its grant lists through its relay
sidecar and the helper's proxy (an unlisted host 403, the loopback only, a direct address unreachable), its container
and sidecar are gone once it ended, and the reserved `host.drgnx.internal` is refused on a runner whatever the port.
They run as the drills do, with `fleet.sh test net::` on one runner.

## Cloud machines

`up --cloud MOCKBIN` adds a mock cloud: `ratatoskr-mock cloud` (`docs/develop/testing.md`, "The cloud mock") in a
container `<prefix>-<run>-cloud` on the fleet's network, driving a podman API socket of the run's own
(`podman system service`, stopped by `down` by its PID). Each machine the hub starts through it is a fake runner
`<prefix>-<run>-cloud-<id>`, so `down` removes them too; `test` passes the harness
`DRGNX_TEST_CLOUD_ENDPOINT_AWS=http://<prefix>-<run>-cloud:8080/`. Nothing leaves the fleet's network.

A machine gets `DRGNX_FAKE_CLOUD_METADATA` (its metadata URL at the mock), which turns on the image's
`fleet-cloud-init.service`: what the real image does at first boot. It makes new host keys, reads the CA and the
principal from its user-data (IMDSv2: `drgnx-ca: …` and `drgnx-principal: …` lines), makes sshd certificate-only
(`TrustedUserCAKeys`, `AuthorizedPrincipalsFile`, `AuthorizedKeysFile none`, `MaxAuthTries 2`), and prints its host
keys on its console the way cloud-init's `write-ssh-key-fingerprints` does: the fingerprints through
`logger -s -t cloud-init`, then the keys. A container has no serial port and systemd as its PID 1 sends nothing to
`podman logs`, so the console is the file `/run/fleet-console`, which the mock reads (`podman exec … cat`) and serves as
`GetConsoleOutput`. The rows are `ratatoskr`'s `tests/fleet_cloud.rs` (features `fleet,test-hooks`):

```
cargo build -p domr --bin ratatoskr-mock                                                  # in the dev container
cargo test -p ratatoskr --features fleet,test-hooks --test fleet_cloud --no-run
fleet.sh up --runners 0 --cloud target/debug/ratatoskr-mock
DRGNX_FLEET_TEST_BIN=target/debug/deps/fleet_cloud-HASH fleet.sh test --test-threads=1
```

A machine also gets what a runner gets (the mock's `--run-opt`: the devices and caps for rootless podman, the share and
the base image), so the cloud drills
(`mod cloud`) install the shared `sleipnir` in a runner root on it and run its watchdog as a user unit with
`--clock-file` and a `--poweroff-cmd` that posts the mock's `poweroff` knob for that machine: a limit comes due when a
row writes the clock, and the power-off ends the instance as `InstanceInitiatedShutdownBehavior=terminate` does. The
drills: a spot notice requeues with no strike and no red, through to the machine taken back; with the hub gone, an
idle machine ends at its idle time and a busy one at the unattended lifetime after the hub's last contact; with the
credentials expired nothing starts, the sweeper pauses, a machine's watchdog still ends it, and the sweeper's first
pass after the login ends what is past its lifetime. Build `sleipnir` with `test-hooks` first (`test` shares it).

## The fleet in a runner job: the `fleet` stage

The `fleet` stage of drgnx's pack runs the fleet inside one runner job that has the runner's `nested-containers`
feature (docs/guide/runners.md, "Containers inside a job"). Grant it once, on your own runner, for this project:
`ratatoskr runner feature NAME nested-containers on --project drgnx`. The fake runner's image starts `FROM` the base by
digest, so its build needs that digest on the project's image list (`ratatoskr jobs allow drgnx image sha256:…`, the
digest of `images.pin`) and the `build-net` grant that every image build has. The stage is in no pipeline and not in
`[gate]`; run it by name: `ratatoskr jobs check WORKTREE fleet` (rows: `fleet=ROW,ROW`). The `nested-plain` stage runs
the row of a job without the feature (sleipnir's `nested_job` `plain::`).

The job has no network, so its images come as artifacts, never a pull or a build in the job:

| Artifact | What it is |
|---|---|
| `fleet-base` | the base image at the digest of `images.pin`, as an OCI archive (`fleet-base.sh`, `skopeo copy` by digest) |
| `fleet-runner-image` | the image of `fake-runner/Containerfile`, which starts `FROM` the same digest; the job gets its root file system |
| `ci-fleet-image` | the job's own image (`test/container/Containerfile.fleet`): the Rust image and podman, crun, netavark, skopeo |

`fleet-stage.sh BASE_DIR ROOTFS [ROW...]` points the job's podman at the job's `/tmp` (the root file system is
read-only), loads the base
archive, builds the rows' binaries (each row runs the test binary that cargo's JSON message names, never a path
guessed under `target/`), runs the job's own rows (`nested`: sleipnir's
`nested_job`; `up` compiles nothing and only brings the fleet up and down, the quick check of the fleet itself), then brings the fleet up offline and runs the runner and harness rows (`host:BIN::FILTER`,
`BIN::FILTER`, `sleipnir:BIN::FILTER` for a harness binary of sleipnir, `hub:BIN::FILTER` for a fleet binary of
ratatoskr that runs in every fake runner with the hub's program at `/fleet/share/drgnx`; the runner's root file system is copied to the job's `/tmp` first, because an overlay over the
artifact's folder passes the kernel's stacking depth), and always takes it down. With no row named it runs its default list (the job's rows, the fake runner's
own checks and the jump-host row of `fleet_link`).

Each test of a harness row runs alone, with 300 s, and the next one runs after a failure too. The end of the job's log has
one line for each: `ok`, `FAILED`, `TIME LIMIT`, or `NOT RUN` with the reason. A row that ran no test fails the job. A row
named more than once runs that many times. A test that failed is followed by what r1's sshd said meanwhile (each
session's start and close). With a `fleet_drills` or a `fleet_real_path` row in the list, every row runs with `MaxSessions 3`, else with 10. Some
tests can't run in this stage, and it says so, never `ok`:

| Test | Why not here |
|---|---|
| `fleet::fleet_fixtures::`, `fleet::fleet_results::` | the `fleet-fixtures` stage runs it: it has the image of the fixtures' tools |
| `fleet::fleet_hub::` | its hub runs inside a fake runner, not in the harness: `hub:fleet::fleet_hub::` runs it here |
| the drills' `a_set_spreads_…` | a timing test: `drills.sh --timing`, on a quiet machine |
| `fleet_link::transport::needs_login_from_a_forcecommand_banner` | its runner answers each session with a login banner: it runs here when it is the only row named |

A row of `fleet_cloud` or `fleet::fleet_runners::` brings the mock cloud up too ("Cloud machines" above; the stage builds
`ratatoskr-mock`): `fleet=fleet_cloud::` runs its five rows. A failed row prints the mock's words and each machine's.
Each row that ends a machine or refuses one prints its `end state:` line, so a passed row shows what it saw.

The rows of `ratatoskr`: `fleet=fleet::fleet_sync::pool_rows::,fleet::fleet_runners::,fleet::fleet_keys::,fleet::fleet_real_path::,fleet_drills::`
(with a row of `fleet_drills` the runners take 3 sessions on one connection, as `drills.sh` asks). `fleet.sh up` takes
the offline mode from three options:

```
fleet.sh up --runners N --base-tar FILE --runner-rootfs DIR --hub-rootfs DIR
```

- `--base-tar FILE`: each runner gets FILE as `/fleet/base.tar`; nothing is pulled.
- `--runner-rootfs DIR`: each runner is `podman run --rootfs DIR:O /sbin/init` (an overlay over the read-only
  folder); nothing is built.
- `--hub-rootfs DIR`: the harness is `podman run --rootfs DIR:O` (in the stage, the job's own root: it has the ssh
  client and the toolchain).
- The fleet's network is `--internal --disable-dns` then: no uplink, no forwarding, and no name server. The job's root
  has no `/etc/resolv.conf` and is read-only, and the name server (aardvark-dns) does not start without one. Each
  container gets a fixed address on `10.91.0.0/24` (`DRGNX_FLEET_NET`: the first three parts of another network; the
  hub `.2`, runner N `.(10+N)`) and every fleet name in its
  `/etc/hosts` (`--add-host`). With `--cloud` the mock is at `.3` and its machines at `.101`, `.102`, …: the harness and
  the machines reach it by its address, and it gives each machine's address as `ipAddress`.
- `/dev/fuse` and `/dev/net/tun` are given to a runner only where they exist. A job has neither: the runners then keep
  their podman storage on a volume of the fleet's own folder with the kernel's overlay (no fuse-overlayfs). Their
  `/var/tmp` is such a volume too: `podman build` puts an overlay over its context there. A cloud machine gets the same
  two, made by `up` for the first 16 machines.

**`runner`'s rootless podman under `no_new_privs`.** A job keeps `no-new-privileges` on, and it passes to every
child, so in a fake runner inside a job the setuid `newuidmap` gains nothing and `runner` could not map its ids. So
the fake runner's image gives `runner`'s sessions the two capabilities the map needs, `CAP_SETUID` and `CAP_SETGID`,
as ambient capabilities (which `no_new_privs` does not block): its user manager (a `user@.service` drop-in,
`AmbientCapabilities`) and its PAM sessions of sshd and runuser (`pam_cap.so keepcaps defer`, a `^` line in
`/etc/security/capability.conf`). They are capabilities of the job's own user namespace only. This is in the fake
runner's image only: a real runner and a normal job change nothing (the user, 2026-12-21). The row
`rootless_podman_as_runner_maps_many_ids` (sleipnir `runner_host`) proves it.

## The fixture projects: the `fleet-fixtures` stage

The rows `fleet::fleet_fixtures::` (`crates/hub/ratatoskr/tests/fleet_fixtures.rs`) run six small projects that are not
drgnx (`test/fixtures/projects/`: rust, node, go, python, cmake, zig) through the real hub and `r1`. For each project, the
stages `build`, `test` and `lint` pass, a second check of the same tree runs nothing, `jobs green` is 0, and it is 1 after
an edit. One more row makes a test of the go project fail and reads the red. Run them by name:
`ratatoskr jobs check WORKTREE fleet-fixtures` (one row: `fleet-fixtures=fleet::fleet_fixtures::NAME`).

The rows `fleet::fleet_results::` (`fleet_results.rs`) use the rust project for the results of builds: two checks whose
builds end together, a runner whose processes are all killed, and a disk that is full of needed results.

The stage is the `fleet` stage with one more artifact, `fixture-tools`: one image with the tools of all six languages
(`fixture-tools/Containerfile`, from the base of `images.pin`). The script loads it into `r1`'s podman before the rows. The
`fleet` stage does not use it, so only this stage pays for it. It needs the same feature as `fleet`, and it is in no
pipeline and not in `[gate]`.

**Not proved here: the build of another project's image by a runner.** The fleet has no network, so a row writes the digest
of the loaded image into the project file of its clone, where the fixture names its own `image` artifact. To prove it by
hand, on a runner of your own that has a network:

1. Copy `test/fixtures/projects/NAME` to a new folder and make it a git repository with one commit.
2. `ratatoskr jobs project add FOLDER --name fixture-NAME`, and read its id with `ratatoskr jobs project list`.
3. `ratatoskr runner feature RUNNER build-net on --project ID`, and
   `ratatoskr jobs allow ID image sha256:…` with the digest in the `FROM` line of its `.drgnx/Containerfile`.
4. `ratatoskr jobs check FOLDER`: the runner builds the image, then the three stages run in it.

There is no fixture for gradle, maven, dotnet, npm or yarn: no real runner has proved those presets.

## The update on the fleet: the `fleet-update` stage

`fleet-update.sh BASE_DIR ROOTFS PREV_BUILD NEXT_BUILD [ROW]` updates from the last release to this tree, on a fleet as
the `fleet` stage brings it up: the same feature, the same images, no network. It is in no pipeline and not in `[gate]`;
run it by name: `ratatoskr jobs check WORKTREE fleet-update` (`fleet-update=ROW`: the path up to that row).

| Artifact | What it is |
|---|---|
| `prev-src` | the source of the last release, the commit of `prev-release.pin`, from the public repository. A fetch: allow it once (`ratatoskr jobs allow drgnx net prev-src@HASH`; the check that waits for it prints the line). The hash covers the command and the address, not the pin's commit |
| `deps-prev` | the crates of its lock, from crates.io. A fetch: allow it once (`ratatoskr jobs allow drgnx net deps-prev@HASH`) |
| `bundle-prev` | its build (`fleet-bundle.sh`), once per pin |
| `bundle-next` | the build of this tree, with the runner bundles of x86_64 and arm64. An artifact cannot read the tree's commit, so it says a fixed one |

**The pin.** Before the first tag, the last release is the installed hub: write its full commit id into
`prev-release.pin` after each install. `deps-prev` then fetches the crates of its `Cargo.lock`.

The two builds are release builds, which read no test variable. So the script gives the fleet what a test build gets from
`DRGNX_TEST_*`:

- **A boot id for each runner.** `runner add` refuses the hub's own machine by its boot id, and the fleet's containers
  share one kernel. The script mounts a file over `/proc/sys/kernel/random/boot_id` in each runner's container. A second
  `proc` at `/run/fleet-proc` goes in first: with a file mounted inside the only one, no container starts in the runner
  ("mount `proc` to `proc`: Operation not permitted"). The row `up` starts one in each.
- **A file host.** `fleet-files.zsh FOLDER PORT` serves the plain files of a folder over HTTP from the hub's container, as
  `files.fleet.example.org`. It is zsh's own TCP module: the image needs no web server.
- **A public address for it.** A runner's proxy refuses every address that is not public, so this fleet is on
  `192.88.99.0/24` (`DRGNX_FLEET_NET`), the retired range of the 6to4 relays (RFC 7526), which no host has. The network is
  internal: nothing leaves it.

The rows are one path, each on the state that the row before it left. The first that fails ends the run.

| Row | What it proves |
|---|---|
| `up` | the hub and the runners have three boot ids, in a session and in a user unit; no container has a way out of the network (a connect ends with "Network is unreachable"); a runner downloads a file from the file host with the right hash |
| `first-install` | this tree's build installs in an empty home and with an empty runtime folder, where no hub has run: a new machine, and for the update also a machine that started again |
| `install` | the last release installs in an empty home; two runners named `alder` and `birch` join, as dedicated machines (a shared one takes no job on battery, and a container sees the supplies of the machine that the test runs on), and become ready; each runs the release's own `sleipnir` (the hash of the running program) |
| `kits` | `agents setup` writes the last release's kit beside a server of the user's own |
| `update-broken` | a build with a file that is not its manifest's is refused, and the hub and the runners stay as they were |
| `update` | exit 0; the hub says the manifest's commit; an `ensure` made during the update brings no other build; both runners pass their health check and run the new `sleipnir`; every installed file has the manifest's hash (for arm64 this is all: the fleet has no arm64 runner); the user's agent files are as they were |
| `kinds` | on the new build, a stage, a `command`, an `image`, a `fetch` and a `files` artifact each run on a runner |
| `back` | `update --back`: the last release's hub and runners, the agent files as they were, and the five kinds again |

## The file-system matrix

`fs-matrix-setup.sh DIR` mounts one 8 GiB loop image each of ext4, xfs (`reflink=1`) and btrfs at `DIR/mnt/<fs>`, as
systemd mount units, for the stage `fsmatrix` (`crates/hub/sleipnir/tests/fs_matrix.rs`). It is the one step that needs
root: it asks sudo for each privileged command and prints it first. Run it as your own user on the runner's machine,
then put the line it prints (`fs-matrix = "DIR/mnt"`) under `[features]` of that runner's `runner.conf`.
`fs-matrix-setup.sh DIR --status` changes nothing; `fs-matrix-setup.sh DIR --remove` takes the units, mounts, images
and folders away.
