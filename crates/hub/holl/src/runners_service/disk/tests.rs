//! The service's side: what the hub says of its items is what the engine gets; no answer removes nothing.

use super::super::compose::{Jobs, compose};
use super::*;
use crate::link::{Incoming, Link};
use crate::service_child::Handler;
use leidangr::port::hub;
use runstav::service::LinkAnswer;
use runstav::wire::{self, ErrorCode};
use serde_json::{Value, json};
use tokio::net::UnixStream;

fn item(id: &str) -> Value {
    json!({"id": id, "kind": "recording", "owner": "o", "machine": "local", "bytes": 3, "last_used": 1,
        "created": 1, "trust": forseti::JobTrust::Private})
}

/// The service's end of a link whose hub answers each call with `answer`.
fn linked(answer: fn(&str, &Value) -> Result<Value, wire::Error>) -> (Arc<Link>, Arc<Link>) {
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
                    answer(&r.method, &r.params).map(|result| LinkAnswer {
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

/// ASK of the `recordings` source of a service linked to a hub that answers `answer`, on a blocking thread.
async fn asked<T: Send + 'static>(
    answer: fn(&str, &Value) -> Result<Value, wire::Error>,
    ask: fn(&saman::Blocking, &HubSource) -> T,
) -> T {
    let dir = tempfile::tempdir().unwrap();
    let inner = compose(&dir.path().join("service").join("runners"));
    let (service_end, _hub) = linked(answer);
    Arc::new(Jobs(inner.clone())).linked(service_end);
    let source = HubSource::all(&inner, &tokio::runtime::Handle::current())
        .into_iter()
        .find(|s| s.name == "recordings")
        .expect("a source");
    crate::clock::blocking(move |b| ask(b, &source))
        .await
        .expect("asked")
}

fn has_two(method: &str, params: &Value) -> Result<Value, wire::Error> {
    Ok(match method {
        hub::DISK_ITEMS if params["from"] == 0 => json!({"items": [item("a")], "next": 1}),
        hub::DISK_ITEMS => json!({"items": [item("b")], "next": null}),
        hub::DISK_ACTIVE => json!(["a"]),
        hub::DISK_LIVE => json!([]),
        hub::DISK_REMOVE => json!([{"id": "b", "outcome": {"Removed": {"bytes": 3}}}]),
        _ => Value::Null,
    })
}

fn says_nothing(_: &str, _: &Value) -> Result<Value, wire::Error> {
    Err(wire::Error::new(ErrorCode::Internal, "the store is busy"))
}

#[test]
fn what_the_hub_says_of_its_items_is_what_the_engine_gets() {
    saman::block_on_current(async {
        let ids = asked(has_two, |b, s| {
            let ids: Vec<String> = s
                .items(b, 0)
                .expect("items")
                .into_iter()
                .map(|i| i.id)
                .collect();
            (
                ids,
                s.active(b),
                s.live(b, "b"),
                s.remove(b, "b").expect("removed"),
            )
        })
        .await;
        assert_eq!(ids.0, ["a", "b"], "each part");
        assert_eq!(ids.1, BTreeSet::from(["a".to_string()]));
        assert!(!ids.2);
        assert_eq!(ids.3, 3);
    })
}

#[test]
fn a_hub_that_does_not_answer_keeps_each_item() {
    saman::block_on_current(async {
        let said = asked(says_nothing, |b, s| {
            (
                s.items(b, 0).is_err(),
                s.live(b, "a"),
                s.remove(b, "a").is_err(),
            )
        })
        .await;
        assert_eq!(said, (true, true, true));
    })
}
