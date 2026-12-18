#!/usr/bin/env bash
# The `nextest` stage's program (a stage program longer than one line is a script: docs/guide/job-packs.md, "Scripts").
# Two steps in one job, so that a recorder sees both: the build step makes a nextest archive (and keeps cargo's JSON
# messages), the run step runs the archive. Then `trace-tables.sh` says how a recorded process maps to a compile unit.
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
# the extract folder must exist: nextest canonicalizes it before it extracts
mkdir -p "$trace/x"

# the build step: cargo's messages (fresh units too) are the set of compile units
cargo nextest archive --workspace "${cargo_flags[@]}" \
  --cargo-message-format json-render-diagnostics \
  --archive-file "$trace/tests.tar.zst" > "$trace/cargo.jsonl"

# the run step: the archive's binaries run from the extract folder
rc=0
cargo nextest run --archive-file "$trace/tests.tar.zst" --workspace-remap "$PWD" \
  --extract-to "$trace/x" --extract-overwrite \
  --profile ci --no-fail-fast --retries 0 --test-threads 16 "$@" || rc=$?

# the stage's report (the preset's `[results]`) is written by nextest itself to target/nextest/ci/junit.xml: with
# `--workspace-remap` its target folder is the remapped one, not the extract folder (live run, 2026-12-18)

# the trace tables; one that cannot be made is a warning, and the recorder reports the stage as incomplete (the stage's
# own result is the run step's)
bash test/jobs/trace-tables.sh "$trace" || echo "warning: the trace tables are not complete" >&2
exit "$rc"
