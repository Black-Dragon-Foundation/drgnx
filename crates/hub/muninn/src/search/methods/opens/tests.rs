//! What the search tells the hub of a project's opens and closes: the real hub, store and watcher; the list is the fake
//! host's record.
//!
//! test-pattern: plain (A): each call is awaited to its end, then the record is read.

use super::super::answer;
use super::super::engine::tests::repo;
use super::super::kit_tests::{FakeHost, rig};
use crate::host::{OpenFail, ProjectMove, Reopen};
use runstav::registry;
use serde_json::{Value, json};
use std::path::Path;

/// The steps told since the last look.
fn told(host: &FakeHost) -> Vec<ProjectMove> {
    std::mem::take(&mut *saman::lock(&host.moves))
}

/// Catches: a project that the hub's list does not know as it is. Each open and each close is told, in order, with the epoch
/// of the opening it is about; a question on an open project tells nothing.
#[test]
fn each_step_of_a_project_is_told_in_order() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let dir = tempfile::tempdir().unwrap();
            let (hub, host, _runtime, _kept) = rig(dir.path()).await;
            let root = repo(b, dir.path());
            let real = eitri::fs::canonicalize(b, &root).unwrap();
            let opens = ProjectMove::Opens {
                root: real.clone(),
                by_name: false,
            };

            let id = hub.project(&*host, &root).await.unwrap().id().to_owned();
            assert_eq!(
                told(&host),
                [opens.clone(), ProjectMove::Opened { epoch: 1 }]
            );
            hub.project(&*host, &root).await.unwrap();
            assert_eq!(told(&host), [], "it is open");

            super::super::reopen(&hub.projects, hub.this.clone()).await;
            assert_eq!(
                told(&host),
                [
                    ProjectMove::Reopens {
                        why: Reopen::EngineInstalled
                    },
                    ProjectMove::Closed { epoch: 1 },
                    opens.clone(),
                    ProjectMove::Opened { epoch: 2 }
                ]
            );

            hub.delete_index(&id, &real, true, "the test")
                .await
                .unwrap();
            assert_eq!(
                told(&host),
                [ProjectMove::Deletes, ProjectMove::Closed { epoch: 2 }]
            );

            hub.project(&*host, &root).await.unwrap();
            assert_eq!(told(&host), [opens, ProjectMove::Opened { epoch: 3 }]);
            hub.close_projects().await;
            assert_eq!(told(&host), [ProjectMove::Closed { epoch: 3 }]);
            host.end().await;
        })
    })
    .unwrap();
}

/// Catches: a hub that cannot tell the user's `search/index` from a question, so that a project which ended the search stays
/// closed for the user too.
#[test]
fn the_hub_is_told_when_the_user_asks_for_the_index() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            for (method, params, by_name) in [
                (
                    "search/symbols",
                    (|root| json!({"root": root, "name": "one"})) as fn(&Path) -> Value,
                    false,
                ),
                ("search/index", |root| json!({"root": root}), true),
            ] {
                // a search of its own for each: one that closed its projects opens none again
                let dir = tempfile::tempdir().unwrap();
                let (hub, host, _runtime, _kept) = rig(dir.path()).await;
                let root = repo(b, dir.path());
                let opens = ProjectMove::Opens {
                    root: eitri::fs::canonicalize(b, &root).unwrap(),
                    by_name,
                };
                let params = params(&root);
                let (p, _) = (registry::find(method).unwrap().decode)(&params).unwrap();
                let answer = answer(&hub, &*host, p).await;
                answer.ok().expect("a row of the search").unwrap();
                hub.close_projects().await;
                assert_eq!(told(&host)[0], opens, "{method}");
                host.end().await;
            }
        })
    })
    .unwrap();
}

/// Catches: a project that opens although the hub refused it (it stops, or the project closes for good).
#[test]
fn a_project_that_the_hub_refuses_is_not_opened() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let dir = tempfile::tempdir().unwrap();
            let (hub, host, _runtime, _kept) = rig(dir.path()).await;
            let root = repo(b, dir.path());
            *saman::lock(&host.refuses) = Some("the hub stops".into());
            let refused = hub.project(&*host, &root).await.err();
            assert!(
                refused.is_some_and(|e| e.message.contains("the hub stops")),
                "the refusal is the answer"
            );
            *saman::lock(&host.refuses) = None;
            hub.project(&*host, &root).await.unwrap();
            hub.close_projects().await;
            host.end().await;
        })
    })
    .unwrap();
}

/// Catches: an opening that the hub's list has for ever. The rule for a root refuses the user's `~/org`, and the failed
/// opening is told with its reason.
#[test]
fn an_open_that_fails_is_told_with_its_reason() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let dir = tempfile::tempdir().unwrap();
            let (hub, host, _runtime, _kept) = rig(dir.path()).await;
            let root = repo(b, &dir.path().join("home/org"));
            let real = eitri::fs::canonicalize(b, &root).unwrap();
            assert!(hub.project(&*host, &root).await.is_err());
            assert_eq!(
                told(&host),
                [
                    ProjectMove::Opens {
                        root: real,
                        by_name: false
                    },
                    ProjectMove::OpenFailed {
                        epoch: 1,
                        why: OpenFail::Denied
                    }
                ]
            );
            hub.close_projects().await;
            host.end().await;
        })
    })
    .unwrap();
}
