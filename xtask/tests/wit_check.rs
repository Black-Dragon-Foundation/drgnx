//! `cargo xtask wit-check` against a throwaway git repository: the file at the last tag against the file now.

use std::path::Path;

use stofn::proc::Command;

/// TEXT as the whole file at PATH, through the files standard's owner.
fn put(b: &saman::Blocking, path: impl AsRef<Path>, text: impl AsRef<[u8]>) -> std::io::Result<()> {
    eitri::fs::write(b, path, text)
}

const V1: &str = "package acme:api@0.1.0;\ninterface i {\n  f: func();\n}\nworld w { import i; }\n";

fn git(b: &saman::Blocking, dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.org",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .env(stig::HOME_VAR, dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .output(b)
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn check(b: &saman::Blocking, dir: &Path) -> (i32, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_xtask"))
        .arg("wit-check")
        .arg("--root")
        .arg(dir)
        .output(b)
        .unwrap();
    (
        out.status.code().unwrap_or(-1),
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
    )
}

fn repo(b: &saman::Blocking) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let wit = dir.path().join("crates/ext/mal/drgnx.wit");
    eitri::fs::create_dir_all(b, wit.parent().unwrap()).unwrap();
    put(b, &wit, V1).unwrap();
    git(b, dir.path(), &["init", "-q"]);
    git(b, dir.path(), &["add", "."]);
    git(b, dir.path(), &["commit", "-q", "-m", "api"]);
    git(b, dir.path(), &["tag", "api-v0.1.0"]);
    dir
}

#[test]
fn wit_check_reads_the_last_tag() {
    saman::entry(|b| {
        let dir = repo(b);
        let wit = dir.path().join("crates/ext/mal/drgnx.wit");
        let (code, out) = check(b, dir.path());
        assert_eq!(code, 0, "{out}");

        // an added function, no bump
        put(
            b,
            &wit,
            V1.replace("f: func();", "f: func();\n  g: func();"),
        )
        .unwrap();
        let (code, out) = check(b, dir.path());
        assert_eq!(code, 1, "{out}");
        assert!(out.contains("patch bump"), "{out}");

        // the bump
        let bumped = V1
            .replace("0.1.0", "0.1.1")
            .replace("f: func();", "f: func();\n  g: func();");
        put(b, &wit, bumped).unwrap();
        let (code, out) = check(b, dir.path());
        assert_eq!(code, 0, "{out}");
    })
    .unwrap();
}

#[test]
fn wit_check_passes_without_a_tag() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let wit = dir.path().join("crates/ext/mal/drgnx.wit");
        eitri::fs::create_dir_all(b, wit.parent().unwrap()).unwrap();
        put(b, &wit, V1).unwrap();
        git(b, dir.path(), &["init", "-q"]);
        let (code, out) = check(b, dir.path());
        assert_eq!(code, 0, "{out}");
        assert!(out.contains("nothing to compare"), "{out}");
    })
    .unwrap();
}

#[test]
fn wit_check_ignores_other_tags_and_fails_when_the_baseline_lacks_the_file() {
    saman::entry(|b| {
        // a tag that is not an API release tag is not a baseline: the check passes with nothing to compare
        let dir = tempfile::tempdir().unwrap();
        put(b, dir.path().join("README"), "x").unwrap();
        git(b, dir.path(), &["init", "-q"]);
        git(b, dir.path(), &["add", "."]);
        git(b, dir.path(), &["commit", "-q", "-m", "first"]);
        git(b, dir.path(), &["tag", "v9.9.9"]);
        let wit = dir.path().join("crates/ext/mal/drgnx.wit");
        eitri::fs::create_dir_all(b, wit.parent().unwrap()).unwrap();
        put(b, &wit, V1).unwrap();
        let (code, out) = check(b, dir.path());
        assert_eq!(code, 0, "{out}");
        assert!(out.contains("no api-v* tag"), "{out}");
        // an API tag on a tree without the file fails closed
        git(b, dir.path(), &["tag", "api-v0.0.1"]);
        let (code, out) = check(b, dir.path());
        assert_eq!(code, 1, "{out}");
        assert!(out.contains("the baseline must hold the API file"), "{out}");
    })
    .unwrap();
}
