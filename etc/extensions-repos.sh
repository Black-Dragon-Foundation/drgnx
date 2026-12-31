#!/usr/bin/env bash
# The repositories of our extensions as local git folders, and their list, made from packs/ (docs/develop/packs.md,
# "The signed list"): OUT/drgnx-ext-NAME for each folder and OUT/drgnx-extensions with list.toml. Nothing is pushed.
#   bash etc/extensions-repos.sh OUT [--previous DIR] [--key KEY] [--number N] [--withdrawn NAME=REASON]...
#                                [--ready PLATFORM=DIR]...
# --ready     the ready parsers for PLATFORM (linux-x64, linux-arm64, macos-arm64): DIR/NAME/COMMIT/libtree-sitter-NAME.so
#             for each grammar that a folder of packs/ has itself. Each goes as a commit with this one file on a ref
#             tag ready/... of its repository, and the row of the list names the commit and the file's sha256.
# --previous  the clones of the last publication: the histories go on from them. A folder with no change keeps its
#             commit; a changed one gets one commit on top, and needs a new `version`; a run with no change makes no
#             new list.
# --key       signs the list (ssh-keygen); a test gives a key that no release takes. Without it, not signed.
# --number    the number of the new list, larger than the last one (else: the last one plus 1).
# --withdrawn an extension of the last list that is not in packs/ any more.
# The rows [[other]] of the last list (extensions of other people that it only announces) stay as they are, after ours;
# a row that reads like one of ours stops the run. A change of them makes a new list too. README.md, AUTHORS.md and
# LICENSE of etc/extensions-list/ go into the list repository, each when it is there.
# A commit has the time of its run. Its author is user.name and user.email of the git settings of this tree.
set -euo pipefail

fail() {
  echo "extensions-repos: $*" >&2
  exit 1
}

root=$(cd "$(dirname "$0")/.." && pwd)
out=${1:?OUT}
shift
previous='' key='' number=''
declare -A withdrawn=() ready=()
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
    --ready)
      case ${2%%=*} in linux-x64 | linux-arm64 | macos-arm64) ;; *) fail "--ready PLATFORM=DIR, not $2" ;; esac
      [ -d "${2#*=}" ] || fail "no folder ${2#*=}"
      ready[${2%%=*}]=$(cd "${2#*=}" && pwd)
      ;;
    *) fail "unknown argument: $1" ;;
  esac
  shift 2
done
[ ! -e "$out" ] || [ -z "$(ls -A "$out")" ] || fail "$out is not empty"
# a .git folder that was copied can hold hooks or name a watcher program: no call starts one
git() { command git -c core.hooksPath=/dev/null -c core.fsmonitor=false "$@"; }
# the author of each commit: read from the git settings of this tree before the user's settings are switched off
author_name=$(command git -C "$root" config user.name) || author_name=''
author_email=$(command git -C "$root" config user.email) || author_email=''
[ -n "$author_name" ] && [ -n "$author_email" ] ||
  fail "set user.name and user.email in the git settings of the drgnx tree: they are the author of each commit"
export GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null
export GIT_AUTHOR_NAME=$author_name GIT_AUTHOR_EMAIL=$author_email
export GIT_COMMITTER_NAME=$author_name GIT_COMMITTER_EMAIL=$author_email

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
    /^\[/ && !/^\[\[extension\./ { done_(); on = ($0 == "[[extension]]") }
    on { text = text $0 "\n"; if ($0 == "id = \"" id "\"") hit = 1 }
    END { done_() }
  ' "$1"
}

# The ids of the [[extension]] rows of a list.
ids_of() { # LIST
  awk -F'"' '/^\[/ && !/^\[\[extension\./ { on = ($0 == "[[extension]]") } on && /^id = "/ { print $2 }' "$1"
}

# The [[other]] rows of a list.
others() { # LIST
  awk '/^\[/ { on = ($0 == "[[other]]") } on && NF' "$1"
}

# A name as a person reads it, one on each line: a copy of a name with other case, spaces or letters that look alike
# folds to the same. drgnx folds the same way when it reads the list (skald/src/others.rs).
folded() { tr 'A-Z' 'a-z' | sed 's/[ ._-]//g; s/0/o/g; s/[1i]/l/g; s/5/s/g; s/rn/m/g; s/vv/w/g'; }

# The README, the guide for authors and the licence go into the list repository.
words() { # REPO
  local file
  for file in README.md AUTHORS.md LICENSE; do
    [ ! -f "$root/etc/extensions-list/$file" ] || cp "$root/etc/extensions-list/$file" "$1/"
  done
}

# Commits all files of the repository DIR on top of what it has.
commit() { # DIR MESSAGE
  git -C "$1" -c core.autocrlf=false commit -q -m "$2"
}

# The value of the first string KEY of a row (stdin).
value() { awk -F'"' -v key="$1" 'index($0, key " = \"") == 1 { print $2; exit }'; }

# An extension of the list that we publish: its address is our repository of that name. Every other row stays as it is.
ours() { # ID ROW
  [ "$(value address <<<"$2")" = "https://github.com/black-dragon-foundation/drgnx-ext-$1" ]
}

# The grammars that the pack.toml FILE builds itself, one NAME COMMIT on each line.
own_grammars() { # FILE
  awk '
    function row() { if (part && from == "" && name != "" && commit != "") print name, commit; name = commit = from = "" }
    /^\[/ { row(); part = ($0 == "[[grammars]]"); next }
    part && /^(name|commit|from_pack) = "/ {
      split($0, q, "\"")
      if ($1 == "name") name = q[2]
      if ($1 == "commit") commit = q[2]
      if ($1 == "from_pack") from = q[2]
    }
    END { row() }
  ' "$1"
}

# The ready part of the grammar NAME for PLATFORM in the row on stdin.
ready_part() { # PLATFORM NAME
  awk -v head="[[extension.ready.$1]]" -v line="grammar = \"$2\"" '
    function done_() { if (on && hit) printf "%s", text; text = ""; hit = 0 }
    /^\[/ { done_(); on = ($0 == head) }
    on && NF { text = text $0 "\n" }
    on && $0 == line { hit = 1 }
    END { done_() }
  '
}

# The kinds of the parts that the pack.toml FILE gives, one on each line, as `card::kinds` says them (a test holds the
# two equal). The list holds no free text of a part.
kinds() { # FILE
  awk '
    /^\[/ { format = ($0 == "[format]") }
    /^\[\[grammars\]\]/ { colours = 1 }
    /^\[+hrafn[].]/ { definitions = 1 }
    /^\[\[servers\]\]/ { server = 1 }
    format && /^formatter = "/ { formatter = 1 }
    /^\[\[adapters\]\]/ { debugger = 1 }
    END {
      if (colours) print "colours"
      if (definitions) print "definitions"
      if (server) print "server"
      if (formatter) print "formatter"
      if (debugger) print "debugger"
    }
  ' "$1"
}

# ROW of an extension of ours with the kinds of the pack.toml FILE, after its id.
with_kinds() { # ROW FILE
  awk -v line="kinds = $(kinds "$2" | array)" '
    /^\[/ { top = ($0 == "[[extension]]") }
    top && /^kinds = / { next }
    { print }
    top && /^id = "/ { print line }
  ' <<<"$1"
}

# ROW of the extension ID with its ready parsers, on stdout. For a platform of --ready they are made new: each file is a
# commit of one file on a ref of the repository REPO; a ref is named after the file's bytes, so none is ever moved. For
# a platform that only the last list has, the parts of OLD stay when each grammar has the NAME and COMMIT that BEFORE
# (the grammars of the last publication) has; else the run stops.
with_ready() { # ID ROW REPO OLD BEFORE
  local id=$1 row=$2 repo=$3 old=$4 before=$5 platform name commit file blob tree sum ref made parts='' part had
  [ ! -f "$root/packs/$id/pack.toml" ] || parts=$(own_grammars "$root/packs/$id/pack.toml")
  had=$(sed -n 's/^\[\[extension\.ready\.\([a-z0-9-]*\)\]\]$/\1/p' <<<"$old")
  row=$(awk '/^\[/ { skip = ($0 ~ /^\[\[extension\.ready\./) } !skip' <<<"$row")
  for platform in $(printf '%s\n' "${!ready[@]}" $had | LC_ALL=C sort -u); do
    while read -r name commit; do
      [ -n "$name" ] || continue
      [[ $name =~ ^[a-z0-9_-]+$ && $commit =~ ^[0-9a-f]{40}$ ]] || fail "$id: the grammar $name has no plain name and commit"
      if [ -z "${ready[$platform]:-}" ]; then
        part=$(ready_part "$platform" "$name" <<<"$old")
        [ -n "$part" ] && grep -qxF "$name $commit" <<<"$before" ||
          fail "$id: the last list has parsers for $platform and that of $name is not the same: give --ready $platform=DIR"
        row+=$'\n'$part
        continue
      fi
      file=${ready[$platform]}/$name/$commit/libtree-sitter-$name.so
      [ -f "$file" ] || fail "$id: no ready parser of $name for $platform: $file"
      sum=$(sha256sum <"$file")
      sum=${sum%% *}
      blob=$(git -C "$repo" hash-object -w --no-filters "$file")
      tree=$(printf '100644 blob %s\tlibtree-sitter-%s.so\n' "$blob" "$name" | git -C "$repo" mktree)
      # a light tag: no branch of the repository holds a ready parser
      ref=refs/tags/ready/$name-${commit:0:7}-$platform-${sum:0:8}
      if ! made=$(git -C "$repo" rev-parse -q --verify "$ref"); then
        made=$(git -C "$repo" commit-tree -m "ready $name ${commit:0:7} $platform" "$tree")
        git -C "$repo" update-ref "$ref" "$made"
      fi
      row+=$(printf '\n[[extension.ready.%s]]\ngrammar = "%s"\ncommit = "%s"\nsha256 = "%s"' "$platform" "$name" "$made" "$sum")
    done <<<"$parts"
  done
  printf '%s' "$row"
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
  done < <(ids_of "$old_list")
fi
for id in "${!withdrawn[@]}"; do
  [ -n "$old_list" ] && [ -n "$(block "$old_list" "$id")" ] || fail "$id is not in the last list"
  [ ! -d "$root/packs/$id" ] || fail "$id is in packs/: it cannot be withdrawn"
done

changes=0
count=0
ids=$({
  for folder in "$root"/packs/*/; do basename "$folder"; done
  [ -z "$old_list" ] || ids_of "$old_list"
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
    row=$(with_ready "$id" "$old" "$repo" "$old" "$(own_grammars "$repo/pack.toml")")
    row=$(with_kinds "$row" "$repo/pack.toml")
    [ "$row" = "$old" ] || changes=$((changes + 1))
    printf '\n%s\n' "$row" >>"$rows"
    continue
  fi
  version=$(strings "$repo/extension.toml" '' version)
  grammars_before=''
  if [ -n "$old" ]; then
    grammars_before=$(git -C "$repo" show HEAD:pack.toml | own_grammars /dev/stdin)
    before=$(git -C "$repo" show HEAD:extension.toml | strings /dev/stdin '' version)
    [ "$version" != "$before" ] || fail "$id: its files changed and its version is still $version"
  fi
  commit "$repo" "$id $version"
  changes=$((changes + 1))
  hash=$(bash "$root/test/packs/extensions-fetch.sh" --tree "$repo")
  size=$(find "$repo" -path "$repo/.git" -prune -o -type f -printf '%s\n' | awk '{ n += $1 } END { print n + 0 }')
  row=$({
    printf '[[extension]]\nid = "%s"\n' "$id"
    printf 'name = "%s"\n' "$(strings "$repo/extension.toml" '' name)"
    printf 'version = "%s"\n' "$version"
    printf 'address = "https://github.com/black-dragon-foundation/drgnx-ext-%s"\n' "$id"
    printf 'commit = "%s"\nhash = "%s"\nsize = %s\n' "$(git -C "$repo" rev-parse HEAD)" "$hash" "$size"
    printf 'endings = %s\n' "$(strings "$repo/pack.toml" files extensions | array)"
    printf 'names = %s\n' "$(strings "$repo/pack.toml" files names | array)"
    printf 'uses = %s\n' "$(strings "$repo/pack.toml" grammars from_pack | sort -u | array)"
  })
  row=$(with_ready "$id" "$row" "$repo" "$old" "$grammars_before")
  row=$(with_kinds "$row" "$repo/pack.toml")
  printf '\n%s\n' "$row" >>"$rows"
done

# a row of another person never takes a name of ours
announced=''
[ -z "$old_list" ] || announced=$(others "$old_list")
if [ -n "$announced" ]; then
  mine=$(awk -F'"' '/^(id|name) = "/ { print $2 }' "$rows" | folded)
  while IFS= read -r word; do
    [ -n "$word" ] || continue
    ! grep -qxF -- "$word" <<<"$mine" && [[ $word != *drgnx* ]] ||
      fail "an [[other]] row of the last list reads like one of ours: $word"
  done < <(awk -F'"' '/^(id|name) = "/ { print $2 }' <<<"$announced" | folded)
  awk '$0 == "[[other]]" { print "" } { print }' <<<"$announced" >>"$rows"
fi

repo=$out/drgnx-extensions
if [ -n "$old_list" ]; then
  cp -R "$previous/drgnx-extensions" "$repo"
  # rows of other people that came into the list after it was signed last
  signed=$(git -C "$repo" log -1 --diff-filter=AM --format=%H -- list.toml.sig)
  if [ -n "$signed" ] && [ "$(git -C "$repo" show "$signed:list.toml" | others /dev/stdin)" != "$announced" ]; then
    changes=$((changes + 1))
  fi
  if [ "$changes" = 0 ]; then
    words "$repo"
    git -C "$repo" add -A -f
    git -C "$repo" diff --cached --quiet || commit "$repo" "words"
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
words "$repo"
git -C "$repo" add -A -f
commit "$repo" "list $number"
echo "extensions-repos: $count extensions, $changes changed, the list $number in $out$([ -n "$key" ] || echo ' (not signed)')"
