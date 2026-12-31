#!/usr/bin/env bash
# The runner bundle (sleipnir, drgnx-key, drgnx-njosn, drgnx-view, drgnx-px): static musl binaries, into target/bundle/<arch>/
# (docs/develop/sleipnir.md). Run from the repository root:  bash xtask/runner-bundle.sh [--arch x86_64|aarch64[,…]]
# [--arch=ARCH …] [--install [DIR]]  (DIR: the whole build for `drgnx update --from DIR`; target/install without one;
# every --arch listed is in it, and the hub and the editor are built once, for this machine; --no-editor leaves the editor
# out: a hub-only build). --arch may repeat; none: this machine's own architecture.
# [--check]  (clippy -D warnings on the same packages and targets, no build: the check script's `ship` stage)
# Needs the Rust target <arch>-unknown-linux-musl (rustup target add …); another architecture links with rust-lld.
set -euo pipefail
manifest=Cargo.toml
target=target
arches=
install=
check=
editor=1
while (($#)); do
  case $1 in
    --check) check=1 ;;
    --no-editor) editor= ;;
    --arch) arches+=,${2:?--arch needs x86_64 or aarch64 (a comma list is allowed)}; shift ;;
    --arch=*) arches+=,${1#--arch=} ;;
    --install)
      install=$target/install
      case ${2:-} in "" | --*) ;; *) install=$2; shift ;; esac ;;
    *) echo "runner-bundle: unknown option: $1" >&2; exit 2 ;;
  esac
  shift
done

# one architecture's bundle (or, with --check, its lint); sets $dir to where the bundle is
bundle_one() {
  local arch=$1 triple l tv cc_var zcc ph b n
  case $arch in x86_64 | aarch64) ;; arm64) arch=aarch64 ;; *) echo "runner-bundle: no bundle for $arch" >&2; exit 2 ;; esac
  triple=$arch-unknown-linux-musl
  if [ "$arch" != "$(uname -m)" ]; then
    if [ "$arch" = aarch64 ]; then l=AARCH64; else l=X86_64; fi
    export "CARGO_TARGET_${l}_UNKNOWN_LINUX_MUSL_LINKER=rust-lld"
  fi
  # ring (the TLS of bifrost's client, which sleipnir downloads with) compiles C for the musl target. With no musl C
  # compiler named or installed, zig's builds it (zig is in the CI image and mise.toml): a small wrapper, because cc-rs
  # passes clang a `--target=<rust triple>` that zig does not know.
  tv=${triple//-/_}
  cc_var=CC_$tv
  if [ -z "${!cc_var:-}" ] && ! command -v "$arch-linux-musl-gcc" >/dev/null && command -v zig >/dev/null; then
    mkdir -p "$target"
    zcc=$(cd "$target" && pwd)/zig-cc-$arch
    printf '%s\n' '#!/usr/bin/env bash' 'a=()' \
      'for x in "$@"; do case $x in --target=*) ;; *) a+=("$x") ;; esac; done' \
      "exec zig cc -target $arch-linux-musl \"\${a[@]}\"" > "$zcc.new"
    printf '%s\n' '#!/bin/sh' 'exec zig ar "$@"' > "$zcc-ar.new"
    chmod 755 "$zcc.new" "$zcc-ar.new" && mv -f "$zcc.new" "$zcc" && mv -f "$zcc-ar.new" "$zcc-ar"
    export "$cc_var=$zcc" "AR_$tv=$zcc-ar"
  fi
  if [ -n "$check" ]; then
    # --check: the same packages, targets and flags as the build below, type-checked and linted instead of built (the
    # check script's `ship` stage). The shipped packages build alone, so they get their own feature set; a path that only
    # compiles in it is seen here and nowhere in the workspace build.
    CARGO_TARGET_DIR=$target/bundle-build cargo clippy --locked --keep-going --target "$triple" --manifest-path "$manifest" \
      -p sleipnir -p ferja --bins -- -D warnings
    if [ "$arch" = "$(uname -m)" ]; then
      cargo clippy --locked --keep-going --manifest-path "$manifest" -p ratatoskr --bin drgnx -- -D warnings
      cargo clippy --locked --keep-going --manifest-path "$manifest" -p drgnx --bin drgnx-editor -- -D warnings
    fi
    echo "runner-bundle: $arch checked"
    return
  fi
  CARGO_TARGET_DIR=$target/bundle-build cargo build --release --locked --target "$triple" --manifest-path "$manifest" \
    -p sleipnir -p ferja --bins
  dir=$target/bundle/$arch
  mkdir -p "$dir"
  for b in sleipnir drgnx-key drgnx-njosn drgnx-view drgnx-px; do
    n=$b; [ "$b" != drgnx-px ] || n=drgnx-px-$arch-linux-musl   # the name the hub looks for (image::binary_for)
    cp "$target/bundle-build/$triple/release/$b" "$dir/$n.new" && chmod 755 "$dir/$n.new" && mv -f "$dir/$n.new" "$dir/$n"
    # static: an ELF file with no program interpreter (PT_INTERP); readelf is in binutils, which gcc brings in
    if ! ph=$(readelf -lW "$dir/$n" 2>/dev/null) || printf '%s\n' "$ph" | grep -q 'INTERP'; then
      echo "runner-bundle: $dir/$n is not a static binary" >&2; exit 1
    fi
  done
  echo "runner-bundle: $arch in $dir"
}

arches=${arches#,}
arches=${arches:-$(uname -m)}
built=()
for a in ${arches//,/ }; do
  bundle_one "$a"
  [ -n "$check" ] || built+=("${a/arm64/aarch64}")
done
[ -z "$check" ] || exit 0

# --install: the build `drgnx update --from target/install` takes: bin/drgnx, the editor (bin/drgnx-editor and its icons in
# share/, unless --no-editor), bundle/<arch>/ and manifest.json,
# the manifest written by the binary itself (`drgnx version --manifest`: its commit, build id, protocols, schemas
# and the sha256 of every file)
if [ -n "$install" ]; then
  cargo build --release --locked --manifest-path "$manifest" -p ratatoskr --bin drgnx
  if [ -n "$editor" ]; then
    # a call of its own, so that the hub keeps its own feature set. The editor reads its commit from the manifest beside its
    # bin/ (app's `install::own_commit`), so a new commit recompiles nothing here either.
    SECONDS=0
    cargo build --release --locked --manifest-path "$manifest" -p drgnx --bin drgnx-editor
    editor_s=$SECONDS
  fi
  rm -rf "${install:?}"
  mkdir -p "$install/bin" "$install/bundle"
  # the commit and the build id are written into the copy, never compiled in (`drgnx version --stamp`): a new commit
  # then recompiles nothing, and a release folder from an older commit stays valid. The file in $target is not changed. The
  # stamp comes before the manifest's sha256s (and before any signing step), so a signature covers it. The command refuses
  # unless the file holds its marker exactly once; that fails this script.
  commit=${DRGNX_BUILD_COMMIT:-$(git rev-parse HEAD 2>/dev/null || echo unknown)}
  # absolute paths: the command takes no other
  here=$PWD
  case $install in /*) out_dir=$install ;; *) out_dir=$here/$install ;; esac
  "$here/$target/release/drgnx" version --stamp "$here/$target/release/drgnx" --out "$out_dir/bin/drgnx" \
    --commit "$commit" --build-id "$(date +%s)" --checkout "${DRGNX_CHECKOUT:-}"
  for a in "${built[@]}"; do cp -R "$target/bundle/$a" "$install/bundle/$a"; done
  # A release has no language in its binary: until the list of extensions is public, the texts of every folder of packs/
  # come with the download (docs/develop/packs.md, "Where the languages come from"). The signed list goes beside them
  # when the build has one (DRGNX_LIST: its folder).
  mkdir -p "$install/share/extensions/adopt"
  for dir in packs/*/; do
    id=$(basename "$dir")
    cp -R "packs/$id" "$install/share/extensions/adopt/$id"
  done
  # no program of the release holds a text of a language: the longest line of a manifest and of two queries, each of
  # another language, is searched for in each program. An empty line would be found everywhere and stops the build too
  for text in packs/rust/pack.toml packs/python/queries/highlights.scm packs/typescript/queries/tags.scm; do
    marker=$(awk 'length > length(m) { m = $0 } END { print m }' "$text")
    for p in "$out_dir/bin/drgnx" ${editor:+"$target/release/drgnx-editor"}; do
      if grep -qaF -- "$marker" "$p"; then
        echo "runner-bundle: $p holds the text of a language ($text)" >&2; exit 1
      fi
    done
  done
  # (the editor's --self-check below refuses a list that is not signed by our keys or does not name these texts)
  list=${DRGNX_LIST:-etc/extensions-list}
  if [ -f "$list/list.toml" ]; then
    cp "$list/list.toml" "$list/list.toml.sig" "$install/share/extensions/"
  fi
  # the parser of each language of c78 whose pin moved, from the artifact hub-grammars (PARSERS_DIR)
  bash etc/extensions-carried.sh "$install/share/extensions/parsers" "$list"
  if [ -n "$editor" ]; then
    cp "$target/release/drgnx-editor" "$install/bin/drgnx-editor"
    chmod 755 "$install/bin/drgnx-editor"
    mkdir -p "$install/share/icons"
    cp -R etc/images/icon/hicolor "$install/share/icons/hicolor"
    # what the update asks of it (headless): a build whose editor fails here would be rolled back there
    "$out_dir/bin/drgnx-editor" --self-check
    # the libraries of the system that it needs, for the log: a new one here is a new need of every machine
    readelf -dW "$install/bin/drgnx-editor" | sed -n 's/.*(NEEDED).*\[\(.*\)\]/runner-bundle: the editor needs \1/p'
    echo "runner-bundle: the editor added $editor_s s and $(du -skc "$install/bin/drgnx-editor" "$install/share" | tail -n 1 | cut -f 1) KiB (the whole build: $(du -sk "$install" | cut -f 1) KiB)"
  fi
  "$install/bin/drgnx" version --manifest "$install"
  echo "runner-bundle: the build to install is in $install"
fi
