#!/usr/bin/env bash
# The hub's own agent tools from their pins (docs/develop/agent-tools.md). Each mode checks every download against its
# pin and fails, leaving nothing, on a wrong one.
#   fetch.sh codex-acp OUT       Node (node.toml) in OUT/node; codex-acp and its locked packages in OUT/codex-acp
#   fetch.sh dsh-src OUT         Node in OUT/node; DeepSeek Harness at dsh/pin.toml's commit (its tree checked) in
#                                OUT/src; the pinned pnpm in OUT/pnpm; the packages of its lockfile in OUT/store
#   fetch.sh dsh-build SRC OUT   (no network) DeepSeek Harness built from a dsh-src tree SRC: Node and the built tree
#                                in OUT
set -eu
here=$(cd "$(dirname "$0")" && pwd)
mode=${1:?usage: fetch.sh codex-acp|dsh-src OUT, or dsh-build SRC OUT}

# toml FILE SECTION KEY: a string value of FILE (SECTION "" is the top level)
toml() {
  awk -v s="[$2]" -v k="$3" 'BEGIN {on = (s == "[]")} $0 == s {on = 1; next} /^\[/ {on = 0} on && $1 == k {gsub(/"/, "", $3); print $3; exit}' "$1"
}
sha256_of() { if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1" | cut -d' ' -f1; else shasum -a 256 "$1" | cut -d' ' -f1; fi; }
get() { curl -fsSL --connect-timeout 30 --max-time 900 --retry 3 -o "$1" "$2"; }
fail() { echo "fetch.sh: $*" >&2; exit 1; }

case "$(uname -s)-$(uname -m)" in
  Linux-x86_64) platform=linux-x64 ;;
  Linux-aarch64 | Linux-arm64) platform=linux-arm64 ;;
  Darwin-arm64) platform=darwin-arm64 ;;
  Darwin-x86_64) platform=darwin-x64 ;;
  *) fail "no pinned Node for $(uname -s) $(uname -m)" ;;
esac

# fetch_node OUT: the pinned Node for this platform in OUT/node
fetch_node() {
  local version file sha
  version=$(toml "$here/node.toml" "" version)
  file=$(toml "$here/node.toml" "$platform" file)
  sha=$(toml "$here/node.toml" "$platform" sha256)
  [ -n "$version" ] && [ -n "$file" ] && [ -n "$sha" ] || fail "node.toml has no $platform entry"
  get "$1/$file" "https://nodejs.org/dist/v$version/$file"
  [ "$(sha256_of "$1/$file")" = "$sha" ] || { rm -f "$1/$file"; fail "$file is not the pinned file"; }
  mkdir -p "$1/node"
  tar -xJf "$1/$file" -C "$1/node" --strip-components=1
  rm "$1/$file"
}

case "$mode" in
  codex-acp)
    out=${2:?OUT}
    fetch_node "$out"
    mkdir -p "$out/codex-acp"
    cp "$here/codex-acp/package.json" "$here/codex-acp/package-lock.json" "$out/codex-acp/"
    # `npm ci` installs exactly the lockfile, each package checked against its integrity; no install script runs
    PATH="$out/node/bin:$PATH" npm ci --prefix "$out/codex-acp" --ignore-scripts --no-audit --no-fund
    ;;
  dsh-src)
    out=${2:?OUT}
    pin=$here/dsh/pin.toml
    repo=$(toml "$pin" "" repo)
    commit=$(toml "$pin" "" commit)
    tree=$(toml "$pin" "" tree)
    pnpm=$(toml "$pin" pnpm version)
    integrity=$(toml "$pin" pnpm integrity)
    fetch_node "$out"
    git init -q "$out/src"
    git -C "$out/src" fetch -q --depth 1 "$repo" "$commit"
    git -C "$out/src" checkout -q FETCH_HEAD
    [ "$(git -C "$out/src" rev-parse 'HEAD^{tree}')" = "$tree" ] || fail "$commit has not the pinned tree"
    rm -r "$out/src/.git"
    get "$out/pnpm.tgz" "https://registry.npmjs.org/pnpm/-/pnpm-$pnpm.tgz"
    [ "sha512-$(openssl dgst -sha512 -binary "$out/pnpm.tgz" | openssl base64 -A)" = "$integrity" ] ||
      { rm -f "$out/pnpm.tgz"; fail "pnpm $pnpm is not the pinned package"; }
    mkdir -p "$out/pnpm"
    tar -xzf "$out/pnpm.tgz" -C "$out/pnpm" --strip-components=1
    rm "$out/pnpm.tgz"
    # every package of the lockfile, checked against its integrity, into the store the build installs from offline
    (cd "$out/src" && PATH="$out/node/bin:$PATH" node "$out/pnpm/bin/pnpm.cjs" fetch --frozen-lockfile --store-dir "$out/store")
    ;;
  dsh-build)
    src=${2:?SRC}
    out=${3:?OUT}
    (cd "$src/src" &&
      PATH="$src/node/bin:$PATH" node "$src/pnpm/bin/pnpm.cjs" install --offline --frozen-lockfile --store-dir "$src/store" &&
      PATH="$src/node/bin:$PATH" node "$src/pnpm/bin/pnpm.cjs" run build:artifacts)
    cp -a "$src/node" "$src/src" "$out/"
    ;;
  *) fail "no mode $mode" ;;
esac
