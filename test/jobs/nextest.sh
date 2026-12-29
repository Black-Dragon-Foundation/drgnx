#!/usr/bin/env bash
# The `nextest` stage's program (a stage program longer than one line is a script: docs/guide/job-packs.md, "Scripts").
# Two steps in one job, so that a recorder sees both: the build step is cargo's own build of the test programs (it keeps
# cargo's JSON messages), the run step runs the programs from the target folder, where the build step wrote them (no
# archive and no extract folder: the programs are written once, not three times). Then `trace-tables.sh` says how a
# recorded process maps to a compile unit.
# Usage: bash test/jobs/nextest.sh GRAMMARS MODELS [CARGO FLAGS] -- [nextest args, the selected rows]
set -euo pipefail
grammars=${1:?usage: nextest.sh GRAMMARS MODELS [CARGO FLAGS] -- [ARGS]}
models=${2:?usage: nextest.sh GRAMMARS MODELS [CARGO FLAGS] -- [ARGS]}
shift 2
# the cargo flags (`--locked`, `--features X`) are the words before `--`
cargo_flags=()
while [ "$#" -gt 0 ] && [ "$1" != -- ]; do
  cargo_flags+=("$1")
  shift
done
[ "${1:-}" = -- ] && shift

# a job's own variable never starts with DRGNX_ (the runner refuses it): the test variables are exported here
eval "$(bash test/packs/hub-grammars.sh "$grammars" | grep "^export ")"
export DRGNX_TEST_ADAPTER=llvmpipe DRGNX_TEST_MODELS="$models"

target=${CARGO_TARGET_DIR:-target}
trace="$target/drgnx-trace"
# the tables of an older job are not this job's: a job whose tables cannot be made has none, and says so
rm -rf "$trace"
# the build step: cargo's messages (fresh units too) are the set of compile units; they are cargo's own, on stdout, so
# nothing of nextest is in the file
mkdir -p "$trace"
cargo test --no-run --workspace "${cargo_flags[@]}" \
  --message-format json-render-diagnostics > "$trace/cargo.jsonl"

# the run step: nextest's own build finds every unit fresh, and the programs run where cargo wrote them; no fixed thread
# count: nextest runs as many tests at once as the job's container has CPUs (the 2026-12-21 utilization audit, M4)
rc=0
cargo nextest run --workspace "${cargo_flags[@]}" \
  --profile ci --no-fail-fast --retries 0 "$@" || rc=$?

# the stage's report (the preset's `[results]`) is written by nextest itself to target/nextest/ci/junit.xml

# the trace tables; one that cannot be made is a warning, and the recorder reports the stage as incomplete (the stage's
# own result is the run step's)
bash test/jobs/trace-tables.sh "$trace" || echo "warning: the trace tables are not complete" >&2

# the size of the test programs, in the job's log and in `$trace/sizes.txt`: what the pool folder holds of them
if [ -s "$trace/exec-units.tsv" ]; then
  cut -f1 "$trace/exec-units.tsv" | xargs -r stat -c '%s %n' | sort -rn > "$trace/sizes.txt" || true
  total=0 n=0
  while read -r size _; do total=$((total + size)); n=$((n + 1)); done < "$trace/sizes.txt"
  echo "test programs: $n files, $((total / 1048576)) MiB; the largest:" >&2
  head -n 10 "$trace/sizes.txt" >&2 || true
fi
exit "$rc"
