#!/usr/bin/env bash
# test-pattern: fixtures. The test of the `workflows` check: every file under bad/ must fail .github/ci/workflows-check.sh
# (exit 1) and name the rule its first line gives (`# expect: RULE`); every file under good/ must pass (exit 0). The real
# workflows are checked by the stage itself, right after this test. Run on the desktop by `drgnx-check.sh ... workflows`.
set -uo pipefail

here=$(cd "$(dirname "$0")" && pwd)
check="$here/../../../.github/ci/workflows-check.sh"
fail=0

report() { echo "FAIL: $*"; fail=1; }

while IFS= read -r f; do
  want=$(sed -n '1s/^# expect: //p' "$f")
  [ -n "$want" ] || { report "$f: the first line must be '# expect: RULE'"; continue; }
  out=$(bash "$check" "$f" 2>&1); rc=$?
  if [ $rc -ne 1 ]; then report "$f: exit $rc, expected 1 (a finding)"; echo "$out" | sed 's/^/    /'; continue; fi
  case "$out" in
    *"$want"*) echo "ok: $f fails by '$want'" ;;
    *) report "$f: exit 1, but the output never names '$want'"; echo "$out" | sed 's/^/    /' ;;
  esac
done < <(find "$here/bad" -name '*.yml' | sort)

while IFS= read -r f; do
  out=$(bash "$check" "$f" 2>&1); rc=$?
  if [ $rc -eq 0 ]; then echo "ok: $f passes"; else report "$f: exit $rc, expected 0"; echo "$out" | sed 's/^/    /'; fi
done < <(find "$here/good" -name '*.yml' | sort)

# The lock check is what the `workflows-tools` artifact runs, in a tree that holds only that artifact's pins: no
# .github/workflows, no .github/actions (the build of 2026-12-13 ended "no such path: .github/workflows", exit 2). It must
# not look for a workflow file. A stub `mise` writes the one lock both folders hold, so no network and no tool is needed.
tree=$(mktemp -d "${TMPDIR:-/tmp}/workflows-lock.XXXXXX") || exit 2
trap 'rm -r "$tree"' EXIT
mkdir -p "$tree/.github/ci" "$tree/test/container" "$tree/bin" || exit 2
cp "$check" "$tree/.github/ci/workflows-check.sh"
for d in .github/ci test/container; do
  echo 'tools' > "$tree/$d/mise.toml"; echo 'lock' > "$tree/$d/mise.lock"
done
printf '#!/bin/sh\n[ "$1" = lock ] && echo lock > mise.lock\nexit 0\n' > "$tree/bin/mise"
chmod +x "$tree/bin/mise"
out=$(PATH="$tree/bin:$PATH" bash "$tree/.github/ci/workflows-check.sh" --lock-check 2>&1); rc=$?
if [ $rc -eq 0 ]; then echo "ok: the lock check needs no workflow file"; else report "the lock check in a tree with no workflows: exit $rc, expected 0"; echo "$out" | sed 's/^/    /'; fi

# The `workflows-tools` artifact only makes the tools: it installs the committed pins (`mise install --locked`) and never
# calls `mise lock` (the proof run of 2026-12-13: "lock-time provenance verification failed", a host the artifact's
# allow-list does not hold). Its step is `workflows-tools.sh`, run here with a stub `mise` that logs its arguments.
mkdir -p "$tree/ci" "$tree/out" || exit 2
cp "$here/../../../.github/ci/workflows-tools.sh" "$tree/ci/workflows-tools.sh" 2>/dev/null \
  || report "the artifact's step .github/ci/workflows-tools.sh does not exist"
printf '#!/bin/sh\necho "$*" >> "%s/mise.log"\nexit 0\n' "$tree" > "$tree/bin/mise"
chmod +x "$tree/bin/mise"
if [ -f "$tree/ci/workflows-tools.sh" ]; then
  : > "$tree/mise.log"
  out=$(PATH="$tree/bin:$PATH" bash "$tree/ci/workflows-tools.sh" "$tree/out" 2>&1); rc=$?
  if [ $rc -eq 0 ] && [ "$(cat "$tree/mise.log")" = "install --locked" ]; then
    echo "ok: the artifact's step only installs the locked tools"
  else
    report "the artifact's step: exit $rc, mise calls: $(tr '\n' ';' < "$tree/mise.log")"; echo "$out" | sed 's/^/    /'
  fi
fi
# and the pack's artifact runs that step, not the lock check
pack="$here/../../../.drgnx/jobs.toml"
code=$(grep -v '^ *#' "$pack")
case "$code" in *workflows-tools.sh*) ran=1 ;; *) ran=0 ;; esac
case "$code" in *--lock-check*) locked=1 ;; *) locked=0 ;; esac
if [ $ran = 1 ] && [ $locked = 0 ]; then
  echo "ok: the pack's workflows-tools artifact runs workflows-tools.sh and no lock check"
else
  report ".drgnx/jobs.toml: the workflows-tools artifact must run workflows-tools.sh and never --lock-check"
fi

# The `workflows` stage uses the artifact's data from a folder of the job's own, never a fixed path at `/` (the proof run of
# 2026-12-13: "cp: cannot create directory '/mise-data': Read-only file system", `$TMPDIR` being empty there). Its step is
# `workflows-stage.sh ARTIFACT`, run here with no `$TMPDIR`, a read-only stub artifact, and stubs of the two checks that
# say where `MISE_DATA_DIR` points.
stage="$here/../../../.github/ci/workflows-stage.sh"
if [ -f "$stage" ]; then
  mkdir -p "$tree/fake/.github/ci" "$tree/fake/test/ci/workflows" "$tree/art/data" || exit 2
  cp "$stage" "$tree/fake/.github/ci/workflows-stage.sh"
  echo hello > "$tree/art/data/marker"
  # a tool an install holds: mise finds an executable only if its file is one (the proof run of 2026-12-13: "No executable
  # found for configured tool: actionlint", the copy having dropped every mode), so the copy keeps the mode and is writable
  printf '#!/bin/sh\nexit 0\n' > "$tree/art/data/tool"
  chmod 555 "$tree/art/data/tool"
  chmod -R a-w "$tree/art"
  for s in test/ci/workflows/run.sh .github/ci/workflows-check.sh; do
    printf '#!/bin/sh\necho "$MISE_DATA_DIR" >> "%s/where"\n[ -f "$MISE_DATA_DIR/marker" ] || exit 7\n[ -x "$MISE_DATA_DIR/tool" ] || exit 8\n[ -w "$MISE_DATA_DIR/marker" ] || exit 9\n' "$tree" > "$tree/fake/$s"
  done
  : > "$tree/where"
  out=$(cd "$tree/fake" && env -u TMPDIR bash .github/ci/workflows-stage.sh "$tree/art" 2>&1); rc=$?
  chmod -R u+w "$tree/art"
  where=$(sort -u "$tree/where")
  if [ $rc -eq 0 ] && [ -n "$where" ] && [ "$(dirname "$(dirname "$where")")" != "/" ] && [ ! -d "$where" ]; then
    echo "ok: the stage copies the tools into a folder of the job's own, and removes it"
  else
    report "the stage's step: exit $rc, data at '$where'"; echo "$out" | sed 's/^/    /'
  fi
else
  report "the stage's step .github/ci/workflows-stage.sh does not exist"
fi
if [[ "$code" == *workflows-stage.sh* && "$code" != *'$TMPDIR/mise-data'* ]]; then
  echo "ok: the pack's workflows stage runs workflows-stage.sh"
else
  report ".drgnx/jobs.toml: the workflows stage must run workflows-stage.sh and name no \$TMPDIR/mise-data"
fi

[ $fail = 0 ] && echo "workflows fixtures: all as expected"
exit $fail
