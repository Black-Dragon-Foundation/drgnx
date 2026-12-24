//! The gates of the forwarded rows in the link form (the plan's J2, four conditions): the service's handler and the
//! hub's on the two ends of one link.

use crate::link::{Incoming, Link};
use crate::service_child::Handler;
use runstav::registry::{Class, registry};
use runstav::service::{LinkCaller, Service};
use runstav::wire::ErrorCode;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;
use tokio::net::UnixStream;

/// The writing rows that an agent may call, each with params that reach its gate.
const GATED: &[(&str, &str)] = &[
    ("jobs/force", r#"{"job": "x1"}"#),
    ("jobs/move", r#"{"job": "x1", "machine": "local"}"#),
    ("jobs/pause", r#"{"job": "x1"}"#),
    ("jobs/priority", r#"{"job": "x1", "priority": "urgent"}"#),
    ("jobs/project-send", r#"{"project": "p", "mode": "all"}"#),
    ("jobs/resume", r#"{"job": "x1"}"#),
    ("runners/bench", r#"{"name": "local"}"#),
    ("runners/pause", r#"{"name": "local"}"#),
    ("runners/resume", r#"{"name": "local"}"#),
    ("runners/unbench", r#"{"name": "local"}"#),
];

/// The writing rows that only the user may call: the hub's check of the class is their gate, before it forwards.
const USER_ONLY: &[&str] = &[
    "exec/bump",
    "exec/start",
    "exec/stop",
    "jobs/allow",
    "jobs/project-add",
    "jobs/project-remove",
    "runners/add",
    "runners/check",
    "runners/feature",
    "runners/remove",
    "runners/set",
    "runners/upgrade",
];

/// The rows that the hub keeps: the keys are in its memory.
const HUB_ROWS: &[&str] = &["runners/keys", "runners/keys-held"];

fn jobs_row(name: &str) -> bool {
    ["exec/", "jobs/", "runners/"]
        .iter()
        .any(|p| name.starts_with(p))
}

// a new writing row of the jobs must be in one of the two lists, so it cannot arrive without a gate
#[test]
fn every_writing_row_of_the_jobs_has_a_named_gate() {
    let writing: BTreeSet<&str> = registry()
        .iter()
        .filter(|m| m.writes && jobs_row(m.name) && !HUB_ROWS.contains(&m.name))
        .map(|m| m.name)
        .collect();
    let named: BTreeSet<&str> = GATED
        .iter()
        .map(|(name, _)| *name)
        .chain(USER_ONLY.iter().copied())
        .collect();
    assert_eq!(writing, named);
    for m in registry().iter().filter(|m| writing.contains(m.name)) {
        let agents = m.classes.contains(&Class::Agent);
        assert_eq!(
            agents,
            GATED.iter().any(|(name, _)| *name == m.name),
            "{}",
            m.name
        );
    }
}

#[test]
fn the_rows_of_the_jobs_are_served_by_the_jobs_service() {
    for m in registry().iter().filter(|m| jobs_row(m.name)) {
        let wanted = (!HUB_ROWS.contains(&m.name)).then_some(Service::Runners);
        assert_eq!(m.served_by, wanted, "{}", m.name);
    }
}

/// The service's handler with a hub behind it; CLOSED: the hub's end of the link is gone.
async fn linked(dir: &Path, closed: bool) -> (Arc<dyn Handler>, Arc<Link>) {
    let front = Arc::new(crate::runner::graph_plan_tests::front(dir).await);
    let (ours, theirs) = UnixStream::pair().unwrap();
    let (service_end, mut from_hub) = Link::open(ours);
    let (hub_end, mut from_service) = Link::open(theirs);
    let (service_end, hub_end) = (Arc::new(service_end), Arc::new(hub_end));
    let service = crate::runners_service::handler(service_end.clone());
    saman::spawn("test:service-end", async move {
        while from_hub.recv().await.is_some() {}
    })
    .detach("ends with the link");
    if closed {
        hub_end.close();
    } else {
        let hub = crate::runners_port::handler(front);
        let answers = hub_end.clone();
        saman::spawn("test:hub-end", async move {
            while let Some(message) = from_service.recv().await {
                if let Incoming::Request(r) = message {
                    let reply = hub.clone().call(r.method, r.params, r.caller).await;
                    answers.answer(
                        r.id,
                        reply.map(|served| runstav::service::LinkAnswer {
                            id: r.id,
                            result: served.result,
                            ignored: served.ignored,
                        }),
                    );
                }
            }
        })
        .detach("ends with the link");
    }
    (service, hub_end)
}

/// An agent with no session: the matrix answers `Never` for each of its actions.
fn agent() -> LinkCaller {
    LinkCaller {
        class: Class::Agent,
        sid: None,
        job: None,
        conn_id: 0,
    }
}

async fn refused(handler: &Arc<dyn Handler>, name: &str, params: &str) -> Result<(), String> {
    let params: Value = serde_json::from_str(params).map_err(|e| e.to_string())?;
    match handler
        .clone()
        .call(name.into(), params, Some(agent()))
        .await
    {
        Err(e) if e.code == ErrorCode::NotAllowed => Ok(()),
        Err(e) => Err(format!("{name}: {:?} {}", e.code, e.message)),
        Ok(served) => Err(format!("{name}: answered {}", served.result)),
    }
}

// condition 4: with a hub that answers `Never`, no writing row acts
#[test]
fn no_writing_row_passes_a_hub_that_answers_never() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let (service, _hub) = linked(dir.path(), false).await;
        let mut passed = Vec::new();
        for (name, params) in GATED {
            if let Err(why) = refused(&service, name, params).await {
                passed.push(why);
            }
        }
        assert!(passed.is_empty(), "{passed:#?}");
    })
}

// condition 2: no answer of the hub is no: nothing acts when the link is gone
#[test]
fn no_writing_row_acts_without_the_hub() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let (service, _hub) = linked(dir.path(), true).await;
        for (name, params) in GATED {
            let answer = service
                .clone()
                .call(
                    (*name).into(),
                    serde_json::from_str(params).unwrap(),
                    Some(agent()),
                )
                .await;
            assert!(answer.is_err(), "{name} acted with no hub");
        }
    })
}

// condition 1: the hub takes the caller from its own record of the handle, and it has none for this one
#[test]
fn the_hub_refuses_a_handle_of_no_forwarded_call() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let front = Arc::new(crate::runner::graph_plan_tests::front(dir.path()).await);
        let hub = crate::runners_port::handler(front);
        let ask =
            json!({"call": 999999, "action": "job.move", "facts": {"command": null, "paths": []}});
        let answer = hub.call(leidangr::port::hub::JUDGE.into(), ask, None).await;
        match answer {
            Err(e) => assert_eq!(e.code, ErrorCode::NotAllowed, "{}", e.message),
            Ok(served) => panic!("judged for no call: {}", served.result),
        }
    })
}
