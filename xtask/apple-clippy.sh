#!/usr/bin/env bash
# The macOS code, type-checked and linted from Linux (the job pack's `clippy-macos` stage): clippy for each Apple target
# over the crates that hold macOS code, with every feature. Nothing is linked and nothing runs.
# Usage: apple-clippy.sh JOBS   (from the repository root)
#
# Some build scripts compile C for the target (ring, the TLS of bifrost's client), even for a type-check. There is no
# Apple toolchain on Linux, so zig's C compiler builds it (zig is in the CI image and mise.toml), against the macOS
# headers that zig carries. A small wrapper drops what cc-rs passes for Apple's clang and zig does not know.
set -eu
jobs=${1:?usage: apple-clippy.sh JOBS}
dir=${CARGO_TARGET_DIR:-target}/apple-cc
mkdir -p "$dir"
dir=$(cd "$dir" && pwd)

rc=0
for arch in aarch64 x86_64; do
  triple=$arch-apple-darwin
  tv=${triple//-/_}
  zcc=$dir/zig-cc-$arch
  printf '%s\n' '#!/usr/bin/env bash' 'a=()' 'skip=' \
    'for x in "$@"; do' \
    '  if [ -n "$skip" ]; then skip=; continue; fi' \
    '  case $x in -arch) skip=1 ;; --target=*|-mmacosx-version-min=*|-gfull) ;; *) a+=("$x") ;; esac' \
    'done' \
    "exec zig cc -target $arch-macos \"\${a[@]}\"" > "$zcc.new"
  printf '%s\n' '#!/bin/sh' 'exec zig ar "$@"' > "$zcc-ar.new"
  chmod 755 "$zcc.new" "$zcc-ar.new"
  mv -f "$zcc.new" "$zcc"
  mv -f "$zcc-ar.new" "$zcc-ar"
  export "CC_$tv=$zcc" "AR_$tv=$zcc-ar"
  echo "== $triple"
  cargo clippy --locked --keep-going --target "$triple" -p jord -p sleipnir -p leidangr -p ratatoskr -p draugr -p eitri -p saman -p forseti --all-targets --all-features -j "$jobs" -- -D warnings || rc=1
done
exit "$rc"
