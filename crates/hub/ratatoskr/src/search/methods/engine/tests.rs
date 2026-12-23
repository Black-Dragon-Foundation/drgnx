//! The hub task `search:engine-follow` against a real hub: a real front, the real search with its engine owner, and one
//! open project. The test sends one event to the engine owner and waits on the owner's snapshots; what it sees can come
//! only from the task, which gives the open project its sources again and so asks the engine's inputs from the hub.
//!
//! test-pattern: handshake (C): the wait is on the owner's snapshot (a watch), bounded; no sleep.

use super::*;
use crate::search::engine_owner::{EngineState, Event, Inputs, OffWhy};
use crate::search::engine_setup::EngineSettings;
use runstav::paths::{self, Env};
use runstav::proof::Cap;
use std::path::Path;
use std::time::Duration;

fn git(b: &saman::Blocking, dir: &Path, args: &[&str]) {
    let ok = crate::proc::Command::new("git")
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
        .status(b)
        .unwrap()
        .success();
    assert!(ok, "git {args:?}");
}

/// A git repository with one commit, under DIR. Its file names DIR: two repositories with the same first commit are clones,
/// so one project.
pub(in crate::search::methods) fn repo(b: &saman::Blocking, dir: &Path) -> PathBuf {
    let root = dir.join("proj");
    eitri::fs::create_dir_all(b, &root).unwrap();
    git(b, &root, &["init", "-q"]);
    eitri::fs::write(b, root.join("a.txt"), format!("{}\n", dir.display())).unwrap();
    git(b, &root, &["add", "."]);
    git(b, &root, &["commit", "-q", "-m", "one"]);
    root
}

/// A front with its settings, bound to the real search hub, which has its folders under DIR. The stores stay open as
/// long as the caller holds them.
pub(in crate::search::methods) async fn rig(dir: &Path) -> (Arc<Front>, urdr::Store, urdr::Store) {
    let at = dir.to_owned();
    let (runtime_store, db, front) = crate::clock::blocking(move |b| {
        let (store, db) = crate::runtime_db::open(b, &at).unwrap();
        let front = Arc::new(Front::new(
            Cap::generate().unwrap(),
            at.join("hub-x.sock"),
            crate::store::WorkDb::spawn(at.join("work.db")).unwrap(),
            norn::store::CoordDb::spawn(b, at.join("work.db")),
        ));
        (store, db, front)
    })
    .await
    .unwrap();
    front.start_owners();
    front.settings.open(dir.to_path_buf(), db.clone());
    front.settings.refresh().await;
    let (kept_store, kept) = crate::search::kept::open(dir, &db, &urdr::disk::Disks::default())
        .await
        .unwrap();
    let home = dir.join("home");
    let env = Env::new(
        &[(stig::HOME_VAR, home.to_str().unwrap())],
        rustix::process::geteuid().as_raw(),
    );
    let (at, config) = (home.clone(), paths::config_dir(&env));
    let deny = crate::clock::blocking(move |b| {
        eitri::fs::create_dir_all(b, &at).unwrap();
        norn::deny::SharedDeny::load(b, &at, &config)
    })
    .await
    .unwrap();
    front.search.bind(&front);
    front.search.configure(
        &env,
        deny,
        kept,
        Arc::new(hrafn::chunk::Parsers::text_only()),
        urdr::disk::Disks::default(),
    );
    (front, runtime_store, kept_store)
}

// [C] handshake: search/engine-follow-gives-sources-again
#[test]
fn an_engine_event_reaches_the_follow_task_and_the_open_project_gets_its_sources_again() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let dir = tempfile::tempdir().unwrap();
            let (front, _runtime, _kept) = rig(dir.path()).await;
            let root = repo(b, dir.path());
            front.search.project(&front, &root).await.unwrap();
            let owner = front
                .search
                .search
                .get()
                .expect("the search is set up")
                .engine_owner()
                .clone();
            // the hub's own look at the engine: not consented, so the engine is off
            let before = owner.snapshot();
            assert!(
                matches!(
                    before.state,
                    EngineState::Off {
                        why: OffWhy::NoConsent
                    }
                ),
                "{}",
                before.access(Purpose::Bulk).sig()
            );
            // one event of the engine, with no hub caller: the user's consent and no install row
            let consented = Inputs {
                consented: true,
                settings: EngineSettings::from_values(&front.settings.current().loaded.values),
                on_battery: false,
                install: None,
            };
            owner.send(Event::Inputs(consented)).await;
            let moved = owner.snapshot();
            assert!(moved.version > before.version);
            assert!(
                matches!(
                    moved.state,
                    EngineState::Off {
                        why: OffWhy::NotInstalled
                    }
                ),
                "{}",
                moved.access(Purpose::Bulk).sig()
            );
            // the task sees the snapshot move, and gives the open project its sources again: that asks the hub's own
            // inputs (no consent), which is the owner's next snapshot
            let mut view = owner.view();
            let back = stund::timeout(
                Duration::from_secs(20),
                view.wait_for(|s| {
                    s.version > moved.version
                        && matches!(
                            s.state,
                            EngineState::Off {
                                why: OffWhy::NoConsent
                            }
                        )
                }),
            )
            .await
            .expect("the follow task gave the open project its sources again")
            .unwrap();
            // the guard holds the channel's read lock: it ends before the owner is stopped below
            let version = back.version;
            drop(back);
            assert!(version > moved.version);
            front.search.close_projects().await;
            front.end_now().await;
        })
    })
    .unwrap();
}
