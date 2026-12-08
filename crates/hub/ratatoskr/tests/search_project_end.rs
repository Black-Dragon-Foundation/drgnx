//! A project's end (hub supervisor S3): one place ends a project and awaits its store's close, so a reopen of the same
//! file never meets the old connection, whoever still holds a clone of the old project.
//!
//! The project and its store are the real ones; tier 2 is not started, so nothing else runs on the store.
//!
//! test-pattern: pure (D): `Project::close` returns when the store's thread has ended; every step follows the one
//! before it, with no clock and no timeout.
#![cfg(feature = "test-hooks")]

use ratatoskr::search::caches::Caches;
use ratatoskr::search::project::{Project, ProjectSpec};
use std::path::{Path, PathBuf};
use std::sync::Arc;

fn git(dir: &Path, args: &[&str]) {
    let st = ratatoskr::proc::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .status()
        .unwrap();
    assert!(st.success(), "git {args:?}");
}

/// HOME/src/p: a repo of one file, committed.
fn repo(home: &Path) -> PathBuf {
    let root = home.join("src/p");
    std::fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    eitri::fs::write(root.join("a.el"), "(defun a-run () \"Run a.\" 1)\n").unwrap();
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-q", "-m", "one"]);
    root
}

async fn open(home: &Path, state: &Path, root: &Path) -> Project {
    Project::open(ProjectSpec {
        door: norn::project::Door::in_dir(state),
        root: root.to_path_buf(),
        caches: Caches::new(state),
        state: state.to_path_buf(),
        home: home.to_path_buf(),
        config_dir: home.join(".config/drgnx"),
        parsers: ratatoskr::parse_worker::test_parsers(),
        config: hrafn::Config::default(),
        embedders: Vec::new(),
        power_root: home.join("power"),
        base: None,
        test_permits: Some(Arc::new(tokio::sync::Semaphore::new(1))),
    })
    .await
    .unwrap()
}

/// [D] The hub ends a project (a reinstall, a delete, a replace) while another task still holds a clone of it: when `close`
/// returns the old store answers nothing, and the project opened on the same file next has the only connection and works.
/// A second `close` of the old project finds nothing to do and leaves the new one alone.
#[test]
fn ending_a_project_closes_its_store_under_a_held_clone_before_a_reopen() {
    saman::block_on_current(async move {
        let (home, state) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let root = repo(home.path());
        let first = Arc::new(open(home.path(), state.path(), &root).await);
        let held = first.clone();
        assert!(!held.store().is_closed(), "open before the end");
        first.close().await;
        assert!(held.store().is_closed(), "the held clone's store ended");
        assert!(
            held.store().meta_get("k").await.is_err(),
            "the held clone answers nothing"
        );
        let again = open(home.path(), state.path(), &root).await;
        assert!(
            !again.store().is_closed(),
            "the new project has a live store"
        );
        assert!(again.store().meta_get("k").await.is_ok());
        first.close().await;
        assert!(
            !again.store().is_closed(),
            "ending the old project again never ends the new one"
        );
    })
}
