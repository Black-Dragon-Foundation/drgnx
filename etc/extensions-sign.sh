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
