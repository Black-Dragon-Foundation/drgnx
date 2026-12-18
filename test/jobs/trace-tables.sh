#!/usr/bin/env bash
# The trace tables of a cargo build (the cargo preset's `[trace]`): how a recorded process maps to a compile unit.
# Usage: bash test/jobs/trace-tables.sh TRACE_DIR     (cwd: the workspace root; TRACE_DIR/cargo.jsonl holds cargo's
# `--message-format json` messages of the build step, fresh units too)
# Writes into TRACE_DIR:
#   exec-units.tsv     EXE<TAB>UNIT                     a test binary and the package it belongs to
#   compile-units.tsv  HASH<TAB>PACKAGE_DIR<TAB>DEPFILE|-<TAB>BUILD_OUTPUT|-
#                      HASH is the hash in the unit's file names (`-C extra-filename`); a build script's compile and its
#                      run are one row, keyed by the compile's hash (the hash of the running program's path)
#   compile-exes.tsv   EXE<TAB>HASH                      a build script's programs (the path cargo runs) and their compile's hash
#   unit-edges.tsv     UNIT<TAB>COMPILE_HASH            every compile unit of a package in the unit's closure (wider is safe)
#   output-units.tsv   PATH<TAB>COMPILE_HASH            each program that the build step made, and its compile unit
#   outputs.tsv        PATH                          every file that the build step names as an artifact (fresh or built)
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

# the unit hash of a compiler-artifact message: the hash that ends the name of one of its files (`libfoo-HASH.rlib`,
# `foo-HASH`), whatever folder layout this cargo uses (cargo 1.9x puts them under `build/PKG/HASH/out`); `hf` is that file
# A newer cargo names a build script `build/PKG/HASH/out/build_script_build`: the hash is then the folder's, and the folder
# is the unit's own.
hash='def named: [.filenames[]? | select(test("-[0-9a-f]{16}(\\.[a-z]+)?$"))][0];
      def foldered: [.filenames[]? | select(test("/[0-9a-f]{16}/out/[^/]+$"))][0];
      def hf: named // foldered;
      def uh: (named | if . == null then null else capture("-(?<h>[0-9a-f]{16})(\\.[a-z]+)?$").h end)
              // (foldered | capture("/(?<h>[0-9a-f]{16})/out/[^/]+$").h);'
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
     | map({key: .package_id, value: .out_dir}) | from_entries) as $run
  | .[] | select(.reason == "compiler-artifact" and hf != null)
  | "\(uh)\t\($d[.package_id] // "-")\t\(hf | sub("/[^/]*$"; ""))\t\(if (.target.kind | index("custom-build")) then ($run[.package_id] // "-") else "-" end)"' \
  "$msgs" | sort -u > "$trace/compile-dirs.tsv" || { echo "warning: no compile-units table" >&2; rc=1; }
# the unit's `.d` is the one `*-HASH.d` in that folder (the exact hash, never a glob over other units)
: > "$trace/compile-units.tsv"
while IFS=$'\t' read -r h pkg dir out; do
  case "$dir" in
    */"$h"/out) dep=$(find "$dir" -maxdepth 1 -name '*.d' 2>/dev/null | sort | head -n 1 || true) ;;  # the unit's own folder
    *) dep=$(find "$dir" -maxdepth 1 -name "*-$h.d" 2>/dev/null | sort | head -n 1 || true) ;;
  esac
  # the file with the build script's printed lines is `output`, beside the run's `out` folder (or inside the run's folder)
  if [ "$out" != "-" ]; then
    base=${out%/out}
    file=$(find "$base" -maxdepth 2 -name output -type f 2>/dev/null | sort | head -n 1 || true)
    # a newer cargo keeps the printed lines in `run/stdout` of the run's folder
    [ -n "$file" ] || { [ -f "$base/run/stdout" ] && file="$base/run/stdout"; }
    if [ -z "$file" ]; then
      echo "warning: no build output file under $base: $(find "$base" -maxdepth 2 2>&1 | tr '\n' ' ')" >&2
      rc=1
    fi
    out=${file:--}
  fi
  printf '%s\t%s\t%s\t%s\n' "$h" "$pkg" "${dep:--}" "$out" >> "$trace/compile-units.tsv"
done < "$trace/compile-dirs.tsv"
rm -f "$trace/compile-dirs.tsv"

# UNIT<TAB>COMPILE_HASH
jq -c "$hash"'select(.reason == "compiler-artifact" and hf != null) | {id: .package_id, h: uh}' "$msgs" \
  | jq -rs --slurpfile m "$meta" '
    ($m[0] | '"$names"') as $n
    | ($m[0].resolve.nodes | map({key: .id, value: [.deps[].pkg]}) | from_entries) as $g
    | ($m[0].workspace_members) as $ws
    | def reach($s): ([$s] | until(. as $a | ([$a[] | ($g[.] // [])[]] + $a | unique) == $a; ([.[] | ($g[.] // [])[]] + .) | unique));
      . as $units
    | $ws[] | . as $w | reach($w) as $r
    | $units[] | select(.id as $i | $r | index($i)) | "\($n[$w])\t\(.h)"' | sort -u > "$trace/unit-edges.tsv" || { echo "warning: no unit-edges table" >&2; rc=1; }

# EXE<TAB>COMPILE_HASH: the programs that run a build script (cargo runs the hardlink or the hashed file: both are named)
jq -r "$hash"'select(.reason == "compiler-artifact" and (.target.kind | index("custom-build")) and hf != null)
  | uh as $h | (.executable?, .filenames[]?) | select(. != null) | "\(.)\t\($h)"' "$msgs" \
  | sort -u > "$trace/compile-exes.tsv" || { echo "warning: no compile-exes table" >&2; rc=1; }

# PATH<TAB>HASH: each program that the build step made (a binary or a test binary, and its hard link) and its compile unit
jq -r "$hash"'select(.reason == "compiler-artifact" and hf != null and ((.target.kind | index("custom-build")) | not))
  | uh as $h | (.executable?, (.filenames[]? | select(test("/[^/]*$") and (test("\\.(rlib|rmeta|d|so|a|dylib)$") | not)))) | select(. != null) | "\(.)\t\($h)"' "$msgs" \
  | sort -u > "$trace/output-units.tsv" || { echo "warning: no output-units table" >&2; rc=1; }

# PATH: the artifacts that the build step names
jq -r 'select(.reason == "compiler-artifact") | (.filenames[]?, .executable?) | select(. != null)' "$msgs" \
  | sort -u > "$trace/outputs.tsv" || { echo "warning: no outputs table" >&2; rc=1; }
exit "$rc"
