#!/usr/bin/env bash
# The `fleet-update` stage (.drgnx/jobs.toml): the update from the last release to this tree on a fake fleet, in one
# offline job (test/runners/README.md, "The update on the fleet"). The job is the `fleet` stage's kind: root of its own
# user namespace, a read-only root file system, /tmp on the job's disk.
#   fleet-update.sh FLEET_BASE_DIR FLEET_RUNNER_ROOTFS [ROW...]
# The folders are the stage's artifacts, as fleet-stage.sh has them. A ROW is one of:
#   up      the fleet is what the other rows need: a hub and two runners with a boot id of their own, a file host that a
#           runner reaches, and no way out of the network
# No row named: every row, in that order. Exit 0 only when every row passed.
set -euo pipefail
DEFAULT=(up)
base=${1:?usage: fleet-update.sh FLEET_BASE_DIR FLEET_RUNNER_ROOTFS [ROW...]}
rootfs=${2:?usage: fleet-update.sh FLEET_BASE_DIR FLEET_RUNNER_ROOTFS [ROW...]}
shift 2
[ $# -gt 0 ] || set -- "${DEFAULT[@]}"
for r in "$@"; do
  case $r in up) ;; *) echo "fleet-update: no row $r (the rows are ${DEFAULT[*]})" >&2; exit 2 ;; esac
done
[ -f "$base/base.tar" ] || { echo "fleet-update: no base.tar in $base (the fleet-base artifact)" >&2; exit 2; }
[ -x "$rootfs/sbin/init" ] || { echo "fleet-update: no /sbin/init in $rootfs (the fleet-runner-image artifact)" >&2; exit 2; }
[ "$(id -u)" = 0 ] || { echo "fleet-update: the job is not root of its namespace: the runner gave no nested-containers" >&2; exit 2; }
top=$(cd "$(dirname "$0")/../.." && pwd)
cd "$top"

# the job's podman, as fleet-stage.sh sets it: everything it writes under /tmp, cgroupfs, its events to a file
n=/tmp/nested
mkdir -p "$n/storage" "$n/run" "$n/networks" "$n/tmp"
printf '[storage]\ndriver = "overlay"\ngraphroot = "%s/storage"\nrunroot = "%s/run"\n' "$n" "$n" > "$n/storage.conf"
printf '[engine]\ncgroup_manager = "cgroupfs"\nevents_logger = "file"\nevents_logfile_path = "%s/events.log"\ntmp_dir = "%s/tmp"\n[network]\nnetwork_config_dir = "%s/networks"\n' \
  "$n" "$n" "$n" > "$n/containers.conf"
export CONTAINERS_STORAGE_CONF=$n/storage.conf CONTAINERS_CONF=$n/containers.conf

# The runner's proxy connects to public addresses only, so the file host needs one that counts as public. 192.88.99.0/24
# was the 6to4 relays' range and is retired (RFC 7526): no host has it. The network is internal (fleet.sh, offline mode),
# and the row `up` shows that nothing leaves it.
export DRGNX_FLEET_NET=192.88.99
export DRGNX_FLEET_DIR=/tmp/fleet DRGNX_FLEET_RUN=update DRGNX_FLEET_PREFIX=stage-fleet
state=$DRGNX_FLEET_DIR/$DRGNX_FLEET_RUN
hub=$DRGNX_FLEET_PREFIX-$DRGNX_FLEET_RUN-hub
runner() { echo "$DRGNX_FLEET_PREFIX-$DRGNX_FLEET_RUN-r$1"; }
fleet() { bash test/runners/fleet.sh "$@"; }
FILES_NAME=files.fleet.example.org FILES_PORT=8080

# a row's check that failed: its words, and the row ends
no() { echo "fleet-update: $*" >&2; return 1; }
# in runner I as `runner`, over the hub's ssh: the way that the hub reaches it
on() { local i=$1; shift; podman exec -e HOME="$state/home" "$hub" timeout 20 ssh -F "$state/home/.ssh/config" -o BatchMode=yes "r$i" "$@"; }

# A runner refuses to be the hub's own machine by its boot id, and the fleet's containers share one kernel. A release
# build has no test variable for that, so each runner gets a boot id of its own: a file mounted over the kernel's, in that
# container only.
own_boot_id() {
  podman exec "$(runner "$1")" sh -c 'cat /proc/sys/kernel/random/uuid > /run/fleet-boot-id &&
    chmod 444 /run/fleet-boot-id && mount --bind /run/fleet-boot-id /proc/sys/kernel/random/boot_id'
}

# The file host: in the hub's container, the folder $state/files. Its first line is the event that it listens.
serve_files() {
  mkdir -p "$state/files"
  local i line=""
  for i in 1 2; do
    podman exec "$(runner "$i")" sh -c "echo '$DRGNX_FLEET_NET.2 $FILES_NAME' >> /etc/hosts"
  done
  exec {served}< <(exec podman exec "$hub" zsh -f "$top/test/runners/fleet-files.zsh" "$state/files" "$FILES_PORT" 2>&1)
  read -r -t 20 line <&"$served" || true
  [ "$line" = LISTENING ] || no "the file host did not start: ${line:-no line in 20 s}"
}

# reach CONTAINER ADDRESS PORT: `open`, or the words of the failed connect
reach() {
  podman exec "$1" timeout 10 bash -c "exec 3<>/dev/tcp/$2/$3 && echo open" 2>&1 || true
}

row_up() {
  local a b h c got want i
  # the boot ids: in a session of the hub's ssh and in a unit of the runner's user manager, where `serve` can run
  h=$(podman exec "$hub" cat /proc/sys/kernel/random/boot_id)
  a=$(on 1 cat /proc/sys/kernel/random/boot_id)
  b=$(on 2 cat /proc/sys/kernel/random/boot_id)
  [ -n "$h" ] && [ -n "$a" ] && [ -n "$b" ] || no "a boot id is empty: hub [$h], r1 [$a], r2 [$b]" || return 1
  [ "$h" != "$a" ] && [ "$h" != "$b" ] && [ "$a" != "$b" ] || no "the boot ids are not three: hub $h, r1 $a, r2 $b" || return 1
  for i in 1 2; do
    want=$a; [ "$i" = 1 ] || want=$b
    got=$(on "$i" 'XDG_RUNTIME_DIR=/run/user/$(id -u) systemd-run --user --quiet --wait --pipe cat /proc/sys/kernel/random/boot_id')
    [ "$got" = "$want" ] || no "a user unit of r$i reads the boot id [$got], its session [$want]" || return 1
  done
  echo "up: three boot ids"

  # the closed network. The probe itself works (r1's sshd), the network is internal, and a connect out of it ends with
  # "Network is unreachable" at once: with any route out, a connect to 192.0.2.1 (a documentation address, no host) would
  # end in another way (a time limit, "No route to host")
  got=$(reach "$hub" "$DRGNX_FLEET_NET.11" 22)
  [ "$got" = open ] || no "the probe does not reach r1's sshd: $got" || return 1
  got=$(podman network inspect "fleet-$DRGNX_FLEET_RUN" --format '{{.Internal}}')
  [ "$got" = true ] || no "the fleet's network is not internal: $got" || return 1
  for c in "$hub" "$(runner 1)" "$(runner 2)"; do
    got=$(reach "$c" 192.0.2.1 443)
    case $got in
      *"Network is unreachable"*) ;;
      *) no "$c has a way out of the fleet's network: $got" || return 1 ;;
    esac
  done
  echo "up: no container has a way out"

  # the file host: a binary file comes whole, a name that is not there is a 404
  head -c 1048576 /dev/urandom > "$state/files/probe.bin"
  want=$(sha256sum < "$state/files/probe.bin")
  got=$(on 1 "curl -sSf --max-time 15 http://$FILES_NAME:$FILES_PORT/probe.bin | sha256sum")
  [ "$got" = "$want" ] || no "the file host gave [$got], the file is [$want]" || return 1
  got=$(on 1 "curl -s --max-time 15 -o /dev/null -w '%{http_code}' http://$FILES_NAME:$FILES_PORT/none.bin")
  [ "$got" = 404 ] || no "a file that is not there gave [$got], not 404" || return 1
  echo "up: a runner downloads from the file host"
}

trap 'fleet down >/dev/null 2>&1 || true' EXIT
echo "== fleet up"
# a copy of the runner's root file system: an overlay over the artifact's own folder is refused (fleet-stage.sh)
mkdir -p /tmp/fleet-rootfs && cp -a --reflink=auto "$rootfs/." /tmp/fleet-rootfs/
fleet up --runners 2 --base-tar "$base/base.tar" --runner-rootfs /tmp/fleet-rootfs --hub-rootfs /
own_boot_id 1
own_boot_id 2
serve_files

rc=0
fails=""
for r in "$@"; do
  echo "== $r"
  "row_${r//-/_}" || { rc=1; fails="$fails $r"; echo "== $r FAILED"; }
done
echo "fleet-update: rc=$rc${fails:+ failed:$fails}"
exit $rc
