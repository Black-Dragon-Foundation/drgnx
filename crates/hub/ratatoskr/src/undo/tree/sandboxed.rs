//! A commit in an agent's tree inside a real Gleipnir child (pattern C: the child's exit is what each test waits for,
//! then the ref files are read).  The sandbox is a hard requirement, so these are the sandbox lane's (`#[ignore]`,
//! run with `-- --ignored` in a `ctr.sh --sandbox` container after `cargo build -p ratatoskr --bin ratatoskr`,
//! whose binary is the sandbox's helper).  Fixtures live under /tmp/glp-XXXXXX, which is HOME and the runtime dir.

use super::*;
use gleipnir::{Sandbox, Tier};
use runstav::paths::Env;

struct Fx {
    _dir: tempfile::TempDir,
    b: PathBuf,
}

impl Fx {
    fn new(b2: &saman::Blocking) -> Fx {
        let dir = tempfile::Builder::new()
            .prefix("glp-")
            .tempdir_in("/tmp")
            .unwrap();
        let b = eitri::fs::canonicalize(b2, dir.path()).unwrap();
        for d in ["home", "run", "t"] {
            eitri::fs::create_dir_all(b2, b.join(d)).unwrap();
        }
        Fx { _dir: dir, b }
    }

    fn p(&self, rel: &str) -> PathBuf {
        self.b.join(rel)
    }

    fn env(&self) -> Env {
        let s = |rel: &str| self.p(rel).to_str().unwrap().to_owned();
        Env::new(
            &[
                (stig::HOME_VAR, &s("home")),
                (stig::SYSTEM_RUNTIME_VAR, &s("run")),
                ("TMPDIR", &s("t")),
                ("PATH", "/usr/bin:/bin"),
            ],
            rustix::process::geteuid().as_raw(),
        )
    }

    /// A repository at REL with `a.txt` committed (one blocking hop).
    async fn repo(&self, rel: &str) -> PathBuf {
        let d = self.p(rel);
        crate::clock::blocking(move |b| {
            eitri::fs::create_dir_all(b, &d).unwrap();
            git(b, &d, &["init", "-q", "-b", "main"]);
            eitri::fs::write(b, d.join("a.txt"), "one").unwrap();
            git(b, &d, &["add", "a.txt"]);
            git(b, &d, &["commit", "-q", "-m", "base"]);
            d
        })
        .await
        .unwrap()
    }
}

/// [`git`] from async code: one blocking hop.
async fn git_on(dir: &Path, args: &[&str]) -> String {
    let dir = dir.to_owned();
    let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
    crate::clock::blocking(move |b| {
        git(
            b,
            &dir,
            &args.iter().map(String::as_str).collect::<Vec<_>>(),
        )
    })
    .await
    .unwrap()
}

/// The commit WT's `HEAD` names (one blocking hop: it reads the ref files).
async fn head_at(wt: &Path) -> Option<String> {
    let wt = wt.to_owned();
    crate::clock::blocking(move |b| snapshot::head_of(b, &wt))
        .await
        .unwrap()
}

fn git(b: &saman::Blocking, dir: &Path, args: &[&str]) -> String {
    let out = crate::proc::Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output(b)
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// The full tier, its helper this build's `ratatoskr` (in the test build's profile folder).
fn sandbox(b: &saman::Blocking) -> Sandbox {
    let bin = skuld::workspace_bin("ratatoskr", None, None);
    assert!(
        eitri::fs::present(b, &bin),
        "build the ratatoskr binary first: {}",
        bin.display()
    );
    Sandbox::detect(b, Tier::Full, crate::sandbox::helper_at(&bin), None)
        .unwrap_or_else(|r| panic!("the full tier is not usable here: {r}"))
}

/// A finished worker's tree (no session row: nothing of its launch is read) committed inside the sandbox: one forward
/// commit with the subject, read from the ref files, and the launch made the session's own folder.
#[test]
#[ignore = "the sandbox lane: a real Gleipnir child"]
fn commit_runs_inside_the_sandbox() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let fx = Fx::new(b);
            let wt = fx.repo("wt").await;
            eitri::fs::write_async(wt.join("a.txt"), "two")
                .await
                .unwrap();
            let (sb, env) = (sandbox(b), fx.env());
            let before = head_at(&wt).await;
            let made = commit_with(
                Some((&sb, &env)),
                "S1",
                &wt,
                &[PathBuf::from("a.txt")],
                "revert to step 3",
            )
            .await
            .unwrap();
            assert!(made.is_some() && made != before, "{made:?}");
            assert_eq!(made, head_at(&wt).await);
            assert_eq!(
                git_on(&wt, &["log", "-1", "--format=%s"]).await,
                "revert to step 3"
            );
            // the worktree's own index matches the commit, the placeholders the sandbox made to pin the absent protected
            // files (`.envrc`, `mise.toml`) went with it, and the commit's index is gone
            assert_eq!(git_on(&wt, &["status", "--porcelain"]).await, "");
            assert!(
                !eitri::fs::present_async(&wt.join(".envrc")).await
                    && !eitri::fs::present_async(&wt.join("mise.toml")).await
            );
            assert!(!eitri::fs::present_async(&wt.join(".git").join(COMMIT_INDEX)).await);
            let dir =
                runstav::paths::session_dir(&env, &runstav::paths::socket_path(b, &env), "S1")
                    .unwrap();
            assert!(eitri::fs::is_dir_async(&dir).await, "{}", dir.display());
        })
    })
    .unwrap();
}

/// The same session's commit for a finished worker: there is no row and no entity to read, and the commit is the same.
#[test]
#[ignore = "the sandbox lane: a real Gleipnir child"]
fn commit_for_a_finished_worker_uses_its_entity() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let fx = Fx::new(b);
            let wt = fx.repo("wt").await;
            eitri::fs::remove_file_async(wt.join("a.txt"))
                .await
                .unwrap();
            eitri::fs::write_async(wt.join("b.txt"), "new")
                .await
                .unwrap();
            let (sb, env) = (sandbox(b), fx.env());
            let paths = [PathBuf::from("a.txt"), PathBuf::from("b.txt")];
            let made = commit_with(Some((&sb, &env)), "S2", &wt, &paths, "revert")
                .await
                .unwrap();
            assert!(made.is_some());
            assert_eq!(git_on(&wt, &["ls-files"]).await, "b.txt");
            assert_eq!(git_on(&wt, &["status", "--porcelain"]).await, "");
            // again after a crash: the deletion is committed already, so neither side has a.txt; nothing to commit, quiet
            let again = commit_with(Some((&sb, &env)), "S2", &wt, &paths, "revert").await;
            assert_eq!(again, Ok(None));
        })
    })
    .unwrap();
}

/// A linked worktree's commit must write the common folder, outside the tree: the sandbox refuses it, the error says
/// so, and the files stand.
#[test]
#[ignore = "the sandbox lane: a real Gleipnir child"]
fn commit_in_a_linked_worktree_is_reported_not_fatal() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let fx = Fx::new(b);
            let main = fx.repo("main").await;
            let lw = fx.p("lw");
            git_on(
                &main,
                &["worktree", "add", "-q", "-b", "side", lw.to_str().unwrap()],
            )
            .await;
            eitri::fs::write_async(lw.join("a.txt"), "changed")
                .await
                .unwrap();
            let (sb, env) = (sandbox(b), fx.env());
            let before = head_at(&lw).await;
            let r = commit_with(
                Some((&sb, &env)),
                "S3",
                &lw,
                &[PathBuf::from("a.txt")],
                "revert",
            )
            .await;
            assert!(r.is_err(), "{r:?}");
            assert_eq!(head_at(&lw).await, before);
            assert_eq!(
                eitri::fs::read_to_string_async(lw.join("a.txt"))
                    .await
                    .unwrap(),
                "changed"
            );
        })
    })
    .unwrap();
}

/// A git that fails (a repository with no commit: HEAD cannot be read): the error carries git's message, and nothing
/// else changed.
#[test]
#[ignore = "the sandbox lane: a real Gleipnir child"]
fn commit_failure_is_reported_not_fatal() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let fx = Fx::new(b);
            let wt = fx.p("wt");
            eitri::fs::create_dir_all_async(&wt).await.unwrap();
            git_on(&wt, &["init", "-q", "-b", "main"]).await;
            eitri::fs::write_async(wt.join("a.txt"), "two")
                .await
                .unwrap();
            let (sb, env) = (sandbox(b), fx.env());
            let r = commit_with(
                Some((&sb, &env)),
                "S4",
                &wt,
                &[PathBuf::from("a.txt")],
                "revert",
            )
            .await;
            let e = r.unwrap_err();
            assert!(e.contains("HEAD"), "{e}");
            assert_eq!(head_at(&wt).await, None);
            assert_eq!(
                eitri::fs::read_to_string_async(wt.join("a.txt"))
                    .await
                    .unwrap(),
                "two"
            );
        })
    })
    .unwrap();
}
