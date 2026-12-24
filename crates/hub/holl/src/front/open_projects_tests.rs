//! The hub's list of open projects over the real search: what the search does with a project, and who holds it.
//!
//! test-pattern: plain (A): a real front with the real search and one real repository. Nothing waits for a clock.

use super::Front;
use crate::conn::Outbox;
use crate::projects::{ClosedWhy, State};
use crate::store::WorkDb;
use runstav::paths::{self, Env};
use runstav::proof::Cap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use stjorn::host::{HeldBy, Projects};
use straumr::{Cursor, Delivery, Delta, Reason};

/// A front with its settings and the search hub bound to its folders under DIR, and a repository there.  The stores stay
/// open as long as the caller holds them.
async fn rig(dir: &Path) -> (Arc<Front>, PathBuf, (urdr::Store, urdr::Store)) {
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
    let root = dir.join("proj");
    let kept_store = with_search(&front, dir, &db, &root).await;
    (front, root, (runtime_store, kept_store))
}

/// The search hub of FRONT bound to its folders under DIR, on the hub's runtime.db DB, and a repository at ROOT.  The
/// store given back stays open as long as the caller holds it.
pub(crate) async fn with_search(
    front: &Arc<Front>,
    dir: &Path,
    db: &urdr::Handle,
    root: &Path,
) -> urdr::Store {
    let (kept_store, kept) = muninn::search::kept::open(dir, db, &urdr::disk::Disks::default())
        .await
        .unwrap();
    let home = dir.join("home");
    let env = Env::new(
        &[(stig::HOME_VAR, home.to_str().unwrap())],
        rustix::process::geteuid().as_raw(),
    );
    let (at, config, made) = (home.clone(), paths::config_dir(&env), root.to_owned());
    let deny = crate::clock::blocking(move |b| {
        eitri::fs::create_dir_all(b, &at).unwrap();
        repo(b, &made);
        norn::deny::SharedDeny::load(b, &at, &config)
    })
    .await
    .unwrap();
    front.search.bind(std::sync::Arc::<Front>::downgrade(front));
    front.search.configure(
        &env,
        deny,
        kept,
        Arc::new(hrafn::chunk::Parsers::text_only()),
        urdr::disk::Disks::default(),
    );
    kept_store
}

/// A repository at ROOT.  Its first commit names the folder: two repositories with the same first commit are one project.
fn repo(b: &saman::Blocking, root: &Path) {
    eitri::fs::create_dir_all(b, root).unwrap();
    let name = root.file_name().unwrap().to_str().unwrap();
    for args in [
        &["init", "-q"][..],
        &["commit", "-q", "--allow-empty", "-m", name],
    ] {
        let done = crate::proc::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(root)
            .status(b)
            .unwrap();
        assert!(done.success(), "git {args:?}");
    }
}

/// How many hold the project ID, which is open (none: it is not).
fn holders(front: &Front, id: &str) -> Option<usize> {
    front.opens.read(|l| match &l.get(id)?.state {
        State::Open { holders, .. } => Some(holders.len()),
        _ => None,
    })
}

/// Catches: a change of the list that nobody hears of, or that is told when nothing changed. A first question opens the
/// project in three steps (it is asked for, sent, open), and each is one change that names it; the next question is none.
/// A follower from an earlier run of the hub is told to read the whole list.
#[test]
fn each_change_of_the_list_is_one_change_on_the_bus() {
    saman::entry(|_b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let dir = tempfile::tempdir().unwrap();
            let (front, root, _stores) = rig(dir.path()).await;
            let mut news = front.bus.bus().subscribe([Cursor {
                store: straumr::PROJECTS.into(),
                instance_id: "an earlier hub".into(),
                version: 7,
            }]);
            let Some(Delivery::Resync(first)) = news.try_next() else {
                panic!("a follower of an earlier hub reads the list again");
            };
            assert_eq!(first.reason, Reason::InstanceChanged);
            let project = front.search.project(&*front, &root).await.unwrap();
            let mut told = Vec::new();
            while let Some(Delivery::Change(c)) = news.try_next() {
                told.push((c.version, c.delta));
            }
            let named = |version| {
                let ids = [project.id().to_owned()].into();
                (version, Delta::Projects { ids })
            };
            assert_eq!(told, [named(1), named(2), named(3)]);
            let open = Projects::open(&*front);
            assert_eq!(open.len(), 1, "{open:?}");
            assert_eq!(open[0].id, project.id());

            front.search.project(&*front, &root).await.unwrap();
            assert_eq!(news.try_next(), None, "an open project asked for again");
            drop(project);
            front.close_projects().await;
            front.end_now().await;
        })
    })
    .unwrap();
}

/// Catches: a hold that outlives its holder: an editor's when its connection ends, and one that comes after the end of its
/// connection or its session (it is made on another task).
#[test]
fn a_hold_ends_with_its_holder() {
    saman::entry(|_b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let dir = tempfile::tempdir().unwrap();
            let (front, root, _stores) = rig(dir.path()).await;
            let id = front
                .search
                .project(&*front, &root)
                .await
                .unwrap()
                .id()
                .to_owned();
            front.serving(7, &Arc::new(Outbox::new(7)));
            assert!(front.hold(&root, HeldBy::Conn(7)).await);
            assert_eq!(holders(&front, &id), Some(1));
            front.gone(7);
            assert_eq!(holders(&front, &id), Some(0), "the connection ended");

            assert!(!front.hold(&root, HeldBy::Conn(7)).await);
            assert!(!front.hold(&root, HeldBy::Session("s1".into())).await);
            assert_eq!(holders(&front, &id), Some(0), "the holder had ended");
            front.close_projects().await;
            front.end_now().await;
        })
    })
    .unwrap();
}

/// Catches: a project that a late question opens behind the hub's stop, which nobody closes then. The project that was open
/// has no turns any more. One that was never open gets its first turn only then, and the list refuses it.
#[test]
fn nothing_opens_after_the_stop() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let other = dir.path().join("other");
        repo(b, &other);
        saman::Executor::new(2).unwrap().block_on(async move {
            let (front, root, _stores) = rig(dir.path()).await;
            let project = front.search.project(&*front, &root).await.unwrap();
            let id = project.id().to_owned();
            drop(project);
            front.close_projects().await;
            let closed = front.opens.read(|l| l.get(&id).map(|p| p.state.clone()));
            let why = ClosedWhy::HubStop;
            assert_eq!(closed, Some(State::Closed { why }));
            let again = front.search.project(&*front, &root).await;
            assert!(again.is_err(), "a project opened again after the stop");
            let Err(e) = front.search.project(&*front, &other).await else {
                panic!("a project opened after the stop");
            };
            assert!(e.message.contains("the hub stops"), "{e:?}");
            front.end_now().await;
        })
    })
    .unwrap();
}
