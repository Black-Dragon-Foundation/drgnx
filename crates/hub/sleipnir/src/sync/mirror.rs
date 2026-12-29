//! The runner's mirrors (docs/develop/sleipnir.md, "Sync"): one bare repository per repository id, at
//! `<root>/git/<id>/`, written only through the hardened git (`super::git`). Jobs never see a mirror; slots borrow
//! its objects through their own git dirs.
//!
//! A mirror gets its objects three ways:
//!
//! - `fetch_origin`: from the project's origin, at the runner's own bandwidth, with the origin's token or deploy key
//!   served to git from memory (`super::cred`), never written to a file;
//! - a bundle (`super::bundle`), fetched in once its sha256 matches;
//! - the hub's `git push`, whose `--receive-pack` is `sleipnir git-receive` (`git_receive`).
//!
//! Refs land under `refs/origin/` (the origin's branches and tags) and `refs/hub/` (what the hub sent).

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use super::cred::{self, OriginCred};
use super::git::{Git, run, set_env, spawn};
use super::register::Register;
use super::{Result, refused};

/// The settings of a fetch into a mirror that keep git's own maintenance (a repack) in the fetch: detached, it would go on
/// after the writer let go. (A push's maintenance inherits the writer's lock, [`Writer::keep_on_exec`].)
const ATTACHED: [&str; 4] = [
    "-c",
    "maintenance.autoDetach=false",
    "-c",
    "gc.autoDetach=false",
];

/// The one writer of a mirror: while it lives, no other writer (of this process or another) changes the mirror's refs,
/// objects or config.
/// It is the exclusive `flock` on the maker's lock of the register item `mirror:<id>` ([`super::guard::lock_rel`]), so
/// the disk engine sees a mirror being written as live.
#[derive(Debug)]
pub struct Writer {
    id: String,
    claim: eitri::claim::Claim,
}

impl Writer {
    /// The lock stays held through an `exec` of this process (`git-receive`'s `git receive-pack`).
    pub fn keep_on_exec(&self) -> std::io::Result<()> {
        self.claim.keep_on_exec()
    }

    /// The writer must be of mirror M: a write under another mirror's lock is refused.
    fn of(&self, m: &Mirror) -> Result<()> {
        if self.id == m.id {
            Ok(())
        } else {
            Err(refused(
                m.id.as_bytes(),
                "written under another mirror's writer",
            ))
        }
    }
}

/// The path of mirror REPO_ID's writer lock under ROOT, its folder made.
fn writer_path(b: &saman::Blocking, root: &Path, repo_id: &str) -> Result<PathBuf> {
    check_id(repo_id)?;
    eitri::fs::create_dir_all(b, root.join("locks"))?;
    Ok(root.join(super::guard::lock_rel(&format!("mirror:{repo_id}"))))
}

fn claim_err(e: eitri::claim::ClaimError) -> super::SyncError {
    std::io::Error::other(e.to_string()).into()
}

/// A bare mirror under the runner folder.
#[derive(Clone, Debug)]
pub struct Mirror {
    pub root: PathBuf,
    pub id: String,
    pub git_dir: PathBuf,
    /// The binary git runs as the origin's credential helper (`sleipnir credential-helper`): this process's own.
    pub helper: PathBuf,
}

/// A repository id names one directory: letters, digits, `.`, `_` and `-`, at most 64, not starting with `.` or `-`.
pub fn check_id(id: &str) -> Result<()> {
    let ok = !id.is_empty()
        && id.len() <= 64
        && !id.starts_with(['.', '-'])
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b));
    if ok {
        Ok(())
    } else {
        Err(refused(id.as_bytes(), "not a repository id"))
    }
}

/// An origin git may fetch from: `https://` without a user or password in it, `ssh://`, or `user@host:path`.
/// Plain `http://` only under `test-hooks`. Never a local path, `file://`, `ext::` or anything starting with `-`.
pub fn check_url(url: &str) -> Result<()> {
    let bad = |why| Err(refused(url.as_bytes(), why));
    if url.is_empty() || url.starts_with('-') || url.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return bad("not an origin URL");
    }
    if url.contains("::") {
        return bad("a remote helper is never run");
    }
    let authority = |rest: &str| rest.split('/').next().unwrap_or("").to_string();
    if let Some(rest) = url.strip_prefix("https://") {
        let a = authority(rest);
        if a.is_empty() {
            return bad("an origin URL with no host");
        }
        if a.contains('@') {
            return bad("a credential in the URL (name the token as the origin key instead)");
        }
        return Ok(());
    }
    #[cfg(feature = "test-hooks")]
    if url.starts_with("http://") {
        return Ok(());
    }
    if let Some(rest) = url.strip_prefix("ssh://") {
        return if authority(rest).is_empty() {
            bad("an origin URL with no host")
        } else {
            Ok(())
        };
    }
    if !url.contains("://")
        && let Some((host, _)) = url.split_once(':')
        && !host.is_empty()
        && !host.contains('/')
    {
        return Ok(());
    }
    bad("an origin is an https or ssh URL")
}

/// Mirror REPO_ID in REG's register, kind `mirror` (`mirror:<id>`, at `git/<id>`), used at NOW: the disk engine keeps
/// it by its value, and holds it while a slot of the repository is in use.
pub fn register(
    b: &saman::Blocking,
    reg: &mut Register,
    repo_id: &str,
    now: u64,
) -> villa::Result<()> {
    check_id(repo_id).map_err(|e| villa::Error::refused(e.to_string()))?;
    let id = format!("mirror:{repo_id}");
    let item = forseti::disk::DiskItem {
        id: id.clone(),
        kind: forseti::disk::ItemKind::Mirror,
        owner: String::new(),
        machine: String::new(),
        bytes: 0,
        last_used: now,
        created: now,
        name: None,
        budget_bytes: None,
        shared: 0,
        family: None,
        sizing: Default::default(),
        trust: forseti::JobTrust::Private,
    };
    reg.add(b, item, &Path::new("git").join(repo_id))?;
    reg.touch(b, &id, now)
}

/// A job uses mirror REPO_ID of runner folder ROOT: [`register`] at now. A register that can't be written is logged;
/// the job goes on.
pub fn used(b: &saman::Blocking, root: &Path, repo_id: &str) {
    let done = Register::open(b, root)
        .and_then(|mut reg| register(b, &mut reg, repo_id, super::register::epoch_s()));
    if let Err(e) = done {
        tracing::warn!(repo_id, error = %e, "the disk register: the mirror is not registered");
    }
}

impl Mirror {
    /// Waits until it is the one writer of mirror REPO_ID under ROOT.
    pub fn writer(b: &saman::Blocking, root: &Path, repo_id: &str) -> Result<Writer> {
        Mirror::writer_within(b, root, repo_id, super::git::GIT_LIMIT)
    }

    /// [`Mirror::writer`], waiting at most LIMIT.
    pub fn writer_within(
        b: &saman::Blocking,
        root: &Path,
        repo_id: &str,
        limit: std::time::Duration,
    ) -> Result<Writer> {
        let path = writer_path(b, root, repo_id)?;
        // a writer that never lets go fails this attempt as a fault of the runner, as a git command past its limit does
        let claim = eitri::claim::hold_within(b, &path, limit).map_err(claim_err)?;
        Ok(Writer {
            id: repo_id.to_string(),
            claim,
        })
    }

    /// [`Mirror::writer`] when no other writer holds the mirror now; `None` while one does.
    pub fn try_writer(b: &saman::Blocking, root: &Path, repo_id: &str) -> Result<Option<Writer>> {
        let path = writer_path(b, root, repo_id)?;
        match eitri::claim::take_alone(b, &path) {
            Ok(claim) => Ok(Some(Writer {
                id: repo_id.to_string(),
                claim,
            })),
            Err(eitri::claim::ClaimError::Busy) => Ok(None),
            Err(e) => Err(claim_err(e)),
        }
    }

    /// The mirror for `repo_id` under `root`, as it is named (nothing read or written).
    fn named(root: &Path, repo_id: &str) -> Mirror {
        Mirror {
            root: root.to_path_buf(),
            id: repo_id.to_string(),
            git_dir: root.join("git").join(repo_id),
            helper: std::env::current_exe().unwrap_or_else(|_| PathBuf::from("sleipnir")),
        }
    }

    /// The mirror for `repo_id` under `root`, made bare (with no template, so no sample hook) if it isn't there, with
    /// `core.hooksPath=/dev/null` in its config (besides the hardened git's own `-c`). A mirror that is made and set is
    /// only read; one that needs a write gets it under the mirror's writer ([`Mirror::writer`]).
    pub fn ensure(b: &saman::Blocking, root: &Path, repo_id: &str) -> Result<Mirror> {
        check_id(repo_id)?;
        let m = Mirror::named(root, repo_id);
        if m.is_set(b) {
            return Ok(m);
        }
        let w = Mirror::writer(b, root, repo_id)?;
        Mirror::ensure_with(b, &w, root, repo_id)
    }

    /// [`Mirror::ensure`] by the mirror's writer W: what is missing is made or set under it.
    pub fn ensure_with(
        b: &saman::Blocking,
        w: &Writer,
        root: &Path,
        repo_id: &str,
    ) -> Result<Mirror> {
        check_id(repo_id)?;
        let m = Mirror::named(root, repo_id);
        w.of(&m)?;
        if eitri::fs::symlink_metadata(b, m.git_dir.join("HEAD")).is_err() {
            eitri::fs::create_dir_all(b, &m.git_dir)?;
            run(
                b,
                "make the mirror",
                m.git().cmd(b, ["init", "-q", "--bare", "--template="]),
                None,
            )?;
            // the one place a mirror folder is made: it is in the register from here on (a mirror that a sync made and
            // no job checked out yet was an `unknown` folder of the report)
            used(b, root, repo_id);
        }
        if !m.hooks_off(b) {
            run(
                b,
                "turn the mirror's hooks off",
                m.git().cmd(
                    b,
                    [
                        "config",
                        "--local",
                        "--replace-all",
                        "core.hooksPath",
                        "/dev/null",
                    ],
                ),
                None,
            )?;
        }
        Ok(m)
    }

    /// The mirror is made and its config turns its hooks off: nothing to write.
    fn is_set(&self, b: &saman::Blocking) -> bool {
        eitri::fs::symlink_metadata(b, self.git_dir.join("HEAD")).is_ok() && self.hooks_off(b)
    }

    /// Its config says `core.hooksPath=/dev/null`, once.
    fn hooks_off(&self, b: &saman::Blocking) -> bool {
        run(
            b,
            "read the mirror's hooks setting",
            self.git()
                .cmd(b, ["config", "--local", "--get-all", "core.hooksPath"]),
            None,
        )
        .is_ok_and(|out| out == b"/dev/null\n")
    }

    /// The hardened git on this mirror (bare: no work tree).
    pub fn git(&self) -> Git {
        Git {
            git_dir: self.git_dir.clone(),
            work_tree: None,
        }
    }

    /// The mirror holds the commit `commit` (an object id).
    pub fn has_commit(&self, b2: &saman::Blocking, commit: &str) -> Result<bool> {
        if !matches!(commit.len(), 40 | 64) || !commit.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(refused(commit.as_bytes(), "not an object id"));
        }
        let ran = spawn(
            b2,
            self.git()
                .cmd(b2, ["cat-file", "-e", &format!("{commit}^{{commit}}")]),
            None,
        )?;
        Ok(ran.code == Some(0))
    }

    /// The commits the mirror's refs point at, each once: what a bundle from the hub may leave out.
    pub fn ref_tips(&self, b: &saman::Blocking) -> Result<Vec<String>> {
        let out = run(
            b,
            "list the mirror's refs",
            self.git()
                .cmd(b, ["for-each-ref", "--format=%(objectname)"]),
            None,
        )?;
        let mut tips: Vec<String> = Vec::new();
        for t in String::from_utf8_lossy(&out).lines() {
            if !t.is_empty() && !tips.iter().any(|x| x == t) {
                tips.push(t.to_string());
            }
        }
        Ok(tips)
    }

    /// Fetches the origin's branches and tags into `refs/origin/`. A token is served to git by `sleipnir
    /// credential-helper` from this process's memory; a deploy key goes into a per-fetch `ssh-agent`, killed after
    /// the fetch. Neither is ever written to a file, and no helper or key from any config is used.
    pub fn fetch_origin(
        &self,
        b: &saman::Blocking,
        w: &Writer,
        url: &str,
        cred: Option<OriginCred>,
    ) -> Result<()> {
        w.of(self)?;
        check_url(url)?;
        let served = cred
            .as_ref()
            .map(|c| cred::serve(b, &self.root, c, &self.helper))
            .transpose()?;
        let mut args: Vec<String> = [
            "-c",
            "credential.helper=",
            "-c",
            "protocol.allow=never",
            "-c",
            "protocol.https.allow=always",
            "-c",
            "protocol.ssh.allow=always",
        ]
        .map(String::from)
        .to_vec();
        args.extend(ATTACHED.map(String::from));
        #[cfg(feature = "test-hooks")]
        args.extend(["-c".to_string(), "protocol.http.allow=always".to_string()]);
        if let Some(s) = &served {
            args.extend(s.args.iter().cloned());
        }
        args.extend(
            [
                "fetch",
                "-q",
                "--no-tags",
                "--prune",
                "--no-write-fetch-head",
                "--end-of-options",
                url,
                "+refs/heads/*:refs/origin/heads/*",
                "+refs/tags/*:refs/origin/tags/*",
            ]
            .map(String::from),
        );
        let mut c = self.git().cmd(b, &args);
        if let Some(s) = &served {
            for (k, v) in &s.env {
                set_env(&mut c, k, v);
            }
        }
        let r = run(b, "fetch from the origin", c, None);
        if let Some(s) = served {
            s.end(b);
        }
        r.map(|_| ())
    }

    /// A copy of the mirror's objects at DEST (which must not exist) that no later fetch, push or repack changes: a clone
    /// of each file where the file system has them, else its bytes. It is made as the mirror's one writer, so no object
    /// moves between two packs while the files are listed (a maintenance runs under the same lock, [`ATTACHED`]).
    pub fn fixed_objects(&self, b: &saman::Blocking, dest: &Path) -> Result<PathBuf> {
        let _w = Mirror::writer(b, &self.root, &self.id)?;
        eitri::fs::create_dir(b, dest)?;
        super::slot::clone_tree(b, &self.git_dir.join("objects"), dest, false)?;
        Ok(dest.to_path_buf())
    }

    /// Fetches a verified bundle file's refs into `refs/hub/`, every object checked.
    pub(crate) fn fetch_bundle(&self, b: &saman::Blocking, w: &Writer, file: &Path) -> Result<()> {
        w.of(self)?;
        let [c1, maintenance, c2, gc] = ATTACHED;
        let c = self.git().cmd(
            b,
            [
                OsStr::new(c1),
                OsStr::new(maintenance),
                OsStr::new(c2),
                OsStr::new(gc),
                OsStr::new("fetch"),
                OsStr::new("-q"),
                OsStr::new("--no-tags"),
                OsStr::new("--no-write-fetch-head"),
                OsStr::new("--end-of-options"),
                file.as_os_str(),
                OsStr::new("+refs/*:refs/hub/*"),
            ],
        );
        run(b, "fetch the bundle into the mirror", c, None)?;
        Ok(())
    }
}

/// The command `sleipnir git-receive --root ROOT REPO` execs: `git receive-pack` on the mirror REPO names (its id,
/// or its path `ROOT/git/<id>`), hardened as every git of sleipnir, with the caller's stdin and stdout (the hub's
/// `git push` over SSH). No hook runs and every object received is checked. The mirror's writer comes with it, kept on
/// exec: the caller holds it until it execs, and `git receive-pack` holds it to its end.
pub fn git_receive(b: &saman::Blocking, root: &Path, repo: &str) -> Result<(draugr::Spec, Writer)> {
    let trimmed = repo.trim_end_matches('/');
    let p = Path::new(trimmed);
    let id = p
        .file_name()
        .and_then(OsStr::to_str)
        .ok_or_else(|| refused(repo.as_bytes(), "not a mirror"))?;
    if trimmed.contains('/') {
        let mirrors = eitri::fs::canonicalize(b, root.join("git")).ok();
        let parent = p.parent().and_then(|d| eitri::fs::canonicalize(b, d).ok());
        if mirrors.is_none() || parent != mirrors {
            return Err(refused(
                repo.as_bytes(),
                "not a mirror in the runner folder",
            ));
        }
    }
    let w = Mirror::writer(b, root, id)?;
    let m = Mirror::ensure_with(b, &w, root, id)?;
    w.keep_on_exec()?;
    let spec = m
        .git()
        .cmd(b, [OsStr::new("receive-pack"), m.git_dir.as_os_str()]);
    Ok((spec, w))
}

#[cfg(test)]
mod tests {
    use super::*;

    // [D] pure
    #[test]
    fn an_origin_that_isnt_https_or_ssh_is_refused() {
        for good in [
            "https://github.com/org/repo.git",
            "ssh://git@github.com/org/repo.git",
            "git@github.com:org/repo.git",
            "github.com:org/repo",
        ] {
            assert!(check_url(good).is_ok(), "{good}");
        }
        for bad in [
            "",
            "-uhttps://x",
            "--upload-pack=touch /tmp/x",
            "ext::sh -c touch% /tmp/x",
            "fd::3",
            "file:///etc",
            "/srv/repo",
            "../repo",
            "https://user:token@github.com/org/repo.git",
            "https://token@github.com/org/repo.git",
            "https:///nohost",
            "https://github.com/org/repo\n",
            "ftp://example.invalid/repo",
        ] {
            assert!(check_url(bad).is_err(), "{bad:?} was allowed");
        }
        for bad in ["", ".", "..", "-x", "a/b", ".git", &"x".repeat(65)] {
            assert!(check_id(bad).is_err(), "{bad:?} was allowed");
        }
        check_id("drgnx-1.repo_x").unwrap();
    }

    // [D] pure (a temp repo, real git)
    #[test]
    fn a_mirror_is_bare_with_hooks_off() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let m = Mirror::ensure(b, t.path(), "r").unwrap();
            assert_eq!(m.git_dir, t.path().join("git/r"));
            assert!(eitri::fs::is_file(b, m.git_dir.join("HEAD")));
            assert!(
                !eitri::fs::present(b, m.git_dir.join("hooks")),
                "no template, so no sample hook"
            );
            let out = run(
                b,
                "read the config",
                m.git().cmd(b, ["config", "--local", "core.hooksPath"]),
                None,
            )
            .unwrap();
            assert_eq!(out, b"/dev/null\n");
            let again = Mirror::ensure(b, t.path(), "r").unwrap();
            assert_eq!(again.git_dir, m.git_dir);
        })
        .unwrap();
    }

    /// [D] pure (a temp repo, real git; the desktop's `unknown` folders under `git/`): a mirror that a sync made and no
    /// job checked out yet is in the register as a mirror at once, never an `unknown` folder.
    #[test]
    fn a_made_mirror_is_in_the_register_as_a_mirror() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            Mirror::ensure(b, t.path(), "r").unwrap();
            let reg = Register::open(b, t.path()).unwrap();
            let (item, rel) = reg.get("mirror:r").expect("the mirror is registered");
            assert_eq!(item.kind, forseti::disk::ItemKind::Mirror);
            assert_eq!(rel, Path::new("git/r"));
        })
        .unwrap();
    }

    /// [D] pure (real git): a job that sees the mirror's objects through an overlay gets files that nothing changes while it
    /// runs. A later fetch and a repack of the mirror, which removes the packs that were there, leave the copy as it was:
    /// the same files, and the commit still reads. The copy waits for the mirror's writer.
    #[test]
    fn a_fixed_copy_of_the_objects_outlives_a_repack_of_the_mirror() {
        use super::super::testutil::{commit_all, repo, user_git, write};
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let (src, tip) = repo(b, t.path(), &[(b"a", b"a\n")]);
            let m = Mirror::ensure(b, t.path(), "r").unwrap();
            let fetch = ["fetch", "-q", src.to_str().unwrap(), "+refs/*:refs/hub/*"];
            user_git(b, &m.git_dir, &fetch);
            user_git(b, &m.git_dir, &["repack", "-qad"]);
            let files = |at: &Path| {
                let mut names: Vec<_> = eitri::fs::read_dir(b, at.join("pack"))
                    .unwrap()
                    .map(|e| e.unwrap().file_name())
                    .collect();
                names.sort();
                names
            };
            let copy = m.fixed_objects(b, &t.path().join("copy")).unwrap();
            let before = files(&copy);
            assert_eq!(before, files(&m.git_dir.join("objects")));
            write(b, &src, b"b", b"b\n");
            commit_all(b, &src, "two");
            user_git(b, &m.git_dir, &fetch);
            user_git(b, &m.git_dir, &["repack", "-qad"]);
            assert_ne!(before, files(&m.git_dir.join("objects")), "repacked");
            assert_eq!(files(&copy), before);
            // a repository that has only the copy's objects reads the commit
            let alone = Mirror::ensure(b, t.path(), "alone").unwrap();
            eitri::fs::write(
                b,
                alone.git_dir.join("objects/info/alternates"),
                format!("{}\n", copy.display()),
            )
            .unwrap();
            assert!(alone.has_commit(b, &tip).unwrap());
            user_git(b, &alone.git_dir, &["fsck", "--full", &tip]);
            assert!(
                Mirror::try_writer(b, t.path(), "r").unwrap().is_some(),
                "the copy lets the writer go"
            );
        })
        .unwrap();
    }

    /// [D] pure (gate c47-all2 of 2026-12-21: two attempts of other trees fetched their bundles into one mirror at once,
    /// and the second ended `infra: setup` with "cannot lock ref 'refs/hub/hub/job': is at … but expected …"). A mirror
    /// has one writer at a time: while one holds it, no other gets it, in this process or another.
    #[test]
    fn a_mirror_lets_one_writer_in_at_a_time() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let w = Mirror::writer(b, t.path(), "r").unwrap();
            assert!(
                Mirror::try_writer(b, t.path(), "r").unwrap().is_none(),
                "a second writer of the mirror waits for the first"
            );
            assert!(
                Mirror::try_writer(b, t.path(), "s").unwrap().is_some(),
                "another mirror has its own writer"
            );
            drop(w);
            assert!(
                Mirror::try_writer(b, t.path(), "r").unwrap().is_some(),
                "the writer is free once the first lets go"
            );
        })
        .unwrap();
    }
}
