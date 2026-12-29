#!/usr/bin/env bash
# Install the developer tools of the CI image with mise (Containerfile.rust, and runtime.yml's fallback for a job with no
# prebuilt image): the Rust toolchain with clippy, rustfmt and the musl targets, sccache, cargo-deny, cargo-nextest and
# zig, each at the exact version in mise.toml and the checksum in mise.lock (`mise install --locked` refuses anything
# else).  mise.sh installs mise first.  Run as root, from any folder.
#
# A job has no mise and no shims: this script makes the toolchain the default of rustup (mise selects one only inside its
# own environment), links every tool into /usr/local/bin, which a job finds whatever PATH and CARGO_HOME it sets, and
# removes mise's downloads and caches.  RUSTUP_HOME (/usr/local/rustup) must be in the job's environment: the image sets
# it with ENV; the fallback adds it to GITHUB_ENV.  docs/develop/ci.md, "The Rust toolchain"
set -eu

here=$(cd "$(dirname "$0")" && pwd)
export MISE_CONFIG_FILE="$here/mise.toml"
export MISE_TRUSTED_CONFIG_PATHS="$here"
export MISE_YES=1
export MISE_DATA_DIR=/opt/mise
export MISE_CACHE_DIR=/tmp/mise-cache
export MISE_STATE_DIR=/tmp/mise-state
export RUSTUP_HOME=/usr/local/rustup
export CARGO_HOME=/usr/local/cargo

# Where the runner mounts its package cache for an image build (Containerfile.rust), mise's downloads go there, so a tool
# is downloaded once per runner (`--locked` checks each against mise.lock).  The link is removed with the other downloads
# below; the cache keeps them.
if [ -d /var/cache/drgnx-build ]; then
  mkdir -p /var/cache/drgnx-build/mise "$MISE_DATA_DIR"
  ln -s /var/cache/drgnx-build/mise "$MISE_DATA_DIR/downloads"
fi

# A download's peer can stand still with no word (the proof run 10f: `rustup toolchain install` sat 20 minutes on three open
# connections to the CDN that sent nothing, and rustup has no read timeout; a curl of the same file stalled at 128 KB for a
# minute and then ran). No event tells a peer that vanished, so mise's own HTTP requests carry a time bound: they give up
# after 2 minutes (`MISE_HTTP_TIMEOUT`). rustup has no download timeout to set; a stalled build is the runner's to retry
# once (its progress guard stops it as `stuck (stall)`, and the hub runs the build again), never this script's.
export MISE_HTTP_TIMEOUT=120
mise install --locked

rust=$(mise current rust)
"$CARGO_HOME/bin/rustup" default "$rust"
for t in cargo rustc rustdoc rustfmt cargo-fmt cargo-clippy clippy-driver rustup; do
  ln -sf "$CARGO_HOME/bin/$t" "/usr/local/bin/$t"
done
sccache=$(mise current aqua:mozilla/sccache)
deny=$(mise current aqua:EmbarkStudios/cargo-deny)
nextest=$(mise current aqua:nextest-rs/nextest/cargo-nextest)
zig=$(mise current zig)
for t in sccache cargo-deny cargo-nextest zig; do
  ln -sf "$(mise which "$t")" "/usr/local/bin/$t"
done

# what the links do not use: mise's downloads, caches and state
for d in "$MISE_DATA_DIR/downloads" "$MISE_CACHE_DIR" "$MISE_STATE_DIR"; do
  if [ -e "$d" ]; then rm -r "$d"; fi
done

# every tool must be the locked version
want() { # NAME VERSION OUTPUT
  case "$3" in *"$2"*) ;; *) echo "mise-tools.sh: $1 is \"$3\", not $2" >&2; exit 1 ;; esac
}
want rustc "$rust" "$(rustc -V)"
want sccache "$sccache" "$(sccache --version)"
want cargo-deny "$deny" "$(cargo-deny --version)"
want cargo-nextest "$nextest" "$(cargo-nextest nextest --version)"
want zig "$zig" "$(zig version)"
for triple in x86_64-unknown-linux-musl aarch64-unknown-linux-musl aarch64-apple-darwin x86_64-apple-darwin; do
  [ -d "$RUSTUP_HOME/toolchains/$rust-$(uname -m)-unknown-linux-gnu/lib/rustlib/$triple" ] ||
    { echo "mise-tools.sh: no standard library for $triple" >&2; exit 1; }
done
echo "mise-tools.sh: $(rustc -V); $(sccache --version); $(cargo-deny --version); $(cargo-nextest nextest --version | head -1); zig $(zig version)"
