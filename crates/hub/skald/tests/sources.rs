//! A pack's source comes from a repository: the rules of git's child (nothing of the user's configuration, no hook, no
//! submodule, no filter, one commit), and an install that fails. The child is the real one (`skald-load-check packs
//! fetch`) with no sandbox, so a local folder stands for the repository; no network is used.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use skald::fetch::HEAD;
use skald::installed::{self, Origin, Record};
use skald::job::{
    FetchLaunch, JobStart, Options, Unit, fetch_tree, plain_build_for_tests,
    plain_launch_for_tests, tree_hash,
};
use skald::operate::{BuildError, Offer, build};

use crate::job::git;

fn program() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_skald-load-check"))
}

/// The job's options, git's child with HOME as the user's home.
pub(super) fn options(staging: &Path, home: &Path) -> Options {
    let home = home.to_path_buf();
    let fetch: FetchLaunch = Arc::new(move |_, job| {
        Ok(JobStart {
            spec: draugr::Spec {
                program: program(),
                args: job.args(),
                env: draugr::env::build(
                    &["PATH", "LANG", "TMPDIR"],
                    &[],
                    &[(stig::HOME_VAR, home.as_os_str())],
                ),
                cwd: None,
                stdin_null: true,
                pass_fds: Vec::new(),
                new_session: false,
            },
            end: Box::new(|_| None),
        })
    });
    Options::new(
        staging.to_path_buf(),
        14,
        plain_launch_for_tests(program()),
        plain_build_for_tests(program()),
        fetch,
    )
}

/// A repository in ROOT/NAME with FILES committed: its folder and its commit.
fn repository(
    b: &saman::Blocking,
    root: &Path,
    name: &str,
    files: &[(&str, &str)],
) -> (PathBuf, String) {
    let repo = root.join(name);
    eitri::fs::create_dir_all(b, &repo).unwrap();
    git(b, &repo, &["init", "-q"]);
    let commit = committed(b, &repo, files);
    (repo, commit)
}

fn committed(b: &saman::Blocking, repo: &Path, files: &[(&str, &str)]) -> String {
    for (file, text) in files {
        eitri::fs::write(b, repo.join(file), text).unwrap();
    }
    git(b, repo, &["add", "."]);
    git(b, repo, &["commit", "-q", "-m", "files"]);
    git(b, repo, &["rev-parse", "HEAD"])
}

fn program_at(b: &saman::Blocking, at: &Path, marker: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let text = format!("#!/bin/sh\n: > '{}'\ncat\n", marker.display());
    eitri::fs::write(b, at, text).unwrap();
    eitri::fs::set_permissions(b, at, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// A home whose git configuration is CONFIG.
fn home(b: &saman::Blocking, root: &Path, config: &str) -> PathBuf {
    let home = root.join("home");
    eitri::fs::create_dir_all(b, &home).unwrap();
    eitri::fs::write(b, home.join(".gitconfig"), config).unwrap();
    home
}

fn read(b: &saman::Blocking, at: &Path) -> String {
    eitri::fs::read_to_string(b, at).unwrap()
}

#[test]
fn a_fetch_reads_no_config_of_the_user() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (good, commit) = repository(b, d.path(), "good", &[("a.txt", "good")]);
        let (other, _) = repository(b, d.path(), "other", &[("a.txt", "other")]);
        // read, it would send git to the other repository
        let config = format!(
            "[url \"{}\"]\n\tinsteadOf = {}\n",
            other.display(),
            good.display()
        );
        let opts = options(&d.path().join("staging"), &home(b, d.path(), &config));
        let dest = d.path().join("dest");
        let at = fetch_tree(b, &good.display().to_string(), &commit, &dest, &opts).unwrap();
        assert_eq!(at, commit);
        assert_eq!(read(b, &dest.join("a.txt")), "good");
    })
    .unwrap();
}

#[test]
fn a_hook_of_the_repository_never_runs() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (repo, commit) = repository(b, d.path(), "repo", &[("a.txt", "a")]);
        let marker = d.path().join("ran");
        let (hooks, template) = (d.path().join("hooks"), d.path().join("template"));
        for folder in [&hooks, &template.join("hooks"), &repo.join(".git/hooks")] {
            eitri::fs::create_dir_all(b, folder).unwrap();
            program_at(b, &folder.join("post-checkout"), &marker);
        }
        let config = format!(
            "[core]\n\thooksPath = {}\n[init]\n\ttemplateDir = {}\n",
            hooks.display(),
            template.display()
        );
        let opts = options(&d.path().join("staging"), &home(b, d.path(), &config));
        let dest = d.path().join("dest");
        fetch_tree(b, &repo.display().to_string(), &commit, &dest, &opts).unwrap();
        assert!(!eitri::fs::present(b, &marker));
    })
    .unwrap();
}

#[test]
fn a_submodule_is_never_fetched() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (sub, at) = repository(b, d.path(), "sub", &[("inside.txt", "inside")]);
        let modules = format!(
            "[submodule \"sub\"]\n\tpath = sub\n\turl = {}\n",
            sub.display()
        );
        let (repo, _) = repository(b, d.path(), "repo", &[(".gitmodules", &modules)]);
        let link = format!("160000,{at},sub");
        git(b, &repo, &["update-index", "--add", "--cacheinfo", &link]);
        git(b, &repo, &["commit", "-q", "-m", "a submodule"]);
        let commit = git(b, &repo, &["rev-parse", "HEAD"]);
        let opts = options(&d.path().join("staging"), &home(b, d.path(), ""));
        let dest = d.path().join("dest");
        fetch_tree(b, &repo.display().to_string(), &commit, &dest, &opts).unwrap();
        assert!(!eitri::fs::present(b, dest.join("sub/inside.txt")));
    })
    .unwrap();
}

#[test]
fn a_filter_attribute_runs_nothing() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let files = [(".gitattributes", "*.txt filter=evil\n"), ("a.txt", "a")];
        let (repo, commit) = repository(b, d.path(), "repo", &files);
        let (filter, marker) = (d.path().join("filter"), d.path().join("ran"));
        program_at(b, &filter, &marker);
        let config = format!(
            "[filter \"evil\"]\n\tsmudge = {}\n\tclean = cat\n\trequired = true\n",
            filter.display()
        );
        let opts = options(&d.path().join("staging"), &home(b, d.path(), &config));
        let dest = d.path().join("dest");
        fetch_tree(b, &repo.display().to_string(), &commit, &dest, &opts).unwrap();
        assert!(!eitri::fs::present(b, &marker));
        assert_eq!(read(b, &dest.join("a.txt")), "a");
    })
    .unwrap();
}

/// A release build takes `https` alone ([`skald::fetch::https_host`], which the sandbox's launcher asks first); the
/// tests' build takes a local folder too, and still no `ext:` command.
#[test]
fn a_file_or_ext_address_is_refused() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let marker = d.path().join("ran");
        for address in ["file:///srv/pack", "ext::sh -c true", "http://h.test/p"] {
            assert!(skald::fetch::https_host(address).is_err(), "{address}");
        }
        let opts = options(&d.path().join("staging"), &home(b, d.path(), ""));
        let address = format!("ext::touch {}", marker.display());
        let dest = d.path().join("dest");
        let got = fetch_tree(b, &address, &"0".repeat(40), &dest, &opts);
        assert!(got.is_err(), "{got:?}");
        assert!(!eitri::fs::present(b, &marker));
    })
    .unwrap();
}

/// A commit is what is recorded, so a tag or a branch that moves changes nothing; the head is read once.
#[test]
fn a_moved_tag_changes_nothing() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (repo, first) = repository(b, d.path(), "repo", &[("a.txt", "first")]);
        git(b, &repo, &["tag", "v1"]);
        let from = repo.display().to_string();
        let opts = options(&d.path().join("staging"), &home(b, d.path(), ""));
        let before = d.path().join("before");
        assert_eq!(fetch_tree(b, &from, HEAD, &before, &opts).unwrap(), first);
        let second = committed(b, &repo, &[("a.txt", "second")]);
        git(b, &repo, &["tag", "-f", "v1"]);
        let after = d.path().join("after");
        fetch_tree(b, &from, &first, &after, &opts).unwrap();
        assert_eq!(
            tree_hash(b, &after).unwrap(),
            tree_hash(b, &before).unwrap()
        );
        let head = d.path().join("head");
        assert_eq!(fetch_tree(b, &from, HEAD, &head, &opts).unwrap(), second);
    })
    .unwrap();
}

/// A build that fails, and a staged source that is no longer the tree of the yes, leave the installed version as it was.
#[test]
fn a_failed_install_changes_nothing() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let packs = d.path().join("packs");
        eitri::fs::create_dir_all(b, packs.join("mylang/abc1")).unwrap();
        let origin = Origin::Folder {
            path: d.path().join("source"),
        };
        let installed_before = Record::new("abc1".to_owned(), origin.clone(), Vec::new());
        installed::write(b, &packs, "mylang", &installed_before).unwrap();
        let dir = d.path().join("staged");
        eitri::fs::create_dir_all(b, &dir).unwrap();
        eitri::fs::write(b, dir.join("pack.toml"), "another version").unwrap();
        let (grammar, commit) = repository(b, d.path(), "grammar", &[("parser.c", "not C")]);
        let mut offer = Offer {
            name: "mylang".to_owned(),
            tree: tree_hash(b, &dir).unwrap(),
            origin,
            units: vec![Unit {
                name: "mylang".to_owned(),
                repo: grammar.display().to_string(),
                commit,
                // not the grammar's tree
                tree_sha256: "0".repeat(64),
                src: ".".to_owned(),
                part_bytes_most: None,
            }],
            servers: Vec::new(),
            dir,
        };
        let opts = options(&d.path().join("job"), &home(b, d.path(), ""));
        let unchanged = |b: &saman::Blocking| {
            let now = installed::read(b, &packs, "mylang").unwrap().unwrap();
            assert_eq!(now.record, installed_before);
            assert_eq!(
                eitri::fs::read_dir(b, packs.join("mylang"))
                    .unwrap()
                    .count(),
                2
            );
        };
        let got = build(b, &packs, &offer, &opts);
        assert!(matches!(got, Err(BuildError::Failed(_))), "{got:?}");
        unchanged(b);
        offer.tree = "0".repeat(64);
        assert_eq!(build(b, &packs, &offer, &opts), Err(BuildError::Changed));
        unchanged(b);
    })
    .unwrap();
}
