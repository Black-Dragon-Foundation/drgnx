#!/usr/bin/env bash
# The repositories of our extensions as local git folders, and their list, made from packs/ (docs/develop/packs.md,
# "The signed list"): OUT/drgnx-ext-NAME for each folder and OUT/drgnx-extensions with list.toml. Nothing is pushed.
#   bash etc/extensions-repos.sh OUT [--previous DIR] [--key KEY] [--number N] [--withdrawn NAME=REASON]...
# --previous  the clones of the last publication: the histories go on from them. A folder with no change keeps its
#             commit; a changed one gets one commit on top, and needs a new `version`; a run with no change makes no
#             new list.
# --key       signs the list (ssh-keygen); a test gives a key that no release takes. Without it, not signed.
# --number    the number of the new list, larger than the last one (else: the last one plus 1).
# --withdrawn an extension of the last list that is not in packs/ any more.
# The same packs/ on the same DIR make the same commits.
set -euo pipefail

fail() {
  echo "extensions-repos: $*" >&2
  exit 1
}

root=$(cd "$(dirname "$0")/.." && pwd)
out=${1:?OUT}
shift
previous='' key='' number=''
declare -A withdrawn=()
while [ $# -gt 0 ]; do
  [ $# -ge 2 ] || fail "$1 needs a value"
  case "$1" in
    --previous) previous=$2 ;;
    --key) key=$2 ;;
    --number) number=$2 ;;
    --withdrawn)
      [[ $2 == ?*=?* && $2 != *[\"\\]* && $2 != *$'\n'* ]] || fail "--withdrawn NAME=REASON, without quotes: $2"
      withdrawn[${2%%=*}]=${2#*=}
      ;;
    *) fail "unknown argument: $1" ;;
  esac
  shift 2
done
[ ! -e "$out" ] || [ -z "$(ls -A "$out")" ] || fail "$out is not empty"
# a .git folder that was copied can hold hooks or name a watcher program: no call starts one
git() { command git -c core.hooksPath=/dev/null -c core.fsmonitor=false "$@"; }
export GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null
export GIT_AUTHOR_NAME=drgnx GIT_AUTHOR_EMAIL=drgnx@localhost GIT_COMMITTER_NAME=drgnx GIT_COMMITTER_EMAIL=drgnx@localhost
first='2000-01-01T00:00:00Z'

# The strings of KEY in the part TABLE of a TOML file ("": before the first part), one for each line. An array may
# take several lines.
strings() { # FILE TABLE KEY
  awk -v table="$2" -v key="$3" '
    !open && /^\[/ { now = $0; gsub(/[][]/, "", now); next }
    !open && now == table && index($0, key " = ") == 1 { open = 1; value = "" }
    open {
      value = value " " $0
      if (index(value, "= [") && !index($0, "]")) next
      open = 0
      n = split(value, q, "\"")
      for (i = 2; i <= n; i += 2) print q[i]
    }
  ' "$1"
}

# The lines of stdin as a TOML array.
array() { awk 'BEGIN { s = "" } { s = s (s == "" ? "" : ", ") "\"" $0 "\"" } END { print "[" s "]" }'; }

# The part of the extension ID in a list, with its own parts (ready parsers).
block() { # LIST ID
  awk -v id="$2" '
    function done_() { if (hit) printf "%s", text; text = ""; hit = 0 }
    $0 == "[[extension]]" { done_(); on = 1 }
    on { text = text $0 "\n"; if ($0 == "id = \"" id "\"") hit = 1 }
    END { done_() }
  ' "$1"
}

# Commits all files of the repository DIR on top of what it has, one second after its parent.
commit() { # DIR MESSAGE
  local when=$first
  if git -C "$1" rev-parse -q --verify HEAD >/dev/null; then
    when="@$(($(git -C "$1" log -1 --format=%ct) + 1)) +0000"
  fi
  GIT_AUTHOR_DATE=$when GIT_COMMITTER_DATE=$when git -C "$1" -c core.autocrlf=false commit -q -m "$2"
}

# The value of the first string KEY of a row (stdin).
value() { awk -F'"' -v key="$1" 'index($0, key " = \"") == 1 { print $2; exit }'; }

# An extension of the list that we publish: its address is our repository of that name. Every other row stays as it is.
ours() { # ID ROW
  [ "$(value address <<<"$2")" = "https://github.com/black-dragon-foundation/drgnx-ext-$1" ]
}

last=0
old_list=''
if [ -n "$previous" ]; then
  previous=$(cd "$previous" && pwd)
  old_list=$previous/drgnx-extensions/list.toml
  [ -f "$old_list" ] || fail "no list in $previous"
  git -C "$previous/drgnx-extensions" ls-files --error-unmatch list.toml >/dev/null 2>&1 &&
    [ -z "$(git -C "$previous/drgnx-extensions" status --porcelain --untracked-files=all)" ] ||
    fail "$previous/drgnx-extensions is not clean: its list.toml must be the committed one"
  last=$(strings "$old_list" '' number >/dev/null && awk '/^number = [0-9]+$/ { print $3; exit }' "$old_list")
  [[ $last =~ ^[0-9]+$ ]] || fail "no number in $old_list"
fi
[ -n "$number" ] || number=$((last + 1))
[[ $number =~ ^[0-9]+$ ]] && [ "$number" -gt "$last" ] || fail "the number $number is not larger than $last"

mkdir -p "$out"
out=$(cd "$out" && pwd)
rows=$(mktemp)
trap 'rm -f "$rows"' EXIT

# the names of the last list that are gone
if [ -n "$old_list" ]; then
  while read -r id; do
    [ -d "$root/packs/$id" ] && continue
    old=$(block "$old_list" "$id")
    ours "$id" "$old" || continue
    [ -n "${withdrawn[$id]:-}" ] || grep -q '^withdrawn = ' <<<"$old" || fail "$id is in the last list and not in packs/: name it with --withdrawn $id=REASON"
  done < <(awk -F'"' '/^id = "/ { print $2 }' "$old_list")
fi
for id in "${!withdrawn[@]}"; do
  [ -n "$old_list" ] && [ -n "$(block "$old_list" "$id")" ] || fail "$id is not in the last list"
  [ ! -d "$root/packs/$id" ] || fail "$id is in packs/: it cannot be withdrawn"
done

changes=0
count=0
ids=$({
  for folder in "$root"/packs/*/; do basename "$folder"; done
  [ -z "$old_list" ] || awk -F'"' '/^id = "/ { print $2 }' "$old_list"
} | LC_ALL=C sort -u)
for id in $ids; do
  folder=$root/packs/$id
  repo=$out/drgnx-ext-$id
  old=''
  [ -z "$old_list" ] || old=$(block "$old_list" "$id")
  theirs=''
  if [ -n "$old" ] && ! ours "$id" "$old"; then
    [ ! -d "$folder" ] || fail "$id is in packs/ and the last list has it from another address"
    theirs=1
  elif [ -n "$old" ]; then
    [ -d "$previous/drgnx-ext-$id/.git" ] || fail "$id: no clone at $previous/drgnx-ext-$id"
    head=$(git -C "$previous/drgnx-ext-$id" rev-parse HEAD)
    listed=$(value commit <<<"$old")
    [ "$head" = "$listed" ] || fail "$id: the clone is at $head and the list names $listed"
    cp -R "$previous/drgnx-ext-$id" "$repo"
  fi
  if [ -n "$theirs" ] || [ ! -d "$folder" ]; then
    # theirs or withdrawn: the row stays, so that each drgnx learns it
    if [ -n "${withdrawn[$id]:-}" ] && ! grep -q '^withdrawn = ' <<<"$old"; then
      old=$(awk -v why="${withdrawn[$id]}" '{ print } $0 == "id = \"'"$id"'\"" { print "withdrawn = \"" why "\"" }' <<<"$old")
      changes=$((changes + 1))
    fi
    printf '\n%s\n' "$old" >>"$rows"
    count=$((count + 1))
    continue
  fi
  if [ -z "$old" ]; then
    mkdir "$repo"
    git -C "$repo" init -q --template= -b main
  else
    find "$repo" -mindepth 1 -maxdepth 1 ! -name .git -exec rm -rf -- {} +
  fi
  cp -R "$folder/." "$repo/"
  git -C "$repo" add -A -f
  count=$((count + 1))
  if [ -n "$old" ] && git -C "$repo" diff --cached --quiet; then
    printf '\n%s\n' "$old" >>"$rows"
    continue
  fi
  version=$(strings "$repo/extension.toml" '' version)
  if [ -n "$old" ]; then
    before=$(git -C "$repo" show HEAD:extension.toml | strings /dev/stdin '' version)
    [ "$version" != "$before" ] || fail "$id: its files changed and its version is still $version"
  fi
  commit "$repo" "$id $version"
  changes=$((changes + 1))
  hash=$(bash "$root/test/packs/extensions-fetch.sh" --tree "$repo")
  size=$(find "$repo" -path "$repo/.git" -prune -o -type f -printf '%s\n' | awk '{ n += $1 } END { print n + 0 }')
  {
    printf '\n[[extension]]\nid = "%s"\n' "$id"
    printf 'name = "%s"\n' "$(strings "$repo/extension.toml" '' name)"
    printf 'version = "%s"\n' "$version"
    printf 'address = "https://github.com/black-dragon-foundation/drgnx-ext-%s"\n' "$id"
    printf 'commit = "%s"\nhash = "%s"\nsize = %s\n' "$(git -C "$repo" rev-parse HEAD)" "$hash" "$size"
    printf 'endings = %s\n' "$(strings "$repo/pack.toml" files extensions | array)"
    printf 'names = %s\n' "$(strings "$repo/pack.toml" files names | array)"
    printf 'uses = %s\n' "$(strings "$repo/pack.toml" grammars from_pack | sort -u | array)"
  } >>"$rows"
done

repo=$out/drgnx-extensions
if [ -n "$old_list" ]; then
  cp -R "$previous/drgnx-extensions" "$repo"
  if [ "$changes" = 0 ]; then
    echo "extensions-repos: no change: the list stays $last"
    exit 0
  fi
else
  mkdir "$repo"
  git -C "$repo" init -q --template= -b main
fi
rm -f "$repo/list.toml.sig"
{
  printf 'schema = 1\nnumber = %s\ndate = "%s"\n' "$number" "$(date -u +%F)"
  cat "$rows"
} >"$repo/list.toml"
[ -z "$key" ] || ssh-keygen -q -Y sign -n drgnx-extensions -f "$key" "$repo/list.toml"
git -C "$repo" add -A -f
commit "$repo" "list $number"
echo "extensions-repos: $count extensions, $changes changed, the list $number in $out$([ -n "$key" ] || echo ' (not signed)')"
