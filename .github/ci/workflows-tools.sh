#!/usr/bin/env bash
# The `workflows-tools` artifact's step: install the workflows check's tools (actionlint, zizmor) into OUT/data from the
# committed `mise.lock`, and nothing else (docs/develop/ci.md, "The workflows check"). It never writes or re-resolves a lock
# (`mise lock` looks up provenance at lock time, a host the artifact's allow-list does not hold): that check is
# `workflows-check.sh --lock-check`, run on the desktop by `drgnx-check.sh`'s `workflows` stage, never by the artifact.
# Usage: workflows-tools.sh OUT
set -eu
[ $# -eq 1 ] || { echo "usage: workflows-tools.sh OUT" >&2; exit 2; }
here=$(cd "$(dirname "$0")" && pwd)
cd "$here"
# mise installs from the file in this folder: no other config of the machine or the account is read
export MISE_TRUSTED_CONFIG_PATHS="$here" MISE_YES=1 MISE_CEILING_PATHS="$(cd "$here/../.." && pwd)"
export MISE_DATA_DIR="$1/data"
exec mise install --locked
