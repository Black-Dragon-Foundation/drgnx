#!/usr/bin/env bash
# The `fleet` stage (.drgnx/jobs.toml; nested-containers design, section 7): a job with the runner's
# `nested-containers` feature, offline, that runs its own containers. The job is root of its own user namespace, its root
# file system is read-only and its /tmp is on the job's disk (`tmp = "disk"`), so the job's podman keeps its storage, its
# run state and its networks under /tmp.
#   fleet-stage.sh FLEET_BASE_DIR FLEET_RUNNER_ROOTFS [ROW...]
# The folders are the stage's artifacts (`fleet-base`: base.tar; `fleet-runner-image`: the fake runner's root file
# system). A ROW is one of:
#   nested                the job's own rows (sleipnir's `nested_job` `nested::`)
#   up                    the fleet comes up, and nothing else: no test binary is compiled
#   host:BIN[::FILTER]    a runner-host test binary of sleipnir (runner_host, runner_host_sync, …) in every fake runner
#   BIN[::FILTER]         a fleet binary of ratatoskr (fleet, fleet_link, …) in the fleet's harness
#   sleipnir:BIN[::FILTER]  one of sleipnir (fleet_serve) there
# No row named: every row of DEFAULT. The fleet comes up once, offline (`fleet.sh up --base-tar --runner-rootfs
# --hub-rootfs /`: nothing is pulled or built), after the `nested` rows, and always goes down. Exit 0 only when every
# part passed.
set -euo pipefail
DEFAULT=(
  nested
  # the fake runner's own checks; the first maps many ids as `runner` (rootless podman, no_new_privs on)
  "host:runner_host::rootless_podman_as_runner_maps_many_ids"
  "host:runner_host::check_limits_passes_inside_a_fake_runner"
  "host:runner_host::the_container_gets_its_caps"
  "host:runner_host::a_capped_container_runs_in_a_transient_slice"
  # a job's layers are the runner's own mounts: create, mount, start, unmount with real podman (no SELinux here)
  "host:runner_host::fleet_a_stage_writes_its_tree_in_its_own_layer"
  # and a restart of `serve` takes away those of a job whose job-exec died
  "sleipnir:fleet_serve::serve::a_restart_unmounts_the_layers_of_a_job_whose_executor_died"
  # a nested-containers job tries to write each read-only folder it has, and none changes
  "host:runner_host::fleet_a_nested_job_writes_no_read_only_folder"
  # R-G 12: the jump-host row; T37: five projects end to end
  "fleet_link::a_runner_behind_a_jump_host"
  "fleet::fleet_fixtures::"
)
base=${1:?usage: fleet-stage.sh FLEET_BASE_DIR FLEET_RUNNER_ROOTFS [ROW...]}
rootfs=${2:?usage: fleet-stage.sh FLEET_BASE_DIR FLEET_RUNNER_ROOTFS [ROW...]}
shift 2
[ $# -gt 0 ] || set -- "${DEFAULT[@]}"
[ -f "$base/base.tar" ] || { echo "fleet-stage: no base.tar in $base (the fleet-base artifact)" >&2; exit 2; }
[ -x "$rootfs/sbin/init" ] || { echo "fleet-stage: no /sbin/init in $rootfs (the fleet-runner-image artifact)" >&2; exit 2; }
[ "$(id -u)" = 0 ] || { echo "fleet-stage: the job is not root of its namespace: the runner gave no nested-containers" >&2; exit 2; }
jobs=${JOBS:-4}
top=$(cd "$(dirname "$0")/../.." && pwd)
cd "$top"

# the job's podman: everything it writes under /tmp, cgroupfs (the job has no systemd), its events to a file
n=/tmp/nested
mkdir -p "$n/storage" "$n/run" "$n/networks" "$n/tmp"
printf '[storage]\ndriver = "overlay"\ngraphroot = "%s/storage"\nrunroot = "%s/run"\n' "$n" "$n" > "$n/storage.conf"
# the fleet's network has no name server (fleet.sh, offline mode): the names are in each container's /etc/hosts
printf '[engine]\ncgroup_manager = "cgroupfs"\nevents_logger = "file"\nevents_logfile_path = "%s/events.log"\ntmp_dir = "%s/tmp"\n[network]\nnetwork_config_dir = "%s/networks"\n' \
  "$n" "$n" "$n" > "$n/containers.conf"
export CONTAINERS_STORAGE_CONF=$n/storage.conf CONTAINERS_CONF=$n/containers.conf
podman load -q -i "$base/base.tar"

# the test binaries, built here: the binary of a row is the newest target/debug/deps/BIN-HASH, as cargo prints it
# the crates: the `deps-cargo` fetch (DRGNX_FLEET_DEPS, a copy-on-write layer), its vendor folder as cargo's only source,
# as hub-grammars uses it; the build in the job's /tmp (the tree is read-only)
if [ -n "${DRGNX_FLEET_DEPS:-}" ]; then
  sed "s|^directory = .*|directory = \"$DRGNX_FLEET_DEPS/vendor\"|" "$DRGNX_FLEET_DEPS/vendor-config.toml" > "$DRGNX_FLEET_DEPS/config.toml"
  export CARGO_HOME=$DRGNX_FLEET_DEPS CARGO_NET_OFFLINE=true
fi
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-/tmp/target}
target=$CARGO_TARGET_DIR
case $target in /*) ;; *) target=$top/$target ;; esac
# the harness runs the binaries from here: it gets the folder when the tree's mount does not hold it (row `up` compiles
# nothing, so no build made it)
mkdir -p "$target"
case $target/ in "$top"/*) ;; *) export DRGNX_FLEET_HUB_OPTS="-v $target:$target" ;; esac
# the test binary of each row, as cargo names it (its JSON message's `executable`): the folder that holds it depends on
# cargo's build-dir layout, so no path is guessed (r-fleet1, 2026-12-21: no binary was in target/debug/deps)
exes=$n/executables.jsonl
: > "$exes"
built() {
  grep -F "\"name\":\"$1\"" "$exes" | grep -o '"executable":"[^"]*"' | tail -1 | cut -d'"' -f4
}
no_run() {
  cargo test --locked -j "$jobs" --no-run --message-format=json-render-diagnostics "$@" >> "$exes"
}
need_nested=0 need_fleet=0 need_up=0 hosts="" serves="" fleets=""
for r in "$@"; do
  case $r in
    nested) need_nested=1 ;;
    up) need_up=1 ;;
    host:*) b=${r#host:}; hosts="$hosts ${b%%::*}"; need_fleet=1 ;;
    sleipnir:*) b=${r#sleipnir:}; serves="$serves ${b%%::*}"; need_fleet=1 ;;
    *) fleets="$fleets ${r%%::*}"; need_fleet=1 ;;
  esac
done
if [ $need_nested = 1 ]; then
  no_run -p sleipnir --features linux --test nested_job
fi
for b in $(printf '%s\n' $hosts | sort -u); do
  no_run -p sleipnir --no-default-features --features linux,runner,test-hooks --test "$b"
done
for b in $(printf '%s\n' $serves | sort -u); do
  no_run -p sleipnir --features test-hooks --test "$b"
done
for b in $(printf '%s\n' $fleets | sort -u); do
  no_run -p ratatoskr --features fleet,test-hooks --test "$b"
done
if [ $need_fleet = 1 ]; then
  # every program of the runner's bundle but the relay sidecar: a `serve` that lacks one refuses the health check
  cargo build --locked -j "$jobs" -p sleipnir --features test-hooks \
    --bin sleipnir --bin drgnx-key --bin drgnx-njosn --bin drgnx-view
  cargo build --locked -j "$jobs" -p ratatoskr --features test-hooks --bin ratatoskr
fi

rc=0
fails=""
fail() { rc=1; fails="$fails $1"; echo "== $1 FAILED"; }
# a row whose binary cargo did not name fails with that reason, never as an empty command
run_built() {
  local exe; exe=$(built "$1"); shift
  [ -n "$exe" ] || { echo "fleet-stage: cargo named no test binary for this row" >&2; return 1; }
  "$exe" "$@"
}
if [ $need_nested = 1 ]; then
  echo "== nested"
  run_built nested_job --test-threads=1 nested:: || fail nested
fi
if [ $need_fleet = 1 ] || [ $need_up = 1 ]; then
  export DRGNX_FLEET_DIR=/tmp/fleet DRGNX_FLEET_RUN=stage DRGNX_FLEET_PREFIX=stage-fleet
  F="bash test/runners/fleet.sh"
  # fleet_link's rows need runners whose sshd allows agent forwarding (as test/runners/README.md and rn-fleet bring it up)
  case " $* " in *" fleet_link::"*)
    export DRGNX_FLEET_RUNNER_OPTS="-v $top/test/runners/link/sshd-agent-forwarding.conf:/etc/ssh/sshd_config.d/05-link.conf:ro" ;;
  esac
  trap '$F down >/dev/null 2>&1 || true' EXIT
  echo "== fleet up"
  # the runner's root file system, copied to the job's disk: an overlay over the artifact folder itself is refused
  # (r-fleet1, 2026-12-21: "mount overlay ... lowerdir=/art/fleet-runner-image ... invalid argument"; the artifact's
  # folder is a view of the runner's own, so one more overlay passes the kernel's stacking depth)
  mkdir -p /tmp/fleet-rootfs && cp -a --reflink=auto "$rootfs/." /tmp/fleet-rootfs/
  if ! $F up --runners 2 --base-tar "$base/base.tar" --runner-rootfs /tmp/fleet-rootfs --hub-rootfs /; then
    fail "fleet-up"
  else
    # the binaries that the rows start, into the runners' share: fleet.sh finds them beside a test binary, and only an old
    # layout of cargo's build folder has them there
    for b in sleipnir drgnx-key drgnx-njosn drgnx-view; do
      [ ! -x "$target/debug/$b" ] || $F put "$target/debug/$b"
    done
    for r in "$@"; do
      case $r in
        nested|up) ;;
        host:*)
          b=${r#host:}; filt=""; case $b in *::*) filt=${b#*::}; b=${b%%::*} ;; esac
          echo "== $r"
          exe=$(built "$b")
          if [ -z "$exe" ]; then echo "fleet-stage: cargo named no test binary $b" >&2; fail "$r"; continue; fi
          $F host "$exe" ${filt:+"$filt"} || fail "$r" ;;
        *)
          b=${r#sleipnir:}; filt=""; case $b in *::*) filt=${b#*::}; b=${b%%::*} ;; esac
          echo "== $r"
          exe=$(built "$b")
          if [ -z "$exe" ]; then echo "fleet-stage: cargo named no test binary $b" >&2; fail "$r"; continue; fi
          DRGNX_FLEET_TEST_BIN=$exe $F test --test-threads=1 ${filt:+"$filt"} || fail "$r" ;;
      esac
    done
  fi
fi
echo "fleet-stage: rc=$rc${fails:+ failed:$fails}"
exit $rc
