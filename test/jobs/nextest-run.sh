#!/usr/bin/env bash
# The run step of an output-keyed `nextest` stage (`run = [...]`, docs/guide/job-packs.md, "Output keys"): nextest runs the
# programs that the build step made, from the binary list and the cargo metadata that the preset's `executables` command
# wrote (`$target/drgnx-view`). It builds nothing: a unit's test processes run in the view the runner made for it, so the
# programs must already be there.
# Usage: bash test/jobs/nextest-run.sh GRAMMARS MODELS -- [nextest args, the selected rows]
set -euo pipefail
grammars=${1:?usage: nextest-run.sh GRAMMARS MODELS -- [ARGS]}
models=${2:?usage: nextest-run.sh GRAMMARS MODELS -- [ARGS]}
shift 2
[ "${1:-}" = -- ] && shift

# a job's own variable never starts with DRGNX_ (the runner refuses it): the test variables are exported here
eval "$(bash test/packs/hub-grammars.sh "$grammars" | grep "^export ")"
export DRGNX_TEST_ADAPTER=llvmpipe DRGNX_TEST_MODELS="$models"

lists="${CARGO_TARGET_DIR:-target}/drgnx-view"
for f in binaries.json cargo-metadata.json; do
  if [ ! -s "$lists/$f" ]; then
    echo "nextest-run.sh: no $lists/$f: the build step and the listing of its programs run before this step" >&2
    exit 1
  fi
done
# no fixed thread count: nextest runs as many tests at once as the job's container has CPUs. No `--workspace`: the list
# names the packages, and nextest refuses the two together
exec cargo nextest run \
  --binaries-metadata "$lists/binaries.json" --cargo-metadata "$lists/cargo-metadata.json" \
  --profile ci --no-fail-fast --retries 0 "$@"
