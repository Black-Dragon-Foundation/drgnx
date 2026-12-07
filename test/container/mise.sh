#!/usr/bin/env bash
# Install the pinned mise for the CI image (Containerfile.rust): the one tool that mise cannot install itself.  mise then
# installs every developer tool named in mise.toml (mise-tools.sh).
# Usage: mise.sh
#
# The release tarball's sha256 is checked before anything is unpacked.  The values are the ones in the release's own
# published SHASUMS256.txt (https://github.com/jdx/mise/releases/download/v2026.12.4/SHASUMS256.txt); bump MISE_VERSION
# and both sha256 lines together, from that file of the new release.  The binary goes to /usr/local/bin/mise.
set -eu

MISE_VERSION=v2026.12.4
MISE_URL=https://github.com/jdx/mise/releases/download

arch=$(uname -m)
case "$arch" in
  x86_64)  name=mise-$MISE_VERSION-linux-x64.tar.gz
           sha=6f3fd79e95ef42069f7e4b0508a2d41d4f881ed5249b4d8dd9e26330310c828b ;;
  aarch64) name=mise-$MISE_VERSION-linux-arm64.tar.gz
           sha=53ba2d5404d24c1550c00c6d86efee3e584cdf8290cbd0457047444e140ed03a ;;
  *) echo "usage: mise.sh (x86_64 or aarch64 Linux only, not $arch)" >&2; exit 2 ;;
esac

work=$(mktemp -d "${TMPDIR:-/tmp}/mise.XXXXXX")
trap 'rm -r "$work"' EXIT

curl -fsSL --connect-timeout 30 --max-time 600 --retry 3 -o "$work/$name" "$MISE_URL/$MISE_VERSION/$name"
got=$(sha256sum "$work/$name" | cut -d' ' -f1)
[ "$got" = "$sha" ] || { echo "mise.sh: $name is not the pinned file (sha256 $got, expected $sha)" >&2; exit 1; }

tar -xzf "$work/$name" -C "$work"
install -m 0755 "$work/mise/bin/mise" /usr/local/bin/mise
echo "mise.sh: $(mise --version) installed"
