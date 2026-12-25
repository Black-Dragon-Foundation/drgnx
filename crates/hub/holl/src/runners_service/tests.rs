//! What the service's side holds when the hub's answer is not enough: the generation that an answer carries, the parts
//! of a record that is larger than a line, and no answer.

use super::cards::HubCards;
use super::compose::Inner;
use super::history::History;
use super::projects::HubProjects;
use super::*;
use crate::link::Incoming;
use crate::service_child::Handler;
use leidangr::exec::ReturnedHistory as _;
use leidangr::exec::hostgrants::{CardHub as _, CardRead, Posted};
use leidangr::host::Host as _;
use leidangr::port::{HistoryPart, HistoryRecord, SendModeSet, hub, hub_events};
use leidangr::runners::projects::{ProjectTable as _, Projects};
use runstav::line::MAX_HUB_LINE;
use runstav::service::LinkAnswer;
use runstav::wire::{self, ErrorCode};
use serde_json::json;
use std::path::Path;
use std::sync::Mutex;
use tokio::net::UnixStream;

/// What the fake hub was asked: the method and the params of each call.
type Asked = Arc<Mutex<Vec<(String, Value)>>>;

/// The two ends of a link whose hub answers each call with `answer(method)`: the service's end first.
fn linked(answer: fn(&str) -> Value) -> (Arc<Link>, Arc<Link>, Asked) {
    let (ours, theirs) = UnixStream::pair().unwrap();
    let (service_end, mut from_hub) = Link::open(ours);
    let (hub_end, mut from_service) = Link::open(theirs);
    let (service_end, hub_end) = (Arc::new(service_end), Arc::new(hub_end));
    let asked: Asked = Default::default();
    let (answers, seen) = (hub_end.clone(), asked.clone());
    saman::spawn("test:service-end", async move {
        while from_hub.recv().await.is_some() {}
    })
    .detach("ends with the link");
    saman::spawn("test:hub-end", async move {
        while let Some(message) = from_service.recv().await {
            if let Incoming::Request(r) = message {
                let result = answer(&r.method);
                saman::lock(&seen).push((r.method, r.params));
                answers.answer(
                    r.id,
                    Ok(LinkAnswer {
                        id: r.id,
                        result,
                        ignored: Vec::new(),
                        generation: 0,
                    }),
                );
            }
        }
    })
    .detach("ends with the link");
    (service_end, hub_end, asked)
}

fn set_at_five(method: &str) -> Value {
    if method == hub::SET_SEND_MODE {
        json!(Ok::<_, wire::Error>(SendModeSet {
            by: "user".into(),
            settings: 5,
        }))
    } else {
        Value::Null
    }
}

/// The composed service linked to a hub that answers `answer`, with no settings and no open queue.
fn unopened(answer: fn(&str) -> Value) -> (Arc<Inner>, Arc<Link>) {
    let inner = compose(&std::env::temp_dir().join("never-made").join("service"));
    let (service_end, hub_end, _) = linked(answer);
    assert!(inner.link.set(service_end).is_ok());
    (inner, hub_end)
}

/// A send mode that the call 7 sets through INNER, on its own task.
fn setting(inner: &Arc<Inner>) -> saman::Task<villa::Result<Result<String, wire::Error>>> {
    let inner = inner.clone();
    saman::spawn("test:set", async move {
        inner.set_send_mode(&7, Vec::new(), "all".into()).await
    })
}

// an answer can overtake the settings that it speaks of: it is taken when they have arrived
#[test]
fn a_send_mode_is_set_when_its_settings_have_arrived() {
    crate::clock::on_virtual(async {
        let (inner, _hub) = unopened(set_at_five);
        inner.generation.send_replace(4);
        let set = setting(&inner);
        inner.generation.send_replace(5);
        let within = std::time::Duration::from_secs(10);
        let by = crate::clock::real_timeout(within, set)
            .await
            .expect("in time")
            .expect("the task")
            .expect("asked")
            .expect("set");
        assert_eq!(by, "user");
    })
}

#[test]
fn settings_that_do_not_arrive_are_no_answer() {
    crate::clock::on_virtual(async {
        let (inner, _hub) = unopened(set_at_five);
        inner.generation.send_replace(4);
        let set = setting(&inner);
        // the bound is from the start of the wait; an answer with no wait is judged below
        while inner.generation.receiver_count() == 0 && !set.is_finished() {
            tokio::task::yield_now().await;
        }
        crate::clock::advance(GENERATION_WITHIN + std::time::Duration::from_secs(1)).await;
        let within = std::time::Duration::from_secs(10);
        let got = crate::clock::real_timeout(within, set)
            .await
            .expect("in time")
            .expect("the task");
        assert!(!matches!(got, Ok(Ok(_))), "set with no settings: {got:?}");
    })
}

// with no answer a patch counts as held by a revert, so it is kept and nothing is written
#[test]
fn a_patch_is_held_while_the_hub_does_not_answer() {
    saman::block_on_current(async {
        let (service_end, hub_end, _) = linked(|_| json!(false));
        hub_end.close();
        let history = History::new(service_end);
        let held = crate::clock::blocking(move |b| history.patch_returned(b, "s", "x1"))
            .await
            .expect("a blocking thread");
        assert!(held);
    })
}

// a record larger than a line reaches the hub whole, in parts
#[test]
fn a_record_larger_than_a_line_goes_in_parts() {
    saman::block_on_current(async {
        let (service_end, _hub, asked) = linked(|_| Value::Null);
        let big: Vec<u8> = (0..MAX_HUB_LINE + 4096).map(|i| (i % 251) as u8).collect();
        let writes = vec![("big".into(), Some(big.clone())), ("gone".into(), None)];
        let history = History::new(service_end);
        crate::clock::blocking(move |b| {
            history.record(b, Path::new("/tree"), &writes, None, "local", 1.0)
        })
        .await
        .expect("a blocking thread")
        .expect("recorded");
        let asked = saman::lock(&asked);
        let mut got = Vec::new();
        for (method, params) in asked.iter() {
            assert!(
                params.to_string().len() < MAX_HUB_LINE,
                "{method}: too large a line"
            );
            if method == hub::HISTORY_PART {
                let part: HistoryPart = serde_json::from_value(params.clone()).unwrap();
                assert_eq!(part.file, 0);
                got.extend(part.bytes);
            }
        }
        assert!(
            got == big,
            "the parts hold {} of {} bytes",
            got.len(),
            big.len()
        );
        let (method, params) = asked.last().expect("asked");
        assert_eq!(method, hub::HISTORY_RECORD);
        let record: HistoryRecord = serde_json::from_value(params.clone()).unwrap();
        let sizes: Vec<_> = record.files.iter().map(|f| f.size).collect();
        assert_eq!(sizes, [Some(big.len() as u64), None]);
    })
}

// the composed service: its runner and queue open at the settings, it answers, and it stops at prepare-stop
#[test]
fn the_composed_service_opens_its_queue_at_the_settings() {
    saman::block_on_current(async {
        let hub_dir = tempfile::tempdir().unwrap();
        let front = crate::runner::graph_plan_tests::front(hub_dir.path()).await;
        let data = front.settings.view_data(NEEDS.settings);
        let service = composed(&hub_dir.path().join("service").join("runners"));
        let (service_end, _hub, _) = linked(|method| nothing(method).unwrap_or_default());
        service.linked(service_end);
        let answered = service
            .clone()
            .call(runstav::service::SETTINGS.into(), data, None)
            .await
            .expect("the settings are taken");
        environment(&service, &front).await;
        assert_eq!(answered.result, Value::Bool(true));
        let busy = service
            .clone()
            .call(
                leidangr::port::service::BUSY_IN.into(),
                json!({"top": hub_dir.path()}),
                None,
            )
            .await
            .expect("asked");
        assert_eq!(busy.result, Value::Bool(false), "a queue with no job");
        let store = hub_dir.path().join("jobs.db");
        let made = crate::clock::blocking(move |b| eitri::fs::exists(b, store).expect("looked"))
            .await
            .expect("the look");
        assert!(made, "the store of the hub's folder");
        service.prepare_stop().await;
        front.end_now().await;
    })
}

// the jobs store is the service's own: the hub learns of it over the link, so its followers see the service's jobs
#[test]
fn the_composed_service_registers_its_jobs_store_with_the_hub() {
    saman::block_on_current(async {
        let hub_dir = tempfile::tempdir().unwrap();
        let front = crate::runner::graph_plan_tests::front(hub_dir.path()).await;
        let data = front.settings.view_data(NEEDS.settings);
        let service = composed(&hub_dir.path().join("service").join("runners"));
        let (ours, theirs) = UnixStream::pair().unwrap();
        let (service_end, mut from_hub) = Link::open(ours);
        let (hub_end, mut from_service) = Link::open(theirs);
        saman::spawn("test:service-end", async move {
            while from_hub.recv().await.is_some() {}
        })
        .detach("ends with the link");
        let (told, mut stores) = tokio::sync::mpsc::unbounded_channel();
        saman::spawn("test:hub-end", async move {
            while let Some(message) = from_service.recv().await {
                if let Incoming::Request(r) = message {
                    if r.method == runstav::service::REGISTER && told.send(r.params).is_err() {
                        return;
                    }
                    hub_end.answer(
                        r.id,
                        Ok(LinkAnswer {
                            id: r.id,
                            result: nothing(&r.method).unwrap_or_default(),
                            ignored: Vec::new(),
                            generation: 0,
                        }),
                    );
                }
            }
        })
        .detach("ends with the link");
        service.linked(Arc::new(service_end));
        service
            .clone()
            .call(runstav::service::SETTINGS.into(), data, None)
            .await
            .expect("the settings are taken");
        environment(&service, &front).await;
        let within = std::time::Duration::from_secs(10);
        let said = crate::clock::real_timeout(within, stores.recv())
            .await
            .expect("the hub is told of a store")
            .expect("the hub");
        let said: runstav::service::Register = serde_json::from_value(said).unwrap();
        assert_eq!(said.store.0, "jobs");
        service.prepare_stop().await;
        front.end_now().await;
    })
}

// the hub gets the whole set of the live jobs once the queue is open, and an answer names the generation of that set
#[test]
fn the_composed_service_tells_the_live_jobs_whole_and_answers_with_their_generation() {
    saman::block_on_current(async {
        let hub_dir = tempfile::tempdir().unwrap();
        let front = crate::runner::graph_plan_tests::front(hub_dir.path()).await;
        let data = front.settings.view_data(NEEDS.settings);
        let service = composed(&hub_dir.path().join("service").join("runners"));
        let (ours, theirs) = UnixStream::pair().unwrap();
        let (service_end, mut from_hub) = Link::open(ours);
        let (hub_end, mut from_service) = Link::open(theirs);
        saman::spawn("test:service-end", async move {
            while from_hub.recv().await.is_some() {}
        })
        .detach("ends with the link");
        let (told, mut sets) = tokio::sync::mpsc::unbounded_channel();
        saman::spawn("test:hub-end", async move {
            while let Some(message) = from_service.recv().await {
                match message {
                    Incoming::Event(e) if e.event == leidangr::port::live::SET => {
                        if told.send(e.data).is_err() {
                            return;
                        }
                    }
                    Incoming::Request(r) => hub_end.answer(
                        r.id,
                        Ok(LinkAnswer {
                            id: r.id,
                            result: nothing(&r.method).unwrap_or_default(),
                            ignored: Vec::new(),
                            generation: 0,
                        }),
                    ),
                    _ => {}
                }
            }
        })
        .detach("ends with the link");
        service.linked(Arc::new(service_end));
        service
            .clone()
            .call(runstav::service::SETTINGS.into(), data, None)
            .await
            .expect("the settings are taken");
        // the line that opens the queue answers with the generation of the live jobs
        let generation = environment(&service, &front).await;
        assert!(generation > 0, "no generation");
        let within = std::time::Duration::from_secs(10);
        let set = crate::clock::real_timeout(within, sets.recv())
            .await
            .expect("the hub is told of the live jobs")
            .expect("the hub");
        let set: leidangr::port::live::Set = serde_json::from_value(set).unwrap();
        assert!(set.whole && set.sessions.is_empty(), "{set:?}");
        service.prepare_stop().await;
        front.end_now().await;
    })
}

/// The two ends of a link whose hub answers each call as `answer(method)` says, a refusal included.
fn linked_try(
    answer: impl Fn(&str) -> Result<Value, wire::Error> + Send + 'static,
) -> (Arc<Link>, Arc<Link>) {
    let (ours, theirs) = UnixStream::pair().unwrap();
    let (service_end, mut from_hub) = Link::open(ours);
    let (hub_end, mut from_service) = Link::open(theirs);
    let (service_end, hub_end) = (Arc::new(service_end), Arc::new(hub_end));
    let answers = hub_end.clone();
    saman::spawn("test:service-end", async move {
        while from_hub.recv().await.is_some() {}
    })
    .detach("ends with the link");
    saman::spawn("test:hub-end", async move {
        while let Some(message) = from_service.recv().await {
            if let Incoming::Request(r) = message {
                answers.answer(
                    r.id,
                    answer(&r.method).map(|result| LinkAnswer {
                        id: r.id,
                        result,
                        ignored: Vec::new(),
                        generation: 0,
                    }),
                );
            }
        }
    })
    .detach("ends with the link");
    (service_end, hub_end)
}

/// The composed service of a hub in a folder of its own, linked to a hub that answers `answer`, with what its
/// settings line answered. The test then ends it.
async fn started(
    hub_dir: &Path,
    answer: impl Fn(&str) -> Result<Value, wire::Error> + Send + 'static,
) -> (
    crate::front::Front,
    Arc<Inner>,
    Arc<dyn Handler>,
    Result<Value, wire::Error>,
    Arc<Link>,
) {
    let front = crate::runner::graph_plan_tests::front(hub_dir).await;
    let data = front.settings.view_data(NEEDS.settings);
    let inner = compose(&hub_dir.join("service").join("runners"));
    let service: Arc<dyn Handler> = Arc::new(Jobs(inner.clone()));
    let (service_end, hub_end) = linked_try(answer);
    service.linked(service_end);
    let answered = service
        .clone()
        .call(runstav::service::SETTINGS.into(), data, None)
        .await;
    let answered = match answered {
        Ok(_) => {
            service
                .clone()
                .call(
                    leidangr::port::SHELL_ENV.into(),
                    crate::runners_port::shell::vars(&front),
                    None,
                )
                .await
        }
        refused => refused,
    };
    let answered = answered.map(|served| served.result);
    (front, inner, service, answered, hub_end)
}

fn this_machine_is_paused(method: &str) -> Result<Value, wire::Error> {
    Ok(if method == hub::RUNNER_ROWS {
        json!([{
            "name": "local", "host": "local", "trust": "mine", "role": "shared", "accept": "all",
            "root": "", "prefix": "", "bundle": "", "arch": "x86_64", "os": "linux", "linger": false,
            "paused": {"by": "user", "at": 1}
        }])
    } else {
        Value::Null
    })
}

fn the_records_do_not_answer(method: &str) -> Result<Value, wire::Error> {
    if method == hub::RUNNER_ROWS {
        Err(wire::Error::new(ErrorCode::Internal, "the store is busy"))
    } else {
        Ok(Value::Null)
    }
}

/// A hub with no runner record, and nothing to say else.
fn nothing(method: &str) -> Result<Value, wire::Error> {
    Ok(if method == hub::RUNNER_ROWS {
        json!([])
    } else {
        Value::Null
    })
}

// the pause is in force before the queue opens: a paused machine takes no job at a start of the service
#[test]
fn a_paused_machine_is_paused_when_the_queue_opens() {
    saman::block_on_current(async {
        let hub_dir = tempfile::tempdir().unwrap();
        let (front, inner, service, answered, _hub) =
            started(hub_dir.path(), this_machine_is_paused).await;
        answered.expect("the settings are taken");
        let queue = inner.runner.queue().expect("the queue");
        assert!(
            !queue.local_degraded().is_empty(),
            "this machine takes jobs"
        );
        service.prepare_stop().await;
        front.end_now().await;
    })
}

// not known is not free: with a record that is not read the queue stays closed. The hub's refusal is no end of the
// service: it answers the line, and `status` says why
#[test]
fn a_machine_whose_record_is_not_read_takes_no_job() {
    saman::block_on_current(async {
        let hub_dir = tempfile::tempdir().unwrap();
        let (front, inner, service, answered, _hub) =
            started(hub_dir.path(), the_records_do_not_answer).await;
        answered.expect("the service starts");
        assert!(!inner.runner.is_open(), "the queue is open");
        let status = service
            .clone()
            .call(leidangr::port::calls::STATUS.into(), Value::Null, None)
            .await
            .expect("status answers");
        let why = status.result["degraded"][0]["why"]
            .as_str()
            .unwrap_or_default();
        assert!(
            why.contains("the runners' records can't be read"),
            "{}",
            status.result
        );
        service.prepare_stop().await;
        front.end_now().await;
    })
}

#[test]
fn a_runner_that_is_down_says_why() {
    saman::block_on_current(async {
        let hub_dir = tempfile::tempdir().unwrap();
        let store = hub_dir.path().join("jobs.db");
        crate::clock::blocking(move |b| eitri::fs::create_dir_all(b, store).expect("made"))
            .await
            .expect("the folder");
        let (front, inner, service, answered, _hub) = started(hub_dir.path(), nothing).await;
        answered.expect("the service starts: a store that does not open is a state of the runner");
        let why = inner.runner.down().expect("down");
        assert!(why.contains("jobs.db"), "{why}");
        let caller = runstav::service::LinkCaller {
            class: runstav::registry::Class::User,
            sid: None,
            job: None,
            conn_id: 0,
        };
        let asked = service.clone().forwarded(
            1,
            leidangr::port::calls::START_SEALED.into(),
            json!({
                "req": "r1", "label": "gate", "tree": "/w",
                "params": {"argv": ["true"], "cwd": "/w", "local_only": true},
            }),
            Some(caller),
        );
        let Err(said) = asked.await else {
            panic!("a job started with no store");
        };
        let said = said.message;
        assert!(said.contains("jobs.db"), "{said}");
        service.prepare_stop().await;
        front.end_now().await;
    })
}

// the queue's settings come from the hub: each one that it reads is one that the service declares
#[test]
fn the_service_declares_each_setting_that_its_queue_reads() {
    for name in [
        "jobs.wait-limit",
        "jobs.quiet-minutes",
        "jobs.manifests-per-key",
        "jobs.sizing",
        "jobs.ended-days",
        "retention.outbox-days",
        "retention.req-days",
        "retention.job-check-days",
        "retention.disk-evictions-days",
        "retention.disk-evictions-rows",
        "retention.graph-event-days",
    ] {
        assert!(NEEDS.settings.contains(&name), "{name} is not declared");
    }
}

// a hub that lives and does not answer: a read ends at its bound
#[test]
fn a_read_of_the_hub_has_a_bound() {
    crate::clock::on_virtual(async {
        let inner = compose(&std::env::temp_dir().join("never-made").join("service"));
        let (ours, theirs) = UnixStream::pair().unwrap();
        let (service_end, _from_hub) = Link::open(ours);
        let (_hub_end, mut from_service) = Link::open(theirs);
        assert!(inner.link.set(Arc::new(service_end)).is_ok());
        let asked = inner.clone();
        let read = saman::spawn("test:read", async move {
            asked.read::<Value>(hub::CHECKS_SHOWN, Value::Null).await
        });
        // the bound is from the send
        assert!(from_service.recv().await.is_some(), "not asked");
        crate::clock::advance(super::ANSWER_WITHIN + std::time::Duration::from_secs(1)).await;
        let within = std::time::Duration::from_secs(10);
        let got = crate::clock::real_timeout(within, read)
            .await
            .expect("in time")
            .expect("the task");
        assert_eq!(got.map_err(|e| e.kind()), Err(villa::Kind::Timeout));
    })
}

/// A hub that holds no key variable and has nothing else to say of a start.
fn no_keys(method: &str) -> Result<Value, wire::Error> {
    if method == hub::KEY_ENV_NAMES || method == hub::PROJECT_NAMES {
        Ok(json!([]))
    } else if method == hub::PROJECT_PLACE {
        // a folder of no project
        Ok(json!({"Ambiguous": []}))
    } else {
        nothing(method)
    }
}

// the hub asks again for a sealed start whose answer was lost: the service makes the job once, under the request's name
#[test]
fn a_sealed_start_that_is_asked_again_makes_no_second_job() {
    saman::block_on_current(async {
        let hub_dir = tempfile::tempdir().unwrap();
        let tree = hub_dir.path().join("tree");
        let made = tree.clone();
        crate::clock::blocking(move |b| eitri::fs::create_dir_all(b, made).expect("made"))
            .await
            .expect("the tree");
        let (front, inner, service, answered, _hub) = started(hub_dir.path(), no_keys).await;
        answered.expect("the settings are taken");
        let asked = json!({
            "req": "r1",
            "label": "gate",
            "tree": tree,
            "params": {"argv": ["true"], "cwd": tree, "local_only": true},
        });
        let ask = || {
            let caller = runstav::service::LinkCaller {
                class: runstav::registry::Class::User,
                sid: None,
                job: None,
                conn_id: 0,
            };
            service.clone().forwarded(
                1,
                leidangr::port::calls::START_SEALED.into(),
                asked.clone(),
                Some(caller),
            )
        };
        let first = ask().await.expect("started").result;
        let second = ask().await.expect("answered").result;
        assert_eq!(first["id"], second["id"]);
        let jobs = inner.runner.list(None, false).await.expect("the jobs");
        assert_eq!(jobs.len(), 1, "{jobs:?}");
        service.prepare_stop().await;
        front.end_now().await;
    })
}

// each `disk.*` key reaches the service, the user's and a project's, so no default stands in for one
#[test]
fn the_service_declares_each_disk_setting() {
    assert!(NEEDS.settings.contains(&"disk.*"));
}

// a job's proxy knows the addresses of this machine
#[test]
fn the_composed_service_watches_the_addresses_of_this_machine() {
    saman::block_on_current(async {
        let hub_dir = tempfile::tempdir().unwrap();
        let (front, inner, service, answered, _hub) = started(hub_dir.path(), nothing).await;
        answered.expect("the settings are taken");
        let mut moved = inner.nevers.host_addrs.subscribe();
        let within = std::time::Duration::from_secs(10);
        let seen = moved.wait_for(|changes| *changes > 0);
        crate::clock::real_timeout(within, seen)
            .await
            .expect("the addresses are read")
            .expect("the watch");
        service.prepare_stop().await;
        front.end_now().await;
    })
}

fn one_project(method: &str) -> Result<Value, wire::Error> {
    Ok(match method {
        hub::PROJECTS => json!([{
            "id": "p1", "name": "app", "state": "Bound", "origins": ["o"], "roots": ["r"], "checkouts": []
        }]),
        _ => Value::Null,
    })
}

// the registry names projects from the hub's table, and a refusal of the hub's keeps its kind
#[test]
fn the_registry_reads_the_hubs_project_table() {
    saman::block_on_current(async {
        let inner = compose(&std::env::temp_dir().join("never-made").join("service"));
        let (service_end, _hub) = linked_try(one_project);
        assert!(inner.link.set(service_end).is_ok());
        let projects = Projects::new(Some(Arc::new(HubProjects(inner))));
        let names: Vec<String> = projects.list().await.into_iter().map(|p| p.name).collect();
        assert_eq!(names, ["app"]);
    })
}

#[test]
fn a_project_call_that_the_hub_refuses_keeps_its_kind() {
    saman::block_on_current(async {
        let inner = compose(&std::env::temp_dir().join("never-made").join("service"));
        let (service_end, _hub) = linked_try(|_| {
            Err(leidangr::port::wire_of(villa::Error::conflict(
                "name taken",
            )))
        });
        assert!(inner.link.set(service_end).is_ok());
        let got = HubProjects(inner).register_name("p1", "app").await;
        assert_eq!(got.map_err(|e| e.kind()), Err(villa::Kind::Conflict));
    })
}

fn a_card_waits(method: &str) -> Result<Value, wire::Error> {
    Ok(match method {
        hub::CARD_OPEN => json!(true),
        hub::CARD_POST => json!(Posted::Card(3)),
        hub::CARD_READ => json!(Some(CardRead::default())),
        _ => Value::Null,
    })
}

// a job's cards are the hub's: asked over the link, and the hub's word of a change wakes the job's loop
#[test]
fn a_jobs_cards_are_asked_of_the_hub() {
    saman::block_on_current(async {
        let inner = compose(&std::env::temp_dir().join("never-made").join("service"));
        let (service_end, _hub) = linked_try(a_card_waits);
        assert!(inner.link.set(service_end).is_ok());
        let service: Arc<dyn Handler> = Arc::new(Jobs(inner.clone()));
        let mut cards = HubCards(inner).open("x1", "s").expect("cards");
        let target = gleipnir::net::host::parse_target("host.drgnx.internal:80").expect("a target");
        assert_eq!(cards.post(&target).await, Posted::Card(3));
        assert_eq!(cards.read(vec![3]).await, Some(CardRead::default()));
        service.event(
            leidangr::port::hub_events::CARD_CHANGED,
            json!({"job": "x1"}),
        );
        let within = std::time::Duration::from_secs(10);
        crate::clock::real_timeout(within, cards.changed())
            .await
            .expect("the change wakes");
        assert_eq!(cards.seen(), 1);
    })
}

/// The hub's environment line, as the feed sends it after the settings.
async fn environment(service: &Arc<dyn Handler>, front: &crate::front::Front) -> u64 {
    service
        .clone()
        .call(
            leidangr::port::SHELL_ENV.into(),
            crate::runners_port::shell::vars(front),
            None,
        )
        .await
        .expect("the environment is taken")
        .generation
}

/// The front's providers' key variable that the defaults name, and a variable of the user's.
fn set_variables(front: &crate::front::Front) -> String {
    let key = front
        .provider_key_envs()
        .first()
        .cloned()
        .expect("a provider");
    // `set` refuses a name that looks like a secret, so the key is here as in a hub that was started with it
    let mut vars = front.shell_env.overlay();
    vars.extend([
        ("DRGNX_JOB_VARIABLE".into(), "of the user".into()),
        (key.clone(), "a secret".into()),
    ]);
    front.shell_env.replace(vars);
    key
}

// a provider's key variable is taken out in the hub: its value is not on the wire, and its name is
#[test]
fn a_provider_key_is_not_in_the_environment_that_the_hub_sends() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let front = crate::runner::graph_plan_tests::front(dir.path()).await;
        let key = set_variables(&front);
        let sent = crate::runners_port::shell::vars(&front).to_string();
        assert!(sent.contains("of the user"), "{key}");
        assert!(!sent.contains("a secret"), "the value of {key} crossed");
        assert!(sent.contains(&key), "{key} is not named");
        front.end_now().await;
    })
}

// the queue waits for the environment, and takes each change of it for the next job
#[test]
fn the_queue_opens_with_the_hubs_environment_and_takes_its_changes() {
    saman::block_on_current(async {
        let hub_dir = tempfile::tempdir().unwrap();
        let front = crate::runner::graph_plan_tests::front(hub_dir.path()).await;
        set_variables(&front);
        let data = front.settings.view_data(NEEDS.settings);
        let inner = compose(&hub_dir.path().join("service").join("runners"));
        let service: Arc<dyn Handler> = Arc::new(Jobs(inner.clone()));
        let (service_end, _hub) = linked_try(nothing);
        service.linked(service_end);
        service
            .clone()
            .call(runstav::service::SETTINGS.into(), data, None)
            .await
            .expect("the settings are taken");
        assert!(!inner.runner.is_open(), "open with no environment");
        environment(&service, &front).await;
        assert!(inner.runner.is_open(), "not open");
        assert_eq!(
            inner.shell.var_os("DRGNX_JOB_VARIABLE"),
            Some("of the user".into())
        );
        // a change, larger than any process could have, and a new key variable
        let large = "v".repeat(8 << 20);
        let (ours, theirs) = UnixStream::pair().unwrap();
        let (hub_end, _from_service) = Link::open(ours);
        let (_service_end, mut from_hub) = Link::open(theirs);
        assert!(
            hub_end.event(
                leidangr::port::SHELL_ENV,
                json!({"generation": 9, "vars": [["DRGNX_LARGE", large]], "key_envs": ["NEW_KEY"]}),
            ),
            "the line is too long for the link"
        );
        let Some(Incoming::Event(event)) = from_hub.recv().await else {
            panic!("no event");
        };
        service.event(&event.event, event.data);
        assert_eq!(
            inner.shell.var_os("DRGNX_LARGE").map(|v| v.len()),
            Some(8 << 20)
        );
        assert_eq!(*inner.key_envs.read().unwrap(), ["NEW_KEY"]);
        service.ended();
        assert!(inner.shell.overlay().is_empty(), "kept after the link");
        service.prepare_stop().await;
        front.end_now().await;
    })
}

/// The user on the client's connection 7.
fn on_seven() -> runstav::service::LinkCaller {
    runstav::service::LinkCaller {
        class: runstav::registry::Class::User,
        sid: None,
        job: None,
        conn_id: 7,
    }
}

// a client that goes with no word: what it followed ends when the hub says that its connection closed
#[test]
fn a_closed_connection_ends_what_it_follows() {
    saman::block_on_current(async {
        let hub_dir = tempfile::tempdir().unwrap();
        let (front, inner, service, answered, _hub) = started(hub_dir.path(), nothing).await;
        answered.expect("the settings are taken");
        let follow = "jobs/tests/subscribe".to_string();
        let followed = service
            .clone()
            .call(follow, json!({"ids": []}), Some(on_seven()));
        followed.await.expect("subscribed");
        service.event(hub_events::CONN_CLOSED, json!({"conn": 7}));
        let queue = inner.runner.queue().expect("the queue");
        assert!(!queue.tests_feed().unsubscribe(7, &[]), "still followed");
        service.prepare_stop().await;
        front.end_now().await;
    })
}

// the call to follow is open when its connection closes, and follows only after it: nobody would end that
#[test]
fn a_call_that_is_open_at_the_close_leaves_nothing_followed() {
    saman::block_on_current(async {
        let hub_dir = tempfile::tempdir().unwrap();
        let (front, inner, service, answered, _hub) = started(hub_dir.path(), nothing).await;
        answered.expect("the settings are taken");
        let follow = "jobs/tests/subscribe".to_string();
        let open = service
            .clone()
            .call(follow, json!({"ids": []}), Some(on_seven()));
        service.event(hub_events::CONN_CLOSED, json!({"conn": 7}));
        open.await.expect("subscribed");
        let queue = inner.runner.queue().expect("the queue");
        assert!(!queue.tests_feed().unsubscribe(7, &[]), "still followed");
        service.prepare_stop().await;
        front.end_now().await;
    })
}

/// Check CHECK of INNER's queue, with one stage, job JOB, which has ended.
async fn ended_check(inner: &Arc<Inner>, check: &str, job: &str) {
    use leidangr::runners::checks::{CheckRec, StageRec};
    let queue = inner.runner.queue().expect("the queue");
    let (check, job) = (check.to_string(), job.to_string());
    let ended = crate::clock::blocking(move |_b| {
        queue.adopt_on_owner(&job, forseti::Priority::P3, 100);
        let rec = CheckRec {
            check,
            project: "p".into(),
            tree: "t".into(),
            commit: None,
            worktree: None,
            tag: None,
            role: Default::default(),
            stages: vec![StageRec {
                stage: "test".into(),
                job: job.clone(),
                command: None,
                filter: None,
                needs: vec![],
            }],
            artifacts: vec![],
            submitter: "user".into(),
            pipeline: vec![],
            refused: None,
        };
        queue.open_check_on_owner(rec, Default::default());
        let pass = leidangr::runners::queue::Exited::new(forseti::Verdict::Pass, 1.0);
        queue.ended_on_owner(&job, pass, 101);
        queue.release_on_owner(&job);
    });
    ended.await.expect("ended");
}

/// The checks whose end the service holds.
async fn held(inner: &Arc<Inner>) -> Vec<String> {
    let queue = inner.runner.queue().expect("the queue");
    let ends = queue.check_ends().await.expect("the ends");
    ends.into_iter().map(|e| e.check).collect()
}

// the end of a check is the service's until the hub answers for it: a hub that fails leaves it, the next end tells it
// again, and so does the next start
#[test]
fn an_end_of_a_check_is_kept_until_the_hub_answers_for_it() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    saman::block_on_current(async {
        let hub_dir = tempfile::tempdir().unwrap();
        let asked = Arc::new(AtomicUsize::new(0));
        let count = asked.clone();
        let busy = move |method: &str| {
            if method == hub::CHECK_ENDED {
                count.fetch_add(1, Ordering::SeqCst);
                return Err(wire::Error::new(ErrorCode::Internal, "the store is busy"));
            }
            nothing(method)
        };
        let (front, inner, service, answered, _hub) = started(hub_dir.path(), busy).await;
        answered.expect("the settings are taken");
        let told = async |n: usize| {
            skuld::wait_until_async("the hub is told", 10, async || {
                (asked.load(Ordering::SeqCst) >= n).then_some(())
            })
            .await;
        };
        ended_check(&inner, "c1", "x1").await;
        told(1).await;
        ended_check(&inner, "c2", "x2").await;
        // c1 again, and c2
        told(3).await;
        assert_eq!(held(&inner).await, ["c1", "c2"]);
        service.prepare_stop().await;
        front.end_now().await;
        drop((inner, front));

        let (front, inner, service, answered, _hub) = started(hub_dir.path(), nothing).await;
        answered.expect("the settings are taken");
        skuld::wait_until_async("the ends are answered for", 10, async || {
            held(&inner).await.is_empty().then_some(())
        })
        .await;
        service.prepare_stop().await;
        front.end_now().await;
    })
}

// a proxy can hold a password: no variable that names one is in the environment of the service's process
#[test]
fn no_proxy_variable_is_in_the_environment_of_the_service() {
    for name in bifrost::upstream::PROXY_VARS {
        assert!(!NEEDS.env.contains(name), "{name}");
        assert!(
            !NEEDS.env_prefixes.iter().any(|p| name.starts_with(p)),
            "{name}"
        );
    }
}

// a runner that is down will tell no set: the hub is told that, and does not take each session as busy
#[test]
fn the_composed_service_says_that_its_runner_is_down() {
    saman::block_on_current(async {
        let hub_dir = tempfile::tempdir().unwrap();
        let store = hub_dir.path().join("jobs.db");
        crate::clock::blocking(move |b| eitri::fs::create_dir_all(b, store).expect("made"))
            .await
            .expect("the folder");
        let front = crate::runner::graph_plan_tests::front(hub_dir.path()).await;
        let data = front.settings.view_data(NEEDS.settings);
        let service = composed(&hub_dir.path().join("service").join("runners"));
        let (ours, theirs) = UnixStream::pair().unwrap();
        let (service_end, mut from_hub) = Link::open(ours);
        let (hub_end, mut from_service) = Link::open(theirs);
        saman::spawn("test:service-end", async move {
            while from_hub.recv().await.is_some() {}
        })
        .detach("ends with the link");
        let (told, mut sets) = tokio::sync::mpsc::unbounded_channel();
        saman::spawn("test:hub-end", async move {
            while let Some(message) = from_service.recv().await {
                match message {
                    Incoming::Event(e) if e.event == leidangr::port::live::SET => {
                        if told.send(e.data).is_err() {
                            return;
                        }
                    }
                    Incoming::Request(r) => hub_end.answer(
                        r.id,
                        Ok(LinkAnswer {
                            id: r.id,
                            result: nothing(&r.method).unwrap_or_default(),
                            ignored: Vec::new(),
                            generation: 0,
                        }),
                    ),
                    _ => {}
                }
            }
        })
        .detach("ends with the link");
        service.linked(Arc::new(service_end));
        service
            .clone()
            .call(runstav::service::SETTINGS.into(), data, None)
            .await
            .expect("the settings are taken");
        environment(&service, &front).await;
        let within = std::time::Duration::from_secs(10);
        let set = crate::clock::real_timeout(within, sets.recv())
            .await
            .expect("the hub is told that the runner is down")
            .expect("the hub");
        let set: leidangr::port::live::Set = serde_json::from_value(set).unwrap();
        assert!(set.down, "{set:?}");
        service.prepare_stop().await;
        front.end_now().await;
    })
}

/// A hub that keeps one runner, `box`.
#[cfg(feature = "test-hooks")]
fn one_runner(method: &str) -> Result<Value, wire::Error> {
    if method == hub::RUNNER_ROWS {
        return Ok(json!([{
            "name": "box", "host": "box", "trust": "mine", "role": "dedicated", "accept": "all", "root": "/r",
            "prefix": "drgnx-", "bundle": "b", "arch": "x86_64", "os": "fedora 45", "cores": 8, "mem_mib": 16000,
            "disk_free_gb": 100, "podman": "", "linger": true, "landlock_abi": 0
        }]));
    }
    no_keys(method)
}

// a link that is lost is dialled again by the service itself
#[cfg(feature = "test-hooks")]
#[test]
fn the_service_dials_a_lost_runner_again() {
    crate::clock::on_virtual(async {
        let hub_dir = tempfile::tempdir().unwrap();
        let front = crate::runner::graph_plan_tests::front(hub_dir.path()).await;
        let data = front.settings.view_data(NEEDS.settings);
        let inner = compose(&hub_dir.path().join("service").join("runners"));
        let played = hub_dir.path().join("played");
        let made = played.clone();
        crate::clock::blocking(move |b| eitri::fs::create_dir_all(b, made).expect("made"))
            .await
            .expect("the folder");
        inner.played.set(played.clone()).expect("not set before");
        let service: Arc<dyn Handler> = Arc::new(Jobs(inner.clone()));
        let (service_end, _hub) = linked_try(one_runner);
        service.linked(service_end);
        service
            .clone()
            .call(runstav::service::SETTINGS.into(), data, None)
            .await
            .expect("the settings are taken");
        // a runner that was linked once and lost its link: the first link is dropped at once
        let listens = tokio::net::UnixListener::bind(played.join("box.sock")).expect("bound");
        let (dropped, first) = tokio::sync::oneshot::channel();
        let (dialled, second) = tokio::sync::oneshot::channel();
        saman::spawn("test:accept", async move {
            drop(listens.accept().await);
            saman::delivered(dropped.send(()), "test: the first link");
            let again = listens.accept().await.is_ok();
            saman::delivered(dialled.send(again), "test: the second link");
        })
        .detach("ends with the test's runtime");
        environment(&service, &front).await;
        // the dials run on other threads too: each is waited for by its event, in real time
        let within = std::time::Duration::from_secs(10);
        crate::clock::real_timeout(within, first)
            .await
            .expect("a first dial")
            .expect("the link is dropped");
        let redialled = async {
            let mut second = second;
            loop {
                crate::clock::advance(std::time::Duration::from_secs(1)).await;
                let step = std::time::Duration::from_millis(20);
                if let Ok(done) = crate::clock::real_timeout(step, &mut second).await {
                    break done;
                }
            }
        };
        let redialled = crate::clock::real_timeout(within, redialled).await;
        assert!(matches!(redialled, Ok(Ok(true))), "no second dial");
        service.prepare_stop().await;
        front.end_now().await;
    })
}

// settings that do not read change nothing, and `status` says so until some that read have come
#[test]
fn settings_that_do_not_read_are_a_row_of_status() {
    saman::block_on_current(async {
        let hub_dir = tempfile::tempdir().unwrap();
        let (front, _inner, service, answered, _hub) = started(hub_dir.path(), nothing).await;
        answered.expect("the settings are taken");
        let data = front.settings.view_data(NEEDS.settings);
        let mut bad = data.clone();
        bad["values"]["jobs.wait-limit"] = json!("soon");
        let rows = async || {
            let status = service
                .clone()
                .call(leidangr::port::calls::STATUS.into(), Value::Null, None)
                .await
                .expect("the status");
            status.result["degraded"].to_string()
        };
        service.event(runstav::service::SETTINGS, bad);
        let said = rows().await;
        assert!(said.contains(r#""kind":"settings""#), "{said}");
        assert!(said.contains("jobs.wait-limit"), "{said}");
        service.event(runstav::service::SETTINGS, data);
        let said = rows().await;
        assert!(!said.contains(r#""kind":"settings""#), "{said}");
        service.prepare_stop().await;
        front.end_now().await;
    })
}
