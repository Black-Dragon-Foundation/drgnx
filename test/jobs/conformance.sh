#!/usr/bin/env bash
# The conformance shards' program (docs/develop/ci.md, "The dev profile"). A shard runs in a scratch view of the folder of
# `build`'s share whose source is closest to its tree; after `build` passed, that is `build`'s folder of this tree.
# Three steps:
#   1. `build`'s own cargo command (the flags before `--`, in `build`'s environment): in the view of this tree's build every
#      unit is fresh and nothing compiles; in any other view cargo compiles what differs, so the shard never runs a binary of
#      another tree. The count of the units that were not fresh goes to the log: 0 is the proof that the view was this
#      tree's build.
#   2. the plugin fixtures that the `hooks/*` rows install: brokkr's `host` test writes them to target/plugin-fixtures.
#   3. `domr` and the hub from the target folder of step 1, on this shard's rows. With no selection, at least one row must
#      have run (`PASS` or `FAIL`), else the shard is red.
# Usage: bash test/jobs/conformance.sh GRAMMARS MODELS [CARGO FLAGS] -- [domr args, the selected rows]
set -euo pipefail
grammars=${1:?usage: conformance.sh GRAMMARS MODELS [CARGO FLAGS] -- [ARGS]}
models=${2:?usage: conformance.sh GRAMMARS MODELS [CARGO FLAGS] -- [ARGS]}
shift 2
# the cargo flags (`-j N`, `--locked`, `--features X`) are the words before `--`
cargo_flags=()
while [ "$#" -gt 0 ] && [ "$1" != -- ]; do
  cargo_flags+=("$1")
  shift
done
[ "${1:-}" = -- ] && shift

target=${CARGO_TARGET_DIR:-target}

# step 1: cargo's messages say, unit by unit, whether it was fresh
msgs=$(mktemp)
trap 'rm -f "$msgs"' EXIT
cargo build --workspace --all-targets "${cargo_flags[@]}" --message-format json-render-diagnostics > "$msgs"
units=$(jq -s '[.[] | select(.reason == "compiler-artifact")] | length' "$msgs")
stale=$(jq -s '[.[] | select(.reason == "compiler-artifact" and .fresh == false)] | length' "$msgs")
echo "conformance: $stale of $units units were not fresh" >&2

# step 2: `build`'s features and the one that the `host` test names (cargo refuses a named target without it)
cargo test --locked --workspace --features ratatoskr/test-hooks,ferja/test-hooks,brokkr/test-support --test host \
  every_fixture_that_needs_only_the_provided_interfaces_loads

# step 3: a job's own variable never starts with DRGNX_ (the runner refuses it): the test variables are exported here
eval "$(bash test/packs/hub-grammars.sh "$grammars" | grep "^export ")"
export DRGNX_TEST_ADAPTER=llvmpipe DRGNX_TEST_MODELS="$models"
log=$(mktemp)
trap 'rm -f "$msgs" "$log"' EXIT
# a row waits most of its time (274 s of rows took about half a core), so a shard runs several at the same time; the three
# shards of a run share the machine with the unit tests, which take longer, so each takes a twelfth of its processors
rows=$(( $(nproc) / 12 ))
[ "$rows" -ge 1 ] || rows=1
# a red `domr` ends the script here with its own status (`pipefail`)
"$target"/debug/domr --hub-bin "$target"/debug/ratatoskr --scenarios test/conformance --require-all \
  --shard "$CONFORMANCE_SHARD" --timings test/conformance/timings.json \
  --rows-at-once "$rows" "$@" | tee "$log"
# a shard of a whole run (no selection) that ran no row proves nothing; a skipped row is not a run
if [ "$#" -eq 0 ] && ! grep -qE '^(PASS|FAIL) ' "$log"; then
  echo "conformance: the shard $CONFORMANCE_SHARD of a whole run ran no row" >&2
  exit 1
fi
