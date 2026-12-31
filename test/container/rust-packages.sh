#!/bin/sh
# The Fedora packages of the Rust runtime's Fedora 45 job (runtime.yml's `linux`: fmt, clippy, tests, conformance, perf) and
# of the timing lane's Rust step (test/timing-rust.sh): system packages only.  The developer tools (the Rust toolchain
# with the musl targets, sccache, cargo-deny, cargo-nextest, zig) are not Fedora's: mise installs each at the pinned
# version of mise.toml (mise.sh, mise-tools.sh).  Here: git for the checkout and commit-times.sh, gcc for linking and
# binutils (`readelf`, which xtask/runner-bundle.sh uses to check that each bundled binary is static); setpriv is in
# util-linux (the fedora image has only util-linux-core; the `sudo` rows and draugr's pdeathsig test run it); diffutils for
# the rows that compare with cmp; curl, tar, gzip and xz for mise.sh (curl for .github/ci/models.sh too);
# the Vulkan loader and Mesa's drivers for llvmpipe, the software adapter Hrafn's GPU tests run the real shaders on;
# zsh and fish for the shell-completion tests (heiti tests/complete.rs runs each shell it completes for);
# vttest for the terminal worker's vttest goldens (drgnx-term tests/vttest.rs); ripgrep for the speed rows of the mounted
# view (gleipnir tests/view_mounted.rs); the Wayland client, xkbcommon and pixman
# headers that skel and ritari link (crates/ui; pixman: Smithay's pixman renderer); gcc-c++ for sattr: mlua builds the
# Luau VM (luau0-src) from C++; the FreeType and fontconfig headers that stafr's freetype-rs and
# yeslogic-fontconfig-sys link, and the fonts its tests shape and draw (DejaVu, Noto Sans CJK, Noto Color Emoji,
# JetBrains Mono, Adwaita Sans and Mono).
# Containerfile.rust runs it into the prebuilt image; a job without that image (a change to its inputs not yet on
# main) runs it itself, then mise.sh and mise-tools.sh.  docs/develop/ci.md, "Prebuilt images"
#
# Where the runner mounts its package cache for an image build (/var/cache/drgnx-build; the build holds its lock, see
# Containerfile.rust), dnf keeps its downloads there, so a package is downloaded once per runner, and downloads 20 at a
# time: each request waits 1 to 2 s for its first byte on the desktop's link.  Without that folder (CI's own build, a job
# that runs this script itself) dnf uses its default cache and cleans it, as before.
set -eu
set --
if [ -d /var/cache/drgnx-build ]; then
  set -- --setopt=cachedir=/var/cache/drgnx-build/dnf --setopt=keepcache=1
fi
dnf "$@" --setopt=max_parallel_downloads=20 --setopt=fastestmirror=1 -y install git gcc tar zstd gzip procps-ng util-linux bubblewrap gcc-c++ jq diffutils curl xz vulkan-loader \
  zsh fish mesa-vulkan-drivers vttest ripgrep wayland-devel libxkbcommon-devel pixman-devel pkgconf-pkg-config \
  freetype-devel fontconfig-devel dejavu-sans-fonts dejavu-sans-mono-fonts dejavu-serif-fonts \
  google-noto-sans-cjk-fonts google-noto-color-emoji-fonts jetbrains-mono-fonts-all adwaita-sans-fonts adwaita-mono-fonts
# The system font cache is made against the font folders as they are now: a folder that changed after the package's own
# trigger ran (a later layer, a font file touched) makes fontconfig distrust the cache and write a user cache under HOME,
# which the editor's tests (a gpu run, the dev profile) refuse as a write outside their folders.
fc-cache -f
if [ ! -d /var/cache/drgnx-build ]; then dnf clean all; fi
