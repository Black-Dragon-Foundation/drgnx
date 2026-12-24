# Continuous integration

The Linux checks run on a contributor's or maintainer's own machine through the check script of the repository's
tooling (fmt, clippy, build, tests, conformance, deny). GitHub runs only what it must: the CLA, code scanning, the
documentation book, and a weekly diff of one upstream file. The macOS jobs are being rebuilt as one workflow that the
maintainer starts by hand. No workflow holds a secret that can publish, sign or push; the only secret a workflow reads
is the built-in `GITHUB_TOKEN`.

## What runs on GitHub

| Workflow | When | What |
|---|---|---|
| `CLA` (`.github/workflows/cla.yml`) | a pull request opens, changes or closes; a comment on a pull request | the contributor licence agreement (`CONTRIBUTING.md`). It is the one workflow with privileged triggers (`pull_request_target`, `issue_comment`), so it checks out nothing and runs no shell step; the signatures go to the `cla-signatures` branch |
| `CodeQL` (`.github/workflows/codeql.yml`) | every push to `main`, every pull request to `main`, weekly | code scanning for Rust and the workflows, with GitHub's default queries; test folders (`**/tests/**`, `crates/hub/conformance/`) are left out, since fixed nonces and test uids there are not findings. Inline `#[cfg(test)]` modules cannot be left out by path: their alerts are dismissed as "used in tests". It replaces GitHub's default setup, which takes no configuration |
| `Documentation book` (`.github/workflows/docs-pages.yml`) | a push to `main` or a pull request that changes `docs/`, on demand | builds the book; only a run on `main` publishes it ([The documentation book](#the-documentation-book)) |
| `SBPL upstream` (`.github/workflows/sbpl-upstream.yml`) | weekly (Tuesday), on demand | fetches Codex's Seatbelt base profile over HTTPS (public, no secret) and runs `.github/ci/sbpl-upstream.sh` against gleipnir's `base.sbpl`. A difference fails the run and, on a scheduled run, opens one issue "Codex's Seatbelt base profile changed" (or comments on the open one); the base is pinned to a commit on purpose (`gleipnir.md`), and this says when upstream moved on |
| `macOS live session` (`.github/workflows/macos-live.yml`) | on demand only, started by the maintainer | a live session on a macOS runner for fixing macOS failures test by test: it builds the workspace's tests with `.github/actions/macos-runtime`, packs the grammars, then opens an upterm SSH session that only the maintainer's public SSH keys can enter. No secret, a read-only token, and no push starts it |

Removed in this change: `CI`, `Runtime`, `Test images` and `Reduced tier VM` (their Linux jobs run locally; the macOS
jobs of `Runtime` come back as a workflow of their own), the `sccache` action, and every reference to the retired
retired editor's integration line and its GitHub App. The scripts that
only those workflows used stay under `.github/ci/` until the local replacements are in.

## The dev profile

Every stage that builds the workspace in the dev profile (clippy, build, check, nextest, doctest, xtask, and the conformance shards) builds
one variant of each crate, so a warm folder of the runners' output pool serves them all: the same `CARGO_PROFILE_DEV_DEBUG`
(`line-tables-only`), the same incremental setting and the same cargo features. The workspace `Cargo.toml` sets
`[profile.dev] debug = "line-tables-only"` for the workspace's own crates, so a cargo run outside the runners builds
the same variant, and `[profile.dev.package."*"] debug = false`: the dependencies (`"*"` covers the crates that are not workspace members) carry no
debug information, and the debug information of the workspace's own crates is kept in `.dwo` files beside the objects
(`split-debuginfo = "unpacked"`). A package override wins over the stages' `CARGO_PROFILE_DEV_DEBUG`, so the variable
never gives a dependency debug information back. A backtrace through a dependency names no line, and a debugger cannot step
into dependency code; set `debug = true` for the one package in a local, uncommitted `[profile.dev.package.NAME]` when you
must. A change of this setting changes every dependency unit hash once (one cold build).

### Why a run was cold

The cargo preset runs `build`, `check` and `clippy` with `-v` and drops the `Running` and `Fresh` lines from stderr. The job
log keeps one `Dirty CRATE vVERSION: reason` line for each unit that cargo rebuilt (the file that changed, or the flag or
fingerprint that differed), so a cold run names its cause. A run with no `Dirty` line rebuilt nothing.

## The workspace is built once

`build` is the one stage that compiles the workspace for the tests: a single `cargo build --workspace --all-targets` (the
libraries and binaries are among the targets). A first step of libraries and binaries only made about 200 dependency crates
build a second time, because resolver 2 gives the dependencies of a build that has dev-dependencies other features than those
of a build without them.

`nextest` and `doctest` name `outputs-share = "compiled"`, as `build` does, and start from its folder. The conformance
shards name the same share with `outputs-mode = "scratch"`: they own no folder. Each runs over a view of the folder of the
share whose source is closest to its tree (a layer, or a copy that is removed at the end), and the view is dropped at the
job's end. A follower must have the features and flags of `build` (`--features`, `--locked`, a profile, a target): else
the folder holds units built for other features. The pack's tests in `xtask/tests` (`drgnx_scratch.rs`) check it. In a
scoped check (`nextest=package(x)`) the share of `build` carries the salt of the scope (`scope::share`, the one function
that salts a share), and a scratch artifact takes the salt of the scope of the stage that keeps its share, so it views the
scoped folder and not an empty one.

A view carries the seed's manifest and the mtimes of its sources, and a borrow gives each source equal to the manifest those
mtimes back (docs/develop/sleipnir.md, "Stale mtimes"): a view at an unchanged tree compiles no workspace crate, whichever
checkout holds the files. `clippy` writes metadata only and is of another share. A stage that keeps its folder takes its own
folder only when no folder of the share is closer to its tree, else it copies that one; a copy is a shared read, so any
number of stages copy the folder of `build` at the same time (docs/develop/sleipnir.md, "The output pool").

The conformance rows run in three shards, `conformance-1` to `conformance-3`: each shard runs
`domr --shard K/3 --timings test/conformance/timings.json` (K is the shard's `CONFORMANCE_SHARD`), so each row is in
exactly one shard, balanced by the time of each row, and the three shards run the suite once between them (a shard with no
`--shard`, or with units that no selection narrowed, ran every row: the gate of 2026-12-19 ran all 798 rows three times).
The pipeline `conformance`
runs the three, and the gate needs each one. A row filter on the pipeline, `conformance=GLOB`, goes to every shard: a shard that owns no row of it ends 0 with the note `no row matches`, its `regex:` parser counts the rows from the runner's row lines (`PASS group/name`, `FAIL group/name: why`, `SKIP group/name (why)`; a skipped row is not a run), and the check fails with `no row matches GLOB` when the sum over the shards is 0 (a run with no filter that finds no row at all still fails). `conformance-2=GLOB` names one shard (its share of the rows that match).

A shard runs the binaries that `build` built for its tree, in its scratch view of `build`'s folder; nothing builds them a
second time (the artifact `conformance-bin` did, about 330 s and 11 GB for each tree, and the shards waited for it: the
held-inputs findings of 2026-12-20). The shard's program, `test/jobs/conformance.sh`, works in three steps:

1. It runs `build`'s own cargo command (`cargo build --workspace --all-targets` with the flags its `run` gives before `--`,
   in `build`'s environment and with the same compiler cache). The view is of the folder of the share whose source is
   closest to the tree, which after `build` passed is `build`'s folder of this tree: every unit is fresh and cargo compiles
   nothing. In any other view cargo compiles what differs, so a shard never runs a binary of another tree. The program
   counts the units that were not fresh and prints `conformance: N of M units were not fresh`: 0 is the proof that the view
   was this tree's build (proof run ipf6: shards that compiled the hub ran out of memory, so a count above 0 is a fault to
   report).
2. It builds the plugin fixtures that the `hooks/*` rows install: brokkr's `host` test writes them to
   `target/plugin-fixtures` of the tree.
3. It runs `domr` and the hub from the target folder of step 1. A shard of a whole run (no selection) that ran no row ends
   red with `ran no row`; a skipped row is not a run.

The pack tests `the_conformance_shards_run_the_build_stages_binaries_in_a_view_of_its_folder` and
`the_conformance_shards_run_what_build_compiles` keep this so.

The nested workspaces under `crates/` (`hrista`, the plugin fixtures and template, the fuzz crates) keep the profile of their
own. The `workspaces` stage only runs `cargo clippy` over them, which writes metadata and no debug information, so the setting
changes nothing there (the pack test `drgnx_dev_profile_has_no_debug_for_dependencies` keeps this true).

## Build scope

A filter that names its packages type-checks only those packages. Of drgnx's stages, only `clippy` carries
`scope-from = "nextest"`: a re-check `clippy nextest=package(a) | package(b)` type-checks a and b only, each with every
feature (`--all-features`). The stages `build` and `nextest` have no scope: with each filter they build every test program of
the workspace, and the filter only selects the tests that run.

A pack may give a scope to any stage that compiles. When the check's `nextest=FILTER` says which packages it can select,
`{scope}` in the stage's `run` is `-p A -p B`, and `{scope-features}` holds the `scope-features` of those packages only
(`cargo -p X --features Y/f` fails when `Y` is not selected). Otherwise `{scope}` is `--workspace`.

The rule (`forseti::filterset::packages`) never guesses:
- `package(X)` and `package(=X)` select exactly X.
- `a & b` has the scope of the parts that have one (their intersection); a part with none only narrows it:
  `package(a) & !test(/x/)` is {a}.
- `a | b` has a scope only when each side has one (their union): `package(a) | test(/x/)` has none.
- A negation, `package(~X)`, a glob or a regex, `deps()` and `rdeps()` give no scope. The hub reads no `Cargo.toml`, so it
  cannot list the dependents of a package. Name them: `package(a) | package(b)`.

With no scope such a stage compiles the workspace, and the reply of `jobs check` says "add package(…) to the filter to
build less". A gate (`--role gate`, `jobs green`) and a check with no filter always compile the workspace.

A scoped stage has the stage identity of its packages (the scope is in the entry hash), so a pass or a join of the
workspace stage never answers it, and the reverse. Its pool folder is its own (`outputs-share` gets a suffix from the set),
because it unifies features its own way: each package set costs one more folder in the pool, and the normal eviction
removes the old ones. Where a stage has `scope-features`, only a package with an entry there gets its features; a
dependency that is not in the filter builds with the features that the selected packages ask of it.

## The macOS type-check

The stage `clippy-macos` runs clippy for `aarch64-apple-darwin` and `x86_64-apple-darwin` over `sleipnir`,
`leidangr`, `ratatoskr` and `draugr` (and what they depend on), with every feature (`xtask/apple-clippy.sh`). Nothing is linked and nothing runs, so it says that the macOS
code still type-checks, and no more. Some build scripts compile C for the target (ring), and there is no Apple
toolchain on Linux: zig's C compiler does it, against the macOS headers that zig carries. The CI image holds both
standard libraries (`test/container/mise.toml`). It is a stage of the gate. Run it alone with
`ratatoskr jobs check WORKTREE clippy-macos` for a change to macOS code.

## The workflows check

`tooling/drgnx-check.sh WORKTREE workflows` (a stage of the maintainer's check script; it runs in the check container,
never on a developer laptop) judges every file under `.github/workflows` and `.github/actions`. It runs
`.github/ci/workflows-check.sh`, which has these parts:

- **`actionlint`**: syntax, expressions, and shellcheck over the `run:` steps.
- **`zizmor`** with `--persona auditor` (every audit), offline audits only, so the result never depends on the network
  or on a token. `.github/zizmor.yml` holds the config: every action needs a full commit hash (GitHub's own too), and
  one audit is off, with the reason in the file. There is no ignore entry.
- **`secret`**: any `secrets.NAME` but `secrets.GITHUB_TOKEN`, and `secrets: inherit`, is a finding.
- **`permissions`**: the top-level `permissions:` of a workflow is exactly `contents: read`; each job states the rights
  it needs, each with a comment that says why.
- **`privileged-trigger`**: `pull_request_target` and `issue_comment` appear only in `cla.yml`.
- **`cla`**: `cla.yml` has those two triggers and no others, one job, no `actions/checkout`, no `run:` step, and its
  one `uses:` is the pinned CLA action. This rule replaces a zizmor exemption: zizmor's `dangerous-triggers` and
  `archived-uses` findings for `cla.yml`, and only those, are dropped, because the rule is stricter.

The tools are pinned by exact version in `.github/ci/mise.toml` and by URL and checksum in `.github/ci/mise.lock`;
the script installs them with `mise install --locked` and reads no other mise config. The pack's `workflows-tools`
artifact does only that install (`.github/ci/workflows-tools.sh`); it never runs `mise lock`, whose provenance lookups
need a host the artifact's allow-list does not hold. The pack's `workflows` stage runs `.github/ci/workflows-stage.sh`,
which copies the artifact's data into a folder of the job's own (`mktemp -d`), never to a fixed path: the job's root is
read-only. `workflows-check.sh --lock-check`
fails when `mise.lock` is not what `mise lock` writes for `mise.toml`; it checks the toolchain image's pair
(`test/container/mise.toml` and `mise.lock`) the same way, because the image build (`mise install --locked`) refuses a
lock that does not match its file, and a prebuilt image never shows that. A bump is an edit of `mise.toml` and a new
`mise.lock` made by `mise lock --platform linux-x64,linux-arm64` inside the check container, never by hand.

Exit codes: 0 no finding, 1 a finding (each is one line: `rule: file:line: reason`), 2 a tool error.

The test is `test/ci/workflows/run.sh`: each file under `bad/` must fail by the rule its first line names (`# expect:`),
and `good/minimal.yml` must pass. The stage runs the test first, then the check over the real files, then the lock check.

## The documentation book

The whole of `docs/` is published to GitHub Pages as one book, built with [mdBook](https://rust-lang.github.io/mdBook/)
0.5.4, at `https://black-dragon-foundation.github.io/drgnx/`.

- `docs/SUMMARY.md` is the table of contents, in three parts (Guide, Develop, Standards), with `docs/index.md` as the
  landing page. A new page goes in the file, in the same change.
- `docs/book.toml` configures it: no preprocessors (so `standards/README.md` stays `README.html` and the links to it
  resolve), mdBook's own light and dark themes.
- `.github/workflows/docs-pages.yml` (`Documentation book`) runs on a push to `main` or a pull request that changes
  `docs/` or the workflow, and on demand. Its `build` job fails when a page of `docs/` is not in `SUMMARY.md` (`cargo xtask doc-summary`, the standards rule `page-in-summary`), fetches
  mdBook by version and checksum, and builds the book. Only a run on `main` deploys (`deploy`, with `pages: write` and
  `id-token: write` in that job alone); a pull request builds without deploying, so breakage shows.
- The repository's Pages source is "GitHub Actions" (Settings, Pages).
- To build it here: `mdbook build docs -d FOLDER`.

## Rules for workflows

- Actions are pinned by commit hash with the version in a comment; Dependabot (`.github/dependabot.yml`) proposes
  updates weekly. It opens pull requests only; the maintainer reads and merges each one.
- Every workflow has `permissions: contents: read` at the top and each job states its own rights. Checkouts set
  `persist-credentials: false`.
- No workflow reads a secret but `GITHUB_TOKEN`. No workflow publishes, signs or pushes with a long-lived key.
- No `pull_request_target` or `issue_comment` job checks out or runs pull-request code; `cla.yml` is the one privileged
  workflow.
- `workflows-check.sh` is the judge of these rules; a change to a workflow passes the `workflows` stage first.
