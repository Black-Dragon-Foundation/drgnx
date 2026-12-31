#!/usr/bin/env bash
# Builds each parser that a folder of packs/ builds itself, two times in two folders, and keeps those whose two builds
# are the same bytes (docs/develop/packs.md, "The signed list"). Run by the stage `ready-parsers`, never on a user's
# machine.
#   bash etc/extensions-ready.sh OUT SOURCES JOBS
# OUT      OUT/ready-parsers.tar.zst: grammars/NAME/COMMIT/libtree-sitter-NAME.so and report.txt.
# SOURCES  SOURCES/NAME/COMMIT holds each grammar's source at its pinned commit: no network is used.
set -euo pipefail
out=${1:?OUT}
sources=${2:?SOURCES}
jobs=${3:?JOBS}
cargo build --locked -j "$jobs" -p ratatoskr
# the runners give an absolute target folder
bin=$(cd "${CARGO_TARGET_DIR:-target}" && pwd)/debug/drgnx
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
names=()
for folder in packs/*/; do
  folder=${folder%/}
  names+=("${folder##*/}")
done
for run in first second; do
  "$bin" packs sync --builtin "$work/$run" --packs packs --sources "$sources" "${names[@]}"
done
libraries() { (cd "$work/$1/grammars" && find . -type f -name '*.so' -printf '%P\n' | LC_ALL=C sort); }
[ "$(libraries first)" = "$(libraries second)" ] || { echo "the two builds made other files" >&2; exit 1; }
mkdir -p "$work/kept/grammars" "$out"
report=$work/kept/report.txt
same=0 differs=0
while read -r lib; do
  if cmp -s "$work/first/grammars/$lib" "$work/second/grammars/$lib"; then
    same=$((same + 1))
    mkdir -p "$work/kept/grammars/${lib%/*}"
    cp "$work/first/grammars/$lib" "$work/kept/grammars/$lib"
    sum=$(sha256sum <"$work/first/grammars/$lib")
    echo "same ${sum%% *} $lib" >>"$report"
  else
    differs=$((differs + 1))
    echo "DIFFERS $lib" >>"$report"
  fi
done < <(libraries first)
# the newest C library that any of them asks of a user's machine
glibc=$(find "$work/kept/grammars" -name '*.so' -exec readelf -W --version-info {} + | grep -o 'GLIBC_[0-9.]*' | LC_ALL=C sort -uV | tail -n 1 || true)
echo "same $same, differs $differs, newest ${glibc:-none}" | tee -a "$report"
grep '^DIFFERS' "$report" || true
[ "$same" -gt 0 ] || { echo "no parser is the same in both builds" >&2; exit 1; }
tar --zstd -cf "$out/ready-parsers.tar.zst" -C "$work/kept" grammars report.txt
