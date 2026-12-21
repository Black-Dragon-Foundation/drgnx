#!/usr/bin/env bash
# The `fleet-base` fetch (.drgnx/jobs.toml; nested-containers design, section 4): the fake runners' base image at the
# digest of images.pin, as the OCI archive OUT/base.tar that `fleet.sh up --base-tar` mounts in each runner (its
# fleet-load-base.service loads it, named registry.fedoraproject.org/fedora:45 as the rows look it up). skopeo checks
# every manifest and layer it copies against its digest, so the copy by digest is the check of what came.
#   fleet-base.sh OUT
set -euo pipefail
out=${1:?usage: fleet-base.sh OUT}
here=$(cd "$(dirname "$0")" && pwd)
ref=$(grep -v '^#' "$here/images.pin" | grep -m1 .)
case "$ref" in
  *@sha256:*) ;;
  *) echo "fleet-base.sh: images.pin names no digest: $ref" >&2; exit 2 ;;
esac
mkdir -p "$out"
skopeo copy --quiet "docker://$ref" "oci-archive:$out/base.tar:registry.fedoraproject.org/fedora:45"
echo "fleet-base: $ref -> $out/base.tar"
