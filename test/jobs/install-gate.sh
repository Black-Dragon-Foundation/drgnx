#!/usr/bin/env bash
# The `bundle` stage's program (in the gate; test/runner-state/README.md): the runner bundle of each architecture a
# release ships, then the install gate over this machine's own. The gate row (leidangr's
# `runners::registry::install_gate`) copies the bundle with the hub's own copy code into a runner folder that holds the
# last release's state files, starts the copied `serve` on it over pipes, checks that it reads every state file, and
# starts each helper once. Then it starts the last release's `serve` on the folder the new one used: that bundle is the
# runner's installed one, which the stage asks for as the runner feature `installed-bundle` (the runner sets
# DRGNX_TEST_INSTALLED_BUNDLE). Without it the row fails.
set -euo pipefail

bash xtask/runner-bundle.sh --arch x86_64,aarch64

# a job's own variable never starts with DRGNX_ (the runner refuses it): the test variables are exported here
export DRGNX_TEST_BUNDLES="$PWD/target/bundle" DRGNX_TEST_RUNNER_STATE="$PWD/test/runner-state/root"
exec cargo nextest run --locked -p leidangr --lib --run-ignored only --no-fail-fast --retries 0 \
  -E 'test(/install_gate::/)'
