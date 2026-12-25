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

/// The composed jobs service with its queue open and a hub behind it, which holds the handle 0 as a call of
/// [`agent`]; CLOSED: the hub's end of the link is gone after the queue opened.
async fn linked(
    dir: &Path,
    closed: bool,
) -> (
    Arc<dyn Handler>,
    Arc<Link>,
    Arc<crate::front::Front>,
    crate::runners_port::Open,
) {
    let front = Arc::new(crate::runner::graph_plan_tests::front(dir).await);
    let (ours, theirs) = UnixStream::pair().unwrap();
    let (service_end, mut from_hub) = Link::open(ours);
    let (hub_end, mut from_service) = Link::open(theirs);
    let (service_end, hub_end) = (Arc::new(service_end), Arc::new(hub_end));
    let service = crate::runners_service::composed(&dir.join("service").join("runners"));
    service.linked(service_end);
    saman::spawn("test:service-end", async move {
        while from_hub.recv().await.is_some() {}
    })
    .detach("ends with the link");
    let calls: Arc<crate::runners_port::Calls> = Default::default();
    let open = calls.open(0, agent());
    let hub = crate::runners_port::handler(front.clone(), calls);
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
                        generation: served.generation,
                    }),
                );
            }
        }
    })
    .detach("ends with the link");
    let settings = front
        .settings
        .view_data(crate::runners_service::NEEDS.settings);
    let environment = crate::runners_port::shell::vars(&front);
    for (line, data) in [
        (runstav::service::SETTINGS, settings),
        (leidangr::port::SHELL_ENV, environment),
    ] {
        service
            .clone()
            .call(line.into(), data, None)
            .await
            .expect("the hub's line is taken");
    }
    if closed {
        hub_end.close();
    }
    (service, hub_end, front, open)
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
        let (service, _hub, front, _open) = linked(dir.path(), false).await;
        let mut passed = Vec::new();
        for (name, params) in GATED {
            if let Err(why) = refused(&service, name, params).await {
                passed.push(why);
            }
        }
        assert!(passed.is_empty(), "{passed:#?}");
        service.prepare_stop().await;
        front.end_now().await;
    })
}

// condition 2: no answer of the hub is no: nothing acts when the link is gone
#[test]
fn no_writing_row_acts_without_the_hub() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let (service, _hub, front, _open) = linked(dir.path(), true).await;
        let mut went_on = Vec::new();
        for (name, params) in GATED {
            let answer = service
                .clone()
                .call(
                    (*name).into(),
                    serde_json::from_str(params).unwrap(),
                    Some(agent()),
                )
                .await;
            // the question to the hub ends the call: a refusal of a later step says that the row went on without it
            match answer {
                Err(e) if e.message.starts_with("the hub does not answer") => {}
                Err(e) => went_on.push(format!("{name}: {:?} {}", e.code, e.message)),
                Ok(served) => went_on.push(format!("{name}: answered {}", served.result)),
            }
        }
        assert!(went_on.is_empty(), "{went_on:#?}");
        service.prepare_stop().await;
        front.end_now().await;
    })
}

// condition 1: the hub takes the caller from its own record of the handle, and it has none for this one
#[test]
fn the_hub_refuses_a_handle_of_no_forwarded_call() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let front = Arc::new(crate::runner::graph_plan_tests::front(dir.path()).await);
        let hub = crate::runners_port::handler(front.clone(), Default::default());
        let ask =
            json!({"call": 999999, "action": "job.move", "facts": {"command": null, "paths": []}});
        let answer = hub.call(leidangr::port::hub::JUDGE.into(), ask, None).await;
        match answer {
            Err(e) => assert_eq!(e.code, ErrorCode::NotAllowed, "{}", e.message),
            Ok(served) => panic!("judged for no call: {}", served.result),
        }
        front.end_now().await;
    })
}

/// A call of the row NAME, as the dispatch reads it.
fn line(name: &str) -> String {
    format!(r#"{{"id":1,"method":"{name}","params":{{}}}}"#)
}

fn routed(class: Class, name: &str) -> Result<crate::dispatch::ErrorAnswerOrDrop, String> {
    match crate::dispatch::prelude(class, runstav::registry::PROTO, &line(name)) {
        Ok(_) => Err(format!("{name}: the hub decodes it itself")),
        Err(other) => Ok(other),
    }
}

// condition 3: the hub still checks the class and `served_by` before it forwards
#[test]
fn the_hub_checks_the_class_before_it_forwards() {
    use crate::dispatch::ErrorAnswerOrDrop as A;
    for (name, _) in GATED {
        match routed(Class::Agent, name) {
            Ok(A::Elsewhere(r)) => assert_eq!(r.service, Service::Runners, "{name}"),
            other => panic!("{name}: {other:?}"),
        }
    }
    for name in USER_ONLY {
        match routed(Class::Agent, name) {
            Ok(A::Refused(_)) => {}
            other => panic!("{name}: {other:?}"),
        }
    }
}

// with no jobs service each row answers `unavailable`, not sent, at once
#[test]
fn with_no_jobs_service_each_row_is_unavailable() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let front = crate::runner::graph_plan_tests::front(dir.path()).await;
        for name in GATED
            .iter()
            .map(|(n, _)| *n)
            .chain(USER_ONLY.iter().copied())
        {
            let r = match routed(Class::User, name) {
                Ok(crate::dispatch::ErrorAnswerOrDrop::Elsewhere(r)) => r,
                other => panic!("{name}: {other:?}"),
            };
            let e = front
                .services
                .call(r.service, r.method, r.params, None)
                .await
                .expect_err("no service runs");
            assert_eq!(e.code, ErrorCode::Unavailable, "{name}: {}", e.message);
            let sent = e.data.as_deref().map(|d| d["sent"].clone());
            assert_eq!(sent, Some(json!(false)), "{name}");
        }
        front.end_now().await;
    })
}

// no answer of the service is never "no job"
#[test]
fn a_tree_is_busy_while_no_service_answers() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let front = crate::runner::graph_plan_tests::front(dir.path()).await;
        assert!(crate::runners_port::busy_in(&front.services, dir.path()).await);
        front.end_now().await;
    })
}

// condition 1: the caller is the one that the hub recorded for the handle, and the handle ends with its call
#[test]
fn a_handle_is_judged_as_its_caller_until_its_call_ends() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let front = Arc::new(crate::runner::graph_plan_tests::front(dir.path()).await);
        let calls: Arc<crate::runners_port::Calls> = Default::default();
        let hub = crate::runners_port::handler(front.clone(), calls.clone());
        let ask = json!({"call": 7, "action": "job.move", "facts": {"command": null, "paths": []}});
        let open = calls.open(7, agent());
        let judged = hub
            .clone()
            .call(leidangr::port::hub::JUDGE.into(), ask.clone(), None)
            .await
            .expect("the call is open");
        assert!(
            judged.result.get("Never").is_some(),
            "an agent with no session: {}",
            judged.result
        );
        drop(open);
        let after = hub.call(leidangr::port::hub::JUDGE.into(), ask, None).await;
        assert!(after.is_err(), "judged after the call ended");
        front.end_now().await;
    })
}

/// A jobs service that says hello and answers no call.
struct Hangs;

impl Handler for Hangs {
    fn call(
        self: Arc<Self>,
        _: String,
        _: Value,
        _: Option<LinkCaller>,
    ) -> crate::services::Boxed<'static, Result<crate::service_child::Served, runstav::wire::Error>>
    {
        Box::pin(std::future::pending())
    }
}

/// Starts [`Hangs`] as a task of the test.
struct InTask;

struct Running;

impl crate::services::Process for Running {
    fn pid(&self) -> u32 {
        41
    }

    fn end(&mut self, _: std::time::Duration) -> crate::services::Boxed<'_, saman::supervise::How> {
        Box::pin(async { saman::supervise::How::Signal(9) })
    }
}

impl crate::services::Launch for InTask {
    fn launch(
        &self,
    ) -> crate::services::Boxed<'_, std::io::Result<(UnixStream, Box<dyn crate::services::Process>)>>
    {
        Box::pin(async {
            let (hub, service) = UnixStream::pair()?;
            saman::spawn("test:jobs-service", async move {
                let hello = runstav::service::Hello {
                    build: "test-build".into(),
                    service: Service::Runners,
                    follows: Vec::new(),
                };
                drop(crate::service_child::serve(service, hello, Arc::new(Hangs)).await);
            })
            .detach("ends with the link");
            let process: Box<dyn crate::services::Process> = Box::new(Running);
            Ok((hub, process))
        })
    }
}

// proof 10: a service that lives and does not answer is `unavailable`, sent, at the call's bound
#[test]
fn a_call_that_the_jobs_service_does_not_answer_ends_at_its_bound() {
    crate::clock::on_virtual(async {
        let bus = straumr::Bus::new(straumr::Limits::default());
        let services = crate::services::Services::new(&bus, "run-1".into(), "test-build".into());
        let tree = saman::tree::Tree::strict("test-bound", saman::tree::Mode::InOrder);
        services.keep(
            &tree,
            crate::services::Spec {
                service: Service::Runners,
                policy: saman::supervise::Policy::on_hello(
                    saman::supervise::Restart::Permanent,
                    std::time::Duration::from_secs(30),
                ),
                launch: Arc::new(InTask),
                feeds: Vec::new(),
                hub: Arc::new(crate::service_child::NoCalls),
                groups: tokio::sync::watch::channel(Default::default()).0,
                first: Arc::new(Vec::new),
            },
        );
        let within = std::time::Duration::from_secs(10);
        let running = async {
            while services.list().services[0].state != runstav::service::ServiceState::Running {
                tokio::task::yield_now().await;
            }
        };
        crate::clock::real_timeout(within, running)
            .await
            .expect("the service runs");
        let mut asked =
            std::pin::pin!(services.call(Service::Runners, "jobs/list", json!({}), None));
        // one poll arms the bound: it is read from the clock as it is now
        tokio::select! {
            biased;
            _ = &mut asked => panic!("answered with no time gone"),
            () = std::future::ready(()) => {}
        }
        crate::clock::advance(crate::runners_port::CALL_WITHIN + std::time::Duration::from_secs(1))
            .await;
        let answer = crate::clock::real_timeout(within, asked)
            .await
            .expect("the call ends at its bound");
        let e = answer.expect_err("no answer");
        assert_eq!(e.code, ErrorCode::Unavailable, "{}", e.message);
        assert_eq!(
            e.data.as_deref().map(|d| d["sent"].clone()),
            Some(json!(true))
        );
        // a call that works on a machine has no bound
        for method in [
            "runners/add",
            "runners/check",
            "runners/upgrade",
            "runners/probe-host",
            "runners/remove",
        ] {
            let mut asked =
                std::pin::pin!(services.call(Service::Runners, method, json!({}), None));
            tokio::select! {
                biased;
                _ = &mut asked => panic!("{method}: answered with no time gone"),
                () = std::future::ready(()) => {}
            }
            crate::clock::advance(
                crate::runners_port::CALL_WITHIN + std::time::Duration::from_secs(1),
            )
            .await;
            tokio::select! {
                biased;
                _ = &mut asked => panic!("{method}: ended at a bound"),
                () = std::future::ready(()) => {}
            }
        }
        services.stop().await;
        tree.stop(&saman::Cancel::new()).await;
    })
}

// the service tells an end until the hub answers for it, so one can come twice: one run, and the editors hear each
#[test]
fn an_end_of_a_check_is_recorded_when_it_is_answered_and_only_once() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let front = Arc::new(crate::runner::graph_plan_tests::front(dir.path()).await);
        let out = Arc::new(crate::conn::Outbox::new(1));
        front.editors.subscribe(1, out.clone());
        let hub = crate::runners_port::handler(front.clone(), Default::default());
        let end = json!({
            "check": "chk-1", "project": "p", "tree": "t", "commit": "c0ffee", "tag": "uw-gate",
            "role": "gate", "verdict": "pass", "stages": [], "artifacts": [],
        });
        for told in 1..=2 {
            let ask = hub
                .clone()
                .call(leidangr::port::hub::CHECK_ENDED.into(), end.clone(), None);
            if let Err(e) = ask.await {
                panic!("not taken: {}", e.message);
            }
            let runs: i64 = front
                .writer
                .db
                .read(|c| {
                    let sql = "select count(*) from entity where kind = 'run'";
                    Ok(c.query_row(sql, [], |r| r.get(0))?)
                })
                .await
                .unwrap();
            assert_eq!(runs, 1, "told {told} times");
            let heard = async {
                loop {
                    let line = out.next().await.expect("the connection is open");
                    out.written(line.len());
                    if line.contains("runners/check-ended") {
                        return line;
                    }
                }
            };
            let within = std::time::Duration::from_secs(10);
            let line = crate::clock::real_timeout(within, heard)
                .await
                .expect("the editors hear it");
            assert!(line.contains("chk-1"), "{line}");
        }
        front.end_now().await;
    })
}
