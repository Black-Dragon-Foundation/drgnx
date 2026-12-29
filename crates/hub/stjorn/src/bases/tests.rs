use super::*;
use crate::runner::git::{GatePolicy, HubGit};
use crate::runner::{GitError, GitFuture, RunGit, TaskTree, TreeMode};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

struct Env {
    _dir: tempfile::TempDir,
    home: PathBuf,
    repo: PathBuf,
    trees: PathBuf,
    snaps: PathBuf,
}

/// git ARGS in DIR with HOME at ENV, on a blocking thread: its output, trimmed.
async fn sh(env: &Path, dir: &Path, args: &[&str]) -> String {
    let (env, dir) = (env.to_owned(), dir.to_owned());
    let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
    crate::clock::blocking(move |b| {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        sh_in(b, &env, &dir, &args)
    })
    .await
    .unwrap()
}

fn sh_in(b: &saman::Blocking, env: &Path, dir: &Path, args: &[&str]) -> String {
    let out = crate::proc::Command::new("git")
        .args(args)
        .current_dir(dir)
        .env(stig::HOME_VAR, env)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
        .output(b)
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// A repository on `main` with one commit.
fn env_in(b: &saman::Blocking) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let base = eitri::fs::canonicalize(b, dir.path()).unwrap();
    let (home, repo) = (base.join("home"), base.join("repo"));
    eitri::fs::create_dir_all(b, &home).unwrap();
    eitri::fs::create_dir_all(b, &repo).unwrap();
    sh_in(b, &home, &repo, &["init", "-q", "-b", "main"]);
    eitri::fs::write(b, repo.join("a.txt"), "one\n").unwrap();
    sh_in(b, &home, &repo, &["add", "-A"]);
    sh_in(b, &home, &repo, &["commit", "-q", "-m", "base"]);
    Env {
        _dir: dir,
        home,
        trees: base.join("trees"),
        snaps: base.join("cp"),
        repo,
    }
}

/// [`env_in`] for an async test, on a blocking thread.
async fn env() -> Env {
    crate::clock::blocking(env_in).await.unwrap()
}

struct NoPolicy;
impl GatePolicy for NoPolicy {
    fn accepted<'a>(&'a self, _: &'a TaskTree) -> GitFuture<'a, BTreeMap<String, String>> {
        Box::pin(async { Ok(BTreeMap::new()) })
    }
    fn ci_config<'a>(
        &'a self,
        _: &'a TaskTree,
        _: runstav::methods::matrix::Facts,
    ) -> GitFuture<'a, crate::matrix_gate::Gate> {
        Box::pin(async {
            Err(GitError {
                what: "test".into(),
                stderr: "no matrix".into(),
            })
        })
    }
}

type Rows = Arc<Mutex<Vec<WorktreeBase>>>;

fn hub(e: &Env, mode: TreeMode) -> (HubGit, Rows) {
    let rows: Rows = Arc::default();
    let sink = rows.clone();
    let h = HubGit::new(e.trees.clone(), mode, Box::new(NoPolicy), None)
        .with_env(vec![(
            stig::HOME_VAR.into(),
            e.home.to_string_lossy().into_owned(),
        )])
        .with_bases(
            eykt::snapshot::Checkpoints::unguarded(e.snaps.clone()),
            Arc::new(move |r| saman::lock(&sink).push(r)),
        );
    // the owners run on the test's runtime, in a strict tree that the git keeps (its drop asks them to end)
    h.start(&saman::tree::Tree::strict(
        "test-git",
        saman::tree::Mode::Together,
    ));
    (h, rows)
}

/// The files of TREE in the shadow repository of WT, on a blocking thread.
async fn listing(snaps: &Path, wt: &Path, tree: &str) -> Vec<String> {
    let shadow = snapshot::repo_of(snaps, wt);
    let tree = tree.to_owned();
    let out = crate::clock::blocking(move |b| {
        crate::proc::Command::new("git")
            .env("GIT_DIR", shadow)
            .args(["ls-tree", "-r", "--name-only", &tree])
            .output(b)
            .unwrap()
    })
    .await
    .unwrap();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::to_string)
        .collect()
}

/// Pattern D (real git and files, no clock): both tree modes record the base when they make the tree.
#[test]
fn recorded_at_creation_with_its_tree() {
    saman::block_on_current(async move {
        for mode in [TreeMode::Worktree, TreeMode::Snapshot] {
            let e = env().await;
            let head = sh(&e.home, &e.repo, &["rev-parse", "HEAD"]).await;
            let (h, rows) = hub(&e, mode);
            let tree = h.task_worktree(&e.repo, "run1", "1", "main").await.unwrap();
            // the rows are copied out: no lock is held across the listing's await
            let rows = saman::lock(&rows).clone();
            assert_eq!(rows.len(), 1, "{mode:?}");
            let r = &rows[0];
            assert_eq!(r.worktree, tree.path.to_string_lossy());
            assert_eq!(r.repo, e.repo.to_string_lossy());
            assert_eq!(r.base_commit.as_deref(), Some(head.as_str()));
            let t = r.base_tree.as_deref().expect("a base tree");
            assert_eq!(listing(&e.snaps, &tree.path, t).await, ["a.txt"]);
        }
    })
}

/// Pattern D: the branch is the one the tree was cut from, never `main` because it is the default.
#[test]
fn never_main_by_default() {
    saman::block_on_current(async move {
        let e = env().await;
        sh(&e.home, &e.repo, &["checkout", "-q", "-b", "rp-i6"]).await;
        eitri::fs::write_async(e.repo.join("b.txt"), "two\n")
            .await
            .unwrap();
        sh(&e.home, &e.repo, &["add", "-A"]).await;
        sh(&e.home, &e.repo, &["commit", "-q", "-m", "second"]).await;
        let tip = sh(&e.home, &e.repo, &["rev-parse", "HEAD"]).await;
        sh(&e.home, &e.repo, &["checkout", "-q", "main"]).await;
        let (h, rows) = hub(&e, TreeMode::Worktree);
        // named by its commit: the one branch that points there
        h.task_worktree(&e.repo, "run1", "1", &tip).await.unwrap();
        // named by its branch, with the repository on main (the tree above now points there too)
        h.task_worktree(&e.repo, "run1", "2", "rp-i6")
            .await
            .unwrap();
        let main_tip = sh(&e.home, &e.repo, &["rev-parse", "main"]).await;
        // a commit two branches point at: not guessed
        sh(&e.home, &e.repo, &["branch", "twin", "main"]).await;
        h.task_worktree(&e.repo, "run1", "3", &main_tip)
            .await
            .unwrap();
        // a plan run's own branch, at the same commit as main: the tree `job/run2-1` was cut from `job/run2`
        sh(&e.home, &e.repo, &["branch", "job/run2", "main"]).await;
        h.task_worktree(&e.repo, "run2", "1", &main_tip)
            .await
            .unwrap();
        let got: Vec<Option<String>> = saman::lock(&rows)
            .iter()
            .map(|r| r.base_branch.clone())
            .collect();
        assert_eq!(
            got,
            [
                Some("rp-i6".into()),
                Some("rp-i6".into()),
                None,
                Some("job/run2".into())
            ]
        );
    })
}

/// Pattern D.
#[test]
fn docs_agent_measures_from_the_org_head() {
    saman::entry(|b| {
        let e = env_in(b);
        let head = sh_in(b, &e.home, &e.repo, &["rev-parse", "HEAD"]);
        // a docs agent works in the folder itself, here a subfolder of the repository
        eitri::fs::create_dir_all(b, e.repo.join("docs")).unwrap();
        let cwd = e.repo.join("docs");
        let r = session_base(
            b,
            &eykt::snapshot::Checkpoints::unguarded(e.snaps.clone()),
            &cwd,
            "s1",
        )
        .expect("inside a repository");
        assert_eq!(r.repo, e.repo.to_string_lossy());
        assert_eq!(r.base_commit.as_deref(), Some(head.as_str()));
        assert_eq!(r.base_branch.as_deref(), Some("main"));
        assert_eq!(r.worktree, cwd.to_string_lossy());
        assert!(r.base_tree.is_some());
        // not a repository: no base
        let plain = tempfile::tempdir().unwrap();
        assert!(
            session_base(
                b,
                &eykt::snapshot::Checkpoints::unguarded(e.snaps.clone()),
                plain.path(),
                "s2"
            )
            .is_none()
        );
    })
    .unwrap();
}

fn base_row(repo: &str, wt: &str, branch: Option<&str>) -> WorktreeBase {
    WorktreeBase {
        worktree: wt.into(),
        repo: repo.into(),
        base_branch: branch.map(str::to_string),
        base_commit: None,
        base_tree: None,
        at: 1.0,
    }
}

/// Pattern D.
#[test]
fn ancestry_across_two_repos() {
    let roots = [PathBuf::from("/w/org"), PathBuf::from("/w/org/drgnx")];
    let rows = [
        base_row("/w/org", "/s/hub/runs/runA/1", Some("main")),
        base_row("/w/org/drgnx", "/s/hub/runs/runB/2", Some("job/runB-1")),
        // a chain: runB's task 3 is based on runB's task 2
        base_row("/w/org/drgnx", "/s/hub/runs/runB/3", Some("job/runB-2")),
        // no base branch, a session's own folder, and another workspace
        base_row("/w/org", "/s/hub/runs/runC/1", None),
        base_row("/w/org", "/w/org", Some("main")),
        base_row("/w/other", "/s/hub/runs/runD/1", Some("main")),
    ];
    let b = |repo: &str, branch: &str| BranchRef {
        repo: repo.into(),
        branch: branch.into(),
    };
    assert_eq!(
        ancestry_of(&rows, &roots),
        [
            (b("/w/org", "job/runA-1"), b("/w/org", "main")),
            (
                b("/w/org/drgnx", "job/runB-2"),
                b("/w/org/drgnx", "job/runB-1")
            ),
            (
                b("/w/org/drgnx", "job/runB-3"),
                b("/w/org/drgnx", "job/runB-2")
            ),
        ]
    );
}
