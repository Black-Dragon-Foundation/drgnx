//! The flake register's feed of a recorded run: how many green runs prove a fix is the lane's project's own choice.
//! test-pattern: D (a temp repository and work.db; git through the hub's own process seam).

use super::*;
use crate::records::fixture::{Fix, fixed};
use std::path::{Path, PathBuf};
use vordr::facts::Facts;

const TEST: &str = "norn::x::y";
const TASK: &str = "task:/p#1";

fn git(b: &saman::Blocking, dir: &Path, args: &[&str]) -> String {
    let out = crate::proc::Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .output(b)
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// A repository with one commit in DIR: its folder and the commit.
async fn repo(dir: &Path) -> (PathBuf, String) {
    let r = dir.join("repo");
    crate::clock::blocking(move |b| {
        eitri::fs::create_dir_all(b, &r).unwrap();
        git(b, &r, &["init", "-q", "-b", "main"]);
        eitri::fs::write(b, r.join("a.txt"), "a\n").unwrap();
        git(b, &r, &["add", "-A"]);
        git(b, &r, &["commit", "-q", "-m", "one"]);
        let head = git(b, &r, &["rev-parse", "HEAD"]);
        (r, head)
    })
    .await
    .unwrap()
}

/// The lane of [`TASK`] works in R, and the flake [`TEST`] was fixed at COMMIT.
async fn fixed_flake(f: &Fix, r: &Path, commit: &str) {
    let plan = crate::records::adopt::tests::adopted(
        f,
        "docs/plans/drgnx/w.md",
        crate::records::adopt::tests::SMALL,
    )
    .await;
    let put = norn::write::lanes::LanePut {
        plan: crate::records::adopt::tests::head_id(f, &plan).await,
        name: "A".into(),
        branch: Some("main".into()),
        worktree: Some(r.to_string_lossy().into_owned()),
        base: Some("main".into()),
        current: Some(TASK.into()),
        ..Default::default()
    };
    let commit = commit.to_owned();
    f.db.write(hub(), move |tx| {
        norn::write::lanes::put(tx, put)?;
        flakes::failed(tx, TEST, "j0")?;
        flakes::own(tx, TEST, "s1")?;
        flakes::fixed(tx, TEST, &commit)?;
        Ok(())
    })
    .await
    .unwrap();
}

/// The green run JOB of [`TASK`], in which [`TEST`] passed.
fn green(job: &str) -> Evidence {
    Evidence {
        kind: "green".into(),
        task: TASK.into(),
        job: job.into(),
        facts: Facts {
            tree_key: "t1".into(),
            env_stamp: "e".into(),
            platform: "p".into(),
            selector: "s".into(),
        },
        rows: vordr::rows::parse("test norn::x::y ... ok\n"),
        truncated: false,
        at: 1.0,
        note: None,
    }
}

async fn project_file(f: &Fix, r: &Path, text: &str) {
    let dir = r.join(".drgnx");
    eitri::fs::create_dir_all_async(&dir).await.unwrap();
    eitri::fs::write_async(dir.join("settings.toml"), text)
        .await
        .unwrap();
    f.settings.refresh().await;
}

async fn flake(f: &Fix) -> (&'static str, u32) {
    let all = f.db.read(|c| Ok(flakes::list(c)?)).await.unwrap();
    (all[0].state.word(), all[0].greens)
}

/// Catches: a proof counted by the number of no project. One green run proves the fix, because the project's file says one
/// (the shipped number is three); while the file cannot be read, a green run counts for nothing and the error is told.
#[test]
fn a_flakes_proof_takes_the_runs_its_own_project_says() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let (r, commit) = repo(f._dir.path()).await;
        fixed_flake(&f, &r, &commit).await;
        project_file(&f, &r, "work.flake-proof-runs = \"one\"\n").await;
        let e = on_evidence(&f.db, &green("j1"), &f.settings)
            .await
            .unwrap_err();
        assert!(e.to_string().contains("settings.toml"), "{e}");
        assert_eq!(flake(&f).await, ("fixed", 0));
        project_file(&f, &r, "work.flake-proof-runs = 1\n").await;
        on_evidence(&f.db, &green("j2"), &f.settings).await.unwrap();
        assert_eq!(flake(&f).await, ("proved", 1));
    })
}
