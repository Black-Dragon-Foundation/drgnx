#!/usr/bin/env bash
# The `workflows` stage's step (`.drgnx/jobs.toml`): the check on the job's tree, with the tools of the `workflows-tools`
# artifact. Run from the tree's root, with the artifact's folder as the one argument.
#
# The artifact is read-only and mise writes into its data folder, so the data is copied into a folder of the job's own
# (`mktemp -d`: `$TMPDIR`, else the container's `/tmp`), never to a fixed path: the job's root is read-only
# ("cp: cannot create directory '/mise-data'", the proof run of 2026-12-13, where `$TMPDIR` was empty).
# Usage: workflows-stage.sh ARTIFACT
set -u
[ $# -eq 1 ] || { echo "usage: workflows-stage.sh ARTIFACT" >&2; exit 2; }
work=$(mktemp -d) || exit 2
rc=0
cp -R --no-preserve=mode "$1/data" "$work/mise-data" || rc=$?
if [ $rc -eq 0 ]; then
  export MISE_DATA_DIR="$work/mise-data"
  bash test/ci/workflows/run.sh && bash .github/ci/workflows-check.sh || rc=$?
fi
rm -r "$work"
exit $rc
