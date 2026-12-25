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
#   hub:BIN[::FILTER]     a fleet binary of ratatoskr in every fake runner, with the hub's program in the runners' share
#   BIN[::FILTER]         a fleet binary of ratatoskr (fleet, fleet_link, …) in the fleet's harness
#   sleipnir:BIN[::FILTER]  one of sleipnir (fleet_serve) there
# No row named: every row of DEFAULT, or, in the `fleet-fixtures` stage (DRGNX_FLEET_FIXTURE_TOOLS), the fixtures' rows.
# The fleet comes up once, offline (`fleet.sh up --base-tar --runner-rootfs --hub-rootfs /`: nothing is pulled or built),
# after the `nested` rows, and always goes down. Each test of a harness row runs alone with a time limit, the
# rows go on after one that failed, and the last lines say of each what became of it: ok, FAILED, TIME LIMIT or NOT RUN
# with the reason. Exit 0 only when no row failed and each row named ran a test.
set -euo pipefail
# the time of one test, its fleet's waits included: a wait of a row fails it in at most 150 s
ROW_LIMIT=300
# no test starts later than this, so the job has the time to say what the others did (its time box is an hour)
LAST_START=3000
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
  # a job that holds memory is paused in a real cgroup, its memory goes to swap, and it goes on and passes
  "sleipnir:fleet_serve::serve::a_paused_jobs_memory_goes_to_swap_and_it_goes_on_and_passes"
  # a nested-containers job tries to write each read-only folder it has, and none changes
  "host:runner_host::fleet_a_nested_job_writes_no_read_only_folder"
  # R-G 12: the jump-host row
  "fleet_link::a_runner_behind_a_jump_host"
)
# the `fleet-fixtures` stage: the root file system of the fixture projects' tools (its `fixture-tools` artifact), and the rows
# that need it are its default list
fixture_tools=${DRGNX_FLEET_FIXTURE_TOOLS:-}
[ -z "$fixture_tools" ] || DEFAULT=(fleet::fleet_fixtures:: fleet::fleet_results::)
# the row whose runner answers each session with a login banner has a fleet of its own: it is named alone
banner=; [ "$#" != 3 ] || case $3 in fleet_link::transport::needs_login_from_*) banner=1 ;; esac
# why a test (BIN::NAME, or the BIN of a row) does not run in this stage: no word when it runs. Such a test is never "ok"
cannot_run() {
  case $1 in
    fleet::fleet_hub::*) echo "it runs inside a fake runner: name the row hub:fleet::fleet_hub::" ;;
    fleet::fleet_fixtures::* | fleet::fleet_results::*) [ -n "$fixture_tools" ] || echo "the \`fleet-fixtures\` stage runs it: it has the image of the fixtures' tools" ;;
    fleet::fleet_runners::watchdog::a_spot_notice_*) [ -n "$mock" ] || echo "it needs the mock cloud: name the row fleet::fleet_runners::" ;;
    fleet::fleet_real_path::a_filtered_run_of_an_output_keyed_*) echo "output keys are off until after v1 (docs/guide/job-packs.md)" ;;
    fleet_link::transport::needs_login_from_*) [ -n "$banner" ] || echo "its runner answers each session with a login banner: name this row alone" ;;
    fleet_drills::*::a_set_spreads_*) echo "a timing test: it needs a quiet machine (drills.sh --timing)" ;;
  esac
}
base=${1:?usage: fleet-stage.sh FLEET_BASE_DIR FLEET_RUNNER_ROOTFS [ROW...]}
rootfs=${2:?usage: fleet-stage.sh FLEET_BASE_DIR FLEET_RUNNER_ROOTFS [ROW...]}
shift 2
lines=()
mock=""   # the mock cloud's program, when a row needs it
if [ $# = 0 ]; then
  set -- "${DEFAULT[@]}"
  [ -n "$fixture_tools" ] || for r in fleet::fleet_fixtures:: fleet::fleet_results::; do lines+=("NOT RUN  $r ($(cannot_run "$r"))"); done
fi
[ -z "$fixture_tools" ] || [ -x "$fixture_tools/usr/bin/cargo" ] || { echo "fleet-stage: no /usr/bin/cargo in $fixture_tools (the fixture-tools artifact)" >&2; exit 2; }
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
    hub:*) b=${r#hub:}; fleets="$fleets ${b%%::*}"; need_fleet=1 ;;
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
  # every program of the runner's bundle: a `serve` that lacks one refuses the health check. The relay sidecar runs in a
  # job's container, whatever its libc: a static one, under the name that the hub gives it
  cargo build --locked -j "$jobs" -p sleipnir --features test-hooks \
    --bin sleipnir --bin drgnx-key --bin drgnx-njosn --bin drgnx-view
  musl=$(uname -m)-unknown-linux-musl
  cargo build --locked -j "$jobs" -p ferja --bin drgnx-px --target "$musl"
  cp "$target/$musl/debug/drgnx-px" "$target/debug/drgnx-px-$(uname -m)-linux-musl"
  cargo build --locked -j "$jobs" -p ratatoskr --features test-hooks --bin ratatoskr
  # the mock cloud, for the rows that start its machines or read its metadata
  case " $*" in *" fleet_cloud"* | *" fleet::fleet_runners::"*)
    cargo build --locked -j "$jobs" -p domr --bin ratatoskr-mock
    mock=$target/debug/ratatoskr-mock ;;
  esac
fi

rc=0
ok() { lines+=("ok       $1"); }
fail() { rc=1; lines+=("${2:-FAILED}   $1"); echo "== $1 ${2:-FAILED}"; }
# what a test that failed may have left on every runner: linger off (the drills' linger row turns it off by the share)
linger_on() {
  rm -f "$DRGNX_FLEET_DIR/$DRGNX_FLEET_RUN/share/disable-linger"
  for i in 1 2; do podman exec "$DRGNX_FLEET_PREFIX-$DRGNX_FLEET_RUN-r$i" loginctl enable-linger runner || true; done
}
# the runner that the single-runner rows use, as its sshd saw it since second $1 of the epoch: logins, sessions, ends
sshd_words() {
  echo "== r1's sshd"
  podman exec "$DRGNX_FLEET_PREFIX-$DRGNX_FLEET_RUN-r1" journalctl -b --no-pager -o short-precise --since "@$1" \
    -t sshd -t sshd-session 2>&1 | tail -120 || true
}
# the mock cloud's words (a machine that did not start), and of each machine that is left its failed units and journal
cloud_words() {
  [ -n "$mock" ] || return 0
  local c=$DRGNX_FLEET_PREFIX-$DRGNX_FLEET_RUN-cloud m
  echo "== the mock cloud"
  podman logs --tail 40 "$c" 2>&1 || true
  tail -20 "$DRGNX_FLEET_DIR/$DRGNX_FLEET_RUN/podman-service.log" || true
  for m in $(podman ps -a --filter "name=^$c-" --format '{{.Names}}'); do
    echo "== $m"
    podman ps -a --filter "name=^$m\$" --format '{{.Status}}' || true
    podman exec "$m" systemctl --no-pager --failed 2>&1 || true
    podman exec "$m" journalctl -b --no-pager -p warning 2>&1 | tail -30 || true
  done
}
# the end of the hub's log of a test that the time limit ended: the test itself had no time to print it, and the hub's
# container goes with the fleet
hub_words() {
  echo "== the hub's log"
  podman exec "$DRGNX_FLEET_PREFIX-$DRGNX_FLEET_RUN-hub" find / -xdev -path '*/drgnx/hub/log/hub-*.jsonl' \
    -newermt "@$1" -exec tail -n 120 {} + 2>/dev/null || true
}
# each test of harness binary $1 (its file $2) that FILTER $3 names, alone and in its own time; ROW $4 is the word that
# named them
harness_row() {
  local bin=$1 exe=$2 filt=$3 row=$4 tests t why began at code ran=0
  if ! tests=$(DRGNX_FLEET_TEST_BIN=$exe $F test --list ${filt:+"$filt"} | sed -n 's/: test$//p'); then
    fail "$row"; return
  fi
  for t in $tests; do
    why=$(cannot_run "$bin::$t")
    [ -z "$why" ] || { lines+=("NOT RUN  $bin::$t ($why)"); continue; }
    ran=1
    if [ "$SECONDS" -gt "$LAST_START" ]; then
      rc=1; lines+=("NOT RUN  $bin::$t (the job's time is used)"); continue
    fi
    echo "== $bin::$t"
    began=$SECONDS code=0 at=$(date +%s)
    DRGNX_FLEET_ROW_LIMIT=$ROW_LIMIT DRGNX_FLEET_TEST_BIN=$exe $F test --test-threads=1 --exact "$t" || code=$?
    [ "$code" = 0 ] || { sshd_words "$at"; cloud_words; }
    case $code in
      0) ok "$bin::$t ($((SECONDS - began)) s)" ;;
      124 | 137) fail "$bin::$t ($ROW_LIMIT s)" "TIME LIMIT"; hub_words "$at"; linger_on ;;
      *) fail "$bin::$t ($((SECONDS - began)) s)"; linger_on ;;
    esac
  done
  [ "$ran" = 1 ] || fail "$row (no test of it ran)"
}
# a row whose binary cargo did not name fails with that reason, never as an empty command
run_built() {
  local exe; exe=$(built "$1"); shift
  [ -n "$exe" ] || { echo "fleet-stage: cargo named no test binary for this row" >&2; return 1; }
  "$exe" "$@"
}
if [ $need_nested = 1 ]; then
  echo "== nested"
  if run_built nested_job --test-threads=1 nested::; then ok nested; else fail nested; fi
fi
if [ $need_fleet = 1 ] || [ $need_up = 1 ]; then
  export DRGNX_FLEET_DIR=/tmp/fleet DRGNX_FLEET_RUN=stage DRGNX_FLEET_PREFIX=stage-fleet
  F="bash test/runners/fleet.sh"
  # fleet_link's rows need runners whose sshd allows agent forwarding (as test/runners/README.md and rn-fleet bring it up)
  case " $* " in *" fleet_link::"*)
    export DRGNX_FLEET_RUNNER_OPTS="-v $top/test/runners/link/sshd-agent-forwarding.conf:/etc/ssh/sshd_config.d/05-link.conf:ro" ;;
  esac
  [ -z "$banner" ] || export DRGNX_FLEET_RUNNER_OPTS="-v $top/test/runners/link/sshd-tailscale-check.conf:/etc/ssh/sshd_config.d/05-link.conf:ro"
  trap '$F down >/dev/null 2>&1 || true' EXIT
  echo "== fleet up"
  # the runner's root file system, copied to the job's disk: an overlay over the artifact folder itself is refused
  # (r-fleet1, 2026-12-21: "mount overlay ... lowerdir=/art/fleet-runner-image ... invalid argument"; the artifact's
  # folder is a view of the runner's own, so one more overlay passes the kernel's stacking depth)
  mkdir -p /tmp/fleet-rootfs && cp -a --reflink=auto "$rootfs/." /tmp/fleet-rootfs/
  # the drills hold the link to 3 sessions on one connection (drills.sh), and so does the real path's row for a closed link
  sessions=(); case " $*" in *" fleet_drills"* | *"::fleet_real_path::"*) sessions=(--max-sessions 3) ;; esac
  if ! $F up --runners 2 ${sessions[@]+"${sessions[@]}"} ${mock:+--cloud "$mock"} --base-tar "$base/base.tar" --runner-rootfs /tmp/fleet-rootfs --hub-rootfs /; then
    fail "fleet-up"
  else
    ok "fleet-up"
    # the binaries that the rows start, into the runners' share: fleet.sh finds them beside a test binary, and only an old
    # layout of cargo's build folder has them there
    for b in sleipnir drgnx-key drgnx-njosn drgnx-view "drgnx-px-$(uname -m)-linux-musl"; do
      [ ! -x "$target/debug/$b" ] || $F put "$target/debug/$b"
    done
    # the fixtures' image into r1's own podman, before the rows: its time is in no row's limit
    if [ -n "$fixture_tools" ]; then
      echo "== the fixtures' image into r1"
      share=$DRGNX_FLEET_DIR/$DRGNX_FLEET_RUN/share
      tar --numeric-owner -C "$fixture_tools" -cf "$share/fixture-tools.tar" .
      chmod 644 "$share/fixture-tools.tar"
      if $F exec 1 -- podman import -q /fleet/share/fixture-tools.tar localhost/fixture-tools:1; then ok "fixture-tools"; else fail "fixture-tools"; fi
      rm "$share/fixture-tools.tar"
    fi
    for r in "$@"; do
      case $r in
        nested|up) ;;
        host:*)
          b=${r#host:}; filt=""; case $b in *::*) filt=${b#*::}; b=${b%%::*} ;; esac
          echo "== $r"
          exe=$(built "$b")
          if [ -z "$exe" ]; then echo "fleet-stage: cargo named no test binary $b" >&2; fail "$r"; continue; fi
          if $F host "$exe" ${filt:+"$filt"}; then ok "$r"; else fail "$r"; fi ;;
        hub:*)
          b=${r#hub:}; filt=""; case $b in *::*) filt=${b#*::}; b=${b%%::*} ;; esac
          echo "== $r"
          exe=$(built "$b")
          if [ -z "$exe" ]; then echo "fleet-stage: cargo named no test binary $b" >&2; fail "$r"; continue; fi
          # a filter that names no test is no pass
          named=$("$exe" --ignored --list ${filt:+"$filt"} | grep -c ': test$') || true
          if [ "${named:-0}" = 0 ]; then fail "$r (no test of it ran)"; continue; fi
          $F put "$target/debug/ratatoskr"
          if $F host "$exe" ${filt:+"$filt"}; then ok "$r ($named tests in each runner)"; else fail "$r"; fi ;;
        *)
          b=${r#sleipnir:}; filt=""; case $b in *::*) filt=${b#*::}; b=${b%%::*} ;; esac
          exe=$(built "$b")
          if [ -z "$exe" ]; then echo "fleet-stage: cargo named no test binary $b" >&2; fail "$r"; continue; fi
          harness_row "$b" "$exe" "$filt" "$r" ;;
      esac
    done
  fi
fi
echo "== fleet-stage: the rows"
printf '%s\n' "${lines[@]}"
echo "fleet-stage: rc=$rc"
exit $rc
