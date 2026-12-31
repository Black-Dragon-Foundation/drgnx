#!/usr/bin/env bash
# The parser sources that the extension folders name, each at its commit and checked by its tree hash. github.com
# only (the artifact `extensions` of .drgnx/jobs.toml).
#   extensions-fetch.sh OUT PIN   PIN empty: the folders are packs/ of the tree. Else PIN is one line
#                                 `ADDRESS COMMIT SHA256` of the list repository and of its list.toml, and each row's
#                                 repository is fetched into OUT/<last part of its address> and checked too.
#   extensions-fetch.sh --tree DIR   the tree hash of DIR (skald's job::tree_hash; a test holds the two equal)
# OUT/grammars/NAME/COMMIT/ gets each source, the layout of skald's job::Options.sources. The hash here only stops
# early: `drgnx packs check` compares it again.
set -euo pipefail

fail() {
  echo "extensions-fetch: $*" >&2
  exit 1
}

tree() { # DIR
  (
    cd "$1"
    odd=$(find . -path ./.git -prune -o ! -type f ! -type d -print -quit)
    [ -z "$odd" ] || fail "not a regular file: $odd"
    odd=$(find . -path ./.git -prune -o \( -name '*\\*' -o -name $'*\n*' \) -print -quit)
    [ -z "$odd" ] || fail "a name that is refused: $odd"
    odd=$(find . -path ./.git -prune -o -type f -printf '%P\n' | LC_ALL=C tr 'A-Z' 'a-z' | LC_ALL=C sort | uniq -d)
    [ -z "$odd" ] || fail "two names that differ only in case: $odd"
    find . -path ./.git -prune -o -type f -printf '%P\0' | LC_ALL=C sort -z | while IFS= read -r -d '' file; do
      mode=100644
      [ -z "$(find "./$file" -maxdepth 0 -perm /111)" ] || mode=100755
      sum=$(sha256sum <"./$file")
      printf '%s %s %s\n' "$mode" "$file" "${sum%% *}"
    done | sha256sum | cut -d' ' -f1
  )
}

if [ "${1:-}" = --tree ]; then
  tree "$2"
  exit
fi
out=$1
pin=$2
export GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# The checks of each value before it is a path or an argument.
name_ok() { [[ $1 =~ ^[a-z0-9_][a-z0-9_-]*$ ]] || fail "$2: not a plain name: '$1'"; }
commit_ok() { [[ $1 =~ ^[0-9a-f]{40}$ ]] || fail "$2: not a commit of 40 hex digits: '$1'"; }
sum_ok() { [[ $1 =~ ^[0-9a-f]{64}$ ]] || fail "$2: not a sha256: '$1'"; }
address_ok() { [[ $1 =~ ^https://github\.com/[A-Za-z0-9._/-]+$ && $1 != *..* ]] || fail "$2: not an address on github.com: '$1'"; }
folder_ok() { [[ $1 != /* && "/$1/" != */../* ]] || fail "$2: the folder leaves its repository: '$1'"; }

at() { # DIR ADDRESS COMMIT
  git init -q --template= "$1"
  git -C "$1" fetch -q --depth 1 --no-recurse-submodules -- "$2" "$3"
  git -C "$1" checkout -q --detach FETCH_HEAD
  rm -rf "$1/.git"
}

# Each [[grammars]] part of a pack.toml as one line NAME REPO COMMIT TREE FROM (`?`: the part does not say it).
parts() {
  awk '
    function row() { if (part) print name, repo, commit, tree, from; name = repo = commit = tree = from = "?" }
    BEGIN { row() }
    /^\[/ { row(); part = ($0 ~ /^\[\[grammars\]\]/); next }
    part && /^[a-z0-9_]+ = "/ {
      split($0, q, "\"")
      if ($1 == "name") name = q[2]
      if ($1 == "repo") repo = q[2]
      if ($1 == "commit") commit = q[2]
      if ($1 == "tree_sha256") tree = q[2]
      if ($1 == "from_pack") from = q[2]
    }
    END { row() }
  ' "$1"
}

# Each [[extension]] of a list.toml as one line ID ADDRESS COMMIT FOLDER HASH.
rows() {
  awk '
    function row() { if (part) print id, address, commit, folder, hash; id = address = commit = hash = "?"; folder = "." }
    BEGIN { row() }
    /^\[/ {
      if ($0 ~ /^\[\[extension\]\]/) { row(); part = 1; inner = 0 } else if ($0 ~ /^\[\[?extension\./) inner = 1; else { row(); part = 0 }
      next
    }
    part && !inner && /^[a-z0-9_]+ = "/ {
      split($0, q, "\"")
      if ($1 == "id") id = q[2]
      if ($1 == "address") address = q[2]
      if ($1 == "commit") commit = q[2]
      if ($1 == "folder") folder = q[2]
      if ($1 == "hash") hash = q[2]
    }
    END { row() }
  ' "$1"
}

# The folders: ID and path.
mkdir -p "$out/grammars"
: >"$work/folders"
if [ -s "$pin" ]; then
  read -r address commit sum <"$pin" || [ -n "${sum:-}" ]
  address_ok "$address" "the list"
  commit_ok "$commit" "the list"
  sum_ok "$sum" "the list"
  at "$out/drgnx-extensions" "$address" "$commit"
  echo "$sum  $out/drgnx-extensions/list.toml" | sha256sum -c --quiet - || fail "the list is not the pinned one"
  rows "$out/drgnx-extensions/list.toml" >"$work/rows"
  while read -r id address commit folder hash; do
    name_ok "$id" "the list"
    address_ok "$address" "$id"
    commit_ok "$commit" "$id"
    folder_ok "$folder" "$id"
    sum_ok "$hash" "$id"
    repository=${address%/}
    repository=${repository##*/}
    repository=${repository%.git}
    case "$repository" in "" | . | .. | grammars | drgnx-extensions) fail "$id: the address names no repository: $address" ;; esac
    [ -d "$out/$repository" ] || at "$out/$repository" "$address" "$commit"
    [ "$(tree "$out/$repository/$folder")" = "$hash" ] || fail "$id: the files are not those of the list"
    echo "$id $out/$repository/$folder" >>"$work/folders"
  done <"$work/rows"
else
  for folder in packs/*/; do
    id=${folder%/}
    echo "${id##*/} $id" >>"$work/folders"
  done
fi

declare -A own=()
refs=()
folders=0
sources=0
while read -r id folder; do
  folders=$((folders + 1))
  [ -f "$folder/pack.toml" ] || fail "$id: no pack.toml"
  parts "$folder/pack.toml" >"$work/parts"
  [ "$(wc -l <"$work/parts")" = "$(grep -c '^\[\[grammars\]\]' "$folder/pack.toml" || true)" ] ||
    fail "$id: a [[grammars]] part of pack.toml was not read"
  [ -s "$work/parts" ] || echo "extensions-fetch: $id: no grammar"
  while read -r name repo commit sum from; do
    name_ok "$name" "$id"
    if [ "$from" != "?" ]; then
      name_ok "$from" "$id"
      refs+=("$id $from $name")
      continue
    fi
    [ "$repo" != "?" ] || fail "$id: the grammar $name has no repo and no from_pack"
    address_ok "$repo" "$id"
    commit_ok "$commit" "$id"
    sum_ok "$sum" "$id"
    dir="$out/grammars/$name/$commit"
    [ -d "$dir" ] || at "$dir" "$repo" "$commit"
    [ "$(tree "$dir")" = "$sum" ] || fail "$id: the source of $name is not the one that it names"
    own["$id $name"]=1
    sources=$((sources + 1))
  done <"$work/parts"
done <"$work/folders"

for ref in "${refs[@]}"; do
  read -r id from name <<<"$ref"
  [ -n "${own["$from $name"]:-}" ] || fail "$id takes the grammar $name from $from, which has no source of it"
done

echo "extensions-fetch: $folders folders, $sources grammar sources, ${#refs[@]} references"
[ "$folders" -gt 0 ] && [ "$sources" -gt 0 ] || fail "nothing was fetched"
