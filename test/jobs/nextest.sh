#!/usr/bin/env bash
# The `nextest` stage's program (a stage program longer than one line is a script: docs/guide/job-packs.md, "Scripts").
# Two steps in one job, so that a recorder sees both: the build step makes a nextest archive (and keeps cargo's JSON
# messages), the run step runs the archive. Then three tables say how a recorded process maps to a compile unit.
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
mkdir -p "$trace"

# the build step: cargo's messages (fresh units too) are the set of compile units
cargo nextest archive --workspace "${cargo_flags[@]}" \
  --cargo-message-format json-render-diagnostics \
  --archive-file "$trace/tests.tar.zst" > "$trace/cargo.jsonl"

# the run step: the archive's binaries run from the extract folder
rc=0
cargo nextest run --archive-file "$trace/tests.tar.zst" --workspace-remap "$PWD" \
  --extract-to "$trace/x" --extract-overwrite \
  --profile ci --no-fail-fast --retries 0 --test-threads 16 "$@" || rc=$?

# the stage's report is read from the target folder (the preset's `[results]`)
junit=$(find "$trace/x" -path '*/nextest/ci/junit.xml' -print -quit 2>/dev/null || true)
if [ -n "$junit" ]; then
  mkdir -p "$target/nextest/ci"
  cp "$junit" "$target/nextest/ci/junit.xml"
fi

# the three tables of the cargo preset's `[trace]`; a table that cannot be made is a warning, and the recorder reports
# the stage as incomplete (the stage's own result is the run step's)
meta=$(mktemp)
if cargo metadata --locked --format-version 1 > "$meta" 2>/dev/null; then
  names='(.packages | map({key: .id, value: .name}) | from_entries)'
  dirs='(.workspace_root as $w | .packages | map({key: .id, value: (.manifest_path | sub("/Cargo.toml$"; "") | ltrimstr($w + "/"))}) | from_entries)'
  # EXE<TAB>UNIT: a test binary and the package it belongs to
  jq -r --slurpfile m "$meta" '
    ($m[0] | '"$names"') as $n
    | select(.reason == "compiler-artifact" and .executable != null and .profile.test == true)
    | "\(.executable)\t\($n[.package_id])"' "$trace/cargo.jsonl" | sort -u > "$trace/exec-units.tsv" || echo "warning: no exec-units table" >&2
  # HASH<TAB>PACKAGE_DIR<TAB>DEPFILE or -<TAB>BUILD_OUTPUT or -
  jq -r --slurpfile m "$meta" '
    ($m[0] | '"$dirs"') as $d
    | if .reason == "compiler-artifact" then
        (.filenames[0] // empty) as $f
        | ($f | capture("-(?<h>[0-9a-f]{16})(\\.[a-z]+)?$").h) as $h
        | "\($h)\t\($d[.package_id] // "-")\t\($f | sub("\\.[a-z]+$"; "") + ".d")\t-"
      elif .reason == "build-script-executed" then
        (.out_dir | capture("-(?<h>[0-9a-f]{16})/out$").h) as $h
        | "\($h)\t\($d[.package_id] // "-")\t-\t\(.out_dir | sub("/out$"; "/output"))"
      else empty end' "$trace/cargo.jsonl" | sort -u > "$trace/compile-units.tsv" || echo "warning: no compile-units table" >&2
  # UNIT<TAB>COMPILE_HASH: every compile unit of a package in the unit's dependency closure (wider is safe)
  jq -c 'select(.reason == "compiler-artifact" or .reason == "build-script-executed")
    | {id: .package_id, h: ((.filenames[0] // .out_dir) | capture("-(?<h>[0-9a-f]{16})(/out|\\.[a-z]+)?$").h)}' \
    "$trace/cargo.jsonl" | jq -rs --slurpfile m "$meta" '
    ($m[0] | '"$names"') as $n
    | ($m[0].resolve.nodes | map({key: .id, value: [.deps[].pkg]}) | from_entries) as $g
    | ($m[0].workspace_members) as $ws
    | def reach($s): ([$s] | until(. as $a | ([$a[] | ($g[.] // [])[]] + $a | unique) == $a; ([.[] | ($g[.] // [])[]] + .) | unique));
      . as $units
    | $ws[] | . as $w | reach($w) as $r
    | $units[] | select(.id as $i | $r | index($i)) | "\($n[$w])\t\(.h)"' | sort -u > "$trace/unit-edges.tsv" || echo "warning: no unit-edges table" >&2
else
  echo "warning: no cargo metadata: the trace tables are not made" >&2
fi
rm -f "$meta"
exit "$rc"
