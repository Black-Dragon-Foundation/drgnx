# The test harness

**The rule.** A test that touches paths or time runs inside a `raun::Sandbox`. No test reads or writes the real home,
the user's install, or real time.

**Doing it right.**

```rust
#[test]
fn saves_the_session() {
    let sb = raun::Sandbox::new();
    save_session(&state)?;                                   // lands under sb.home()
    sb.advance(Duration::from_secs(30));                     // the autosave timer fires, with no real wait
}
```

- `Sandbox::new` makes a temp HOME, points every `stig` directory under it with the `test` profile, and installs a
  virtual clock (`sb.clock()`, `sb.advance(d)`). Dropping it removes the HOME and puts things back.
- `Sandbox::new` also takes every `GIT_*` variable out of the process's environment until the sandbox drops: git reads
  `GIT_DIR`, `GIT_WORK_TREE`, `GIT_INDEX_FILE` and the rest from the environment, a test's child inherits them, and a
  test must never see (or write into) the repository of whoever runs it.
- A test's child process (a compositor to talk to) is started with `raun::proc::TestChild::start(program, args, env)`:
  through `draugr`, with exactly the environment the test gives, its stdout read by `read_line()` (or handed on with `take_stdout()` to a reader of the test's own), and its whole group
  ended and reaped when the value drops.
- Sandboxes of one process take turns; under nextest each test is its own process anyway.
- A fixture project (a repository a check or a fleet row runs on, from `test/fixtures/projects/NAME`) is made only by
  `raun::fixture::stable(name, files)`: a git repository at `<data>/fixtures/NAME` (under the sandbox's data folder in a
  test), never in a temporary folder that goes away with its test. Its history is the same on every machine and run: the
  root commit is empty, named `fixture-NAME`, with author `t`, committer `t` and date 2026-01-01T00:00:00Z, so the project
  id (the root) does not depend on the files; the files are the next commit, with the same fixed names, so the same
  files give the same head. Called again with changed files it adds one commit in place. A row clones it
  (`raun::fixture::clone_to`, no `origin`) and edits the clone, which is the same project. The root of `fixture-rust` is
  `348dc7b4f52f0bc6997d94c0f8edae8520c0cd59`. The hub registers a project by its roots only and keeps no path for it.

**Enforced by:** the sentinel-HOME run, `cargo xtask test-sandbox`: it runs the tests with HOME set to a fresh, empty,
read-only directory and the XDG variables unset, and fails if the tests fail or anything appears in that directory.
With no arguments it runs the clean crates' tests; `--workspace` (or any nextest filter) widens it. Owner: `raun`.
Conformance: `crates/std/raun/tests/conformance.rs`.

**Why.** A unit test once overwrote the user's real board file through a path that fell back to `~`. A test that
can't see the real home can't do that, and a run that watches the home proves none tried.
