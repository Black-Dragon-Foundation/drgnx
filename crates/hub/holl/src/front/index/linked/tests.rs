//! What opens the projects of the hub's list in each process of the search: at its start, after its end, and when somebody
//! starts it again.
//!
//! test-pattern: handshake (C): the search is a task that notes each project that it is told to open, on the virtual clock.
//! The bus says when a state has changed.

use super::*;
#[cfg(feature = "test-hooks")]
use crate::front::index::for_an_agent;
#[cfg(feature = "test-hooks")]
use crate::projects::{Asker, ClosedWhy, State};
use crate::service_child::serve;
use crate::services::{Launch, Process};
#[cfg(feature = "test-hooks")]
use muninn::host::ProjectMove;
use runstav::service::Hello;
#[cfg(feature = "test-hooks")]
use saman::supervise::INTENSITY;
use saman::supervise::{How, Policy, Restart};
#[cfg(feature = "test-hooks")]
use serde_json::json;
#[cfg(feature = "test-hooks")]
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;
use tokio::net::UnixStream;
#[cfg(feature = "test-hooks")]
use tokio::sync::mpsc::UnboundedSender;
#[cfg(feature = "test-hooks")]
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

#[cfg(feature = "test-hooks")]
/// The most real time that a test waits for what the tasks do by themselves: a red, never a hang.
const WITHIN: Duration = Duration::from_secs(10);

/// Starts the search as a task, with a new handler of MAKE for each process.
struct InTask<F> {
    make: F,
    pids: AtomicU32,
}

/// The task that is the process. Its end ends the task.
struct Running {
    pid: u32,
    task: Option<saman::Task<()>>,
}

impl Process for Running {
    fn pid(&self) -> u32 {
        self.pid
    }

    fn end(&mut self, _: Duration) -> Boxed<'_, How> {
        self.task = None;
        Box::pin(async { How::Signal(9) })
    }
}

impl<F: Fn() -> Arc<dyn Handler> + Send + Sync> Launch for InTask<F> {
    fn launch(&self) -> Boxed<'_, std::io::Result<(UnixStream, Box<dyn Process>)>> {
        Box::pin(async move {
            let (hub, service) = UnixStream::pair()?;
            let handler = (self.make)();
            let hello = Hello {
                build: crate::version::build_id().to_string(),
                service: Service::Index,
                follows: Vec::new(),
            };
            let task = saman::spawn("test:search", async move {
                annall::done(serve(service, hello, handler).await, "test: the search");
            });
            let process: Box<dyn Process> = Box::new(Running {
                pid: self.pids.fetch_add(1, Ordering::SeqCst),
                task: Some(task),
            });
            Ok((hub, process))
        })
    }
}

/// The hub of FRONT keeps a search whose processes are the handlers of MAKE.
pub(crate) fn keep(
    front: &Arc<Front>,
    make: impl Fn() -> Arc<dyn Handler> + Send + Sync + 'static,
) {
    front.services.keep(&front.tree, spec_of(front, make));
}

/// The search of the hub of FRONT, whose processes are the handlers of MAKE. It is sent nothing first.
pub(super) fn spec_of(
    front: &Arc<Front>,
    make: impl Fn() -> Arc<dyn Handler> + Send + Sync + 'static,
) -> Spec {
    Spec {
        service: Service::Index,
        policy: Policy::on_hello(Restart::Permanent, Duration::from_secs(30)),
        launch: Arc::new(InTask {
            make,
            pids: AtomicU32::new(41),
        }),
        feeds: Vec::new(),
        hub: hub_side(front, norn::deny::SharedDeny::not_told()),
        groups: tokio::sync::watch::channel(Default::default()).0,
        first: Arc::new(Vec::new),
    }
}

#[cfg(feature = "test-hooks")]
/// A search that notes which folders it is told to open. It opens none of them: the test says what became of each.
struct Notes {
    opens: UnboundedSender<PathBuf>,
    links: UnboundedSender<Arc<Link>>,
}

#[cfg(feature = "test-hooks")]
impl Handler for Notes {
    fn call(
        self: Arc<Self>,
        method: String,
        params: Value,
        _: Option<LinkCaller>,
    ) -> Boxed<'static, Result<Served, Error>> {
        assert_eq!(method, "index/open");
        let root = PathBuf::from(params.as_str().unwrap());
        let broken = root.ends_with("broken");
        saman::delivered(self.opens.send(root), "test: an open");
        Box::pin(async move {
            if broken {
                return Err(Error::new(ErrorCode::Internal, "no such luck"));
            }
            Ok(Served {
                result: json!("an id"),
                ignored: Vec::new(),
                generation: 0,
            })
        })
    }

    fn linked(&self, link: Arc<Link>) {
        saman::delivered(self.links.send(link), "test: the link of the search");
    }
}

#[cfg(feature = "test-hooks")]
struct Rig {
    front: Arc<Front>,
    opens: UnboundedReceiver<PathBuf>,
    links: UnboundedReceiver<Arc<Link>>,
}

#[cfg(feature = "test-hooks")]
impl Rig {
    /// Until DONE says so, looked at again at each change of STORE.
    async fn until(&self, what: &str, store: &str, done: impl Fn(&Front) -> bool) {
        let mut news = self
            .front
            .bus
            .bus()
            .subscribe([Cursor::start(store.into())]);
        let waited = crate::clock::real_timeout(WITHIN, async {
            while !done(&self.front) {
                news.next().await;
            }
        });
        assert!(waited.await.is_ok(), "never: {what}");
    }

    /// The process runs until the test ends its link.
    async fn runs(&mut self) -> Arc<Link> {
        let link = crate::clock::real_timeout(WITHIN, self.links.recv()).await;
        let link = link.ok().flatten().expect("a process of the search");
        self.is("running", ServiceState::Running).await;
        link
    }

    async fn is(&self, what: &str, state: ServiceState) {
        self.until(what, STORE, |front| {
            front.services.list().services[0].state == state
        })
        .await;
    }

    /// The next N folders that the search is told to open.
    async fn told(&mut self, n: usize) -> Vec<PathBuf> {
        let mut roots = Vec::new();
        while roots.len() < n {
            let root = crate::clock::real_timeout(WITHIN, self.opens.recv()).await;
            let had = format!("only {roots:?} of {n}");
            roots.push(root.ok().flatten().expect(&had));
        }
        roots.sort();
        roots
    }

    /// Somebody needs the project ID, before a process of the search has it.
    fn asked(&self, id: &str) {
        let asked = Event::Asked {
            id: id.to_owned(),
            root: at(id),
            by: Asker::Need,
        };
        self.front.opens.apply(asked).unwrap();
    }

    /// The process begins to open the project ID. Its epoch.
    async fn begins(&self, id: &str) -> u64 {
        let port: &dyn Host = &*self.front;
        let opens = ProjectMove::Opens {
            root: at(id),
            by_name: false,
        };
        port.project_moved(id, opens)
            .await
            .unwrap()
            .expect("it opens")
    }

    /// The next process is told to open the projects IDS, and ends when it has begun them. The one after it can start. LATE
    /// is asked for before that end, when no project can be told any more.
    async fn ends_while_opening(&mut self, ids: &[&str], late: Option<&str>) {
        let link = self.runs().await;
        let roots: Vec<PathBuf> = ids.iter().map(|id| at(id)).collect();
        assert_eq!(self.told(ids.len()).await, roots);
        for id in ids {
            self.begins(id).await;
        }
        if let Some(late) = late {
            self.asked(late);
        }
        link.close();
        self.is("its end", ServiceState::Backoff).await;
        crate::clock::advance(Duration::from_secs(10)).await;
    }

    /// The process opens the project ID well.
    async fn opened(&self, id: &str) {
        let port: &dyn Host = &*self.front;
        let epoch = self.begins(id).await;
        let opened = port.project_moved(id, ProjectMove::Opened { epoch });
        assert_eq!(opened.await, Ok(Some(epoch)));
    }

    async fn becomes(&self, id: &str, state: State) {
        let is = |front: &Front| front.opens.read(|l| l.get(id).map(|p| p.state)) == Some(state);
        self.until("the project's state", straumr::PROJECTS, is)
            .await;
    }
}

#[cfg(feature = "test-hooks")]
fn at(id: &str) -> PathBuf {
    Path::new("/projects").join(id)
}

#[cfg(feature = "test-hooks")]
fn test(body: impl AsyncFnOnce(&mut Rig)) {
    crate::clock::on_virtual(async {
        let dir = tempfile::tempdir().unwrap();
        let front = crate::front::index_host_tests::front_on(dir.path()).await;
        let ((open, opens), (linked, links)) = (unbounded_channel(), unbounded_channel());
        keep(&front, move || {
            Arc::new(Notes {
                opens: open.clone(),
                links: linked.clone(),
            })
        });
        let following = follow(Arc::downgrade(&front));
        crate::clock::spawn_in(&front.tree, "search:reopen", following);
        let mut rig = Rig {
            front: front.clone(),
            opens,
            links,
        };
        body(&mut rig).await;
        front.end_now().await;
    });
}

#[cfg(feature = "test-hooks")]
/// Catches: a project that somebody asked for before the search ran, and that stays closed until the next question; and one
/// that nothing opens after the end of the process that had it.
#[test]
fn each_process_of_the_search_opens_the_projects_of_the_list() {
    test(async |r| {
        r.asked("a");
        let first = r.runs().await;
        assert_eq!(r.told(1).await, [at("a")]);
        r.opened("a").await;
        // one that is asked for while the process runs
        r.asked("b");
        assert_eq!(r.told(1).await, [at("b")]);
        r.opened("b").await;

        first.close();
        r.is("its end", ServiceState::Backoff).await;
        crate::clock::advance(Duration::from_secs(5)).await;
        r.runs().await;
        assert_eq!(r.told(2).await, [at("a"), at("b")]);
        r.opened("a").await;
        r.opened("b").await;
        assert!(r.opens.try_recv().is_err(), "each is told once");
    });
}

#[cfg(feature = "test-hooks")]
/// Catches: a project that waits for a search that nobody starts any more, with no reason for the user; and one that stays
/// closed after the user has started the search again.
#[test]
fn a_search_that_is_down_closes_its_projects_until_it_is_started_again() {
    test(async |r| {
        r.asked("a");
        for end in 0..=INTENSITY {
            r.runs().await.close();
            if end < INTENSITY {
                r.is("its end", ServiceState::Backoff).await;
                crate::clock::advance(Duration::from_secs(10)).await;
            }
        }
        r.is("down", ServiceState::Down).await;
        let why = ClosedWhy::IndexDown;
        r.becomes("a", State::Closed { why }).await;

        while r.opens.try_recv().is_ok() {}
        assert!(r.front.services.restart(Service::Index));
        r.runs().await;
        assert_eq!(r.told(1).await, [at("a")]);
    });
}

#[cfg(feature = "test-hooks")]
/// Catches: an opening that failed before its first step, and that says for ever that it opens.
#[test]
fn a_project_that_the_search_cannot_open_is_closed_with_the_reason() {
    test(async |r| {
        r.runs().await;
        r.asked("broken");
        assert_eq!(r.told(1).await, [at("broken")]);
        let why = ClosedWhy::OpenFailed(FailKind::Index);
        r.becomes("broken", State::Closed { why }).await;
        assert!(r.opens.try_recv().is_err(), "it is told once");
    });
}

#[cfg(feature = "test-hooks")]
/// Catches: one bad project that ends the search of all the others for good; one that is told again and again; and an end
/// that has its cause removed and still counts for "too often".
#[test]
fn a_project_that_ends_the_search_two_times_is_closed_and_the_others_go_on() {
    test(async |r| {
        r.asked("bad");
        r.ends_while_opening(&["bad"], None).await;
        r.ends_while_opening(&["bad"], None).await;
        let why = ClosedWhy::OpenFailed(FailKind::EndedIndex);
        r.becomes("bad", State::Closed { why }).await;

        // with the first one these are as many as the hub starts again after
        for _ in 1..INTENSITY {
            r.runs().await.close();
            r.is("a start", ServiceState::Backoff).await;
            crate::clock::advance(Duration::from_secs(10)).await;
        }
        r.runs().await;
        r.asked("good");
        assert_eq!(r.told(1).await, [at("good")], "the bad one is not told");
        r.opened("good").await;
    });
}

#[cfg(feature = "test-hooks")]
/// Catches: a fault of the search itself that closes each project for a reason of its own, one after the other; and a
/// search that is down although it has opened a project between.
#[test]
fn a_search_that_each_project_ends_is_down_unless_one_opens_between() {
    for opens in [false, true] {
        test(async |r| {
            let bad = ["a", "b", "c"];
            bad.iter().for_each(|id| r.asked(id));
            r.ends_while_opening(&bad, None).await;
            r.ends_while_opening(&["a"], None).await;
            r.ends_while_opening(&["b"], opens.then_some("good")).await;
            let link = r.runs().await;
            if opens {
                // a suspect goes alone, after the others
                assert_eq!(r.told(1).await, [at("good")]);
                r.opened("good").await;
            }
            assert_eq!(r.told(1).await, [at("c")]);
            r.begins("c").await;
            link.close();
            let (state, why) = if opens {
                let ended = ClosedWhy::OpenFailed(FailKind::EndedIndex);
                (ServiceState::Backoff, ended)
            } else {
                (ServiceState::Down, ClosedWhy::IndexDown)
            };
            r.is("the third end in a row", state).await;
            for id in bad {
                r.becomes(id, State::Closed { why }).await;
            }
            let said = r.front.services.list().services[0].why.clone();
            let said = said.unwrap_or_default();
            assert_eq!(said.contains("no progress"), !opens, "{said}");
        });
    }
}

#[cfg(feature = "test-hooks")]
/// What an agent is told: its question meets LOST at its first LOSSES tries, then it is answered with the state that the
/// search has at that moment. With the number of tries.
async fn agent_asks(
    front: &Arc<Front>,
    writes: bool,
    lost: ServiceState,
    sent: bool,
    losses: u32,
) -> (Result<ServiceState, Error>, u32) {
    let tries = Arc::new(AtomicU32::new(0));
    let (hub, tried) = (front.clone(), tries.clone());
    let answer = for_an_agent(front, writes, move || {
        let (hub, before) = (hub.clone(), tried.fetch_add(1, Ordering::SeqCst));
        Box::pin(async move {
            if before < losses {
                return Err(Error::unavailable(Service::Index, lost, sent, None));
            }
            Ok(hub.services.list().services[0].state)
        })
    });
    let answer = answer.await;
    (answer, tries.load(Ordering::SeqCst))
}

#[cfg(feature = "test-hooks")]
/// Catches: a question of an agent that a restart of the search ends with an error; one that is asked again before the
/// search runs; and one that is asked for ever.
#[test]
fn a_question_of_an_agent_is_asked_once_more_when_the_search_runs_again() {
    test(async |r| {
        let front = r.front.clone();
        for (losses, writes, sent) in [(1, false, true), (1, true, false), (2, false, true)] {
            r.runs().await.close();
            r.is("its end", ServiceState::Backoff).await;
            let again = async {
                crate::clock::advance(Duration::from_secs(10)).await;
                r.is("running again", ServiceState::Running).await;
            };
            let asks = agent_asks(&front, writes, ServiceState::Backoff, sent, losses);
            let ((answer, tries), ()) = tokio::join!(asks, again);
            assert_eq!(tries, 2, "{losses} losses");
            match answer {
                Ok(state) => assert_eq!((state, losses), (ServiceState::Running, 1)),
                Err(e) => {
                    assert_eq!((e.code, losses), (ErrorCode::Unavailable, 2));
                    assert!(e.message.contains("The search restarts"), "{}", e.message);
                }
            }
        }
    });
}

#[cfg(feature = "test-hooks")]
/// Catches: a change that an agent asked for and that is made two times, for its first try had reached the search.
#[test]
fn a_change_of_an_agent_that_reached_the_search_is_not_made_again() {
    test(async |r| {
        r.runs().await;
        let asks = agent_asks(&r.front, true, ServiceState::Backoff, true, 1);
        let (answer, tries) = asks.await;
        assert_eq!(tries, 1);
        assert_eq!(answer.unwrap_err().code, ErrorCode::Unavailable);
    });
}

#[cfg(feature = "test-hooks")]
/// Catches: an agent that waits for a search that nobody starts, in place of the action that starts it.
#[test]
fn an_agent_is_told_at_once_that_the_search_is_down() {
    test(async |r| {
        for end in 0..=INTENSITY {
            r.runs().await.close();
            if end < INTENSITY {
                r.is("its end", ServiceState::Backoff).await;
                crate::clock::advance(Duration::from_secs(10)).await;
            }
        }
        r.is("down", ServiceState::Down).await;
        let asks = agent_asks(&r.front, false, ServiceState::Down, false, 1);
        let told = crate::clock::real_timeout(WITHIN, asks).await;
        let (answer, tries) = told.expect("an answer with no wait for a start");
        assert_eq!(tries, 1);
        let why = answer.unwrap_err().message;
        assert!(why.contains("services restart index"), "{why}");
    });
}
