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

[ $fail = 0 ] && echo "workflows fixtures: all as expected"
exit $fail
