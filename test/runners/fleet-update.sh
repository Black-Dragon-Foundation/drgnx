#!/usr/bin/env bash
# The `fleet-update` stage (.drgnx/jobs.toml): the update from the last release to this tree on a fake fleet, in one
# offline job (test/runners/README.md, "The update on the fleet"). The job is the `fleet` stage's kind: root of its own
# user namespace, a read-only root file system, /tmp on the job's disk.
#   fleet-update.sh FLEET_BASE_DIR FLEET_RUNNER_ROOTFS PREV_BUILD NEXT_BUILD [ROW]
# The folders are the stage's artifacts: the first two as fleet-stage.sh has them, the others the builds of the last
# release and of this tree (fleet-bundle.sh). The rows are one path, each on the state that the row before it left; a ROW
# named runs the path up to it:
#   up             the fleet is what the other rows need: a hub and two runners with a boot id of their own, a file host
#                  that a runner reaches, and no way out of the network
#   first-install  this tree's build installs in an empty home, with an empty runtime folder
#   install        the last release installs, and two runners of other names join it
#   kits           an agent's files get the last release's kit (the later rows look at them again)
#   update-broken  a build with a file that is not its manifest's is refused, and the last release goes on
#   update         this tree's build: the hub, both runners, the kit
#   kinds          one job of each kind on the updated fleet
#   back           `update --back`: the last release, both runners, one job of each kind
# The first row that fails ends the run. Exit 0 only when every row passed.
# The path up to `back` is also the row `update/from-the-old-name-and-back`: while the last release has the old program
# name, `update` goes to the new name and `update --back` to the old one, and `names_are` looks after each.
set -euo pipefail
ROWS=(up first-install install kits update-broken update kinds back)
usage="usage: fleet-update.sh FLEET_BASE_DIR FLEET_RUNNER_ROOTFS PREV_BUILD NEXT_BUILD [ROW]"
base=${1:?$usage}
rootfs=${2:?$usage}
prev_build=${3:?$usage}
next_build=${4:?$usage}
last=${5:-back}
[ $# -le 5 ] || { echo "fleet-update: name one row: the path runs up to it" >&2; exit 2; }
case " ${ROWS[*]} " in *" $last "*) ;; *) echo "fleet-update: no row $last (the rows are ${ROWS[*]})" >&2; exit 2 ;; esac
[ -f "$base/base.tar" ] || { echo "fleet-update: no base.tar in $base (the fleet-base artifact)" >&2; exit 2; }
[ -x "$rootfs/sbin/init" ] || { echo "fleet-update: no /sbin/init in $rootfs (the fleet-runner-image artifact)" >&2; exit 2; }
for d in "$prev_build" "$next_build"; do
  [ -f "$d/manifest.json" ] || { echo "fleet-update: no manifest.json in $d (a bundle artifact)" >&2; exit 2; }
done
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
# the runners' names in the hub: not their hosts' (r1, r2), as no path of an update may take one for the other
NAMES=([1]=alder [2]=birch)
# a runner's folder is on the volume where overlay mounts, as on a real machine (its home is on the container's own root)
RUNNER_ROOT=/fleet/storage/runner

# a row's check that failed: its words, and the row ends
no() { echo "fleet-update: $*" >&2; return 1; }
# in runner I as `runner`, over the hub's ssh: the way that the hub reaches it
on() { local i=$1; shift; podman exec -e HOME="$state/home" "$hub" timeout 20 ssh -F "$state/home/.ssh/config" -o BatchMode=yes "r$i" "$@"; }

# A runner refuses to be the hub's own machine by its boot id, and the fleet's containers share one kernel. A release
# build has no test variable for that, so each runner gets a boot id of its own: a file mounted over the kernel's, in that
# container only. The runner's podman has run already (`fleet up` loads the base image) and keeps the boot id that it saw:
# with another one it takes the machine for restarted and wants these two folders gone, as a restart leaves them. Then the
# unit that loads the image runs again, as at a start: it has the capabilities to make podman's user namespace, which a
# session of ssh joins and cannot make here.
# A second, clean proc goes in first: the kernel lets a container of the runner mount its own proc only while some proc in
# the runner is fully visible, and a file mounted inside the one at /proc ends that for it.
own_boot_id() {
  podman exec "$(runner "$1")" sh -c 'cat /proc/sys/kernel/random/uuid > /run/fleet-boot-id &&
    mkdir /run/fleet-proc && mount -t proc -o nosuid,nodev,noexec proc /run/fleet-proc &&
    chmod 444 /run/fleet-boot-id && mount --bind /run/fleet-boot-id /proc/sys/kernel/random/boot_id &&
    run=/run/user/$(id -u runner) && rm -rf "$run/containers" "$run/libpod/tmp" &&
    systemctl restart fleet-load-base.service'
}

# a container of the base image starts in runner I, over ssh as the health check starts its own
container_starts() {
  on "$1" 'podman run --rm --pull=never --network none registry.fedoraproject.org/fedora:45 true' 2>&1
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

# as the user of the hub's machine: `as_user SECONDS PROGRAM ARGS…` in the project's folder, ended after SECONDS
as_user() {
  local s=$1; shift
  podman exec -e HOME="$state/home" -e XDG_RUNTIME_DIR="$state/run" -w "$state/project" "$hub" timeout "$s" "$@"
}
installed=$state/home/.local/share/drgnx
# as `as_user`, with the caller's standard input
as_user_in() {
  local s=$1; shift
  podman exec -i -e HOME="$state/home" -e XDG_RUNTIME_DIR="$state/run" -w "$state/project" "$hub" timeout "$s" "$@"
}
# the name of the hub's program in the build or version DIR: `ratatoskr` in a release from before the rename
program_of() { jq -r 'if .sha256 | has("bin/ratatoskr") then "ratatoskr" else "drgnx" end' "$1/manifest.json"; }
# the installed command, by the stable path of the current version's program
drgnx() { local s=$1; shift; as_user "$s" "$installed/bin/$(program_of "$installed/current")" "$@"; }
# `update --from DIR` by the installed program. A release with the old name cannot read a build with another program's
# name (docs/guide/update.md, "One command"): then that build's own program runs it.
update_from() {
  local s=$1 dir=$2 name program
  shift 2
  name=$(program_of "$dir")
  program=$installed/bin/$name
  [ "$name" = "$(program_of "$installed/current")" ] || program=$dir/bin/$name
  as_user "$s" "$program" update --from "$dir" "$@"
}
# one that must pass: its output is shown only when it does not
must() {
  local out
  out=$(drgnx "$@" 2>&1) || no "drgnx ${*:2}: $out"
}
commit_of() { jq -r .commit "$1/manifest.json"; }

# the hub that runs is the build DIR's, by its full commit
hub_is() {
  local want got
  want=$(commit_of "$1")
  got=$(drgnx 30 status --json | jq -r .runtime.commit)
  [ "$got" = "$want" ] || no "the hub says commit [$got], the build's manifest [$want]"
}

# each runner's `serve` is the build DIR's: the program that runs, by its hash, is the manifest's
runners_are() {
  local want got i
  want=$(jq -r '.sha256["bundle/x86_64/sleipnir"]' "$1/manifest.json")
  for i in 1 2; do
    # every process of `runner` whose program is a sleipnir: one hash
    got=$(on "$i" 'for p in /proc/[0-9]*; do case $(readlink "$p/exe" 2>/dev/null) in */sleipnir*) sha256sum < "$p/exe"; esac; done | sort -u')
    [ "$got" = "$want  -" ] || no "${NAMES[$i]} runs the sleipnir [$got], the build's is [$want]" || return 1
  done
}

# both runners are ready: `runner add` ends before the health check does. The command line has no event for its end, so this
# looks once in 2 s, for 180 s at most
runners_ready() {
  local states end=$((SECONDS + 180))
  while :; do
    states=$(drgnx 30 runner list --json | jq -r '.runners[] | select(.name != "local") | "\(.name) \(.state.kind)"' | sort)
    [ "$states" != "${NAMES[1]} ready"$'\n'"${NAMES[2]} ready" ] || return 0
    [ "$SECONDS" -lt "$end" ] ||
      no "the runners are not ready after 180 s: [$states] $(drgnx 30 runner list 2>&1)" || return 1
    sleep 2
  done
}

# the update's own words, in $state/update.txt: both runners got the bundle and passed their health check. (An update
# whose runner failed ends with 0 and a warning.)
runners_passed() {
  local i
  for i in 1 2; do
    grep -q "runner ${NAMES[$i]}: bundle copied, canary passed" "$state/update.txt" ||
      no "${NAMES[$i]} did not pass its health check: $(cat "$state/update.txt")" || return 1
  done
}

# the user's agent files: drgnx's server by the stable path and with its tier, the user's own server as it was
kit_stands() {
  local got
  got=$(jq -r '.mcpServers.drgnx.command' "$state/home/.claude.json")
  [ "$got" = "$installed/bin/$(program_of "$installed/current")" ] || no "the kit's server is [$got], not the stable path" || return 1
  jq -e '.mcpServers.drgnx.args | index("--tier") as $t | $t != null and .[$t + 1] == "full"' "$state/home/.claude.json" >/dev/null ||
    no "the kit lost its tier: $(jq -c .mcpServers.drgnx "$state/home/.claude.json")" || return 1
  got=$(jq -c '.mcpServers.mine' "$state/home/.claude.json")
  [ "$got" = '{"command":"/usr/bin/true","args":["mine"]}' ] || no "the user's own server is now $got"
}

# The looks of the row `update/from-the-old-name-and-back`: the one program name of the current version in the user's
# command, the stable path, the hub's process, one hook of the kit and one call of its MCP server. The fleet's hub has no
# user manager, so there is no unit to look at: the process is the look. Every look runs, so one run tells all that is wrong.
names_are() {
  local name other got pid prog cmd line ask answers mcp_pid bad=0
  local -a args
  name=$(program_of "$installed/current")
  other=ratatoskr
  [ "$name" != ratatoskr ] || other=drgnx
  prog=$installed/bin/$name
  got=$(readlink "$state/home/.local/bin/$name") && [ "$got" = "$prog" ] ||
    no "the command $name is [$got], not a link to $prog" || bad=1
  for got in "$state/home/.local/bin/$other" "$installed/bin/$other"; do
    [ ! -L "$got" ] && [ ! -e "$got" ] || no "$got stands beside $name" || bad=1
  done

  # by its first argument: the hub is not dumpable, so no other process reads which file it runs (/proc/PID/exe)
  pid=$(drgnx 30 status --json | jq -r .pid)
  got=$(as_user 10 cat "/proc/$pid/cmdline" | tr '\0' '\n' | sed -n 1p) || got=""
  case $got in
    "$prog" | "$installed/versions/"*"/bin/$name") ;;
    *) no "the hub's process $pid is [$got], not a $name of the install" || bad=1 ;;
  esac

  cmd=$(jq -r '[.hooks.PreToolUse[]? | .hooks[].command | select(contains(" agents hook pre-bash "))][0] // ""' \
    "$state/home/.claude/settings.json") || cmd=""
  if [ "$cmd" = "$prog agents hook pre-bash --kind claude" ]; then
    printf '{"tool_name":"Bash","tool_input":{"command":"true"},"cwd":"%s"}' "$state/project" |
      as_user_in 30 sh -c "$cmd" > "$state/hook.txt" 2>&1 ||
      no "the hook ended with $?: $(cat "$state/hook.txt")" || bad=1
  else
    no "the hook command is [$cmd]" || bad=1
  fi

  cmd=$(jq -r .mcpServers.drgnx.command "$state/home/.claude.json")
  mapfile -t args < <(jq -r '.mcpServers.drgnx.args[]' "$state/home/.claude.json")
  coproc MCP { as_user_in 60 "$cmd" "${args[@]}" 2> "$state/mcp.txt"; }
  mcp_pid=$MCP_PID
  exec {ask}>&"${MCP[1]}" {answers}<&"${MCP[0]}"
  printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"fleet-update","version":"1"}}}' >&"$ask"
  got=""
  while read -r -t 30 line <&"$answers"; do
    case $line in *'"serverInfo"'*) got=up; break ;; esac
  done
  if [ "$got" = up ]; then
    printf '%s\n' '{"jsonrpc":"2.0","method":"notifications/initialized"}' '{"jsonrpc":"2.0","id":2,"method":"tools/list"}' >&"$ask"
    while read -r -t 30 line <&"$answers"; do
      case $line in *'"tools":['*) got=listed; break ;; esac
    done
  fi
  exec {ask}>&- {answers}<&-
  kill "$mcp_pid" 2>/dev/null || true
  wait "$mcp_pid" 2>/dev/null || true
  [ "$got" = listed ] ||
    no "the MCP server $cmd gave no list of tools (it stopped at [$got]; its last line: $line): $(cat "$state/mcp.txt")" || bad=1
  return "$bad"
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
  for i in 1 2; do
    got=$(container_starts "$i") || no "no container starts in r$i: $got" || return 1
  done
  echo "up: a container starts in each runner"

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

# The harness sees no mount of the job's root, so a build goes into the fleet's folder: `copy_build DIR NAME`.
copy_build() {
  cp -r --reflink=auto --no-preserve=ownership "$1" "$state/$2"
  chmod -R u+w "$state/$2"
}

# In a home and a runtime folder of its own, apart from the other rows': no hub has run there, so the runtime folder holds
# no folder of a hub. A machine that started again is the same for an update. (The hub's lock is in that folder.)
row_first_install() {
  copy_build "$next_build" next
  local build=$state/next
  # the helpers read these two: for this row the user has another home
  local state=$state/new
  local installed=$state/home/.local/share/drgnx
  mkdir -p "$state/home" "$state/project" "$state/run" && chmod 700 "$state/run"
  [ -z "$(ls -A "$state/run")" ] || no "the runtime folder is not empty: $(ls -A "$state/run")" || return 1
  as_user 180 "$build/bin/$(program_of "$build")" update --from "$build" --force > "$state/update.txt" 2>&1 ||
    no "the first install ended with $?: $(cat "$state/update.txt")" || return 1
  must 60 ensure --timeout 50 || return 1
  hub_is "$build" || return 1
  must 60 stop || return 1
  echo "first-install: this tree's build installs where no hub has run"
}

row_install() {
  local i out
  copy_build "$prev_build" prev
  mkdir -p "$state/project" "$state/run" && chmod 700 "$state/run"
  as_user 180 "$state/prev/bin/$(program_of "$state/prev")" update --from "$state/prev" --force > "$state/update.txt" 2>&1 ||
    no "the install ended with $?: $(cat "$state/update.txt")" || return 1
  must 60 ensure --timeout 50 || return 1
  hub_is "$state/prev" || return 1
  digest=$(on 1 "podman image inspect registry.fedoraproject.org/fedora:45 --format '{{.Digest}}'") && [ -n "$digest" ] ||
    no "r1 has no digest of the base image" || return 1
  image=registry.fedoraproject.org/fedora@$digest
  must 30 settings set runners.image "$image" --level user || return 1
  for i in 1 2; do
    # dedicated, as a build machine is: a shared runner takes no job on battery, and a container sees the supplies of the
    # machine that this test runs on (the last release takes the battery of a wireless mouse for the machine's)
    must 180 runner add "r$i" --trust mine --role dedicated --name "${NAMES[$i]}" --root "$RUNNER_ROOT" || return 1
  done
  # the hub's machine takes no job here: each runs on a runner
  must 30 runner pause local || return 1
  runners_are "$state/prev" || return 1
  runners_ready || return 1
  echo "install: the hub and two runners are the last release"
}

row_kits() {
  printf '{"mcpServers":{"mine":{"command":"/usr/bin/true","args":["mine"]}}}\n' > "$state/home/.claude.json"
  must 60 agents setup --kind claude --user --tier full --yes || return 1
  kit_stands || return 1
  echo "kits: the last release's kit is in the user's agent files"
}

row_update_broken() {
  local rc=0
  cp -r --reflink=auto "$state/next" "$state/broken"
  # one byte more: the program is still one, and its hash is not the manifest's
  printf 'x' >> "$state/broken/bundle/x86_64/sleipnir"
  update_from 180 "$state/broken" --force --accept-loss > "$state/update.txt" 2>&1 || rc=$?
  rm -r "$state/broken"
  # `timeout` ends with 124: a hang is no refusal
  [ "$rc" != 0 ] && [ "$rc" != 124 ] || no "the broken build ended with $rc: $(cat "$state/update.txt")" || return 1
  grep -q 'bundle/x86_64/sleipnir' "$state/update.txt" ||
    no "the refusal does not name the file: $(cat "$state/update.txt")" || return 1
  hub_is "$state/prev" && runners_are "$state/prev" || return 1
  echo "update-broken: refused with $rc, the last release goes on"
}

row_update() {
  local rc=0 ensured=0 line
  # an `ensure` made while the update runs (after its first line of the plan) starts no other build. It may be answered
  # by the old hub before the stop, or wait for the new one: both are right, so its end is asserted and not its time
  exec {told}< <(update_from 600 "$state/next" --force --accept-loss 2>&1; echo "rc=$?")
  : > "$state/update.txt"
  local asked=""
  while read -r -t 610 line <&"$told"; do
    case $line in
      rc=*) rc=${line#rc=}; break ;;
      "update: "*) [ -n "$asked" ] || { drgnx 300 ensure --timeout 280 > "$state/ensure.txt" 2>&1 & asked=$!; } ;;
    esac
    printf '%s\n' "$line" >> "$state/update.txt"
  done
  exec {told}<&-
  [ "$rc" = 0 ] && [ -n "$asked" ] || no "the update ended with $rc: $(cat "$state/update.txt")" || return 1
  wait "$asked" || ensured=$?
  [ "$ensured" = 0 ] || no "the ensure during the update ended with $ensured: $(cat "$state/ensure.txt")" || return 1
  hub_is "$state/next" && runners_passed && runners_are "$state/next" || return 1
  # every installed file is the manifest's, the arm64 bundle too: the fleet has no arm64 runner, so for that one the hash is
  # all that this row proves
  (cd "$installed/current" && jq -r '.sha256 | to_entries[] | "\(.value)  \(.key)"' manifest.json | sha256sum --quiet -c -) ||
    no "an installed file is not the manifest's" || return 1
  jq -e '.sha256 | has("bundle/aarch64/sleipnir")' "$installed/current/manifest.json" >/dev/null ||
    no "the build has no arm64 bundle" || return 1
  # in the user's agent files the update changes only the program path of drgnx's own entries (docs/guide/update.md)
  kit_stands && names_are || return 1
  echo "update: the hub and two runners are this tree's; arm64: the files' hashes only"
}

# why each job in $state/check.txt is as it is, and the end of the log of each input that failed
kinds_why() {
  local j why
  grep -o '\bx[0-9a-f]\{10,\}\b' "$state/check.txt" | sort -u | while read -r j; do
    why=$(drgnx 30 jobs why "$j" 2>&1) || true
    printf '%s: %s\n' "$j" "$why"
    for j in $(grep -o 'failed (job [a-z0-9]*' <<< "$why" | cut -d' ' -f3 | sort -u); do
      printf 'the log of %s:\n%s\n' "$j" "$(drgnx 30 jobs log "$j" 2>&1 | tail -30)"
    done
  done
}

# One job of each kind, in a project of its own: a stage, a `command`, an `image`, a `fetch` and a `files` artifact.
# kinds_run WHEN: WHEN is in the project's files, so no earlier job answers for this one.
kinds_run() {
  local p=$state/project id out rc=0 line
  mkdir -p "$p/.drgnx"
  head -c 65536 /dev/urandom > "$state/files/fetched-$1.bin"
  head -c 65536 /dev/urandom > "$state/files/listed-$1.bin"
  local fetched listed url=http://$FILES_NAME:$FILES_PORT
  fetched=$(sha256sum < "$state/files/fetched-$1.bin" | cut -d' ' -f1)
  listed=$(sha256sum < "$state/files/listed-$1.bin" | cut -d' ' -f1)
  echo "$1" > "$p/when"
  echo "$fetched" > "$p/fetched.pin"
  echo "$url/listed-$1.bin $listed listed.bin" > "$p/listed.files"
  echo "$1" > "$p/.drgnx/built"
  # by the tag that each runner has: a base named by its digest is pulled from its registry, which this network has not.
  # No RUN step: podman gives one a network by /dev/net/tun, which a runner inside a job has not
  printf 'FROM registry.fedoraproject.org/fedora:45\nCOPY built /built\n' > "$p/.drgnx/Containerfile"
  cat > "$p/.drgnx/jobs.toml" <<EOF
jobs = 1
project = "kinds"
default-pipeline = "all"

[toolchains.base]
image = "$image"

[toolchains.built]
image = { artifact = "built-image" }

[[artifact]]
name = "built-image"
kind = "image"
dir = ".drgnx"
path = ".drgnx/Containerfile"
inputs = [".drgnx/Containerfile", ".drgnx/built"]

[[artifact]]
name = "made"
kind = "command"
toolchain = "base"
inputs = ["when"]
steps = [["sh", "-c", 'cat when > "\$0/made"', "{build}"]]
keep = { from = ".", paths = ["made"] }

# a job's proxy takes CONNECT only, and the file host speaks plain HTTP: so the request goes through a tunnel
[[artifact]]
name = "fetched"
kind = "fetch"
toolchain = "base"
hosts = ["$FILES_NAME:$FILES_PORT"]
pins = ["fetched.pin"]
steps = [["sh", "-c", 'curl -sSf --proxytunnel --max-time 30 -o "\$0/fetched.bin" $url/fetched-$1.bin', "{out}"]]

[[artifact]]
name = "listed"
kind = "fetch"
preset = "files"
hosts = ["$FILES_NAME:$FILES_PORT"]
pins = ["listed.files"]

[[stage]]
name = "plain"
toolchain = "base"
run = ["grep", "-x", "$1", "when"]

[[stage]]
name = "command"
toolchain = "base"
run = ["grep", "-x", "$1", "{art:made}/made"]
uses = [{ artifact = "made", use = "ro" }]

[[stage]]
name = "image"
toolchain = "built"
run = ["grep", "-x", "$1", "/built"]

[[stage]]
name = "fetch"
toolchain = "base"
run = ["sh", "-c", 'echo "$fetched  \$0/fetched.bin" | sha256sum -c -', "{art:fetched}"]
uses = [{ artifact = "fetched", use = "ro" }]

[[stage]]
name = "files"
toolchain = "base"
run = ["sh", "-c", 'echo "$listed  \$0/listed.bin" | sha256sum -c -', "{art:listed}"]
uses = [{ artifact = "listed", use = "ro" }]

[pipelines]
all = ["plain", "command", "image", "fetch", "files"]
EOF
  git() { command git -C "$p" -c user.name=t -c user.email=t@example.invalid -c commit.gpgsign=false "$@"; }
  [ -d "$p/.git" ] || git init -q -b main
  git add -A && git commit -q -m "kinds $1"
  unset -f git
  id=$(drgnx 30 jobs project list | awk '$2 == "kinds" { print $1 }')
  if [ -z "$id" ]; then
    must 30 jobs project add "$p" --name kinds || return 1
    id=$(drgnx 30 jobs project list | awk '$2 == "kinds" { print $1 }')
    [ -n "$id" ] || no "the project is not listed" || return 1
  fi
  # the grants of this fleet's own hub, which ends with the job: the base image, the image build, the file host, and
  # the two fetches, whose commands the hub names itself when a check waits for them
  must 30 jobs allow "$id" image "$digest" || return 1
  must 30 jobs allow "$id" build-net mine || return 1
  must 30 jobs allow "$id" net "$FILES_NAME:$FILES_PORT" || return 1
  drgnx 300 jobs check "$p" tag="ask-$1" --wait --out "$state/ask-$1" > "$state/check.txt" 2>&1 || rc=$?
  if [ "$rc" != 0 ]; then
    while read -r line; do
      must 30 jobs allow "$id" net "$line" || return 1
    done < <(grep -o "jobs allow $id net [a-z]*@[0-9a-f]\{64\}" "$state/check.txt" | awk '{ print $5 }' | sort -u)
    rc=0
    drgnx 600 jobs check "$p" tag="kinds-$1" --wait --out "$state/kinds-$1" > "$state/check.txt" 2>&1 || rc=$?
    out=$state/kinds-$1/summary.txt
  else
    out=$state/ask-$1/summary.txt
  fi
  [ "$rc" = 0 ] || no "the check of the five kinds ended with $rc: $(cat "$state/check.txt") $(kinds_why)" || return 1
  for line in plain command image fetch files; do
    grep -q "^$line rc=0" "$out" || no "$line did not pass: $(cat "$out")" || return 1
  done
  echo "$1: a stage, a command, an image, a fetch and a file list ran"
}

row_kinds() { kinds_run kinds; }

row_back() {
  local rc=0
  drgnx 600 update --back --accept-loss > "$state/update.txt" 2>&1 || rc=$?
  [ "$rc" = 0 ] || no "update --back ended with $rc: $(cat "$state/update.txt")" || return 1
  hub_is "$state/prev" && runners_passed && runners_are "$state/prev" && kit_stands && names_are || return 1
  echo "back: the hub and two runners are the last release again"
  [ "$(program_of "$state/prev")" = "$(program_of "$state/next")" ] ||
    echo "update/from-the-old-name-and-back: the old name, the new one and the old one again"
  kinds_run back
}

trap 'fleet down >/dev/null 2>&1 || true' EXIT
echo "== fleet up"
# a copy of the runner's root file system: an overlay over the artifact's own folder is refused (fleet-stage.sh)
mkdir -p /tmp/fleet-rootfs && cp -a --reflink=auto "$rootfs/." /tmp/fleet-rootfs/
fleet up --runners 2 --base-tar "$base/base.tar" --runner-rootfs /tmp/fleet-rootfs --hub-rootfs /
own_boot_id 1
own_boot_id 2
serve_files

for r in "${ROWS[@]}"; do
  echo "== $r"
  began=$SECONDS
  "row_${r//-/_}" || { echo "fleet-update: rc=1 failed: $r"; exit 1; }
  echo "== $r passed in $((SECONDS - began)) s"
  [ "$r" != "$last" ] || break
done
echo "fleet-update: rc=0"
