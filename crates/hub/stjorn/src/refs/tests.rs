//! The ref watcher on fixture repositories: a merge lands when its head is in an integration branch, never in another
//! branch, and a branch moving back keeps what landed.
//! test-pattern: D (a temp repository and work.db; git through the hub's own process seam).

use super::*;
use crate::host::HeldBy;
use crate::records::fixture::fixed;
use hattr::host::Boxed;
use norn::lifecycle::merge::{RefuseWhy, State as MergeState};
use norn::write::merges::{self, NewMerge};

fn git_in(b: &saman::Blocking, dir: &Path, args: &[&str]) -> String {
    let out = crate::proc::Command::new("git")
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env_remove("GIT_DIR")
        .env_remove("GIT_INDEX_FILE")
        .output(b)
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// A repository: `main` and `rel/0.1.0` at one commit, `next` beside them, and `task/a` one commit ahead.  Its folder
/// and `task/a`'s head.
fn repo_in(b: &saman::Blocking, dir: &Path) -> (PathBuf, String) {
    let r = dir.join("repo");
    eitri::fs::create_dir_all(b, &r).unwrap();
    git_in(b, &r, &["init", "-q", "-b", "main"]);
    eitri::fs::write(b, r.join("a.txt"), "a\n").unwrap();
    git_in(b, &r, &["add", "-A"]);
    git_in(b, &r, &["commit", "-q", "-m", "one"]);
    git_in(b, &r, &["branch", "rel/0.1.0"]);
    git_in(b, &r, &["branch", "next"]);
    git_in(b, &r, &["checkout", "-q", "-b", "task/a"]);
    eitri::fs::write(b, r.join("b.txt"), "b\n").unwrap();
    git_in(b, &r, &["add", "-A"]);
    git_in(b, &r, &["commit", "-q", "-m", "two"]);
    let head = git_in(b, &r, &["rev-parse", "HEAD"]);
    (r, head)
}

/// [`repo_in`] for an async test, on a blocking thread.
async fn repo(dir: &Path) -> (PathBuf, String) {
    let dir = dir.to_owned();
    crate::clock::blocking(move |b| repo_in(b, &dir))
        .await
        .unwrap()
}

/// git ARGS in DIR, on a blocking thread: its output, trimmed.
async fn git(dir: &Path, args: &[&str]) -> String {
    let dir = dir.to_owned();
    let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
    crate::clock::blocking(move |b| {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        git_in(b, &dir, &args)
    })
    .await
    .unwrap()
}

/// BRANCH merged into INTO (a merge commit): INTO's new head.
async fn merge_into(r: &Path, branch: &str, into: &str) -> String {
    git(r, &["checkout", "-q", into]).await;
    git(r, &["merge", "-q", "--no-ff", "-m", "merge", branch]).await;
    git(r, &["rev-parse", "HEAD"]).await
}

/// A merge of `task/a` at HEAD into TARGET in the repository R, queued while TARGET is watched.
async fn queue(db: &CoordDb, r: &Path, target: &str, head: &str) -> String {
    let at = r.to_owned();
    let repo = crate::clock::blocking(move |b| repo_of(b, &at))
        .await
        .unwrap()
        .expect("a repository");
    let m = NewMerge {
        repo,
        branch: "task/a".into(),
        head: head.into(),
        target: target.into(),
        tasks: vec![],
        waits_for: vec![],
    };
    let u = norn::scope::Caller::user();
    let watched = vec![target.to_owned()];
    db.write(u.tx_meta("test"), move |tx| {
        Ok(merges::add(tx, &u, m, &watched)?)
    })
    .await
    .unwrap()
}

async fn state(db: &CoordDb, id: &str) -> MergeState {
    let id = id.to_owned();
    db.read(move |c| {
        Ok(merges::page(c, None, 256)?
            .merges
            .into_iter()
            .find(|m| m.id == id)
            .map(|m| m.state))
    })
    .await
    .unwrap()
    .expect("the merge is listed")
}

fn branches() -> Vec<String> {
    vec!["rel/0.1.0".into(), "main".into()]
}

/// A queue of 1,000 merges, 997 of them refused: a page holds at most 256, the open ones first, and the pages give
/// each merge once. The open ones are read alone.
#[test]
fn a_long_queue_answers_pages() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let u = norn::scope::Caller::user();
        let watched = vec!["main".to_owned()];
        f.db.write(u.tx_meta("test"), move |tx| {
            for i in 0..1000 {
                let m = NewMerge {
                    repo: "/r".into(),
                    branch: format!("task/{i}"),
                    head: "a".into(),
                    target: "main".into(),
                    tasks: vec![],
                    waits_for: vec![],
                };
                let id = merges::add(tx, &u, m, &watched)?;
                if i % 400 != 0 {
                    merges::refuse(tx, &id, "old")?;
                }
            }
            Ok(())
        })
        .await
        .unwrap();
        let (open, pages) =
            f.db.read(|c| {
                let mut pages = Vec::new();
                let mut after = None;
                loop {
                    let p = merges::page(c, after.as_deref(), 256)?;
                    pages.push(p.merges);
                    after = p.next;
                    if after.is_none() {
                        break;
                    }
                }
                Ok((merges::open(c)?, pages))
            })
            .await
            .unwrap();
        assert_eq!(open.len(), 3);
        assert!(pages.iter().all(|p| p.len() <= 256), "{}", pages.len());
        assert!(pages[0][..3].iter().all(|m| m.state.open()));
        assert!(pages[1..].iter().flatten().all(|m| !m.state.open()));
        let ids: std::collections::BTreeSet<&str> =
            pages.iter().flatten().map(|m| m.id.as_str()).collect();
        assert_eq!(ids.len(), 1000);
        assert_eq!(pages.iter().map(Vec::len).sum::<usize>(), 1000);
    })
}

#[test]
fn a_merged_branch_marks_its_merge_landed() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let (r, head) = repo(f._dir.path()).await;
        let id = queue(&f.db, &r, "rel/0.1.0", &head).await;
        // not merged yet: nothing lands (rel is an ancestor of the branch, not the other way round)
        assert_eq!(on_git_event(&f.db, &r, &branches()).await.unwrap(), []);
        assert!(matches!(state(&f.db, &id).await, MergeState::Queued { .. }));
        let sha = merge_into(&r, "task/a", "rel/0.1.0").await;
        let landed = on_git_event(&f.db, &r, &branches()).await.unwrap();
        assert_eq!(
            landed,
            [Landed {
                merge: id.clone(),
                target: "rel/0.1.0".into(),
                sha: sha.clone(),
                tasks: vec![],
            }]
        );
        assert!(
            matches!(state(&f.db, &id).await, MergeState::Landed { sha: s, .. } if s == sha),
            "landed at the target's head"
        );
        // a second event lands nothing again
        assert_eq!(on_git_event(&f.db, &r, &branches()).await.unwrap(), []);
    })
}

/// A merge into a branch that is no longer an integration branch lands nothing: it is refused, since it never could.
#[test]
fn a_merge_into_a_non_integration_branch_lands_nothing() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let (r, head) = repo(f._dir.path()).await;
        let id = queue(&f.db, &r, "next", &head).await;
        merge_into(&r, "task/a", "next").await;
        assert_eq!(on_git_event(&f.db, &r, &branches()).await.unwrap(), []);
        assert_eq!(
            state(&f.db, &id).await,
            MergeState::Refused {
                why: RefuseWhy::TargetNotWatched
            }
        );
    })
}

/// The project file of the repository R holds TEXT, and SETTINGS have read it.
async fn project_file(f: &crate::records::fixture::Fix, r: &Path, text: &str) {
    let dir = r.join(".drgnx");
    eitri::fs::create_dir_all_async(&dir).await.unwrap();
    eitri::fs::write_async(dir.join("settings.toml"), text)
        .await
        .unwrap();
    f.settings.refresh().await;
}

/// Catches: a watcher that judges a repository's merges by the branches of no project. The merge into the project's own
/// integration branch lands; by the shipped branches it would be refused, and a refusal is final. While the project's
/// file cannot be read, no merge moves.
#[test]
fn a_look_judges_a_merge_by_its_own_projects_branches() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let (r, head) = repo(f._dir.path()).await;
        project_file(&f, &r, "work.integration-branches = [\"next\"\n").await;
        let id = queue(&f.db, &r, "next", &head).await;
        merge_into(&r, "task/a", "next").await;
        let e = look(&f.db, &r, &f.settings).await.unwrap_err();
        assert!(e.to_string().contains("settings.toml"), "{e}");
        assert!(matches!(state(&f.db, &id).await, MergeState::Queued { .. }));
        project_file(&f, &r, "work.integration-branches = [\"next\"]\n").await;
        let landed = look(&f.db, &r, &f.settings).await.unwrap();
        assert_eq!(landed.len(), 1, "{landed:?}");
        assert!(matches!(state(&f.db, &id).await, MergeState::Landed { .. }));
    })
}

/// One open project, as the hub lists it: its watcher's events are what a test sends, and the branches it was asked to
/// watch are kept.
struct OneProject {
    epoch: u64,
    root: PathBuf,
    /// The watcher of each opening that was asked for its events.
    watchers: std::sync::Mutex<BTreeMap<u64, std::sync::mpsc::Sender<hrafn::WatchEvent>>>,
    watched: std::sync::Mutex<Vec<(u64, Vec<String>)>>,
}

impl OneProject {
    fn at(root: &Path) -> OneProject {
        OneProject {
            epoch: 1,
            root: root.to_owned(),
            watchers: std::sync::Mutex::default(),
            watched: std::sync::Mutex::default(),
        }
    }

    /// The project closed and opened again: the events of the old opening end.
    fn reopen(&mut self) {
        saman::lock(&self.watchers).clear();
        self.epoch += 1;
    }
}

impl Projects for OneProject {
    fn open(&self) -> Vec<OpenProject> {
        vec![OpenProject {
            id: "p".into(),
            epoch: self.epoch,
            root: self.root.clone(),
            checkouts: vec![self.root.clone()],
        }]
    }
    fn events<'a>(
        &'a self,
        _id: &'a str,
        epoch: u64,
    ) -> Boxed<'a, Option<std::sync::mpsc::Receiver<hrafn::WatchEvent>>> {
        let (tx, rx) = std::sync::mpsc::channel();
        saman::lock(&self.watchers).insert(epoch, tx);
        Box::pin(async { Some(rx) })
    }
    fn watch_refs<'a>(&'a self, _id: &'a str, epoch: u64, branches: Vec<String>) -> Boxed<'a, ()> {
        saman::lock(&self.watched).push((epoch, branches));
        Box::pin(async {})
    }
    fn join<'a>(&'a self, _: &'a str, _: u64, _: hrafn::TreeSpec) -> Boxed<'a, bool> {
        Box::pin(async { true })
    }
    fn hold<'a>(&'a self, _: &'a Path, _: HeldBy) -> Boxed<'a, bool> {
        Box::pin(async { true })
    }
    fn release(&self, _: &str) {}
}

/// The task of the one repository that ME follows has done the looks it was asked for: the project's watcher ends, and
/// then the task does.
async fn looked(me: &Following, projects: &OneProject) {
    saman::lock(&projects.watchers).clear();
    if let Some(repo) = me.repos.get("p") {
        repo._task.drained().await;
    }
}

/// Catches: a repository that is followed once for the hub's life. The project closes and opens again, and the merge that
/// landed between the two is seen by the new opening's own look; its refs are watched again in the new watcher.
#[test]
fn a_project_that_opens_again_is_followed_again() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let (r, head) = repo(f._dir.path()).await;
        project_file(&f, &r, "work.integration-branches = [\"next\"]\n").await;
        let id = queue(&f.db, &r, "next", &head).await;
        let mut projects = OneProject::at(&r);
        let mut me = Following::new(f.db.clone(), f.settings.clone());
        me.step(&projects, false).await;
        looked(&me, &projects).await;
        assert!(matches!(state(&f.db, &id).await, MergeState::Queued { .. }));

        merge_into(&r, "task/a", "next").await;
        projects.reopen();
        me.step(&projects, false).await;
        looked(&me, &projects).await;
        assert!(matches!(state(&f.db, &id).await, MergeState::Landed { .. }));
        let next = vec!["next".to_owned()];
        assert_eq!(
            *saman::lock(&projects.watched),
            [(1, next.clone()), (2, next)]
        );
    })
}

/// Catches: a waiting merge that a repaired settings file does not move until the next ref event. While the project's file
/// cannot be read the merge waits; the file is right again, the settings say so, and the merge lands with no ref event.
#[test]
fn a_repaired_settings_file_lands_a_waiting_merge() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let (r, head) = repo(f._dir.path()).await;
        project_file(&f, &r, "work.integration-branches = [\"next\"\n").await;
        let id = queue(&f.db, &r, "next", &head).await;
        merge_into(&r, "task/a", "next").await;
        let projects = OneProject::at(&r);
        let mut me = Following::new(f.db.clone(), f.settings.clone());
        me.step(&projects, false).await;
        assert!(matches!(state(&f.db, &id).await, MergeState::Queued { .. }));

        project_file(&f, &r, "work.integration-branches = [\"next\"]\n").await;
        me.step(&projects, true).await;
        looked(&me, &projects).await;
        assert!(matches!(state(&f.db, &id).await, MergeState::Landed { .. }));
        assert_eq!(
            *saman::lock(&projects.watched),
            [(1, vec!["next".to_owned()])]
        );
    })
}

/// Catches: a ledger's branch judged by the branches of no project. The plan's branch is merged into `next`, which is an
/// integration branch only by the project's own file; while that file cannot be read, nothing is said of the branch.
#[test]
fn a_ledgers_branch_is_judged_by_its_own_projects_branches() {
    saman::block_on_current(async move {
        let mut f = fixed().await;
        let (r, _) = repo(f._dir.path()).await;
        merge_into(&r, "task/a", "next").await;
        let wt = f._dir.path().join("wt");
        git(
            &r,
            &["worktree", "add", "-q", wt.to_str().unwrap(), "task/a"],
        )
        .await;
        let plans = wt.join("docs/plans/drgnx");
        eitri::fs::create_dir_all_async(&plans).await.unwrap();
        let plan = plans.join("w.md");
        for (at, text) in [
            (plan.clone(), "# W\n\n### Task 1: a\n\n- [x] x\n"),
            (plans.join("w.ledger.md"), "# Ledger\n\nnothing yet\n"),
        ] {
            eitri::fs::write_async(at, text).await.unwrap();
        }
        project_file(&f, &r, "work.integration-branches = [\"next\"\n").await;
        f.root = wt;
        f.import(None, false).await;
        let head = crate::records::adopt::tests::head_id(&f, &plan).await;
        assert!(!head.is_empty(), "the plan was read");
        // "" while the plan says nothing of its branch
        let merged = async || {
            crate::records::adopt::tests::one(
                &f,
                "select cast(json_extract(data, '$.git.merged') as text) from entity where id = ?1",
                vec![head.clone()],
            )
            .await
        };
        assert_eq!(merged().await, "");
        project_file(&f, &r, "work.integration-branches = [\"next\"]\n").await;
        f.sync(&plan).await;
        assert_eq!(merged().await, "1");
    })
}

/// C2: a merge queued in another repository is never moved by this one's refs, though its branch name is here too.
#[test]
fn another_repositorys_merge_is_left_alone() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let (r, head) = repo(f._dir.path()).await;
        let other = f._dir.path().join("other");
        eitri::fs::create_dir_all_async(&other).await.unwrap();
        let (o, _) = repo(&other).await;
        let id = queue(&f.db, &o, "rel/0.1.0", "0123abcd").await;
        merge_into(&r, "task/a", "rel/0.1.0").await;
        assert_eq!(on_git_event(&f.db, &r, &branches()).await.unwrap(), []);
        assert_eq!(
            state(&f.db, &id).await,
            MergeState::Queued {
                head: "0123abcd".into()
            },
            "{head} is this repository's"
        );
    })
}

#[test]
fn a_branch_moving_back_keeps_landed_and_warns() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let (r, head) = repo(f._dir.path()).await;
        let id = queue(&f.db, &r, "rel/0.1.0", &head).await;
        let sha = merge_into(&r, "task/a", "rel/0.1.0").await;
        assert_eq!(on_git_event(&f.db, &r, &branches()).await.unwrap().len(), 1);
        // rel is reset to before the merge
        git(&r, &["reset", "-q", "--hard", "HEAD~1"]).await;
        for _ in 0..2 {
            assert_eq!(on_git_event(&f.db, &r, &branches()).await.unwrap(), []);
        }
        assert!(
            matches!(state(&f.db, &id).await, MergeState::Landed { sha: s, .. } if s == sha),
            "still landed"
        );
        let id2 = id.clone();
        let notes: Vec<String> = f
            .db
            .read(move |c| {
                let mut st = c.prepare(
                    "select n.body from entity n join link l on l.src = n.n join entity m on m.n = l.dst \
                     where l.kind = 'about' and m.id = ?1 and json_extract(n.data, '$.kind') = 'rule'",
                )?;
                let rows = st
                    .query_map([&id2], |r| r.get::<_, String>(0))?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(rows)
            })
            .await
            .unwrap();
        assert_eq!(notes.len(), 1, "warned once: {notes:?}");
        assert!(notes[0].contains("no longer in rel/0.1.0"), "{notes:?}");
    })
}

/// Pattern D. A lane of a plan works in the repository on `task/a`: a commit on it and a file left uncommitted reach the
/// lane's `head` and `uncommitted` at the next git event.
#[test]
fn the_ref_watcher_refreshes_lane_head() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let (r, _) = repo(f._dir.path()).await;
        let plan = crate::records::adopt::tests::adopted(
            &f,
            "docs/plans/drgnx/w.md",
            crate::records::adopt::tests::SMALL,
        )
        .await;
        let head_id = crate::records::adopt::tests::head_id(&f, &plan).await;
        let put = norn::write::lanes::LanePut {
            plan: head_id,
            name: "A".into(),
            branch: Some("task/a".into()),
            worktree: Some(r.to_string_lossy().into_owned()),
            base: Some("rel/0.1.0".into()),
            ..Default::default()
        };
        let lane =
            f.db.write(norn::scope::Caller::user().tx_meta("test"), move |tx| {
                Ok(norn::write::lanes::put(tx, put)?)
            })
            .await
            .unwrap();
        eitri::fs::write_async(r.join("c.txt"), "c\n")
            .await
            .unwrap();
        git(&r, &["add", "-A"]).await;
        git(&r, &["commit", "-q", "-m", "three"]).await;
        let new = git(&r, &["rev-parse", "HEAD"]).await;
        eitri::fs::write_async(r.join("d.txt"), "left\n")
            .await
            .unwrap();
        on_git_event(&f.db, &r, &branches()).await.unwrap();
        let l =
            f.db.read(move |c| Ok(norn::write::lanes::get(c, &lane)?))
                .await
                .unwrap()
                .expect("the lane");
        assert_eq!(
            (l.head.as_deref(), l.uncommitted),
            (Some(new.as_str()), Some(1))
        );
    })
}
