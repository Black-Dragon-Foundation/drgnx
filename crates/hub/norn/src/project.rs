//! Projects (Task 10; storage §5.3): `project:<root commit, 12 hex>`, taken once and kept; worktrees share their
//! repository's; slugs as `project_alias` rows. The git reads are the hardened ones of `hello` (`draugr::git` with
//! `Place::Trusted { read_only: true }`, a minimal environment, 3 s), run outside any write transaction.

use std::collections::HashMap;
use std::collections::hash_map::RandomState;
use std::ffi::{OsStr, OsString};
use std::hash::{BuildHasher, Hasher};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};
use urdr::graph::entity::{self, Changes, EntityNew, Origin};
use urdr::graph::{Tx, WriteError};

/// A repository as git shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectRef {
    /// `project:<12 hex>`, or `project:x-<8 base36>` before the first commit. What a first registration takes:
    /// [`register`] answers the project already stored for this repository when there is one.
    pub id: String,
    /// The git top-level (a worktree's main repository's for worktrees).
    pub root: PathBuf,
    /// The folder name (an alias).
    pub slug: String,
    /// The root commit the id is made from: the earliest by committer date, ties by sha.
    pub root_commit: Option<String>,
    /// Every root commit reachable from HEAD, in that order (a later merge can bring in an earlier one; the stored
    /// project is still found through the one it was made from).
    pub roots: Vec<String>,
}

/// How long a git command may take before it is given up (as `hello`'s).
const GIT_TIMEOUT: Duration = Duration::from_secs(3);

/// The variables git keeps from the hub's environment (as `hello`'s, call 10).
const GIT_ENV: [&str; 6] = [
    "PATH",
    stig::HOME_VAR,
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TMPDIR",
];

/// What git said: its output when it succeeded, `None` when it ran and failed (not a repository, no `HEAD`).
pub(crate) type GitAnswer = villa::Result<Option<String>>;

/// git ARGS in DIR, blocking: its whole output; `Ok(None)` when it ran and failed, or DIR is not a folder; an error
/// naming git when git is not the trusted one, cannot start, or takes over [`GIT_TIMEOUT`] (it is killed): no answer
/// is never read as a "no". `draugr::git`'s overrides, no terminal, stdin closed, a minimal environment. With the
/// `test-hooks` feature, the hub's seam `DRGNX_TEST_GIT=<program>` runs PROGRAM instead (a git that hangs).
pub(crate) fn git(dir: &Path, args: &[&str]) -> GitAnswer {
    #[cfg(feature = "test-hooks")]
    if let Some(program) = std::env::var_os("DRGNX_TEST_GIT") {
        return git_at(Path::new(&program), dir, args, GIT_TIMEOUT);
    }
    let program = draugr::git::git_program().map_err(|e| {
        villa::Error::unavailable(format!(
            "git {} in {}: no trusted git: {e}",
            args.join(" "),
            dir.display()
        ))
    })?;
    git_at(&program.path, dir, args, GIT_TIMEOUT)
}

/// The repository DIR is in, as a merge names it: its common git dir, absolute and canonical (one per clone, whatever
/// worktree of it asks); `Ok(None)` outside a repository. Blocking (git).
pub fn repo_of(dir: &Path) -> villa::Result<Option<String>> {
    let Some(common) = git(
        dir,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?
    else {
        return Ok(None);
    };
    let p = std::fs::canonicalize(common.trim())
        .map_err(|e| villa::Error::internal(format!("the git dir {}: {e}", common.trim())))?;
    Ok(Some(p.to_string_lossy().into_owned()))
}

fn git_at(program: &Path, dir: &Path, args: &[&str], timeout: Duration) -> GitAnswer {
    use draugr::git::{GitCall, Place, command};
    let fail = |what: String| {
        villa::Error::unavailable(format!(
            "git {} in {}: {what}",
            args.join(" "),
            dir.display()
        ))
    };
    if !dir.is_dir() {
        return Ok(None);
    }
    let (argv, extra) = command(&GitCall {
        place: Place::Trusted { read_only: true },
        allow_protocols: Vec::new(),
        args: args.iter().map(OsString::from).collect(),
    })
    .map_err(|e| fail(format!("{e:?}")))?;
    let set: Vec<(&str, &OsStr)> = extra
        .iter()
        .filter_map(|(k, v)| Some((k.to_str()?, v.as_os_str())))
        .collect();
    let env = draugr::env::build(&GIT_ENV, &[], &set);
    let spec = draugr::Spec {
        program: program.to_path_buf(),
        args: argv,
        env,
        cwd: Some(dir.to_path_buf()),
        stdin_null: true,
        pass_fds: Vec::new(),
        new_session: false,
    };
    // draugr ends git's whole process group once the timeout has passed
    let out = run_blocking(spec, timeout).map_err(|e| match e.kind() {
        std::io::ErrorKind::TimedOut => villa::Error::timeout(format!(
            "git {} in {}: no answer within {} ms, git was killed",
            args.join(" "),
            dir.display(),
            timeout.as_millis()
        )),
        _ => fail(format!("cannot run: {e}")),
    })?;
    if !out.status.success() {
        return Ok(None);
    }
    String::from_utf8(out.stdout)
        .map(Some)
        .map_err(|_| fail("its output is not UTF-8".into()))
}

/// SPEC run to its end by `draugr::run` on a thread of its own, which makes a runtime: this is also called from a
/// thread that already has one (a test's, a blocking pool's).
pub(crate) fn run_blocking(
    spec: draugr::Spec,
    timeout: Duration,
) -> std::io::Result<draugr::Output> {
    saman::spawn_thread("norn-git", move || draugr::run(spec, timeout))
        .map_err(std::io::Error::other)?
        .join()
        .map_err(|_| std::io::Error::other("the thread that runs the child panicked"))?
}

fn first_line(text: &str) -> Option<&str> {
    text.lines().find(|l| !l.is_empty())
}

/// `$HOME` as a truename.
fn home_dir() -> Option<PathBuf> {
    std::env::var_os(stig::HOME_VAR)
        .filter(|h| !h.is_empty())
        .and_then(|h| std::fs::canonicalize(h).ok())
}

/// `x-` and 8 base36 characters, random.
fn random_x() -> String {
    let mut h = RandomState::new().build_hasher();
    h.write_u128(
        stund::wall()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos()),
    );
    h.write_u32(std::process::id());
    format!("x-{}", base36(h.finish(), 8))
}

/// The last LEN base36 digits of V.
pub(crate) fn base36(mut v: u64, len: usize) -> String {
    const DIGITS: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut out = vec![b'0'; len];
    for slot in out.iter_mut().rev() {
        *slot = DIGITS[(v % 36) as usize];
        v /= 36;
    }
    String::from_utf8(out).expect("ASCII digits")
}

/// The git top-level of CWD and its project; `None` outside a repository (or CWD is not a folder), and for the home
/// folder itself (a repository of dotfiles holds no project, as `hello` rules). An error, naming git, when git
/// cannot answer (not trusted, cannot start, over its time): never read as "no project". Blocking (runs git): not on
/// an async worker, never under the writer's lock.
pub fn resolve(cwd: &Path) -> villa::Result<Option<ProjectRef>> {
    resolve_by(cwd, git)
}

/// [`resolve`] with GIT for the trusted git.
fn resolve_by(
    cwd: &Path,
    git: impl Fn(&Path, &[&str]) -> GitAnswer,
) -> villa::Result<Option<ProjectRef>> {
    let Some(top) = git(cwd, &["rev-parse", "--show-toplevel"])? else {
        return Ok(None);
    };
    let Some(top) = first_line(&top) else {
        return Ok(None);
    };
    let top = std::fs::canonicalize(top)
        .map_err(|e| villa::Error::io(format!("git's top-level {top}: {e}")).with_source(e))?;
    // A linked worktree's common dir is its main repository's `.git`: the main top-level is its parent.
    let root = git(
        cwd,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?
    .and_then(|out| first_line(&out).and_then(|l| std::fs::canonicalize(l).ok()))
    .filter(|common| common.file_name() == Some(OsStr::new(".git")))
    .and_then(|common| common.parent().map(Path::to_path_buf))
    .unwrap_or(top);
    if home_dir().as_deref() == Some(root.as_path()) {
        return Ok(None);
    }
    let Some(slug) = root.file_name().map(|n| n.to_string_lossy().into_owned()) else {
        return Ok(None);
    };
    // no `HEAD` yet (no commit): no root commit
    let mut roots: Vec<(i64, String)> =
        git(cwd, &["log", "--max-parents=0", "--format=%ct %H", "HEAD"])?
            .map(|out| {
                out.lines()
                    .filter_map(|l| {
                        let (ct, sha) = l.split_once(' ')?;
                        let ok = sha.len() >= 12 && sha.bytes().all(|b| b.is_ascii_hexdigit());
                        Some((ct.parse().ok()?, ok.then(|| sha.to_ascii_lowercase())?))
                    })
                    .collect()
            })
            .unwrap_or_default();
    roots.sort();
    let roots: Vec<String> = roots.into_iter().map(|(_, sha)| sha).collect();
    let root_commit = roots.first().cloned();
    let id = match &root_commit {
        Some(sha) => format!("project:{}", &sha[..12]),
        None => format!("project:{}", random_x()),
    };
    Ok(Some(ProjectRef {
        id,
        root,
        slug,
        root_commit,
        roots,
    }))
}

/// A live `project` entity: `(n, data.root, data.path)`.
type Stored = (i64, Option<String>, Option<String>);

/// The live `project` entities.
fn projects(tx: &Tx<'_>) -> Result<Vec<Stored>, WriteError> {
    let mut stmt = tx.sql().prepare(
        "select n, json_extract(data, '$.root'), json_extract(data, '$.path') from entity \
         where kind = 'project' and retired_tx is null order by n",
    )?;
    let rows = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// A new `project` entity for ROOT under ID, its `project` column its own `n`.
fn create(tx: &mut Tx<'_>, id: &str, root: &ProjectRef) -> Result<i64, WriteError> {
    let ent = entity::create(
        tx,
        EntityNew {
            id: id.to_string(),
            kind: "project".into(),
            project: None,
            title: Some(root.slug.clone()),
            status: None,
            body: None,
            priority: None,
            assignee: None,
            data: json!({
                "root": root.root_commit,
                "path": root.root.to_string_lossy(),
            }),
            origin: Origin::Recorded,
            source: None,
        },
    )?;
    entity::update(
        tx,
        ent.n,
        None,
        Changes {
            project: Some(Some(ent.n)),
            ..Changes::default()
        },
    )?;
    Ok(ent.n)
}

/// The project entity of ROOT (made when new) and its `n`; its slug becomes an alias when no project has it yet (a
/// renamed folder adds one; a slug another project holds stays with it).
///
/// - With a root commit: the stored project made from any of ROOT's roots (so a later merge of an earlier root
///   changes nothing), else a new `project:<12 hex>`. A `project:x-…` project of the same folder (made before the
///   first commit) gives its aliases to it and is retired, `data.moved_to` naming the new id.
/// - Without one: the `project:x-…` project of the same folder, else a new one under `root.id`.
pub fn register(tx: &mut Tx<'_>, root: &ProjectRef) -> Result<i64, WriteError> {
    let path = root.root.to_string_lossy().into_owned();
    let path = Some(path.as_str());
    let live = projects(tx)?;
    let n = match &root.root_commit {
        Some(_) => {
            let stored = live
                .iter()
                .find(|(_, r, _)| r.as_ref().is_some_and(|r| root.roots.contains(r)));
            let n = match stored {
                Some((n, _, _)) => *n,
                None => create(tx, &root.id, root)?,
            };
            for (x, _, _) in live
                .iter()
                .filter(|(x, r, p)| *x != n && r.is_none() && p.as_deref() == path)
            {
                let slugs: Vec<String> = {
                    let mut stmt = tx.sql().prepare(
                        "select slug from project_alias where project = ?1 order by slug",
                    )?;
                    stmt.query_map([x], |r| r.get(0))?
                        .collect::<Result<_, _>>()?
                };
                for slug in slugs {
                    entity::set_alias(tx, &slug, n)?;
                }
                let moved_to = entity::by_n(tx.sql(), n)?.map_or(Value::Null, |e| json!(e.id));
                entity::update(
                    tx,
                    *x,
                    None,
                    Changes {
                        data_patch: Some(json!({ "moved_to": moved_to })),
                        ..Changes::default()
                    },
                )?;
                entity::retire(tx, *x)?;
            }
            n
        }
        None => match live
            .iter()
            .find(|(_, r, p)| r.is_none() && p.as_deref() == path)
        {
            Some((n, _, _)) => *n,
            None => create(tx, &root.id, root)?,
        },
    };
    let holder: Option<i64> = tx
        .sql()
        .query_row(
            "select project from project_alias where slug = ?1",
            [&root.slug],
            |r| r.get(0),
        )
        .map(Some)
        .or_else(|e| match e {
            urdr::SqliteError::QueryReturnedNoRows => Ok(None),
            e => Err(e),
        })?;
    if holder.is_none() {
        entity::set_alias(tx, &root.slug, n)?;
    }
    Ok(n)
}

/// Folders resolved to projects outside any write transaction (the hub fills it when a session starts; Task 11's
/// migration fills it at its step 0), so [`crate::scope::Caller::from_identity`] runs no git. A folder resolved but
/// not yet registered has no `n`, and a caller there has no project until [`ProjectCache::set_registered`]. Keyed by
/// the folder exactly as given (the session's `home`); bounded by the folders sessions start in, [`Self::forget`]
/// drops one.
#[derive(Debug, Default)]
pub struct ProjectCache {
    dirs: HashMap<PathBuf, Option<(ProjectRef, Option<i64>)>>,
}

impl ProjectCache {
    /// Resolve DIR now ([`resolve`]: blocking, runs git) and keep the answer; a known `n` is kept while the
    /// resolved id is unchanged. When git cannot answer, nothing is kept (the next look asks again) and the error
    /// is returned.
    pub fn fill(&mut self, dir: &Path) -> villa::Result<Option<&ProjectRef>> {
        let resolved = resolve(dir)?;
        let n = match (self.dirs.get(dir), &resolved) {
            (Some(Some((old, n))), Some(new)) if old.id == new.id => *n,
            _ => None,
        };
        self.insert(dir.to_path_buf(), resolved);
        if let Some(n) = n {
            self.set_n(dir, n);
        }
        Ok(self.get(dir))
    }

    /// Keep PROJECT (an answer of [`resolve`], or `None`: no project) for DIR, unregistered.
    pub fn insert(&mut self, dir: PathBuf, project: Option<ProjectRef>) {
        self.dirs.insert(dir, project.map(|p| (p, None)));
    }

    /// DIR's project as resolved, if DIR was resolved and is in one.
    pub fn get(&self, dir: &Path) -> Option<&ProjectRef> {
        self.dirs.get(dir)?.as_ref().map(|(p, _)| p)
    }

    /// The registered entity `n` of DIR's project.
    pub fn project_n(&self, dir: &Path) -> Option<i64> {
        self.dirs.get(dir)?.as_ref()?.1
    }

    /// The resolved projects not registered yet (one per id), for one write of [`register`]s.
    pub fn unregistered(&self) -> Vec<ProjectRef> {
        let mut out: Vec<ProjectRef> = Vec::new();
        for (p, n) in self.dirs.values().flatten() {
            if n.is_none() && !out.iter().any(|o| o.id == p.id) {
                out.push(p.clone());
            }
        }
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out
    }

    /// [`register`] answered N for the project resolved as ID: every folder resolved to it gets it.
    pub fn set_registered(&mut self, id: &str, n: i64) {
        for (p, slot) in self.dirs.values_mut().flatten() {
            if p.id == id {
                *slot = Some(n);
            }
        }
    }

    fn set_n(&mut self, dir: &Path, n: i64) {
        if let Some(Some((_, slot))) = self.dirs.get_mut(dir) {
            *slot = Some(n);
        }
    }

    /// Forget DIR.
    pub fn forget(&mut self, dir: &Path) {
        self.dirs.remove(dir);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::scope::testkit;
    use urdr::graph::{Class, TxMeta};

    /// A git command for the fixtures: no global or system config, fixed names, dates from DATE (unix seconds).
    fn sh(dir: &Path, args: &[&str], date: Option<i64>) {
        let stamp = date.map(|d| std::ffi::OsString::from(format!("@{d} +0000")));
        let mut set: Vec<(&str, &OsStr)> = vec![
            ("GIT_CONFIG_NOSYSTEM", OsStr::new("1")),
            ("GIT_CONFIG_GLOBAL", OsStr::new("/dev/null")),
        ];
        if let Some(s) = &stamp {
            set.push(("GIT_COMMITTER_DATE", s));
            set.push(("GIT_AUTHOR_DATE", s));
        }
        let mut argv: Vec<OsString> = [
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.invalid",
            "-c",
            "init.defaultBranch=main",
            "-c",
            "commit.gpgsign=false",
        ]
        .into_iter()
        .map(OsString::from)
        .collect();
        argv.extend(args.iter().map(OsString::from));
        let out = run_blocking(
            draugr::Spec {
                program: draugr::git::git_program().expect("a trusted git").path,
                args: argv,
                env: draugr::env::build(&["PATH"], &[], &set),
                cwd: Some(dir.to_path_buf()),
                stdin_null: true,
                pass_fds: Vec::new(),
                new_session: false,
            },
            Duration::from_secs(30),
        )
        .expect("git runs");
        assert!(out.status.success(), "git {args:?} in {}", dir.display());
    }

    /// A repository NAME under BASE with one commit at DATE.
    pub(crate) fn repo(base: &Path, name: &str, date: Option<i64>) -> PathBuf {
        let dir = base.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        sh(&dir, &["init", "-q"], None);
        if let Some(d) = date {
            sh(
                &dir,
                &["commit", "-q", "--allow-empty", "-m", "first"],
                Some(d),
            );
        }
        dir
    }

    fn hub() -> TxMeta {
        TxMeta::new("hub", Class::System, "test")
    }

    fn aliases(conn: &urdr::Connection) -> Vec<(String, i64)> {
        let mut stmt = conn
            .prepare("select slug, project from project_alias order by slug")
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    #[test]
    fn root_commit_is_stable_across_a_folder_rename() {
        let base = tempfile::tempdir().unwrap();
        let alpha = repo(base.path(), "alpha", Some(1_600_000_000));
        let before = resolve(&alpha).unwrap().expect("a repository");
        assert!(before.id.starts_with("project:") && before.id.len() == "project:".len() + 12);
        assert_eq!(before.slug, "alpha");
        let beta = base.path().join("beta");
        eitri::rename_dir(&alpha, &beta).unwrap();
        let after = resolve(&beta).unwrap().expect("a repository");
        assert_eq!(after.id, before.id);
        assert_eq!(after.slug, "beta");

        let (_d, _p, mut conn) = testkit::db();
        let n1 = testkit::write(&mut conn, hub(), |tx| register(tx, &before)).unwrap();
        let n2 = testkit::write(&mut conn, hub(), |tx| register(tx, &after)).unwrap();
        assert_eq!(n1, n2);
        assert_eq!(
            aliases(&conn),
            [("alpha".to_string(), n1), ("beta".to_string(), n1)]
        );
        let e = entity::by_n(&conn, n1).unwrap().unwrap();
        assert_eq!(e.id, before.id);
        assert_eq!(e.project, Some(n1));
        assert_eq!(e.data["root"], json!(before.root_commit));
    }

    #[test]
    fn several_roots_pick_the_earliest() {
        let base = tempfile::tempdir().unwrap();
        let dir = repo(base.path(), "many", Some(1_700_000_000));
        let first = resolve(&dir).unwrap().unwrap();
        let (_d, _p, mut conn) = testkit::db();
        let n = testkit::write(&mut conn, hub(), |tx| register(tx, &first)).unwrap();
        // An unrelated history with an earlier root, merged in.
        sh(&dir, &["checkout", "-q", "--orphan", "old"], None);
        sh(
            &dir,
            &["commit", "-q", "--allow-empty", "-m", "old"],
            Some(1_500_000_000),
        );
        sh(&dir, &["checkout", "-q", "main"], None);
        sh(
            &dir,
            &[
                "merge",
                "-q",
                "--allow-unrelated-histories",
                "-m",
                "merge",
                "old",
            ],
            Some(1_700_000_100),
        );
        let merged = resolve(&dir).unwrap().unwrap();
        assert_eq!(merged.roots.len(), 2);
        assert_ne!(
            merged.id, first.id,
            "the earliest root names a fresh registration"
        );
        assert_eq!(merged.roots[1], first.root_commit.clone().unwrap());
        // The stored project never changes.
        let again = testkit::write(&mut conn, hub(), |tx| register(tx, &merged)).unwrap();
        assert_eq!(again, n);
        // A fresh store takes the earliest root.
        let (_d2, _p2, mut fresh) = testkit::db();
        let m = testkit::write(&mut fresh, hub(), |tx| register(tx, &merged)).unwrap();
        assert_eq!(entity::by_n(&fresh, m).unwrap().unwrap().id, merged.id);
    }

    #[test]
    fn worktrees_share_a_project() {
        let base = tempfile::tempdir().unwrap();
        let main = repo(base.path(), "main-repo", Some(1_600_000_000));
        sh(
            &main,
            &["worktree", "add", "-q", "-b", "side", "../side-wt"],
            None,
        );
        let wt = base.path().join("side-wt");
        let a = resolve(&main).unwrap().unwrap();
        let b = resolve(&wt).unwrap().unwrap();
        assert_eq!(a, b);
        assert_eq!(b.slug, "main-repo");
        // From a folder inside the worktree too.
        std::fs::create_dir(wt.join("sub")).unwrap();
        assert_eq!(resolve(&wt.join("sub")).unwrap().unwrap().id, a.id);
    }

    #[test]
    fn no_commits_gets_x_then_moves() {
        let base = tempfile::tempdir().unwrap();
        let dir = repo(base.path(), "fresh", None);
        let x = resolve(&dir).unwrap().unwrap();
        assert!(x.id.starts_with("project:x-") && x.id.len() == "project:x-".len() + 8);
        assert_eq!(x.root_commit, None);
        let (_d, _p, mut conn) = testkit::db();
        let nx = testkit::write(&mut conn, hub(), |tx| register(tx, &x)).unwrap();
        // Resolved again (a new random id): the same folder's project.
        let x2 = resolve(&dir).unwrap().unwrap();
        assert_eq!(
            testkit::write(&mut conn, hub(), |tx| register(tx, &x2)).unwrap(),
            nx
        );
        sh(
            &dir,
            &["commit", "-q", "--allow-empty", "-m", "first"],
            Some(1_600_000_000),
        );
        let real = resolve(&dir).unwrap().unwrap();
        assert!(!real.id.starts_with("project:x-"));
        let n = testkit::write(&mut conn, hub(), |tx| register(tx, &real)).unwrap();
        assert_ne!(n, nx);
        assert_eq!(aliases(&conn), [("fresh".to_string(), n)]);
        let old = entity::by_n(&conn, nx).unwrap().unwrap();
        assert!(old.retired_tx.is_some());
        assert_eq!(old.data["moved_to"], json!(real.id));
    }

    /// A git that does not answer in time is no answer about the project: `resolve` says git failed, naming it, and
    /// never reads it as "no project" (whose callers then use the global settings).
    #[test]
    fn a_git_that_hangs_is_an_error_not_no_project() {
        let d = tempfile::tempdir().unwrap();
        let dir = repo(d.path(), "r", Some(1_000_000_000));
        let slow = d.path().join("slow-git");
        hlaup::write(&slow, "#!/bin/sh\nsleep 5\n").unwrap();
        // the error names the 300 ms bound it gave up at: the first call, not the sleep's 5 s
        let r = resolve_by(&dir, |d, a| git_at(&slow, d, a, Duration::from_millis(300)));
        let e = r
            .expect_err("a git that does not answer is an error")
            .to_string();
        assert!(
            e.contains("git rev-parse --show-toplevel") && e.contains("no answer within 300 ms"),
            "{e}"
        );
        // a git that answers "no" is still no project
        let no = d.path().join("no-git");
        hlaup::write(&no, "#!/bin/sh\nexit 128\n").unwrap();
        assert!(
            resolve_by(&dir, |d, a| git_at(&no, d, a, Duration::from_secs(5)))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn outside_a_repo_is_none() {
        let base = tempfile::tempdir().unwrap();
        // Unless the temp folder itself lies in a repository (then there is nothing to show here).
        if git(base.path(), &["rev-parse", "--show-toplevel"]).is_ok_and(|a| a.is_none()) {
            assert!(resolve(base.path()).unwrap().is_none());
        }
        assert!(resolve(&base.path().join("missing")).unwrap().is_none());
        let mut cache = ProjectCache::default();
        assert!(cache.fill(&base.path().join("missing")).unwrap().is_none());
        assert_eq!(cache.project_n(&base.path().join("missing")), None);
    }

    #[test]
    fn the_cache_hands_out_registered_projects_only() {
        let base = tempfile::tempdir().unwrap();
        let dir = repo(base.path(), "cached", Some(1_600_000_000));
        let mut cache = ProjectCache::default();
        let p = cache.fill(&dir).unwrap().cloned().unwrap();
        assert_eq!(cache.project_n(&dir), None);
        assert_eq!(cache.unregistered(), std::slice::from_ref(&p));
        cache.set_registered(&p.id, 7);
        assert_eq!(cache.project_n(&dir), Some(7));
        assert!(cache.unregistered().is_empty());
        cache.fill(&dir).unwrap();
        assert_eq!(cache.project_n(&dir), Some(7), "the same id keeps its n");
        cache.forget(&dir);
        assert_eq!(cache.get(&dir), None);
    }
}
