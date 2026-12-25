//! The project registry (docs/guide/runners.md, "Projects"): the projects the user registered with the hub, and which
//! clone on this machine belongs to which. Not [`super::registry`], which holds the runners.
//!
//! The definition of a project, its id and its store are norn's ([`norn::project`]): a project's id is minted, never a
//! folder name or a pack's `:project`, and a checkout (a clone, a linked worktree, a moved folder) maps to the project
//! its root commits and its origin say. This module keeps no definition and no table of its own: **registering** is
//! giving a project of that table a name (what the pack's `:project` must say), and a job's project is the one
//! [`Projects::resolve`] finds for its tree, when it is registered.
//!
//! - A fork with another origin is another project. Two matches are refused as ambiguous, a shallow clone (its graft
//!   point looks like a root) with its fix, `git fetch --unshallow`.
//! - Git runs through norn's hardened git and only reads.

use std::path::Path;
use std::sync::Arc;

use forseti::ProjectId;
use hattr::host::Boxed;
use norn::project::{Door, Identity, Info, Placed, State, Why};
use serde::{Deserialize, Serialize};

/// A registered project.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    pub id: ProjectId,
    /// The display name (unique): what the pack's `:project` must say.
    pub name: String,
    /// The origin URL, normalised; empty when the repo has no origin.
    pub origin: String,
    /// Every root commit, sorted.
    pub roots: Vec<String>,
}

impl Project {
    fn of(i: Info) -> Option<Project> {
        Some(Project {
            id: ProjectId(i.id),
            name: i.name?,
            origin: i.origins.first().cloned().unwrap_or_default(),
            roots: i.roots,
        })
    }
}

/// What a tree resolves to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Resolved {
    Known(ProjectId),
    NotRegistered,
    Shallow,
    Ambiguous(Vec<ProjectId>),
    /// Git did not answer in time for the tree (the words say which call): the tree may well be in a registered project, so
    /// this is never "not registered". A start is refused with it, and asking again resolves.
    GitUnanswered(String),
}

impl Resolved {
    /// The job's project id (empty unless known) and, when it is not known, why: the words a job that may not leave
    /// this machine for it shows ([`forseti::WaitReason::NotRegistered`]).
    pub fn for_job(
        &self,
        tree: &Path,
        names: &dyn Fn(&ProjectId) -> String,
    ) -> (ProjectId, Option<String>) {
        match self {
            Resolved::Known(id) => (id.clone(), None),
            Resolved::NotRegistered => (
                ProjectId::default(),
                Some(format!(
                    "its tree is in no registered project: `ratatoskr jobs project add {}` registers it",
                    tree.display()
                )),
            ),
            Resolved::Shallow => (
                ProjectId::default(),
                Some(
                    "its clone is shallow (a graft point looks like a root): `git fetch --unshallow` there, and it maps"
                        .into(),
                ),
            ),
            Resolved::GitUnanswered(why) => (
                ProjectId::default(),
                Some(format!(
                    "git did not answer for its tree ({why}): ask again when the machine is less busy"
                )),
            ),
            Resolved::Ambiguous(ids) => (
                ProjectId::default(),
                Some(format!(
                    "its clone matches the projects {}: remove the one it is not",
                    ids.iter().map(names).collect::<Vec<_>>().join(" and ")
                )),
            ),
        }
    }
}

/// The project table as the registry uses it: norn's [`Door`] in the process that holds `work.db`, else a call to that
/// process.
pub trait ProjectTable: Send + Sync {
    /// [`Door::projects`].
    fn projects(&self) -> Boxed<'_, villa::Result<Vec<Info>>>;
    /// [`Door::identify`].
    fn identify<'a>(&'a self, dir: &'a Path) -> Boxed<'a, villa::Result<Identity>>;
    /// [`Door::register_name`].
    fn register_name<'a>(&'a self, id: &'a str, name: &'a str) -> Boxed<'a, villa::Result<()>>;
    /// [`Door::forget_name`].
    fn forget_name<'a>(&'a self, id: &'a str) -> Boxed<'a, villa::Result<()>>;
    /// [`Door::place`].
    fn place<'a>(&'a self, worktree: &'a Path) -> Boxed<'a, villa::Result<Placed>>;
}

impl ProjectTable for Door {
    fn projects(&self) -> Boxed<'_, villa::Result<Vec<Info>>> {
        Box::pin(Door::projects(self))
    }

    fn identify<'a>(&'a self, dir: &'a Path) -> Boxed<'a, villa::Result<Identity>> {
        Box::pin(Door::identify(self, dir))
    }

    fn register_name<'a>(&'a self, id: &'a str, name: &'a str) -> Boxed<'a, villa::Result<()>> {
        Box::pin(Door::register_name(self, id, name))
    }

    fn forget_name<'a>(&'a self, id: &'a str) -> Boxed<'a, villa::Result<()>> {
        Box::pin(Door::forget_name(self, id))
    }

    fn place<'a>(&'a self, worktree: &'a Path) -> Boxed<'a, villa::Result<Placed>> {
        Box::pin(Door::place(self, worktree))
    }
}

/// The registry: norn's project table, read and named through its door. Without a door (a hub with no work.db) nothing
/// is registered and nothing can be.
#[derive(Clone, Default)]
pub struct Projects {
    door: Option<Arc<dyn ProjectTable>>,
}

impl Projects {
    pub fn new(door: Option<Arc<dyn ProjectTable>>) -> Projects {
        Projects { door }
    }

    fn door(&self) -> villa::Result<&dyn ProjectTable> {
        self.door
            .as_deref()
            .ok_or_else(|| villa::Error::unavailable("the project table (work.db) is not open"))
    }

    /// Every registered project, by id.
    pub async fn list(&self) -> Vec<Project> {
        let Ok(door) = self.door() else {
            return Vec::new();
        };
        match door.projects().await {
            Ok(all) => {
                let mut out: Vec<Project> = all.into_iter().filter_map(Project::of).collect();
                out.sort_by(|a, b| a.id.cmp(&b.id));
                out
            }
            Err(e) => {
                tracing::warn!("runners: the project table: {e}");
                Vec::new()
            }
        }
    }

    /// The folders of project ID's checkouts on this machine, as the table holds them (the first that answers git is the
    /// one a project-local setting is written under).
    pub async fn checkouts(&self, id: &ProjectId) -> Vec<std::path::PathBuf> {
        let Ok(door) = self.door() else {
            return Vec::new();
        };
        let all = door.projects().await.unwrap_or_default();
        all.into_iter()
            .find(|i| i.id == id.0)
            .map(|i| {
                i.checkouts
                    .into_iter()
                    .map(std::path::PathBuf::from)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Project ID, if registered.
    pub async fn get(&self, id: &ProjectId) -> Option<Project> {
        self.list().await.into_iter().find(|p| p.id == *id)
    }

    /// The registered project that TEXT names: its id, or its name (names are unique). The queue keys every list and job
    /// by the id, so a caller that takes the name the user knows turns it into the id here.
    pub async fn find(&self, text: &str) -> villa::Result<ProjectId> {
        let all = self.list().await;
        all.iter()
            .find(|p| p.id.0 == text)
            .or_else(|| all.iter().find(|p| p.name == text))
            .map(|p| p.id.clone())
            .ok_or_else(|| {
                villa::Error::not_found(format!(
                    "{text:?} is no registered project (a name or an id): `jobs project list` shows them, \
                     `jobs project add PATH` registers one"
                ))
            })
    }

    /// The repository REPO registered, under NAME (default: its top folder's name). Refused: not a git repository, a
    /// shallow clone, no commit, a project already registered (the same repository twice: the same origin and a shared
    /// root, checked before the name), or a name taken. REPO's clone maps to it at once.
    pub async fn add(&self, repo: &Path, name: Option<&str>) -> villa::Result<Project> {
        let door = self.door()?;
        let who = door.identify(repo).await?;
        let top = who.top.clone();
        match who.state {
            State::Bound => {}
            State::Provisional(Why::Shallow) => {
                return Err(villa::Error::refused(format!(
                    "{} is a shallow clone: its graft point would count as a root. Run `git fetch --unshallow` there, \
                     then add it again",
                    top.display()
                )));
            }
            State::Provisional(Why::NoCommit) => {
                return Err(villa::Error::invalid(format!(
                    "{} has no commit yet",
                    top.display()
                )));
            }
            State::Provisional(Why::NoGit) => {
                return Err(villa::Error::invalid(format!(
                    "{} is in no git repository",
                    top.display()
                )));
            }
            State::Provisional(Why::GitUnavailable) => {
                return Err(villa::Error::unavailable(format!(
                    "{}: git could not answer",
                    top.display()
                )));
            }
        }
        let name = match name {
            Some(n) => n.to_string(),
            None => top
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
        };
        if name.is_empty() || name.len() > 128 || name.chars().any(char::is_control) {
            return Err(villa::Error::invalid(format!(
                "a project's name is 1 to 128 characters, no control characters: {name:?}"
            )));
        }
        // the same repository first: a copy added again under its name is told it is that project, never only that the
        // name is taken (which would hide a copy with another history)
        let all = door.projects().await?;
        if let Some(p) = all.iter().find(|p| p.id == who.id)
            && let Some(registered) = &p.name
        {
            return Err(villa::Error::conflict(format!(
                "{} is project {:?} ({}) already: the same origin and a shared root commit",
                top.display(),
                registered,
                p.id
            )));
        }
        door.register_name(&who.id, &name).await?;
        let all = door.projects().await?;
        all.into_iter()
            .find(|p| p.id == who.id)
            .and_then(Project::of)
            .ok_or_else(|| {
                villa::Error::internal("the project just registered is not in the table")
            })
    }

    /// Project ID unregistered: its name goes; the project, its id and its checkouts stay (the settings and the search
    /// store are keyed by the id).
    pub async fn remove(&self, id: &ProjectId) -> villa::Result<()> {
        self.door()?
            .forget_name(&id.0)
            .await
            .map_err(|_| villa::Error::not_found(format!("no project {id}")))
    }

    /// The project WORKTREE (or a folder inside it) belongs to: the table's project for its history, when it is
    /// registered.
    pub async fn resolve(&self, worktree: &Path) -> Resolved {
        let Ok(door) = self.door() else {
            return Resolved::NotRegistered;
        };
        match door.place(worktree).await {
            Ok(Placed::In(who)) => match who.state {
                State::Provisional(Why::Shallow) => Resolved::Shallow,
                State::Provisional(Why::GitUnavailable) => {
                    Resolved::GitUnanswered(Why::GitUnavailable.words().into())
                }
                State::Provisional(_) => Resolved::NotRegistered,
                State::Bound => {
                    let id = ProjectId(who.id);
                    if self.get(&id).await.is_some() {
                        Resolved::Known(id)
                    } else {
                        Resolved::NotRegistered
                    }
                }
            },
            Ok(Placed::Ambiguous(ids)) => {
                Resolved::Ambiguous(ids.into_iter().map(ProjectId).collect())
            }
            Err(e) => Resolved::GitUnanswered(e.to_string()),
        }
    }

    /// The pack of project ID's tree names PACK_PROJECT as its `:project`: refused unless it is the registered name. The
    /// pack's name is shown, never looked up.
    pub async fn check_pack(&self, id: &ProjectId, pack_project: &str) -> villa::Result<()> {
        let Some(p) = self.get(id).await else {
            return Err(villa::Error::not_found(
                "the pack's tree is in no registered project",
            ));
        };
        if p.name == pack_project {
            Ok(())
        } else {
            Err(villa::Error::invalid(format!(
                "the pack says project {pack_project:?}; its tree is registered as {:?}",
                p.name
            )))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proc::Command;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// git ARGS in DIR, on a thread of its own ([`crate::blocking`]): the tests call it inside their `block_on`.
    fn git(b2: &saman::Blocking, dir: &Path, args: &[&str]) -> String {
        let dir = dir.to_path_buf();
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        crate::blocking(b2, move |b| {
            git_on(
                b,
                &dir,
                &args.iter().map(String::as_str).collect::<Vec<_>>(),
            )
        })
    }

    fn git_on(b: &saman::Blocking, dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .current_dir(dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.invalid",
                "-c",
                "init.defaultBranch=main",
                "-c",
                "protocol.file.allow=always",
            ])
            .args(args)
            .output(b)
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// A repo at DIR/NAME with one commit (a file SEED holding SEED, so two repos have two roots) and ORIGIN. It is made on
    /// a thread of its own ([`crate::blocking`]).
    fn repo(
        b2: &saman::Blocking,
        dir: &Path,
        name: &str,
        seed: &str,
        origin: Option<&str>,
    ) -> PathBuf {
        let r = dir.join(name);
        eitri::fs::create_dir_all(b2, &r).unwrap();
        let (at, seed, origin) = (r.clone(), seed.to_string(), origin.map(str::to_string));
        crate::blocking(b2, move |b| {
            git_on(b, &at, &["init", "-q"]);
            eitri::fs::write(b, at.join(&seed), &seed).unwrap();
            git_on(b, &at, &["add", &seed]);
            git_on(b, &at, &["commit", "-qm", &seed]);
            if let Some(o) = &origin {
                git_on(b, &at, &["remote", "add", "origin", o]);
            }
        });
        r
    }

    /// A registry over a project table of its own, in TEMP, that reads git through a git with no time bound: the hub's
    /// own gives up after 3 s, and a row about what the registry maps must not depend on how busy the machine is.
    fn registry(b: &saman::Blocking, temp: &Path) -> Projects {
        registry_silenced(b, temp, Arc::new(AtomicBool::new(false))).0
    }

    /// [`registry`] whose git answers nothing in time (as the hub's does at its bound) while SILENT is set; with its store,
    /// whose [`norn::store::CoordDb::end`] a test that restarts calls first (a drop on the runtime does not free the
    /// file's lease at once).
    fn registry_silenced(
        b2: &saman::Blocking,
        temp: &Path,
        silent: Arc<AtomicBool>,
    ) -> (Projects, norn::store::CoordDb) {
        let git: norn::project::TestGit = Arc::new(move |b, dir, args| {
            if silent.load(Ordering::SeqCst) {
                return Err(villa::Error::timeout(format!(
                    "git {} in {}: no answer within 3000 ms, git was killed",
                    args.join(" "),
                    dir.display()
                )));
            }
            if !eitri::fs::is_dir(b, dir) {
                return Ok(None);
            }
            let out = Command::new("git")
                .current_dir(dir)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .args(args)
                .output(b)
                .map_err(|e| villa::Error::unavailable(format!("git: {e}")))?;
            Ok(out
                .status
                .success()
                .then(|| String::from_utf8_lossy(&out.stdout).into_owned()))
        });
        let db = temp.join("work.db");
        let db = crate::blocking(b2, move |b| norn::store::CoordDb::spawn(b, db));
        (
            Projects::new(Some(Arc::new(Door::new(db.clone()).with_git(git)))),
            db,
        )
    }

    fn id(r: &Resolved) -> ProjectId {
        match r {
            Resolved::Known(id) => id.clone(),
            other => panic!("not known: {other:?}"),
        }
    }

    #[test]
    fn a_repo_cloned_as_drgnx_is_not_drgnx() {
        saman::entry(|b| {
            // [D] a folder named as a registered project, with another history and origin, is no project
            saman::block_on_current(async {
                let t = tempfile::tempdir().unwrap();
                let p = registry(b, t.path());
                let real = repo(
                    b,
                    t.path(),
                    "real",
                    "a",
                    Some("https://example.invalid/drgnx.git"),
                );
                p.add(&real, Some("drgnx")).await.unwrap();
                let other = repo(
                    b,
                    &t.path().join("x"),
                    "drgnx",
                    "b",
                    Some("https://example.invalid/other.git"),
                );
                assert_eq!(p.resolve(&other).await, Resolved::NotRegistered);
                let (pid, why) = p.resolve(&other).await.for_job(&other, &|i| i.0.clone());
                assert_eq!(pid, ProjectId::default());
                assert!(why.unwrap().contains("ratatoskr jobs project add"));
            });
        })
        .unwrap();
    }

    #[test]
    fn a_copy_added_again_under_its_name_says_it_is_that_project() {
        saman::entry(|b| {
            // [D] (the org hub's step 9: a stale registration's name hid that the copy was another history) a clone of a
            // registered repository, added under the same name, is told it is that project already; another history under
            // that name is told the name is taken
            saman::block_on_current(async {
                let t = tempfile::tempdir().unwrap();
                let p = registry(b, t.path());
                let a = repo(b, t.path(), "a", "a", None);
                let added = p.add(&a, Some("fx")).await.unwrap();
                git(b, t.path(), &["clone", "-q", a.to_str().unwrap(), "c"]);
                let c = t.path().join("c");
                git(b, &c, &["remote", "remove", "origin"]);
                let e = p.add(&c, Some("fx")).await.unwrap_err();
                let want = format!("is project \"fx\" ({}) already", added.id);
                assert!(e.message().contains(&want), "{e}");
                let e = p
                    .add(&repo(b, t.path(), "b", "b", None), Some("fx"))
                    .await
                    .unwrap_err();
                assert!(e.message().contains("the name \"fx\" is project"), "{e}");
            });
        })
        .unwrap();
    }

    #[test]
    fn a_project_is_found_by_its_name_or_its_id_and_by_nothing_else() {
        saman::entry(|b2| {
            // [D] the queue keys a job by the project's id; `jobs allow` takes the name the user knows, or the id
            saman::block_on_current(async {
                let t = tempfile::tempdir().unwrap();
                let p = registry(b2, t.path());
                let a = p
                    .add(&repo(b2, t.path(), "a", "a", None), Some("fx"))
                    .await
                    .unwrap();
                let b = p
                    .add(&repo(b2, t.path(), "b", "b", None), Some("gy"))
                    .await
                    .unwrap();
                assert_eq!(p.find("fx").await.unwrap(), a.id);
                assert_eq!(p.find(&a.id.0).await.unwrap(), a.id);
                assert_eq!(p.find("gy").await.unwrap(), b.id);
                for text in ["nosuch", "", "FX", "p1"] {
                    let e = p.find(text).await.unwrap_err();
                    assert!(e.message().contains("jobs project list"), "{text:?}: {e}");
                }
                // a project that was unregistered has no name: its id still names it in the table, but it is not registered
                p.remove(&a.id).await.unwrap();
                assert!(p.find("fx").await.is_err());
                assert!(p.find(&a.id.0).await.is_err());
            });
        })
        .unwrap();
    }

    #[test]
    fn two_worktrees_are_one_project() {
        saman::entry(|b| {
            // [D] a linked worktree shares its clone's history: one project
            saman::block_on_current(async {
                let t = tempfile::tempdir().unwrap();
                let r = repo(b, t.path(), "r", "a", Some("https://example.invalid/r.git"));
                let w = t.path().join("w");
                git(b, &r, &["worktree", "add", "-q", w.to_str().unwrap()]);
                let p = registry(b, t.path());
                let added = p.add(&r, None).await.unwrap();
                assert_eq!(added.name, "r");
                assert_eq!(id(&p.resolve(&r).await), added.id);
                assert_eq!(id(&p.resolve(&w).await), added.id);
                // a folder inside a worktree is the worktree's
                eitri::fs::create_dir_all_async(w.join("sub"))
                    .await
                    .unwrap();
                assert_eq!(id(&p.resolve(&w.join("sub")).await), added.id);
            });
        })
        .unwrap();
    }

    #[test]
    fn a_packs_project_mismatch_is_refused() {
        saman::entry(|b| {
            // [D] the pack's :project must be the registered name; it is never looked up
            saman::block_on_current(async {
                let t = tempfile::tempdir().unwrap();
                let p = registry(b, t.path());
                let a = p
                    .add(&repo(b, t.path(), "a", "a", None), Some("hello-c"))
                    .await
                    .unwrap();
                p.add(&repo(b, t.path(), "b", "b", None), Some("other"))
                    .await
                    .unwrap();
                p.check_pack(&a.id, "hello-c").await.unwrap();
                let e = p.check_pack(&a.id, "other").await.unwrap_err();
                let e = e.message();
                assert!(e.contains("\"other\"") && e.contains("\"hello-c\""), "{e}");
                assert!(
                    p.check_pack(&ProjectId::default(), "hello-c")
                        .await
                        .is_err()
                );
            });
        })
        .unwrap();
    }

    #[test]
    fn a_shallow_clone_is_refused_with_its_card() {
        saman::entry(|b| {
            // [D] a shallow clone's graft point is no root: refused at add, and Shallow (with the fix) at resolve
            saman::block_on_current(async {
                let t = tempfile::tempdir().unwrap();
                let r = repo(b, t.path(), "r", "a", None);
                eitri::fs::write_async(r.join("a"), "a2").await.unwrap();
                git(b, &r, &["commit", "-qam", "two"]);
                let url = format!("file://{}", r.display());
                git(b, t.path(), &["clone", "-q", "--depth", "1", &url, "s"]);
                let s = t.path().join("s");
                let p = registry(b, t.path());
                let e = p.add(&s, None).await.unwrap_err();
                assert!(e.message().contains("git fetch --unshallow"), "{e}");
                p.add(&r, Some("r")).await.unwrap();
                assert_eq!(p.resolve(&s).await, Resolved::Shallow);
                let (_, why) = Resolved::Shallow.for_job(&s, &|i| i.0.clone());
                assert!(why.unwrap().contains("git fetch --unshallow"));
            });
        })
        .unwrap();
    }

    #[test]
    fn a_repo_with_two_roots_maps() {
        saman::entry(|b| {
            // [D] an unrelated history merged in: two roots; a clone sharing either maps
            saman::block_on_current(async {
                let t = tempfile::tempdir().unwrap();
                let r = repo(b, t.path(), "r", "a", Some("o"));
                let other = repo(b, t.path(), "other", "b", None);
                git(
                    b,
                    &r,
                    &["fetch", "-q", other.to_str().unwrap(), "main:side"],
                );
                git(
                    b,
                    &r,
                    &[
                        "merge",
                        "-q",
                        "--allow-unrelated-histories",
                        "-m",
                        "join",
                        "side",
                    ],
                );
                let p = registry(b, t.path());
                let added = p.add(&r, None).await.unwrap();
                assert_eq!(added.roots.len(), 2);
                let mut sorted = added.roots.clone();
                sorted.sort();
                assert_eq!(added.roots, sorted);
                // a clone of only the merged-in side, same origin: it shares one root
                let c = t.path().join("c");
                git(b, t.path(), &["clone", "-q", other.to_str().unwrap(), "c"]);
                git(b, &c, &["remote", "set-url", "origin", "o"]);
                assert_eq!(id(&p.resolve(&c).await), added.id);
            });
        })
        .unwrap();
    }

    #[test]
    fn a_git_that_does_not_answer_is_never_read_as_a_tree_in_no_project() {
        saman::entry(|b| {
            // [D] the switch's proof run, 2026-12-06: the 3 s bound of the hub's git ended under load, and the clone was
            // "not registered" (a wait that never ends) instead of a tree whose project is not known yet. The row's git
            // answers or stays silent when the row says, so it never waits on a real git.
            saman::block_on_current(async {
                let t = tempfile::tempdir().unwrap();
                let silent = Arc::new(AtomicBool::new(false));
                let (p, _db) = registry_silenced(b, t.path(), silent.clone());
                let r = repo(b, t.path(), "r", "a", Some("o"));
                let added = p.add(&r, None).await.unwrap();
                let c = t.path().join("c");
                git(b, t.path(), &["clone", "-q", r.to_str().unwrap(), "c"]);
                git(b, &c, &["remote", "set-url", "origin", "o"]);
                silent.store(true, Ordering::SeqCst);
                assert!(
                    matches!(p.resolve(&c).await, Resolved::GitUnanswered(_)),
                    "a clone git cannot read yet"
                );
                silent.store(false, Ordering::SeqCst);
                assert_eq!(id(&p.resolve(&c).await), added.id, "git answers: it maps");
                // a place the table knows keeps its project while git is silent
                silent.store(true, Ordering::SeqCst);
                assert_eq!(id(&p.resolve(&c).await), added.id);
                silent.store(false, Ordering::SeqCst);
                // a folder that is no repository is a tree in no project
                let plain = t.path().join("plain");
                eitri::fs::create_dir_all_async(&plain).await.unwrap();
                assert_eq!(p.resolve(&plain).await, Resolved::NotRegistered);
            });
        })
        .unwrap();
    }

    #[test]
    fn a_clone_replaced_at_the_same_path_is_re_resolved() {
        saman::entry(|b| {
            // [D] the checkout is matched by its roots: another repo at the same path is not the old project
            saman::block_on_current(async {
                let t = tempfile::tempdir().unwrap();
                let p = registry(b, t.path());
                let r = repo(b, t.path(), "r", "a", Some("o"));
                let added = p.add(&r, None).await.unwrap();
                assert_eq!(id(&p.resolve(&r).await), added.id);
                eitri::fs::remove_dir_all_async(&r).await.unwrap();
                let again = repo(b, t.path(), "r", "b", Some("o"));
                assert_eq!(p.resolve(&again).await, Resolved::NotRegistered);
            });
        })
        .unwrap();
    }

    #[test]
    fn a_fork_with_another_origin_is_not_the_upstream() {
        saman::entry(|b| {
            // [D] the same history under another origin is another project (its caches are not the upstream's)
            saman::block_on_current(async {
                let t = tempfile::tempdir().unwrap();
                let r = repo(
                    b,
                    t.path(),
                    "r",
                    "a",
                    Some("https://example.invalid/up.git"),
                );
                let p = registry(b, t.path());
                let up = p.add(&r, Some("up")).await.unwrap();
                git(b, t.path(), &["clone", "-q", r.to_str().unwrap(), "fork"]);
                let f = t.path().join("fork");
                git(
                    b,
                    &f,
                    &[
                        "remote",
                        "set-url",
                        "origin",
                        "https://example.invalid/fork.git",
                    ],
                );
                assert_eq!(p.resolve(&f).await, Resolved::NotRegistered);
                let fork = p.add(&f, Some("fork")).await.unwrap();
                assert_ne!(fork.id, up.id, "ids are never merged");
                assert_eq!(id(&p.resolve(&f).await), fork.id);
                assert_eq!(id(&p.resolve(&r).await), up.id);
            });
        })
        .unwrap();
    }

    #[test]
    fn two_overlapping_registrations_are_refused() {
        saman::entry(|b| {
            // [D] the same repository (same origin, a shared root) twice: refused, whatever the name
            saman::block_on_current(async {
                let t = tempfile::tempdir().unwrap();
                let r = repo(b, t.path(), "r", "a", Some("o"));
                let p = registry(b, t.path());
                p.add(&r, Some("one")).await.unwrap();
                git(b, t.path(), &["clone", "-q", r.to_str().unwrap(), "c"]);
                let c = t.path().join("c");
                git(b, &c, &["remote", "set-url", "origin", "o"]);
                let e = p.add(&c, Some("two")).await.unwrap_err();
                assert!(e.message().contains("already"), "{e}");
                // a name is one project's
                let e = p
                    .add(&repo(b, t.path(), "s", "s", None), Some("one"))
                    .await
                    .unwrap_err();
                assert!(e.message().contains("\"one\""), "{e}");
                assert_eq!(p.list().await.len(), 1);
            });
        })
        .unwrap();
    }

    #[test]
    fn an_unregistered_project_resolves_no_more_and_keeps_its_id() {
        saman::entry(|b| {
            // [D] removal forgets the name only: the project's id (its settings, its index) stays
            saman::block_on_current(async {
                let t = tempfile::tempdir().unwrap();
                let r = repo(b, t.path(), "r", "a", None);
                let p = registry(b, t.path());
                let a = p.add(&r, None).await.unwrap();
                p.remove(&a.id).await.unwrap();
                assert_eq!(p.resolve(&r).await, Resolved::NotRegistered);
                assert!(p.remove(&a.id).await.is_err());
                let again = p.add(&r, None).await.unwrap();
                assert_eq!(again.id, a.id, "registered again, the project is the same");
            });
        })
        .unwrap();
    }

    #[test]
    fn the_registry_survives_a_restart() {
        saman::entry(|b| {
            // [D] the table is norn's: what add named is what the next hub reads. A restart is "end, then open": the
            // first store is still held (a clone lives on, as the hub's other holders would) and ended before the
            // next open, so the next open never meets the old lease
            saman::block_on_current(async {
                let t = tempfile::tempdir().unwrap();
                let r = repo(b, t.path(), "r", "a", Some("o"));
                let (p, first) = registry_silenced(b, t.path(), Arc::new(AtomicBool::new(false)));
                let a = p.add(&r, Some("name")).await.unwrap();
                drop(p);
                crate::blocking(b, move |b| first.end(b));
                let p = registry(b, t.path());
                assert_eq!(p.list().await, vec![a.clone()]);
                assert_eq!(id(&p.resolve(&r).await), a.id);
            });
        })
        .unwrap();
    }
}
