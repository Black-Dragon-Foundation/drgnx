//! The front as the edit history's host ([`laekr::host::Host`]): the answer that has logic of its own.
//!
//! test-pattern: plain (A): a real front with the real search and one real repository; the port is asked once.

use super::Front;
use crate::store::WorkDb;
use laekr::host::Host;
use runstav::paths::{self, Env};
use runstav::proof::Cap;
use std::path::Path;
use std::sync::Arc;

/// A front with its settings and the search hub bound to its folders under DIR.  The stores stay open as long as the
/// caller holds them.
async fn rig(dir: &Path) -> (Arc<Front>, urdr::Store, urdr::Store) {
    let at = dir.to_owned();
    let (runtime_store, db, front) = crate::clock::blocking(move |b| {
        let (store, db) = crate::runtime_db::open(b, &at).unwrap();
        let front = Arc::new(Front::new(
            Cap::generate().unwrap(),
            at.join("hub-x.sock"),
            WorkDb::spawn(at.join("work.db")).unwrap(),
            norn::store::CoordDb::spawn(b, at.join("work.db")),
        ));
        (store, db, front)
    })
    .await
    .unwrap();
    front.start_owners();
    front.settings.open(dir.to_path_buf(), db.clone());
    front.settings.refresh().await;
    let (kept_store, kept) = muninn::search::kept::open(dir, &db, &urdr::disk::Disks::default())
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
    front
        .search
        .bind(std::sync::Arc::<Front>::downgrade(&front));
    front.search.configure(
        &env,
        deny,
        kept,
        Arc::new(hrafn::chunk::Parsers::text_only()),
        urdr::disk::Disks::default(),
    );
    (front, runtime_store, kept_store)
}

#[test]
fn the_streams_port_opens_the_index_project_of_a_folder() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let dir = tempfile::tempdir().unwrap();
            let (front, _runtime, _kept) = rig(dir.path()).await;
            let root = dir.path().join("proj");
            eitri::fs::create_dir_all(b, &root).unwrap();
            for args in [
                &["init", "-q"][..],
                &["commit", "-q", "--allow-empty", "-m", "one"],
            ] {
                let done = crate::proc::Command::new("git")
                    .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                    .args(["-c", "commit.gpgsign=false"])
                    .args(args)
                    .current_dir(&root)
                    .status(b)
                    .unwrap();
                assert!(done.success(), "git {args:?}");
            }
            let project = Host::index_project(&*front, &root).await.unwrap();
            assert_eq!(
                project.base_root(),
                eitri::fs::canonicalize(b, &root).unwrap()
            );
            front.search.close_projects().await;
            front.end_now().await;
        })
    })
    .unwrap();
}
