#!/usr/bin/env bash
# Proof of etc/extensions-repos.sh with made folders and a throwaway key: `extensions-repos.sh ROOT` (the
# repository); the test in job.rs runs it.
set -euo pipefail
root=$(cd "${1:?ROOT}" && pwd)
T=$(mktemp -d)
trap 'rm -rf "$T"' EXIT
mkdir -p "$T/tree/etc" "$T/tree/test/packs" "$T/tree/packs/one/queries" "$T/tree/packs/two"
cp "$root/etc/extensions-repos.sh" "$T/tree/etc/"
cp "$root/test/packs/extensions-fetch.sh" "$T/tree/test/packs/"
ext() { printf 'schema = 1\nid = "%s"\nname = "%s"\nversion = "%s"\n' "$1" "$1" "$2" >"$T/tree/packs/$1/extension.toml"; }
ext one 1
ext two 1
printf '[files]\nextensions = [\n  "o",\n  "oo",\n]\n' >"$T/tree/packs/one/pack.toml"
printf '[[grammars]]\nname = "one"\nfrom_pack = "one"\n' >"$T/tree/packs/two/pack.toml"
echo q >"$T/tree/packs/one/queries/a.scm"
echo r >"$T/tree/packs/one/queries/b.scm"
ssh-keygen -q -t ed25519 -N '' -C test -f "$T/key"
ok=0 bad=0
run() { bash "$T/tree/etc/extensions-repos.sh" "$@" >"$T/log" 2>&1; }
check() { # WHAT CONDITION...
  local what=$1
  shift
  if "$@"; then
    ok=$((ok + 1))
    echo "pass: $what"
  else
    bad=$((bad + 1))
    echo "FAIL: $what"
    sed 's/^/  /' "$T/log"
  fi
}
says() { grep -qF -- "$1" "$T/log"; }
stops() { # TEXT ARGS...
  local text=$1
  shift
  rm -rf "$T/stop"
  ! run "$T/stop" "$@" && says "$text"
}
head_of() { git -C "$1" rev-parse HEAD; }

check "first run" run "$T/a" --key "$T/key"
check "signed list 1, endings and uses" grep -qF 'endings = ["o", "oo"]' "$T/a/drgnx-extensions/list.toml"
check "signature" test -f "$T/a/drgnx-extensions/list.toml.sig"
run "$T/a2" --key "$T/key"
tree_of() { git -C "$1" rev-parse 'HEAD^{tree}'; }
check "same folders, same files" test "$(tree_of "$T/a/drgnx-ext-one")" = "$(tree_of "$T/a2/drgnx-ext-one")"

check "no change" run "$T/b" --previous "$T/a" --key "$T/key"
check "no change: said" says "no change: the list stays 1"
check "no change: same list commit" test "$(head_of "$T/b/drgnx-extensions")" = "$(head_of "$T/a/drgnx-extensions")"

rm "$T/tree/packs/one/queries/b.scm"
echo changed >"$T/tree/packs/one/queries/a.scm"
check "stop: changed with the same version" stops "one: its files changed and its version is still 1" --previous "$T/a"
ext one 2
check "one change" run "$T/c" --previous "$T/a" --key "$T/key"
check "list 2, one changed" says "2 extensions, 1 changed, the list 2"
check "one commit on the old one" test "$(git -C "$T/c/drgnx-ext-one" rev-parse HEAD~1)" = "$(head_of "$T/a/drgnx-ext-one")"
check "the removed file is gone" test ! -e "$T/c/drgnx-ext-one/queries/b.scm"
check "and gone in the commit" test -z "$(git -C "$T/c/drgnx-ext-one" ls-tree -r HEAD --name-only | grep b.scm)"
check "date not earlier than the parent" test "$(git -C "$T/c/drgnx-ext-one" log -1 --format=%ct)" -ge "$(git -C "$T/a/drgnx-ext-one" log -1 --format=%ct)"
check "the other keeps its commit" test "$(head_of "$T/c/drgnx-ext-two")" = "$(head_of "$T/a/drgnx-ext-two")"
check "the list has history" test "$(git -C "$T/c/drgnx-extensions" rev-parse HEAD~1)" = "$(head_of "$T/a/drgnx-extensions")"

check "stop: a number that is not larger" stops "the number 2 is not larger than 2" --previous "$T/c" --number 2
rm -r "$T/tree/packs/two"
check "stop: gone and not named" stops "two is in the last list and not in packs/" --previous "$T/c"
check "stop: withdrawn that is not listed" stops "three is not in the last list" --previous "$T/c" --withdrawn two=gone --withdrawn three=no
mkdir "$T/full" && touch "$T/full/x"
check "stop: OUT not empty" bash -c '! bash "$1" "$2" 2>/dev/null' _ "$T/tree/etc/extensions-repos.sh" "$T/full"
check "withdrawn when named" run "$T/d" --previous "$T/c" --withdrawn "two=it is gone" --key "$T/key"
check "its row says it" grep -qF 'withdrawn = "it is gone"' "$T/d/drgnx-extensions/list.toml"
check "list 3" says "the list 3"
check "a later run keeps it, no change" run "$T/e" --previous "$T/d"
check "kept: no change" says "no change: the list stays 3"

# the list repository of the last publication: committed and clean
fresh() { rm -rf "$T/p" && cp -R "$T/c" "$T/p"; }
commit_list() {
  git -C "$T/p/drgnx-extensions" -c user.name=t -c user.email=t@localhost commit -q -am edit
}
mkdir -p "$T/tree/packs/two"
ext two 1
printf '[[grammars]]\nname = "one"\nfrom_pack = "one"\n' >"$T/tree/packs/two/pack.toml"
fresh
git -C "$T/p/drgnx-ext-one" -c user.name=t -c user.email=t@localhost commit -q --allow-empty -m moved
moved=$(head_of "$T/p/drgnx-ext-one")
listed=$(head_of "$T/c/drgnx-ext-one")
check "stop: the clone is not at the listed commit" stops "one: the clone is at $moved and the list names $listed" --previous "$T/p"
fresh
echo '# edit' >>"$T/p/drgnx-extensions/list.toml"
check "stop: list.toml not committed" stops "is not clean" --previous "$T/p"
fresh
touch "$T/p/drgnx-extensions/extra"
check "stop: a file beside the list" stops "is not clean" --previous "$T/p"

fresh
printf '\n[[extension]]\nid = "far"\nname = "Far"\nversion = "7"\naddress = "https://example.org/someone/far"\ncommit = "%040d"\n' 1 >>"$T/p/drgnx-extensions/list.toml"
commit_list
far() { awk '/^\[\[extension\]\]/ { on = 0 } /^id = "far"/ { on = 1 } on' "$1/drgnx-extensions/list.toml"; }
ext one 3
echo more >"$T/tree/packs/one/queries/a.scm"
check "a row of another person: no stop" run "$T/f" --previous "$T/p"
check "it is unchanged" test "$(far "$T/f")" = "$(far "$T/p")"
check "no clone of it" test ! -e "$T/f/drgnx-ext-far"
check "it can be withdrawn" run "$T/g" --previous "$T/f" --withdrawn "far=bad"
check "the row says it" grep -qF 'withdrawn = "bad"' "$T/g/drgnx-extensions/list.toml"
mkdir "$T/tree/packs/far"
ext far 1
check "stop: our folder with the name of theirs" stops "far is in packs/ and the last list has it from another address" --previous "$T/f"
rm -r "$T/tree/packs/far"

# hooks in the copied folders
fresh
for repo in drgnx-ext-one drgnx-extensions; do
  mkdir -p "$T/p/$repo/.git/hooks"
  printf '#!/bin/sh\ntouch "%s/ran"\n' "$T" >"$T/p/$repo/.git/hooks/pre-commit"
  chmod +x "$T/p/$repo/.git/hooks/pre-commit"
  cp "$T/p/$repo/.git/hooks/pre-commit" "$T/p/$repo/.git/hooks/post-commit"
done
check "a run with hooks in the clones" run "$T/h" --previous "$T/p"
check "no hook ran" test ! -e "$T/ran"
echo "$ok pass, $bad fail"
[ "$bad" = 0 ]
