#!/usr/bin/env bash
# rust-version.sh [MISE_TOML]: print the pinned Rust version, read from the `rust` line of test/container/mise.toml (or of
# MISE_TOML), the one place that names it.  Both CI readers use it: rust.sh (the rustup jobs) and run-checks.sh (check 9).
# The line is `rust = "1.100.0"` or an inline table with `version = "1.100.0"`; anything but an exact x.y.z (or a
# missing line) is an error, never a guess.  `rust-version.sh --self-test` checks the reader against sample files.
# docs/develop/ci.md, "The Rust toolchain"
set -eu

HERE=$(cd "$(dirname "$0")" && pwd)

# the version in the file $1: one line, or a message on stderr and status 1
read_version() {
  local line v
  line=$(sed -n 's/^rust[[:space:]]*=[[:space:]]*\(.*\)$/\1/p' "$1" | sed -n 1p) || return 1
  case $line in
    '"'*) v=${line#\"}; v=${v%%\"*} ;;
    '{'*) v=$(printf '%s\n' "$line" | sed -n 's/.*[{,][[:space:]]*version[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p') ;;
    *) v="" ;;
  esac
  case $v in
    [0-9]*.[0-9]*.[0-9]*) ;;
    *) echo "rust-version.sh: no exact Rust version (x.y.z) on the \`rust\` line of $1" >&2; return 1 ;;
  esac
  case $v in *[!0-9.]*) echo "rust-version.sh: \"$v\" in $1 is not x.y.z" >&2; return 1 ;; esac
  printf '%s\n' "$v"
}

if [ "${1:-}" = --self-test ]; then
  d=$(mktemp -d "${TMPDIR:-/tmp}/rust-version-test.XXXXXX")
  trap 'rm -r "$d"' EXIT
  fails=0
  # expect WANT NAME CONTENT: WANT is the version, or `error` for a refusal
  expect() {
    printf '%b' "$3" > "$d/$2.toml"
    got=$(read_version "$d/$2.toml" 2>/dev/null) || got=error
    [ "$got" = "$1" ] || { echo "rust-version.sh self-test FAIL: $2 => \"$got\", want \"$1\""; fails=$((fails + 1)); }
  }
  expect 1.100.0 table '[tools]\nrust = { version = "1.100.0", profile = "minimal", targets = "x" }\nzig = "0.17.0"\n'
  expect 1.100.0 plain '[tools]\nrust = "1.100.0"\n'
  expect 1.95.1 table-late '[tools]\nrust = { profile = "minimal", version = "1.95.1" }\n'
  expect error moving '[tools]\nrust = "stable"\n'
  expect error short '[tools]\nrust = "1.100"\n'
  expect error missing '[tools]\nzig = "0.17.0"\n'
  expect error no-version '[tools]\nrust = { profile = "minimal" }\n'
  # the repository's own file names a version
  v=$(read_version "$HERE/../../test/container/mise.toml") || { echo "rust-version.sh self-test FAIL: test/container/mise.toml"; fails=$((fails + 1)); }
  if [ "$fails" -eq 0 ]; then echo "rust-version.sh self-test: ok (${v:-?})"; exit 0; fi
  exit 1
fi

read_version "${1:-$HERE/../../test/container/mise.toml}"
