use super::*;
use crate::matrix_gate::{ActionCtx, MatrixGate};
use norn::matrix::{Action, Role, Who};
use norn::store::CoordDb;
use urdr::graph::{Class, TxMeta};

struct Env {
    _dir: tempfile::TempDir,
    home: PathBuf,
    repo: PathBuf,
    root: PathBuf,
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
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// git ARGS in DIR with HOME at ENV, on a blocking thread: its output.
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

fn env_in(b: &saman::Blocking) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let repo = dir.path().join("repo");
    let root = dir.path().join("trees");
    eitri::fs::create_dir_all(b, &home).unwrap();
    eitri::fs::create_dir_all(b, &repo).unwrap();
    sh_in(b, &home, &repo, &["init", "-q", "-b", "main"]);
    eitri::fs::write(b, repo.join("x.txt"), "one\ntwo\nthree\n").unwrap();
    sh_in(b, &home, &repo, &["add", "-A"]);
    sh_in(b, &home, &repo, &["commit", "-q", "-m", "base"]);
    Env {
        _dir: dir,
        home,
        repo,
        root,
    }
}

/// [`env_in`] for an async test: made on a blocking thread.
async fn env() -> Env {
    crate::clock::blocking(env_in).await.unwrap()
}

/// FILE with BODY committed in TREE, on a blocking thread.
async fn commit(e: &Env, tree: &TaskTree, file: &str, body: &str) {
    let (home, path) = (e.home.clone(), tree.path.clone());
    let (file, body) = (file.to_owned(), body.to_owned());
    crate::clock::blocking(move |b| {
        let p = path.join(&file);
        eitri::fs::create_dir_all(b, p.parent().unwrap()).unwrap();
        eitri::fs::write(b, p, body).unwrap();
        sh_in(b, &home, &path, &["add", "-A"]);
        sh_in(b, &home, &path, &["commit", "-q", "-m", &file]);
    })
    .await
    .unwrap();
}

fn base_in(b: &saman::Blocking, e: &Env) -> String {
    sh_in(b, &e.home, &e.repo, &["rev-parse", "HEAD"])
        .trim()
        .to_owned()
}

/// The repository's HEAD, on a blocking thread.
async fn base(e: &Env) -> String {
    sh(&e.home, &e.repo, &["rev-parse", "HEAD"])
        .await
        .trim()
        .to_owned()
}

/// A work store at PATH, opened on a blocking thread.
async fn store_at(path: PathBuf) -> CoordDb {
    crate::clock::blocking(move |b| CoordDb::spawn(b, path))
        .await
        .unwrap()
}

#[derive(Default)]
struct Policy {
    marks: Mutex<BTreeMap<String, String>>,
    ci: Option<(CoordDb, MatrixGate)>,
}

impl GatePolicy for Policy {
    fn accepted<'a>(&'a self, _: &'a TaskTree) -> GitFuture<'a, BTreeMap<String, String>> {
        Box::pin(async move { Ok(saman::lock(&self.marks).clone()) })
    }
    fn ci_config<'a>(&'a self, _: &'a TaskTree, facts: Facts) -> GitFuture<'a, Gate> {
        Box::pin(async move {
            let (db, gate) = self.ci.clone().expect("a matrix");
            db.write(TxMeta::new("t", Class::System, "test"), move |tx| {
                let who = Who {
                    role: Some(Role::Worker),
                    ..Who::default()
                };
                let ctx = ActionCtx {
                    facts,
                    ..ActionCtx::default()
                };
                gate.check(tx, &who, Action::CodeCiConfig, &ctx, 1.0)
            })
            .await
            .map_err(|e| err("matrix", format!("{e:?}")))
        })
    }
}

/// The git, with its owners started on the runtime the test runs in, in a strict tree that the git keeps and that drops
/// with it (the git's drop asks the owners to end).
fn started(h: HubGit) -> HubGit {
    h.start(&saman::tree::Tree::strict(
        "test-git",
        saman::tree::Mode::Together,
    ));
    h
}

fn hub(e: &Env, mode: TreeMode, p: Policy, db: Option<urdr::Handle>) -> HubGit {
    started(
        HubGit::new(e.root.clone(), mode, Box::new(p), db).with_env(vec![(
            stig::HOME_VAR.into(),
            e.home.to_string_lossy().into_owned(),
        )]),
    )
}

/// Accept every path of the task as it is now.
async fn accept_all(h: &HubGit, e: &Env, t: &TaskTree, marks: &Mutex<BTreeMap<String, String>>) {
    *saman::lock(marks) = h.diff_hashes(&e.repo, t).await.unwrap();
}

// Policies must be shared with the test to set marks: wrap in Arc through a small adapter.
struct Shared(std::sync::Arc<Policy>);
impl GatePolicy for Shared {
    fn accepted<'a>(&'a self, t: &'a TaskTree) -> GitFuture<'a, BTreeMap<String, String>> {
        self.0.accepted(t)
    }
    fn ci_config<'a>(&'a self, t: &'a TaskTree, f: Facts) -> GitFuture<'a, Gate> {
        self.0.ci_config(t, f)
    }
}

fn shared(
    e: &Env,
    mode: TreeMode,
    p: Policy,
    db: Option<urdr::Handle>,
) -> (HubGit, std::sync::Arc<Policy>) {
    let (h, p) = shared_unstarted(e, mode, p, db);
    (started(h), p)
}

/// [`shared`] with the owners not started: for a row that runs outside any runtime and starts them on its own.
fn shared_unstarted(
    e: &Env,
    mode: TreeMode,
    p: Policy,
    db: Option<urdr::Handle>,
) -> (HubGit, std::sync::Arc<Policy>) {
    let p = std::sync::Arc::new(p);
    let h = HubGit::new(e.root.clone(), mode, Box::new(Shared(p.clone())), db).with_env(vec![(
        stig::HOME_VAR.into(),
        e.home.to_string_lossy().into_owned(),
    )]);
    (h, p)
}

#[test]
fn ci_workflow_change_is_a_card() {
    saman::block_on_current(async move {
        let e = env().await;
        let dbdir = tempfile::tempdir().unwrap();
        let db = store_at(dbdir.path().join("work.db")).await;
        let (h, p) = shared(
            &e,
            TreeMode::Worktree,
            Policy {
                ci: Some((db.clone(), MatrixGate::default())),
                ..Policy::default()
            },
            None,
        );
        let t = h
            .task_worktree(&e.repo, "r1", "t1", &base(&e).await)
            .await
            .unwrap();
        commit(&e, &t, ".github/workflows/ci.yml", "on: push\n").await;
        accept_all(&h, &e, &t, &p.marks).await;
        let g = h.merge_gate(&e.repo, &t).await.unwrap();
        assert!(matches!(g, Gate::Ask(_)), "{g:?}");
        // a plain source change is allowed
        let t2 = h
            .task_worktree(&e.repo, "r1", "t2", &base(&e).await)
            .await
            .unwrap();
        commit(&e, &t2, "src/a.rs", "fn a() {}\n").await;
        accept_all(&h, &e, &t2, &p.marks).await;
        assert_eq!(h.merge_gate(&e.repo, &t2).await.unwrap(), Gate::Allow);
        let n: i64 = db
            .write(TxMeta::new("t", Class::System, "test"), |tx| {
                Ok(tx.sql().query_row(
                    "select count(*) from card where kind = 'matrix'",
                    [],
                    |r| r.get(0),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(n, 1);
    })
}

/// The files that hold the commands of the runners are CI or build files: the job pack and the project's presets.
#[test]
fn the_files_that_hold_the_runners_commands_are_ci_or_build() {
    for p in [
        vordr::jobs::FILE,
        ".drgnx/presets/mine.toml",
        ".drgnx/presets",
        ".drgnx",
        ".cargo/config.toml",
        ".cargo/config",
        "sub/deep/.cargo/config.toml",
        ".cargo",
        "sub/.cargo",
        "rust-toolchain.toml",
        "rust-toolchain",
        "sub/deep/rust-toolchain.toml",
        "sub/rust-toolchain",
    ] {
        assert!(super::is_ci_or_build(p), "{p}");
    }
    for p in [
        ".drgnx/notes.md",
        ".drgnx/presets/deep/mine.toml",
        "sub/.drgnx/jobs.toml",
        "jobs.toml",
        ".cargo/registry.toml",
        ".cargo/config.toml.bak",
        "cargo/config.toml",
        "a.cargo/config.toml",
        ".cargo/sub/config.toml",
        "rust-toolchain.toml.bak",
        "rust-toolchain.md",
        "my-rust-toolchain",
        "rust-toolchain/notes.md",
    ] {
        assert!(!super::is_ci_or_build(p), "{p}");
    }
}

/// A tip that adds a preset of the runners, a cargo configuration or a toolchain file (both can name the program that
/// runs a build) asks the user at its merge.
#[test]
fn a_preset_of_the_runners_is_a_card_at_the_merge() {
    saman::block_on_current(async move {
        for file in [
            ".drgnx/presets/mine.toml",
            "sub/.cargo/config",
            "sub/rust-toolchain.toml",
        ] {
            let e = env().await;
            let dbdir = tempfile::tempdir().unwrap();
            let db = store_at(dbdir.path().join("work.db")).await;
            let (h, p) = shared(
                &e,
                TreeMode::Worktree,
                Policy {
                    ci: Some((db.clone(), MatrixGate::default())),
                    ..Policy::default()
                },
                None,
            );
            let t = h
                .task_worktree(&e.repo, "r1", "t1", &base(&e).await)
                .await
                .unwrap();
            commit(&e, &t, file, "run = [\"x\"]\n").await;
            accept_all(&h, &e, &t, &p.marks).await;
            let g = h.merge_gate(&e.repo, &t).await.unwrap();
            assert!(matches!(g, Gate::Ask(_)), "{file}: {g:?}");
        }
    })
}

/// A tip that edits the gates' policy (`test/affected.toml`, `test/frozen.toml`, `test/flaky.toml`) can't certify itself:
/// its merge asks the user (`code.ci-config`), and the policy the gates read is the base's, whatever the tip says.
#[test]
fn a_tip_editing_the_gates_policy_asks_and_is_read_from_the_base() {
    saman::block_on_current(async move {
        let e = env().await;
        let dbdir = tempfile::tempdir().unwrap();
        let db = store_at(dbdir.path().join("work.db")).await;
        let (h, p) = shared(
            &e,
            TreeMode::Worktree,
            Policy {
                ci: Some((db.clone(), MatrixGate::default())),
                ..Policy::default()
            },
            None,
        );
        let b = base(&e).await;
        for (i, file) in ["test/affected.toml", "test/frozen.toml", "test/flaky.toml"]
            .iter()
            .enumerate()
        {
            let t = h
                .task_worktree(&e.repo, "r1", &format!("p{i}"), &b)
                .await
                .unwrap();
            commit(&e, &t, file, "# no rows\n").await;
            accept_all(&h, &e, &t, &p.marks).await;
            let g = h.merge_gate(&e.repo, &t).await.unwrap();
            assert!(matches!(g, Gate::Ask(_)), "{file}: {g:?}");
        }
        // the base's frozen rows, not the tip's
        let t = h.task_worktree(&e.repo, "r1", "q", &b).await.unwrap();
        commit(
            &e,
            &t,
            "test/frozen.toml",
            "[[row]]\nfile = \"test/unit/x-test.el\"\ntests = [\"x/one\", \"x/two\"]\n",
        )
        .await;
        let tip =
            crate::orch::policy::Policy::at(&e.repo, &t.branch, &vordr::pack::Pack::default())
                .await
                .unwrap();
        assert_eq!(
            tip.frozen,
            vec![crate::orch::policy::Frozen {
                file: "test/unit/x-test.el".into(),
                tests: vec!["x/one".into(), "x/two".into()],
            }],
            "the tip's own row read at the tip"
        );
        let base_side = crate::orch::policy::Policy::at(&e.repo, &b, &vordr::pack::Pack::default())
            .await
            .unwrap();
        assert!(base_side.frozen.is_empty(), "{:?}", base_side.frozen);
    })
}

#[test]
fn protected_config_change_refused() {
    saman::block_on_current(async move {
        let e = env().await;
        let (h, p) = shared(&e, TreeMode::Worktree, Policy::default(), None);
        let t = h
            .task_worktree(&e.repo, "r1", "t1", &base(&e).await)
            .await
            .unwrap();
        commit(&e, &t, ".claude/settings.json", "{}\n").await;
        accept_all(&h, &e, &t, &p.marks).await;
        match h.merge_gate(&e.repo, &t).await.unwrap() {
            Gate::Never(why) => assert!(why.contains(".claude/settings.json"), "{why}"),
            g => panic!("{g:?}"),
        }
    })
}

/// The empty `.envrc` and `mise.toml` the sandbox makes to pin them must not reach the user's checkout: a branch that
/// adds one (or really edits it) is refused at the gate, with the path on the card.
#[test]
fn a_protected_file_stub_in_the_branch_is_refused() {
    saman::block_on_current(async move {
        let e = env().await;
        let (h, p) = shared(&e, TreeMode::Worktree, Policy::default(), None);
        let t = h
            .task_worktree(&e.repo, "r1", "t1", &base(&e).await)
            .await
            .unwrap();
        commit(&e, &t, ".envrc", "").await;
        commit(&e, &t, "src/a.rs", "fn a() {}\n").await;
        accept_all(&h, &e, &t, &p.marks).await;
        match h.merge_gate(&e.repo, &t).await.unwrap() {
            Gate::Never(why) => assert!(why.contains(".envrc") && !why.contains("a.rs"), "{why}"),
            g => panic!("{g:?}"),
        }
    })
}

/// Make a FIFO at P.
fn mkfifo(p: &Path) {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(p.as_os_str().as_bytes()).unwrap();
    // SAFETY: a valid NUL-terminated path.
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
}

/// Pattern D with a hang guard (a pass never waits; only a reader that blocks meets it).  A snapshot tree's `.git` is
/// the agent's: a FIFO it leaves where a ref file belongs (the branch's loose ref, `packed-refs`) is refused at once,
/// never read, so neither the tip's read nor a task asked for again blocks the hub.
#[test]
fn a_fifo_at_a_ref_file_never_blocks_the_hub() {
    saman::entry(|b2| {
        let (tx, rx) = std::sync::mpsc::channel();
        saman::spawn_thread("ratatoskr:tests", move |b| {
            let e = env_in(b);
            let (h, _) = shared_unstarted(&e, TreeMode::Snapshot, Policy::default(), None);
            let rt = saman::Executor::new(1).unwrap();
            // the owners run on the runtime this row makes
            let owners = saman::tree::Tree::strict("test-git", saman::tree::Mode::Together);
            rt.block_on(async { h.start(&owners) });
            let a = rt
                .block_on(h.task_worktree(&e.repo, "r1", "a", &base_in(b, &e)))
                .unwrap();
            let dot = a.path.join(".git");
            let loose = dot.join("refs/heads").join(&a.branch);
            annall::done(eitri::fs::remove_file(b, &loose), "std::fs::remove_file");
            mkfifo(&loose);
            let tip = snapshot_tip(b, &a.path, &a.branch);
            eitri::fs::remove_file(b, &loose).unwrap();
            annall::done(
                eitri::fs::remove_file(b, dot.join("packed-refs")),
                "std::fs::remove_file",
            );
            mkfifo(&dot.join("packed-refs"));
            let packed = snapshot_tip(b, &a.path, &a.branch);
            // whatever it answers (the branch is gone, so the tree is made again), it answers
            annall::done(
                rt.block_on(h.task_worktree(&e.repo, "r1", "a", &base_in(b, &e))),
                "tests",
            );
            tx.send((tip, packed)).unwrap();
        })
        .unwrap();
        let got = saman::recv_timeout(b2, &rx, Duration::from_secs(60))
            .expect("a FIFO at a ref file blocked the hub's read");
        assert_eq!(got, (None, None));
    })
    .unwrap();
}

/// A snapshot task asked for again (a review begins, a mark is made) is the same tree: the agent's commits survive,
/// and its branch, which is not in the trusted repository yet, is found in the tree's own `.git`.  A manager's trial
/// merge of snapshot workers imports their branches first.
#[test]
fn a_snapshot_task_is_not_remade_and_its_branch_is_imported_for_a_trial() {
    saman::block_on_current(async move {
        let e = env().await;
        let (h, _) = shared(&e, TreeMode::Snapshot, Policy::default(), None);
        let a = h
            .task_worktree(&e.repo, "r1", "a", &base(&e).await)
            .await
            .unwrap();
        commit(&e, &a, "a.txt", "A\n").await;
        let again = h
            .task_worktree(&e.repo, "r1", "a", &base(&e).await)
            .await
            .unwrap();
        assert_eq!(again, a);
        assert!(
            eitri::fs::is_file_async(&a.path.join("a.txt")).await,
            "the agent's work was reset"
        );
        let b = h
            .task_worktree(&e.repo, "r1", "b", &base(&e).await)
            .await
            .unwrap();
        commit(&e, &b, "b.txt", "B\n").await;
        assert!(
            h.trial_merge(&e.repo, std::slice::from_ref(&a.branch))
                .await
                .is_err(),
            "a snapshot branch is not in the repository before it is imported"
        );
        for t in [&a, &b] {
            h.import(&e.repo, t).await.unwrap();
        }
        let r = h
            .trial_merge(&e.repo, &[a.branch.clone(), b.branch.clone()])
            .await
            .unwrap();
        assert!(r.clean, "{r:?}");
        // the source repository got the two branches and nothing else
        assert_eq!(sh(&e.home, &e.repo, &["status", "--porcelain"]).await, "");
    })
}

#[test]
fn a_runs_tasks_made_at_once_share_one_store() {
    saman::block_on_current(async move {
        // the runner starts a run's ready tasks together: the first ones each cloned the store, and all but one failed
        let e = env().await;
        let (h, _) = shared(&e, TreeMode::Snapshot, Policy::default(), None);
        let b = base(&e).await;
        let (t1, t2, t3) = tokio::join!(
            h.task_worktree(&e.repo, "r1", "1", &b),
            h.task_worktree(&e.repo, "r1", "2", &b),
            h.task_worktree(&e.repo, "r1", "3", &b),
        );
        for t in [t1, t2, t3] {
            let t = t.unwrap();
            assert!(
                eitri::fs::is_file_async(&t.path.join("x.txt")).await,
                "{t:?}"
            );
        }
    })
}

/// Pattern D: a task's tree holds what its base reaches and nothing else of the user's repository: a branch that was
/// never pushed, a tag, a stash and an object that no ref holds are not in it, by name or by id.
#[test]
fn a_snapshot_tree_holds_the_history_of_its_base_only() {
    saman::block_on_current(async move {
        let e = env().await;
        let git = async |args: &[&str]| sh(&e.home, &e.repo, args).await.trim().to_owned();
        let start = base(&e).await;
        let main = git(&["symbolic-ref", "--short", "HEAD"]).await;
        let write = async |name: &str, text: &str| {
            eitri::fs::write_async(e.repo.join(name), text.to_owned())
                .await
                .unwrap();
        };
        // a branch of its own, with a tag on it
        git(&["checkout", "-q", "-b", "private"]).await;
        write("secret.txt", "unpushed\n").await;
        git(&["add", "secret.txt"]).await;
        git(&["commit", "-qm", "private"]).await;
        git(&["tag", "marked"]).await;
        let branched = git(&["rev-parse", "HEAD:secret.txt"]).await;
        git(&["checkout", "-q", &main]).await;
        // a stash, and an object that only the database has
        write("stashed.txt", "stashed\n").await;
        git(&["add", "stashed.txt"]).await;
        let stashed = git(&["rev-parse", ":stashed.txt"]).await;
        git(&["stash", "push", "-q"]).await;
        write("loose.txt", "never committed\n").await;
        let loose = git(&["hash-object", "-w", "loose.txt"]).await;
        let (h, _) = shared(&e, TreeMode::Snapshot, Policy::default(), None);
        let w = h.task_worktree(&e.repo, "r1", "t1", &start).await.unwrap();
        let inside = async |args: &[&str]| super::super::tick::git(&w.path, args).await;
        assert_eq!(inside(&["rev-parse", "HEAD"]).await.unwrap(), start);
        for id in [&branched, &stashed, &loose] {
            assert!(inside(&["cat-file", "-e", id]).await.is_err(), "{id}");
        }
        let refs = inside(&["for-each-ref", "--format=%(refname)"])
            .await
            .unwrap();
        assert_eq!(refs, format!("refs/heads/{}", w.branch));
        assert!(!eitri::fs::present_async(&w.path.join(".git/FETCH_HEAD")).await);
    })
}

#[test]
fn a_rebuilt_snapshot_trees_base_is_read_against_the_repository_now() {
    saman::block_on_current(async move {
        let e = env().await;
        sh(&e.home, &e.repo, &["branch", "integ", "HEAD"]).await;
        let (h, _) = shared(&e, TreeMode::Snapshot, Policy::default(), None);
        let w = h
            .task_worktree(&e.repo, "m1", "w1", &base(&e).await)
            .await
            .unwrap();
        commit(&e, &w, "a.txt", "A\n").await;
        let tip = sh(&e.home, &w.path, &["rev-parse", "HEAD"])
            .await
            .trim()
            .to_owned();
        // the manager merged the worker: the repository's integration branch is at the worker's tip
        h.import(&e.repo, &w).await.unwrap();
        sh(&e.home, &e.repo, &["branch", "-f", "integ", &w.branch]).await;
        // the tree has no copy of the integration branch to read a merge-base from
        assert!(
            super::super::tick::git(&w.path, &["merge-base", &w.branch, "integ"])
                .await
                .is_err()
        );
        let got = h
            .rebuilt_base(&e.repo, &w.path, &w.branch, "integ")
            .await
            .unwrap();
        assert_eq!(got, tip);
        assert_eq!(sh(&e.home, &e.repo, &["status", "--porcelain"]).await, "");
    })
}

#[test]
fn tip_moved_after_check_refused() {
    saman::block_on_current(async move {
        let e = env().await;
        let (h, p) = shared(&e, TreeMode::Worktree, Policy::default(), None);
        let t = h
            .task_worktree(&e.repo, "r1", "t1", &base(&e).await)
            .await
            .unwrap();
        commit(&e, &t, "src/a.rs", "fn a() {}\n").await;
        // not accepted yet: waits
        assert!(matches!(
            h.merge_gate(&e.repo, &t).await.unwrap(),
            Gate::Never(_)
        ));
        accept_all(&h, &e, &t, &p.marks).await;
        assert_eq!(h.merge_gate(&e.repo, &t).await.unwrap(), Gate::Allow);
        commit(&e, &t, "src/b.rs", "fn b() {}\n").await;
        let r = h.merge(&e.repo, &t).await.unwrap_err();
        assert!(r.stderr.contains("moved"), "{r:?}");
        // the new diff is not accepted against its hash, and the old acceptance of a.rs does not cover b.rs
        assert!(matches!(
            h.merge_gate(&e.repo, &t).await.unwrap(),
            Gate::Never(_)
        ));
        accept_all(&h, &e, &t, &p.marks).await;
        assert_eq!(h.merge_gate(&e.repo, &t).await.unwrap(), Gate::Allow);
        assert_eq!(h.merge(&e.repo, &t).await.unwrap(), MergeOutcome::Merged);
        assert!(eitri::fs::present_async(&e.repo.join("src/b.rs")).await);
    })
}

/// The gates judge the tip the merge gate checked (`checked_tip`), and the merge takes it only when it is the one they
/// judged: a tip the gates read in between (commit T2, reset to T1) never merges as T1's verdict.
#[test]
fn the_merge_takes_only_the_tip_the_gates_judged() {
    saman::block_on_current(async move {
        let e = env().await;
        let (h, p) = shared(&e, TreeMode::Worktree, Policy::default(), None);
        let t = h
            .task_worktree(&e.repo, "r1", "t1", &base(&e).await)
            .await
            .unwrap();
        commit(&e, &t, "src/a.rs", "fn a() {}\n").await;
        accept_all(&h, &e, &t, &p.marks).await;
        assert_eq!(h.merge_gate(&e.repo, &t).await.unwrap(), Gate::Allow);
        let t1 = sh(&e.home, &t.path, &["rev-parse", "HEAD"])
            .await
            .trim()
            .to_owned();
        assert_eq!(h.checked_tip(&t.branch), Some(t1.clone()));
        let r = h
            .merge_with(&e.repo, &t, None, Some(&base(&e).await))
            .await
            .unwrap_err();
        assert!(r.stderr.contains("judged"), "{r:?}");
        assert_eq!(
            h.merge_with(&e.repo, &t, None, Some(&t1)).await.unwrap(),
            MergeOutcome::Merged
        );
    })
}

/// Catches: a trial merge or a merge that answers a line of a file in conflict. An agent gets both answers, and the file
/// may be one that the user keeps private.
#[test]
fn a_conflict_answers_file_names_and_no_line_of_them() {
    saman::block_on_current(async move {
        let e = env().await;
        let (h, p) = shared(&e, TreeMode::Worktree, Policy::default(), None);
        let b = base(&e).await;
        let a = h.task_worktree(&e.repo, "r1", "a", &b).await.unwrap();
        let c = h.task_worktree(&e.repo, "r1", "c", &b).await.unwrap();
        commit(&e, &a, "x.txt", "Zq7Mark-a\n").await;
        commit(&e, &c, "x.txt", "Zq7Mark-c\n").await;
        let both = [a.branch.clone(), c.branch.clone()];
        let r = h.trial_merge(&e.repo, &both).await.unwrap();
        assert_eq!(r.conflicts, [PathBuf::from("x.txt")]);
        assert!(!format!("{r:?}").contains("Zq7Mark"), "{r:?}");

        let job = a.path.with_file_name("_job");
        // a job's branch is made when the job starts; its tree only checks it out
        sh(&e.home, &e.repo, &["branch", "job/x", &b]).await;
        h.branch_tree(&e.repo, "job/x", &job).await.unwrap();
        let mut said = Vec::new();
        for tree in [&a, &c] {
            // the gate clears a tip only when its files are accepted
            accept_all(&h, &e, tree, &p.marks).await;
            said.push(format!("{:?}", h.merge_gate(&e.repo, tree).await.unwrap()));
            let merged = h.merge_into(&job, tree, None, None).await.unwrap();
            said.push(format!("{merged:?}"));
        }
        assert!(said[3].starts_with("Conflict"), "{said:?}");
        assert!(!said.concat().contains("Zq7Mark"), "{said:?}");
    })
}

#[test]
fn trial_shows_conflicts() {
    saman::block_on_current(async move {
        let e = env().await;
        let h = hub(&e, TreeMode::Worktree, Policy::default(), None);
        let b = base(&e).await;
        let a = h.task_worktree(&e.repo, "r1", "a", &b).await.unwrap();
        let c = h.task_worktree(&e.repo, "r1", "c", &b).await.unwrap();
        let d = h.task_worktree(&e.repo, "r1", "d", &b).await.unwrap();
        commit(&e, &a, "x.txt", "one\nA\nthree\n").await;
        commit(&e, &c, "x.txt", "one\nC\nthree\n").await;
        commit(&e, &d, "y.txt", "y\n").await;
        let r = h
            .trial_merge(&e.repo, &[a.branch.clone(), c.branch.clone()])
            .await
            .unwrap();
        assert!(!r.clean);
        assert_eq!(r.conflicts, vec![PathBuf::from("x.txt")]);
        let r = h
            .trial_merge(&e.repo, &[a.branch.clone(), d.branch.clone()])
            .await
            .unwrap();
        assert!(r.clean && r.conflicts.is_empty());
        // the scratch worktree is gone and the repo untouched
        assert!(
            !sh(&e.home, &e.repo, &["worktree", "list"])
                .await
                .contains(".trial")
        );
        assert_eq!(sh(&e.home, &e.repo, &["status", "--porcelain"]).await, "");
    })
}

#[test]
fn snapshot_bundle_fsck() {
    saman::block_on_current(async move {
        let e = env().await;
        let (h, p) = shared(&e, TreeMode::Snapshot, Policy::default(), None);
        let b = base(&e).await;
        let t = h.task_worktree(&e.repo, "r1", "t1", &b).await.unwrap();
        assert_eq!(t.mode, TreeMode::Snapshot);
        assert!(eitri::fs::present_async(&t.path.join("x.txt")).await);
        commit(&e, &t, "src/a.rs", "fn a() {}\n").await;
        h.write_bundle(&t, true).await.unwrap();
        // the gate reads the trusted repository only: the branch is imported, the folder is never looked at
        accept_all(&h, &e, &t, &p.marks).await;
        assert_eq!(h.merge_gate(&e.repo, &t).await.unwrap(), Gate::Allow);
        sh(
            &e.home,
            &e.repo,
            &["rev-parse", "--verify", &format!("refs/heads/{}", t.branch)],
        )
        .await;
        // a damaged bundle is refused and no ref is written
        let t2 = h.task_worktree(&e.repo, "r1", "t2", &b).await.unwrap();
        commit(
            &e,
            &t2,
            "src/b.rs",
            "fn b() { /* padding padding padding */ }\n",
        )
        .await;
        let bundle = h.write_bundle(&t2, true).await.unwrap();
        let mut bytes = eitri::fs::read_async(&bundle).await.unwrap();
        let n = bytes.len();
        bytes[n - 5] ^= 0xff;
        eitri::fs::write_async(&bundle, bytes).await.unwrap();
        assert!(h.inspect(&e.repo, &t2).await.is_err());
        let missing = crate::proc::Command::new("git")
            .args([
                "rev-parse",
                "--verify",
                "-q",
                &format!("refs/heads/{}", t2.branch),
            ])
            .current_dir(&e.repo)
            .env(stig::HOME_VAR, &e.home)
            .status_async()
            .await
            .unwrap();
        assert!(!missing.success());
    })
}

#[test]
fn no_plain_git_in_a_ledger_folder() {
    saman::block_on_current(async move {
        let e = env().await;
        let dir = tempfile::tempdir().unwrap();
        let at = dir.path().to_path_buf();
        let (store, db) = crate::clock::blocking(move |b| crate::runtime_db::open(b, &at))
            .await
            .unwrap()
            .unwrap();
        let h = hub(&e, TreeMode::Snapshot, Policy::default(), Some(db));
        let t = h
            .task_worktree(&e.repo, "r1", "t1", &base(&e).await)
            .await
            .unwrap();
        commit(&e, &t, "src/a.rs", "fn a() {}\n").await;
        assert!(
            h.write_bundle(&t, false).await.is_ok(),
            "an untouched folder"
        );
        h.touch(&t.path).await.unwrap();
        let r = h.write_bundle(&t, false).await.unwrap_err();
        assert!(r.stderr.contains("sandboxed"), "{r:?}");
        assert!(h.write_bundle(&t, true).await.is_ok());
        crate::clock::blocking(move |_b| store.shutdown())
            .await
            .unwrap();
    })
}

#[test]
fn hunks_give_the_lines_a_diff_touches() {
    let text = "diff --git a/x.txt b/x.txt\n--- a/x.txt\n+++ b/x.txt\n@@ -2 +2,2 @@\n-two\n+2\n+2b\n\
                @@ -9,2 +10,0 @@\n--- not a header\n-a\n-b\n\
                diff --git a/gone.rs b/gone.rs\n--- a/gone.rs\n+++ /dev/null\n@@ -1,3 +0,0 @@\n-a\n-b\n-c\n";
    let r = parse_ranges(text);
    assert_eq!(r["x.txt"], vec![(2, 4), (9, 11)]);
    assert_eq!(r["gone.rs"], vec![(1, 4)]);
}

#[test]
fn two_tasks_in_review_on_one_file_clash_with_their_lines() {
    saman::block_on_current(async move {
        use crate::runner::clash::{self, Rule};
        let e = env().await;
        let h = hub(&e, TreeMode::Worktree, Policy::default(), None);
        let b = base(&e).await;
        let t1 = h.task_worktree(&e.repo, "r1", "t1", &b).await.unwrap();
        let t2 = h.task_worktree(&e.repo, "r1", "t2", &b).await.unwrap();
        commit(&e, &t1, "x.txt", "one\n2 by t1\nthree\n").await;
        commit(&e, &t2, "x.txt", "one\n2 by t2\nthree\nfour\n").await;
        let d1 = h.diffs(&e.repo, &t1).await.unwrap();
        let d2 = h.diffs(&e.repo, &t2).await.unwrap();
        assert_eq!(d1["x.txt"].ranges, vec![(2, 3)]);
        assert_eq!(d2["x.txt"].ranges, vec![(2, 3), (4, 5)]);
        let task = |id: &str, n: i64| clash::RunTask {
            id: id.into(),
            n,
            status: "in-review".into(),
            agent: None,
            head: Some(format!("h{n}")),
        };
        let run = clash::RunState {
            status: "running".into(),
            tasks: vec![task("t1", 1), task("t2", 2)],
            sessions: vec![],
            carded: Default::default(),
            settled_subjects: Default::default(),
            open_clash_tasks: Default::default(),
            predictions: vec![],
        };
        let mut index = clash::DiffIndex::new();
        index.insert("t1".into(), d1);
        index.insert("t2".into(), d2);
        let found = clash::scan(&run, &[], &index);
        assert!(
            found.iter().any(|c| c.rule == Rule::Overlap
                && c.key == "overlap:1:2"
                && c.files == vec!["x.txt".to_string()]),
            "{found:?}"
        );
    })
}

#[test]
fn a_ci_card_answered_yes_clears_and_merges_and_unanswered_does_not() {
    saman::block_on_current(async move {
        let e = env().await;
        let dbdir = tempfile::tempdir().unwrap();
        let db = store_at(dbdir.path().join("work.db")).await;
        let (h, p) = shared(
            &e,
            TreeMode::Worktree,
            Policy {
                ci: Some((db, MatrixGate::default())),
                ..Policy::default()
            },
            None,
        );
        let b = base(&e).await;
        let yes = h.task_worktree(&e.repo, "r1", "t1", &b).await.unwrap();
        commit(&e, &yes, ".github/workflows/ci.yml", "on: push\n").await;
        accept_all(&h, &e, &yes, &p.marks).await;
        assert!(matches!(
            h.merge_gate(&e.repo, &yes).await.unwrap(),
            Gate::Ask(_)
        ));
        // the card is still open: nothing merges
        let r = RunGit::merge_into(&h, &e.repo, &yes, None, None)
            .await
            .unwrap_err();
        assert!(r.stderr.contains("not cleared"), "{r:?}");
        assert!(!eitri::fs::present_async(&e.repo.join(".github/workflows/ci.yml")).await);
        // answered yes: the branch is cleared and exactly that tip merges
        RunGit::clear_gate(&h, &yes.branch);
        assert_eq!(
            RunGit::merge_into(&h, &e.repo, &yes, None, None)
                .await
                .unwrap(),
            MergeOutcome::Merged
        );
        assert!(eitri::fs::present_async(&e.repo.join(".github/workflows/ci.yml")).await);
        // another task whose card is answered no (never cleared) does not merge, however often it is tried
        let no = h.task_worktree(&e.repo, "r1", "t2", &b).await.unwrap();
        commit(&e, &no, "Makefile", "all:\n").await;
        accept_all(&h, &e, &no, &p.marks).await;
        assert!(matches!(
            h.merge_gate(&e.repo, &no).await.unwrap(),
            Gate::Ask(_)
        ));
        for _ in 0..2 {
            assert!(
                RunGit::merge_into(&h, &e.repo, &no, None, None)
                    .await
                    .is_err()
            );
        }
        assert!(!eitri::fs::present_async(&e.repo.join("Makefile")).await);
    })
}

#[test]
fn prepare_writes_a_snapshot_tasks_bundle_and_only_that() {
    saman::block_on_current(async move {
        let e = env().await;
        let h = hub(&e, TreeMode::Snapshot, Policy::default(), None);
        let b = base(&e).await;
        let t = h.task_worktree(&e.repo, "r1", "t1", &b).await.unwrap();
        commit(&e, &t, "src/a.rs", "fn a() {}\n").await;
        let bundle = HubGit::bundle_path(&t);
        assert!(bundle.to_string_lossy().ends_with("1.bundle"), "{bundle:?}");
        assert!(!eitri::fs::present_async(&bundle).await);
        RunGit::ready_tree(&h, &t).await.unwrap();
        assert!(eitri::fs::present_async(&bundle).await);
        // the trusted repository verifies it: its prerequisite is there
        sh(
            &e.home,
            &e.repo,
            &["bundle", "verify", "-q", &bundle.to_string_lossy()],
        )
        .await;
        // a worktree-mode task has no bundle
        let h2 = hub(&e, TreeMode::Worktree, Policy::default(), None);
        let w = h2.task_worktree(&e.repo, "r2", "t1", &b).await.unwrap();
        RunGit::ready_tree(&h2, &w).await.unwrap();
        assert!(!eitri::fs::present_async(&HubGit::bundle_path(&w)).await);
    })
}
