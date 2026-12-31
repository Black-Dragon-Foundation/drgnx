#!/usr/bin/env bash
# Proof of etc/extensions-repos.sh with made folders and a throwaway key: `extensions-repos.sh ROOT` (the
# repository); the test in job.rs runs it.
set -euo pipefail
root=$(cd "${1:?ROOT}" && pwd)
T=$(mktemp -d)
trap 'rm -rf "$T"' EXIT
mkdir -p "$T/tree/etc" "$T/tree/test/packs" "$T/tree/packs/one/queries" "$T/tree/packs/two"
cp "$root/etc/extensions-repos.sh" "$T/tree/etc/"
# the author of its commits is a made-up one, of the tree's own settings
git -C "$T/tree" init -q --template=
git -C "$T/tree" config user.name 'Made Up'
git -C "$T/tree" config user.email made-up@example.org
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
check "the author is the one of the tree" test "$(git -C "$T/a/drgnx-ext-one" log -1 --format='%an %ae %cn %ce')" = \
  'Made Up made-up@example.org Made Up made-up@example.org'
git -C "$T/tree" config --unset user.email
no_author() { ! GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1 run "$T/none" && says "set user.name and user.email"; }
check "stop: no author in the settings" no_author
git -C "$T/tree" config user.email made-up@example.org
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

# ready parsers: one commit with one file for each, on a ref of its repository
rm -rf "$T/tree/packs/far"
c0=$(printf '%040d' 7)
printf '[files]\nextensions = [\n  "o",\n  "oo",\n]\n[[grammars]]\nname = "one"\ncommit = "%s"\n' "$c0" >"$T/tree/packs/one/pack.toml"
ext one 4
mkdir -p "$T/ready/one/$c0"
printf 'a library' >"$T/ready/one/$c0/libtree-sitter-one.so"
check "ready rows" run "$T/r" --ready "linux-x64=$T/ready" --key "$T/key"
made=$(grep -A2 -F '[[extension.ready.linux-x64]]' "$T/r/drgnx-extensions/list.toml" | awk -F'"' '/^commit/ { print $2 }')
check "the commit has the one file" test "$(git -C "$T/r/drgnx-ext-one" ls-tree --name-only "$made")" = libtree-sitter-one.so
check "and has a light tag" test "$(git -C "$T/r/drgnx-ext-one" for-each-ref --points-at="$made" --format='%(objecttype)' refs/tags/ready)" = commit
check "and no branch but main" test "$(git -C "$T/r/drgnx-ext-one" for-each-ref --format='%(refname)' refs/heads)" = refs/heads/main
check "with the sha256 of the file" grep -qF "sha256 = \"$(sha256sum <"$T/ready/one/$c0/libtree-sitter-one.so" | cut -d' ' -f1)\"" "$T/r/drgnx-extensions/list.toml"
check "none for a parser of another folder" test "$(grep -cF '[[extension.ready.' "$T/r/drgnx-extensions/list.toml")" = 1
check "the same files: no change" run "$T/r2" --previous "$T/r" --ready "linux-x64=$T/ready"
check "said" says "no change: the list stays 1"
rm "$T/ready/one/$c0/libtree-sitter-one.so"
check "stop: a parser is missing" stops "one: no ready parser of one for linux-x64" --ready "linux-x64=$T/ready"
echo five >"$T/tree/packs/one/queries/a.scm"
ext one 5
check "a new version with the same parser" run "$T/k" --previous "$T/r"
check "keeps its ready row" grep -qF "commit = \"$made\"" "$T/k/drgnx-extensions/list.toml"
sed -i "s/$c0/$(printf '%040d' 8)/" "$T/tree/packs/one/pack.toml"
ext one 6
check "stop: a new parser and no --ready" stops "give --ready linux-x64=DIR" --previous "$T/k"

# the user's script signs a list with one of the two keys beside it, and with no other
mkdir "$T/sign"
cp "$T/r/drgnx-extensions/list.toml" "$T/sign/"
ssh-keygen -q -t ed25519 -N '' -C other -f "$T/other"
cp "$T/key.pub" "$T/sign/keys.pub"
sign() { bash "$root/etc/extensions-sign.sh" "$1" "$T/sign/list.toml" >"$T/log" 2>&1; }
check "signed with one of the keys" sign "$T/key"
check "the signature is there" test -f "$T/sign/list.toml.sig"
refused() { ! sign "$T/other" && says "is not one of" && [ ! -e "$T/sign/list.toml.sig" ]; }
check "another key: refused, no signature stays" refused

# a row of ours is at our repository of that extension, or nothing is signed
cp "$T/sign/list.toml" "$T/good"
foreign() { # ROW-LINES...
  cp "$T/good" "$T/sign/list.toml"
  printf '%s\n' "$@" >>"$T/sign/list.toml"
  ! sign "$T/key" && says 'not at our repository' && says "$want" && [ ! -e "$T/sign/list.toml.sig" ]
}
home=https://github.com/black-dragon-foundation/drgnx-ext
want='row 3 far'
check "a row at another repository" foreign '' '[[extension]]' 'id = "far"' 'address = "https://github.com/someone/drgnx-ext-far"'
check "a row at the repository of another extension" foreign '' '[[extension]]' 'id = "far"' "address = \"$home-one\""
check "a row with no address" foreign '' '[[extension]]' 'id = "far"'
check "a ready library at another repository" foreign '' '[[extension]]' 'id = "far"' "address = \"$home-far\"" \
  '[[extension.ready.linux-x64]]' 'address = "https://github.com/someone/lib"'
want='line '
check "an address in another spelling" foreign '' '[[extension]]' 'id = "far"' "address = \"$home-far\"" \
  '"\u0061ddress" = "https://github.com/someone/lib"'
check "a ready library in one line" foreign '' '[[extension]]' 'id = "far"' "address = \"$home-far\"" \
  'ready = { linux-x64 = [] }'
cp "$T/good" "$T/sign/list.toml"

# the list of the tree passes these checks, so that the user can sign the next one; a copy, a throwaway key
mkdir "$T/real"
cp "$root/etc/extensions-list/list.toml" "$T/real/"
cp "$T/key.pub" "$T/real/keys.pub"
real() { bash "$root/etc/extensions-sign.sh" "$T/key" "$T/real/list.toml" >"$T/log" 2>&1; }
check "the list of the tree is signed" real
check "with each of its rows" says "$(grep -cxF '[[extension]]' "$T/real/list.toml") extensions signed"

# rows of other people: announced, kept after ours, shown to the person who signs
fresh
printf '\n[[other]]\nid = "their"\nname = "Their"\nsummary = "Words."\naddress = "https://example.org/their"\n' \
  >>"$T/p/drgnx-extensions/list.toml"
commit_list
of_theirs() { awk '/^\[/ { on = ($0 == "[[other]]") } on && NF' "$1/drgnx-extensions/list.toml"; }
check "a new announced row" run "$T/o" --previous "$T/p" --key "$T/key"
check "makes a new list" test -f "$T/o/drgnx-extensions/list.toml.sig"
check "the row stays as it is" test "$(of_theirs "$T/o")" = "$(of_theirs "$T/p")"
check "and no clone of it" test ! -e "$T/o/drgnx-ext-their"
check "a later run" run "$T/o2" --previous "$T/o" --key "$T/key"
check "no change" says "no change"
mkdir "$T/shown"
cp "$T/o/drgnx-extensions/list.toml" "$T/shown/"
cp "$T/key.pub" "$T/shown/keys.pub"
shows() { bash "$root/etc/extensions-sign.sh" "$T/key" "$T/shown/list.toml" >"$T/log" 2>&1; }
check "signed with an announced row" shows
check "the signer sees its address" says 'address = "https://example.org/their"'
printf '\n[[ other ]]\nid = "hidden"\n' >>"$T/shown/list.toml"
unknown() { ! shows && says "does not know" && [ ! -e "$T/shown/list.toml.sig" ]; }
check "a table in another form is not signed" unknown
fresh
printf '\n[[other]]\nid = "x"\nname = "0NE"\n' >>"$T/p/drgnx-extensions/list.toml"
commit_list
check "stop: an announced row that reads like ours" stops "reads like one of ours" --previous "$T/p"

# the words of the list repository: each goes when it is there
mkdir "$T/tree/etc/extensions-list"
echo readme >"$T/tree/etc/extensions-list/README.md"
echo guide >"$T/tree/etc/extensions-list/AUTHORS.md"
check "words: a first publication" run "$T/w"
check "with the README and the guide" test -f "$T/w/drgnx-extensions/README.md" -a -f "$T/w/drgnx-extensions/AUTHORS.md"
check "and no licence that is not there" test ! -e "$T/w/drgnx-extensions/LICENSE"
echo licence >"$T/tree/etc/extensions-list/LICENSE"
check "words alone: a run" run "$T/w2" --previous "$T/w"
check "make no new list" says "no change"
check "and are committed" test "$(git -C "$T/w2/drgnx-extensions" show HEAD:LICENSE)" = licence
rm -r "$T/tree/etc/extensions-list"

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
