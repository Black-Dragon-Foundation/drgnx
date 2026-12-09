//! The one owner of fixture repositories: a project a test or a fleet row runs a check on, kept at a stable path under
//! stig's data folder, never in a temporary folder that goes away with its test.
//!
//! Its history is the same on every machine and every run: the root commit is empty, named `fixture-NAME`, and its
//! author, committer and dates are fixed, so the root (the project's id) never depends on the files. The files are the
//! commits after it, also with fixed names and dates, so the same files give the same head. A row clones the stable
//! repository and edits its clone; the clone is the same project (it has the same root).

use std::path::{Path, PathBuf};

/// The stable repository of fixture NAME made from the files under FILES, at `<data>/fixtures/NAME`: made when it is
/// not there, and brought to FILES in place (one more commit, when they differ) when it is. Its path is the same
/// every call.
pub fn stable(name: &str, _files: &Path) -> villa::Result<PathBuf> {
    Ok(stig::data().join("fixtures").join(name))
}

/// A clone of the stable repository STABLE at DEST, without its `origin` (the clone is the same project, not a
/// project that fetches from a path).
pub fn clone_to(_stable: &Path, _dest: &Path) -> villa::Result<()> {
    Ok(())
}

/// The root commit of the repository at REPO: the project's id.
pub fn root_of(_repo: &Path) -> villa::Result<String> {
    Ok(String::new())
}

/// The head commit of the repository at REPO.
pub fn head_of(_repo: &Path) -> villa::Result<String> {
    Ok(String::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder of fixture files: FILES are `(path, text)`.
    fn files(dir: &Path, files: &[(&str, &str)]) {
        for (p, text) in files {
            let f = dir.join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            eitri::fs::write(&f, text).unwrap();
        }
    }

    const RUST: [(&str, &str); 2] = [
        ("Cargo.toml", "[package]\nname = \"a\"\n"),
        ("src/lib.rs", "pub fn a() {}\n"),
    ];

    /// The known root of `fixture-rust`: the empty commit, named so, by `t <t@example.invalid>` at 2026-01-01T00:00:00Z.
    const ROOT_OF_FIXTURE_RUST: &str = "348dc7b4f52f0bc6997d94c0f8edae8520c0cd59";

    // [D] the same files give the same root and the same head, in a data folder made again, and at the same path twice
    #[test]
    fn the_same_files_give_the_same_repository_twice() {
        let src = tempfile::tempdir().unwrap();
        files(src.path(), &RUST);
        let first = {
            let _sb = crate::Sandbox::new();
            let at = stable("rust", src.path()).unwrap();
            let again = stable("rust", src.path()).unwrap();
            assert_eq!(at, again, "one path");
            assert_eq!(head_of(&at).unwrap(), head_of(&again).unwrap());
            (root_of(&at).unwrap(), head_of(&at).unwrap())
        };
        let second = {
            let _sb = crate::Sandbox::new();
            let at = stable("rust", src.path()).unwrap();
            (root_of(&at).unwrap(), head_of(&at).unwrap())
        };
        assert_eq!(first.0.len(), 40, "a root: {first:?}");
        assert_eq!(first.1.len(), 40, "a head: {first:?}");
        assert_eq!(first, second, "the same on a new machine");
        assert_ne!(first.0, first.1, "the files are after the root");
    }

    // [D] a changed file moves the head and keeps the root: the project is the same project
    #[test]
    fn a_changed_file_moves_the_head_and_keeps_the_root() {
        let src = tempfile::tempdir().unwrap();
        files(src.path(), &RUST);
        let _sb = crate::Sandbox::new();
        let at = stable("rust", src.path()).unwrap();
        let (root, head) = (root_of(&at).unwrap(), head_of(&at).unwrap());
        assert_eq!(root.len(), 40, "a root");
        files(src.path(), &[("src/lib.rs", "pub fn b() {}\n")]);
        let again = stable("rust", src.path()).unwrap();
        assert_eq!(again, at);
        assert_eq!(root_of(&at).unwrap(), root);
        assert_ne!(head_of(&at).unwrap(), head, "one more commit");
    }

    // [D] the root of `fixture-rust` is the one the user approved (`348dc7b4…`), so no approval is asked again
    #[test]
    fn the_root_of_fixture_rust_is_the_one_registered() {
        let src = tempfile::tempdir().unwrap();
        files(src.path(), &RUST);
        let _sb = crate::Sandbox::new();
        let at = stable("rust", src.path()).unwrap();
        assert_eq!(root_of(&at).unwrap(), ROOT_OF_FIXTURE_RUST);
    }

    // [D] a clone is the same project, has the files and no origin, and its edits leave the stable repository alone
    #[test]
    fn a_clone_has_the_root_the_files_and_no_origin() {
        let src = tempfile::tempdir().unwrap();
        files(src.path(), &RUST);
        let _sb = crate::Sandbox::new();
        let at = stable("rust", src.path()).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let copy = tmp.path().join("rust");
        clone_to(&at, &copy).unwrap();
        assert_eq!(root_of(&copy).unwrap(), root_of(&at).unwrap());
        assert_eq!(head_of(&copy).unwrap(), head_of(&at).unwrap());
        assert!(copy.join("src/lib.rs").is_file());
        let cfg = eitri::fs::read_to_string(copy.join(".git/config")).unwrap();
        assert!(!cfg.contains("[remote"), "no origin: {cfg}");
    }
}
