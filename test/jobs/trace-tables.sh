#!/usr/bin/env bash
# The trace tables of a cargo build (the cargo preset's `[trace]`): how a recorded process maps to a compile unit.
# Usage: bash test/jobs/trace-tables.sh TRACE_DIR     (cwd: the workspace root; TRACE_DIR/cargo.jsonl holds cargo's
# `--message-format json` messages of the build step, fresh units too)
# Writes into TRACE_DIR:
#   exec-units.tsv     EXE<TAB>UNIT                     a test binary and the package it belongs to
#   compile-units.tsv  HASH<TAB>PACKAGE_DIR<TAB>DEPFILE|-<TAB>BUILD_OUTPUT|-
#                      HASH is the hash in the unit's file names (`-C extra-filename`); a build script's compile and its
#                      run are one row, keyed by the compile's hash (the hash of the running program's path)
#   unit-edges.tsv     UNIT<TAB>COMPILE_HASH            every compile unit of a package in the unit's closure (wider is safe)
#   outputs.tsv        PATH                             every file that the build step names as an artifact (fresh or built)
# A table that cannot be made is a warning on stderr and a non-zero exit; the recorder then reports the stage as
# incomplete.
set -euo pipefail
trace=${1:?usage: trace-tables.sh TRACE_DIR}
msgs="$trace/cargo.jsonl"
meta=$(mktemp)
trap 'rm -f "$meta"' EXIT
if ! cargo metadata --locked --format-version 1 > "$meta" 2>/dev/null; then
  echo "warning: no cargo metadata: the trace tables are not made" >&2
  exit 1
fi
rc=0

# the unit hash of a compiler-artifact message
hash='def uh: if (.target.kind | index("custom-build"))
        then (.filenames[0] | capture("/build/[^/]+-(?<h>[0-9a-f]{16})/").h)
        else (.filenames[0] | capture("-(?<h>[0-9a-f]{16})(\\.[a-z]+)?$").h) end;'
names='(.packages | map({key: .id, value: .name}) | from_entries)'
dirs='(.workspace_root as $w | .packages | map({key: .id, value: (.manifest_path | sub("/Cargo.toml$"; "") | if . == $w then "." elif startswith($w + "/") then ltrimstr($w + "/") else . end)}) | from_entries)'

# EXE<TAB>UNIT
jq -r --slurpfile m "$meta" '
  ($m[0] | '"$names"') as $n
  | select(.reason == "compiler-artifact" and .executable != null and .profile.test == true)
  | "\(.executable)\t\($n[.package_id])"' "$msgs" | sort -u > "$trace/exec-units.tsv" || { echo "warning: no exec-units table" >&2; rc=1; }

# HASH<TAB>PACKAGE_DIR<TAB>DIR<TAB>BUILD_OUTPUT|-  (DIR: the folder of the unit's files, where its `.d` is)
jq -rs --slurpfile m "$meta" "$hash"'
  ($m[0] | '"$dirs"') as $d
  | ([.[] | select(.reason == "build-script-executed")]
     | map({key: .package_id, value: (.out_dir | sub("/out$"; "/output"))}) | from_entries) as $run
  | .[] | select(.reason == "compiler-artifact" and (.filenames[0] // null) != null)
  | "\(uh)\t\($d[.package_id] // "-")\t\(.filenames[0] | sub("/[^/]*$"; ""))\t\(if (.target.kind | index("custom-build")) then ($run[.package_id] // "-") else "-" end)"' \
  "$msgs" | sort -u > "$trace/compile-dirs.tsv" || { echo "warning: no compile-units table" >&2; rc=1; }
# the unit's `.d` is the one `*-HASH.d` in that folder (the exact hash, never a glob over other units)
: > "$trace/compile-units.tsv"
while IFS=$'\t' read -r h pkg dir out; do
  dep=$(find "$dir" -maxdepth 1 -name "*-$h.d" 2>/dev/null | sort | head -n 1 || true)
  printf '%s\t%s\t%s\t%s\n' "$h" "$pkg" "${dep:--}" "$out" >> "$trace/compile-units.tsv"
done < "$trace/compile-dirs.tsv"
rm -f "$trace/compile-dirs.tsv"

# UNIT<TAB>COMPILE_HASH
jq -c "$hash"'select(.reason == "compiler-artifact" and (.filenames[0] // null) != null) | {id: .package_id, h: uh}' "$msgs" \
  | jq -rs --slurpfile m "$meta" '
    ($m[0] | '"$names"') as $n
    | ($m[0].resolve.nodes | map({key: .id, value: [.deps[].pkg]}) | from_entries) as $g
    | ($m[0].workspace_members) as $ws
    | def reach($s): ([$s] | until(. as $a | ([$a[] | ($g[.] // [])[]] + $a | unique) == $a; ([.[] | ($g[.] // [])[]] + .) | unique));
      . as $units
    | $ws[] | . as $w | reach($w) as $r
    | $units[] | select(.id as $i | $r | index($i)) | "\($n[$w])\t\(.h)"' | sort -u > "$trace/unit-edges.tsv" || { echo "warning: no unit-edges table" >&2; rc=1; }

# PATH: the artifacts that the build step names
jq -r 'select(.reason == "compiler-artifact") | (.filenames[]?, .executable?) | select(. != null)' "$msgs" \
  | sort -u > "$trace/outputs.tsv" || { echo "warning: no outputs table" >&2; rc=1; }
exit "$rc"
