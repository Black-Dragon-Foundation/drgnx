//! Projects: the one definition of what a project is, and its one store (the `project` entities of work.db). hattr
//! (the settings levels), muninn (the search stores) and leidangr (the runners' registry) read through [`Door`] and keep
//! no definition of their own.
//!
//! - **The id is minted** (`p` and 12 hex) the first time a checkout is seen and kept; what git shows is evidence the
//!   state type [`binding`] matches on (the root commits, which may grow, and the origin). A checkout that is moved,
//!   a second clone and a linked worktree are the same project; a fork with another origin is another; a folder that
//!   is not a repository is keyed by its path; a shallow clone, a repository with no commit and a git that cannot
//!   answer are *provisional*, with their reason, until their first full look binds them in place.
//! - **One writer:** `place_with` is the only function that writes the table: it reads the rows, moves them with
//!   [`binding::apply`] and writes what changed, in the caller's transaction. The slugs are `project_alias` rows.
//! - **Git** is the hardened one of `hello` (`draugr::git` with `Place::Trusted { read_only: true }`, a minimal
//!   environment, 3 s), run outside any write transaction. The roots are read without replace objects, over the heads,
//!   remotes and tags only (not notes or stashes).

use std::collections::hash_map::RandomState;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::hash::{BuildHasher, Hasher};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};
use urdr::graph::entity::{self, Changes, EntityNew, Home, Origin};
use urdr::graph::{Class, Tx, TxMeta, WriteError};

pub mod binding;
pub mod folder;

pub use binding::{Binding, Look, Row, Seen, Why};

use crate::store::CoordDb;

/// A repository as git shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectRef {
    /// The main checkout: the git dir's parent (a linked worktree's main repository), else the checkout's own top-level.
    pub root: PathBuf,
    /// The folder name (an alias).
    pub slug: String,
    /// What git showed: the git dir, the checkout's top-level, the origin, the roots and whether it is shallow.
    pub look: Look,
}

impl ProjectRef {
    /// A repository as a test or a tool made it up: ROOT is its folder, SLUG its name, ROOTS its root commits (no origin,
    /// whole).
    pub fn fixture(root: &str, slug: &str, roots: &[&str]) -> ProjectRef {
        ProjectRef {
            root: PathBuf::from(root),
            slug: slug.to_owned(),
            look: Look {
                key: format!("{root}/.git"),
                top: root.to_owned(),
                origin: None,
                roots: roots.iter().map(|r| (*r).to_owned()).collect(),
                shallow: false,
            },
        }
    }

    /// The same, with an origin.
    pub fn with_origin(mut self, origin: &str) -> ProjectRef {
        self.look.origin = Some(origin.to_owned());
        self
    }
}

/// What a folder is: a repository, or not one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Observed {
    /// Not a git repository (or not a folder any more): keyed by its path.
    Folder(PathBuf),
    Repo(ProjectRef),
}

impl Observed {
    fn seen(&self) -> Seen {
        match self {
            Observed::Folder(p) => Seen::Folder {
                path: p.to_string_lossy().into_owned(),
            },
            Observed::Repo(r) => Seen::Repo(r.look.clone()),
        }
    }

    fn title(&self) -> String {
        match self {
            Observed::Folder(p) => p.file_name().map(|n| n.to_string_lossy().into_owned()),
            Observed::Repo(r) => Some(r.slug.clone()),
        }
        .unwrap_or_default()
    }

    /// The main checkout, or the folder itself.
    fn root(&self) -> PathBuf {
        match self {
            Observed::Folder(p) => p.clone(),
            Observed::Repo(r) => r.root.clone(),
        }
    }

    fn top(&self) -> PathBuf {
        match self {
            Observed::Folder(p) => p.clone(),
            Observed::Repo(r) => PathBuf::from(&r.look.top),
        }
    }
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
pub type GitAnswer = villa::Result<Option<String>>;

/// git ARGS in DIR, blocking: its whole output; `Ok(None)` when it ran and failed, or DIR is not a folder; an error
/// naming git when git is not the trusted one, cannot start, or takes over [`GIT_TIMEOUT`] (it is killed): no answer
/// is never read as a "no". `draugr::git`'s overrides, no terminal, stdin closed, a minimal environment. With the
/// `test-hooks` feature, the hub's seam `DRGNX_TEST_GIT=<program>` runs PROGRAM instead (a git that hangs).
pub fn git(b: &saman::Blocking, dir: &Path, args: &[&str]) -> GitAnswer {
    #[cfg(feature = "test-hooks")]
    if let Some(program) = stig::var_os("DRGNX_TEST_GIT") {
        return git_at(b, Path::new(&program), dir, args, GIT_TIMEOUT);
    }
    let program = draugr::git::git_program(b).map_err(|e| {
        villa::Error::unavailable(format!(
            "git {} in {}: no trusted git: {e}",
            args.join(" "),
            dir.display()
        ))
    })?;
    git_at(b, &program.path, dir, args, GIT_TIMEOUT)
}

/// The time (seconds since the epoch) of the last commit that touched FILE; `Ok(None)` when git has none (a file that is
/// not tracked, or no repository). Blocking (git).
pub fn commit_time(b: &saman::Blocking, file: &Path) -> villa::Result<Option<f64>> {
    let (Some(dir), Some(name)) = (file.parent(), file.file_name()) else {
        return Ok(None);
    };
    let name = name.to_string_lossy();
    let Some(out) = git(b, dir, &["log", "-1", "--format=%ct", "--", &name])? else {
        return Ok(None);
    };
    Ok(out.trim().parse::<f64>().ok())
}

/// The repository DIR is in, as a merge names it: its common git dir, absolute and canonical (one per clone, whatever
/// worktree of it asks); `Ok(None)` outside a repository. Blocking (git).
pub fn repo_of(b: &saman::Blocking, dir: &Path) -> villa::Result<Option<String>> {
    let Some(common) = git(
        b,
        dir,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?
    else {
        return Ok(None);
    };
    let p = eitri::fs::canonicalize(b, common.trim())
        .map_err(|e| villa::Error::internal(format!("the git dir {}: {e}", common.trim())))?;
    Ok(Some(p.to_string_lossy().into_owned()))
}

fn git_at(
    b: &saman::Blocking,
    program: &Path,
    dir: &Path,
    args: &[&str],
    timeout: Duration,
) -> GitAnswer {
    use draugr::git::{GitCall, Place, command};
    let fail = |what: String| {
        villa::Error::unavailable(format!(
            "git {} in {}: {what}",
            args.join(" "),
            dir.display()
        ))
    };
    if !eitri::fs::is_dir(b, dir) {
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
    let out = run_blocking(b, spec, timeout).map_err(|e| match e.kind() {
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

/// SPEC run to its end by `draugr::run` on this thread, which the [`saman::Blocking`] token shows may wait; an async
/// caller awaits `draugr::run_async`.
pub(crate) fn run_blocking(
    b: &saman::Blocking,
    spec: draugr::Spec,
    timeout: Duration,
) -> std::io::Result<draugr::Output> {
    draugr::run(b, spec, timeout)
}

fn first_line(text: &str) -> Option<&str> {
    text.lines().find(|l| !l.is_empty())
}

/// `$HOME` as a truename.
fn home_dir(b: &saman::Blocking) -> Option<PathBuf> {
    stig::var_os(stig::HOME_VAR)
        .filter(|h| !h.is_empty())
        .and_then(|h| eitri::fs::canonicalize(b, h).ok())
}

/// A new project id: `p` and 12 hex digits, random, not in TAKEN (which then holds it).
fn mint(taken: &mut HashSet<String>) -> String {
    loop {
        let mut h = RandomState::new().build_hasher();
        h.write_u128(
            stund::wall()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos()),
        );
        h.write_u32(std::process::id());
        h.write_usize(taken.len());
        let id = format!("p{:012x}", h.finish() & 0xffff_ffff_ffff);
        if taken.insert(id.clone()) {
            return id;
        }
    }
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

/// URL as a comparable origin: no scheme, no user, no trailing `.git` or slash, the host in lower case, and the
/// `host:path` of scp-style addresses as `host/path`.
pub fn normalise_origin(url: &str) -> String {
    let u = url.trim();
    let u = u.split_once("://").map_or(u, |(_, rest)| rest);
    let u = u.rsplit_once('@').map_or(u, |(_, rest)| rest);
    let (host, path) = match u.split_once(['/', ':']) {
        Some((h, p)) => (h, p.trim_start_matches('/')),
        None => (u, ""),
    };
    let path = path.trim_end_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    format!("{}/{path}", host.to_ascii_lowercase())
}

/// What the folder DIR is: the repository its checkout is in, with what git shows of it, or a folder that is not one.
/// An error, naming git, when git cannot answer (not trusted, cannot start, over its time): never read as "not a
/// repository". Blocking (runs git): not on an async worker, never under the writer's lock.
pub fn observe(b: &saman::Blocking, dir: &Path) -> villa::Result<Observed> {
    observe_by(b, dir, |d, args| git(b, d, args))
}

/// [`observe`] with GIT for the trusted git.
fn observe_by(
    b2: &saman::Blocking,
    dir: &Path,
    git: impl Fn(&Path, &[&str]) -> GitAnswer,
) -> villa::Result<Observed> {
    let folder =
        || Observed::Folder(eitri::fs::canonicalize(b2, dir).unwrap_or_else(|_| dir.to_path_buf()));
    let Some(top) = git(dir, &["rev-parse", "--show-toplevel"])? else {
        return Ok(folder());
    };
    let Some(top) = first_line(&top) else {
        return Ok(folder());
    };
    let top = eitri::fs::canonicalize(b2, top)
        .map_err(|e| villa::Error::io(format!("git's top-level {top}: {e}")).with_source(e))?;
    let common = git(
        dir,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?
    .and_then(|out| first_line(&out).and_then(|l| eitri::fs::canonicalize(b2, l).ok()));
    let key = common
        .as_deref()
        .unwrap_or(top.as_path())
        .to_string_lossy()
        .into_owned();
    // The main checkout is the git dir's parent when it holds files besides `.git`; a bare repository (or a worktree
    // mounted alone, beside it) has no main checkout, and the checkout is its own.
    let root = common
        .as_deref()
        .filter(|c| c.file_name() == Some(OsStr::new(".git")))
        .and_then(Path::parent)
        .filter(|main| {
            eitri::fs::read_dir(b2, main)
                .is_ok_and(|d| d.flatten().any(|e| e.file_name() != ".git"))
        })
        .map_or_else(|| top.clone(), Path::to_path_buf);
    let slug = root
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let shallow = git(dir, &["rev-parse", "--is-shallow-repository"])?
        .is_some_and(|o| first_line(&o) == Some("true"));
    // the heads, remotes and tags only (not notes or stashes), without replace objects; no `HEAD` yet: no root
    let roots: BTreeSet<String> = git(
        dir,
        &[
            "--no-replace-objects",
            "rev-list",
            "--max-parents=0",
            "--branches",
            "--remotes",
            "--tags",
        ],
    )?
    .map(|out| {
        out.lines()
            .map(str::trim)
            .filter(|sha| sha.len() >= 12 && sha.bytes().all(|b| b.is_ascii_hexdigit()))
            .map(str::to_ascii_lowercase)
            .collect()
    })
    .unwrap_or_default();
    let origin = git(dir, &["remote", "get-url", "origin"])?
        .and_then(|o| first_line(&o).map(normalise_origin));
    Ok(Observed::Repo(ProjectRef {
        root,
        slug,
        look: Look {
            key,
            top: top.to_string_lossy().into_owned(),
            origin,
            roots,
            shallow,
        },
    }))
}

/// The git top-level of CWD and its project; `None` outside a repository (or CWD is not a folder), and for the home
/// folder itself (a repository of dotfiles holds no project, as `hello` rules). An error, naming git, when git
/// cannot answer (not trusted, cannot start, over its time): never read as "no project". Blocking (runs git): not on
/// an async worker, never under the writer's lock.
pub fn resolve(b: &saman::Blocking, cwd: &Path) -> villa::Result<Option<ProjectRef>> {
    resolve_by(b, cwd, |d, args| git(b, d, args))
}

/// [`resolve`] with GIT for the trusted git.
fn resolve_by(
    b: &saman::Blocking,
    cwd: &Path,
    git: impl Fn(&Path, &[&str]) -> GitAnswer,
) -> villa::Result<Option<ProjectRef>> {
    let Observed::Repo(p) = observe_by(b, cwd, git)? else {
        return Ok(None);
    };
    if home_dir(b).as_deref() == Some(p.root.as_path()) || p.slug.is_empty() {
        return Ok(None);
    }
    Ok(Some(p))
}

/// The live project rows with their entities' `n`, in order, and every project id ever made (retired ones too).
/// The project table as stored: each row with its entity `n`, and every id taken (a retired project's too).
type Stored = (Vec<(i64, Row)>, HashSet<String>);

fn table(conn: &urdr::Connection) -> Result<Stored, urdr::SqliteError> {
    let mut stmt = conn.prepare(
        "select n, id, data, retired_tx is null from entity where kind = 'project' order by n",
    )?;
    let all = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, bool>(3)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let taken = all
        .iter()
        .filter_map(|(_, id, _, _)| id.strip_prefix("project:").map(str::to_owned))
        .collect();
    let rows = all
        .into_iter()
        .filter(|(_, _, _, live)| *live)
        .filter_map(|(n, id, data, _)| {
            let bare = id.strip_prefix("project:")?;
            let data: Value = serde_json::from_str(&data).ok()?;
            Some((n, Row::from_data(bare, &data)?))
        })
        .collect();
    Ok((rows, taken))
}

/// The entity `n` of the project SEEN is in: made when new, its row moved when SEEN taught it something. This is the
/// table's one writer ([`binding::apply`] is its transition); it writes only what changed. The project's TITLE is its
/// folder name. Refused, with both ids named, when SEEN matches two projects.
/// MAIN is the repository's main checkout (the folder itself for one that is not): the entity's `path`, where a new
/// record of the project is made. A checkout that matches two projects is answered as a value, nothing written then.
fn place_seen(
    tx: &mut Tx<'_>,
    seen: &Seen,
    title: &str,
    main: &str,
) -> Result<Result<(i64, Row), binding::Refused>, WriteError> {
    place_with(tx, seen, title, main, None)
}

/// [`place_seen`], a new project taking the id GIVEN when there is one (a fixture's known id) instead of a minted one.
fn place_with(
    tx: &mut Tx<'_>,
    seen: &Seen,
    title: &str,
    main: &str,
    given: Option<&str>,
) -> Result<Result<(i64, Row), binding::Refused>, WriteError> {
    let (stored, mut taken) = table(tx.sql())?;
    let before: Vec<Row> = stored.iter().map(|(_, r)| r.clone()).collect();
    let mut rows = before.clone();
    let mut mint_one = || match given {
        Some(id) => id.to_owned(),
        None => mint(&mut taken),
    };
    let i = match binding::apply(&mut rows, seen, &mut mint_one) {
        Ok(i) => i,
        Err(refused) => return Ok(Err(refused)),
    };
    let mut ns: Vec<i64> = stored.iter().map(|(n, _)| *n).collect();
    for (j, row) in rows.iter().enumerate() {
        if j >= before.len() {
            let ent = entity::create(
                tx,
                EntityNew {
                    id: format!("project:{}", row.id),
                    kind: "project".into(),
                    home: Home::ITSELF,
                    title: Some(title.to_owned()),
                    status: None,
                    body: None,
                    priority: None,
                    assignee: None,
                    data: with_path(row.to_data(), main),
                    origin: Origin::Recorded,
                    source: None,
                },
            )?;
            ns.push(ent.n);
        } else if *row != before[j] {
            entity::update(
                tx,
                ns[j],
                None,
                Changes {
                    data_patch: Some(with_path(row.to_data(), main)),
                    ..Changes::default()
                },
            )?;
        }
    }
    // the main checkout is read by whoever makes a record in the project: kept current when the row did not move
    if i < before.len()
        && rows[i] == before[i]
        && entity::by_n(tx.sql(), ns[i])?
            .is_some_and(|e| e.data.get("path").and_then(Value::as_str) != Some(main))
    {
        entity::update(
            tx,
            ns[i],
            None,
            Changes {
                data_patch: Some(json!({ "path": main })),
                ..Changes::default()
            },
        )?;
    }
    Ok(Ok((ns[i], rows[i].clone())))
}

/// DATA (a row's) with the main checkout MAIN as its `path`.
fn with_path(mut data: Value, main: &str) -> Value {
    data["path"] = json!(main);
    data
}

/// The live project whose main checkout is the nearest folder above ROOT: the project folder around a repository,
/// whose records the repository's agents read. Never ROOT's own project, and never a sister of it.
pub fn around(conn: &urdr::Connection, root: &Path) -> Result<Option<i64>, urdr::SqliteError> {
    let mut stmt = conn.prepare(
        "select n, json_extract(data, '$.path') from entity where kind = 'project' and retired_tx is null",
    )?;
    let paths = stmt
        .query_map([], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(root.ancestors().skip(1).find_map(|above| {
        paths
            .iter()
            .find(|(_, p)| p.as_deref().is_some_and(|p| Path::new(p) == above))
            .map(|(n, _)| *n)
    }))
}

/// The project entity of ROOT (made when new) and its `n`; its slug becomes an alias when no project has it yet (a
/// renamed folder adds one; a slug another project holds stays with it).
pub fn register(tx: &mut Tx<'_>, root: &ProjectRef) -> Result<i64, WriteError> {
    let main = root.root.to_string_lossy();
    let (n, _) = place_seen(tx, &Seen::Repo(root.look.clone()), &root.slug, &main)?
        .map_err(|e| WriteError::Refused(e.to_string()))?;
    alias(tx, &root.slug, n)?;
    Ok(n)
}

/// [`register`] for a fixture that needs to know the id: a new project takes ID (`p` and 12 hex) rather than a minted one.
pub fn register_as(tx: &mut Tx<'_>, root: &ProjectRef, id: &str) -> Result<i64, WriteError> {
    let main = root.root.to_string_lossy();
    let (n, _) = place_with(
        tx,
        &Seen::Repo(root.look.clone()),
        &root.slug,
        &main,
        Some(id),
    )?
    .map_err(|e| WriteError::Refused(e.to_string()))?;
    alias(tx, &root.slug, n)?;
    Ok(n)
}

fn alias(tx: &mut Tx<'_>, slug: &str, n: i64) -> Result<(), WriteError> {
    if slug.is_empty() {
        return Ok(());
    }
    let holder: Option<i64> = tx
        .sql()
        .query_row(
            "select project from project_alias where slug = ?1",
            [slug],
            |r| r.get(0),
        )
        .map(Some)
        .or_else(|e| match e {
            urdr::SqliteError::QueryReturnedNoRows => Ok(None),
            e => Err(e),
        })?;
    if holder.is_none() {
        entity::set_alias(tx, slug, n)?;
    }
    Ok(())
}

/// The `n` of the project whose main checkout is DIR.
pub fn at(conn: &urdr::Connection, dir: &Path) -> Result<Option<i64>, urdr::SqliteError> {
    conn.query_row(
        "select n from entity where kind = 'project' and retired_tx is null and json_extract(data, '$.path') = ?1",
        [dir.to_string_lossy()],
        |r| r.get(0),
    )
    .map(Some)
    .or_else(|e| match e {
        urdr::SqliteError::QueryReturnedNoRows => Ok(None),
        e => Err(e),
    })
}

/// The home of what is about the folder DIR: the project whose main checkout it is, else the one around it.
pub fn home_at(conn: &urdr::Connection, dir: &Path) -> Result<Home, urdr::SqliteError> {
    let found = match at(conn, dir)? {
        Some(n) => Some(n),
        None => around(conn, dir)?,
    };
    Ok(Home::found(
        found,
        format_args!("the folder {}", dir.display()),
    ))
}

/// The home of what the writer of TX makes about its own work: the project it works in.
pub fn home_of_writer(tx: &urdr::graph::Tx<'_>) -> Home {
    let meta = tx.meta();
    Home::found(meta.project, format_args!("the writer {}", meta.actor))
}

/// The entity `n` of the project ROOT is in, read only: none while it is in none (or is refused).
pub fn lookup(
    conn: &urdr::Connection,
    root: &ProjectRef,
) -> Result<Option<i64>, urdr::SqliteError> {
    let (stored, _) = table(conn)?;
    let rows: Vec<Row> = stored.iter().map(|(_, r)| r.clone()).collect();
    Ok(binding::find(&rows, &Seen::Repo(root.look.clone())).map(|i| stored[i].0))
}

/// Folders resolved to projects outside any write transaction (the hub fills it when a session starts), so
/// [`crate::scope::Caller::from_identity`] runs no git. A folder resolved but not yet registered has no `n`, and a
/// caller there has no project until [`ProjectCache::set_registered`]. Keyed by the folder exactly as given (the
/// session's `home`); bounded by the folders sessions start in, [`Self::forget`] drops one.
#[derive(Debug, Default)]
pub struct ProjectCache {
    dirs: HashMap<PathBuf, Option<(ProjectRef, Option<i64>)>>,
}

impl ProjectCache {
    /// Resolve DIR now ([`resolve`]: blocking, runs git) and keep the answer; a known `n` is kept while the
    /// resolved repository is the same one (its git dir, with a root commit in common). When git cannot answer,
    /// nothing is kept (the next look asks again) and the error is returned.
    pub fn fill(&mut self, b: &saman::Blocking, dir: &Path) -> villa::Result<Option<&ProjectRef>> {
        let resolved = resolve(b, dir)?;
        let n = match (self.dirs.get(dir), &resolved) {
            (Some(Some((old, n))), Some(new))
                if old.look.key == new.look.key && !old.look.roots.is_disjoint(&new.look.roots) =>
            {
                *n
            }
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

    /// The resolved projects not registered yet (one per git dir), for one write of [`register`]s.
    pub fn unregistered(&self) -> Vec<ProjectRef> {
        let mut out: Vec<ProjectRef> = Vec::new();
        for (p, n) in self.dirs.values().flatten() {
            if n.is_none() && !out.iter().any(|o| o.look.key == p.look.key) {
                out.push(p.clone());
            }
        }
        out.sort_by(|a, b| a.look.key.cmp(&b.look.key));
        out
    }

    /// [`register`] answered N for the repository whose git dir is KEY: every folder resolved to it gets it.
    pub fn set_registered(&mut self, key: &str, n: i64) {
        for (p, slot) in self.dirs.values_mut().flatten() {
            if p.look.key == key {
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

/// Whether a project is bound to a history.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum State {
    Bound,
    /// Not bound yet, and why.
    Provisional(Why),
}

/// A project as the door answers it.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Identity {
    /// The minted id: `p` and 12 hex. What the settings levels and the search stores are keyed by.
    pub id: String,
    /// The project entity's `n` in work.db.
    pub n: i64,
    /// The main checkout of the repository (the folder itself for one that is not): where the index reads files.
    pub root: PathBuf,
    /// The checkout the question was asked in.
    pub top: PathBuf,
    pub state: State,
    /// Why git could not answer when this was asked (its error, naming the command), else none. A place the table
    /// knows keeps its project then, but a caller that must not run on a guess (a project's hooks can be guards) refuses
    /// on this.
    pub git_error: Option<String>,
}

/// What [`Door::place`] found.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Placed {
    In(Identity),
    /// The folder matches these projects (their ids): it is in none until the user removes the one it is not.
    Ambiguous(Vec<String>),
}

/// A repository as [`Door::look_repo`] saw it, for a caller whose own transaction learns it.
pub struct Seeing(Looked);

impl Seeing {
    /// The node of the repository's project: the one the table holds, else written now in TX, so that it is written
    /// with what the caller writes or not at all. None: a folder that no git holds, or one that two projects match.
    pub fn place(&self, tx: &mut Tx<'_>) -> Result<Option<i64>, WriteError> {
        let Looked {
            observed,
            seen,
            known,
            ..
        } = &self.0;
        let (n, row) = match known {
            Some((n, row)) => (*n, row.clone()),
            None => {
                let title = observed.title();
                let main = observed.root().to_string_lossy().into_owned();
                let Ok((n, row)) = learn(tx, seen, &title, &main)? else {
                    return Ok(None);
                };
                (n, row)
            }
        };
        Ok((!matches!(state_of(&row.binding), State::Provisional(Why::NoGit))).then_some(n))
    }
}

/// [`place_seen`] with the repository's slug as its alias.
fn learn(
    tx: &mut Tx<'_>,
    seen: &Seen,
    title: &str,
    main: &str,
) -> Result<Result<(i64, Row), binding::Refused>, WriteError> {
    let placed = place_seen(tx, seen, title, main)?;
    if let Ok((n, _)) = &placed
        && matches!(seen, Seen::Repo(_))
    {
        alias(tx, title, *n)?;
    }
    Ok(placed)
}

/// A folder as git shows it and as the table holds it ([`Door::look`]).
struct Looked {
    observed: Observed,
    seen: Seen,
    /// Why git could not answer, else none.
    git_error: Option<String>,
    /// The table's row for the place, when it holds the place as it is (nothing to learn, so nothing to write).
    known: Option<(i64, Row)>,
}

/// A project with what the table holds of it.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Info {
    pub id: String,
    /// The name the user registered it under (the runners' registry), if any.
    pub name: Option<String>,
    pub state: State,
    pub origins: Vec<String>,
    pub roots: Vec<String>,
    pub checkouts: Vec<String>,
}

fn state_of(b: &Binding) -> State {
    match b {
        Binding::Bound { .. } => State::Bound,
        Binding::Provisional { why, .. } => State::Provisional(*why),
    }
}

fn coord(e: crate::store::CoordError) -> villa::Error {
    villa::Error::unavailable(format!("the project table: {e}"))
}

/// The door to the project table: hattr, muninn and leidangr ask here which project a folder is in, and nothing else
/// writes it. Cheap to clone.
#[derive(Clone)]
pub struct Door {
    db: CoordDb,
    /// The git [`Door::place`] reads with, in a test: none is the trusted git ([`git`]).
    #[cfg(feature = "test-hooks")]
    git: Option<TestGit>,
}

/// A git a test supplies: the answer for git ARGS in DIR, as [`git`] gives it. It runs where the door reads git, with
/// that thread's token.
#[cfg(feature = "test-hooks")]
pub type TestGit =
    std::sync::Arc<dyn Fn(&saman::Blocking, &Path, &[&str]) -> GitAnswer + Send + Sync>;

impl Door {
    pub fn new(db: CoordDb) -> Door {
        Door {
            db,
            #[cfg(feature = "test-hooks")]
            git: None,
        }
    }

    /// The same door reading git through GIT: a test's git that answers, or does not, when the test says (a real git
    /// under load takes the 3 s bound of [`git`], which a row about what the door does with a silent git cannot wait on).
    #[cfg(feature = "test-hooks")]
    pub fn with_git(mut self, git: TestGit) -> Door {
        self.git = Some(git);
        self
    }

    /// [`observe`] DIR with this door's git.
    fn observe_here(&self, b: &saman::Blocking, dir: &Path) -> villa::Result<Observed> {
        #[cfg(feature = "test-hooks")]
        if let Some(g) = &self.git {
            return observe_by(b, dir, |d, a| g(b, d, a));
        }
        observe(b, dir)
    }

    /// A door to a project table of its own, in DIR (`work.db`, made whole when first used): what a test opens its
    /// project with. The same DIR is the same table, so a project keeps its id across a reopen.
    pub fn in_dir(b: &saman::Blocking, dir: &Path) -> Door {
        Door::new(CoordDb::spawn(b, dir.join(crate::schema::FILE)))
    }

    /// The project DIR is in: git is read on a blocking thread, then the table is read, and written only when DIR
    /// taught it something (a new project, a root that appeared, a place seen first). A git that cannot answer leaves a
    /// provisional project keyed by DIR, with its reason. Refused when DIR matches two projects (both named).
    pub async fn identify(&self, dir: &Path) -> villa::Result<Identity> {
        match self.place(dir).await? {
            Placed::In(who) => Ok(who),
            Placed::Ambiguous(ids) => Err(villa::Error::conflict(
                binding::Refused::Ambiguous(ids).to_string(),
            )),
        }
    }

    /// [`identify`](Self::identify), with a folder that matches two projects answered as a value (their ids).
    pub async fn place(&self, dir: &Path) -> villa::Result<Placed> {
        let looked = self.look(dir).await?;
        self.settle(looked).await
    }

    /// The project DIR is in, for a caller that has a use for a project only where there is a repository (an outside
    /// agent's attach): as [`identify`](Self::identify), except that a folder that is no repository and that the table
    /// does not hold yet is answered `None` and nothing is written (the attach waited for a commit it never used). A
    /// folder the table holds, and a repository, are answered as `identify` does.
    pub async fn identify_repo(&self, dir: &Path) -> villa::Result<Option<Identity>> {
        let looked = self.look(dir).await?;
        if looked.known.is_none() && matches!(looked.seen, Seen::Folder { .. }) {
            return Ok(None);
        }
        match self.settle(looked).await? {
            Placed::In(who) => Ok(Some(who)),
            Placed::Ambiguous(ids) => Err(villa::Error::conflict(
                binding::Refused::Ambiguous(ids).to_string(),
            )),
        }
    }

    /// DIR's repository, read and not written ([`Seeing::place`] writes it in the caller's transaction); none for a
    /// folder that no git repo holds and the table does not know. An error when git could not answer.
    pub async fn look_repo(&self, dir: &Path) -> villa::Result<Option<Seeing>> {
        let looked = self.look(dir).await?;
        if looked.known.is_none() && matches!(looked.seen, Seen::Folder { .. }) {
            return Ok(None);
        }
        if let Some(why) = &looked.git_error {
            return Err(villa::Error::unavailable(format!(
                "the project of {}: {why}",
                dir.display()
            )));
        }
        Ok(Some(Seeing(looked)))
    }

    /// DIR as git shows it and as the table holds it (a read: nothing is written).
    async fn look(&self, dir: &Path) -> villa::Result<Looked> {
        let at = dir.to_path_buf();
        let door = self.clone();
        let observed = saman::blocking::GIT
            .run("project-observe", move |b| {
                door.observe_here(b, &at).map_err(|e| {
                    // the folder as git could not read it: its real path, so a known place still matches
                    (e, eitri::fs::canonicalize(b, &at).unwrap_or(at))
                })
            })
            .await
            .map_err(|e| {
                villa::Error::internal(format!("the project of {}: {e}", dir.display()))
            })?;
        // a git that could not answer is `Unavailable` (known places keep their project), not a plain folder
        let (observed, seen, git_error) = match observed {
            Ok(o) => {
                let seen = o.seen();
                (o, seen, None)
            }
            Err((e, path)) => {
                tracing::warn!("the project of {}: {e}", dir.display());
                let seen = Seen::Unavailable {
                    path: path.to_string_lossy().into_owned(),
                };
                (Observed::Folder(path), seen, Some(e.to_string()))
            }
        };
        let probe = seen.clone();
        let read = self
            .db
            .read(move |tx| {
                let (stored, _) = table(tx)?;
                let rows: Vec<Row> = stored.iter().map(|(_, r)| r.clone()).collect();
                let mut copy = rows.clone();
                let settled = binding::apply(&mut copy, &probe, &mut || "-".to_owned());
                Ok(match settled {
                    // known, and nothing to learn: no write
                    Ok(i) if copy == rows => Some((stored[i].0, rows[i].clone())),
                    _ => None,
                })
            })
            .await
            .map_err(coord)?;
        Ok(Looked {
            observed,
            seen,
            git_error,
            known: read,
        })
    }

    /// What [`look`](Self::look) found, placed: a place the table holds as it is answers from the table; else the one
    /// write that teaches it the place.
    async fn settle(&self, looked: Looked) -> villa::Result<Placed> {
        let Looked {
            observed,
            seen,
            git_error,
            known,
        } = looked;
        let identity = |n: i64, row: &Row| Identity {
            id: row.id.clone(),
            n,
            root: observed.root(),
            top: observed.top(),
            state: state_of(&row.binding),
            git_error: git_error.clone(),
        };
        if let Some((n, row)) = known {
            return Ok(Placed::In(identity(n, &row)));
        }
        let title = observed.title();
        let main = observed.root().to_string_lossy().into_owned();
        let placed = self
            .db
            .write(
                TxMeta::new("hub", Class::System, "project:identify"),
                move |tx| Ok(learn(tx, &seen, &title, &main)?.map_err(|_| ())),
            )
            .await
            .map_err(coord)?;
        match placed {
            Ok((n, row)) => Ok(Placed::In(identity(n, &row))),
            // nothing was written: the ids are read again, outside the write
            Err(()) => {
                let probe = observed.seen();
                let ids = self
                    .db
                    .read(move |tx| {
                        let (stored, _) = table(tx)?;
                        let mut rows: Vec<Row> = stored.into_iter().map(|(_, r)| r).collect();
                        Ok(
                            match binding::apply(&mut rows, &probe, &mut || "-".to_owned()) {
                                Err(binding::Refused::Ambiguous(ids)) => ids,
                                Ok(_) => Vec::new(),
                            },
                        )
                    })
                    .await
                    .map_err(coord)?;
                Ok(Placed::Ambiguous(ids))
            }
        }
    }

    /// [`identify`](Self::identify) for a caller that is not async (a blocking thread, which the [`saman::Blocking`]
    /// token shows): on a thread and a runtime of its own (`saman::apart`), so under any caller.
    pub fn identify_blocking(&self, b: &saman::Blocking, dir: &Path) -> villa::Result<Identity> {
        saman::apart(b, "project-identify", self.identify(dir))?
    }

    /// The id of the project the table already holds for DIR: the one with a checkout that is DIR or a folder above it
    /// (the deepest). A read of the table alone: no git runs and nothing is written, so it may be asked from inside a
    /// write. None while DIR is in no known project.
    pub async fn holding(&self, dir: &Path) -> villa::Result<Option<String>> {
        let dir = dir.to_string_lossy().into_owned();
        self.db
            .read(move |tx| {
                let (stored, _) = table(tx)?;
                let held = stored
                    .iter()
                    .flat_map(|(_, r)| r.checkouts.iter().map(move |c| (c, &r.id)))
                    .filter(|(c, _)| {
                        let c = c.trim_end_matches('/');
                        dir == c
                            || dir
                                .strip_prefix(c)
                                .is_some_and(|rest| rest.starts_with('/'))
                    })
                    .max_by_key(|(c, _)| c.len())
                    .map(|(_, id)| id.clone());
                Ok(held)
            })
            .await
            .map_err(coord)
    }

    /// The project DIR is in when the table already has it: git is read, the table is read and nothing is written (a
    /// reader of settings never makes a project). None while DIR is in no known project, or matches two.
    pub async fn known(&self, dir: &Path) -> villa::Result<Option<Identity>> {
        let at = dir.to_path_buf();
        let observed = saman::blocking::GIT
            .run("project-observe", move |b| observe(b, &at))
            .await
            .map_err(|e| {
                villa::Error::internal(format!("the project of {}: {e}", dir.display()))
            })??;
        let seen = observed.seen();
        let found = self
            .db
            .read(move |tx| {
                let (stored, _) = table(tx)?;
                let rows: Vec<Row> = stored.iter().map(|(_, r)| r.clone()).collect();
                Ok(binding::find(&rows, &seen).map(|i| (stored[i].0, rows[i].clone())))
            })
            .await
            .map_err(coord)?;
        Ok(found.map(|(n, row)| Identity {
            id: row.id.clone(),
            n,
            root: observed.root(),
            top: observed.top(),
            state: state_of(&row.binding),
            git_error: None,
        }))
    }

    /// [`known`](Self::known) for a caller that is not async (the [`saman::Blocking`] token): on a thread and a runtime
    /// of its own (`saman::apart`), so under any caller.
    pub fn known_blocking(
        &self,
        b: &saman::Blocking,
        dir: &Path,
    ) -> villa::Result<Option<Identity>> {
        saman::apart(b, "project-known", self.known(dir))?
    }

    /// [`holding`](Self::holding) for a caller that is not async (the [`saman::Blocking`] token): on a thread and a
    /// runtime of its own (`saman::apart`), so under any caller.
    pub fn holding_blocking(
        &self,
        b: &saman::Blocking,
        dir: &Path,
    ) -> villa::Result<Option<String>> {
        saman::apart(b, "project-holding", self.holding(dir))?
    }

    /// The id of the project that the table holds with DIR itself among its checkouts: what [`identify`](Self::identify)
    /// answered for it before. A read of the table alone, no git. For a caller that is not async (the
    /// [`saman::Blocking`] token); DIR is a real path.
    pub fn checkout_blocking(
        &self,
        b: &saman::Blocking,
        dir: &Path,
    ) -> villa::Result<Option<String>> {
        let dir = dir.to_string_lossy().into_owned();
        saman::apart(b, "project-checkout", async move {
            self.db
                .read(move |tx| {
                    let (stored, _) = table(tx)?;
                    let held = stored.iter().find(|(_, r)| r.checkouts.contains(&dir));
                    Ok(held.map(|(_, r)| r.id.clone()))
                })
                .await
                .map_err(coord)
        })?
    }

    /// Every live project with what is known of it.
    pub async fn projects(&self) -> villa::Result<Vec<Info>> {
        self.db
            .read(|tx| {
                let mut stmt = tx.prepare(
                    "select id, data from entity where kind = 'project' and retired_tx is null order by n",
                )?;
                let all = stmt
                    .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(all
                    .into_iter()
                    .filter_map(|(id, data)| {
                        let data: Value = serde_json::from_str(&data).ok()?;
                        let row = Row::from_data(id.strip_prefix("project:")?, &data)?;
                        let (origins, roots) = match &row.binding {
                            Binding::Bound { roots, origins } => (
                                origins.iter().cloned().collect(),
                                roots.iter().cloned().collect(),
                            ),
                            Binding::Provisional { .. } => (Vec::new(), Vec::new()),
                        };
                        Some(Info {
                            id: row.id.clone(),
                            name: data
                                .get("registered")
                                .and_then(Value::as_str)
                                .map(str::to_owned),
                            state: state_of(&row.binding),
                            origins,
                            roots,
                            checkouts: row.checkouts.iter().cloned().collect(),
                        })
                    })
                    .collect())
            })
            .await
            .map_err(coord)
    }

    /// The project ID registered under NAME (the runners' registry; the name is what a pack's `:project` says). Refused:
    /// a name another project holds. The table is the registry's one store.
    pub async fn register_name(&self, id: &str, name: &str) -> villa::Result<()> {
        let (id, name) = (id.to_owned(), name.to_owned());
        self.db
            .write(
                TxMeta::new("hub", Class::System, "project:register"),
                move |tx| {
                    let taken: Option<String> = tx
                        .sql()
                        .query_row(
                            "select id from entity where kind = 'project' and retired_tx is null \
                             and json_extract(data, '$.registered') = ?1 and id != ?2",
                            [&name, &format!("project:{id}")],
                            |r| r.get(0),
                        )
                        .map(Some)
                        .or_else(|e| match e {
                            urdr::SqliteError::QueryReturnedNoRows => Ok(None),
                            e => Err(e),
                        })?;
                    if let Some(other) = taken {
                        return Err(crate::store::CoordError::Refused(format!(
                            "the name {name:?} is project {}'s",
                            other.strip_prefix("project:").unwrap_or(&other)
                        )));
                    }
                    let ent = entity::by_id(tx.sql(), &format!("project:{id}"))
                        .map_err(WriteError::from)?
                        .filter(|e| e.retired_tx.is_none())
                        .ok_or_else(|| {
                            crate::store::CoordError::Refused(format!("no project {id}"))
                        })?;
                    entity::update(
                        tx,
                        ent.n,
                        None,
                        Changes {
                            data_patch: Some(json!({ "registered": name })),
                            ..Changes::default()
                        },
                    )?;
                    Ok(())
                },
            )
            .await
            .map_err(|e| match e {
                crate::store::CoordError::Refused(text)
                | crate::store::CoordError::Missing(text)
                | crate::store::CoordError::Conflict(text) => villa::Error::conflict(text),
                other => coord(other),
            })
    }

    /// The project ID is no longer registered (the project, its id and its places stay: only the name goes).
    pub async fn forget_name(&self, id: &str) -> villa::Result<()> {
        let id = id.to_owned();
        self.db
            .write(
                TxMeta::new("hub", Class::System, "project:unregister"),
                move |tx| {
                    let ent = entity::by_id(tx.sql(), &format!("project:{id}"))
                        .map_err(WriteError::from)?
                        .filter(|e| e.retired_tx.is_none())
                        .filter(|e| e.data.get("registered").and_then(Value::as_str).is_some())
                        .ok_or_else(|| {
                            crate::store::CoordError::Refused(format!("no project {id}"))
                        })?;
                    entity::update(
                        tx,
                        ent.n,
                        None,
                        Changes {
                            data_patch: Some(json!({ "registered": null })),
                            ..Changes::default()
                        },
                    )?;
                    Ok(())
                },
            )
            .await
            .map_err(|e| match e {
                crate::store::CoordError::Refused(text)
                | crate::store::CoordError::Missing(text)
                | crate::store::CoordError::Conflict(text) => villa::Error::not_found(text),
                other => coord(other),
            })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::scope::testkit;
    use urdr::graph::{Class, TxMeta};

    /// A git command for the fixtures: no global or system config, fixed names, dates from DATE (unix seconds).
    fn sh(b: &saman::Blocking, dir: &Path, args: &[&str], date: Option<i64>) {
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
            b,
            draugr::Spec {
                program: draugr::git::git_program(b).expect("a trusted git").path,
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
    pub(crate) fn repo(b: &saman::Blocking, base: &Path, name: &str, date: Option<i64>) -> PathBuf {
        let dir = base.join(name);
        eitri::fs::create_dir_all(b, &dir).unwrap();
        sh(b, &dir, &["init", "-q"], None);
        eitri::fs::write(b, dir.join("f"), name).unwrap();
        if let Some(d) = date {
            sh(
                b,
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

    fn repo_of_ref(b: &saman::Blocking, dir: &Path) -> ProjectRef {
        resolve(b, dir).unwrap().expect("a repository")
    }

    #[test]
    fn a_folder_inside_a_registered_project_is_that_projects() {
        let (_d, _p, mut conn) = testkit::db();
        let org = ProjectRef::fixture("/w/org", "org", &["a"]);
        let n = testkit::write(&mut conn, hub(), |tx| register(tx, &org)).unwrap();
        for dir in ["/w/org", "/w/org/docs/plans"] {
            let home = home_at(&conn, Path::new(dir)).unwrap();
            assert_eq!(home.project_n(), Some(n), "{dir}");
        }
        assert_eq!(
            home_at(&conn, Path::new("/w/other")).unwrap().project_n(),
            None
        );
        // a project's own entity is its own
        assert_eq!(entity::by_n(&conn, n).unwrap().unwrap().project, Some(n));
    }

    #[test]
    fn a_moved_checkout_keeps_its_project_and_its_slug_becomes_an_alias() {
        saman::entry(|b| {
            let base = tempfile::tempdir().unwrap();
            let alpha = repo(b, base.path(), "alpha", Some(1_600_000_000));
            let before = repo_of_ref(b, &alpha);
            assert_eq!(before.slug, "alpha");
            let beta = base.path().join("beta");
            eitri::rename_dir(b, &alpha, &beta).unwrap();
            let after = repo_of_ref(b, &beta);
            assert_eq!(after.slug, "beta");
            assert_eq!(after.look.roots, before.look.roots);

            let (_d, _p, mut conn) = testkit::db();
            let n1 = testkit::write(&mut conn, hub(), |tx| register(tx, &before)).unwrap();
            let n2 = testkit::write(&mut conn, hub(), |tx| register(tx, &after)).unwrap();
            assert_eq!(n1, n2, "the same project at its new place");
            assert_eq!(
                aliases(&conn),
                [("alpha".to_string(), n1), ("beta".to_string(), n1)]
            );
            let e = entity::by_n(&conn, n1).unwrap().unwrap();
            assert!(
                e.id.starts_with("project:p") && e.id.len() == "project:p".len() + 12,
                "{}",
                e.id
            );
            assert_eq!(e.project, Some(n1));
        })
        .unwrap();
    }

    #[test]
    fn two_clones_share_a_project_and_a_fork_with_another_origin_is_another() {
        saman::entry(|b2| {
            let base = tempfile::tempdir().unwrap();
            let one = repo(b2, base.path(), "one", Some(1_600_000_000));
            sh(
                b2,
                &one,
                &[
                    "remote",
                    "add",
                    "origin",
                    "https://example.invalid/team/app.git",
                ],
                None,
            );
            let two = base.path().join("two");
            sh(
                b2,
                base.path(),
                &["clone", "-q", one.to_str().unwrap(), "two"],
                None,
            );
            sh(
                b2,
                &two,
                &[
                    "remote",
                    "set-url",
                    "origin",
                    "git@Example.invalid:team/app",
                ],
                None,
            );
            let fork = base.path().join("fork");
            sh(
                b2,
                base.path(),
                &["clone", "-q", one.to_str().unwrap(), "fork"],
                None,
            );
            sh(
                b2,
                &fork,
                &[
                    "remote",
                    "set-url",
                    "origin",
                    "https://example.invalid/me/app.git",
                ],
                None,
            );
            let (a, b, f) = (
                repo_of_ref(b2, &one),
                repo_of_ref(b2, &two),
                repo_of_ref(b2, &fork),
            );
            assert_eq!(
                a.look.origin, b.look.origin,
                "the same origin spelled two ways"
            );
            let (_d, _p, mut conn) = testkit::db();
            let na = testkit::write(&mut conn, hub(), |tx| register(tx, &a)).unwrap();
            let nb = testkit::write(&mut conn, hub(), |tx| register(tx, &b)).unwrap();
            let nf = testkit::write(&mut conn, hub(), |tx| register(tx, &f)).unwrap();
            assert_eq!(na, nb, "two clones share one project");
            assert_ne!(na, nf, "a fork with another origin is another project");
        })
        .unwrap();
    }

    #[test]
    fn a_worktree_shares_its_repositorys_project_and_a_folder_inside_it() {
        saman::entry(|b2| {
            let base = tempfile::tempdir().unwrap();
            let main = repo(b2, base.path(), "main-repo", Some(1_600_000_000));
            sh(
                b2,
                &main,
                &["worktree", "add", "-q", "-b", "side", "../side-wt"],
                None,
            );
            let wt = base.path().join("side-wt");
            let a = repo_of_ref(b2, &main);
            let b = repo_of_ref(b2, &wt);
            assert_eq!(a.look.key, b.look.key);
            assert_eq!(a.look.roots, b.look.roots);
            assert_eq!(b.slug, "main-repo");
            eitri::fs::create_dir(b2, wt.join("sub")).unwrap();
            assert_eq!(repo_of_ref(b2, &wt.join("sub")).look.key, a.look.key);
            let (_d, _p, mut conn) = testkit::db();
            let na = testkit::write(&mut conn, hub(), |tx| register(tx, &a)).unwrap();
            let nb = testkit::write(&mut conn, hub(), |tx| register(tx, &b)).unwrap();
            assert_eq!(na, nb);
        })
        .unwrap();
    }

    #[test]
    fn an_orphan_branch_switch_keeps_the_id_and_learns_the_root() {
        saman::entry(|b| {
            let base = tempfile::tempdir().unwrap();
            let dir = repo(b, base.path(), "many", Some(1_700_000_000));
            let first = repo_of_ref(b, &dir);
            let (_d, _p, mut conn) = testkit::db();
            let n = testkit::write(&mut conn, hub(), |tx| register(tx, &first)).unwrap();
            // An unrelated history with an earlier root, merged in.
            sh(b, &dir, &["checkout", "-q", "--orphan", "old"], None);
            sh(
                b,
                &dir,
                &["commit", "-q", "--allow-empty", "-m", "old"],
                Some(1_500_000_000),
            );
            // on the orphan branch HEAD is another history, and the roots are those of the heads: both
            let on_orphan = repo_of_ref(b, &dir);
            assert_eq!(on_orphan.look.roots.len(), 2);
            assert_eq!(
                testkit::write(&mut conn, hub(), |tx| register(tx, &on_orphan)).unwrap(),
                n,
                "the id does not change on a branch switch"
            );
            sh(b, &dir, &["checkout", "-q", "main"], None);
            let back = repo_of_ref(b, &dir);
            assert_eq!(
                testkit::write(&mut conn, hub(), |tx| register(tx, &back)).unwrap(),
                n
            );
            let e = entity::by_n(&conn, n).unwrap().unwrap();
            let row = Row::from_data(e.id.strip_prefix("project:").unwrap(), &e.data).unwrap();
            let Binding::Bound { roots, .. } = row.binding else {
                panic!("bound")
            };
            assert_eq!(roots.len(), 2, "the root set grew, the id did not change");
        })
        .unwrap();
    }

    #[test]
    fn a_shallow_clone_is_provisional_with_its_reason() {
        saman::entry(|b| {
            let base = tempfile::tempdir().unwrap();
            let dir = repo(b, base.path(), "deep", Some(1_600_000_000));
            sh(
                b,
                &dir,
                &["commit", "-q", "--allow-empty", "-m", "second"],
                Some(1_600_000_100),
            );
            let shallow = base.path().join("shallow");
            sh(
                b,
                base.path(),
                &[
                    "clone",
                    "-q",
                    "--depth",
                    "1",
                    &format!("file://{}", dir.display()),
                    "shallow",
                ],
                None,
            );
            let s = repo_of_ref(b, &shallow);
            assert!(s.look.shallow);
            let (_d, _p, mut conn) = testkit::db();
            let full =
                testkit::write(&mut conn, hub(), |tx| register(tx, &repo_of_ref(b, &dir))).unwrap();
            let ns = testkit::write(&mut conn, hub(), |tx| register(tx, &s)).unwrap();
            assert_ne!(ns, full, "a graft point is never matched to a project");
            let e = entity::by_n(&conn, ns).unwrap().unwrap();
            let row = Row::from_data(e.id.strip_prefix("project:").unwrap(), &e.data).unwrap();
            assert!(matches!(
                row.binding,
                Binding::Provisional {
                    why: Why::Shallow,
                    ..
                }
            ));
        })
        .unwrap();
    }

    #[test]
    fn no_commits_is_provisional_and_binds_in_place_at_the_first() {
        saman::entry(|b| {
            let base = tempfile::tempdir().unwrap();
            let dir = repo(b, base.path(), "fresh", None);
            let x = repo_of_ref(b, &dir);
            assert!(x.look.roots.is_empty());
            let (_d, _p, mut conn) = testkit::db();
            let nx = testkit::write(&mut conn, hub(), |tx| register(tx, &x)).unwrap();
            let id = entity::by_n(&conn, nx).unwrap().unwrap().id;
            sh(
                b,
                &dir,
                &["commit", "-q", "--allow-empty", "-m", "first"],
                Some(1_600_000_000),
            );
            let real = repo_of_ref(b, &dir);
            let n = testkit::write(&mut conn, hub(), |tx| register(tx, &real)).unwrap();
            assert_eq!(n, nx, "its first commit binds it in place");
            let e = entity::by_n(&conn, n).unwrap().unwrap();
            assert_eq!(e.id, id, "the id is kept");
            let row = Row::from_data(e.id.strip_prefix("project:").unwrap(), &e.data).unwrap();
            assert!(matches!(row.binding, Binding::Bound { .. }));
            assert_eq!(aliases(&conn), [("fresh".to_string(), n)]);
        })
        .unwrap();
    }

    /// A git that does not answer in time is no answer about the project: `resolve` says git failed, naming it, and
    /// never reads it as "no project" (whose callers then use the global settings).
    #[test]
    fn a_git_that_hangs_is_an_error_not_no_project() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let dir = repo(b, d.path(), "r", Some(1_000_000_000));
            let slow = d.path().join("slow-git");
            hlaup::write(b, &slow, "#!/bin/sh\nsleep 5\n").unwrap();
            // the error names the 300 ms bound it gave up at: the first call, not the sleep's 5 s
            let r = resolve_by(b, &dir, |d, a| {
                git_at(b, &slow, d, a, Duration::from_millis(300))
            });
            let e = r
                .expect_err("a git that does not answer is an error")
                .to_string();
            assert!(
                e.contains("git rev-parse --show-toplevel")
                    && e.contains("no answer within 300 ms"),
                "{e}"
            );
            // a git that answers "no" is a folder that is not a repository: no project here, a path-keyed one for the door
            let no = d.path().join("no-git");
            hlaup::write(b, &no, "#!/bin/sh\nexit 128\n").unwrap();
            assert!(
                resolve_by(b, &dir, |d, a| git_at(b, &no, d, a, Duration::from_secs(5)))
                    .unwrap()
                    .is_none()
            );
            assert!(matches!(
                observe_by(b, &dir, |d, a| git_at(b, &no, d, a, Duration::from_secs(5))).unwrap(),
                Observed::Folder(_)
            ));
        })
        .unwrap();
    }

    #[test]
    fn outside_a_repo_is_none() {
        saman::entry(|b| {
            let base = tempfile::tempdir().unwrap();
            // Unless the temp folder itself lies in a repository (then there is nothing to show here).
            if git(b, base.path(), &["rev-parse", "--show-toplevel"]).is_ok_and(|a| a.is_none()) {
                assert!(resolve(b, base.path()).unwrap().is_none());
            }
            assert!(resolve(b, &base.path().join("missing")).unwrap().is_none());
            let mut cache = ProjectCache::default();
            assert!(
                cache
                    .fill(b, &base.path().join("missing"))
                    .unwrap()
                    .is_none()
            );
            assert_eq!(cache.project_n(&base.path().join("missing")), None);
        })
        .unwrap();
    }

    #[test]
    fn the_cache_hands_out_registered_projects_only() {
        saman::entry(|b| {
            let base = tempfile::tempdir().unwrap();
            let dir = repo(b, base.path(), "cached", Some(1_600_000_000));
            let mut cache = ProjectCache::default();
            let p = cache.fill(b, &dir).unwrap().cloned().unwrap();
            assert_eq!(cache.project_n(&dir), None);
            assert_eq!(cache.unregistered(), std::slice::from_ref(&p));
            cache.set_registered(&p.look.key, 7);
            assert_eq!(cache.project_n(&dir), Some(7));
            assert!(cache.unregistered().is_empty());
            cache.fill(b, &dir).unwrap();
            assert_eq!(
                cache.project_n(&dir),
                Some(7),
                "the same repository keeps its n"
            );
            cache.forget(&dir);
            assert_eq!(cache.get(&dir), None);
        })
        .unwrap();
    }

    #[test]
    fn origins_are_compared_as_places_not_spellings() {
        let a = normalise_origin("https://User@Example.COM/team/app.git");
        assert_eq!(a, "example.com/team/app");
        assert_eq!(normalise_origin("git@example.com:team/app"), a);
        assert_eq!(normalise_origin("ssh://git@example.com/team/app/"), a);
        assert_ne!(normalise_origin("https://example.com/me/app.git"), a);
    }

    /// The door's blocking forms answer under a caller that is inside a `block_on` (a token step of a blocking class's
    /// work or of a test body), where a runtime of their own on the caller's thread would panic.
    #[test]
    fn the_doors_blocking_forms_answer_under_a_block_on() {
        saman::entry(|b| {
            let base = tempfile::tempdir().unwrap();
            let dir = repo(b, base.path(), "alpha", Some(1_600_000_000));
            let door = Door::new(CoordDb::spawn(b, base.path().join("work.db")));
            saman::Executor::new(2).unwrap().block_on(async {
                let id = door.identify_blocking(b, &dir).unwrap().id;
                assert_eq!(
                    door.known_blocking(b, &dir).unwrap().map(|i| i.id),
                    Some(id)
                );
                assert!(door.holding_blocking(b, &dir).unwrap().is_some());
            });
        })
        .unwrap();
    }

    /// The door end to end on a store: a folder is identified once and found again, a moved clone keeps its id, a plain
    /// folder is keyed by its path, a restart (a new door on the same file) reads the same ids, and a name is the
    /// project's alone.
    #[test]
    fn the_door_identifies_by_history_and_remembers_across_a_restart() {
        saman::block_on_current(async {
            let base = tempfile::tempdir().unwrap();
            let work = base.path().join("work.db");
            // the fixture's git and the store's opening block: on a blocking thread
            let spawn = |work: PathBuf| async move {
                saman::spawn_blocking("test-coord", move |b| CoordDb::spawn(b, &work))
                    .await
                    .unwrap()
            };
            let at = base.path().to_path_buf();
            let dir = saman::spawn_blocking("test-repo", move |b| {
                repo(b, &at, "alpha", Some(1_600_000_000))
            })
            .await
            .unwrap();
            let plain = base.path().join("plain");
            eitri::fs::create_dir_async(&plain).await.unwrap();
            let (a_id, plain_id) = {
                let db = spawn(work.clone()).await;
                let door = Door::new(db.clone());
                let a = door.identify(&dir).await.unwrap();
                assert_eq!(a.state, State::Bound);
                assert!(a.id.starts_with('p') && a.id.len() == 13, "{}", a.id);
                assert_eq!(door.identify(&dir).await.unwrap().id, a.id);
                let moved = base.path().join("moved");
                eitri::rename_dir_async(&dir, &moved).await.unwrap();
                assert_eq!(
                    door.identify(&moved).await.unwrap().id,
                    a.id,
                    "a moved checkout keeps its project"
                );
                eitri::rename_dir_async(&moved, &dir).await.unwrap();
                let p = door.identify(&plain).await.unwrap();
                assert_eq!(p.state, State::Provisional(Why::NoGit));
                assert_ne!(p.id, a.id);
                assert_eq!(door.identify(&plain).await.unwrap().id, p.id);
                door.register_name(&a.id, "alpha").await.unwrap();
                assert!(
                    door.register_name(&p.id, "alpha").await.is_err(),
                    "a name is one project's"
                );
                // the restart: the first store ends, joined, so its lease is free for the next one
                saman::spawn_blocking("test-coord-end", move |b| db.end(b))
                    .await
                    .unwrap();
                (a.id, p.id)
            };
            let door = Door::new(spawn(work.clone()).await);
            assert_eq!(door.identify(&dir).await.unwrap().id, a_id);
            assert_eq!(door.identify(&plain).await.unwrap().id, plain_id);
            let all = door.projects().await.unwrap();
            assert_eq!(all.len(), 2);
            assert_eq!(
                all.iter().find(|i| i.id == a_id).unwrap().name.as_deref(),
                Some("alpha")
            );
            door.forget_name(&a_id).await.unwrap();
            assert!(
                door.projects()
                    .await
                    .unwrap()
                    .iter()
                    .all(|i| i.name.is_none())
            );
        });
    }
}
