#!/usr/bin/env bash
# Copies into OUT/NAME/COMMIT/ the parser of each language of the release c78 whose pin moved since (etc/parsers-c78
# against packs/), so that an update downloads nothing and keeps the colours (docs/develop/packs.md). It builds and
# loads nothing: the artifact hub-grammars built and loaded the parsers, and each one must have the sha256 that the
# ready row of the signed list names. Run by xtask/runner-bundle.sh, from the root of the tree.
#   bash etc/extensions-carried.sh OUT LIST      LIST: the folder of list.toml
# PARSERS_DIR set (the release build): the folder of hub-grammars; a parser or a row that is missing, or other bytes,
# stops. Unset (a hand build, the fleet bundle): the languages with no parser are named and the build goes on.
set -euo pipefail
out=${1:?OUT}
list=${2:?LIST}
if [ "$(uname -m)" = x86_64 ]; then platform=linux-x64; else platform=linux-$(uname -m); fi

# the sha256 of each ready row of grammar $1 for this computer
ready() {
  [ -f "$list/list.toml" ] || return 0
  awk -v part="[[extension.ready.$platform]]" -v grammar="grammar = \"$1\"" '
    /^\[/ { in_part = ($0 == part); hit = 0; next }
    in_part && $0 == grammar { hit = 1 }
    hit && /^sha256 = "/ { split($0, a, "\""); print a[2] }
  ' "$list/list.toml"
}

fail() {
  echo "extensions-carried: $*" >&2
  exit 1
}

without=()
while read -r name old; do
  [[ -n $name && $name != \#* ]] || continue
  # the pin did not move: the parser of the older install is still the right one
  [ -z "$(grep -lxF "commit = \"$old\"" packs/*/pack.toml)" ] || continue
  commit=$(awk -v line="name = \"$name\"" '
    FNR == 1 { found = 0 }
    $0 == line { found = 1; next }
    found && /^commit = "/ { split($0, a, "\""); print a[2]; exit }
  ' packs/*/pack.toml)
  # no pack has this grammar now
  [ -n "$commit" ] || continue
  if [ -z "${PARSERS_DIR:-}" ]; then
    without+=("$name")
    continue
  fi
  want=$(ready "$name")
  [ -n "$want" ] || fail "the signed list in $list has no ready parser of $name for $platform"
  lib=libtree-sitter-$name.so
  found=
  for file in "$PARSERS_DIR"/*/grammars/"$name/$commit/$lib"; do
    [ -f "$file" ] || continue
    sum=$(sha256sum <"$file")
    if grep -qxF "${sum%% *}" <<<"$want"; then found=$file; fi
  done
  [ -n "$found" ] || fail "$PARSERS_DIR has no parser of $name at $commit with the sha256 of the signed list"
  mkdir -p "$out/$name/$commit"
  cp "$found" "$out/$name/$commit/$lib"
  chmod u+w "$out/$name/$commit/$lib"
  echo "extensions-carried: $name $commit"
done <etc/parsers-c78
[ ${#without[@]} = 0 ] || echo "extensions-carried: this build carries no parser for: ${without[*]}"
