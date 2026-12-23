//! The conformance shards' program (`test/jobs/conformance.sh`), run with small programs in the place of cargo, jq and `domr`:
//! which runs of a shard end red.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use stofn::proc::Command;

const SCRIPT: &str = include_str!("../../test/jobs/conformance.sh");

fn put(b: &saman::Blocking, path: &Path, text: &str) {
    eitri::fs::create_dir_all(b, path.parent().unwrap()).unwrap();
    eitri::fs::write(b, path, text).unwrap();
}

fn program(b: &saman::Blocking, path: &Path, body: &str) {
    put(b, path, &format!("#!/bin/sh\n{body}\n"));
    eitri::fs::set_permissions(b, path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// The exit code and the output of a shard whose `domr` prints ROWS and ends with CODE; SELECTED are the words after `--`.
fn shard(b: &saman::Blocking, rows: &str, code: i32, selected: &[&str]) -> (Option<i32>, String) {
    let d = tempfile::tempdir().unwrap();
    let at = |p: &str| d.path().join(p);
    put(b, &at("conformance.sh"), SCRIPT);
    put(b, &at("test/packs/hub-grammars.sh"), "echo 'export G=g'\n");
    put(b, &at("rows"), rows);
    program(b, &at("bin/cargo"), "exit 0");
    program(b, &at("bin/jq"), "echo 0");
    program(
        b,
        &at("target/debug/domr"),
        &format!("cat rows\nexit {code}"),
    );
    let path = stig::var("PATH").unwrap_or_default();
    let out = Command::new("bash")
        .args(["conformance.sh", "grammars", "models", "-j", "1", "--"])
        .args(selected)
        .current_dir(d.path())
        .env("PATH", format!("{}:{path}", at("bin").display()))
        .env("CARGO_TARGET_DIR", at("target"))
        .env("CONFORMANCE_SHARD", "1/3")
        .output(b)
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (out.status.code(), text)
}

/// [D] A shard of a whole run that ran no row (no line at all, or skips only) proves nothing, so it ends red. The pack's
/// `expect` does not say this while it has `min-ran = 0`. A selection may leave a shard with no row; the end of `domr` and
/// its lines stay as they are.
#[test]
fn a_shard_of_a_whole_run_that_ran_no_row_is_red() {
    saman::entry(|b| {
        for none in [
            "",
            "SKIP a/b (needs podman)\n0 passed, 1 skipped, 0 failed\n",
        ] {
            let (code, text) = shard(b, none, 0, &[]);
            assert_ne!(code, Some(0), "{none:?}: {text}");
            assert!(text.contains("ran no row"), "{none:?}: {text}");
            assert!(text.contains(none), "its lines are gone: {text}");
        }
        for (rows, end, selected) in [
            ("PASS a/b\nSKIP a/c (why)\n", 0, &[][..]),
            ("FAIL a/b: why\n", 1, &[]),
            ("domr: no row matches --only x/*\n", 0, &["--only=x/*"]),
        ] {
            let (code, text) = shard(b, rows, end, selected);
            assert_eq!(code, Some(end), "{rows:?}: {text}");
            assert!(text.contains(rows), "its lines are gone: {text}");
        }
    })
    .unwrap();
}
