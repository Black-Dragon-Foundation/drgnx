//! A machine's reserve is the user's setting, which the hub writes: `runner profile --dedicated-reserve-mib` through the
//! composed service, with the hub's own handler on the other end of the link. The runner `box` is recorded and no link to it
//! is up: a reserve is written without one. `runner add --reserve-mib` is the conformance row
//! `runners/runner-add-writes-the-reserve`.

use super::*;
use crate::front::Front;
use crate::link::Incoming;
use crate::service_child::Handler;
use leidangr::runners::registry::UrdrStore;
use runstav::registry::Class;
use runstav::service::{LinkAnswer, LinkCaller, SETTINGS};
use runstav::wire::{self, ErrorCode};
use serde_json::json;
use std::path::Path;
use tokio::net::UnixStream;

/// What the hub does when the service asks it to write a reserve.
#[derive(Clone, Copy)]
enum AtWrite {
    Writes,
    Refuses,
    /// The link ends, and nothing was written.
    Goes,
}

const REFUSAL: &str = "the settings file cannot be written";

/// No event is waited for longer than this: a red, never a hang.
const WITHIN: Duration = Duration::from_secs(10);

struct Rig {
    front: Arc<Front>,
    inner: Arc<compose::Inner>,
    service: Arc<dyn Handler>,
    _hub: Arc<Link>,
    _runtime: urdr::Store,
}

/// The service with its queue open, linked to a hub that does AT_WRITE. The hub does not send its settings again: a test
/// says when they arrive.
async fn rig(dir: &Path, at_write: AtWrite) -> Rig {
    let front = crate::runner::graph_plan_tests::front(dir).await;
    let config = dir.to_path_buf();
    let (_runtime, db) =
        crate::clock::blocking(move |b| vitni::runtime_db::open(b, &config).expect("runtime.db"))
            .await
            .expect("a blocking thread");
    front.settings.open(dir.to_path_buf(), db);
    front.settings.refresh().await;
    let front = Arc::new(front);
    let record = json!({
        "name": "box", "host": "box", "trust": "mine", "role": "dedicated", "accept": "all", "root": "/r",
        "prefix": "drgnx-", "bundle": "b", "arch": "x86_64", "os": "fedora 45", "linger": true
    });
    let record: Record = serde_json::from_value(record).expect("a record");
    records(&front).put(&record).await.expect("kept");

    let inner = compose(&dir.join("service").join("runners"));
    // no runner of this folder listens: nothing is dialled over ssh
    inner
        .played
        .set(dir.join("played"))
        .expect("not set before");
    let service: Arc<dyn Handler> = Arc::new(Jobs(inner.clone()));
    let (ours, theirs) = UnixStream::pair().expect("a pair");
    let (service_end, mut from_hub) = Link::open(ours);
    let (hub_end, mut from_service) = Link::open(theirs);
    let hub_end = Arc::new(hub_end);
    saman::spawn("test:service-end", async move {
        while from_hub.recv().await.is_some() {}
    })
    .detach("ends with the link");
    let hub = crate::runners_port::handler(front.clone(), Default::default());
    let answers = hub_end.clone();
    saman::spawn("test:hub-end", async move {
        while let Some(message) = from_service.recv().await {
            let Incoming::Request(r) = message else {
                continue;
            };
            let reply = match at_write {
                AtWrite::Refuses if r.method == hub::RESERVE_WRITE => {
                    Err(wire::Error::new(ErrorCode::Internal, REFUSAL))
                }
                AtWrite::Goes if r.method == hub::RESERVE_WRITE => {
                    answers.close();
                    return;
                }
                _ => hub.clone().call(r.method, r.params, r.caller).await,
            };
            answers.answer(
                r.id,
                reply.map(|served| LinkAnswer {
                    id: r.id,
                    result: served.result,
                    ignored: served.ignored,
                    generation: served.generation,
                }),
            );
        }
    })
    .detach("ends with the link");
    service.linked(Arc::new(service_end));
    let environment = crate::runners_port::shell::vars(&front);
    for (line, data) in [
        (SETTINGS, front.settings.view_data(NEEDS.settings)),
        (leidangr::port::SHELL_ENV, environment),
    ] {
        service
            .clone()
            .call(line.into(), data, None)
            .await
            .expect("the hub's line is taken");
    }
    Rig {
        front,
        inner,
        service,
        _hub: hub_end,
        _runtime,
    }
}

fn records(front: &Front) -> UrdrStore {
    UrdrStore(front.writer.db.clone())
}

impl Rig {
    /// The user's `runners/set` of `box` with PARAMS, on its own task.
    fn sets(&self, mut params: Value) -> saman::Task<Result<Value, wire::Error>> {
        params["name"] = json!("box");
        let user = LinkCaller {
            class: Class::User,
            sid: None,
            job: None,
            conn_id: 1,
        };
        let asked = self
            .service
            .clone()
            .call("runners/set".into(), params, Some(user));
        saman::spawn("test:set", async move {
            asked.await.map(|served| served.result)
        })
    }

    /// The setting of the machine's dedicated reserve as the hub has it now.
    fn reserve(&self) -> Option<u64> {
        let (sizing, _) = self.front.settings.effective("jobs.sizing", None)?;
        sizing["machine"]["box"]["dedicated-reserve-mib"].as_u64()
    }

    async fn role(&self) -> Value {
        let kept = records(&self.front).list().await.expect("the records");
        let kept = kept.iter().find(|r| r.name == "box").expect("box");
        json!(kept.role)
    }

    async fn end(self) {
        self.service.prepare_stop().await;
        self.front.end_now().await;
    }
}

/// SET, ended.
async fn answer(set: saman::Task<Result<Value, wire::Error>>) -> Result<Value, wire::Error> {
    crate::clock::real_timeout(WITHIN, set)
        .await
        .expect("in time")
        .expect("the task")
}

// the answer shows the value that was set, so it waits for the settings of its own write
#[test]
fn a_reserve_is_answered_when_its_setting_is_in_the_service() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().expect("a folder");
        let r = rig(dir.path(), AtWrite::Writes).await;
        assert_eq!(r.reserve(), None);
        let set = r.sets(json!({"dedicated_reserve_mib": 4096}));
        // it waits for the settings, or it has ended without them
        let waits = crate::clock::real_timeout(WITHIN, async {
            while r.inner.generation.receiver_count() == 0 && !set.is_finished() {
                tokio::task::yield_now().await;
            }
        });
        waits.await.expect("the hub was asked");
        assert!(!set.is_finished(), "answered before its setting arrived");
        assert_eq!(r.reserve(), Some(4096), "the user's setting");
        r.service
            .event(SETTINGS, r.front.settings.view_data(NEEDS.settings));
        let row = answer(set).await.expect("set");
        assert_eq!(row["dedicated_reserve_mib"], json!(4096), "{row}");
        r.end().await;
    })
}

// the user reads why, and the role that came with the reserve is not changed without it
#[test]
fn a_reserve_that_the_hub_refuses_changes_nothing() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().expect("a folder");
        let r = rig(dir.path(), AtWrite::Refuses).await;
        let set = r.sets(json!({"role": "shared", "dedicated_reserve_mib": 4096}));
        let refused = answer(set).await.expect_err("the hub refused it");
        assert!(refused.message.contains(REFUSAL), "{refused:?}");
        assert_eq!(r.role().await, json!("dedicated"));
        assert_eq!(r.reserve(), None);
        r.end().await;
    })
}

#[test]
fn a_reserve_that_the_hub_does_not_answer_is_said_and_changes_nothing() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().expect("a folder");
        let r = rig(dir.path(), AtWrite::Goes).await;
        let set = r.sets(json!({"dedicated_reserve_mib": 4096}));
        let lost = answer(set).await.expect_err("no hub answered");
        assert!(lost.message.contains("the hub does not answer"), "{lost:?}");
        assert_eq!(r.role().await, json!("dedicated"));
        assert_eq!(r.reserve(), None);
        r.end().await;
    })
}
