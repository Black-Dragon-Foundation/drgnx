//! The whole way of the signed list, from a repository to an installed extension, with the test keys and local folders
//! in the place of the git addresses: refresh, install, update, a wrong signature, a lower number, the spare key.

use std::path::{Path, PathBuf};

use skald::fetch::HEAD;
use skald::job::{Options, fetch_tree, sha256, tree_hash};
use skald::list::{self, Row, Seen};
use skald::signature::{self, testkey};
use skald::store::{self, Git, LIST, SIGNATURE, Taken, Untaken};

use crate::job::git;

const PARSER: &str = "0123456789012345678901234567890123456789";

fn write(b: &saman::Blocking, at: &Path, files: &[(&str, &str)]) {
    eitri::fs::create_dir_all(b, at).unwrap();
    for (file, text) in files {
        eitri::fs::write(b, at.join(file), text).unwrap();
    }
}

fn committed(b: &saman::Blocking, repo: &Path) -> String {
    git(b, repo, &["add", "."]);
    git(b, repo, &["commit", "-q", "-m", "files"]);
    git(b, repo, &["rev-parse", "HEAD"])
}

/// Version VERSION of the extension in the repository REPO, with LIBRARY as its ready parser in a commit of one file:
/// the row of the list for it.
fn publish(b: &saman::Blocking, root: &Path, repo: &Path, version: &str, library: &str) -> String {
    let extension = format!(
        "schema = 1\nid = \"made-up\"\nname = \"Made up\"\nversion = \"{version}\"\nlicense = \"MIT\"\n\
         maintainers = [\"test\"]\n[parts]\nlanguage = \"pack.toml\"\n"
    );
    let pack = format!(
        "schema = 1\nsummary = \"a made-up language\"\n[[grammars]]\nname = \"made-up\"\n\
         repo = \"https://example.org/grammar\"\ncommit = \"{PARSER}\"\n"
    );
    let files = [("extension.toml", &*extension), ("pack.toml", &*pack)];
    let plain = root.join(format!("plain-{version}"));
    write(b, &plain, &files);
    write(b, repo, &files);
    let commit = committed(b, repo);
    // the ready parser: a commit of its own with this one file, under a light tag and on no branch
    let ready = root.join(format!("ready-{version}"));
    write(b, &ready, &[("libtree-sitter-made-up.so", library)]);
    git(b, &ready, &["init", "-q"]);
    committed(b, &ready);
    let named = format!("refs/tags/ready/{version}");
    let from = ready.display().to_string();
    git(b, repo, &["fetch", "-q", &from, &format!("HEAD:{named}")]);
    let parser = git(b, repo, &["rev-parse", &named]);
    let branches = git(b, repo, &["for-each-ref", "--format=x", "refs/heads"]);
    assert_eq!(branches, "x", "only the branch of the files");
    let platform = store::platform().unwrap();
    format!(
        "[[extension]]\nid = \"made-up\"\nversion = \"{version}\"\naddress = \"{}\"\ncommit = \"{commit}\"\n\
         hash = \"{}\"\n[[extension.ready.{platform}]]\ngrammar = \"made-up\"\ncommit = \"{parser}\"\nsha256 = \"{}\"\n",
        repo.display(),
        tree_hash(b, &plain).unwrap(),
        sha256(library.as_bytes()),
    )
}

/// The list repository REPO with the list of ROW under NUMBER, signed as SIGN signs.
fn sign_list(b: &saman::Blocking, repo: &Path, number: u64, row: &str, sign: fn(&[u8]) -> String) {
    let text = format!("schema = 1\nnumber = {number}\ndate = \"2026-12-31\"\n{row}");
    write(
        b,
        repo,
        &[(LIST, &text), (SIGNATURE, &sign(text.as_bytes()))],
    );
    committed(b, repo);
}

/// What a refresh does: the head of the list repository is fetched and checked.
fn refresh(
    b: &saman::Blocking,
    root: &Path,
    repo: &Path,
    opts: &Options,
    seen: Seen,
) -> Result<Taken, Untaken> {
    let at = root.join("fetched");
    skald::operate::discard(b, &at);
    fetch_tree(b, &repo.display().to_string(), HEAD, &at, opts).unwrap();
    store::open_list(b, &at, &[testkey::key(), testkey::spare()], seen)
}

fn install(b: &saman::Blocking, root: &Path, row: &Row, opts: &Options) -> store::Placed {
    let staging = root.join(format!("staging-{}", row.version));
    let placed = store::place(b, &root.join("data"), row, &Git(opts), &staging).unwrap();
    assert!(placed.unbuilt.is_empty());
    placed
}

fn library(b: &saman::Blocking, root: &Path) -> String {
    let at = skald::registry::lib_path(&root.join("data/grammars"), "made-up", PARSER);
    eitri::fs::read_to_string(b, at).unwrap()
}

#[test]
fn a_list_is_refreshed_installed_from_and_updated_and_a_bad_one_is_not_taken() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        let (repo, lists): (PathBuf, PathBuf) = (root.join("drgnx-ext-made-up"), root.join("list"));
        for at in [&repo, &lists] {
            eitri::fs::create_dir_all(b, at).unwrap();
            git(b, at, &["init", "-q"]);
        }
        let opts = crate::sources::options(&root.join("job"), &root.join("home"));

        let first = publish(b, root, &repo, "1", "library one");
        sign_list(b, &lists, 2, &first, testkey::sign);
        let taken = refresh(b, root, &lists, &opts, Seen::default()).unwrap();
        let placed = install(b, root, &taken.list.rows[0], &opts);
        assert_eq!(placed.entry.version, "1");
        assert_eq!(library(b, root), "library one");
        let seen = taken.seen;

        // the parser's commit stays the grammar's: the new library is another file under the same path
        let second = publish(b, root, &repo, "2", "library two");
        sign_list(b, &lists, 3, &second, testkey::sign);
        let taken = refresh(b, root, &lists, &opts, seen).unwrap();
        assert_ne!(taken.list.rows[0].hash, placed.entry.hash);
        let updated = install(b, root, &taken.list.rows[0], &opts);
        assert_eq!(updated.entry.version, "2");
        assert_eq!(library(b, root), "library two");
        let seen = taken.seen;

        // a list with a byte changed after its signature
        sign_list(b, &lists, 4, &second, testkey::sign);
        let text = eitri::fs::read_to_string(b, lists.join(LIST)).unwrap();
        write(b, &lists, &[(LIST, &format!("{text}# more\n"))]);
        committed(b, &lists);
        assert_eq!(
            refresh(b, root, &lists, &opts, seen),
            Err(Untaken::Signature(signature::Refused::Signature))
        );

        sign_list(b, &lists, 2, &first, testkey::sign);
        assert_eq!(
            refresh(b, root, &lists, &opts, seen),
            Err(Untaken::List(list::Refused::Old))
        );

        // the spare wins with a lower number, and ends the first key
        sign_list(b, &lists, 1, &first, testkey::sign_spare);
        let spare = refresh(b, root, &lists, &opts, seen).unwrap().seen;
        assert!(spare.first_ended);
        sign_list(b, &lists, 5, &second, testkey::sign);
        assert_eq!(
            refresh(b, root, &lists, &opts, spare),
            Err(Untaken::List(list::Refused::Ended))
        );
    })
    .unwrap();
}
