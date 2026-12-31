#!/usr/bin/env bash
# Signs the list of extensions with one of our two keys (docs/develop/packs.md, "The signed list"). The user runs it in a
# terminal: ssh-keygen asks there for the password of the key, and nothing else reads it.
#   bash etc/extensions-sign.sh KEY [LIST]
# KEY   the file of the private key.
# LIST  the list to sign (etc/extensions-list/list.toml without one). keys.pub in its folder names the two keys.
set -euo pipefail

fail() {
  echo "extensions-sign: $*" >&2
  exit 1
}

here=$(cd "$(dirname "$0")" && pwd)
key=${1:?usage: extensions-sign.sh KEY [LIST]}
list=${2:-$here/extensions-list/list.toml}
keys=$(dirname "$list")/keys.pub
[ -f "$list" ] || fail "no list: $list"
[ -f "$keys" ] || fail "no public keys: $keys"
rm -f "$list.sig"
# Every table is one of the forms below, so that nothing is signed that is not shown here as it is read.
awk '
  /"""/ || /\047\047\047/ { exit 1 }
  /^[[:space:]]*\[/ { if ($0 !~ /^\[\[(extension|other|extension\.ready\.[a-z0-9-]+)\]\]$/) exit 1; table = 1; next }
  !table && !/^(schema|number|date) = / && !/^[[:space:]]*(#|$)/ { exit 1 }
' "$list" || fail "$list holds a line that this script does not know: it is not signed"
# A row of ours counts as ours, so it names our repository of that extension and no other (skald/src/list.rs,
# OUR_REPOSITORIES). Only the plain form of a line is read: nothing can name a repository in another spelling.
rows=$(awk -v home=https://github.com/black-dragon-foundation/drgnx-ext- '
  function no(why) { said[why] = 1 }
  function end() { if (row && !(ids == 1 && addresses == 1 && address == "address = \"" home id "\"")) no("row " row " " id); row = 0 }
  /^\[\[extension\]\]$/ { end(); row = ++n; id = address = ""; ids = addresses = ready = 0; next }
  /^\[\[extension\.ready\./ { if (!row) no("line " NR); ready = 1; next }
  /^\[/ { end(); next }
  !row || /^[[:space:]]*(#|$)/ { next }
  ready && /^address = / { if ($0 != "address = \"" home id "\"") no("row " row " " id); next }
  ready && /^(grammar|commit|sha256) = / { next }
  ready { no("line " NR); next }
  /^id = "[a-z0-9_-]+"$/ { ids++; id = substr($0, 7, length($0) - 7); next }
  /^address = / { addresses++; address = $0; next }
  /^(name|version|commit|folder|hash|size|endings|names|kinds|needs|uses|withdrawn) = / { next }
  { no("line " NR) }
  END { end(); for (why in said) print why }
' "$list" | LC_ALL=C sed 's/[^ -~]/?/g; s/^/  /')
[ -z "$rows" ] || fail "not signed: these rows of ours are not at $(printf 'our repository of the extension, or are not written as this script reads them:\n%s' "$rows")"
if grep -qxF '[[other]]' "$list"; then
  echo "extensions-sign: the list also announces these extensions of other people, which drgnx did not check:"
  # a character that is not plain ASCII shows as ?, so that none can hide or turn a line
  awk '/^\[/ { on = ($0 == "[[other]]") } on && NF' "$list" | LC_ALL=C sed 's/[^ -~]/?/g; s/^/  /'
fi
ssh-keygen -q -Y sign -n drgnx-extensions -f "$key" "$list"
allowed=$(mktemp)
trap 'rm -f "$allowed"' EXIT
awk '{ print "drgnx", $1, $2 }' "$keys" >"$allowed"
if ! ssh-keygen -Y verify -f "$allowed" -I drgnx -n drgnx-extensions -s "$list.sig" <"$list"; then
  rm -f "$list.sig"
  fail "the key $key is not one of $keys"
fi
grep -E '^(number|date) = ' "$list"
echo "extensions-sign: $(grep -cxF '[[extension]]' "$list") extensions signed: $list.sig"
