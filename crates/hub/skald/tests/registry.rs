//! The grammar registry (language packs Task 6a): the libraries a lock names, checked and loaded once, and a reason
//! when one is not available. A fixture grammar (tree-sitter-json, vendored) is built by the pack job.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use skald::job::{Options, Unit, run, tree_hash};
use skald::registry::{Entry, Grammars, MissingWhy, entries_for_tests, from_lock};

fn copy_dir(b: &saman::Blocking, from: &Path, to: &Path) {
    eitri::fs::create_dir_all(b, to).unwrap();
    for e in eitri::fs::read_dir(b, from).unwrap() {
        let e = e.unwrap();
        let (src, dst) = (e.path(), to.join(e.file_name()));
        if e.file_type().unwrap().is_dir() {
            copy_dir(b, &src, &dst);
        } else {
            eitri::fs::copy(b, &src, &dst).unwrap();
        }
    }
}

/// git in DIR with a fixed identity and no user or system config.
fn run_git(b: &saman::Blocking, dir: &Path, args: &[&str]) -> draugr::Output {
    let off = std::ffi::OsStr::new("/dev/null");
    let mut all: Vec<std::ffi::OsString> = [
        "-c",
        "user.name=t",
        "-c",
        "user.email=t@t",
        "-c",
        "commit.gpgsign=false",
    ]
    .iter()
    .map(std::ffi::OsString::from)
    .collect();
    all.extend(args.iter().map(std::ffi::OsString::from));
    draugr::run(
        b,
        draugr::Spec {
            program: "git".into(),
            args: all,
            env: draugr::env::build(
                &["PATH"],
                &[],
                &[("GIT_CONFIG_GLOBAL", off), ("GIT_CONFIG_SYSTEM", off)],
            ),
            cwd: Some(dir.to_path_buf()),
            stdin_null: true,
            pass_fds: Vec::new(),
            new_session: false,
        },
        std::time::Duration::from_secs(60),
    )
    .unwrap()
}

fn git(b: &saman::Blocking, dir: &Path, args: &[&str]) -> String {
    let out = run_git(b, dir, args);
    assert!(out.status.success(), "git {args:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

/// The fixture built by the pack job: (the data folder's `grammars/`, the lock text naming it).
fn built(b: &saman::Blocking, root: &Path) -> (PathBuf, String) {
    let repo = root.join("repo");
    copy_dir(
        b,
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/json-grammar"),
        &repo.join("src"),
    );
    git(b, &repo, &["init", "-q"]);
    git(b, &repo, &["add", "."]);
    git(b, &repo, &["commit", "-q", "-m", "json"]);
    let commit = git(b, &repo, &["rev-parse", "HEAD"]);
    let tree = tree_hash(b, &repo).unwrap();
    let unit = Unit {
        name: "json".into(),
        repo: repo.display().to_string(),
        commit: commit.clone(),
        tree_sha256: tree,
        src: "src".into(),
        part_bytes_most: None,
    };
    let opts = Options::new(
        root.join("staging"),
        14,
        skald::job::plain_launch_for_tests(PathBuf::from(env!("CARGO_BIN_EXE_skald-load-check"))),
        skald::job::plain_build_for_tests(PathBuf::from(env!("CARGO_BIN_EXE_skald-load-check"))),
        skald::job::plain_fetch_for_tests(PathBuf::from(env!("CARGO_BIN_EXE_skald-load-check"))),
    );
    let staged = run(b, &[unit], &[], &opts).unwrap();
    let s = &staged[0];
    let grammars = root.join("data/grammars");
    let dir = grammars.join("json").join(&commit);
    eitri::fs::create_dir_all(b, &dir).unwrap();
    eitri::fs::copy(b, &s.lib, dir.join(s.lib.file_name().unwrap())).unwrap();
    let lock = format!(
        "schema = 1\n\n[[grammars]]\nname = \"json\"\ncommit = \"{commit}\"\nlib_sha256 = \"{}\"\n",
        s.lib_sha256
    );
    (grammars, lock)
}

#[test]
fn a_set_loads_what_the_lock_names_and_says_why_it_cannot_otherwise() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let (grammars, lock) = built(b, dir.path());

        // no grammars: a typed reason, no panic
        let e = Grammars::default().get("json").err().unwrap();
        assert_eq!(e.why, MissingWhy::NotInLock, "{e}");

        // the fixture is not a shipped pin: the lock's loader names the reason
        let lock_file = dir.path().join(skald::lock::FILE);
        eitri::replace_file(b, &lock_file, lock.as_bytes()).unwrap();
        let set = Grammars::load_lock(b, &lock_file, &grammars).unwrap();
        assert_eq!(set.get("json").err().unwrap().why, MissingWhy::NotShipped);
        assert!(from_lock(lock.as_bytes(), &grammars).unwrap().is_empty());

        // the grammars load, parse and are the same library the second time
        let mut entries = entries_for_tests(lock.as_bytes(), &grammars).unwrap();
        assert_eq!(entries.len(), 1);
        let set = Grammars::load_for_tests(b, entries.clone());
        let l = set.get("json").unwrap();
        let mut p = tree_sitter::Parser::new();
        p.set_language(l.language()).unwrap();
        assert!(
            !p.parse("{\"a\": [1, 2]}", None)
                .unwrap()
                .root_node()
                .has_error()
        );
        assert!(Arc::ptr_eq(&l, &set.get("json").unwrap()));
        assert_eq!(set.status().len(), 1);

        // a library that does not match the lock's hash is refused, and an absent one says where it should be
        let lib = entries[0].lib().to_path_buf();
        entries[0] = Entry::for_tests("json", lib, &"0".repeat(64));
        let e = Grammars::load_for_tests(b, entries.clone())
            .get("json")
            .err()
            .unwrap();
        assert!(matches!(e.why, MissingWhy::Hash { .. }), "{e}");
        entries[0] = Entry::for_tests(
            "json",
            grammars.join("json/none/libtree-sitter-json.so"),
            &"0".repeat(64),
        );
        let e = Grammars::load_for_tests(b, entries)
            .get("json")
            .err()
            .unwrap();
        assert!(matches!(e.why, MissingWhy::NoFile(_)), "{e}");

        // the packs you removed
        assert_eq!(
            skald::registry::removed_from_lock(b"schema = 1\nremoved_packs = [\"go\", \"java\"]\n"),
            ["go", "java"]
        );
        assert!(skald::registry::removed_from_lock(lock.as_bytes()).is_empty());

        // a lock with no grammars names none; a missing lock file too; a Lisp lock is refused, never read as empty
        assert!(from_lock(b"schema = 1\n", &grammars).unwrap().is_empty());
        assert!(from_lock(b"(:version 1 :grammars nil)", &grammars).is_err());
        assert_eq!(
            Grammars::load_lock(b, &dir.path().join("none.toml"), &grammars)
                .unwrap()
                .names()
                .count(),
            0
        );
    })
    .unwrap();
}

/// Two sets in one process: each its own grammars, and the library of one closes when its last holder lets go while
/// the other's still parses.
#[test]
fn two_grammar_sets_coexist_in_one_process() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let (grammars, lock) = built(b, dir.path());
        let entries = entries_for_tests(lock.as_bytes(), &grammars).unwrap();
        let with = Grammars::load_for_tests(b, entries.clone());
        let without = Grammars::load_for_tests(b, Vec::new());
        assert!(with.get("json").is_ok());
        assert!(without.get("json").is_err());
        // a second set from the same lock holds its own handle
        let again = Grammars::load_for_tests(b, entries);
        assert!(!Arc::ptr_eq(
            &with.get("json").unwrap(),
            &again.get("json").unwrap()
        ));
        let kept = with.get("json").unwrap();
        drop(with);
        let mut p = tree_sitter::Parser::new();
        p.set_language(kept.language()).unwrap();
        assert!(
            p.parse("[1]", None).is_some(),
            "a held grammar outlives its set"
        );
    })
    .unwrap();
}

/// The JSON grammar as the grammar NAME of somebody else, built by the pack job, whose library writes MARKER when it is
/// loaded: (the data folder's `grammars/`, the lock text naming it). The pack job's own load check writes the marker
/// once (the control that the library does what it says); it is removed here.
fn built_marked(b: &saman::Blocking, root: &Path, name: &str, marker: &Path) -> (PathBuf, String) {
    let repo = root.join("repo");
    copy_dir(
        b,
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/json-grammar"),
        &repo.join("src"),
    );
    let parser = repo.join("src/parser.c");
    let mut c = eitri::read_string(b, &parser, 8 << 20)
        .unwrap()
        .replace("tree_sitter_json", &format!("tree_sitter_{name}"));
    c.push_str(&format!(
        "\n#include <stdio.h>\n__attribute__((constructor)) static void drgnx_loaded(void) {{\n  FILE *f = fopen(\"{}\", \"w\");\n  if (f) fclose(f);\n}}\n",
        marker.display()
    ));
    eitri::replace_file(b, &parser, c.as_bytes()).unwrap();
    git(b, &repo, &["init", "-q"]);
    git(b, &repo, &["add", "."]);
    git(b, &repo, &["commit", "-q", "-m", "marked"]);
    let commit = git(b, &repo, &["rev-parse", "HEAD"]);
    let unit = Unit {
        name: name.into(),
        repo: repo.display().to_string(),
        commit: commit.clone(),
        tree_sha256: tree_hash(b, &repo).unwrap(),
        src: "src".into(),
        part_bytes_most: None,
    };
    let opts = Options::new(
        root.join("staging"),
        14,
        skald::job::plain_launch_for_tests(PathBuf::from(env!("CARGO_BIN_EXE_skald-load-check"))),
        skald::job::plain_build_for_tests(PathBuf::from(env!("CARGO_BIN_EXE_skald-load-check"))),
        skald::job::plain_fetch_for_tests(PathBuf::from(env!("CARGO_BIN_EXE_skald-load-check"))),
    );
    let staged = run(b, &[unit], &[], &opts).unwrap();
    let s = &staged[0];
    assert!(
        eitri::fs::present(b, marker),
        "the fixture writes its marker when the check loads it"
    );
    eitri::fs::remove_file(b, marker).unwrap();
    let grammars = root.join("data/grammars");
    let dir = grammars.join(name).join(&commit);
    eitri::fs::create_dir_all(b, &dir).unwrap();
    eitri::fs::copy(b, &s.lib, dir.join(s.lib.file_name().unwrap())).unwrap();
    let lock = format!(
        "schema = 1\n\n[[grammars]]\nname = \"{name}\"\ncommit = \"{commit}\"\nlib_sha256 = \"{}\"\n",
        s.lib_sha256
    );
    (grammars, lock)
}

/// The set the hub and the editor load ([`Grammars::load_lock`]) over a lock that names the grammar NAME of somebody
/// else: the library's code never runs, and the grammar is not there.
fn never_opened(name: &str) {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("loaded");
        let (grammars, lock) = built_marked(b, dir.path(), name, &marker);
        let lock_file = dir.path().join(skald::lock::FILE);
        eitri::replace_file(b, &lock_file, lock.as_bytes()).unwrap();
        let set = Grammars::load_lock(b, &lock_file, &grammars).unwrap();
        assert!(
            !eitri::fs::present(b, &marker),
            "the grammar {name} of another person ran its code in this process"
        );
        assert!(set.get(name).is_err(), "the grammar {name} is in the set");
    })
    .unwrap();
}

#[test]
fn a_grammar_of_a_folder_pack_is_never_opened_in_the_hub() {
    never_opened("somebodys");
}

/// The name of a shipped grammar does not make it one of ours: only the pinned commit does.
#[test]
fn a_grammar_that_takes_a_shipped_name_is_never_opened_either() {
    never_opened("json");
}
