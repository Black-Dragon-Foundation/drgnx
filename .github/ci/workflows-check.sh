#!/usr/bin/env bash
# The `workflows` check: is every GitHub workflow and action safe to run? docs/develop/ci.md, "The workflows check".
#
# Usage: workflows-check.sh [--lock-check] [PATH...]
#   PATH          a workflow or action file, or a folder of them; default: .github/workflows and .github/actions
#   --lock-check  instead of the check: does each mise.lock (this folder's, and the toolchain image's in test/container)
#                 equal what `mise lock` writes for its mise.toml? (exit 0, or 1 with a diff)
# Runs on the desktop only (tooling/drgnx-check.sh, stage `workflows`).
# Exit 0: no finding. Exit 1: a finding (each is one line, `rule: file:line: why`). Exit 2: a tool error (no result).
#
# It runs, over the same files:
#   actionlint  the workflow syntax, the expressions, shellcheck on the run steps (pinned in mise.toml)
#   zizmor      `--persona auditor`, every audit but the one .github/zizmor.yml names; offline audits only, so the result
#               never depends on the network or a token (pinned in mise.toml)
# and four own rules, which zizmor does not state exactly:
#   secret              any `secrets.NAME` but `secrets.GITHUB_TOKEN`, and `secrets: inherit`
#   permissions         the top-level `permissions:` of every workflow is exactly `contents: read`
#   privileged-trigger  `pull_request_target` or `issue_comment` in any workflow but cla.yml
#   cla                 cla.yml: the two triggers and no other, one job, no `actions/checkout`, no `run:` step, and its one
#                       `uses:` is the pinned CLA action. This holds the one privileged workflow in place of an exemption in the
#                       zizmor config: zizmor's dangerous-triggers and archived-uses findings for cla.yml (and only those)
#                       are dropped here, because the rule above is stricter.
# The tools come from mise at the exact version and checksum of mise.toml and mise.lock (`mise install --locked`); a
# mise data folder in MISE_DATA_DIR is reused.
set -uo pipefail

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
cd "$root" || exit 2
lockcheck=0
if [ "${1:-}" = --lock-check ]; then lockcheck=1; shift; fi
[ $# -gt 0 ] || set -- .github/workflows .github/actions

work=$(mktemp -d "${TMPDIR:-/tmp}/workflows-check.XXXXXX") || exit 2
trap 'rm -r "$work"' EXIT

# the tools, at the pinned version. mise reads only mise.toml here: its global, system and parent configs are replaced by
# empty ones of this run, so a user's own tools (and their lookups) never start. Run it on the desktop through
# tooling/drgnx-check.sh, never on a laptop.
mkdir -p "$work/cfg/global" "$work/cfg/system" || exit 2
: > "$work/cfg/global.toml"
unset MISE_CONFIG_FILE
export MISE_TRUSTED_CONFIG_PATHS="$here" MISE_YES=1
export MISE_GLOBAL_CONFIG_FILE="$work/cfg/global.toml" MISE_CONFIG_DIR="$work/cfg/global" MISE_SYSTEM_CONFIG_DIR="$work/cfg/system"
export MISE_CEILING_PATHS="$root"
# the data folder outlives one call, so the fixtures' test and the real check install the tools once (a locked install checks each file)
tools="${TMPDIR:-/tmp}/workflows-check-mise-$(id -u)"
export MISE_DATA_DIR="${MISE_DATA_DIR:-$tools/data}" MISE_CACHE_DIR="${MISE_CACHE_DIR:-$tools/cache}" MISE_STATE_DIR="${MISE_STATE_DIR:-$tools/state}"
# mise itself: the image may not have it; test/container/mise.sh installs the pinned release (sha256 checked)
if ! command -v mise >/dev/null; then
  bash "$root/test/container/mise.sh" >&2 || { echo "workflows-check: mise is not installed and mise.sh could not install it" >&2; exit 2; }
fi
if [ "$lockcheck" = 1 ]; then
  # does each mise.lock hold what `mise lock` writes for its mise.toml? (the lock is made here, on the desktop, never by
  # hand.) Two pairs: this check's tools (.github/ci) and the toolchain image's (test/container: `mise install --locked`
  # in its build refuses a lock that does not match, as the switch proof of 2026-12-12 found: a target added to
  # mise.toml, no new lock, no image)
  bad=0 n=0
  for dir in "$here" "$root/test/container"; do
    n=$((n + 1))
    mkdir -p "$work/lock$n" && cp "$dir/mise.toml" "$work/lock$n/mise.toml" || exit 2
    ( cd "$work/lock$n" && MISE_TRUSTED_CONFIG_PATHS="$work/lock$n" MISE_CEILING_PATHS="$work" \
        mise lock --platform linux-x64,linux-arm64 >&2 ) || { echo "workflows-check: mise lock failed for ${dir#"$root"/}" >&2; exit 2; }
    [ -f "$work/lock$n/mise.lock" ] || { echo "workflows-check: mise lock wrote no mise.lock for ${dir#"$root"/}" >&2; exit 2; }
    if diff -u "$dir/mise.lock" "$work/lock$n/mise.lock"; then
      echo "workflows-check: ${dir#"$root"/}/mise.lock is what mise lock writes"
    else
      echo "workflows-check: ${dir#"$root"/}/mise.lock differs from mise lock's output (above)" >&2; bad=1
    fi
  done
  exit $bad
fi

# the files the rules read: every .yml and .yaml under the paths (the lock check above reads none: the `workflows-tools`
# artifact runs it in a tree that holds only its pins, with no workflow file)
files=()
for p in "$@"; do
  if [ -d "$p" ]; then
    while IFS= read -r f; do files+=("$f"); done < <(find "$p" -type f \( -name '*.yml' -o -name '*.yaml' \) | sort)
  elif [ -f "$p" ]; then files+=("$p")
  else echo "workflows-check: no such path: $p" >&2; exit 2
  fi
done
[ ${#files[@]} -gt 0 ] || { echo "workflows-check: no workflow file under: $*" >&2; exit 2; }

# mise finds its config from the folder it runs in: here, next to mise.toml and mise.lock (the ceiling stops it above the repository)
( cd "$here" && mise install --locked >&2 ) || { echo "workflows-check: mise could not install the pinned tools" >&2; exit 2; }
actionlint=$(cd "$here" && mise which actionlint) && zizmor=$(cd "$here" && mise which zizmor) || { echo "workflows-check: the pinned tools are not found" >&2; exit 2; }

found=0
finding() { echo "$1"; found=1; }

# 1. actionlint reads workflows only, not action.yml files (zizmor reads both) (rc 1 is a finding, other nonzero is a tool error)
wfs=()
for f in "${files[@]}"; do
  case "$(basename "$f")" in action.yml|action.yaml) ;; *) wfs+=("$f") ;; esac
done
rc=0
if [ ${#wfs[@]} -gt 0 ]; then
  "$actionlint" -config-file "$root/.github/actionlint.yaml" -format '{{range $e := .}}actionlint: {{$e.Filepath}}:{{$e.Line}}: {{$e.Message}}
{{end}}' "${wfs[@]}" > "$work/actionlint.out" 2> "$work/actionlint.err"
  rc=$?
else : > "$work/actionlint.out"; : > "$work/actionlint.err"
fi
if [ $rc -gt 1 ]; then cat "$work/actionlint.err" >&2; echo "workflows-check: actionlint failed (rc $rc)" >&2; exit 2; fi
if [ -s "$work/actionlint.out" ]; then cat "$work/actionlint.out"; found=1; fi

# 2. zizmor
"$zizmor" --persona auditor --no-online-audits --no-exit-codes --config "$root/.github/zizmor.yml" --format json "${files[@]}" > "$work/zizmor.json" 2> "$work/zizmor.err"
rc=$?
if [ $rc -ne 0 ]; then cat "$work/zizmor.err" >&2; echo "workflows-check: zizmor failed (rc $rc)" >&2; exit 2; fi
jq -r '.[] | [.ident, (.locations[0].symbolic.key.Local.verbatim_path), ((.locations[0].concrete.location.start_point.row // 0) + 1), .desc] | @tsv' "$work/zizmor.json" > "$work/zizmor.tsv" || { echo "workflows-check: zizmor's answer is not JSON" >&2; exit 2; }
while IFS=$'\t' read -r ident file line desc; do
  # the one privileged workflow: its triggers and its archived action are held by the cla rule below
  case "$(basename "$file"):$ident" in cla.yml:dangerous-triggers|cla.yml:archived-uses) continue ;; esac
  finding "zizmor $ident: $file:$line: $desc"
done < "$work/zizmor.tsv"

# 3. the own rules
for f in "${files[@]}"; do
  base=$(basename "$f")
  # secret: the built-in token is the only secret a workflow reads
  while IFS=: read -r n text; do
    finding "secret: $f:$n: only secrets.GITHUB_TOKEN may be read: $(printf '%s' "$text" | sed 's/^ *//')"
  done < <(grep -nE 'secrets\.[A-Za-z0-9_]+|secrets: *inherit|secrets\[' "$f" | grep -vE 'secrets\.GITHUB_TOKEN([^A-Za-z0-9_]|$)' | grep -vE '^[0-9]+: *#')
  # permissions: a workflow file (not an action) has a top-level block that is exactly `contents: read`
  if grep -qE '^(on|jobs):' "$f"; then
    top=$(awk '/^permissions:/{p=1; print; next} p && /^[^ #\t]/{p=0} p && !/^[ \t]*(#|$)/{print}' "$f" | sed 's/ *#.*//')
    if [ "$top" != "$(printf 'permissions:\n  contents: read')" ]; then
      finding "permissions: $f:1: the top-level permissions must be exactly 'contents: read' (a job states its own rights)"
    fi
  fi
  # privileged-trigger: only cla.yml
  if [ "$base" != cla.yml ]; then
    while IFS=: read -r n text; do
      finding "privileged-trigger: $f:$n: only cla.yml may use pull_request_target or issue_comment"
    done < <(grep -nE '^ *(pull_request_target|issue_comment):|\[[^]]*(pull_request_target|issue_comment)[^]]*\]' "$f" | grep -vE '^[0-9]+: *#')
  fi
done

# cla: the privileged workflow stays small enough to read at once
for f in "${files[@]}"; do
  [ "$(basename "$f")" = cla.yml ] || continue
  if grep -qE 'actions/checkout' "$f"; then finding "cla: $f:1: cla.yml must not check out code (actions/checkout)"; fi
  if grep -qE '^ *(- +)?run:' "$f"; then finding "cla: $f:1: cla.yml must have no run: step"; fi
  jobs=$(awk '/^jobs:/{j=1; next} j && /^  [A-Za-z0-9_-]+:/{n++} END{print n+0}' "$f")
  [ "$jobs" = 1 ] || finding "cla: $f:1: cla.yml must have exactly one job (it has $jobs)"
  uses=$(grep -E '^ *(- +)?uses:' "$f" | sed -E 's/^ *(- +)?uses: *//; s/ *#.*//')
  [ "$uses" = "contributor-assistant/github-action@ca4a40a7d1004f18d9960b404b97e5f30a505a08" ] ||
    finding "cla: $f:1: cla.yml may use only the pinned contributor-assistant action (it uses: $(printf '%s' "$uses" | tr '\n' ' '))"
  trig=$(awk '/^on:/{t=1; next} t && /^[^ #]/{t=0} t && /^  [a-z_]+:/{sub(/:.*/, ""); gsub(/ /, ""); print}' "$f" | sort | tr '\n' ' ')
  [ "$trig" = "issue_comment pull_request_target " ] || finding "cla: $f:1: cla.yml's triggers must be issue_comment and pull_request_target only (it has: $trig)"
done

[ $found = 0 ] || { echo "workflows-check: findings above" >&2; exit 1; }
echo "workflows-check: ${#files[@]} files, no finding"
