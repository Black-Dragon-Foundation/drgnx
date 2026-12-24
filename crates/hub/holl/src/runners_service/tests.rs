//! What the service's side holds when the hub's answer is not enough: the generation that an answer carries, the parts
//! of a record that is larger than a line, and no answer.

use super::*;
use crate::link::Incoming;
use leidangr::port::{HistoryPart, HistoryRecord, SendModeSet, hub};
use runstav::line::MAX_HUB_LINE;
use runstav::service::LinkAnswer;
use serde_json::json;
use std::sync::Mutex;
use tokio::net::UnixStream;

/// What the fake hub was asked: the method and the params of each call.
type Asked = Arc<Mutex<Vec<(String, Value)>>>;

/// A port whose hub answers each call with `answer(method)`.
fn port(answer: fn(&str) -> Value) -> (Arc<Port>, Arc<Link>, Asked) {
    let (service_end, hub_end, asked) = linked(answer);
    (Arc::new(Port::new(service_end)), hub_end, asked)
}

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
        json!(SendModeSet {
            by: "user".into(),
            settings: 5,
        })
    } else {
        Value::Null
    }
}

// an answer can overtake the settings that it speaks of: it is taken when they have arrived
#[test]
fn a_send_mode_is_set_when_its_settings_have_arrived() {
    crate::clock::on_virtual(async {
        let (port, _hub, _) = port(set_at_five);
        port.settings_arrived(4);
        let theirs = port.clone();
        let set = saman::spawn("test:set", async move {
            theirs.set_send_mode(7, Vec::new(), "all".into()).await
        });
        port.settings_arrived(5);
        let within = std::time::Duration::from_secs(10);
        let by = crate::clock::real_timeout(within, set)
            .await
            .expect("in time")
            .expect("the task")
            .expect("set");
        assert_eq!(by, "user");
    })
}

#[test]
fn settings_that_do_not_arrive_are_no_answer() {
    crate::clock::on_virtual(async {
        let (port, _hub, _) = port(set_at_five);
        port.settings_arrived(4);
        let theirs = port.clone();
        let set = saman::spawn("test:set", async move {
            theirs.set_send_mode(7, Vec::new(), "all".into()).await
        });
        crate::clock::advance(GENERATION_WITHIN + std::time::Duration::from_secs(1)).await;
        let within = std::time::Duration::from_secs(10);
        let got = crate::clock::real_timeout(within, set)
            .await
            .expect("in time")
            .expect("the task");
        assert!(got.is_err(), "set with no settings: {got:?}");
    })
}

// a record larger than a line reaches the hub whole, in parts
#[test]
fn a_record_larger_than_a_line_goes_in_parts() {
    saman::block_on_current(async {
        let (port, _hub, asked) = port(|_| Value::Null);
        let big: Vec<u8> = (0..MAX_HUB_LINE + 4096).map(|i| (i % 251) as u8).collect();
        let writes = vec![("big".into(), Some(big.clone())), ("gone".into(), None)];
        port.record_history(Path::new("/tree"), writes, None, "local", 1.0)
            .await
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

#[test]
fn a_thing_of_the_disk_is_in_use_while_the_hub_does_not_answer() {
    saman::block_on_current(async {
        let (port, hub_end, _) = port(|_| Value::Null);
        hub_end.close();
        assert!(port.disk_live("streams/a").await);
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
        let (service_end, _hub, _) = linked(|_| Value::Null);
        service.linked(service_end);
        let answered = service
            .clone()
            .call(runstav::service::SETTINGS.into(), data, None)
            .await
            .expect("the settings are taken");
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
                            result: Value::Null,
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
                            result: Value::Null,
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
        let answered = service
            .clone()
            .call(runstav::service::SETTINGS.into(), data, None)
            .await
            .expect("the settings are taken");
        assert!(answered.generation > 0, "no generation");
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
