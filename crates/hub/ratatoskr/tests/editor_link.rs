//! The editor's link (`erindi`) against the real hub: the real binary on a stand-in machine, the link dialling its socket,
//! the typed index state on the bus store `hrafn-state/<id>`, and a hub that stops and starts again.
//!
//! test-pattern: handshake (C): the hub answers a ping when it is ready, the link's own state says when it is ready or
//! waiting, and each wait is on that state or on a delivery (`skuld::wait_until_async`, whose deadline only bounds a
//! failure).

use crate::support;

use erindi::{Hub as Link, Opts, State};
use runstav::methods::search::{IndexState, PauseWhy, StatusAnswer};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::time::Duration;
use straumr::{Delivery, Delta, StoreId};
use support::{FAILED_AFTER, Hub, Root};

/// How long one call to the real hub may take before the row fails.
const CALL: Duration = Duration::from_secs(30);

/// A git repository at DIR holding one file.
fn repo(b: &saman::Blocking, dir: &Path) {
    eitri::fs::create_dir_all(b, dir).unwrap();
    eitri::fs::write(b, dir.join("a.rs"), "fn alpha() {}\n").unwrap();
    for args in [
        &["init", "-q"][..],
        &["add", "-A"],
        &["commit", "-q", "-m", "one"],
    ] {
        let st = ratatoskr::proc::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(args)
            .status(b)
            .unwrap();
        assert!(st.success(), "git {args:?}");
    }
}

/// A project of the stand-in machine, and the real hub running on it.
fn machine(b: &saman::Blocking) -> (Root, PathBuf, Hub) {
    let root = Root::new(b);
    let proj = root.dir.path().join("h").join("proj");
    repo(b, &proj);
    let mut hub = Hub::start(b, &root, 1);
    hub.wait_ready(b, &root.socket(b));
    (root, proj, hub)
}

async fn until(link: &Link, what: &str, f: impl Fn(&State) -> bool) {
    skuld::wait_until_async(what, FAILED_AFTER.as_secs(), || async {
        f(&link.state()).then_some(())
    })
    .await;
}

/// The next delivery of the followed stores, within 10 s: a delivery that never comes fails the row, naming WHAT.
async fn next(
    changes: &RefCell<tokio::sync::mpsc::UnboundedReceiver<Delivery>>,
    what: &str,
) -> Delivery {
    skuld::wait_until_async(what, 10, || async { changes.borrow_mut().try_recv().ok() }).await
}

async fn status(link: &Link, proj: &Path) -> StatusAnswer {
    link.call::<_, StatusAnswer>("search/status", &json!({ "root": proj }), CALL)
        .await
        .unwrap()
}

/// The link follows the root's state store of the real hub: a resync to its head at once, then one change for a pause,
/// and the read that follows says what the change was (paused by the user).
#[test]
fn erindi_follows_a_bus_change_of_the_real_hub() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async {
            let (root, proj, hub) = machine(b);
            let link = Link::open_at(
                root.socket(b),
                Opts::default(),
                &saman::Handle::current().unwrap(),
            );
            until(&link, "the link is ready", State::is_ready).await;
            // the first read opens the index and names it: the id is the hub's own
            let first = status(&link, &proj).await;
            let store = format!("hrafn-state/{}", first.id);
            let changes = RefCell::new(link.follow(&[store.as_str()]));
            match next(&changes, "the resync to the head").await {
                Delivery::Resync(r) => assert_eq!(r.store, StoreId::from(store.as_str())),
                other => panic!("the first delivery is a resync to the head: {other:?}"),
            }
            let paused: Value = link
                .call("search/pause", &json!({ "root": proj }), CALL)
                .await
                .unwrap();
            assert!(paused["roots"].is_array(), "{paused}");
            match next(&changes, "the one change of the pause").await {
                Delivery::Change(c) => {
                    assert_eq!(c.store, StoreId::from(store.as_str()));
                    match c.delta {
                        Delta::State { roots } => assert!(roots.contains(&first.id), "{roots:?}"),
                        other => panic!("a state change names its roots: {other:?}"),
                    }
                }
                other => panic!("a pause is one change: {other:?}"),
            }
            let after = status(&link, &proj).await;
            assert_eq!(after.id, first.id, "the id does not change");
            assert!(
                matches!(
                    after.state,
                    IndexState::Paused {
                        why: PauseWhy::User,
                        ..
                    }
                ),
                "{:?}",
                after.state
            );
            hub.end(b);
        })
    })
    .unwrap()
}

/// A hub that stops puts the link in its backoff with a typed reason, and the hub that starts again is dialled and
/// answers: the editor never restarts for it.
#[test]
fn the_link_waits_in_backoff_while_the_real_hub_is_down_and_dials_it_again() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async {
            let (root, proj, mut hub) = machine(b);
            let link = Link::open_at(
                root.socket(b),
                Opts::default(),
                &saman::Handle::current().unwrap(),
            );
            until(&link, "the link is ready", State::is_ready).await;
            let id = status(&link, &proj).await.id;
            hub.term();
            assert!(hub.wait_exit(b).success());
            until(&link, "the link waits to dial again", |s| {
                matches!(s, State::Backoff { .. })
            })
            .await;
            let mut second = Hub::start(b, &root, 2);
            second.wait_ready(b, &root.socket(b));
            until(&link, "the link is ready again", State::is_ready).await;
            assert_eq!(
                status(&link, &proj).await.id,
                id,
                "the same index, after the restart"
            );
            second.end(b);
            hub.end(b);
        })
    })
    .unwrap()
}
