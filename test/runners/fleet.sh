#!/usr/bin/env bash
# The fake fleet: N containers acting as SSH runners (fake-runner/Containerfile) and one harness container (the "hub")
# on one podman network. Run it through the heavy slot (see README.md); it starts only containers named
# $DRGNX_FLEET_PREFIX-<run>-*.
#   fleet.sh up --runners N [--max-sessions K] [--no-linger | --no-linger-on I] [--sshd-opt OPT]... [--cloud MOCKBIN]
#               [--base-tar FILE --runner-rootfs DIR --hub-rootfs DIR]   (offline: nothing pulled or built)
#   fleet.sh exec I -- CMD...        as `runner` in runner I (1-based)
#   fleet.sh check I                 runner I's podman has the controllers the caps need (`up` checks every runner)
#   fleet.sh test FILTER             the test binary $DRGNX_FLEET_TEST_BIN in the harness, with --ignored FILTER
#                                    (DRGNX_FLEET_ROW_LIMIT: its time limit in seconds; its end is exit 124)
#   fleet.sh host BIN [FILTER...]    a runner-host test binary in every runner, with --ignored
#   fleet.sh down                    removes this run's containers, network and state
#   fleet.sh status                  prints this run's containers
set -euo pipefail
PREFIX=${DRGNX_FLEET_PREFIX:-bld-fleet}
here=$(cd "$(dirname "$0")" && pwd)
top=$(cd "$here/../.." && pwd)
RUN=${DRGNX_FLEET_RUN:-$(basename "$top" | tr -c 'a-zA-Z0-9' '-' | cut -c1-20 | sed 's/-*$//')}
STATE=${DRGNX_FLEET_DIR:-$top/.claude/tmp/fleet}/$RUN
NET=fleet-$RUN
# the offline fleet's subnet (its first three parts): the hub is .2, runner N is .(10+N); the job's own network namespace
# holds only this one, so a fixed one does not collide. DRGNX_FLEET_NET: another one, for a fleet whose jobs download from
# a host in it (fleet-update.sh): a runner's proxy refuses every address that is not public, 10.x too
OFFLINE_NET=${DRGNX_FLEET_NET:-10.91.0}
# the mock cloud's podman API socket: a socket path has at most 108 bytes, more than $STATE leaves
PODMAN_SOCK=${XDG_RUNTIME_DIR:-/tmp}/$PREFIX-$RUN-podman.sock
# tagged by the hash of its Containerfile and what it copies (test/container/image-tag.sh): built once per content
IMAGE=localhost/drgnx-fake-runner:$(bash "$top/test/container/image-tag.sh" "$here/fake-runner/Containerfile")
BASE=registry.fedoraproject.org/fedora:45
HUB_IMAGE=${DRGNX_FLEET_HUB_IMAGE:-localhost/drgnx-dev:f45}
ORG=${DRGNX_ORG:-${top%%/drgnx/*}}   # the org folder: a worktree lives in <org>/drgnx/.claude/worktrees/NAME
name() { echo "$PREFIX-$RUN-$1"; }
die() { echo "fleet.sh: $*" >&2; exit 2; }
# every podman call names only our own prefix
mine() { podman ps -a --filter "name=^$PREFIX-$RUN-" --format '{{.Names}}'; }

# What a runner container NAME that did not come up says: its state, its console, and, where its systemd answers, the
# failed units, sshd's own words and the end of the journal.
why_down() {
  echo "== $1 did not come up"
  podman ps -a --filter "name=^$1\$" --format '{{.Names}} {{.Status}}'
  podman logs --tail 40 "$1" 2>&1 || true
  podman exec "$1" systemctl is-system-running 2>&1 || true
  podman exec "$1" systemctl --no-pager --failed 2>&1 || true
  podman exec "$1" systemctl --no-pager --full status sshd.service fleet-load-base.service 2>&1 || true
  podman exec "$1" journalctl -b --no-pager -p warning 2>&1 | tail -40 || true
  podman exec "$1" journalctl -b --no-pager -u fleet-load-base.service 2>&1 | tail -20 || true
}

up() {
  local n=1 max_sessions="" linger=1 no_linger_on="" opts=() cloud="" base_tar="" rootfs="" hub_rootfs=""
  while [ $# -gt 0 ]; do
    case "$1" in
      --runners) n=$2; shift 2 ;;
      --cloud) cloud=$2; shift 2 ;;
      # offline mode (the `fleet` stage, README.md "The fleet in a runner job"): the images come from these, never a
      # pull or a build
      --base-tar) base_tar=$2; shift 2 ;;
      --runner-rootfs) rootfs=$2; shift 2 ;;
      --hub-rootfs) hub_rootfs=$2; shift 2 ;;
      --max-sessions) max_sessions=$2; shift 2 ;;
      --no-linger) linger=0; shift ;;
      --no-linger-on) no_linger_on=$2; shift 2 ;;
      --sshd-opt) opts+=("$2"); shift 2 ;;
      *) die "up: unknown option $1" ;;
    esac
  done
  mkdir -p "$STATE/share"; chmod 700 "$STATE"
  # keys: a user CA, one hub key, and a certificate for it; plain key login works too
  [ -f "$STATE/ca" ] || ssh-keygen -q -t ed25519 -N '' -f "$STATE/ca" -C fleet-ca
  [ -f "$STATE/hub" ] || { ssh-keygen -q -t ed25519 -N '' -f "$STATE/hub" -C fleet-hub
    ssh-keygen -q -s "$STATE/ca" -I fleet-hub -n runner -V +1d "$STATE/hub.pub"; }
  cp "$STATE/ca.pub" "$STATE/ca.pub.share"; cp "$STATE/hub.pub" "$STATE/authorized_keys"
  # the pinned base image, loaded into each runner at first boot: the archive given, or from the host's store
  local base_src=$STATE/base.tar run_image=("$IMAGE") devs=() storage=0 d netopt=()
  if [ -n "$base_tar" ]; then
    [ -f "$base_tar" ] || die "up: no base archive $base_tar (the fleet-base artifact)"
    base_src=$base_tar
  else
    podman image exists "$BASE" || podman pull -q "$BASE" >/dev/null
    echo "base image digest: $(podman image inspect "$BASE" --format '{{.Digest}}')"
    rm -f "$STATE/base.tar"; podman save -q -o "$STATE/base.tar" "$BASE"
  fi
  # the runner's image: its root file system given (an overlay over it, so the folder stays read-only), or built here
  if [ -n "$rootfs" ]; then
    [ -x "$rootfs/sbin/init" ] || die "up: no /sbin/init in $rootfs (the fleet-runner-image artifact)"
    run_image=(--stop-signal SIGRTMIN+3 --rootfs "$rootfs:O" /sbin/init)
  else
    podman image exists "$IMAGE" || podman build -q -t "$IMAGE" -f "$here/fake-runner/Containerfile" "$here/fake-runner" >/dev/null
  fi
  # the devices a runner's podman uses, only where they exist: a runner job has neither. Offline without /dev/fuse the
  # runner keeps its podman storage on a volume of this run's folder (/fleet/storage) with the kernel's overlay (an
  # overlay's upper folder can't be on the runner's own overlay root); its /fleet/storage.conf says so
  for d in /dev/fuse /dev/net/tun; do [ ! -e "$d" ] || devs+=(--device "$d"); done
  if [ ! -e /dev/fuse ] && [ -n "$rootfs" ]; then
    storage=1
    printf '[storage]\ndriver="overlay"\ngraphroot="/fleet/storage"\n' > "$STATE/storage-native.conf"
  fi
  # offline, the network has no uplink to give: an internal one (no forwarding, no NAT), and no name server. The job's
  # root has no /etc/resolv.conf and is read-only, and the name server (aardvark-dns) does not start without one
  # (r-fleet2, 2026-12-21): each container gets a fixed address and every fleet name in its /etc/hosts (`--add-host`)
  local hosts=() hub_ip=() run_ip
  if [ -n "$rootfs" ]; then
    netopt=(--internal --disable-dns --subnet "$OFFLINE_NET.0/24")
    hosts=(--add-host "hub:$OFFLINE_NET.2")
    hub_ip=(--ip "$OFFLINE_NET.2")
    local k
    for k in $(seq 1 "$n"); do hosts+=(--add-host "r$k:$OFFLINE_NET.$((10 + k))"); done
  fi
  podman network exists "$NET" || podman network create ${netopt[@]+"${netopt[@]}"} "$NET" >/dev/null
  {
    printf 'MaxSessions %s\n' "${max_sessions:-10}"
    # each session's start and close is a line of the journal, which the stage prints for a row that failed
    printf 'LogLevel VERBOSE\n'
    for o in ${opts[@]+"${opts[@]}"}; do printf '%s\n' "$o"; done
  } > "$STATE/50-fleet.conf"
  chmod 644 "$STATE/50-fleet.conf"   # `runner` reads it at /fleet/sshd.conf: sshd's own folder is root's alone
  # the image's base-load unit runs as `runner` outside a PAM session, so no_new_privs (a job's fleet) leaves its podman
  # without the two capabilities that map its ids: the same ones as the image gives `runner`'s sessions
  printf '[Service]\nAmbientCapabilities=CAP_SETUID CAP_SETGID\n' > "$STATE/load-base-caps.conf"
  : > "$STATE/known_hosts"
  # the runner numbers: none for 0 (macOS's `seq 1 0' counts down: 1 and 0)
  local i ids=""
  if [ "$n" -ge 1 ]; then ids=$(seq 1 "$n"); fi
  for i in $ids; do
    local vols=()
    if [ "$storage" = 1 ]; then
      # `runner` (1000 there and in the job's namespace, where this script is root) owns its storage folder
      mkdir -p "$STATE/r$i-storage"; chown 1000:1000 "$STATE/r$i-storage"
      # `podman build` puts an overlay over its context in /var/tmp, with the same limit: that folder is a volume too
      mkdir -p "$STATE/r$i-var-tmp"; chmod 1777 "$STATE/r$i-var-tmp"
      vols=(-v "$STATE/r$i-storage:/fleet/storage" -v "$STATE/storage-native.conf:/fleet/storage.conf:ro"
        -v "$STATE/r$i-var-tmp:/var/tmp")
    fi
    # the sysctl of the runner's own network namespace: sshd binds port 22 with no NET_BIND_SERVICE, which a job does not have
    run_ip=(); [ -z "$rootfs" ] || run_ip=(--ip "$OFFLINE_NET.$((10 + i))")
    podman run -d --name "$(name r$i)" --hostname "r$i" --network "$NET" --network-alias "r$i" \
      ${run_ip[@]+"${run_ip[@]}"} ${hosts[@]+"${hosts[@]}"} \
      --memory 3g --memory-swap 4g --systemd=always ${devs[@]+"${devs[@]}"} \
      --security-opt label=disable --security-opt unmask=ALL --cap-add SYS_ADMIN ${DRGNX_FLEET_RUNNER_OPTS:-} \
      --sysctl net.ipv4.ip_unprivileged_port_start=22 \
      -v "$STATE/load-base-caps.conf:/etc/systemd/system/fleet-load-base.service.d/caps.conf:ro" \
      -v "$STATE/ca.pub.share:/fleet/ca.pub:ro" -v "$STATE/authorized_keys:/fleet/authorized_keys:ro" \
      -v "$base_src:/fleet/base.tar:ro" -v "$STATE/share:/fleet/share:ro" -v "$STATE/50-fleet.conf:/etc/ssh/sshd_config.d/50-fleet.conf:ro" \
      -v "$STATE/50-fleet.conf:/fleet/sshd.conf:ro" \
      ${vols[@]+"${vols[@]}"} "${run_image[@]}" >/dev/null
  done
  for i in $ids; do
    # wait on the announced states, not a sleep: the system's bus answers (`systemctl --wait` fails at once while there is
    # none, on a machine that is slow to start; `--watch-bind` waits for the event of its socket), the system has booted
    # (the base image is loaded then), and the runner's own user manager says it is running. The 120 s only end a boot
    # that never gets as far as its bus
    podman exec "$(name r$i)" timeout 120 busctl --watch-bind=yes --quiet call \
      org.freedesktop.DBus /org/freedesktop/DBus org.freedesktop.DBus GetId \
      || { why_down "$(name r$i)" >&2; die "runner $i: its system bus did not answer (see above)"; }
    podman exec "$(name r$i)" systemctl is-system-running --wait >/dev/null 2>&1 || true
    podman exec "$(name r$i)" systemctl is-active --quiet sshd.service || { why_down "$(name r$i)" >&2; die "runner $i: sshd is not active (see above)"; }
    ! podman exec "$(name r$i)" systemctl is-failed --quiet fleet-load-base.service || { why_down "$(name r$i)" >&2; die "runner $i: the base image is not loaded (see above)"; }
    exec_runner "$i" systemctl --user is-system-running --wait >/dev/null 2>&1 || true
    # then what the tests need of it: rootless podman with the controllers delegated
    check "$i" || die "runner $i: the cgroup controllers are not delegated; the tests would fail on caps (see above)"
    if [ "$linger" = 0 ] || [ "$i" = "$no_linger_on" ]; then
      podman exec "$(name r$i)" rm -f /var/lib/systemd/linger/runner
    fi
  done
  # the harness: the org folder mounted as ctr.sh does, a temporary HOME with the ssh config and known_hosts; its image
  # the root file system given (offline: the job's own root, which has the ssh client) or $HUB_IMAGE.
  # DRGNX_FLEET_HUB_OPTS: more options (the stage mounts its target folder when it is outside the tree)
  local hub_image=("$HUB_IMAGE")
  [ -z "$hub_rootfs" ] || hub_image=(--rootfs "$hub_rootfs:O")
  podman run -d --name "$(name hub)" --hostname hub --network "$NET" --memory 2g --memory-swap 2g --init \
    ${hub_ip[@]+"${hub_ip[@]}"} ${hosts[@]+"${hosts[@]}"} \
    --security-opt label=disable -v "$ORG:$ORG" -v "$STATE:$STATE" -w "$top" -e HOME="$STATE/home" \
    ${DRGNX_FLEET_HUB_OPTS:-} "${hub_image[@]}" sleep infinity >/dev/null
  mkdir -p "$STATE/home/.ssh"; chmod 700 "$STATE/home/.ssh"
  cp "$STATE/hub" "$STATE/home/.ssh/id_ed25519"; cp "$STATE/hub-cert.pub" "$STATE/home/.ssh/id_ed25519-cert.pub"
  : > "$STATE/home/.ssh/known_hosts"
  for i in $ids; do
    # host keys are learned at the first connection by the code under test; scan only so a bare `ssh` works
    podman exec "$(name hub)" bash -c "ssh-keyscan -q r$i >> '$STATE/home/.ssh/known_hosts' 2>/dev/null" || true
    printf 'Host r%s\n  User runner\n  IdentityFile %s/home/.ssh/id_ed25519\n  UserKnownHostsFile %s/home/.ssh/known_hosts\n' \
      "$i" "$STATE" "$STATE" >> "$STATE/home/.ssh/config"
  done
  [ -z "$cloud" ] || cloud_up "$cloud"
  echo "fleet $RUN up: $n runner(s)${cloud:+ and a mock cloud}; harness HOME=$STATE/home"
}

# cloud_up MOCKBIN: ratatoskr-mock cloud in a container of its own on the fleet's network, its machines fake runners it
# starts through a podman API socket of this run's own (stopped by `down`), named $PREFIX-$RUN-cloud-<id>. The harness
# reaches it as http://$PREFIX-$RUN-cloud:8080/ (`test` passes DRGNX_TEST_CLOUD_ENDPOINT_AWS); so do its machines, for
# their metadata. Its machines get what the runners get: the devices and caps rootless podman needs, the share and the
# base image read-only (the rows install the runner bundle from the share; jobs run in the base image). No real cloud:
# nothing leaves the fleet's network.
# Offline (`up`'s $rootfs; also its $base_src, $devs and $storage are read here) there is no name server: the mock is at
# .3 and machine N, which the mock numbers from 101, at .N, each made of the runners' root file system. With no /dev/fuse
# a machine has a storage and a /var/tmp volume of its own as a runner does, made here for the first 16: the five cloud
# rows start seven.
cloud_up() {
  local bin=$1 c i at image=("$IMAGE") net=() opts=() o
  c=$(name cloud) at=$(name cloud)
  for o in ${devs[@]+"${devs[@]}"}; do [ "$o" = --device ] || opts+=(--run-opt "--device=$o"); done
  if [ -n "$rootfs" ]; then
    at=$OFFLINE_NET.3
    image=(--rootfs "$rootfs:O"); net=(--ip "$at")
    opts+=(--rootfs "$rootfs" --ip "$OFFLINE_NET.{n}" --run-opt --sysctl=net.ipv4.ip_unprivileged_port_start=22
      --run-opt "--volume=$STATE/load-base-caps.conf:/etc/systemd/system/fleet-load-base.service.d/caps.conf:ro")
  fi
  if [ "$storage" = 1 ]; then
    for i in $(seq 101 116); do
      mkdir -p "$STATE/m$i-storage" "$STATE/m$i-var-tmp"
      chown 1000:1000 "$STATE/m$i-storage"; chmod 1777 "$STATE/m$i-var-tmp"
    done
    opts+=(--run-opt "--volume=$STATE/m{n}-storage:/fleet/storage" --run-opt "--volume=$STATE/m{n}-var-tmp:/var/tmp"
      --run-opt "--volume=$STATE/storage-native.conf:/fleet/storage.conf:ro")
  fi
  cp "$bin" "$STATE/share/ratatoskr-mock"
  rm -f "$PODMAN_SOCK"
  podman system service --time=0 "unix://$PODMAN_SOCK" > "$STATE/podman-service.log" 2>&1 &
  echo $! > "$STATE/podman-service.pid"
  # the service announces nothing; its socket appearing is the announcement (bounded)
  for i in $(seq 1 100); do [ -S "$PODMAN_SOCK" ] && break; sleep 0.1; done
  [ -S "$PODMAN_SOCK" ] || die "cloud: the podman service did not start: $(cat "$STATE/podman-service.log")"
  podman run -d --name "$c" --network "$NET" ${net[@]+"${net[@]}"} --memory 512m --memory-swap 512m --init \
    --security-opt label=disable -v "$PODMAN_SOCK:/run/podman.sock" -v "$STATE/share:/fleet/share:ro" "${image[@]}" \
    /fleet/share/ratatoskr-mock cloud --listen 0.0.0.0:8080 --podman-remote /run/podman.sock --podman /usr/bin/podman \
    --prefix "$PREFIX-$RUN" --run "$RUN" --hub hub-fleet --image "$IMAGE" --network "$NET" \
    --metadata-url "http://$at:8080" ${opts[@]+"${opts[@]}"} \
    --run-opt --systemd=always --run-opt --security-opt=unmask=ALL --run-opt --cap-add=SYS_ADMIN \
    --run-opt "--volume=$STATE/share:/fleet/share:ro" --run-opt "--volume=$base_src:/fleet/base.tar:ro" >/dev/null
  # the mock's own announcement: its port line
  for i in $(seq 1 100); do podman logs "$c" 2>/dev/null | grep -q '^MOCK-CLOUD-PORT 8080' && break; sleep 0.1; done
  podman logs "$c" 2>/dev/null | grep -q '^MOCK-CLOUD-PORT 8080' || die "cloud: the mock did not start: $(podman logs "$c" 2>&1)"
  echo "DRGNX_TEST_CLOUD_ENDPOINT_AWS=http://$at:8080/" > "$STATE/cloud.env"
}

exec_runner() {
  local i=$1; shift; [ "${1:-}" = -- ] && shift
  podman exec -i "$(name r$i)" runuser -u runner -- env XDG_RUNTIME_DIR=/run/user/1000 \
    DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/1000/bus "$@"
}

# check I: rootless podman in runner I is on the systemd cgroup manager with memory, pids and cpu delegated, as the
# caps need. A runner whose PID 1 enabled no controllers below its root keeps that state for its whole boot (no wait
# changes it), so `up` refuses it; the readings name where the controllers stop.
check() {
  local i=$1 c got list um w ok=1
  c=$(name r$i)
  # the user manager runs, its service's cgroup hands memory pids cpu to its units, and podman (its last line,
  # "systemd [cpuset cpu io memory pids]", after any warning) sees them on the systemd manager
  case "$(exec_runner "$i" systemctl --user is-system-running 2>/dev/null)" in running | degraded) ;; *) ok=0 ;; esac
  um=$(podman exec "$c" cat /sys/fs/cgroup/user.slice/user-1000.slice/user@1000.service/cgroup.subtree_control 2>/dev/null)
  got=$(exec_runner "$i" podman info --format '{{.Host.CgroupManager}} {{.Host.CgroupControllers}}' 2>&1)
  list=$(printf '%s\n' "$got" | tail -1); [ "${list%% *}" = systemd ] || ok=0
  list=${list#*[}; list=${list%]}
  for w in memory pids cpu; do
    case " $list " in *" $w "*) ;; *) ok=0 ;; esac
    case " $um " in *" $w "*) ;; *) ok=0 ;; esac
  done
  [ "$ok" = 0 ] || return 0
  echo "fleet.sh: runner $i: podman reports: $got" >&2
  echo "fleet.sh: runner $i: system $(podman exec "$c" systemctl is-system-running 2>&1);" \
    "user manager $(exec_runner "$i" systemctl --user is-system-running 2>&1)" >&2
  local f
  for f in cgroup.controllers cgroup.subtree_control user.slice/user-1000.slice/user@1000.service/cgroup.subtree_control; do
    echo "fleet.sh: runner $i: /sys/fs/cgroup/$f: [$(podman exec "$c" cat "/sys/fs/cgroup/$f" 2>&1)]" >&2
  done
  return 1
}

# host BIN [FILTER...]: a runner-host test binary (`#[ignore = "runner-host"]` rows), run with --ignored in every
# runner as `runner`; the `sleipnir` and `drgnx-key` binaries next to BIN go along, and the tests find them as
# SLEIPNIR_TEST_BIN and its sibling, and the relay sidecar in the folder DRGNX_TEST_PX_DIR
host_tests() {
  local bin=$1 rc=0 c; shift
  cp "$bin" "$STATE/share/runner_host"
  local b
  for b in sleipnir drgnx-key drgnx-term "drgnx-px-$(uname -m)-linux-musl"; do
    [ ! -x "$(dirname "$bin")/../$b" ] || cp "$(dirname "$bin")/../$b" "$STATE/share/$b"
  done
  for c in $(mine | grep -- '-r[0-9]*$'); do
    echo "== $c"
    podman exec -i "$c" runuser -u runner -- env XDG_RUNTIME_DIR=/run/user/1000 \
      DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/1000/bus SLEIPNIR_TEST_BIN=/fleet/share/sleipnir DRGNX_TERM_BIN=/fleet/share/drgnx-term \
      DRGNX_TEST_PX_DIR=/fleet/share /fleet/share/runner_host --ignored --test-threads=1 "$@" || rc=1
  done
  return $rc
}

# --container: the slot scripts wrap a command in the dev container unless its words say it handles its own
# containers; this script starts podman itself, so the heavy slot must run it on the host: `$HEAVY fleet.sh --container up`
[ "${1:-}" = --container ] && shift
case "${1:-}" in
  up) shift; up "$@" ;;
  exec) shift; i=$1; shift; exec_runner "$i" "$@" ;;
  check) shift; check "$1" ;;
  test) shift; bin=${DRGNX_FLEET_TEST_BIN:?set DRGNX_FLEET_TEST_BIN to the container-built test binary}
        # the runner bundle the tests install into their runner roots: the sleipnir, drgnx-key, drgnx-njosn and drgnx-view
        # binaries and the static relay sidecar drgnx-px-<arch>-linux-musl, beside the test's deps/
        for b in sleipnir drgnx-key drgnx-njosn drgnx-view "drgnx-px-$(uname -m)-linux-musl"; do
          [ ! -x "$(dirname "$bin")/../$b" ] || cp "$(dirname "$bin")/../$b" "$STATE/share/$b"
        done
        cenv=(); [ ! -f "$STATE/cloud.env" ] || cenv=(-e "$(cat "$STATE/cloud.env")")
        # the limit is in the container: the end of `podman exec` here does not end the test there. 124: the time was up
        limit=(); [ -z "${DRGNX_FLEET_ROW_LIMIT:-}" ] || limit=(timeout -k 10 "$DRGNX_FLEET_ROW_LIMIT")
        podman exec -e HOME="$STATE/home" -e DRGNX_FLEET_SHARE="$STATE/share" ${cenv[@]+"${cenv[@]}"} "$(name hub)" \
          ${limit[@]+"${limit[@]}"} "$bin" --ignored "$@" ;;
  put) shift; for f in "$@"; do cp "$f" "$STATE/share/"; done ;;   # files appear in every runner at /fleet/share
  check-linger)   # log in over ssh, start a unit, log out, log in again: the unit is still active
        h=$(name hub)
        podman exec -e HOME="$STATE/home" "$h" ssh -F "$STATE/home/.ssh/config" r1 'systemd-run --user --unit=s1-linger --collect sleep 600'
        podman exec -e HOME="$STATE/home" "$h" ssh -F "$STATE/home/.ssh/config" r1 'systemctl --user is-active s1-linger' ;;
  host) shift; host_tests "$@" ;;
  s1)   # the fake runner's own checks (sleipnir's runner-host tests that pin the image): build, run in every runner
        args=(test -p sleipnir --no-default-features --features linux --test runner_host --no-run --message-format=json)
        if [ -n "${DRGNX_FLEET_HOST_RUSTC:-}" ]; then   # CI: the runner's own toolchain
          out=$(cd "$top" && cargo "${args[@]}" --locked --manifest-path Cargo.toml)
        else
          out=$(cd "$top" && DRGNX_BUILDER=local "$ORG/.claude/tmp/ratatoskr-cargo.sh" "${args[@]}")
        fi
        bin=$(printf '%s\n' "$out" | grep -o '"executable":"[^"]*runner_host-[^"]*"' | tail -1 | cut -d'"' -f4)
        [ -n "$bin" ] || die "s1: the runner_host test binary was not built"
        host_tests "$bin" check_limits_passes_inside_a_fake_runner a_capped_container_runs_in_a_transient_slice \
          the_container_gets_its_caps linger_keeps_a_unit_after_the_session_ends ;;
  status) mine ;;
  down) for c in $(mine); do podman rm -f -v "$c" >/dev/null; done
        # the mock cloud's podman service: ours, by its PID
        [ ! -f "$STATE/podman-service.pid" ] || kill "$(cat "$STATE/podman-service.pid")" 2>/dev/null || true
        rm -f "$PODMAN_SOCK"
        podman network rm -f "$NET" >/dev/null 2>&1 || true
        rm -r "$STATE" 2>/dev/null || true ;;
  *) die "usage: fleet.sh up|exec|check|test|host|s1|put|check-linger|status|down" ;;
esac
