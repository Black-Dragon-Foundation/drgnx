#!/usr/bin/env bash
# The build step of an output-keyed `nextest` stage (`build = [...]`, docs/guide/job-packs.md, "Output keys"): cargo's own
# build of the test programs, and nothing else. The preset's `executables` command then lists the programs and writes the
# binary list and the metadata that the run step reads (`test/jobs/nextest-run.sh`); the hub hashes the programs and keys
# each unit from its view. No test runs here.
# Usage: bash test/jobs/nextest-build.sh [CARGO FLAGS]
set -euo pipefail
exec cargo test --no-run --workspace "$@"
