//! `cargo xtask standards` against a fixture workspace (fixtures/ws): one planted violation per rule, each shown
//! rejected, and the owner's silencing shown accepted. Each test runs the xtask binary on its own copy of the fixture.

use std::path::Path;

use stofn::proc::Command;

/// TEXT as the whole file at PATH, through the files standard's owner.
fn put(b: &saman::Blocking, path: impl AsRef<Path>, text: impl AsRef<[u8]>) -> std::io::Result<()> {
    eitri::fs::write(b, path, text)
}

/// The file at PATH as text, through the files standard's owner.
fn get(b: &saman::Blocking, path: impl AsRef<Path>) -> std::io::Result<String> {
    eitri::fs::read_to_string(b, path)
}

fn copy(b: &saman::Blocking, from: &Path, to: &Path) {
    eitri::fs::create_dir_all(b, to).unwrap();
    for e in eitri::fs::read_dir(b, from).unwrap().flatten() {
        let (src, dst) = (e.path(), to.join(e.file_name()));
        if eitri::fs::is_dir(b, &src) {
            copy(b, &src, &dst);
        } else {
            eitri::fs::copy(b, &src, &dst).unwrap();
        }
    }
}

/// A fresh copy of the fixture, its clippy.toml files written (`--write`).
fn fixture(b: &saman::Blocking) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    copy(
        b,
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ws"),
        dir.path(),
    );
    run(b, dir.path(), &["--write"]);
    dir
}

/// The exit code and stdout of `xtask standards --root DIR ARGS`.
fn run(b: &saman::Blocking, dir: &Path, args: &[&str]) -> (i32, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_xtask"))
        .arg("standards")
        .arg("--root")
        .arg(dir)
        .args(args)
        .output(b)
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr);
    (out.status.code().unwrap_or(-1), format!("{stdout}{stderr}"))
}

fn lines<'a>(out: &'a str, file: &str, tag: &str) -> Vec<&'a str> {
    out.lines()
        .filter(|l| l.starts_with(&format!("{file}:")) && l.contains(tag))
        .collect()
}

#[test]
fn table_row_missing_doc_fails() {
    saman::entry(|b| {
    let ws = fixture(b);
    eitri::fs::remove_file(b, ws.path().join("docs/develop/standards/logging.md")).unwrap();
    let (code, out) = run(b, ws.path(), &[]);
    assert_eq!(code, 1, "{out}");
    assert!(
        out.contains("standards.toml:1: [standards/table] `logging`: its doc page docs/develop/standards/logging.md is missing"),
        "{out}"
    );
}).unwrap();
}

#[test]
fn allow_outside_owner_fails() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (code, out) = run(b, ws.path(), &[]);
        assert_eq!(code, 1, "{out}");
        let allows = lines(&out, "crates/bad/src/allow.rs", "/allow]");
        // the allow of disallowed_methods, and the expect of print_stdout inside a cfg_attr
        assert_eq!(allows.len(), 2, "{out}");
        assert!(allows[1].contains("[logging/allow]"), "{out}");
    })
    .unwrap();
}

#[test]
fn allow_inside_owner_passes() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (_, out) = run(b, ws.path(), &[]);
        assert!(out.contains("enforced finding(s)"), "{out}");
        // the fixture `outside_writer.rs` is a deliberate store-rule finding in the owner's crate
        assert!(
            !out.lines().any(|l| l.starts_with("crates/owner/")
                && !l.starts_with("crates/owner/src/outside_writer.rs:")),
            "{out}"
        );
        assert!(
            !out.lines().any(|l| l.starts_with("crates/villa/")),
            "{out}"
        );
    })
    .unwrap();
}

#[test]
fn string_error_in_pub_fn_fails() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (code, out) = run(b, ws.path(), &[]);
        assert_eq!(code, 1, "{out}");
        let hits = lines(
            &out,
            "crates/bad/src/strings.rs",
            "[errors/no-string-error]",
        );
        // `pub fn f`, not the private one
        assert_eq!(hits.len(), 1, "{out}");
        assert!(hits[0].starts_with("crates/bad/src/strings.rs:1:"), "{out}");
        assert!(
            hits[0].ends_with("(docs/develop/standards/errors.md)"),
            "{out}"
        );
    })
    .unwrap();
}

#[test]
fn let_underscore_result_fails() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (code, out) = run(b, ws.path(), &[]);
        assert_eq!(code, 1, "{out}");
        let hits = lines(
            &out,
            "crates/bad/src/underscore.rs",
            "[errors/no-let-underscore-result]",
        );
        assert_eq!(hits.len(), 1, "{out}");
        assert!(
            hits[0].starts_with("crates/bad/src/underscore.rs:2:"),
            "{out}"
        );
    })
    .unwrap();
}

#[test]
fn lint_catches_reexport_and_alias() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (code, out) = run(b, ws.path(), &[]);
        assert_eq!(code, 1, "{out}");
        // `C::new` through `use … as`, `Command::new` through a glob, and one inside `vec![…]`
        let paths = lines(
            &out,
            "crates/bad/src/alias.rs",
            "[processes/disallowed-path]",
        );
        let at: Vec<&str> = paths.iter().map(|l| l.split(':').nth(1).unwrap()).collect();
        assert_eq!(at, ["6", "14", "19"], "{out}");
        // `type R<T> = Result<T, String>`
        assert_eq!(
            lines(&out, "crates/bad/src/alias.rs", "[errors/no-string-error]").len(),
            1,
            "{out}"
        );
    })
    .unwrap();
}

#[test]
fn layer_violation_fails() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (code, out) = run(b, ws.path(), &[]);
        assert_eq!(code, 1, "{out}");
        assert!(
            out.contains(
                "crates/app/Cargo.toml:7: [standards/layer] `app` may not depend on `glitnir`"
            ),
            "{out}"
        );
    })
    .unwrap();
}

/// A layer row for `reactive` (which depends on nothing) and a dev-dependency of `reactive` on `glitnir`.
fn reactive_with_dev_dep_on_glitnir(b: &saman::Blocking, ws: &Path, row: &str) {
    let manifest = ws.join("crates/reactive/Cargo.toml");
    let mut text = get(b, &manifest).unwrap();
    text.push_str("\n[dev-dependencies]\nglitnir = { path = \"../glitnir\" }\n");
    put(b, &manifest, text).unwrap();
    let table = ws.join("standards.toml");
    let mut text = get(b, &table).unwrap();
    text.push_str(row);
    put(b, &table, text).unwrap();
}

/// Two files that break `no-env-home` (the fixture's `home.rs` does) under `crates/bad/src/gone/`.
fn gone_folder(b: &saman::Blocking, ws: &Path) -> std::path::PathBuf {
    let dir = ws.join("crates/bad/src/gone");
    eitri::fs::create_dir_all(b, &dir).unwrap();
    let home = get(b, ws.join("crates/bad/src/home.rs")).unwrap();
    put(b, dir.join("a.rs"), &home).unwrap();
    put(b, dir.join("b.rs"), &home).unwrap();
    dir
}

#[test]
fn a_folder_with_replaced_md_is_not_scanned() {
    saman::entry(|b| {
        let ws = fixture(b);
        let dir = gone_folder(b, ws.path());
        let (_, out) = run(b, ws.path(), &[]);
        assert!(
            !lines(&out, "crates/bad/src/gone/a.rs", "[").is_empty(),
            "{out}"
        );
        put(b, dir.join("REPLACED.md"), "# Replaced: not compiled\n").unwrap();
        let (_, out) = run(b, ws.path(), &[]);
        assert!(
            lines(&out, "crates/bad/src/gone/a.rs", "[").is_empty(),
            "{out}"
        );
        assert!(
            lines(&out, "crates/bad/src/gone/b.rs", "[").is_empty(),
            "{out}"
        );
        assert!(
            !lines(&out, "crates/bad/src/home.rs", "[").is_empty(),
            "{out}"
        );
    })
    .unwrap();
}

#[test]
fn replaced_md_with_files_skips_only_the_listed_files() {
    saman::entry(|b| {
        let ws = fixture(b);
        let dir = gone_folder(b, ws.path());
        put(
            b,
            dir.join("REPLACED.md"),
            "# Replaced: not compiled\nfiles: a.rs   # b.rs stays\n",
        )
        .unwrap();
        let (_, out) = run(b, ws.path(), &[]);
        assert!(
            lines(&out, "crates/bad/src/gone/a.rs", "[").is_empty(),
            "{out}"
        );
        assert!(
            !lines(&out, "crates/bad/src/gone/b.rs", "[").is_empty(),
            "{out}"
        );
    })
    .unwrap();
}

#[test]
fn layer_dev_dependency_back_edge_fails_with_dev_true() {
    saman::entry(|b| {
        let ws = fixture(b);
        reactive_with_dev_dep_on_glitnir(
            b,
            ws.path(),
            "\n[[layer]]\ncrate = \"reactive\"\nmay_not_depend = [\"glitnir\"]\ndev = true\n",
        );
        let (code, out) = run(b, ws.path(), &[]);
        assert_eq!(code, 1, "{out}");
        let found = lines(&out, "crates/reactive/Cargo.toml", "[standards/layer]");
        assert_eq!(found.len(), 1, "{out}");
        assert!(
            found[0].contains("`reactive` may not depend on `glitnir`"),
            "{out}"
        );
    })
    .unwrap();
}

#[test]
fn layer_ignores_dev_dependencies_without_dev_true() {
    saman::entry(|b| {
        let ws = fixture(b);
        reactive_with_dev_dep_on_glitnir(
            b,
            ws.path(),
            "\n[[layer]]\ncrate = \"reactive\"\nmay_not_depend = [\"glitnir\"]\n",
        );
        let (_, out) = run(b, ws.path(), &[]);
        assert!(
            lines(&out, "crates/reactive/Cargo.toml", "[standards/layer]").is_empty(),
            "{out}"
        );
    })
    .unwrap();
}

#[test]
fn layer_row_naming_a_missing_crate_fails() {
    saman::entry(|b| {
        let ws = fixture(b);
        let table = ws.path().join("standards.toml");
        let mut text = get(b, &table).unwrap();
        text.push_str("\n[[layer]]\ncrate = \"ghost\"\nmay_not_depend = [\"glitnir\"]\n");
        put(b, &table, text).unwrap();
        let (code, out) = run(b, ws.path(), &[]);
        assert_eq!(code, 1, "{out}");
        assert!(
            out.contains("[standards/table] [[layer]] `ghost` is not a workspace crate"),
            "{out}"
        );
    })
    .unwrap();
}

#[test]
fn cli_out_is_the_only_printer() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (code, out) = run(b, ws.path(), &[]);
        assert_eq!(code, 1, "{out}");
        assert_eq!(
            lines(&out, "crates/bad/src/print.rs", "[logging/no-print]").len(),
            1,
            "{out}"
        );
    })
    .unwrap();
}

#[test]
fn env_home_literal_fails() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (code, out) = run(b, ws.path(), &[]);
        assert_eq!(code, 1, "{out}");
        assert_eq!(
            lines(&out, "crates/bad/src/home.rs", "[paths/no-env-home]").len(),
            1,
            "{out}"
        );
    })
    .unwrap();
}

#[test]
fn blocking_recv_on_ui_fails() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (code, out) = run(b, ws.path(), &[]);
        assert_eq!(code, 1, "{out}");
        // the blocking recv only: not the awaited one, not try_recv
        let hits = lines(
            &out,
            "crates/uiapp/src/lib.rs",
            "[concurrency/no-blocking-recv-on-ui]",
        );
        assert_eq!(hits.len(), 1, "{out}");
        assert!(hits[0].starts_with("crates/uiapp/src/lib.rs:2:"), "{out}");
    })
    .unwrap();
}

#[test]
fn derive_debug_on_token_type_fails_scan() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (code, out) = run(b, ws.path(), &[]);
        assert_eq!(code, 1, "{out}");
        // ApiToken; not WrappedToken (every field a Secret), not PlainKey (no Debug), not CacheKey (numbers only)
        let hits = lines(
            &out,
            "crates/bad/src/secret.rs",
            "[data-hygiene/secret-has-redact]",
        );
        assert_eq!(hits.len(), 1, "{out}");
        assert!(hits[0].contains("`ApiToken`"), "{out}");
    })
    .unwrap();
}

#[test]
fn generated_clippy_config_is_checked() {
    saman::entry(|b| {
        let ws = fixture(b);
        let bad = get(b, ws.path().join("crates/bad/clippy.toml")).unwrap();
        let owner = get(b, ws.path().join("crates/owner/clippy.toml")).unwrap();
        assert!(bad.contains("std::process::Command::new"), "{bad}");
        // the owner's own rows are not in its file
        assert!(!owner.contains("std::process::Command::new"), "{owner}");
        put(
            b,
            ws.path().join("crates/bad/clippy.toml"),
            "disallowed-methods = []\n",
        )
        .unwrap();
        let (code, out) = run(b, ws.path(), &[]);
        assert_eq!(code, 1, "{out}");
        assert!(
            out.contains("crates/bad/clippy.toml:1: [standards/clippy-config]"),
            "{out}"
        );
    })
    .unwrap();
}

/// The guard types of `[concurrency.await_holding]` are in the generated clippy.toml of every crate (the owner's too: no
/// crate is excepted) and of the root.
#[test]
fn await_holding_types_are_in_every_generated_clippy_config() {
    saman::entry(|b| {
        let ws = fixture(b);
        for f in [
            "clippy.toml",
            "crates/owner/clippy.toml",
            "crates/bad/clippy.toml",
        ] {
            let text = get(b, ws.path().join(f)).unwrap();
            let list = text
                .split("await-holding-invalid-types")
                .nth(1)
                .unwrap_or_default();
            assert!(
                list.contains("path = \"tokio::sync::MutexGuard\""),
                "{f}: {text}"
            );
            assert!(list.contains("path = \"owner::Held\""), "{f}: {text}");
        }
    })
    .unwrap();
}

/// A crate that depends on libfuzzer-sys has `std::fs::File::create` out of its generated clippy.toml, because the
/// macro of that crate expands to it and clippy cannot tell the expansion from our code; no other path, and no other
/// crate, loses anything. The scanner still bans our own `File::create` inside `fuzz_target!`.
#[test]
fn a_fuzz_crate_drops_only_file_create_from_its_clippy_config() {
    saman::entry(|b| {
        let ws = fixture(b);
        let fuzzy = get(b, ws.path().join("crates/fuzzy/clippy.toml")).unwrap();
        let bad = get(b, ws.path().join("crates/bad/clippy.toml")).unwrap();
        assert!(
            !fuzzy.contains("path = \"std::fs::File::create\""),
            "{fuzzy}"
        );
        assert!(fuzzy.contains("is not listed"), "{fuzzy}");
        // every other path stays
        assert!(fuzzy.contains("std::process::Command::new"), "{fuzzy}");
        assert!(fuzzy.contains("std::fs::OpenOptions::open"), "{fuzzy}");
        // a crate without the dependency keeps File::create
        assert!(bad.contains("path = \"std::fs::File::create\""), "{bad}");
        assert!(!bad.contains("is not listed"), "{bad}");
    })
    .unwrap();
}

#[test]
fn file_create_in_a_fuzz_target_still_fails_the_scan() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (code, out) = run(b, ws.path(), &[]);
        assert_eq!(code, 1, "{out}");
        let hits = lines(&out, "crates/fuzzy/src/lib.rs", "[files/disallowed-path]");
        assert_eq!(hits.len(), 1, "{out}");
        assert!(hits[0].starts_with("crates/fuzzy/src/lib.rs:2:"), "{out}");
    })
    .unwrap();
}

#[test]
fn changed_scans_only_the_named_files() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (code, out) = run(b, ws.path(), &["--changed", "crates/bad/src/print.rs"]);
        assert_eq!(code, 1, "{out}");
        assert!(out.contains("crates/bad/src/print.rs:2:"), "{out}");
        assert!(!out.contains("crates/bad/src/alias.rs"), "{out}");
    })
    .unwrap();
}

/// A store's record types are in its owner's crate, which a change need not touch: a `--changed` run finds them there,
/// and refuses an untyped field in them all the same.
#[test]
fn changed_reads_a_stores_records_in_a_crate_it_does_not_touch() {
    saman::entry(|b| {
        let ws = fixture(b);
        let table = ws.path().join("standards.toml");
        let mut text = get(b, &table).unwrap();
        text.push_str(
            "\n[[store]]\nname = \"s\"\nowner = \"owner\"\nclass = \"source\"\nwriters = []\nversion = \"v\"\n\
             restart = \"r\"\nrecords = [\"Job\"]\n",
        );
        put(b, &table, text).unwrap();
        let lib = ws.path().join("crates/owner/src/lib.rs");
        let owned = get(b, &lib).unwrap();
        // a changed file of another crate, with nothing to find in it
        put(b, ws.path().join("crates/app/src/clean.rs"), "pub fn nothing() {}\n").unwrap();
        let changed = ["--changed", "crates/app/src/clean.rs"];
        put(b, &lib, format!("{owned}\npub struct Job {{\n    pub name: u32,\n}}\n")).unwrap();
        let (code, out) = run(b, ws.path(), &changed);
        assert_eq!(code, 0, "{out}");
        put(b, &lib, format!("{owned}\npub struct Job {{\n    pub raw: serde_json::Value,\n}}\n")).unwrap();
        let (code, out) = run(b, ws.path(), &changed);
        assert_eq!(code, 1, "{out}");
        assert!(out.contains("`Job.raw` is a `serde_json::Value`"), "{out}");
    })
    .unwrap();
}

#[test]
fn commit_msg_freezes_a_crate_not_clean() {
    saman::entry(|b| {
        let ws = fixture(b);
        let table = ws.path().join("standards.toml");
        let text = get(b, &table).unwrap();
        put(
            b,
            &table,
            text.replace("bad = { clean = true }", "bad = {}"),
        )
        .unwrap();
        let msg = ws.path().join("MSG");
        put(b, &msg, "bad: a feature\n").unwrap();
        let file = "crates/bad/src/print.rs";
        let (code, out) = run(b, ws.path(), &["--commit-msg", msg.to_str().unwrap(), file]);
        assert_eq!(code, 1, "{out}");
        assert!(out.contains("touches bad, not clean yet"), "{out}");
        put(b, &msg, "migrate(bad): prints through the owner\n").unwrap();
        assert_eq!(
            run(b, ws.path(), &["--commit-msg", msg.to_str().unwrap(), file]).0,
            0
        );
        put(b, &msg, "owner: a feature\n").unwrap();
        assert_eq!(
            run(
                b,
                ws.path(),
                &[
                    "--commit-msg",
                    msg.to_str().unwrap(),
                    "crates/owner/src/lib.rs"
                ]
            )
            .0,
            0
        );
    })
    .unwrap();
}

/// A member that takes no workspace lints is a finding, marked or not; so is a separate workspace (listed in the
/// root's `exclude`) that takes none of its own.
#[test]
fn a_member_without_the_workspace_lints_fails() {
    saman::entry(|b| {
    let ws = fixture(b);
    let dir = ws.path().join("crates/unmarked");
    eitri::fs::create_dir_all(b, dir.join("src")).unwrap();
    put(
        b,
        dir.join("Cargo.toml"),
        "[package]\nname = \"unmarked\"\nversion.workspace = true\nedition.workspace = true\n",
    )
    .unwrap();
    put(b, dir.join("src/lib.rs"), "").unwrap();
    let root = ws.path().join("Cargo.toml");
    let text = get(b, &root).unwrap();
    put(
        b,
        &root,
        text.replace(
            "\"crates/uiapp\",",
            "\"crates/uiapp\",\n    \"crates/unmarked\",",
        ),
    )
    .unwrap();
    let (code, out) = run(b, ws.path(), &[]);
    assert_eq!(code, 1, "{out}");
    assert!(
        out.contains("crates/unmarked/Cargo.toml:1: [standards/table] `unmarked` must have `[lints] workspace = true`"),
        "{out}"
    );
}).unwrap();
}

/// A separate workspace (the root's `exclude`: the fuzz crates, the plugin fixtures) is scanned like a member, and its
/// manifest must take lints of its own.
#[test]
fn a_separate_workspace_is_scanned_and_takes_lints() {
    saman::entry(|b| {
        let ws = fixture(b);
        let dir = ws.path().join("crates/sep");
        eitri::fs::create_dir_all(b, dir.join("src")).unwrap();
        put(
            b,
            dir.join("Cargo.toml"),
            "[package]\nname = \"sep\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[workspace]\n",
        )
        .unwrap();
        put(
            b,
            dir.join("src/lib.rs"),
            "pub fn f() {\n    println!(\"x\");\n}\n",
        )
        .unwrap();
        let root = ws.path().join("Cargo.toml");
        let text = get(b, &root).unwrap();
        put(
            b,
            &root,
            text.replace(
                "resolver = \"3\"",
                "exclude = [\"crates/sep\"]\nresolver = \"3\"",
            ),
        )
        .unwrap();
        // a separate workspace is marked clean like a member, and then enforced
        let table = ws.path().join("standards.toml");
        let text = get(b, &table).unwrap();
        put(
            b,
            &table,
            text.replace("[crates]\n", "[crates]\nsep = { clean = true }\n"),
        )
        .unwrap();
        let (code, out) = run(b, ws.path(), &[]);
        assert_eq!(code, 1, "{out}");
        assert_eq!(
            lines(&out, "crates/sep/src/lib.rs", "[logging/no-print]").len(),
            1,
            "{out}"
        );
        assert!(
            out.contains(
                "crates/sep/Cargo.toml:1: [standards/table] `sep` must have its own `[lints]`"
            ),
            "{out}"
        );
    })
    .unwrap();
}

/// A separate workspace `sep` (excluded from the root) that depends on the path package `dep`, with LOCK as its
/// Cargo.lock and DEP_DEPS as the extra dependency lines of `dep`'s manifest.
fn nested(b: &saman::Blocking, ws: &Path, lock: &str, dep_deps: &str) {
    let sep = ws.join("crates/sep");
    let dep = ws.join("crates/dep");
    eitri::fs::create_dir_all(b, sep.join("src")).unwrap();
    eitri::fs::create_dir_all(b, dep.join("src")).unwrap();
    put(
        b,
        sep.join("Cargo.toml"),
        "[package]\nname = \"sep\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\ndep = { path = \"../dep\" }\nserde = \"1\"\n\n[workspace]\n",
    )
    .unwrap();
    put(b, sep.join("src/lib.rs"), "").unwrap();
    put(
        b,
        dep.join("Cargo.toml"),
        format!("[package]\nname = \"dep\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\n{dep_deps}"),
    )
    .unwrap();
    put(b, dep.join("src/lib.rs"), "").unwrap();
    put(b, sep.join("Cargo.lock"), lock).unwrap();
    let root = ws.join("Cargo.toml");
    let text = get(b, &root).unwrap();
    put(
        b,
        &root,
        text.replace(
            "resolver = \"3\"",
            "exclude = [\"crates/sep\"]\nresolver = \"3\"",
        ),
    )
    .unwrap();
}

const LOCK_HEAD: &str = "version = 4\n\n";
const LOCK_SERDE: &str = "[[package]]\nname = \"serde\"\nversion = \"1.0.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n\n";

/// A nested workspace's Cargo.lock that lacks a dependency of the workspace's package, or of a path package it
/// reaches, fails in the standards check: `cargo ... --locked` would fail on it (the runner's `deps-cargo` fetch does).
#[test]
fn a_stale_nested_lock_fails() {
    saman::entry(|b| {
        let ws = fixture(b);
        // sep's lock lacks `serde`
        nested(
            b,
            ws.path(),
            &format!("{LOCK_HEAD}[[package]]\nname = \"dep\"\nversion = \"0.1.0\"\n\n[[package]]\nname = \"sep\"\nversion = \"0.1.0\"\ndependencies = [\n \"dep\",\n]\n\n{LOCK_SERDE}"),
            "",
        );
        let (code, out) = run(b, ws.path(), &[]);
        assert_eq!(code, 1, "{out}");
        assert_eq!(
            lines(&out, "crates/sep/Cargo.lock", "[standards/nested-lock]").len(),
            1,
            "{out}"
        );
        assert!(out.contains("`sep` lists no `serde`"), "{out}");
    })
    .unwrap();
}

#[test]
fn a_nested_lock_stale_in_a_path_package_fails() {
    saman::entry(|b| {
        let ws = fixture(b);
        // dep gained `serde` after the lock was written
        nested(
            b,
            ws.path(),
            &format!("{LOCK_HEAD}[[package]]\nname = \"dep\"\nversion = \"0.1.0\"\n\n[[package]]\nname = \"sep\"\nversion = \"0.1.0\"\ndependencies = [\n \"dep\",\n \"serde\",\n]\n\n{LOCK_SERDE}"),
            "serde = \"1\"\n",
        );
        let (code, out) = run(b, ws.path(), &[]);
        assert_eq!(code, 1, "{out}");
        assert!(out.contains("`dep` lists no `serde`"), "{out}");
    })
    .unwrap();
}

#[test]
fn a_current_nested_lock_and_a_missing_one() {
    saman::entry(|b| {
        let ws = fixture(b);
        nested(
            b,
            ws.path(),
            &format!("{LOCK_HEAD}[[package]]\nname = \"dep\"\nversion = \"0.1.0\"\ndependencies = [\n \"serde\",\n]\n\n[[package]]\nname = \"sep\"\nversion = \"0.1.0\"\ndependencies = [\n \"dep\",\n \"serde\",\n]\n\n{LOCK_SERDE}"),
            "serde = \"1\"\n",
        );
        let (_, out) = run(b, ws.path(), &[]);
        assert!(!out.contains("[standards/nested-lock]"), "{out}");
        // a lock that is not there is a finding too: `--locked` does not create it
        eitri::fs::remove_file(b, ws.path().join("crates/sep/Cargo.lock")).unwrap();
        let (code, out) = run(b, ws.path(), &[]);
        assert_eq!(code, 1, "{out}");
        assert!(out.contains("crates/sep/Cargo.lock:1: [standards/nested-lock] `sep`: no Cargo.lock"), "{out}");
    })
    .unwrap();
}

/// The size rule: no code file over 3,000 lines (AGENTS.md, "Size"); 3,000 exactly passes.
#[test]
fn a_file_over_3000_lines_fails() {
    saman::entry(|b| {
        let ws = fixture(b);
        let src = ws.path().join("crates/bad/src");
        put(b, src.join("big.rs"), "//\n".repeat(3001)).unwrap();
        put(b, src.join("edge.rs"), "//\n".repeat(3000)).unwrap();
        let (code, out) = run(b, ws.path(), &[]);
        assert_eq!(code, 1, "{out}");
        assert!(
            out.contains("crates/bad/src/big.rs:3001: [standards/file-size] 3001 lines"),
            "{out}"
        );
        assert!(
            lines(&out, "crates/bad/src/edge.rs", "[standards/file-size]").is_empty(),
            "{out}"
        );
    })
    .unwrap();
}

#[test]
fn raw_key_event_outside_lykill_fails() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (code, out) = run(b, ws.path(), &[]);
        assert_eq!(code, 1, "{out}");
        let hits = lines(&out, "crates/bad/src/keys.rs", "[keys/no-raw-key-event]");
        // the type in the signature (line 3) and the `Event::Key` pattern (line 7); not `Event` alone
        let at: Vec<&str> = hits.iter().map(|l| l.split(':').nth(1).unwrap()).collect();
        assert_eq!(at, ["3", "7"], "{out}");
        // the owner may read them
        assert!(
            !out.lines()
                .any(|l| l.starts_with("crates/villa/") && l.contains("no-raw-key-event")),
            "{out}"
        );
    })
    .unwrap();
}

#[test]
fn prim_outside_owner_fails_the_scan() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (code, out) = run(b, ws.path(), &[]);
        assert_eq!(code, 1, "{out}");
        let hits = lines(
            &out,
            "crates/bad/src/prim.rs",
            "[lists-views/prim-outside-owner]",
        );
        // a variant built by its path (line 5) and through an alias (line 9); not the type named alone (line 12)
        let at: Vec<&str> = hits.iter().map(|l| l.split(':').nth(1).unwrap()).collect();
        assert_eq!(at, ["5", "9"], "{out}");
        // the owner builds its own
        assert!(
            !out.lines()
                .any(|l| l.starts_with("crates/glitnir/") && l.contains("prim-outside-owner")),
            "{out}"
        );
    })
    .unwrap();
}

/// A string that names a system place is a finding of `no-system-place`; it is enforced only on a crate marked
/// `places`, and listed with a count on the others.
#[test]
fn a_system_place_literal_fails_on_a_crate_marked_places() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (_, out) = run(b, ws.path(), &[]);
        let hits = lines(&out, "crates/bad/src/place.rs", "[places/no-system-place]");
        let at: Vec<&str> = hits.iter().map(|l| l.split(':').nth(1).unwrap()).collect();
        // /usr/…, /etc/…, .zshrc, hicolor, /run/current-system…, share/applications, fpath; not "usr/share", not "/home/x"
        assert_eq!(at, ["1", "2", "3", "4", "6", "7", "8"], "{out}");
        assert!(
            out.contains("place finding(s) in `bad`, not marked `places` yet"),
            "{out}"
        );
        let table = ws.path().join("standards.toml");
        let text = get(b, &table).unwrap();
        put(
            b,
            &table,
            text.replace(
                "bad = { clean = true }",
                "bad = { clean = true, places = true }",
            ),
        )
        .unwrap();
        let (_, out) = run(b, ws.path(), &[]);
        assert!(!out.contains("place finding(s) in `bad`"), "{out}");
        assert!(
            !out.lines()
                .any(|l| l.starts_with("crates/villa/") && l.contains("no-system-place")),
            "the owner is not scanned for its own rule: {out}"
        );
    })
    .unwrap();
}

/// `cfg(not(feature = ..))` code (in `cfg`, `cfg_attr` and `cfg!`, also under `all` and `any`) in a crate not marked
/// `lean` is a finding of `feature-off-built`; a crate marked `lean` has none; a `cfg(feature = ..)` and a `not` of
/// something else are no finding.
#[test]
fn feature_off_code_fails_in_a_crate_not_marked_lean() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (code, out) = run(b, ws.path(), &[]);
        let hits = lines(
            &out,
            "crates/bad/src/feature_off.rs",
            "[standards/feature-off-built]",
        );
        let at: Vec<&str> = hits.iter().map(|l| l.split(':').nth(1).unwrap()).collect();
        assert_eq!(at, ["1", "3", "5", "8"], "{out}");
        assert_eq!(code, 1, "{out}");
        let table = ws.path().join("standards.toml");
        let text = get(b, &table).unwrap();
        put(
            b,
            &table,
            text.replace(
                "bad = { clean = true }",
                "bad = { clean = true, lean = true }",
            ),
        )
        .unwrap();
        let (_, out) = run(b, ws.path(), &[]);
        assert!(!out.contains("feature-off-built"), "{out}");
    })
    .unwrap();
}

/// In a crate marked `platform`, a condition on the system (`target_os`, `target_family`, `target_vendor`, `unix`,
/// `windows`, in `cfg`, `cfg_attr` and `cfg!`, tests too) is a finding of `platform-boundary` in a plain file; the same
/// in a file under a `linux` or `platform` folder is none, and neither is a `cfg(..) mod linux;` or `use` line of a
/// `lib.rs`; a `feature` or `test` condition is none; a crate not marked is not read.
#[test]
fn an_os_condition_outside_a_platform_module_fails_in_a_platform_crate() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (code, out) = run(b, ws.path(), &[]);
        let rule = "[platform/platform-boundary]";
        let hits = lines(&out, "crates/plat/src/plain.rs", rule);
        let at: Vec<&str> = hits.iter().map(|l| l.split(':').nth(1).unwrap()).collect();
        assert_eq!(at, ["1", "4", "7", "11", "19"], "{out}");
        // a path of the system's own trees, D-Bus and the kernel's event interfaces are facts of one system too
        let hits = lines(&out, "crates/plat/src/paths.rs", rule);
        let at: Vec<&str> = hits.iter().map(|l| l.split(':').nth(1).unwrap()).collect();
        assert_eq!(at, ["2", "6", "9", "12", "13"], "{out}");
        for quiet in [
            "crates/plat/src/lib.rs",
            "crates/plat/src/linux/mod.rs",
            "crates/plat/src/nested/platform/x.rs",
            "crates/plat/src/nested/mod.rs",
        ] {
            assert!(lines(&out, quiet, rule).is_empty(), "{quiet}: {out}");
        }
        assert!(
            !out.lines()
                .any(|l| l.contains(rule) && !l.starts_with("crates/plat/")),
            "a crate not marked is not read: {out}"
        );
        assert_eq!(code, 1, "{out}");
        let table = ws.path().join("standards.toml");
        let text = get(b, &table).unwrap();
        put(
            b,
            &table,
            text.replace(
                "plat = { clean = true, platform = true }",
                "plat = { clean = true }",
            ),
        )
        .unwrap();
        let (_, out) = run(b, ws.path(), &[]);
        assert!(!out.contains("platform-boundary"), "{out}");
    })
    .unwrap();
}

#[test]
fn colour_literal_fails() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (code, out) = run(b, ws.path(), &[]);
        assert_eq!(code, 1, "{out}");
        let hits = lines(&out, "crates/bad/src/colour.rs", "[kit/no-colour-literal]");
        // the hex string and `rgb(1, 2, 3)`; not "#hashtag"; then the hex numbers used as colours: a const named for a colour,
        // `paint(0xff8800aa)` is not (it names no colour), `Rgba::new(1, 2, 3, 4)`, a field named `color`; not a mask or `0x0f0f`,
        // not `Colour::Ansi(1)` (a palette index)
        let at: Vec<&str> = hits.iter().map(|l| l.split(':').nth(1).unwrap()).collect();
        assert_eq!(at, ["1", "5", "8", "13", "15", "18"], "{out}");
        assert!(
            !out.lines()
                .any(|l| l.starts_with("crates/villa/") && l.contains("no-colour-literal")),
            "{out}"
        );
    })
    .unwrap();
}

#[test]
fn a_second_tree_walk_is_refused() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (code, out) = run(b, ws.path(), &[]);
        assert_eq!(code, 1, "{out}");
        // `st_blocks` read in a file that brings `MetadataExt` in: a walk of its own, not eitri's `tree_blocks`
        let hits = lines(&out, "crates/bad/src/tree_walk.rs", "[files/no-tree-walk]");
        let at: Vec<&str> = hits.iter().map(|l| l.split(':').nth(1).unwrap()).collect();
        assert_eq!(at, ["5"], "{out}");
        assert!(
            !out.lines()
                .any(|l| l.starts_with("crates/villa/") && l.contains("no-tree-walk")),
            "{out}"
        );
    })
    .unwrap();
}

#[test]
fn a_runtime_under_a_token_is_refused() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (code, out) = run(b, ws.path(), &[]);
        assert_eq!(code, 1, "{out}");
        // `block_on_current` and `Executor::…::block_on` in a function that takes the token; not `saman::apart`, not a
        // function without the token, not the owner's own
        let hits = lines(
            &out,
            "crates/bad/src/runtime_token.rs",
            "[concurrency/no-runtime-under-token]",
        );
        let at: Vec<&str> = hits.iter().map(|l| l.split(':').nth(1).unwrap()).collect();
        assert_eq!(at, ["2", "5"], "{out}");
        assert!(
            !out.lines()
                .any(|l| l.starts_with("crates/villa/") && l.contains("no-runtime-under-token")),
            "{out}"
        );
    })
    .unwrap();
}

#[test]
fn a_join_in_a_drop_is_refused() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (code, out) = run(b, ws.path(), &[]);
        assert_eq!(code, 1, "{out}");
        // `.join()` and `blocking_send` in an `impl Drop`; not `Path::join("b")`, not the owner's own
        let hits = lines(
            &out,
            "crates/bad/src/join_in_drop.rs",
            "[concurrency/join-in-drop]",
        );
        let at: Vec<&str> = hits.iter().map(|l| l.split(':').nth(1).unwrap()).collect();
        assert_eq!(at, ["5", "12"], "{out}");
        assert!(
            !out.lines()
                .any(|l| l.starts_with("crates/villa/") && l.contains("join-in-drop")),
            "{out}"
        );
    })
    .unwrap();
}

#[test]
fn a_token_made_in_a_drop_is_refused() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (code, out) = run(b, ws.path(), &[]);
        assert_eq!(code, 1, "{out}");
        // `saman::entry`, `Blocking::new`, `block_on_current` and an aliased `entry` in an `impl Drop`; not
        // `saman::unwinding`, not `entry` outside a drop, not the owner's own
        let hits = lines(
            &out,
            "crates/bad/src/token_in_drop.rs",
            "[concurrency/no-token-in-drop]",
        );
        let at: Vec<&str> = hits.iter().map(|l| l.split(':').nth(1).unwrap()).collect();
        assert_eq!(at, ["5", "11", "12", "18"], "{out}");
        assert!(
            !out.lines()
                .any(|l| l.starts_with("crates/villa/") && l.contains("no-token-in-drop")),
            "{out}"
        );
    })
    .unwrap();
}

#[test]
fn a_lazy_open_is_refused() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (code, out) = run(b, ws.path(), &[]);
        assert_eq!(code, 1, "{out}");
        // a store, a connection and a socket opened in the closure of `get_or_init` or `LazyLock::new`; not a regex
        // there, not the same open made by a plain function, not the owner's own
        let hits = lines(
            &out,
            "crates/bad/src/lazy_open.rs",
            "[concurrency/no-lazy-open]",
        );
        let at: Vec<&str> = hits.iter().map(|l| l.split(':').nth(1).unwrap()).collect();
        assert_eq!(at, ["4", "6", "10"], "{out}");
        assert!(
            !out.lines()
                .any(|l| l.starts_with("crates/villa/") && l.contains("no-lazy-open")),
            "{out}"
        );
    })
    .unwrap();
}

#[test]
fn a_guard_held_across_a_token_call_is_refused() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (code, out) = run(b, ws.path(), &[]);
        assert_eq!(code, 1, "{out}");
        // a call that passes the token while a `saman::lock` guard is alive (a function's token, an aliased `lock`, a
        // closure's token, a `drop` in one branch only, a guard that is a temporary of the call); not after the guard's `drop`, not after its block, not in a
        // loop that lets go of the guard to wait and takes it back, not a call with no token, not the owner's
        let hits = lines(
            &out,
            "crates/bad/src/guard_across_token.rs",
            "[concurrency/no-guard-across-token]",
        );
        let at: Vec<&str> = hits.iter().map(|l| l.split(':').nth(1).unwrap()).collect();
        assert_eq!(at, ["4", "9", "15", "48", "51"], "{out}");
        assert!(
            !out.lines()
                .any(|l| l.starts_with("crates/villa/") && l.contains("no-guard-across-token")),
            "{out}"
        );
    })
    .unwrap();
}

#[test]
fn a_guard_from_a_helper_of_another_file_is_held_too() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (code, out) = run(b, ws.path(), &[]);
        assert_eq!(code, 1, "{out}");
        // `numbers()` is declared in another file of the crate and gives back a `MutexGuard` made by `saman::lock`; the
        // call that passes the token while it is alive is a hit, the same call after `drop` is not, and `stdin().lock()`
        // is a stream's lock even where the crate has a helper of that name
        let hits = lines(
            &out,
            "crates/bad/src/guard_helper_use.rs",
            "[concurrency/no-guard-across-token]",
        );
        let at: Vec<&str> = hits.iter().map(|l| l.split(':').nth(1).unwrap()).collect();
        assert_eq!(at, ["3"], "{out}");
    })
    .unwrap();
}

#[test]
fn hand_written_luau_binding_fails() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (code, out) = run(b, ws.path(), &[]);
        assert_eq!(code, 1, "{out}");
        let hits = lines(
            &out,
            "crates/bad/src/luau.rs",
            "[api-versioning/no-hand-luau-binding]",
        );
        assert_eq!(hits.len(), 1, "{out}");
        assert!(hits[0].starts_with("crates/bad/src/luau.rs:3:"), "{out}");
        assert!(
            !out.lines()
                .any(|l| l.starts_with("crates/villa/") && l.contains("no-hand-luau-binding")),
            "{out}"
        );
    })
    .unwrap();
}

#[test]
fn command_without_a_doc_fails() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (code, out) = run(b, ws.path(), &[]);
        assert_eq!(code, 1, "{out}");
        // the empty doc (line 1) and the missing one (line 3); not the one with text, not the owner's own
        let hits = lines(
            &out,
            "crates/bad/src/command.rs",
            "[commands/command-has-doc]",
        );
        let at: Vec<&str> = hits.iter().map(|l| l.split(':').nth(1).unwrap()).collect();
        assert_eq!(at, ["1", "3"], "{out}");
        assert!(
            !out.lines()
                .any(|l| l.starts_with("crates/villa/") && l.contains("command-has-doc")),
            "{out}"
        );
    })
    .unwrap();
}

#[test]
fn a_hand_made_scale_multiplication_fails() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (code, out) = run(b, ws.path(), &[]);
        assert_eq!(code, 1, "{out}");
        // `x * scale`, `… * s.scale_factor`, `s.zoom_scale() * 2.0`, `d *= scale` and `scale as f32 * x`; not `x * 2.0`.
        // The rule is for UI crates: a non-UI crate's `sum * scale` (villa's quantiser step) is no finding.
        let hits = lines(
            &out,
            "crates/uiapp/src/scale.rs",
            "[scale-zoom/no-raw-scale-mul]",
        );
        let at: Vec<&str> = hits.iter().map(|l| l.split(':').nth(1).unwrap()).collect();
        assert_eq!(at, ["2", "3", "4", "6", "7"], "{out}");
        assert!(
            !out.lines().any(|l| !l.starts_with("crates/uiapp/")
                && !l.starts_with("crates/ui/")
                && l.contains("no-raw-scale-mul")),
            "{out}"
        );
    })
    .unwrap();
}

/// A drawing crate under `crates/ui/` that is not marked `ui = true` (glitnir is one) is still a UI crate for the scale
/// rule: its raw `x * scale` is a finding.
#[test]
fn a_raw_scale_multiply_under_crates_ui_fails_without_the_ui_mark() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (code, out) = run(b, ws.path(), &[]);
        assert_eq!(code, 1, "{out}");
        let hits = lines(
            &out,
            "crates/ui/canvas/src/lib.rs",
            "[scale-zoom/no-raw-scale-mul]",
        );
        assert_eq!(hits.len(), 1, "{out}");
    })
    .unwrap();
}

/// Review Focus 1: a closure given to a formula or registered as a callback that captures a shared cell, a lock or a
/// channel is an observer outside tafl, and so is a channel held as UI state; a plain capture and an iterator's closure
/// are not.
#[test]
fn a_formula_capturing_a_mutex_fails_the_scan() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (code, out) = run(b, ws.path(), &[]);
        assert_eq!(code, 1, "{out}");
        let hits = lines(
            &out,
            "crates/reactive/src/lib.rs",
            "[ui-reactivity/no-ui-observer]",
        );
        let at: Vec<&str> = hits.iter().map(|l| l.split(':').nth(1).unwrap()).collect();
        // Rc<RefCell>, an Arc<Mutex>'s clone in a callback, a channel's end, a typed Rc<RefCell>, a channel as state
        assert_eq!(at, ["7", "10", "12", "14", "21"], "{out}");
        // the owner (villa in the fixture) is not scanned for its own standard
        assert!(
            !out.lines()
                .any(|l| l.starts_with("crates/villa/") && l.contains("ui-reactivity")),
            "{out}"
        );
    })
    .unwrap();
}

/// G8's lint: a hook, signal or dependency-list API does not exist in UI code; a Unix `signal` or a `use_store` setter
/// is not one.
#[test]
fn use_effect_named_api_fails_the_scan() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (code, out) = run(b, ws.path(), &[]);
        assert_eq!(code, 1, "{out}");
        let hits = lines(
            &out,
            "crates/reactive/src/lib.rs",
            "[ui-reactivity/no-dependency-list-api]",
        );
        let at: Vec<&str> = hits.iter().map(|l| l.split(':').nth(1).unwrap()).collect();
        assert_eq!(at, ["25", "27", "31"], "{out}");
    })
    .unwrap();
}

#[test]
fn open_options_open_fails_scan_like_clippy_does() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (code, out) = run(b, ws.path(), &[]);
        assert_eq!(code, 1, "{out}");
        // `OpenOptions::new()….open(p)` and `File::options()….open(p)`; not `File::open(p)`
        let hits = lines(
            &out,
            "crates/bad/src/open.rs",
            "[processes/disallowed-path]",
        );
        let at: Vec<&str> = hits.iter().map(|l| l.split(':').nth(1).unwrap()).collect();
        assert_eq!(at, ["4", "5"], "{out}");
    })
    .unwrap();
}

/// The line numbers of the findings of RULE (`[state/RULE]`, or `[store/RULE]` for a store rule) in FILE of the fixture's
/// hub crate, in order.
fn state_lines(out: &str, file: &str, rule: &str) -> Vec<String> {
    let id = if [
        "one-writer",
        "one-door",
        "store-path",
        "raw-graph-write",
        "no-sqlite-open",
        "no-checkpoint-outside-sync",
        "no-raw-connection",
        "no-pragma",
        "reopen-without-end",
    ]
    .contains(&rule)
    {
        "store"
    } else {
        "state"
    };
    lines(
        out,
        &format!("crates/hub/stately/src/{file}"),
        &format!("[{id}/{rule}]"),
    )
    .iter()
    .map(|l| l.split(':').nth(1).unwrap().to_string())
    .collect()
}

/// The state rules (data-flow design §5): each shown on its planted violations, and not on the code beside them.
#[test]
fn global_state_fails_but_atomics_and_a_value_set_once_pass() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (code, out) = run(b, ws.path(), &[]);
        assert_eq!(code, 1, "{out}");
        // LOCKED, SHARED, the thread_local! with a RefCell, Box::leak, `.leak()`, FENCE (a product lock around `()` is a
        // global too); not COUNT (an atomic) nor ONCE (a OnceLock<String>), nor a `#[cfg(test)]` static (a test's fence too)
        assert_eq!(
            state_lines(&out, "globals.rs", "no-global-state"),
            ["6", "7", "10", "15", "19", "24"],
            "{out}"
        );
    })
    .unwrap();
}

#[test]
fn a_sleep_in_a_loop_is_a_poll_but_a_closure_in_it_is_not() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (_, out) = run(b, ws.path(), &[]);
        assert_eq!(state_lines(&out, "polls.rs", "no-poll"), ["5"], "{out}");
        // a `tests_*.rs` file is test code as a whole: the same loop there is not scanned
        assert!(
            state_lines(&out, "tests_polls.rs", "no-poll").is_empty(),
            "{out}"
        );
    })
    .unwrap();
}

/// The timer rule's forms: a timer in the arms of a `select!`, under another name, as a timeout used as a tick, or as a
/// deadline set again from a constant, in a loop. A typed `// timer: CLASS — why` at the call is not a finding; an
/// unknown class, no reason, or another comment is.
#[test]
fn a_timer_in_a_loop_is_a_poll_in_every_form_and_a_typed_reason_clears_it() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (_, out) = run(b, ws.path(), &[]);
        // select! arm (9) and handler (17), park_timeout (24), recv_timeout (30), wait_timeout and its `_while` (36, 37),
        // an awaited `clock::timeout` (43) and `sleep` (49), a deadline set again (55, 56); then the three bad comments
        // (95 unknown class, 102 no reason, 109 other text); then an awaited `.tick()` of an interval bound in the function
        // (134), a `.tick()` in a `select!` arm (142) and an awaited `.tick()` on a field (150). Not: the typed ones (64, 70, 79, 88), nor a timer outside a
        // loop or a deadline from a variable.
        assert_eq!(
            state_lines(&out, "timers.rs", "no-poll"),
            [
                "9", "17", "24", "30", "36", "37", "43", "49", "55", "56", "95", "102", "109",
                "134", "142", "150"
            ],
            "{out}"
        );
    })
    .unwrap();
}

#[test]
fn a_tests_prefixed_file_is_test_code_and_its_sleep_in_a_loop_is_not_a_poll() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (_, out) = run(b, ws.path(), &[]);
        assert!(
            state_lines(&out, "tests_polls.rs", "no-poll").is_empty(),
            "{out}"
        );
    })
    .unwrap();
}

#[test]
fn an_instant_in_a_map_is_a_ttl_cache() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (_, out) = run(b, ws.path(), &[]);
        assert_eq!(state_lines(&out, "ttl.rs", "no-ttl"), ["5"], "{out}");
    })
    .unwrap();
}

#[test]
fn a_local_wrapper_of_instant_in_a_collection_is_a_ttl_cache() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (_, out) = run(b, ws.path(), &[]);
        // by_key (a struct holding an Instant) and by_name (a tuple struct holding one)
        assert_eq!(
            state_lines(&out, "ttl_wrapper.rs", "no-ttl"),
            ["12", "13"],
            "{out}"
        );
    })
    .unwrap();
}

#[test]
fn a_tokio_or_std_instant_is_refused_and_stunds_are_not() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (_, out) = run(b, ws.path(), &[]);
        let at: Vec<String> = lines(
            &out,
            "crates/hub/stately/src/clocks.rs",
            "[time/disallowed-type]",
        )
        .iter()
        .map(|l| l.split(':').nth(1).unwrap().to_string())
        .collect();
        assert_eq!(at, ["5", "6"], "{out}");
    })
    .unwrap();
}

#[test]
fn the_stated_time_types_are_not_a_ttl_cache() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (_, out) = run(b, ws.path(), &[]);
        assert!(
            state_lines(&out, "ttl_stated.rs", "no-ttl").is_empty(),
            "{out}"
        );
    })
    .unwrap();
}

#[test]
fn a_module_under_cfg_all_test_is_test_code() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (_, out) = run(b, ws.path(), &[]);
        assert!(
            state_lines(&out, "cfg_all_test.rs", "no-poll").is_empty(),
            "{out}"
        );
    })
    .unwrap();
}

#[test]
fn a_type_the_file_defines_called_instant_is_not_a_clock() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (_, out) = run(b, ws.path(), &[]);
        assert!(
            state_lines(&out, "ttl_own.rs", "no-ttl").is_empty(),
            "{out}"
        );
    })
    .unwrap();
}

#[test]
fn blocking_calls_in_async_code_fail_but_awaits_and_closures_pass() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (_, out) = run(b, ws.path(), &[]);
        assert_eq!(
            state_lines(&out, "asyncs.rs", "no-blocking-in-async"),
            ["4", "5"],
            "{out}"
        );
    })
    .unwrap();
}

#[test]
fn a_function_that_calls_a_blocking_primitive_has_a_token_in_scope() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (_, out) = run(b, ws.path(), &[]);
        // `makes` (a rustix call through a `use`), `starts` (`.spawn()`), and the closure of `in_a_closure` (no token
        // there); not `takes` (a token parameter, and its closure), a closure that takes the token, a `spawn` with
        // arguments, an awaited `spawn` or `output`, nor a test
        assert_eq!(
            state_lines(&out, "tokens.rs", "blocking-without-token"),
            ["5", "9", "13"],
            "{out}"
        );
    })
    .unwrap();
}

#[test]
fn a_transition_is_a_plain_fn_and_a_change_is_built_only_in_it() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (_, out) = run(b, ws.path(), &[]);
        assert_eq!(
            state_lines(&out, "transition.rs", "sync-transition"),
            ["8", "18"],
            "{out}"
        );
        assert_eq!(
            state_lines(&out, "transition.rs", "publish-in-transition"),
            ["14"],
            "{out}"
        );
        // a type of the same name that is not the bus's `Change` is not a published change
        assert!(
            state_lines(&out, "own_change.rs", "publish-in-transition").is_empty(),
            "{out}"
        );
    })
    .unwrap();
}

#[test]
fn a_write_outside_the_stores_writer_fails_and_the_writer_and_the_schema_pass() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (_, out) = run(b, ws.path(), &[]);
        // a write of `job`, a table no store names, SQL built at run time; the read, and the test module's scratch table, pass
        assert_eq!(
            state_lines(&out, "other.rs", "one-writer"),
            ["4", "5", "6"],
            "{out}"
        );
        assert!(
            out.contains("write of table `job` outside the writer of store `jobs`"),
            "{out}"
        );
        assert!(
            out.contains("table `mystery`, which no `[[store]]` names"),
            "{out}"
        );
        for pass in ["store.rs", "schema.rs"] {
            assert!(state_lines(&out, pass, "one-writer").is_empty(), "{out}");
        }
    })
    .unwrap();
}

#[test]
fn a_stores_database_is_named_only_by_its_owner() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (_, out) = run(b, ws.path(), &[]);
        assert_eq!(state_lines(&out, "other.rs", "one-door"), ["8"], "{out}");
    })
    .unwrap();
}

/// A store whose files sit in a folder of its own (`code/<id>.db`) names no file: the folder is the literal, in a `join`.
#[test]
fn a_stores_folder_is_named_only_by_its_owner() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (_, out) = run(b, ws.path(), &[]);
        assert_eq!(state_lines(&out, "dir_bad.rs", "one-door"), ["2"], "{out}");
        assert!(
            state_lines(&out, "store.rs", "one-door").is_empty(),
            "{out}"
        );
    })
    .unwrap();
}

/// Two stores share `runtime.db` (`jobs` and `notes`): the owner of either names the file; a file that is the writer
/// of neither (other.rs) still fails.
#[test]
fn a_file_two_stores_share_is_named_by_the_owner_of_either() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (_, out) = run(b, ws.path(), &[]);
        for pass in ["notes.rs", "store.rs"] {
            assert!(state_lines(&out, pass, "one-door").is_empty(), "{out}");
        }
        assert_eq!(state_lines(&out, "other.rs", "one-door"), ["8"], "{out}");
    })
    .unwrap();
}

/// The path of a store whose folder has a number: a literal, a constant of its name or its folder, joined outside the one
/// owner of the paths. The store's own modules are no exception, but for the database in a folder that was given.
#[test]
fn a_store_path_is_built_only_by_the_owner_of_the_paths() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (_, out) = run(b, ws.path(), &[]);
        let found = |file: &str| state_lines(&out, file, "store-path");
        assert_eq!(
            found("store_path_bad.rs"),
            ["3", "4", "5", "6", "14"],
            "{out}"
        );
        assert_eq!(found("store_path_maker_bad.rs"), ["3", "6", "9"], "{out}");
        for pass in ["paths.rs", "store_path_kit.rs", "store_path_start.rs"] {
            assert!(found(pass).is_empty(), "{out}");
        }
        assert_eq!(found("logs.rs"), ["5"], "the folder itself: {out}");
    })
    .unwrap();
}

#[test]
fn raw_graph_writes_come_only_from_the_graphs_writers_and_a_kind_from_its_own() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (_, out) = run(b, ws.path(), &[]);
        assert_eq!(
            state_lines(&out, "graph_bad.rs", "raw-graph-write"),
            ["4", "4", "5"],
            "{out}"
        );
        assert!(
            state_lines(&out, "graph.rs", "raw-graph-write").is_empty(),
            "{out}"
        );
        // graph_other.rs may write raw, but the kind `task` is graph.rs's: `note` has no store
        assert_eq!(
            state_lines(&out, "graph_other.rs", "one-writer"),
            ["6"],
            "{out}"
        );
        assert!(
            state_lines(&out, "graph_other.rs", "raw-graph-write").is_empty(),
            "{out}"
        );
    })
    .unwrap();
}

/// The owners that got a rule with their implementation: a subscriber is annall's, the calendar stund's, a SQLite file is
/// opened through urdr, and a `Content-Length` frame is vor's. Each shown on its planted violations, and not on the code
/// beside them (a scope is not an installation, an HTTP head is not a frame, a test may open a scratch database).
#[test]
fn a_subscriber_is_set_up_only_by_annall() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (_, out) = run(b, ws.path(), &[]);
        let found = lines(
            &out,
            "crates/bad/src/subscriber.rs",
            "[logging/no-subscriber-init]",
        );
        let at: Vec<&str> = found.iter().filter_map(|l| l.split(':').nth(1)).collect();
        assert_eq!(at, ["2", "6"], "{out}");
    })
    .unwrap();
}

/// A binary that starts the log ends its process through `annall::end`, which writes the queued lines first: a bare
/// `std::process::exit` (also through a `use` name) in a crate that starts the log is refused, and in a crate that
/// does not, it is not.
#[test]
fn a_crate_that_starts_the_log_ends_only_through_annall() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (_, out) = run(b, ws.path(), &[]);
        let found = lines(&out, "crates/bad/src/exit.rs", "[logging/no-bare-exit]");
        let at: Vec<&str> = found.iter().filter_map(|l| l.split(':').nth(1)).collect();
        assert_eq!(at, ["6", "11"], "{out}");
        assert!(
            lines(&out, "crates/app/src/exit.rs", "no-bare-exit").is_empty(),
            "{out}"
        );
    })
    .unwrap();
}

#[test]
fn calendar_arithmetic_is_stunds() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (_, out) = run(b, ws.path(), &[]);
        let found = lines(
            &out,
            "crates/bad/src/calendar.rs",
            "[time/no-calendar-math]",
        );
        let at: Vec<&str> = found.iter().filter_map(|l| l.split(':').nth(1)).collect();
        assert_eq!(at, ["1"], "{out}");
    })
    .unwrap();
}

/// An expired wait says only that we stopped waiting: turning it into another error, a flag or an absent value is
/// refused; the timeout error, passing the expiry on and trying again are not.
#[test]
fn an_expired_wait_is_never_an_answer() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (_, out) = run(b, ws.path(), &[]);
        let found = lines(
            &out,
            "crates/bad/src/timeout_verdict.rs",
            "[time/no-timeout-verdict]",
        );
        let at: Vec<&str> = found.iter().filter_map(|l| l.split(':').nth(1)).collect();
        // 4 to 21: awaited timeouts; 56 and 62: the blocking waits of channels
        assert_eq!(at, ["4", "9", "15", "21", "56", "62"], "{out}");
    })
    .unwrap();
}

/// A deadline that code keeps itself says only that the time passed: a `return` after a clock comparison that makes
/// another error, a flag or an absent value is refused; the timeout error, the wait type and the last real error are not.
#[test]
fn a_passed_deadline_is_never_an_answer() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (_, out) = run(b, ws.path(), &[]);
        let found = lines(
            &out,
            "crates/bad/src/timeout_verdict_deadline.rs",
            "[time/no-timeout-verdict]",
        );
        let at: Vec<&str> = found.iter().filter_map(|l| l.split(':').nth(1)).collect();
        assert_eq!(at, ["7", "16", "29", "36"], "{out}");
    })
    .unwrap();
}

#[test]
fn a_sqlite_file_is_opened_only_through_urdr() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (_, out) = run(b, ws.path(), &[]);
        assert_eq!(
            state_lines(&out, "sqlite.rs", "no-sqlite-open"),
            ["4", "8", "12"],
            "{out}"
        );
    })
    .unwrap();
}

/// Product code looks at a file it holds no store on through `open_probe`: `urdr::open_readonly` is a finding (line 12 of
/// the fixture), `open_probe` is not (line 16), and a test may still use `open_readonly` (the test module of
/// `test_open.rs` has one, and only its `rusqlite` open is a finding).
#[test]
fn a_probe_is_open_probe_and_never_open_readonly() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (_, out) = run(b, ws.path(), &[]);
        let at = state_lines(&out, "sqlite.rs", "no-sqlite-open");
        assert!(at.contains(&"12".to_string()), "{out}");
        assert!(!at.contains(&"16".to_string()), "{out}");
        assert_eq!(
            state_lines(&out, "test_open.rs", "no-sqlite-open"),
            ["5"],
            "{out}"
        );
    })
    .unwrap();
}

/// Test code is scanned for `no-sqlite-open` (a test opens a store through urdr, not through `rusqlite`), in a `#[cfg(test)]`
/// module and in a file that is test code as a whole; the other store rules read SQL text and file names, so they stay off
/// in test code.
#[test]
fn a_test_opens_a_sqlite_file_only_through_urdr() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (_, out) = run(b, ws.path(), &[]);
        assert_eq!(
            state_lines(&out, "test_open.rs", "no-sqlite-open"),
            ["5"],
            "{out}"
        );
        assert_eq!(
            state_lines(&out, "tests_open.rs", "no-sqlite-open"),
            ["3"],
            "{out}"
        );
        for rule in ["one-writer", "one-door", "raw-graph-write"] {
            assert!(state_lines(&out, "test_open.rs", rule).is_empty(), "{out}");
            assert!(state_lines(&out, "tests_open.rs", rule).is_empty(), "{out}");
        }
    })
    .unwrap();
}

/// The crate that owns the `store` row is scanned by `one-writer` as any other: a file of it that is not its store's
/// writer, and writes a table, is a finding. Only `no-sqlite-open` skips it (it is the crate that opens).
#[test]
fn the_owner_of_the_store_row_is_scanned_for_a_write_outside_its_writers() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (_, out) = run(b, ws.path(), &[]);
        let file = "crates/owner/src/outside_writer.rs";
        assert_eq!(lines(&out, file, "[store/one-writer]").len(), 1, "{out}");
        assert!(
            lines(&out, file, "[store/no-sqlite-open]").is_empty(),
            "{out}"
        );
    })
    .unwrap();
}

/// The owner of the store rules is the `store` row's `owner` (no path in the scanner): its crate is skipped by
/// `no-sqlite-open`, and a finding names it.
#[test]
fn the_store_rules_take_their_owner_from_the_store_row() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (_, out) = run(b, ws.path(), &[]);
        assert!(out.contains("opened through `owner`"), "{out}");
        let table = ws.path().join("standards.toml");
        let text = get(b, &table).unwrap();
        let own = |name: &str| {
            text.replace(
                "id = \"store\"\nowner = \"owner\"",
                &format!("id = \"store\"\nowner = \"{name}\""),
            )
        };
        put(b, &table, own("villa")).unwrap();
        let (_, out) = run(b, ws.path(), &[]);
        assert!(out.contains("opened through `villa`"), "{out}");
        assert!(!out.contains("opened through `owner`"), "{out}");
        assert_eq!(
            state_lines(&out, "sqlite.rs", "no-sqlite-open"),
            ["4", "8", "12"],
            "{out}"
        );
        put(b, &table, own("stately")).unwrap();
        let (_, out) = run(b, ws.path(), &[]);
        assert!(
            state_lines(&out, "sqlite.rs", "no-sqlite-open").is_empty(),
            "{out}"
        );
    })
    .unwrap();
}

#[test]
fn a_content_length_frame_is_written_only_by_vor() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (_, out) = run(b, ws.path(), &[]);
        assert_eq!(
            state_lines(&out, "framing.rs", "no-content-length-framing"),
            ["2", "6"],
            "{out}"
        );
    })
    .unwrap();
}

/// A crate not marked `state` has the state rules listed with a count, not enforced.
#[test]
fn state_findings_are_enforced_only_on_a_crate_marked_state() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (_, out) = run(b, ws.path(), &[]);
        assert!(!out.contains("state finding(s) in `stately`"), "{out}");
        let table = ws.path().join("standards.toml");
        let text = get(b, &table).unwrap();
        put(
            b,
            &table,
            text.replace(
                "stately = { clean = true, state = true }",
                "stately = { clean = true }",
            ),
        )
        .unwrap();
        let (_, out) = run(b, ws.path(), &[]);
        assert!(
            out.contains("state finding(s) in `stately`, not marked `state` yet"),
            "{out}"
        );
        // the other findings of the crate stay as they were; the crate's state findings no longer count as enforced
        assert!(out.contains("crates/hub/stately/src/polls.rs:5:"), "{out}");
    })
    .unwrap();
}

/// The number in the run's last line, `standards: N enforced finding(s)`.
fn enforced(out: &str) -> usize {
    out.lines()
        .find_map(|l| {
            l.strip_prefix("standards: ")?
                .strip_suffix(" enforced finding(s)")?
                .parse()
                .ok()
        })
        .unwrap_or_else(|| panic!("no count of enforced findings: {out}"))
}

/// `state_later = ["no-poll"]` on a `state` crate: its `no-poll` findings are listed with a count and not enforced; a
/// crate with no entry fails on each of them.
#[test]
fn a_state_later_rule_is_counted_not_enforced_and_other_crates_fail() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (_, base) = run(b, ws.path(), &[]);
        let polls = base
            .lines()
            .filter(|l| l.starts_with("crates/hub/stately/") && l.contains("[state/no-poll]"))
            .count();
        assert!(polls > 0, "{base}");
        let table = ws.path().join("standards.toml");
        let text = get(b, &table).unwrap();
        put(
            b,
            &table,
            text.replace(
                "stately = { clean = true, state = true }",
                "stately = { clean = true, state = true, state_later = [\"no-poll\"] }",
            ),
        )
        .unwrap();
        let (_, out) = run(b, ws.path(), &[]);
        assert!(
            out.contains(&format!(
                "standards: {polls} `no-poll` finding(s) in `stately`, listed in its `state_later`"
            )),
            "{out}"
        );
        // the findings stay in the output; only the count of the enforced ones drops, by exactly them
        assert_eq!(enforced(&out) + polls, enforced(&base), "{out}");
        // the other state rules of the crate stay enforced
        assert!(
            !state_lines(&out, "globals.rs", "no-global-state").is_empty(),
            "{out}"
        );
    })
    .unwrap();
}

/// A `state_later` entry whose rule has no finding is a finding: the list can only shrink.
#[test]
fn a_state_later_entry_without_a_finding_is_stale() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (_, base) = run(b, ws.path(), &[]);
        let table = ws.path().join("standards.toml");
        let text = get(b, &table).unwrap();
        put(
            b,
            &table,
            text.replace(
                "owner = { clean = true }",
                "owner = { clean = true, state = true, state_later = [\"no-poll\"] }",
            ),
        )
        .unwrap();
        let (code, out) = run(b, ws.path(), &[]);
        assert_eq!(code, 1, "{out}");
        assert!(
            out.contains(
                "`owner` lists `no-poll` in `state_later`, but the crate has no `no-poll` finding"
            ),
            "{out}"
        );
        // two more: the stale entry, and the fixture's write outside the owner's writers (a `store` finding, listed only
        // for a crate not marked `state`, enforced once `owner` is one)
        assert!(
            out.lines()
                .any(|l| l.starts_with("crates/owner/src/outside_writer.rs:")
                    && l.contains("[store/")),
            "{out}"
        );
        assert_eq!(enforced(&out), enforced(&base) + 2, "{out}");
    })
    .unwrap();
}

/// The store map's own checks: a table named by two stores, and a path that does not exist.
#[test]
fn a_table_named_by_two_stores_and_a_missing_writer_fail_the_table() {
    saman::entry(|b| {
    let ws = fixture(b);
    let table = ws.path().join("standards.toml");
    let text = get(b, &table).unwrap();
    put(
        b,
        &table,
        format!(
            "{text}\n[[store]]\nname = \"again\"\nowner = \"owner\"\nclass = \"derived\"\ndb = \"runtime.db\"\ntables = [\"job\"]\nwriters = [\"crates/hub/stately/src/gone.rs\"]\nversion = \"v\"\nrestart = \"r\"\n"
        ),
    )
    .unwrap();
    let (code, out) = run(b, ws.path(), &[]);
    assert_eq!(code, 1, "{out}");
    assert!(
        out.contains("the table `job` is named by two stores (`jobs` and `again`)"),
        "{out}"
    );
    assert!(
        out.contains("store `again`: the path `crates/hub/stately/src/gone.rs` does not exist"),
        "{out}"
    );
}).unwrap();
}

/// `docs/develop/store-map.md` is generated from the rows: stale text is a finding, `--write` mends it.
#[test]
fn the_store_page_is_generated_from_the_store_map() {
    saman::entry(|b| {
        let ws = fixture(b);
        let page = ws.path().join("docs/develop/store-map.md");
        let text = get(b, &page).unwrap();
        assert!(
            text.contains("| `jobs` | `owner` | source | `runtime.db` |  | `job` |"),
            "{text}"
        );
        put(b, &page, "stale\n").unwrap();
        let (_, out) = run(b, ws.path(), &[]);
        assert!(
            out.contains("docs/develop/store-map.md:1: [standards/clippy-config]"),
            "{out}"
        );
        run(b, ws.path(), &["--write"]);
        let (_, out) = run(b, ws.path(), &[]);
        assert!(!out.contains("docs/develop/store-map.md:"), "{out}");
    })
    .unwrap();
}

/// The exit code of `cargo clippy ARGS` on the feature-gate fixture (its own temp target dir).
fn clippy_on_feature_gate(b: &saman::Blocking, args: &[&str]) -> i32 {
    let target = tempfile::tempdir().unwrap();
    let cargo = stig::var("CARGO").unwrap_or_else(|| "cargo".into());
    let out = Command::new(cargo)
        .args(["clippy", "--offline", "--manifest-path"])
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/feature_gate/Cargo.toml"))
        .args(args)
        .args(["--", "-D", "warnings"])
        .env("CARGO_TARGET_DIR", target.path())
        .output(b)
        .unwrap();
    out.status.code().unwrap_or(-1)
}

/// The gate's `clippy` stage passes `--all-features` (tooling/drgnx-cache-lib.sh): an error behind a feature that no
/// other stage names fails it, and the same crate is clean without the feature.
#[test]
fn an_error_behind_a_feature_fails_the_all_features_clippy() {
    saman::entry(|b| {
        assert_eq!(
            clippy_on_feature_gate(b, &[]),
            0,
            "default features are clean"
        );
        assert_ne!(
            clippy_on_feature_gate(b, &["--all-features"]),
            0,
            "--all-features must reach the feature-gated error"
        );
    })
    .unwrap();
}

#[test]
fn a_flush_outside_the_files_owner_is_refused() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (code, out) = run(b, ws.path(), &[]);
        assert_eq!(code, 1, "{out}");
        // `sync_all()`, `sync_data()` and `fsync(..)` flush a file: only eitri's `sync` does; a method of the same name
        // that takes an argument is another call
        let hits = lines(
            &out,
            "crates/bad/src/fsync.rs",
            "[files/no-fsync-outside-owner]",
        );
        let at: Vec<&str> = hits.iter().map(|l| l.split(':').nth(1).unwrap()).collect();
        assert_eq!(at, ["5", "6", "7"], "{out}");
        assert!(
            !out.lines()
                .any(|l| l.starts_with("crates/villa/") && l.contains("no-fsync-outside-owner")),
            "{out}"
        );
    })
    .unwrap();
}

/// In a module that writes files of a project, only the safe write writes: each other write is a finding, a test's is not.
#[test]
fn a_write_past_the_safe_write_is_refused_in_a_module_that_writes_project_files() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (_, out) = run(b, ws.path(), &[]);
        let hits = lines(
            &out,
            "crates/bad/src/project_write.rs",
            "[files/project-write-past-safe-write]",
        );
        let at: Vec<&str> = hits.iter().map(|l| l.split(':').nth(1).unwrap()).collect();
        assert_eq!(at, ["9", "10", "11", "12", "14"], "{out}");
    })
    .unwrap();
}

/// In a module that holds files with texts, only the one function removes a file.
#[test]
fn a_removal_outside_the_one_function_is_refused() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (_, out) = run(b, ws.path(), &[]);
        let hits = lines(
            &out,
            "crates/bad/src/removal.rs",
            "[files/project-write-past-safe-write]",
        );
        let at: Vec<&str> = hits.iter().map(|l| l.split(':').nth(1).unwrap()).collect();
        assert_eq!(at, ["10", "15", "19", "23", "27"], "{out}");
    })
    .unwrap();
}

/// The seccomp listener is njosn's alone: each name of one is a finding outside the owner.
#[test]
fn no_listener_outside_owner_refuses_each_pattern() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (_, out) = run(b, ws.path(), &[]);
        let hits = lines(
            &out,
            "crates/bad/src/listener.rs",
            "[seccomp-listener/no-listener-outside-owner]",
        );
        let at: Vec<&str> = hits.iter().map(|l| l.split(':').nth(1).unwrap()).collect();
        // the flag, the answer, the ioctl, the continue flag, the add-fd flag, the number, and rustix's `pidfd_getfd`
        assert_eq!(at, ["3", "4", "5", "6", "7", "8", "13"], "{out}");
    })
    .unwrap();
}

/// A filter that has no listener uses none of the names.
#[test]
fn a_filter_without_a_listener_stays_allowed() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (_, out) = run(b, ws.path(), &[]);
        assert!(
            !out.lines()
                .any(|l| l.starts_with("crates/bad/src/listener_free.rs")),
            "{out}"
        );
    })
    .unwrap();
}

/// A WAL checkpoint is the store owner's sync thread's, in its one file (`sync.rs` of the owner's crate): the text
/// `wal_checkpoint` in the code of another file is a finding, in the owner's own crate too. A test may name it.
#[test]
fn a_wal_checkpoint_outside_the_owners_sync_file_is_refused() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (_, out) = run(b, ws.path(), &[]);
        assert_eq!(
            state_lines(&out, "checkpoint.rs", "no-checkpoint-outside-sync"),
            ["2"],
            "{out}"
        );
        assert!(
            lines(
                &out,
                "crates/owner/src/sync.rs",
                "[store/no-checkpoint-outside-sync]"
            )
            .is_empty(),
            "{out}"
        );
    })
    .unwrap();
}

/// Only tests turn a test feature (`test-support`, `test-hooks`) on: a normal or build dependency that turns one on, and
/// a product feature that names `<dep>/test-support` or `<dep>/test-hooks`, are findings at their manifest lines. A
/// dev-dependency and the crate's own test features (which may forward to either name) are not, nor is any line of a
/// crate that is only ever a dev-dependency (a test harness such as raun): all of it is test code.
#[test]
fn a_test_support_feature_turned_on_outside_the_tests_is_refused() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (code, out) = run(b, ws.path(), &[]);
        assert_eq!(code, 1, "{out}");
        let found = lines(
            &out,
            "crates/hub/stately/Cargo.toml",
            "[standards/no-test-support-in-deps]",
        );
        let at: Vec<&str> = found.iter().filter_map(|l| l.split(':').nth(1)).collect();
        assert_eq!(at, ["11", "14", "23", "24"], "{out}");
        // owner: its own test features; fuzzy: only a dev-dependency, so all of it is test code
        for clean in ["crates/owner/Cargo.toml", "crates/fuzzy/Cargo.toml"] {
            assert!(
                lines(&out, clean, "[standards/no-test-support-in-deps]").is_empty(),
                "{clean}: {out}"
            );
        }
    })
    .unwrap();
}

/// Only the store owner depends on `rusqlite`: a crate's own dependency on it is a finding at its manifest's line, the
/// owner's is not.
#[test]
fn a_crate_but_the_store_owner_that_depends_on_rusqlite_is_refused() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (code, out) = run(b, ws.path(), &[]);
        assert_eq!(code, 1, "{out}");
        let found = lines(
            &out,
            "crates/hub/stately/Cargo.toml",
            "[store/no-sqlite-dep]",
        );
        let at: Vec<&str> = found.iter().filter_map(|l| l.split(':').nth(1)).collect();
        assert_eq!(at, ["10"], "{out}");
        assert!(
            lines(&out, "crates/owner/Cargo.toml", "[store/no-sqlite-dep]").is_empty(),
            "{out}"
        );
    })
    .unwrap();
}

/// A struct field, a `static` or a typed `let` that holds a `Connection` (rusqlite's or urdr's, by path, `use` or inside
/// another type) is a finding outside the store owner; a borrowed one (`&Connection`), another crate's `Connection` and
/// test code are not. Test code includes code that only `test-support` builds (`no-test-support-in-deps` keeps it out
/// of a product build); a cfg that also holds outside the tests (`any(test, unix)`) is product code.
#[test]
fn a_connection_held_outside_the_store_owner_is_refused() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (_, out) = run(b, ws.path(), &[]);
        assert_eq!(
            state_lines(&out, "conn.rs", "no-raw-connection"),
            ["5", "6", "10", "13", "43"],
            "{out}"
        );
    })
    .unwrap();
}

/// SQL text that starts with `pragma` (any case, after blanks) is a finding outside the store owner: the owner sets a
/// store's pragmas. A `pragma_…` table function inside a query, the owner's own text and test code are not.
#[test]
fn a_pragma_outside_the_store_owner_is_refused() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (_, out) = run(b, ws.path(), &[]);
        assert_eq!(
            state_lines(&out, "pragma.rs", "no-pragma"),
            ["2", "3"],
            "{out}"
        );
        assert!(
            lines(&out, "crates/owner/src/sync.rs", "[store/no-pragma]").is_empty(),
            "{out}"
        );
    })
    .unwrap();
}

/// A test opens a store on one path a second time only after the first one's end (the lease review: "restart = end,
/// then open"; a drop on a runtime asks the store thread to stop and frees the lease later). The open is the call, or a
/// helper of the file that opens and does not end; the path is the call's argument text. A drop between is no end; an
/// end, another file, a helper that ends its own store, product code and the store owner's tests are not findings.
#[test]
fn a_test_that_opens_a_store_again_with_no_end_between_is_refused() {
    saman::entry(|b| {
        let ws = fixture(b);
        let (_, out) = run(b, ws.path(), &[]);
        assert_eq!(
            state_lines(&out, "reopen.rs", "reopen-without-end"),
            ["29", "41"],
            "{out}"
        );
        assert!(
            lines(
                &out,
                "crates/owner/src/reopen_own.rs",
                "[store/reopen-without-end]"
            )
            .is_empty(),
            "{out}"
        );
    })
    .unwrap();
}

/// `reopen-without-end` is enforced in every crate, marked `state` or not: a crate not marked `state` fails on each of
/// its findings, which go when the file goes.
#[test]
fn reopen_without_end_is_enforced_on_a_crate_not_marked_state() {
    saman::entry(|b| {
        let ws = fixture(b);
        let table = ws.path().join("standards.toml");
        let text = get(b, &table).unwrap();
        put(
            b,
            &table,
            text.replace(
                "stately = { clean = true, state = true }",
                "stately = { clean = true }",
            ),
        )
        .unwrap();
        let (_, with) = run(b, ws.path(), &[]);
        eitri::fs::remove_file(b, ws.path().join("crates/hub/stately/src/reopen.rs")).unwrap();
        let (_, without) = run(b, ws.path(), &[]);
        assert_eq!(enforced(&with), enforced(&without) + 2, "{with}");
    })
    .unwrap();
}
