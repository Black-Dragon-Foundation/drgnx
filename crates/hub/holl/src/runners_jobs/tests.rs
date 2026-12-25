use super::*;
use crate::link::Link;
use crate::service_child::{Handler, Served};
use crate::services::Boxed as Reply;
use leidangr::port::{calls, live};
use runstav::service::{LinkCaller, Service, ServiceState};
use serde_json::{Value, json};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::net::UnixStream;

/// What the double does with one call.
pub(crate) enum Does {
    Answers(Value, u64),
    Hangs,
    EndsTheLink,
    Fails(villa::Kind),
}

/// A jobs service that answers as its test says, and keeps what it was asked.
pub(crate) struct Double {
    does: fn(&str, usize) -> Does,
    seen: Mutex<Vec<(String, Value)>>,
    count: AtomicUsize,
    link: Mutex<Option<Arc<Link>>>,
}

impl Double {
    pub(crate) fn new(does: fn(&str, usize) -> Does) -> Arc<Double> {
        Arc::new(Double {
            does,
            seen: Mutex::default(),
            count: AtomicUsize::new(0),
            link: Mutex::default(),
        })
    }

    /// The methods that were asked, in their order.
    pub(crate) fn methods(&self) -> Vec<String> {
        saman::lock(&self.seen)
            .iter()
            .map(|(m, _)| m.clone())
            .collect()
    }

    fn tells(&self, event: &str, data: Value) {
        let link = saman::lock(&self.link).clone().expect("linked");
        assert!(link.event(event, data));
    }
}

impl Handler for Double {
    fn call(
        self: Arc<Self>,
        method: String,
        params: Value,
        _: Option<LinkCaller>,
    ) -> Reply<'static, Result<Served, runstav::wire::Error>> {
        let n = self.count.fetch_add(1, Ordering::SeqCst);
        let does = (self.does)(&method, n);
        saman::lock(&self.seen).push((method, params));
        let link = saman::lock(&self.link).clone();
        Box::pin(async move {
            match does {
                Does::Fails(kind) => {
                    Err(port::wire_of(villa::Error::new(kind, "the job moved on")))
                }
                Does::EndsTheLink => {
                    link.expect("linked").close();
                    std::future::pending().await
                }
                Does::Answers(result, generation) => Ok(Served {
                    result,
                    ignored: Vec::new(),
                    generation,
                }),
                Does::Hangs => std::future::pending().await,
            }
        })
    }

    fn linked(&self, link: Arc<Link>) {
        *saman::lock(&self.link) = Some(link);
    }
}

struct InTask(Arc<Double>);

struct Running;

impl crate::services::Process for Running {
    fn pid(&self) -> u32 {
        41
    }

    fn end(&mut self, _: Duration) -> Reply<'_, saman::supervise::How> {
        Box::pin(async { saman::supervise::How::Signal(9) })
    }
}

impl crate::services::Launch for InTask {
    fn launch(
        &self,
    ) -> Reply<'_, std::io::Result<(UnixStream, Box<dyn crate::services::Process>)>> {
        let double = self.0.clone();
        Box::pin(async move {
            let (hub, service) = UnixStream::pair()?;
            saman::spawn("test:jobs-double", async move {
                let hello = runstav::service::Hello {
                    build: "test-build".into(),
                    service: Service::Runners,
                    follows: Vec::new(),
                };
                drop(crate::service_child::serve(service, hello, double).await);
            })
            .detach("ends with the link");
            let process: Box<dyn crate::services::Process> = Box::new(Running);
            Ok((hub, process))
        })
    }
}

const WITHIN: Duration = Duration::from_secs(10);

/// A hub's services with DOUBLE as the running jobs service.
pub(crate) async fn with(double: &Arc<Double>) -> (Arc<Services>, saman::tree::Tree) {
    let bus = straumr::Bus::new(straumr::Limits::default());
    let services = Services::new(&bus, "run-1".into(), "test-build".into());
    let tree = saman::tree::Tree::strict("test-jobs", saman::tree::Mode::InOrder);
    services.keep(
        &tree,
        crate::services::Spec {
            service: Service::Runners,
            policy: saman::supervise::Policy::on_hello(
                saman::supervise::Restart::Permanent,
                Duration::from_secs(30),
            ),
            launch: Arc::new(InTask(double.clone())),
            feeds: Vec::new(),
            hub: Arc::new(crate::service_child::NoCalls),
            groups: tokio::sync::watch::channel(Default::default()).0,
            first: Arc::new(Vec::new),
        },
    );
    let running = async {
        while services.list().services[0].state != ServiceState::Running
            || saman::lock(&double.link).is_none()
        {
            tokio::task::yield_now().await;
        }
    };
    crate::clock::real_timeout(WITHIN, running)
        .await
        .expect("the service runs");
    (services, tree)
}

fn no_service() -> RunnerJobs {
    let bus = straumr::Bus::new(straumr::Limits::default());
    RunnerJobs::new(Services::new(&bus, "run-1".into(), "test-build".into()))
}

// J7 proof 3: with no service nothing reads as "no job"
#[test]
fn with_no_service_no_answer_is_taken_for_no_job() {
    crate::clock::on_virtual(async {
        let jobs = no_service();
        let top = Path::new("/w");
        assert!(jobs.get("1").await.is_err(), "get");
        assert!(jobs.done("1").await.is_err(), "done");
        assert!(jobs.process_gone("1").await.is_err(), "process_gone");
        assert!(jobs.busy_in(top).await.is_err(), "busy_in");
        assert!(jobs.busy_in_tree(top).await.is_err(), "busy_in_tree");
        assert!(jobs.slot_counts().await.is_err(), "slot_counts");
        assert!(jobs.moved("1").await.is_err(), "moved");
        assert!(jobs.evidence_of("1", "t").await.is_err(), "evidence_of");
        assert!(jobs.meta("1").await.is_err(), "meta");
        assert!(jobs.live().await.is_err(), "live");
        assert!(jobs.ended(None).await.is_err(), "ended");
        assert!(
            jobs.log_head("1").await.contains("jobs service"),
            "log_head"
        );
    });
}

#[test]
fn a_call_of_the_port_that_is_not_answered_ends_at_its_bound() {
    crate::clock::on_virtual(async {
        let double = Double::new(|_, _| Does::Hangs);
        let (services, tree) = with(&double).await;
        let jobs = RunnerJobs::new(services.clone());
        let mut asked = std::pin::pin!(jobs.get("1"));
        tokio::select! {
            biased;
            _ = &mut asked => panic!("answered with no time gone"),
            () = std::future::ready(()) => {}
        }
        crate::clock::advance(crate::runners_port::CALL_WITHIN + Duration::from_secs(1)).await;
        let answer = crate::clock::real_timeout(WITHIN, asked)
            .await
            .expect("the call ends at its bound");
        assert!(answer.is_err(), "{answer:?}");
        tree.stop(&saman::Cancel::new()).await;
    });
}

fn lost_then_started(method: &str, n: usize) -> Does {
    assert_eq!(method, calls::START_SEALED);
    match n {
        0 => Does::Hangs,
        _ => Does::Answers(json!({"id": "7", "text": "started"}), 0),
    }
}

#[test]
fn a_start_whose_answer_is_lost_is_asked_once_more_with_the_same_id() {
    crate::clock::on_virtual(async {
        let double = Double::new(lost_then_started);
        let (services, tree) = with(&double).await;
        let jobs = RunnerJobs::new(services.clone());
        let sealed = Sealed {
            label: "l".into(),
            tree: "/w".into(),
        };
        let params: StartParams =
            serde_json::from_value(json!({"argv": ["true"], "cwd": "/w"})).expect("params");
        let mut asked = std::pin::pin!(jobs.start_sealed(&sealed, params));
        let first = async {
            while saman::lock(&double.seen).is_empty() {
                tokio::task::yield_now().await;
            }
        };
        tokio::select! {
            a = &mut asked => panic!("answered before the service was asked: {a:?}"),
            r = crate::clock::real_timeout(WITHIN, first) => r.expect("asked"),
        }
        crate::clock::advance(crate::runners_port::CALL_WITHIN + Duration::from_secs(1)).await;
        let started = crate::clock::real_timeout(WITHIN, asked)
            .await
            .expect("an answer")
            .expect("started");
        assert_eq!(started.id, "7");
        let seen = saman::lock(&double.seen).clone();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0].1["req"], seen[1].1["req"]);
        assert!(seen[0].1["req"].as_str().is_some_and(|r| !r.is_empty()));
        tree.stop(&saman::Cancel::new()).await;
    });
}

fn link_ends_then_started(method: &str, n: usize) -> Does {
    assert_eq!(method, calls::START_SEALED);
    match n {
        0 => Does::EndsTheLink,
        _ => Does::Answers(json!({"id": "7", "text": "started"}), 0),
    }
}

// the answer is lost with the link: the second ask waits for the next process, which gives the first ask's outcome. An
// ask that goes out with no service would say that nothing was done, and nothing knows that
#[test]
fn a_start_whose_link_ends_is_asked_again_when_the_service_is_back() {
    crate::clock::on_virtual(async {
        let double = Double::new(link_ends_then_started);
        let (services, tree) = with(&double).await;
        let jobs = RunnerJobs::new(services.clone());
        let sealed = Sealed {
            label: "l".into(),
            tree: "/w".into(),
        };
        let params: StartParams =
            serde_json::from_value(json!({"argv": ["true"], "cwd": "/w"})).expect("params");
        let mut asked = std::pin::pin!(jobs.start_sealed(&sealed, params));
        let backoff = async {
            while services.list().services[0].state != ServiceState::Backoff {
                tokio::task::yield_now().await;
            }
        };
        tokio::select! {
            a = &mut asked => panic!("answered before the service is back: {a:?}"),
            r = crate::clock::real_timeout(WITHIN, backoff) => r.expect("the link ends"),
        }
        crate::clock::advance(Duration::from_secs(5)).await;
        let started = crate::clock::real_timeout(WITHIN, asked)
            .await
            .expect("an answer")
            .expect("started");
        assert_eq!(started.id, "7");
        let seen = saman::lock(&double.seen).clone();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0].1["req"], seen[1].1["req"]);
        tree.stop(&saman::Cancel::new()).await;
    });
}

// a link that has ended takes no call, also before the service's own task has read its end: a start that lost its answer
// would else go out again on the same link
#[test]
fn a_link_that_has_ended_takes_no_call() {
    crate::clock::on_virtual(async {
        let double = Double::new(link_ends_then_started);
        let (services, tree) = with(&double).await;
        assert!(services.takes_calls(Service::Runners));
        // no turn of the runtime between the two: the state still says that the service runs
        services.end_link(Service::Runners);
        assert_eq!(services.list().services[0].state, ServiceState::Running);
        assert!(!services.takes_calls(Service::Runners));
        tree.stop(&saman::Cancel::new()).await;
    });
}

fn set_of(generation: u64, sid: &str, id: &str) -> Value {
    json!(live::Set {
        generation,
        whole: true,
        down: false,
        sessions: vec![live::SessionJobs {
            session: sid.into(),
            jobs: vec![live::LiveJob {
                id: id.into(),
                label: "cargo".into(),
                started: 1.0,
                at: "here".into(),
            }],
        }],
    })
}

// the answer comes before the event that it speaks of
#[test]
fn an_answer_waits_for_the_live_set_that_it_saw() {
    crate::clock::on_virtual(async {
        // only the job's end is at the set of generation 2
        let double = Double::new(|method, _| {
            Does::Answers(Value::Null, if method == calls::DONE { 2 } else { 0 })
        });
        let (services, tree) = with(&double).await;
        let jobs = RunnerJobs::new(services.clone());
        let mut asked = std::pin::pin!(jobs.done("1"));
        let answered = async {
            while saman::lock(&double.seen).is_empty() {
                tokio::task::yield_now().await;
            }
            // a later call's answer comes over the same link: the first one's has had its way to the hub
            drop(jobs.get("2").await);
        };
        tokio::select! {
            a = &mut asked => panic!("answered before the set: {a:?}"),
            r = crate::clock::real_timeout(WITHIN, answered) => r.expect("asked"),
        }
        double.tells(live::SET, set_of(2, "s", "1"));
        let answer = crate::clock::real_timeout(WITHIN, asked)
            .await
            .expect("an answer");
        assert!(matches!(answer, Ok(None)), "{answer:?}");
        assert_eq!(jobs.running("s").len(), 1);
        assert_eq!(jobs.places("s")[0].at, "here");
        tree.stop(&saman::Cancel::new()).await;
    });
}

#[test]
fn a_job_end_of_the_service_reaches_the_hubs_reader() {
    crate::clock::on_virtual(async {
        let double = Double::new(|_, _| Does::Hangs);
        let (services, tree) = with(&double).await;
        let mut ends = services.live().ends();
        double.tells(
            live::ENDED,
            json!({"id": "1", "status": "done", "exit": 0, "session": "s", "summary": {"log": "/l"}}),
        );
        let told = crate::clock::real_timeout(WITHIN, ends.recv())
            .await
            .expect("told")
            .expect("open");
        assert!(matches!(told, crate::live_jobs::Told::Done(d) if d.id == "1"));
        tree.stop(&saman::Cancel::new()).await;
    });
}

// what the service refuses keeps its kind: "changed since you read it" is not a wrong request
#[test]
fn an_error_of_the_service_keeps_its_kind() {
    crate::clock::on_virtual(async {
        let double = Double::new(|_, _| Does::Fails(villa::Kind::Conflict));
        let (services, tree) = with(&double).await;
        let jobs = RunnerJobs::new(services.clone());
        let e = jobs.get("1").await.expect_err("refused");
        assert_eq!(e.kind(), villa::Kind::Conflict, "{}", e.message());
        assert!(e.message().contains("moved on"), "{}", e.message());
        tree.stop(&saman::Cancel::new()).await;
    });
}
