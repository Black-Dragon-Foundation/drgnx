#!/usr/bin/env bash
# The Rust half of drgnx's timing lane: the `#[ignore = "timing: …"]` tests under runtime/, which every
# other Rust job leaves out (a shared runner's clock judges nothing there).
#   test/timing-rust.sh [--report F]            run them from a Fedora 45 container (DRGNX_CONTAINER, else podman): the
#                                               prebuilt DRGNX_TEST_RUST_IMAGE (test/container/Containerfile.rust, which
#                                               CI's test-image step sets), else plain Fedora 45 and its Rust from dnf
#   test/timing-rust.sh --inside [--report F] [--grammars DIR] [--only=NAME[,NAME]]
#                                               the same in this environment (the container runs this); DIR is the grammar
#                                               cache of test/packs/hub-grammars.sh, for the rows that parse
# Each row of timing-rust.txt is one test run alone (--test-threads 1); F gets one line per row, `ROW pass|red`.
# Exit 1 when a row is red (a row that ran no test is red), 2 on a usage error.  The checkout is mounted
# read-only, the cargo target directory is a tmpfs, and the container is memory-capped.
set -u
root=$(cd "$(dirname "$0")/.." && pwd)
rows=$root/test/timing-rust.txt
report=""
inside=0
grammars=""
only=()
while [ $# -gt 0 ]; do
  case $1 in
    --report) report=$2; shift 2 ;;
    --inside) inside=1; shift ;;
    --grammars) grammars=$2; shift 2 ;;
    # one word for each row, as the runners pass a selection (`timing-rust=NAME,NAME`)
    --only=*) IFS=, read -r -a more <<<"${1#--only=}"; only+=("${more[@]}"); shift ;;
    *) echo "usage: timing-rust.sh [--inside] [--report F] [--grammars DIR] [--only=NAME[,NAME]]" >&2; exit 2 ;;
  esac
done
emit() { if [ -n "$report" ]; then tee "$report"; else cat; fi; }

if [ "$inside" = 0 ]; then
  "${DRGNX_CONTAINER:-podman}" run --rm --init --memory 6g --memory-swap 6g --tmpfs /tmp/target:size=4g \
    -v "$root:/src:ro,z" -w /src "${DRGNX_TEST_RUST_IMAGE:-registry.fedoraproject.org/fedora:45}" \
    bash test/timing-rust.sh --inside </dev/null | emit
  exit "${PIPESTATUS[0]}"
fi

command -v cargo >/dev/null 2>&1 || dnf -y -q install cargo rust gcc >/dev/null 2>&1 || { echo "timing-rust: no toolchain"; exit 1; }
if [ -n "$grammars" ]; then
  exports=$(bash "$root/test/packs/hub-grammars.sh" "$grammars") || { echo "timing-rust: no grammars"; exit 1; }
  eval "$(grep '^export ' <<<"$exports")"
fi
# a job of the runners names its build folder on the disk; /tmp is memory there and too small for both builds
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-/tmp/target} CARGO_TERM_COLOR=never
out=$(mktemp)
# the rows that start the mock program find it here
if [ ${#only[@]} -eq 0 ] || [[ " ${only[*]} " == *the_time_of_a_question* ]]; then
  if cargo build --locked --release --manifest-path "$root/Cargo.toml" -p domr --bin ratatoskr-mock >"$out" 2>&1; then
    export RATATOSKR_MOCK=$CARGO_TARGET_DIR/release/ratatoskr-mock
  else
    echo "timing-rust: ratatoskr-mock did not build: $(grep '^error' "$out" | tail -1)" | emit
  fi
fi
sed 's/#.*//' "$rows" | awk 'NF' | while read -r crate target test mode; do
  [ ${#only[@]} -gt 0 ] && [[ " ${only[*]} " != *" $test "* && " ${only[*]} " != *" $crate::$test "* ]] && continue
  : >"$out.ran"
  # a fleet row needs the fake fleet: test/runners/drills.sh --timing runs it
  if [ "${mode:-}" = fleet ]; then echo "$crate::$test fleet (drills.sh --timing)"; continue; fi
  args=(test --locked --manifest-path "$root/Cargo.toml" -p "$crate")
  [ "$crate" = ratatoskr ] && args+=(--features ratatoskr/test-hooks)
  [ "${mode:-}" = release ] && args+=(--release)
  if [ "$target" = lib ]; then args+=(--lib); else args+=(--test "$target"); fi
  if cargo "${args[@]}" -- --ignored --test-threads 1 "$test" >"$out" 2>&1 && grep -q '^test result: ok. 1 passed' "$out"; then
    echo "$crate::$test pass"
  else
    # the panic and the line after it, or the compiler's error: a crate's name can hold either word
    why=$(grep -m1 -A1 -E 'panicked at|^error' "$out" | tr '\n' ' ' | cut -c1-1000)
    [ -n "$why" ] || why="no test passed: $(grep -m1 '^test result' "$out")"
    echo "$crate::$test red ($why)"
    : >"$out.red"
  fi
done | emit
rc=0
[ -e "$out.red" ] && rc=1
[ ${#only[@]} -gt 0 ] && [ ! -e "$out.ran" ] && { echo "timing-rust: no row is named ${only[*]}"; rc=1; }
rm -f "$out" "$out.red" "$out.ran"
exit "$rc"
