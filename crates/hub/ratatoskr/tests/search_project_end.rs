//! A project's end (hub supervisor S3): one place ends a project and awaits its store's close, so a reopen of the same
//! file never meets the old connection, whoever still holds a clone of the old project.
//!
//! The project and its store are the real ones; tier 2 is not started, so nothing else runs on the store.
//!
//! test-pattern: pure (D): `Project::close` returns when the store's thread has ended; every step follows the one
//! before it, with no clock and no timeout.
#![cfg(feature = "test-hooks")]

use muninn::search::caches::Caches;
use muninn::search::project::{Project, ProjectSpec};
use norn::deny::SharedDeny;
use std::path::{Path, PathBuf};
use std::sync::Arc;

fn git(b: &saman::Blocking, dir: &Path, args: &[&str]) {
    let st = ratatoskr::proc::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .status(b)
        .unwrap();
    assert!(st.success(), "git {args:?}");
}

/// HOME/src/p: a repo of one file, committed.
fn repo(b: &saman::Blocking, home: &Path) -> PathBuf {
    let root = home.join("src/p");
    eitri::fs::create_dir_all(b, &root).unwrap();
    git(b, &root, &["init", "-q", "-b", "main"]);
    eitri::fs::write(b, root.join("a.el"), "(defun a-run () \"Run a.\" 1)\n").unwrap();
    git(b, &root, &["add", "-A"]);
    git(b, &root, &["commit", "-q", "-m", "one"]);
    root
}

async fn open(b: &saman::Blocking, home: &Path, state: &Path, root: &Path) -> Project {
    open_on(b, home, state, root, norn::project::Door::in_dir(b, state)).await
}

/// [`open`] through DOOR: a test that opens the project again holds the door's store, and ends it first (the door is
/// dropped at the end of the open, and a drop on the runtime does not free the file's lease at once).
async fn open_on(
    b: &saman::Blocking,
    home: &Path,
    state: &Path,
    root: &Path,
    door: norn::project::Door,
) -> Project {
    open_judged(
        b,
        home,
        state,
        root,
        Some(urdr::pressure::Limits::never_moved()),
        door,
    )
    .await
}

/// [`open_on`] with the store's pressure judged by LIMITS (none: the real gauge, as a hub has it).
async fn open_judged(
    b: &saman::Blocking,
    home: &Path,
    state: &Path,
    root: &Path,
    limits: Option<urdr::pressure::Limits>,
    door: norn::project::Door,
) -> Project {
    Project::open(ProjectSpec {
        door: Arc::new(door),
        root: root.to_path_buf(),
        caches: Caches::new(state),
        state: state.to_path_buf(),
        deny: SharedDeny::load(b, home, &home.join(".config/drgnx")),
        parsers: ratatoskr::parse_worker::test_parsers(b),
        config: hrafn::Config::default(),
        embedders: Vec::new(),
        power_root: home.join("power"),
        base: None,
        test_permits: Some(Arc::new(tokio::sync::Semaphore::new(1))),
        test_pressure: limits,
    })
    .await
    .unwrap()
}

/// B4: the real gauge. A project of a store with no test limits has its gauge hear its first pass (the reading is the
/// disk's, never asserted), and its end closes the store.
#[test]
fn a_project_under_the_real_pressure_gauge_hears_its_first_pass_and_ends() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (home, state) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let root = repo(b, home.path());
            let door = norn::project::Door::in_dir(b, state.path());
            let p = open_judged(b, home.path(), state.path(), &root, None, door).await;
            p.refresh_now().await.unwrap();
            // the real gauge heard the pass's own events; what it reads is the disk's, so no speed is asserted
            let r = p.store().pressure();
            assert!(
                r.seen_at.is_some(),
                "the store's gauge heard nothing of the pass: {r:?}"
            );
            p.close().await;
            assert!(p.store().is_closed());
        })
    })
    .unwrap()
}

/// [D] The hub ends a project (a reinstall, a delete, a replace) while another task still holds a clone of it: when `close`
/// returns the old store answers nothing, and the project opened on the same file next has the only connection and works.
/// A second `close` of the old project finds nothing to do and leaves the new one alone.
#[test]
fn ending_a_project_closes_its_store_under_a_held_clone_before_a_reopen() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (home, state) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let root = repo(b, home.path());
            // the project table's store, held across the reopen as a hub's is
            let table = norn::store::CoordDb::spawn(b, state.path().join(norn::schema::FILE));
            let door = norn::project::Door::new(table.clone());
            let first = Arc::new(open_on(b, home.path(), state.path(), &root, door).await);
            let held = first.clone();
            assert!(!held.store().is_closed(), "open before the end");
            first.close().await;
            assert!(held.store().is_closed(), "the held clone's store ended");
            assert!(
                held.store().meta_get("k").await.is_err(),
                "the held clone answers nothing"
            );
            // restart is end, then open: the table's writer is joined, so its lease is free for the next open
            table.end(b);
            let again = open(b, home.path(), state.path(), &root).await;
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
    })
    .unwrap()
}

/// [D] A project's end ends its history too: the history's thread is joined when `close` returns, so the file is free for
/// a project opened on it next.
#[test]
fn ending_a_project_ends_its_history() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (home, state) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let root = repo(b, home.path());
            let p = open(b, home.path(), state.path(), &root).await;
            let h = p.history().await.unwrap();
            assert!(h.counts().await.is_ok(), "open before the end");
            p.close().await;
            assert!(
                h.counts().await.is_err(),
                "the project's end ended the history's thread"
            );
        })
    })
    .unwrap()
}

/// The projects the hub ended so far (`__test_projects_ended`).
fn ended(c: &mut crate::support::Client, id: u64) -> u64 {
    c.send(serde_json::json!({"id": id, "method": "__test_projects_ended"}));
    c.answer(id).0["result"]["ended"].as_u64().unwrap()
}

/// A hub with the project at PROJ open (`search/index` opens it).
fn hub_with_open_project(
    b: &saman::Blocking,
    root: &crate::support::Root,
    proj: &Path,
) -> (crate::support::Hub, crate::support::Client) {
    let mut hub = crate::support::Hub::start(b, root, 1);
    let socket = root.socket(b);
    hub.wait_ready(b, &socket);
    let mut c = crate::support::Client::open(b, &socket);
    c.hello(b, &socket);
    c.send(serde_json::json!({"id": 1, "method": "search/index", "params": {"root": proj}}));
    let (a, _) = c.answer(1);
    assert_eq!(
        a["result"]["started"],
        true,
        "{a}\nthe hub's stderr:\n{}\nits log:\n{}",
        hub.stderr_text(b),
        eitri::fs::read_dir(b, root.dir.path().join("s/drgnx/hub/log"))
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| eitri::fs::read_to_string(b, e.path()).unwrap_or_default())
            .collect::<String>()
    );
    (hub, c)
}

/// [D] `search/delete` ends the open project (its store closed and awaited) before the files go: one end, counted after
/// the answer. Without the call the project is only dropped, which asks the thread to stop and waits for nothing.
#[test]
fn a_delete_ends_the_open_project_once() {
    saman::entry(|b| {
        let root = crate::support::Root::new(b);
        let proj = repo(b, &root.dir.path().join("h"));
        let (hub, mut c) = hub_with_open_project(b, &root, &proj);
        assert_eq!(ended(&mut c, 2), 0, "nothing ended yet");
        c.send(serde_json::json!({"id": 3, "method": "search/delete",
        "params": {"root": proj, "confirm": true}}));
        let a = c.answer(3).0;
        assert!(a.get("error").is_none(), "{a}");
        assert_eq!(ended(&mut c, 4), 1, "the delete ended the project");
        hub.end(b);
    })
    .unwrap();
}

/// [D] Another `search.base` is another project: the old one ends before the new one opens the file; one end, counted
/// after the call that opened the new project answered.
#[test]
fn another_base_ends_the_old_project_once() {
    saman::entry(|b| {
        let root = crate::support::Root::new(b);
        let proj = repo(b, &root.dir.path().join("h"));
        // `search.base` must name a folder inside the project
        let next = proj.join("next");
        git(
            b,
            &proj,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "next",
                next.to_str().unwrap(),
            ],
        );
        let (hub, mut c) = hub_with_open_project(b, &root, &proj);
        assert_eq!(ended(&mut c, 2), 0, "nothing ended yet");
        c.send(serde_json::json!({"id": 3, "method": "config/settings",
        "params": {"project": "p",
            "overrides": [{"name": "search.base", "source": "test", "value": next}]}}));
        let set = c.answer(3).0;
        assert!(set.get("error").is_none(), "{set}");
        // the base is a trust key: the user's connection allows the held change
        let id = set["result"]["pending"][0]["id"]
            .as_str()
            .expect("held")
            .to_owned();
        c.send(
            serde_json::json!({"id": 6, "method": "config/settings-confirm",
        "params": {"id": id, "allow": true}}),
        );
        let a = c.answer(6).0;
        assert_eq!(a["result"]["applied"], true, "{a}");
        // a call that names the root opens its project again: the base differs, so the old project ends first
        c.send(serde_json::json!({"id": 4, "method": "search/index", "params": {"root": proj}}));
        let a = c.answer(4).0;
        assert!(a.get("error").is_none(), "{a}");
        assert_eq!(
            ended(&mut c, 5),
            1,
            "the base change ended the old project; the settings answer: {set}"
        );
        hub.end(b);
    })
    .unwrap();
}
