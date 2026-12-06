#!/bin/sh
# The packages of the Rust runtime's Fedora 45 job (runtime.yml's `linux`: fmt, clippy, tests, conformance, perf) and of
# the timing lane's Rust step (test/timing-rust.sh): the toolchain, git for the checkout and commit-times.sh, and the
# tools the tests run.  setpriv is in util-linux (the fedora image has only util-linux-core; the `sudo` rows and
# draugr's pdeathsig test run it); diffutils for the rows that compare with cmp; curl, tar and xz for nidhogg.sh (curl
# for .github/ci/models.sh too); the Vulkan loader and Mesa's drivers for llvmpipe, the software adapter Hrafn's GPU
# tests run the real shaders on; vttest for the terminal worker's vttest goldens (drgnx-term tests/vttest.rs); the
# Wayland client, xkbcommon and pixman headers that skel and ritari link (crates/ui; pixman: Smithay's pixman renderer);
# gcc-c++ for sattr: mlua builds the Luau VM (luau0-src) from C++. The tools the job pack's stages call
# (.drgnx/jobs.toml): sccache (the compiler cache), cargo-deny (`deny`) and cargo-nextest (`nextest`, pinned; Fedora has
# no package of it); and for the `bundle` stage (xtask/runner-bundle.sh) the musl standard library of the x86_64 target
# (the script checks with readelf, from binutils, that each binary is static; zig, from zig.sh, builds ring's C for musl).
# Containerfile.rust runs it into the prebuilt image; a job without that image (a change to its inputs not yet on
# main) runs it itself.  docs/develop/ci.md, "Prebuilt images"
# Rust is the version in rust-version beside this script (the one place CI names it: .github/ci/rust.sh), never
# Fedora's newest: a Fedora that no longer has it fails here, and moving on is an edit of that file.
set -eu
rust=$(tr -d '[:space:]' < "$(dirname "$0")/rust-version")
dnf -y install git "cargo-$rust" "rust-$rust" gcc "clippy-$rust" "rustfmt-$rust" tar zstd gzip procps-ng util-linux \
  bubblewrap gcc-c++ jq diffutils curl xz vulkan-loader mesa-vulkan-drivers vttest wayland-devel libxkbcommon-devel pixman-devel pkgconf-pkg-config \
  sccache cargo-deny "rust-std-static-x86_64-unknown-linux-musl-$rust"
dnf clean all
rustc -V | grep -q "^rustc $rust " || { echo "rust-packages.sh: rustc is $(rustc -V), not $rust" >&2; exit 1; }
CARGO_HOME=/tmp/cargo-nextest-home cargo install --locked --root /usr/local cargo-nextest@0.9.152
rm -rf /tmp/cargo-nextest-home
