//! The cargo preset's `fresh-only`: a stage that starts from a build and may not compile stops at cargo's first unit that
//! is not fresh, and its last line says which and why (docs/guide/job-packs.md, "Start from a build"). Real cargo, on a
//! crate with no dependency.

use std::path::PathBuf;

/// The crate under test: its test prints what a compile and the preset's own line look like, and builds a second crate
/// into the same target folder.
const LIB: &str = r#"
#[test]
fn a_test_that_talks_like_a_build_and_builds() {
    println!("   Compiling x v9.9.9");
    println!("drgnx: not fresh: x v9.9.9 (lib): a test said so");
    let built = std::process::Command::new(env!("CARGO"))
        .args(["build", "--offline", "--manifest-path", "inner/Cargo.toml"])
        .status()
        .unwrap();
    assert!(built.success());
}
"#;

struct Tree {
    d: tempfile::TempDir,
}

impl Tree {
    fn new(b: &saman::Blocking) -> Self {
        let t = Tree {
            d: tempfile::tempdir().unwrap(),
        };
        for (dir, name) in [("", "fresh-x"), ("inner", "inner-x")] {
            eitri::fs::create_dir_all(b, t.path(dir).join("src")).unwrap();
            t.write(
                b,
                &format!("{dir}/Cargo.toml"),
                &format!(
                    "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n"
                ),
            );
        }
        t.write(b, "src/lib.rs", LIB);
        t.write(b, "inner/src/lib.rs", "pub fn one() -> u8 {\n    1\n}\n");
        t
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.d.path().join(rel.trim_start_matches('/'))
    }

    fn write(&self, b: &saman::Blocking, rel: &str, text: &str) {
        hlaup::write(b, &self.path(rel), text).unwrap();
    }

    /// `cargo ARGS` of this tree behind the preset's script, as a job runs it: with or without the runner's variable. The
    /// exit code, the standard output and the log.
    fn cargo(&self, b: &saman::Blocking, no_compile: bool, args: &[&str]) -> Ran {
        let script = vordr::preset::builtin("cargo").unwrap().fresh_only.unwrap();
        let mut argv: Vec<std::ffi::OsString> =
            vec!["-c".into(), script.into(), "bash".into(), "cargo".into()];
        argv.extend(args.iter().map(std::ffi::OsString::from));
        let target = self.path("target");
        // the toolchain's own folders, where this machine names them
        let kept: Vec<(&str, std::ffi::OsString)> = ["PATH", "CARGO_HOME", "RUSTUP_HOME"]
            .into_iter()
            .filter_map(|k| stig::var_os(k).map(|v| (k, v)))
            .collect();
        let mut vars: Vec<(&str, &std::ffi::OsStr)> =
            kept.iter().map(|(k, v)| (*k, v.as_os_str())).collect();
        vars.push(("CARGO_TARGET_DIR", target.as_os_str()));
        if no_compile {
            vars.push(("DRGNX_NO_COMPILE", "1".as_ref()));
        }
        let out = draugr::run(
            b,
            draugr::Spec {
                program: "bash".into(),
                args: argv,
                env: draugr::env::build(&[], &[], &vars),
                cwd: Some(self.d.path().to_path_buf()),
                stdin_null: true,
                pass_fds: Vec::new(),
                new_session: false,
            },
            std::time::Duration::from_secs(300),
        )
        .unwrap();
        Ran {
            code: out.status.code(),
            out: String::from_utf8_lossy(&out.stdout).to_string(),
            log: String::from_utf8_lossy(&out.stderr).to_string(),
        }
    }
}

#[derive(Debug)]
struct Ran {
    code: Option<i32>,
    out: String,
    log: String,
}

const BUILD: &[&str] = &["build", "--offline"];
const TEST: &[&str] = &["test", "--offline", "--lib", "--", "--nocapture"];

/// [D] a fresh tree passes with the variable, and what a test prints or builds is not the preset's business; a changed
/// source file is named, and nothing of it is compiled; without the variable the same tree compiles
#[test]
fn a_stage_that_may_not_compile_stops_at_the_first_unit_that_is_not_fresh() {
    saman::entry(|b| {
        let t = Tree::new(b);
        let first = t.cargo(b, false, &["test", "--offline", "--lib", "--no-run"]);
        assert_eq!(first.code, Some(0), "{first:?}");

        let fresh = t.cargo(b, true, TEST);
        assert_eq!(fresh.code, Some(0), "{fresh:?}");
        assert!(fresh.out.contains("Compiling x v9.9.9"), "{fresh:?}");
        assert!(
            !fresh.log.lines().any(|l| l.starts_with("drgnx: not fresh")),
            "{fresh:?}"
        );

        t.write(b, "src/lib.rs", &format!("{LIB}\npub fn more() {{}}\n"));
        let stale = t.cargo(b, true, TEST);
        assert_eq!(stale.code, Some(101), "{stale:?}");
        let last = stale.log.lines().last().unwrap_or_default();
        assert!(
            last.starts_with("drgnx: not fresh: fresh-x v0.1.0 (test): "),
            "{stale:?}"
        );
        assert!(last.contains("src/lib.rs"), "{stale:?}");
        assert!(!stale.log.contains("Finished"), "{stale:?}");
        assert!(!stale.out.contains("Compiling x"), "no test ran: {stale:?}");

        let after = t.cargo(b, false, TEST);
        assert_eq!(after.code, Some(0), "{after:?}");

        // a unit that was never built has no line of cargo's that says why
        let new = t.cargo(b, true, BUILD);
        assert_eq!(new.code, Some(101), "{new:?}");
        assert_eq!(
            new.log.lines().last(),
            Some("drgnx: not fresh: fresh-x v0.1.0 (lib): no earlier build of this unit"),
            "{new:?}"
        );
        assert!(!new.log.contains("Finished"), "{new:?}");
    })
    .unwrap();
}
