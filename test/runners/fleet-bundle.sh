#!/usr/bin/env bash
# The builds that the `fleet-update` stage installs (the `bundle-prev` and `bundle-next` artifacts of .drgnx/jobs.toml):
# the tree SRC built as `drgnx update --from DIR` takes it, by that tree's own xtask/runner-bundle.sh, in BUILD/install.
#   fleet-bundle.sh SRC COMMIT ARCHES BUILD DEPS
# COMMIT is what the build says it is (40 hex digits), ARCHES a comma list, BUILD the artifact's build folder and DEPS the
# crates of SRC's lock (`deps-cargo` for this tree, `deps-prev` for the last release; a copy-on-write layer): the build
# has no network.
set -euo pipefail
src=${1:?usage: fleet-bundle.sh SRC COMMIT ARCHES BUILD DEPS}
commit=${2:?no COMMIT}
arches=${3:?no ARCHES}
build=${4:?no BUILD}
deps=${5:?no DEPS}
[[ $commit =~ ^[0-9a-f]{40}$ ]] || { echo "fleet-bundle: $commit is no full commit id" >&2; exit 2; }
# a copy that can be written: the build's target/ goes into it, and an artifact's files are read-only
mkdir -p "$build/src"
tar -C "$src" --exclude=./target --exclude=./.git -c . | tar -C "$build/src" --no-same-permissions -x
chmod -R u+w "$build/src"
# the crates are the fetch's vendor folder, as hub-grammars uses them
sed "s|^directory = .*|directory = \"$deps/vendor\"|" "$deps/vendor-config.toml" > "$deps/config.toml"
export CARGO_HOME=$deps CARGO_NET_OFFLINE=true DRGNX_BUILD_COMMIT=$commit
cd "$build/src"
bash xtask/runner-bundle.sh --arch "$arches" --install "$build/install"
