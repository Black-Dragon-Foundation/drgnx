//! A grammar's source from its repository. git reads what a stranger's server sends, so it runs in a child of its own,
//! in the sandbox, with a network that reaches the repository's host and nothing else (the caller's
//! [`FetchLaunch`](crate::job::FetchLaunch)). [`fetch_main`] is that child's body.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// How long one git command may run (a full fetch of a large grammar repository is the longest), and the whole child.
pub const GIT_DEADLINE: Duration = Duration::from_secs(600);

/// How long the user's proxy gets, from its name to its answer: a company proxy may ask its own servers first.
pub const PROXY_DEADLINE: Duration = Duration::from_secs(60);

/// The most bytes a fetch may bring over the network. A first value: the shipped grammars are not measured.
pub const MAX_TRANSFER: u64 = 1 << 30;

/// The most bytes and files a checked out tree may hold, judged from git's objects before the checkout writes any.
/// First values.
const MAX_TREE_BYTES: u64 = 2 << 30;
const MAX_TREE_FILES: u64 = 100_000;

/// One repository's fetch: COMMIT of REPO checked out into the folder DEST, with no `.git`.
#[derive(Clone, Debug)]
pub struct FetchJob {
    pub repo: String,
    pub commit: String,
    pub dest: PathBuf,
}

impl FetchJob {
    /// The arguments of the fetch's program, `packs fetch REPO COMMIT DEST`.
    pub fn args(&self) -> Vec<OsString> {
        vec![
            "packs".into(),
            "fetch".into(),
            self.repo.clone().into(),
            self.commit.clone().into(),
            self.dest.clone().into(),
        ]
    }
}

/// The host and port of a repository's address: what the fetch's network may reach. Only a public `https` address with
/// no user name or password has one.
pub fn https_host(repo: &str) -> villa::Result<(String, u16)> {
    let rest = repo
        .strip_prefix("https://")
        .ok_or_else(|| villa::Error::invalid("only an https address is fetched"))?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.contains('@') {
        return Err(villa::Error::invalid(
            "an address with a user name or a password is refused",
        ));
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) if !port.ends_with(']') => (
            host,
            port.parse()
                .map_err(|_| villa::Error::invalid("the address's port is not a number"))?,
        ),
        _ => (authority, 443),
    };
    if host.is_empty() || !host.bytes().all(|c| c.is_ascii_graphic()) {
        return Err(villa::Error::invalid("the address names no host"));
    }
    Ok((host.to_owned(), port))
}

/// What every git command is told, over any configuration.
fn configs() -> Vec<&'static str> {
    let mut configs = vec![
        "protocol.allow=never",
        "protocol.https.allow=always",
        "core.hooksPath=/dev/null",
        "core.autocrlf=false",
        "submodule.recurse=false",
        "http.followRedirects=false",
        // a name that is public here and private at the user's proxy is stopped by its certificate alone
        "http.sslVerify=true",
        "credential.helper=",
    ];
    // tests' repositories are folders that they make
    if cfg!(feature = "test-support") {
        configs.push("protocol.file.allow=always");
    }
    configs
}

/// git with no configuration of anybody's, no hook, no submodule, one protocol, and no redirect. What it gets of the
/// environment is what the sandbox set: the proxy's address and the certificates.
fn git(b: &saman::Blocking, dir: &Path, args: &[&str]) -> Result<String, String> {
    let mut all: Vec<OsString> = Vec::new();
    for c in configs() {
        all.extend(["-c".into(), c.into()]);
    }
    all.extend(args.iter().map(OsString::from));
    let off = OsStr::new("/dev/null");
    let spec = draugr::Spec {
        program: "git".into(),
        args: all,
        env: draugr::env::build(
            &[
                "PATH",
                "LANG",
                stig::HOME_VAR,
                "https_proxy",
                "HTTPS_PROXY",
                "SSL_CERT_FILE",
                "SSL_CERT_DIR",
            ],
            &[],
            &[
                ("GIT_CONFIG_GLOBAL", off),
                ("GIT_CONFIG_SYSTEM", off),
                ("GIT_TERMINAL_PROMPT", OsStr::new("0")),
                ("GIT_ASKPASS", OsStr::new("true")),
            ],
        ),
        cwd: Some(dir.to_path_buf()),
        stdin_null: true,
        pass_fds: Vec::new(),
        new_session: false,
    };
    let out = draugr::run(b, spec, GIT_DEADLINE).map_err(|e| format!("git: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        Err(out.stderr_text().trim().to_string())
    }
}

/// The word for the commit of the repository's head: it is read once, and the answer says which commit it was.
pub const HEAD: &str = "HEAD";

/// REPO at COMMIT into DEST: a shallow fetch of the bare commit (GitHub and GitLab allow it), else a full fetch. The
/// tree is measured before it is checked out, and `.git` goes. The answer is the commit that is there.
fn fetch(b: &saman::Blocking, repo: &str, commit: &str, dest: &Path) -> Result<String, String> {
    fetch_within(b, repo, commit, dest, (MAX_TREE_BYTES, MAX_TREE_FILES))
}

/// [`fetch`] of a tree of at most this many bytes and files.
fn fetch_within(
    b: &saman::Blocking,
    repo: &str,
    commit: &str,
    dest: &Path,
    (max_bytes, max_files): (u64, u64),
) -> Result<String, String> {
    if commit != HEAD && (commit.len() < 40 || !commit.bytes().all(|c| c.is_ascii_hexdigit())) {
        return Err(format!("{commit:?} is not a commit's full name"));
    }
    eitri::fs::create_dir_all(b, dest).map_err(|e| format!("the work folder: {e}"))?;
    let asked = |r: Result<String, String>| {
        r.map_err(|e| {
            if e.contains("redirect") {
                format!("the address moved: {e}")
            } else {
                e
            }
        })
    };
    // no template: a hook or a setting of the machine's templates has no way in
    git(b, dest, &["init", "-q", "--template="])?;
    let shallow = [
        "fetch",
        "-q",
        "--depth",
        "1",
        "--no-recurse-submodules",
        "--",
        repo,
        commit,
    ];
    if commit == HEAD {
        asked(git(b, dest, &shallow))?;
    } else if git(b, dest, &shallow).is_err() {
        asked(git(
            b,
            dest,
            &[
                "fetch",
                "-q",
                "--tags",
                "--no-recurse-submodules",
                "--",
                repo,
                "+refs/heads/*:refs/remotes/pack/*",
            ],
        ))?;
    }
    let commit = if commit == HEAD {
        git(b, dest, &["rev-parse", "FETCH_HEAD"])?
    } else {
        commit.to_owned()
    };
    let commit = commit.as_str();
    let listed = git(b, dest, &["ls-tree", "-r", "-l", "-z", commit])
        .map_err(|e| format!("{commit} is not in {repo}: {e}"))?;
    measured(&listed, max_bytes, max_files)?;
    git(b, dest, &["checkout", "-q", "--detach", commit])?;
    let head = git(b, dest, &["rev-parse", "HEAD"])?;
    if !head.eq_ignore_ascii_case(commit) {
        return Err(format!("checked out {head}, wanted {commit}"));
    }
    eitri::fs::remove_dir_all(b, dest.join(".git")).map_err(|e| format!("removing .git: {e}"))?;
    Ok(head)
}

/// Refuses the tree of `git ls-tree -r -l -z` when it holds more than MAX_BYTES or MAX_FILES.
fn measured(listed: &str, max_bytes: u64, max_files: u64) -> Result<(), String> {
    let (mut bytes, mut files) = (0u64, 0u64);
    for entry in listed.split('\0').filter(|e| !e.is_empty()) {
        files += 1;
        // `MODE TYPE OBJECT SIZE<TAB>PATH`; a submodule's size is `-`
        let size = entry.split('\t').next().unwrap_or_default();
        let size = size.split_whitespace().nth(3).unwrap_or_default();
        bytes = bytes.saturating_add(size.parse().unwrap_or(0));
    }
    if bytes > max_bytes || files > max_files {
        return Err(format!(
            "the repository is over the size limit: {files} files of {bytes} bytes (at most {max_files} files and {max_bytes} bytes)"
        ));
    }
    Ok(())
}

/// The body of the fetch's child: the answer is one line (`ok`, or `fetch MESSAGE`) and the exit status.
pub fn fetch_main(b: &saman::Blocking, repo: &str, commit: &str, dest: &Path) -> (String, i32) {
    match fetch(b, repo, commit, dest) {
        Ok(at) => (format!("ok {at}"), 0),
        Err(e) => (format!("fetch {}", e.replace('\n', " ")), 2),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// test-pattern: example rows.
    #[test]
    fn only_a_plain_https_address_names_a_host() {
        let host = |a: &str| https_host(a).ok();
        assert_eq!(
            host("https://github.com/a/b"),
            Some(("github.com".to_owned(), 443))
        );
        assert_eq!(
            host("https://git.test:8443/a"),
            Some(("git.test".to_owned(), 8443))
        );
        for refused in [
            "http://github.com/a/b",
            "ssh://github.com/a/b",
            "git@github.com:a/b",
            "file:///srv/a",
            "ext::sh -c x",
            "https://user:pw@github.com/a/b",
            "https:///a",
            "https://host:x/a",
        ] {
            assert_eq!(host(refused), None, "{refused}");
        }
    }

    #[test]
    fn git_always_checks_the_servers_certificate() {
        assert!(configs().contains(&"http.sslVerify=true"));
    }

    /// test-pattern: example rows. A repository over the limit is refused before anything of it is checked out.
    #[test]
    fn a_repository_over_the_limit_leaves_nothing() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let (repo, dest) = (d.path().join("repo"), d.path().join("dest"));
            eitri::fs::create_dir_all(b, &repo).unwrap();
            eitri::fs::write(b, repo.join("big.txt"), "0123456789").unwrap();
            let who = ["-c", "user.name=t", "-c", "user.email=t@t"];
            git(b, &repo, &["init", "-q"]).unwrap();
            git(b, &repo, &["add", "."]).unwrap();
            git(
                b,
                &repo,
                &[&who[..], &["commit", "-q", "-m", "big"]].concat(),
            )
            .unwrap();
            let commit = git(b, &repo, &["rev-parse", "HEAD"]).unwrap();
            let from = repo.display().to_string();
            let e = fetch_within(b, &from, &commit, &dest, (9, 100)).unwrap_err();
            assert!(e.contains("size limit"), "{e}");
            assert!(!eitri::fs::present(b, dest.join("big.txt")));
        })
        .unwrap();
    }

    /// git is told to follow no redirect. A redirect of a real server is not tried here: it needs one that speaks https.
    #[test]
    fn git_follows_no_redirect() {
        assert!(configs().contains(&"http.followRedirects=false"));
    }

    #[test]
    fn a_tree_over_a_limit_is_refused() {
        let tree = "100644 blob a1 6\ta\x00100644 blob b2 5\tb c\x00160000 commit c3 -\tsub\0";
        assert!(measured(tree, 11, 3).is_ok());
        assert!(measured(tree, 10, 3).is_err());
        assert!(measured(tree, 11, 2).is_err());
    }
}
