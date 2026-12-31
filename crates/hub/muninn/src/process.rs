//! The search as a process of its own: what it does with the lines that its hub sends (docs/develop/hub.md, "Services").
//!
//! - **It starts at the first settings.** With them it opens `search.db` and the parsers, and has its search ready. The next
//!   lines are the deny-list and the proxies. Before the list it answers no question ([`norn::deny::SharedDeny::of_hub`]).
//! - **It asks its hub for each look at the deny-list** ([`DENY_LOOK`]). What the hub told before a question does not count:
//!   the user can have saved the file since. A hub that gives no answer in time is a refusal.
//! - **What the hub tells is in force when [`Process::event`] returns,** so each later line meets it. A value that does not
//!   read is an error there, and the caller ends the link: this process would go on with what the user has changed.
//! - **It has a bus of its own.** The hub's stores that it follows ([`needs::FOLLOWS`]) come in from the link, and each store
//!   of its own goes out ([`tell_stores`]). A change of the settings is one there too.
//! - **Its end** is [`Process::prepare_stop`] when the hub stops: the projects close, then the stores. When the link ends
//!   first, no answer goes out any more ([`Process::ended`]).

use crate::far::{Answered, FarHost, Wire, answer_index, answer_row, tell_stores};
use crate::index::{Here, Index};
use crate::parse_worker;
use crate::search::{Hub, kept, needs};
use hattr::View;
use hattr::host::Boxed;
use hattr::reads::Reads;
use norn::deny::SharedDeny;
use runstav::paths::{self, Env};
use runstav::service::{CHANGE, RESYNC, SETTINGS};
use runstav::stores::{Numbers, Stores};
use runstav::wire::{Error, ErrorCode};
use saman::Cancel;
use saman::tree::{Kind, Mode, Spec, Tree};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, OnceLock};
use straumr::{Change, Delta, Resync};

/// The hub's deny-list, as [`SharedDeny::crossing`] gives it: a call before the first question, then an event for each change.
pub const DENY: &str = "index/deny";

/// The call of this process to the hub for a look at the user's files, by the generation of the list that it has (null: none).
/// The answer is [`SharedDeny::for_process`]'s.
pub const DENY_LOOK: &str = "index/deny-look";

/// The hub's answer to [`DENY_LOOK`] with PARAMS: DENY is its own list.
pub async fn answer_look(deny: SharedDeny, params: Value) -> Result<Value, Error> {
    let has = serde_json::from_value::<Option<u64>>(params)
        .map_err(|e| Error::new(ErrorCode::InvalidParams, format!("`{DENY_LOOK}`: {e}")))?;
    let list = deny.for_process(has).await;
    list.map_err(|e| Error::new(ErrorCode::Unavailable, e.message()))
}

/// The deny-list of this process, whose looks go over WIRE.
fn asks_hub(wire: Arc<dyn Wire>) -> SharedDeny {
    SharedDeny::of_hub(Box::new(move |has| {
        let reply = wire.call(DENY_LOOK, serde_json::json!(has));
        let down = |e: Error| villa::Error::unavailable(e.message);
        Box::pin(async move { reply.map_err(down)?.await.map_err(down) })
    }))
}

/// The settings of this process: the last ones that the hub sent.
#[derive(Default)]
struct Held(Mutex<Option<Arc<View>>>);

impl Held {
    fn now(&self) -> villa::Result<Arc<View>> {
        saman::lock(&self.0)
            .clone()
            .ok_or_else(|| villa::Error::unavailable("the search has no settings yet"))
    }
}

impl Reads for Held {
    fn read(&self, name: &str) -> villa::Result<Value> {
        self.now()?.read(name)
    }
    fn read_strict(&self, name: &str, project: &str) -> villa::Result<(Value, bool)> {
        self.now()?.read_strict(name, project)
    }
    fn read_sent(&self, name: &str, project: &str) -> villa::Result<Option<Value>> {
        self.now()?.read_sent(name, project)
    }
    fn generation(&self) -> u64 {
        self.now().map_or(0, |view| view.generation())
    }
}

/// The search of one link.
pub struct Process {
    env: Env,
    /// The folders of the stores, as the hub said in the start arguments.
    numbers: Numbers,
    wire: Arc<dyn Wire>,
    reads: Arc<Held>,
    deny: SharedDeny,
    bus: straumr::Bus,
    /// The place of the settings on `bus`.
    settings: straumr::Volatile,
    hub: Arc<Hub>,
    index: Arc<dyn Index>,
    /// The hub behind the link. The search has it only as long as this process has it.
    host: OnceLock<Arc<FarHost>>,
    /// The hub tells nothing more.
    ended: Cancel,
    /// The tasks and the stores of this process.
    tree: Tree,
}

impl Process {
    /// The search of a hub with no state file.
    #[cfg(test)]
    pub fn new(env: Env, wire: Arc<dyn Wire>) -> Arc<Process> {
        Process::with(env, Numbers::WITHOUT_STATE_FILE, wire)
    }

    /// The search of the hub behind WIRE, with its folders as ENV says and its store in the folder that NUMBERS says.
    pub fn with(env: Env, numbers: Numbers, wire: Arc<dyn Wire>) -> Arc<Process> {
        let tree = Tree::new("search", Mode::InOrder);
        let bus = straumr::Bus::new(straumr::Limits::default());
        let settings = straumr::Volatile::new(&bus, hattr::BUS_STORE, urdr::new_instance());
        let hub = Hub::new(&tree);
        Arc::new(Process {
            env,
            numbers,
            deny: asks_hub(wire.clone()),
            wire,
            reads: Arc::default(),
            index: Arc::new(Here(hub.clone())),
            hub,
            settings,
            bus,
            host: OnceLock::new(),
            ended: Cancel::new(),
            tree,
        })
    }

    /// The answer to the call METHOD of the hub, or of a client through it.
    pub fn call(self: &Arc<Self>, method: &str, params: Value) -> Boxed<'static, Answered> {
        if let Some(reply) = answer_index(
            self.index.clone(),
            self.wire.clone(),
            method,
            params.clone(),
        ) {
            return answered(reply);
        }
        let me = self.clone();
        match method {
            SETTINGS => answered(async move { me.start(&params).await }),
            DENY => answered(std::future::ready(told(self.deny.told(params)))),
            #[cfg(feature = "test-hooks")]
            "__test_projects_ended" => {
                let ended = serde_json::json!({"ended": self.hub.projects_ended()});
                answered(std::future::ready(Ok(ended)))
            }
            // which of the variables NAMES this process has: its environment is closed to other processes
            #[cfg(feature = "test-hooks")]
            "__test_env" => {
                let names = params["names"].as_array().cloned().unwrap_or_default();
                let has = |n: &Value| n.as_str().is_some_and(|n| stig::var_os(n).is_some());
                let set: Vec<Value> = names.into_iter().filter(has).collect();
                answered(std::future::ready(Ok(serde_json::json!({"set": set}))))
            }
            #[cfg(feature = "test-hooks")]
            "__test_sql" => answered(async move { me.test_sql(&params).await }),
            _ => answer_row(self.index.clone(), method, params),
        }
    }

    /// EVENT of the hub, in force when this returns. An error: this process cannot go on.
    pub fn event(&self, event: &str, data: Value) -> villa::Result<()> {
        match event {
            SETTINGS => {
                self.set(View::new(&data)?);
            }
            DENY => self.deny.told(data)?,
            CHANGE => {
                self.bus.publish(read::<Change>(event, data)?);
            }
            RESYNC => {
                let Resync { store, head, .. } = read(event, data)?;
                self.bus.register(store, &head.instance_id, head.version);
            }
            _ => tracing::warn!(event, "the search takes no such event"),
        }
        Ok(())
    }

    /// The values of the names in [`needs::SECRETS`] that the hub has.
    pub fn secrets(&self, secrets: &BTreeMap<String, hulda::Secret<String>>) {
        // the hub's environment does not change while it runs: what came first is what holds
        let held: BTreeMap<String, String> = secrets
            .iter()
            .map(|(name, value)| (name.clone(), value.expose().clone()))
            .collect();
        bifrost::upstream::use_proxies(move |name| held.get(name).cloned());
    }

    /// The link has ended: no answer and no text goes out any more, and nobody waits for the hub.
    pub fn ended(&self) {
        self.ended.cancel();
        self.hub.link_ended();
    }

    /// The hub stops, and waits for this: the projects close, then the stores, each with all that it was given.
    pub async fn prepare_stop(&self) {
        // the hub sends no settings from now on
        self.ended.cancel();
        self.hub.close_projects().await;
        self.tree.stop(&Cancel::new()).await;
    }

    /// VIEW is in force from now on.
    fn set(&self, view: View) {
        *saman::lock(&self.reads.0) = Some(Arc::new(view));
        self.settings.transition(Delta::Settings {
            keys: ["effective".to_owned()].into(),
        });
    }

    /// The first line of the hub: its settings DATA. The search is ready when this ends well.
    async fn start(&self, data: &Value) -> Result<Value, Error> {
        self.set(View::new(data).map_err(failed)?);
        let disks = urdr::disk::Disks::default();
        let (env, numbers, on) = (self.env.clone(), self.numbers.clone(), disks.clone());
        let reads = self.reads.clone();
        let opened = crate::clock::blocking(move |b| {
            let hub = eitri::fs::canonicalize(b, paths::state_dir(&env).join("hub"))
                .map_err(|e| villa::Error::io(format!("the hub's folder: {e}")))?;
            let stores = Stores::at(paths::data_dir(&env), hub, numbers);
            let opened = kept::spawn_at(b, &stores, &on)?;
            Ok::<_, villa::Error>((opened, parse_worker::load(b, &env, Some(reads))))
        });
        let ((store, kept), parsers) = opened.await.map_err(failed)?.map_err(failed)?;
        let queue = kept.clone();
        let spec = Spec::new("search.db's thread", Kind::Store)
            .forced(store.stopper())
            .state(move || format!("{} requests queued", queue.queued()));
        self.tree.blocking(spec, move |_b| store.shutdown());
        kept.publish_pressure(&self.bus);

        let host = Arc::new(FarHost::new(
            self.wire.clone(),
            self.reads.clone(),
            self.bus.clone(),
            self.ended.clone(),
        ));
        if self.host.set(host.clone()).is_err() {
            return Err(Error::new(ErrorCode::Internal, "the search runs already"));
        }
        self.hub.bind(Arc::<FarHost>::downgrade(&host));
        let parsers = Arc::new(hrafn::chunk::Parsers::new(parsers));
        self.hub
            .configure(&self.env, self.deny.clone(), kept, parsers, disks);
        self.hub.serve_was_on(&*host).await;

        let (bus, wire) = (self.bus.clone(), self.wire.clone());
        crate::clock::spawn_in(&self.tree, "search:stores", async move {
            let mut others = needs::FOLLOWS.to_vec();
            others.push(hattr::BUS_STORE);
            tell_stores(&bus, &others, &*wire).await;
        });
        Ok(Value::Bool(true))
    }

    /// `__test_sql` on `search.db`: a test's own write.
    #[cfg(feature = "test-hooks")]
    async fn test_sql(&self, params: &Value) -> Result<Value, Error> {
        let refused = |e: String| Error::new(ErrorCode::InvalidParams, e);
        let script = params["sql"].as_str().unwrap_or_default().to_owned();
        let kept = self.hub.kept();
        let kept = kept.ok_or_else(|| refused("search.db is not open yet".into()))?;
        let done = kept.write(move |c| Ok(c.execute_batch(&script)?)).await;
        done.map_err(|e| refused(e.to_string()))?;
        Ok(serde_json::json!({"store": "search.db"}))
    }
}

fn answered(
    reply: impl Future<Output = Result<Value, Error>> + Send + 'static,
) -> Boxed<'static, Answered> {
    Box::pin(async move {
        Answered {
            result: reply.await,
            ignored: Vec::new(),
        }
    })
}

/// The answer to a line that tells something.
fn told(done: villa::Result<()>) -> Result<Value, Error> {
    done.map(|()| Value::Bool(true)).map_err(failed)
}

fn failed(e: villa::Error) -> Error {
    Error::new(ErrorCode::Internal, e.to_string())
}

/// DATA of EVENT as a T. The error has nothing of the value in it.
fn read<T: DeserializeOwned>(event: &str, data: Value) -> villa::Result<T> {
    serde_json::from_value(data)
        .map_err(|_| villa::Error::invalid(format!("the data of `{event}` does not read")))
}

#[cfg(test)]
mod tests;
