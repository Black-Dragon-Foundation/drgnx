//! The one owner of fixture repositories: a project a test or a fleet row runs a check on, kept at a stable path under
//! stig's data folder, never in a temporary folder that goes away with its test.
//!
//! Its history is the same on every machine and every run: the root commit is empty, named `fixture-NAME`, and its
//! author, committer and dates are fixed, so the root (the project's id) never depends on the files. The files are the
//! commits after it, also with fixed names and dates, so the same files give the same head. A row clones the stable
//! repository and edits its clone; the clone is the same project (it has the same root).

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// How long one git or cp call may take.
const LIMIT: Duration = Duration::from_secs(60);

/// The date of every commit.
const DATE: &str = "2026-01-01T00:00:00Z";

/// Runs PROGRAM ARGS in DIR with git's author, committer and dates fixed and no git configuration of the user's or
/// the system's; its stdout, trimmed, when it ends well.
fn tool(b: &saman::Blocking, dir: &Path, program: &str, args: &[&OsStr]) -> villa::Result<String> {
    let fixed = [
        ("GIT_AUTHOR_NAME", "t"),
        ("GIT_AUTHOR_EMAIL", "t@example.invalid"),
        ("GIT_COMMITTER_NAME", "t"),
        ("GIT_COMMITTER_EMAIL", "t@example.invalid"),
        ("GIT_AUTHOR_DATE", DATE),
        ("GIT_COMMITTER_DATE", DATE),
        ("GIT_CONFIG_GLOBAL", "/dev/null"),
        ("GIT_CONFIG_NOSYSTEM", "1"),
    ];
    let env: Vec<(&str, &OsStr)> = fixed.iter().map(|(k, v)| (*k, OsStr::new(*v))).collect();
    let spec = draugr::Spec {
        program: PathBuf::from(program),
        args: args.iter().map(|a| OsString::from(*a)).collect(),
        env: draugr::env::build(&["PATH", "LANG"], &[], &env),
        cwd: Some(dir.to_path_buf()),
        stdin_null: true,
        pass_fds: vec![],
        new_session: false,
    };
    let out = draugr::run(b, spec, LIMIT).map_err(|e| {
        villa::Error::from(e).with_detail(format!("running {program} in {}", dir.display()))
    })?;
    if !out.status.success() {
        return Err(villa::Error::unavailable(format!(
            "{program} in {}: {}",
            dir.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn git(b: &saman::Blocking, dir: &Path, args: &[&str]) -> villa::Result<String> {
    let mut all: Vec<&OsStr> = ["-c", "commit.gpgsign=false"]
        .iter()
        .map(OsStr::new)
        .collect();
    all.extend(args.iter().map(OsStr::new));
    tool(b, dir, "git", &all)
}

/// The stable repository of fixture NAME made from the files under FILES, at `<data>/fixtures/NAME`: made when it is
/// not there, and brought to FILES in place (one more commit, when they differ) when it is. Its path is the same
/// every call.
pub fn stable(b: &saman::Blocking, name: &str, files: &Path) -> villa::Result<PathBuf> {
    let dest = stig::data().join("fixtures").join(name);
    if !eitri::fs::is_dir(b, dest.join(".git")) {
        eitri::fs::create_dir_all(b, &dest)
            .map_err(|e| villa::Error::from(e).with_detail(format!("making {}", dest.display())))?;
        git(b, &dest, &["init", "-q", "-b", "main"])?;
        git(
            b,
            &dest,
            &[
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                &format!("fixture-{name}"),
            ],
        )?;
    }
    // the files of the stable repository are exactly FILES: what it tracked goes, what is left over goes, FILES come
    git(b, &dest, &["rm", "-rq", "--ignore-unmatch", "."])?;
    git(b, &dest, &["clean", "-fdxq"])?;
    let from = OsString::from(format!("{}/.", files.display()));
    tool(
        b,
        &dest,
        "cp",
        &[OsStr::new("-a"), from.as_os_str(), dest.as_os_str()],
    )?;
    git(b, &dest, &["add", "-A"])?;
    let changed = git(b, &dest, &["status", "--porcelain"])?;
    if !changed.is_empty() {
        git(b, &dest, &["commit", "-q", "-m", "fixture"])?;
    }
    Ok(dest)
}

/// A clone of the stable repository STABLE at DEST, without its `origin` (the clone is the same project, not a
/// project that fetches from a path).
pub fn clone_to(b: &saman::Blocking, stable: &Path, dest: &Path) -> villa::Result<()> {
    let parent = dest.parent().unwrap_or(Path::new("."));
    tool(
        b,
        parent,
        "git",
        &[
            OsStr::new("clone"),
            OsStr::new("-q"),
            OsStr::new("--no-hardlinks"),
            stable.as_os_str(),
            dest.as_os_str(),
        ],
    )?;
    git(b, dest, &["remote", "remove", "origin"])?;
    Ok(())
}

/// The root commit of the repository at REPO: the project's id.
pub fn root_of(b: &saman::Blocking, repo: &Path) -> villa::Result<String> {
    git(b, repo, &["rev-list", "--max-parents=0", "HEAD"])
}

/// The head commit of the repository at REPO.
pub fn head_of(b: &saman::Blocking, repo: &Path) -> villa::Result<String> {
    git(b, repo, &["rev-parse", "HEAD"])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder of fixture files: FILES are `(path, text)`.
    fn files(b: &saman::Blocking, dir: &Path, files: &[(&str, &str)]) {
        for (p, text) in files {
            let f = dir.join(p);
            eitri::fs::create_dir_all(b, f.parent().unwrap()).unwrap();
            eitri::fs::write(b, &f, text).unwrap();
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
        saman::entry(|b| {
            let src = tempfile::tempdir().unwrap();
            files(b, src.path(), &RUST);
            let first = {
                let _sb = crate::Sandbox::new();
                let at = stable(b, "rust", src.path()).unwrap();
                let again = stable(b, "rust", src.path()).unwrap();
                assert_eq!(at, again, "one path");
                assert_eq!(head_of(b, &at).unwrap(), head_of(b, &again).unwrap());
                (root_of(b, &at).unwrap(), head_of(b, &at).unwrap())
            };
            let second = {
                let _sb = crate::Sandbox::new();
                let at = stable(b, "rust", src.path()).unwrap();
                (root_of(b, &at).unwrap(), head_of(b, &at).unwrap())
            };
            assert_eq!(first.0.len(), 40, "a root: {first:?}");
            assert_eq!(first.1.len(), 40, "a head: {first:?}");
            assert_eq!(first, second, "the same on a new machine");
            assert_ne!(first.0, first.1, "the files are after the root");
        })
        .unwrap();
    }

    // [D] a changed file moves the head and keeps the root: the project is the same project
    #[test]
    fn a_changed_file_moves_the_head_and_keeps_the_root() {
        saman::entry(|b| {
            let src = tempfile::tempdir().unwrap();
            files(b, src.path(), &RUST);
            let _sb = crate::Sandbox::new();
            let at = stable(b, "rust", src.path()).unwrap();
            let (root, head) = (root_of(b, &at).unwrap(), head_of(b, &at).unwrap());
            assert_eq!(root.len(), 40, "a root");
            files(b, src.path(), &[("src/lib.rs", "pub fn b() {}\n")]);
            let again = stable(b, "rust", src.path()).unwrap();
            assert_eq!(again, at);
            assert_eq!(root_of(b, &at).unwrap(), root);
            assert_ne!(head_of(b, &at).unwrap(), head, "one more commit");
        })
        .unwrap();
    }

    // [D] the root of `fixture-rust` is the one the user approved (`348dc7b4…`), so no approval is asked again
    #[test]
    fn the_root_of_fixture_rust_is_the_one_registered() {
        saman::entry(|b| {
            let src = tempfile::tempdir().unwrap();
            files(b, src.path(), &RUST);
            let _sb = crate::Sandbox::new();
            let at = stable(b, "rust", src.path()).unwrap();
            assert_eq!(root_of(b, &at).unwrap(), ROOT_OF_FIXTURE_RUST);
        })
        .unwrap();
    }

    // [D] a clone is the same project, has the files and no origin, and its edits leave the stable repository alone
    #[test]
    fn a_clone_has_the_root_the_files_and_no_origin() {
        saman::entry(|b| {
            let src = tempfile::tempdir().unwrap();
            files(b, src.path(), &RUST);
            let _sb = crate::Sandbox::new();
            let at = stable(b, "rust", src.path()).unwrap();
            let tmp = tempfile::tempdir().unwrap();
            let copy = tmp.path().join("rust");
            clone_to(b, &at, &copy).unwrap();
            assert_eq!(root_of(b, &copy).unwrap(), root_of(b, &at).unwrap());
            assert_eq!(head_of(b, &copy).unwrap(), head_of(b, &at).unwrap());
            assert!(eitri::fs::is_file(b, copy.join("src/lib.rs")));
            let cfg = eitri::fs::read_to_string(b, copy.join(".git/config")).unwrap();
            assert!(!cfg.contains("[remote"), "no origin: {cfg}");
        })
        .unwrap();
    }
}
