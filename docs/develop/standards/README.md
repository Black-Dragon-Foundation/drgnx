# The standards

Every cross-cutting concern of the editor (errors, logging, paths, files, processes, time, concurrency, secrets, the
test harness, commands, keys, settings, prompts, notices, the extension API, and more to come) is a **standard**: one owning crate with one API, lints that reject any other way, a
page here, and a conformance test that drives the API. They are written before feature code, so code starts out
right instead of being migrated later.

## The table

`standards.toml` at the repository root holds one row per standard:

| Field | Meaning |
|---|---|
| `id` | the standard; its page is `docs/develop/standards/<id>.md` |
| `owner` | the one crate that may silence the standard's lints (and that the scanner's rules for it skip) |
| `clippy`, `clippy_types` | paths clippy's `disallowed-methods` / `disallowed-types` reject outside the owner |
| `lints` | clippy lints denied in `[workspace.lints.clippy]` |
| `scan` | the scanner's rule ids |
| `conformance` | the test that drives the API |

`[crates]` marks crates `clean` (no finding; everything enforced) and `ui` (code on the UI thread). It marks `lean` a crate
that the `clippy-lean` check stage builds with its features off (`cargo clippy -p P --all-targets --no-default-features`).
The `clippy` stage runs `--all-features`, so code behind `cfg(not(feature = ..))` is built by no other stage: the rule
`standards/feature-off-built` refuses such code (in `cfg`, `cfg_attr` and `cfg!`) in a crate that is not marked `lean`.
`platform` marks a crate whose conditions on the operating system are all in its platform modules (a `linux`, `darwin` or
`platform` folder or file): the rule `platform/platform-boundary` refuses them anywhere else in such a crate
([platform.md](platform.md)).
`[[layer]]` rows say
what a crate may not depend on, directly or through other workspace crates. A row with `dev = true` also counts the
crate's own dev-dependencies (a test back-edge); the dev-dependencies of its dependencies never count. A row whose
`crate` is not a workspace member is a finding.

## `cargo xtask standards`

- `cargo xtask standards` runs every check and prints one line per finding:
  `file:line: [<id>/<rule>] <message> (docs/develop/standards/<id>.md)`. It exits 1 on a finding in the table or in a
  clean crate. Findings in a crate that is not clean yet are listed with a count; its migration owns them.
- `cargo xtask standards --write` writes the `clippy.toml` files from the table: one in each clean crate (every row's
  paths except the rows it owns), and the root's, which takes the lists once every crate is clean. Never edit them by
  hand; a stale one is a finding. One path is left out, and only where a dependency's macro expands to it: a crate that
  depends on `libfuzzer-sys` has no `std::fs::File::create` in its file (`fuzz_target!` expands to it, and clippy cannot
  tell an external macro's expansion from our code). The scanner reads the same paths from the table and still bans our
  own `File::create` in that crate's source, macro arguments included. The list is `EXTERNAL_EXPANSIONS` in
  `xtask/src/standards/table.rs`.
- Every workspace member and every separate workspace (the root `Cargo.toml`'s `exclude`: the fuzz crates, the plugin
  fixtures and template, hrista) is scanned and marked in `[crates]`. A member must have `[lints] workspace = true`,
  and a separate workspace its own `[lints]` that deny the table's lints (the root's do not reach it).
  The `workspaces` stage, a stage of the gate, runs clippy on each separate workspace.
- A separate workspace's `Cargo.lock` agrees with its manifests (`[standards/nested-lock]`): for its package and each path
  package it reaches, the lock lists the package's version and the dependency names its `Cargo.toml` names. The runner's
  `deps-cargo` fetch vendors from these locks with `--locked`, so a stale one fails a job; the rule reads the files as
  text (no cargo, no network), and cargo makes the lock current. It visits each crate once, however many routes lead to
  it, and reads each manifest once.
- The per-file scan runs on a thread for each processor, and the control-loops rules on a thread beside it. The findings
  are sorted by file and line, so their order does not depend on the threads.
- No Emacs Lisp data (`[standards/no-emacs-era-data]`, a full run only): no tracked `.eld` or `.elc` file, and no `.el`
  file except the grammar fixtures of Hrafn's Emacs Lisp chunker (`crates/hub/hrafn/tests/fixtures/`). Data is TOML.
- A code file has at most 3,000 lines (`[standards/file-size]`, enforced like the other rules in a clean crate): split
  it along its state types.
- No Lisp data file is in the tree (`[standards/no-lisp-data]`, the full run only): a file whose name ends in `.eld` or
  `.elc` is refused wherever it is (`target`, `node_modules` and dot folders are skipped). Every data file is TOML with
  a `schema` number and one typed reader in its owner crate ([settings.md](../settings.md#data-files)). A name that
  only holds `.eld` (`corpus.eld.gz`) passes, and so does an eval corpus row (`.jsonl`) that names an old `.eld` path.
- The shipped settings load (`[standards/setting-facts]`, a full run, and a `--changed` run with
  `settings/defaults.toml` or `crates/hub/hattr/src/facts.rs`): every `[[setting]]` table has a title, a group, a reach, a
  text and a default that fits; the rule reads the file with the product's own reader (`skipan::define_shipped`). And
  each row of the hub's facts has a value in the file, unless the key is in the `UNSET` list of the facts.
- Every page of `docs/` has an entry in the book's table of contents, `docs/SUMMARY.md` (`[standards/page-in-summary]`):
  a full run, and a `--changed` run with a file under `docs/`. `cargo xtask doc-summary` asks this rule alone, for the
  documentation book's workflow.
- `--changed FILE…` (the pre-commit hook) checks those files and costs what the change costs: the table's checks run
  only when a changed file feeds them (`standards.toml`, a `Cargo.toml`, a `clippy.toml`, a `REPLACED.md`,
  `store-map.md`), the scan reads only the crates that hold a changed `.rs` file, and a change of any other file does no
  work. What needs the whole tree (a new `use` of a crate the layers refuse) is the gate's: `cargo xtask standards`
  without `--changed` runs every check on every file. `--commit-msg MSG FILE…` (the commit-msg
  hook) refuses a commit that touches a crate not clean yet unless its subject starts with `migrate`: such a crate
  takes migration commits only.

The checks: the table's rows (owner, page and conformance file exist; scan rules exist; every lint denied; a clean crate
has `[lints] workspace = true`); the generated files; the layers; and, over every `.rs` of every member, the scanner
and the ownership check. The scanner resolves `use … as`, `type` aliases and glob imports within a file and reads
macro arguments; clippy, which resolves paths across files, covers the rest.

## Each crate alone

`cargo check --workspace` unifies features, so a crate whose `test-hooks` feature forgets what its code or tests need
still compiles there. `cargo xtask crate-alone [-p PACKAGE]...` runs `cargo check --locked --all-targets --all-features
-p CRATE` for each member alone and lists the crates that fail with their first errors. Fix such a crate in its own
`[features]` (forward the feature that it needs, as `einherjar`'s `test-hooks` does to `gleipnir/escape-fixture`) and its
`[dev-dependencies]` (a dev-dependency may turn on a feature, as `kvedja` does for `urdr/test-hooks`); never add a crate
only because it turns the feature on. It costs one check per crate, so it runs on the desktop (`xtask=crate-alone`), not
in the gate.

## The fixer

`cargo xtask fix RULE[,RULE] [-p PACKAGE]... [--root DIR] [--dry-run]` rewrites the sites of a rule that the compiler
finds, so that a rule that has thousands of sites is not fixed by hand. The compiler (clippy, with the rule's lints at
`warn`) finds each site; the rule turns each diagnostic into text edits, with `syn` for the context; the engine applies
the edits that do not overlap and checks the tree again.

- **Rounds.** One round: check, edit, check. Rounds go on while a round applies at least one new edit, so a fix that
  goes up a call graph goes as deep as the graph. They end when a check has no site left that a rule edits, or at the
  first round whose edits were all reverted (the next round would find the same sites), or at a safety cap of 30
  rounds; the report says which (`ended`). A rule that has a clippy fix of its own gets
  `cargo clippy --fix` before the first round. `cargo fmt` runs on the changed packages at the end.
- **Every crate in one check.** The check runs with `--keep-going`: a crate that fails does not stop the others, so one
  round sees the sites of every crate whose dependencies build.
- **Unchecked crates make the run incomplete.** rustc never compiles a crate that needs a crate that fails, so its sites
  are never seen. The fixer expects each unit that `--all-targets` checks: the library, each binary and each example in
  the normal mode, and every target with `test = true` or `bench = true` in the test mode (a dev-dependency that fails
  stops only that one). A unit is its target's kind, name and mode; a build script is not one. The report lists every
  package that fails or has an expected unit that the last check did not compile in `not_checked`, with the units;
  then `ended` says "incomplete" and the command exits 1, never "no site left". Fix the failing crate and run the fixer
  again. Code that this target does not compile (`cfg(target_os)`) is outside this check: only its syntax is read.
- **Every edit formats.** Before the check, the tree's rustfmt reads each file the round edits. A group whose edits
  leave code that rustfmt refuses (a blank at a line's end that it cannot lay out again) is reverted and reported, so
  that `cargo fmt` at the end never fails. A file that rustfmt refused before the round is not judged.
- **The tree always compiles.** An edit that makes a new compile error is reverted, and goes into the report. A run on a
  tree that does not compile (apart from the errors a rule is made for) stops. The revert is per group, never the
  whole round:
  - an error at a group's edit reverts that group;
  - an error that no edit meets (a changed signature breaks a caller in another crate) is searched by halves: the
    suspects are the groups of the error's crate first, then the others; the check runs with one half left out, and
    the half that the error goes with is split again, until one group is left. That group is reverted and reported;
    every other group stays. A search of N groups costs about log2(N) checks.
- **Follow-ons.** An error that no rule handles, in a file that also has an error a rule handles, is a follow-on: rustc
  reads the arguments of `write(path, text)` as shifted when the token is missing, and gives an E0277 beside the E0061.
  A follow-on does not stop the run, and it is not counted against a round while its file has a rule error. When the
  file has none left, the follow-on is judged again, as any error the edits may have made: the group that makes it is
  reverted; when no group makes it (it is still there with every group left out), the edits stay. A follow-on is never
  accepted: the report gives each one with its verdict (`resolved` or `left`), and an error left fails the command.
- **One unit, one verdict.** The edits of one site apply together or not at all, in every file they touch. A trait
  method is one unit: when a rule changes the signature of an impl's method, the trait's declaration and every other
  impl of the method in the run's packages change in the same group. The fixer never edits an impl alone. The callers
  then follow in the next round, as the callers of any changed function do.
- **What it never edits.** A span that comes from a macro expansion, and code that this target does not compile
  (`#[cfg(target_os = "macos")]`: clippy never sees it). Both are listed in the report with the rule's pattern's line.
  In code this target does not compile, the `blocking` rule reads the call's text: a call that already passes a
  token's name first (`b`, `b2`, …), an async form, and a helper that takes no token are not listed. A second run on
  the same tree changes nothing.
- **Its own target folder.** The fixer's cargo checks build in `ROOT/target`, whatever `CARGO_TARGET_DIR` the caller
  has: what a check says (which units compiled, which failed) is a fact of that tree, and a folder that another
  workspace shares would mix in the units of a package of the same name and path. A job on the runners has the
  variable set (the output contract); the fixer's own checks, and its tests, do not follow it.
- **The report.** `target/fix-report.json` and the same as text: for each site rewritten the rule, file and line, and
  for each site left the rule, file, line and the reason; each follow-on and its verdict; every error that the last
  check still has, with its file and line. The exit code is 1 when such an error is left, else 0 (always 0 with
  `--dry-run`).
- **The shipped build (`--ship`).** The release build compiles `-p sleipnir -p ferja --bins`, `-p ratatoskr --bin drgnx`
  and `-p drgnx --bin drgnx-editor`, each call alone, so with a feature set of its own: not the workspace's, which the gate's clippy builds
  with `--all-features`. Code under `cfg(not(feature = "test-hooks"))` is compiled there and in no other check, so the
  default run never sees its sites. `fix RULE --ship` runs the same rounds over those three calls (no `-p`; the host
  triple stands for the musl one) and then reports a shipped binary it could not compile. The sites that no check
  compiles are not listed (the default run lists them). Run it after the default run, on a clean tree:
  `fix='blocking,unblock --ship'`. The check script's `ship` stage proves that the tree compiles and lints clean there.
- **Every scope.** The fixer knows two scopes: the workspace with every feature, and the shipped build. A rule that
  names a lint in `Rule::every_scope` (`unblock`: `unused_variables`) edits a site only when the other scope does not
  read it either. The run checks the other scope too, each round, and a site that it compiles and does not report
  (a token that `cfg(feature = "test-hooks")` code reads) stays and goes into the report's `left`. A scope that does
  not compile the package has no say, and a run with `-p` still asks the shipped scope.
- **On the desktop.** `tooling/drgnx-check.sh WT tag=T fix=RULE` runs it in a check container on a clean, committed
  worktree, and the rewritten files come back like those of any run; the report is `.claude/tmp/check/T/fix-report.json`.
  `fix='RULE --dry-run'` changes nothing and gives the counts.
- **The `blocking` rule's edits.** In sync code the call takes the token in scope; without one, the enclosing function
  takes a parameter (a trait method as one unit, above), and its callers follow in the next round. Three cases are
  decided as follows:
  - **An async caller.** A helper that has an async form (`NAME_async`, or the form the concurrency page names)
    becomes that form, awaited, only when the fixer proves two things; it never guesses by name:
    - the form is the callee's own: it is in the same module, impl or trait as the definition that rustc's note
      "defined here" points at, with the same receiver kind (a method's form is a method). A pair of the same names
      elsewhere in the tree (eitri's free `open_path_async` for a method `App::open_path`) proves nothing;
    - the call reaches it as written: a method call reaches a method of the same impl or trait; a path call
      (`eitri::fs::write`, `Type::open`) reaches it when the segment before the name is that module, type or trait
      (or `Self`); a bare call (`write(…)`) reaches it when the call is in the same module, or when one `use` in scope
      imports both names from one path that ends in that module (`use eitri::fs::{write, write_async}`). A glob, a
      rename, `self` or `super` proves nothing.

    Without the proof the site goes on to the blocking class below, or is reported.
    A function of our own with no async form runs on a blocking class:
    `saman::blocking::CLASS.run("NAME", move |b| NAME(b, …)).await?`, where the call was followed by `?` (the class
    call adds one more `Result`). The class is taken from the helpers that the callee reaches (its body, and the
    bodies of the functions it gives its token to, three calls deep): `eitri` is `FS`; git (`draugr::git`,
    `git_program`, a `git` or `git_at` call, `gix`) is `GIT`; a store open (`urdr::open_store`, `Store::spawn`,
    `rusqlite`) is `SQLITE`. No class, more than one class, or a call not followed by `?`: the site is reported.
    The class call is written only where it compiles by construction; else the site is reported with the reason:
    - the first `?` passes a `villa::Error` on, so the caller is an async function whose error converts from it:
      `villa::Result<T>`, `Result<T>` with `use villa::Result`, `Result<T, villa::Error>`, or `Result<T, E>` where the
      workspace has `impl From<villa::Error> for E`. A call in an async block or an async closure is reported (the
      error type of its `?` is not written down);
    - the closure is `move` and `'static`, so the call captures no borrow: no parameter of the caller that is a
      reference, has a lifetime, or is `impl` or `dyn`, and not `self` of a `&self` method.
  - **A path-form call of a method** (`Trait::m(self, …)`, `Type::m(x, …)`). The token goes after the receiver, as in
    the method's signature: `Git::blobs(self, b, root, paths)`. An associated function (`Settings::open(files, link)`)
    takes it first. The compiler's note on the callee ("method defined here", "associated function defined here")
    decides which; a type of the same name elsewhere never does.
  - **Arguments on the next line.** A token put before arguments that start on the next line is followed by `,` alone,
    never by a blank at the line's end.
  - **A name that is taken.** The token's name is `b`, or the first of `b2`, `b3`, … that no parameter or binding of
    the function already uses; the same for the closure of a root's `saman::entry` and of a class call. An unused
    token is `_` and that name, and it loses the `_` when a call starts to use it.
- **Rules.** `blocking` (the `&Blocking` token, [concurrency](concurrency.md)). `paths` (the blocking-IO lint): a
  call of a banned `std` function (`clippy::disallowed_methods`) becomes the owner's token form (`std::fs::remove_file(p)`
  becomes `eitri::fs::remove_file(p)`, `h.join()` becomes `saman::join(h)`, `rx.recv()` becomes `saman::recv(&rx)`), the
  import it leaves unused goes, and a `&` that a receiver does not need goes; run it with `blocking`
  (`fix=paths,blocking`) so the new call takes the token or its async form. A banned function that is not called is
  reported. A new rule is one file in
  `xtask/src/fix/rules/` and a fixture in `xtask/tests/fix/`; a rule never edits what it cannot prove, it reports.

## No allowlist

`#[allow(...)]` or `#[expect(...)]` of a standard's lint, of a lint group that holds one (`clippy::all`, `style`,
`restriction`) or of `warnings` is a finding anywhere but in that standard's owner. No row of the table ever names a
site outside its owner. Code that cannot meet a standard yet sits in a crate that is not clean, and is migrated.

## The pages

[errors](errors.md) · [logging](logging.md) · [paths](paths.md) · [files](files.md) · [processes](processes.md) · [sockets](sockets.md) · [seccomp-listener](seccomp-listener.md) · [watch](watch.md) ·
[time](time.md) · [concurrency](concurrency.md) · [data-hygiene](data-hygiene.md) · [test-harness](test-harness.md) ·
[commands](commands.md) · [keys](keys.md) · [settings](settings.md) · [prompts](prompts.md) · [attention](attention.md) ·
[api-versioning](api-versioning.md) · [ui-reactivity](ui-reactivity.md) · [lists-views](lists-views.md) ·
[accessibility](accessibility.md) · [state](state.md) (one owner, one writer for each lifecycle) ·
[store](store.md) (how a store is opened and who writes which table, owner `urdr`; the generated
[store map](../store-map.md)) · [memory given back](memory-given-back.md) (a large work gives its memory back)
