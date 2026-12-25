//! The jobs service's leases against a hub that the test plays: the order of the names and the answers, and the ends of
//! the link.

use super::super::GENERATION_WITHIN;
use super::super::compose::{Jobs, NEEDS, compose};
use super::*;
use crate::link::Incoming;
use crate::service_child::Handler;
use leidangr::port::KEY_NAMES;
use leidangr::runners::keys::{Look, Undelivered};
use leidangr::runners::queue::{Placement, Submit, blank_spec};
use runstav::methods::runners::KeyPurpose;
use runstav::service::{LinkAnswer, LinkRequest};
use secrecy::ExposeSecret;
use std::time::Duration;
use tokio::net::UnixStream;
use tokio::sync::mpsc;

/// The real time in which a test's step ends, or the test fails.
const WITHIN: Duration = Duration::from_secs(10);
/// Longer than each bound of the service: the job itself does not give up first.
const PATIENT: Duration = Duration::from_secs(1_000_000);

/// The service, linked, and the hub's end of its link.
struct Rig {
    _dir: tempfile::TempDir,
    jobs: Arc<Jobs>,
    hub: Arc<Link>,
    asks: mpsc::UnboundedReceiver<LinkRequest>,
}

fn rig() -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("service").join("runners");
    let jobs = Arc::new(Jobs(compose(&folder)));
    let (ours, theirs) = UnixStream::pair().unwrap();
    let (service_end, mut from_hub) = Link::open(ours);
    let (hub, mut from_service) = Link::open(theirs);
    let hub = Arc::new(hub);
    saman::spawn("test:service-end", async move {
        while from_hub.recv().await.is_some() {}
    })
    .detach("ends with the link");
    let (told, asks) = mpsc::unbounded_channel();
    let answers = hub.clone();
    saman::spawn("test:hub-end", async move {
        while let Some(message) = from_service.recv().await {
            let Incoming::Request(r) = message else {
                continue;
            };
            if r.method != hub::SECRET_LEASE {
                // the start of the queue waits for an answer; the hub has no record of a runner
                let result = if r.method == hub::RUNNER_ROWS {
                    json!([])
                } else {
                    Value::Null
                };
                answers.answer(r.id, answered(r.id, result));
            } else if told.send(r).is_err() {
                return;
            }
        }
    })
    .detach("ends with the link");
    jobs.linked(Arc::new(service_end));
    Rig {
        _dir: dir,
        jobs,
        hub,
        asks,
    }
}

fn answered(id: u64, result: Value) -> crate::link::Reply {
    Ok(LinkAnswer {
        id,
        result,
        ignored: Vec::new(),
        generation: 0,
    })
}

impl Rig {
    fn keys(&self) -> &leidangr::runners::keys::Keys {
        &self.jobs.0.keys
    }

    /// The hub tells its names: it holds HELD, and all are listed.
    fn names(&self, generation: u64, held: &[&str]) {
        let set: std::collections::BTreeSet<String> = held.iter().map(|n| n.to_string()).collect();
        let names = KeyNames {
            generation,
            held: set.clone(),
            listed: set,
        };
        self.jobs.event(KEY_NAMES, json!(names));
    }

    /// The next lease that the service asks for.
    async fn asked(&mut self) -> (u64, LeaseAsk) {
        let r = crate::clock::real_timeout(WITHIN, self.asks.recv())
            .await
            .expect("no lease is asked for")
            .expect("the link");
        (r.id, serde_json::from_value(r.params).unwrap())
    }

    fn answer(&self, id: u64, result: Value) {
        self.hub.answer(id, answered(id, result));
    }

    /// Job x1 waits for `TOKEN`.
    fn waits(&self) -> saman::Task<Result<String, Undelivered>> {
        let keys = self.jobs.0.keys.clone();
        saman::spawn("test:waits", async move {
            keys.wait_for("x1", "TOKEN", PATIENT)
                .await
                .map(|v| v.expose_secret().to_string())
        })
    }

    fn has_token(&self) -> bool {
        matches!(
            self.keys().look("x1", "TOKEN", KeyPurpose::Job),
            Look::Here(_)
        )
    }
}

fn token() -> SecretLease {
    SecretLease {
        job: "x1".into(),
        name: "TOKEN".into(),
        purpose: KeyPurpose::Job,
    }
}

fn given(generation: u64, value: &str) -> Value {
    json!(Leased {
        generation,
        answer: Lease::Value(value.into()),
    })
}

async fn ended(waits: saman::Task<Result<String, Undelivered>>) -> Result<String, Undelivered> {
    crate::clock::real_timeout(WITHIN, waits)
        .await
        .expect("the job waits on")
        .expect("the task")
}

// the hub holds two keys and the job waits for one: that one alone is asked for, and it is here after the answer
#[test]
fn a_job_gets_the_key_that_it_waits_for_and_no_other_is_asked() {
    crate::clock::on_virtual(async {
        let mut rig = rig();
        rig.names(1, &["TOKEN", "OTHER"]);
        let waits = rig.waits();
        let (id, ask) = rig.asked().await;
        assert_eq!(ask.lease, token());
        rig.answer(id, given(1, "v1"));
        assert_eq!(ended(waits).await, Ok("v1".to_string()));
        assert!(rig.asks.try_recv().is_err(), "a second lease");
    })
}

// an answer that is newer than the names here is not used before those names come
#[test]
fn an_answer_that_overtakes_the_names_waits_for_them() {
    crate::clock::on_virtual(async {
        let rig = rig();
        rig.names(1, &["TOKEN"]);
        rig.keys().leases(|l| l.want([token()]));
        let leased = rig.jobs.0.clone();
        let mut taken =
            std::pin::pin!(async move { leased.leased(&token(), given(2, "v2")).await });
        // the first poll: the names of generation 2 are not here
        let early = std::future::poll_fn(|cx| {
            std::task::Poll::Ready(std::future::Future::poll(taken.as_mut(), cx).is_ready())
        });
        assert!(!early.await, "taken with the names of generation 1");
        assert!(!rig.has_token(), "used with the names of generation 1");
        rig.names(2, &["TOKEN"]);
        rig.keys().leases(|l| l.want([token()]));
        let taken = crate::clock::real_timeout(WITHIN, taken)
            .await
            .expect("the names are here");
        assert!(taken && rig.has_token());
        // and an answer from before the names that are here is no longer good
        rig.names(3, &["TOKEN"]);
        rig.keys().leases(|l| l.want([token()]));
        let old = rig.jobs.0.leased(&token(), given(2, "v2")).await;
        assert!(!old && !rig.has_token(), "an old value");
    })
}

// the names of an answer never come: the wait has a bound, and the job hears why
#[test]
fn an_answer_whose_names_do_not_come_ends_the_wait_with_the_reason() {
    crate::clock::on_virtual(async {
        let mut rig = rig();
        rig.names(1, &["TOKEN"]);
        let waits = rig.waits();
        let (id, _) = rig.asked().await;
        rig.answer(id, given(9, "v9"));
        let ended = async {
            // the answer comes over a socket: the bound is armed at some step of this loop
            while !waits.is_finished() {
                crate::clock::advance(GENERATION_WITHIN).await;
                tokio::task::yield_now().await;
            }
            waits.await.expect("the task")
        };
        let got = crate::clock::real_timeout(WITHIN, ended)
            .await
            .expect("the job waits on");
        assert!(
            matches!(&got, Err(Undelivered::Refused(why)) if why.contains("have not arrived")),
            "{got:?}"
        );
    })
}

#[test]
fn a_refusal_of_the_hub_ends_the_wait_with_its_reason() {
    crate::clock::on_virtual(async {
        let mut rig = rig();
        rig.names(1, &["TOKEN"]);
        let waits = rig.waits();
        let (id, _) = rig.asked().await;
        let answer = Lease::Refused("not on the list".into());
        rig.answer(
            id,
            json!(Leased {
                generation: 1,
                answer,
            }),
        );
        let why = Undelivered::Refused("not on the list".into());
        assert_eq!(ended(waits).await, Err(why));
    })
}

// an answer that does not read can hold the value: no word of it is in the reason
#[test]
fn an_answer_that_does_not_read_is_not_quoted() {
    crate::clock::on_virtual(async {
        let mut rig = rig();
        rig.names(1, &["TOKEN"]);
        let waits = rig.waits();
        let (id, _) = rig.asked().await;
        rig.answer(
            id,
            json!({"generation": "a-secret", "answer": {"a-secret": 1}}),
        );
        let Err(Undelivered::Refused(why)) = ended(waits).await else {
            panic!("no reason");
        };
        assert!(
            why.contains("does not read") && !why.contains("a-secret"),
            "{why}"
        );
    })
}

// the hub goes away while it is asked: that is no refusal, which would end the job
#[test]
fn a_hub_that_goes_away_refuses_nothing() {
    crate::clock::on_virtual(async {
        let rig = rig();
        rig.names(1, &["TOKEN"]);
        let link = rig.jobs.0.link.get().unwrap().clone();
        rig.keys().leases(|l| l.want([token()]));
        rig.hub.close();
        crate::clock::real_timeout(WITHIN, rig.jobs.0.lease(&link, token()))
            .await
            .expect("it waits for a hub that is gone");
        let look = rig.keys().look("x1", "TOKEN", KeyPurpose::Job);
        assert!(matches!(look, Look::Missing), "refused by no hub");
    })
}

#[test]
fn the_end_of_the_link_drops_what_was_leased() {
    crate::clock::on_virtual(async {
        let mut rig = rig();
        rig.names(1, &["TOKEN"]);
        let waits = rig.waits();
        let (id, _) = rig.asked().await;
        rig.answer(id, given(1, "v1"));
        assert!(ended(waits).await.is_ok());
        assert!(rig.has_token());
        rig.jobs.ended();
        assert!(!rig.has_token(), "the value outlives the link");
    })
}

#[test]
fn the_stop_of_the_service_drops_what_was_leased() {
    crate::clock::on_virtual(async {
        let mut rig = rig();
        rig.names(1, &["TOKEN"]);
        let waits = rig.waits();
        let (id, _) = rig.asked().await;
        rig.answer(id, given(1, "v1"));
        assert!(ended(waits).await.is_ok());
        rig.jobs.clone().prepare_stop().await;
        assert!(!rig.has_token(), "the value outlives the service's work");
    })
}

// a lease names the project that the job's record has
#[test]
fn a_lease_names_the_project_of_its_job() {
    saman::block_on_current(async {
        let mut rig = rig();
        let hub_dir = tempfile::tempdir().unwrap();
        let front = crate::runner::graph_plan_tests::front(hub_dir.path()).await;
        let data = front.settings.view_data(NEEDS.settings);
        rig.jobs
            .clone()
            .call(runstav::service::SETTINGS.into(), data, None)
            .await
            .expect("the settings are taken");
        rig.jobs
            .clone()
            .call(
                leidangr::port::SHELL_ENV.into(),
                crate::runners_port::shell::vars(&front),
                None,
            )
            .await
            .expect("the environment is taken");
        // it waits for a Mac, so it stays as it is
        let mut spec = blank_spec("x1");
        spec.os = forseti::Os::Macos;
        spec.project = forseti::ProjectId("p1".into());
        let place = Placement {
            os: forseti::Os::Macos,
            ..Placement::default()
        };
        let queue = rig.jobs.0.runner.queue().expect("the queue is open");
        // an answer of the queue comes only after its restore
        let none = crate::clock::real_timeout(WITHIN, queue.job("x1")).await;
        assert!(none.expect("restored").expect("an answer").is_none());
        queue.submit_on_owner(
            Submit {
                id: "x1".into(),
                session: None,
                own: forseti::Priority::P3,
                spec,
                place,
                pending: Value::Null,
                inputs: None,
            },
            crate::clock::wall_secs() as u64,
        );
        rig.names(1, &["TOKEN"]);
        rig.keys()
            .want("x1", &["TOKEN".to_string()], KeyPurpose::Job);
        let (_, ask) = rig.asked().await;
        assert_eq!(ask.project.as_deref(), Some("p1"));
        rig.keys()
            .want("x2", &["TOKEN".to_string()], KeyPurpose::Job);
        let (_, ask) = rig.asked().await;
        assert_eq!(ask.project, None, "a job with no record");
        rig.jobs.clone().prepare_stop().await;
        front.end_now().await;
    })
}
