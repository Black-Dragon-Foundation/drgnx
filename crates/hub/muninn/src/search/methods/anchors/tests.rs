//! The anchor check of an open project: the real hub, store and watcher; the records are the fake host's.
//!
//! test-pattern: handshake (C): the waits are on the verdicts that the hub hands on, each with a limit; no sleep.

use super::super::engine::tests::repo;
use super::super::kit_tests::{FakeHost, rig};
use crate::host::Anchored;
use norn::write::memory::ANCHOR_HASH_HEX;
use norn::write::memory::anchors::{FileAnchor, Found, Verdict};
use std::time::Duration;

/// How long a wait takes at most before the test fails.
const WAIT: Duration = Duration::from_secs(10);

fn anchor(id: &str, path: &str, hash: Option<&str>) -> FileAnchor {
    FileAnchor {
        id: id.to_owned(),
        path: path.to_owned(),
        hash: hash.map(str::to_owned),
    }
}

/// Waits for the first verdict about the memory ID that WANTED takes.
async fn verdict(host: &FakeHost, id: &str, wanted: fn(&Found) -> bool) -> Verdict {
    let found = stund::real::timeout(WAIT, async {
        loop {
            let found = saman::lock(&host.settled)
                .iter()
                .find(|v| v.anchor.id == id && wanted(&v.found))
                .cloned();
            if let Some(v) = found {
                break v;
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
    found.unwrap_or_else(|_| panic!("no verdict for {id}: {:?}", saman::lock(&host.settled)))
}

/// Catches: a project that opens again and whose anchors nobody checks, or whose earlier check still runs beside the new
/// one. The earlier project is held here, so only its close can end the tasks that follow it.
#[test]
fn a_project_that_opens_again_has_one_anchor_check() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            // the project's own tasks that hold it weakly: its driver and the anchor check
            const FOLLOW: usize = 2;
            let dir = tempfile::tempdir().unwrap();
            let records = eitri::fs::canonicalize(b, dir.path()).unwrap();
            let (hub, host, _runtime, _kept) = rig(&records).await;
            let root = repo(b, &records);
            let first = hub.project(&*host, &root).await.unwrap();
            assert_eq!(std::sync::Arc::weak_count(&first), FOLLOW);

            super::super::reopen(&hub.projects, hub.this.clone()).await;
            let second = hub.project(&*host, &root).await.unwrap();
            assert!(!std::sync::Arc::ptr_eq(&first, &second), "it opened again");
            assert_eq!(std::sync::Arc::weak_count(&first), 0, "its tasks ended");
            assert_eq!(std::sync::Arc::weak_count(&second), FOLLOW);

            *saman::lock(&host.anchors) = Some(Anchored {
                folder: records.clone(),
                anchors: vec![anchor("memory:read", "proj/a.txt", Some("0123456789ab"))],
            });
            eitri::fs::write(b, root.join("a.txt"), "another text\n").unwrap();
            verdict(&host, "memory:read", |f| *f == Found::Changed).await;
            drop((first, second));
            hub.close_projects().await;
            host.end().await;
        });
    })
    .unwrap();
}

#[test]
fn an_open_project_pins_an_anchor_then_reports_the_changed_file() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let dir = tempfile::tempdir().unwrap();
            let records = eitri::fs::canonicalize(b, dir.path()).unwrap();
            let (hub, host, _runtime, _kept) = rig(&records).await;
            let root = repo(b, &records);
            *saman::lock(&host.anchors) = Some(Anchored {
                folder: records.clone(),
                anchors: vec![
                    anchor("memory:read", "proj/a.txt", None),
                    anchor("memory:gone", "proj/gone.txt", Some("0123456789ab")),
                    anchor("memory:unknown", "proj/never.txt", None),
                ],
            });
            hub.project(&*host, &root).await.unwrap();

            // the pin waits for the index to read the file: the snapshot that it publishes wakes the check
            let pin = verdict(&host, "memory:read", |f| matches!(f, Found::Pin(_))).await;
            let Found::Pin(hash) = pin.found else {
                unreachable!("the filter takes a pin only");
            };
            assert_eq!(hash.len(), ANCHOR_HASH_HEX);
            verdict(&host, "memory:gone", |f| *f == Found::Changed).await;

            saman::lock(&host.anchors)
                .as_mut()
                .expect("set above")
                .anchors
                .first_mut()
                .expect("set above")
                .hash = Some(hash);
            eitri::fs::write(b, root.join("a.txt"), "another text\n").unwrap();
            verdict(&host, "memory:read", |f| *f == Found::Changed).await;

            assert!(
                saman::lock(&host.settled)
                    .iter()
                    .all(|v| v.anchor.id != "memory:unknown"),
                "a file that is not there and was never pinned gives no verdict"
            );
            hub.close_projects().await;
            host.end().await;
        });
    })
    .unwrap();
}
