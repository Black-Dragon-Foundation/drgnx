//! The process of the search with a hub at the other end of the link: its first lines, what the hub tells it later, and its
//! end.
//!
//! test-pattern: plain (A): each line crosses at once, as text. What the process does by itself is waited for on the hub's
//! bus, with a bound.

use super::*;
use crate::far::{Reply, answer_host, tell_host};
use crate::host::{Host, ProjectMove};
use crate::search::methods::kit_tests::{FakeHost, env_of, host_in, repo};
use hattr::host::Reader;
use hattr::overrides::Override;
use runstav::service::{REGISTER, Register};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::time::Duration;
use straumr::{Cursor, StoreId};
use tokio::sync::watch;

/// What a wait may take before the row fails.
const LIMIT: Duration = Duration::from_secs(30);

/// The hub's end of the link.
struct HubEnd {
    host: Arc<dyn Host>,
    bus: straumr::Bus,
    said: Lines,
    deny: SharedDeny,
    looks: watch::Receiver<bool>,
}

/// The names of the lines that the process sent, in their order.
type Lines = Arc<Mutex<Vec<&'static str>>>;

impl Wire for HubEnd {
    fn call(&self, method: &'static str, params: Value) -> Result<Reply, Error> {
        saman::lock(&self.said).push(method);
        if method == REGISTER {
            let said: Register = serde_json::from_value(params).unwrap();
            self.bus
                .register(said.store, &said.instance_id, said.version);
            return Ok(Box::pin(std::future::ready(Ok(json!(true)))));
        }
        if method == DENY_LOOK {
            let (deny, mut looks) = (self.deny.clone(), self.looks.clone());
            return Ok(Box::pin(async move {
                let open = looks.wait_for(|open| *open).await.is_ok();
                assert!(open, "the rig is gone");
                answer_look(deny, params).await
            }));
        }
        let answer = answer_host(self.host.clone(), method, params);
        Ok(answer.unwrap_or_else(|| panic!("the hub takes no `{method}`")))
    }

    fn tell(&self, event: &'static str, data: Value) -> bool {
        saman::lock(&self.said).push(event);
        if event == CHANGE {
            self.bus.publish(serde_json::from_value(data).unwrap());
        } else {
            assert!(tell_host(&*self.host, event, data), "`{event}`");
        }
        true
    }
}

struct Rig {
    process: Arc<Process>,
    host: Arc<FakeHost>,
    /// The hub's bus.
    bus: straumr::Bus,
    /// What the process says to the hub.
    said: Lines,
    /// The hub's folder.
    folder: PathBuf,
    deny: SharedDeny,
    /// Whether the hub answers a look at the deny-list; while it is false, the look waits.
    looks: watch::Sender<bool>,
    _runtime: urdr::Store,
}

impl Rig {
    async fn new(b: &saman::Blocking, dir: &Path) -> Rig {
        let env = env_of(dir);
        let folder = paths::state_dir(&env).join("hub");
        eitri::fs::create_dir_all(b, &folder).unwrap();
        let (host, _runtime, _) = host_in(dir).await;
        let bus = straumr::Bus::new(straumr::Limits::default());
        let said = Lines::default();
        let deny = SharedDeny::load(b, &dir.join("home"), &dir.join("config"));
        let looks = watch::Sender::new(true);
        let wire = HubEnd {
            host: host.clone(),
            bus: bus.clone(),
            said: said.clone(),
            deny: deny.clone(),
            looks: looks.subscribe(),
        };
        Rig {
            process: Process::new(env, Arc::new(wire)),
            host,
            bus,
            said,
            folder,
            deny,
            looks,
            _runtime,
        }
    }

    /// This process ends, and the next one of the same hub, with the folders in DIR, has no line yet.
    async fn next_process(&mut self, dir: &Path) {
        self.process.prepare_stop().await;
        let wire = HubEnd {
            host: self.host.clone(),
            bus: self.bus.clone(),
            said: self.said.clone(),
            deny: self.deny.clone(),
            looks: self.looks.subscribe(),
        };
        self.process = Process::new(env_of(dir), Arc::new(wire));
    }

    async fn ask(&self, method: &str, params: Value) -> Result<Value, Error> {
        let answer = self.process.call(method, params);
        let answer = crate::clock::real_timeout(LIMIT, answer).await;
        answer.expect("an answer in time").result
    }

    fn settings(&self) -> Value {
        self.host.settings.view_data(needs::SETTINGS)
    }

    /// The lines that come before each question.
    async fn starts(&self) {
        let ready = self.ask(SETTINGS, self.settings()).await;
        assert_eq!(ready, Ok(json!(true)));
        let ready = self.ask(DENY, self.deny.crossing()).await;
        assert_eq!(ready, Ok(json!(true)));
    }

    /// The project at ROOT is opened. The hub reads the project's settings files for that, so its settings move meanwhile, and
    /// it tells the process each of them.
    async fn open(&self, root: &Path) -> Result<Value, Error> {
        let mut moved = self.host.settings.view_changes();
        let told = async {
            while moved.changed().await.is_ok() {
                self.process.event(SETTINGS, self.settings()).unwrap();
            }
        };
        tokio::select! {
            opened = self.ask("index/open", json!(root)) => opened,
            () = told => panic!("the hub's settings are gone"),
        }
    }

    /// The hub's bus has a store whose name begins with PREFIX.
    async fn hub_has(&self, prefix: &str) {
        let mut news = self.bus.subscribe_all_but([]);
        let has = async {
            while !self
                .bus
                .heads()
                .iter()
                .any(|h| h.store.0.starts_with(prefix))
            {
                news.next().await;
            }
        };
        let come = crate::clock::real_timeout(LIMIT, has).await;
        assert!(come.is_ok(), "no {prefix}: {:?}", self.bus.heads());
    }
}

fn run(f: impl AsyncFnOnce(&saman::Blocking, &Path)) {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let pool = saman::Executor::new(2).unwrap();
        pool.block_on(f(b, dir.path()));
    })
    .unwrap();
}

/// Catches: a process that says it is ready and has no search; one that opens a project before it has the list of what the
/// user keeps out; and an index whose changes the hub never hears of.
#[test]
fn the_search_opens_a_project_after_its_first_lines_and_the_hub_has_its_stores() {
    run(async |b, dir| {
        let r = Rig::new(b, dir).await;
        let root = repo(b, dir);
        // the process looks for refused indexes when it starts, and the answer of that look is a list too
        r.looks.send_replace(false);
        assert_eq!(r.ask(SETTINGS, r.settings()).await, Ok(json!(true)));
        let early = r.open(&root).await.unwrap_err();
        assert_eq!(early.code, ErrorCode::Unavailable, "{early:?}");
        assert!(saman::lock(&r.host.moves).is_empty(), "nothing is opened");

        assert_eq!(r.ask(DENY, r.deny.crossing()).await, Ok(json!(true)));
        r.looks.send_replace(true);
        let id = r.open(&root).await.unwrap();
        let id = id.as_str().unwrap();
        r.hub_has(&format!("hrafn/{id}")).await;
        r.hub_has(&format!("hrafn-state/{id}")).await;
        r.process.prepare_stop().await;
        r.host.end().await;
    });
}

/// Catches: a question that meets the settings of before, because the change was applied in a task of its own.
#[test]
fn what_the_hub_tells_is_in_force_for_the_next_line() {
    run(async |b, dir| {
        let r = Rig::new(b, dir).await;
        r.starts().await;
        let store = StoreId::from(hattr::BUS_STORE);
        let was = r.process.bus.head(&store).unwrap().version;
        assert_eq!(r.process.reads.read("search.builtin"), Ok(json!(true)));
        let off = Override {
            name: "search.builtin".into(),
            value: json!(false),
            source: "test".into(),
        };
        r.host
            .settings
            .set_overrides(None, vec![off])
            .await
            .unwrap();
        r.process.event(SETTINGS, r.settings()).unwrap();
        assert_eq!(r.process.reads.read("search.builtin"), Ok(json!(false)));
        assert_eq!(
            r.process.reads.generation(),
            r.host.reads().generation(),
            "the hub's count"
        );
        let now = r.process.bus.head(&store).unwrap().version;
        assert!(now > was, "who follows the settings hears of it");
        r.process.prepare_stop().await;
        r.host.end().await;
    });
}

/// Catches: a process that goes on with the list, or the settings, that the user has changed; and a user's path in its log.
#[test]
fn a_line_that_does_not_read_is_an_error_that_does_not_show_it() {
    run(async |b, dir| {
        let r = Rig::new(b, dir).await;
        r.starts().await;
        for event in [SETTINGS, DENY, CHANGE, RESYNC] {
            let data = json!({"at": "/projects/hunter2"});
            let refused = r.process.event(event, data).expect_err(event);
            assert!(!format!("{refused:?}").contains("hunter2"), "{refused:?}");
        }
        r.process.prepare_stop().await;
        r.host.end().await;
    });
}

/// Catches: an overlay whose changes the search does not hear of, and one that goes back to the hub as the search's own.
#[test]
fn a_store_of_the_hub_that_the_search_follows_is_on_its_bus_only() {
    run(async |b, dir| {
        let r = Rig::new(b, dir).await;
        r.starts().await;
        let hub = straumr::Bus::new(straumr::Limits::default());
        let streams = straumr::Volatile::new(&hub, straumr::STREAMS, "of-the-hub".into());
        let mut news = hub.subscribe([Cursor::start(straumr::STREAMS.into())]);
        let straumr::Delivery::Resync(first) = news.next().await else {
            panic!("a new follower begins with a resync");
        };
        r.process.event(RESYNC, json!(first)).unwrap();
        streams.transition(Delta::Streams {
            streams: ["s".to_owned()].into(),
            docs: ["d".to_owned()].into(),
        });
        let straumr::Delivery::Change(change) = news.next().await else {
            panic!("a change");
        };
        r.process.event(CHANGE, json!(change)).unwrap();
        let store = StoreId::from(straumr::STREAMS);
        assert_eq!(r.process.bus.last(&store), Some(change));

        // the forwarder has gone past it: a later store is there
        let _later = straumr::Volatile::new(&r.process.bus, "hrafn/later", "one".into());
        r.hub_has("hrafn/later").await;
        assert_eq!(r.bus.head(&store), None);
        r.process.prepare_stop().await;
        r.host.end().await;
    });
}

/// Catches: a project that is cut off at the hub's stop, and a store that the next process cannot open.
#[test]
fn the_stop_of_the_hub_closes_the_projects_and_then_the_stores() {
    run(async |b, dir| {
        let r = Rig::new(b, dir).await;
        r.starts().await;
        let root = repo(b, dir);
        r.open(&root).await.unwrap();
        assert!(
            kept::spawn(b, &r.folder).is_err(),
            "the process has it open"
        );
        let stop = r.process.prepare_stop();
        crate::clock::real_timeout(LIMIT, stop)
            .await
            .expect("the stop ends");
        let last = saman::lock(&r.host.moves).pop();
        assert!(matches!(last, Some(ProjectMove::Closed { .. })), "{last:?}");
        let (store, _kept) = kept::spawn(b, &r.folder).unwrap();
        store.shutdown();
        r.host.end().await;
    });
}

/// Catches: another machine that has lost its vectors and nobody who knows why; and a notice of a server that the user had
/// stopped.
#[test]
fn a_vector_server_that_was_on_stays_off_in_the_next_process_and_the_user_is_told() {
    run(async |b, dir| {
        let mut r = Rig::new(b, dir).await;
        let said = |r: &Rig| {
            let said = saman::lock(&r.host.said).clone();
            let mut notices = said.into_iter().filter(|(event, _)| event == "notice");
            notices.next().map(|(_, notice)| notice["text"].to_string())
        };
        for stopped in [false, true] {
            r.starts().await;
            let serve = json!({"listen": "127.0.0.1:0", "plain": true, "no_embed": true});
            r.ask("embed/serve-start", serve).await.unwrap();
            if stopped {
                let ended = r.ask("embed/serve-stop", json!({})).await;
                assert_eq!(ended, Ok(json!(true)));
            }
            r.process.ended();
            r.next_process(dir).await;
            saman::lock(&r.host.said).clear();
            r.starts().await;
            match said(&r) {
                Some(text) => assert!(!stopped && text.contains("127.0.0.1:0"), "{text}"),
                None => assert!(stopped, "nobody is told"),
            }
            let token = r.ask("embed/serve-token", json!({})).await;
            assert!(token.is_err(), "no server runs");
            r.next_process(dir).await;
        }
        r.host.end().await;
    });
}

/// Catches: an answer after the end of the link, when no list of what the user keeps out comes any more.
#[test]
fn after_the_end_of_the_link_the_search_answers_nothing() {
    run(async |b, dir| {
        let r = Rig::new(b, dir).await;
        r.starts().await;
        let root = repo(b, dir);
        r.open(&root).await.unwrap();
        r.process.ended();
        let late = r.open(&root).await.unwrap_err();
        assert_eq!(late.code, ErrorCode::Unavailable, "{late:?}");
        assert!(r.process.ended.is_cancelled(), "nobody waits for the hub");
        r.process.prepare_stop().await;
        r.host.end().await;
    });
}

/// Catches: a process that answers under the list that its hub told last, when the user has saved the file since.
#[test]
fn the_process_asks_its_hub_for_the_list_of_now() {
    run(async |b, dir| {
        let r = Rig::new(b, dir).await;
        r.starts().await;
        let root = repo(b, dir);
        r.open(&root).await.unwrap();
        let config = dir.join("config");
        eitri::fs::create_dir_all(b, &config).unwrap();
        let folder = eitri::fs::canonicalize(b, &root).unwrap();
        let list = json!({"version": 1, "entries": [{"kind": "folder", "path": folder}]});
        let file = config.join(norn::deny::DENY_FILE);
        eitri::replace_file(b, &file, list.to_string().as_bytes()).unwrap();
        // nothing tells the hub, and the hub tells the process nothing
        let refused = r.open(&root).await.unwrap_err();
        assert_eq!(refused.code, ErrorCode::NotAllowed, "{refused:?}");
        r.process.prepare_stop().await;
        r.host.end().await;
    });
}

/// The timers of an idle search that no event can replace: (the task that wakes, why). None now.
const WAKES: &[(&str, &str)] = &[];

/// Each file under DIR with its size and its last write. The shared memory of a store is no file of its own: who reads the
/// store writes there too.
fn files(
    b: &saman::Blocking,
    dir: &Path,
    out: &mut BTreeMap<PathBuf, (u64, std::time::SystemTime)>,
) {
    for entry in eitri::fs::read_dir(b, dir).unwrap() {
        let path = entry.unwrap().path();
        if eitri::fs::is_dir(b, &path) {
            files(b, &path, out);
        } else if !path.to_string_lossy().ends_with("-shm") {
            let is = eitri::fs::metadata(b, &path).unwrap();
            out.insert(path, (is.len(), is.modified().unwrap()));
        }
    }
}

/// Catches: a tick of the search in its own process, which the idle minute of the hub does not see (the hub's clock is not
/// the clock of its services). With an open project and nothing asked, a minute wakes only what [`WAKES`] names, says
/// nothing to the hub and writes no file.
#[test]
fn an_idle_minute_of_the_search_wakes_says_and_writes_nothing() {
    saman::entry(|b| {
        crate::clock::on_virtual(async {
            let dir = tempfile::tempdir().unwrap();
            let r = Rig::new(b, dir.path()).await;
            r.starts().await;
            let root = repo(b, dir.path());
            r.open(&root).await.unwrap();
            // the work that the open leaves ends before the minute begins: the first pass, its quiet periods, and the one
            // deadline that a store arms at a read (it wakes once, also when the read ended long before)
            assert_eq!(crate::clock::barrier().await, Vec::<String>::new());
            for _ in 0..=urdr::readers::READER_LIMIT.as_secs() {
                crate::clock::advance(Duration::from_secs(1)).await;
            }
            assert_eq!(crate::clock::barrier().await, Vec::<String>::new());

            saman::lock(&r.said).clear();
            let (mut before, mut after) = (BTreeMap::new(), BTreeMap::new());
            files(b, dir.path(), &mut before);
            let mut woke: BTreeMap<String, Vec<u32>> = BTreeMap::new();
            for second in 1..=60 {
                let step = crate::clock::advance(Duration::from_secs(1)).await;
                assert_eq!((step.busy.len(), step.unnamed), (0, 0), "{step:?}");
                for task in step.origins {
                    woke.entry(task).or_default().push(second);
                }
            }
            files(b, dir.path(), &mut after);
            let named: Vec<&str> = WAKES.iter().map(|(task, _)| *task).collect();
            let tasks: Vec<&str> = woke.keys().map(String::as_str).collect();
            assert_eq!(tasks, named, "each woke at these seconds: {woke:?}");
            assert_eq!(*saman::lock(&r.said), Vec::<&str>::new());
            assert_eq!(before, after);
            r.process.prepare_stop().await;
            r.host.end().await;
        });
    })
    .unwrap();
}
