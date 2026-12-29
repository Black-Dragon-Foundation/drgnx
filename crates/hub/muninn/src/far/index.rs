//! The search in a process of its own, for the hub.

use super::any_path::AnyPath;
use super::shapes::{Tree, Vectors, Watch, Watched};
use super::{Reply, Wire, answer, ask, coded, read};
use crate::index::{Asked, CanAnswer, EmbedAsk, Index, IndexState, LocalModels};
use hattr::host::Boxed;
use hrafn::WatchEvent;
use runstav::methods::Params;
use runstav::methods::hub::{Degraded, WatchStatus};
use runstav::methods::search as w;
use runstav::registry;
use runstav::service::Service;
use runstav::wire::{Error, ErrorCode};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use urdr::graph::search::EmbedError;

const QUERY: &str = "index/query";
const SYMBOLS: &str = "index/symbols";
const CAN_ANSWER: &str = "index/can-answer";
const INDEXED: &str = "index/indexed";
const STATE: &str = "index/state";
const OPEN: &str = "index/open";
const WATCH: &str = "index/watch";
const WATCH_REFS: &str = "index/watch-refs";
const ADD_TREE: &str = "index/add-tree";
const MODELS: &str = "index/models";
const EMBED: &str = "index/embed";
const FOLLOWED: &str = "index/followed";
/// The one call of this port that goes to the hub, and an event when it could not be sent as a call.
const WATCHED: &str = "host/watched";

/// The most events in one [`WATCHED`]: with long paths it is well below the limit of a line.
const EVENTS: usize = 1000;

/// [`WATCH_REFS`].
#[derive(Debug, Serialize, Deserialize)]
struct Refs {
    id: String,
    epoch: u64,
    branches: Vec<String>,
}

/// [`ADD_TREE`].
#[derive(Debug, Serialize, Deserialize)]
struct NewTree {
    id: String,
    epoch: u64,
    tree: Tree,
}

/// The search at the other end of a link.
pub struct FarIndex {
    wire: Arc<dyn Wire>,
    /// Where the events of each follower go. The end of the link drops them all, so each follower sees the end.
    watched: Mutex<HashMap<u64, Sender<WatchEvent>>>,
    /// The number of the last follower.
    last: AtomicU64,
}

impl FarIndex {
    pub fn new(wire: Arc<dyn Wire>) -> FarIndex {
        FarIndex {
            wire,
            watched: Mutex::default(),
            last: AtomicU64::new(0),
        }
    }

    /// Whether METHOD, a call or an event of the search's process, is of this port and not of [`super::FarHost`]'s.
    pub fn answers(method: &str) -> bool {
        method == WATCHED
    }

    /// The answer to the call METHOD of the search's process (none: it is no call of this port). The events are with their
    /// follower when this returns.
    pub fn answer(&self, method: &str, params: Value) -> Option<Reply> {
        (method == WATCHED).then(|| {
            answer(WATCHED, params, |w: Watched| {
                std::future::ready(Ok(self.takes(w)))
            })
        })
    }

    /// Takes the event EVENT of the search's process. False: it is none of this port.
    pub fn told(&self, event: &str, data: Value) -> bool {
        if event != WATCHED {
            return false;
        }
        match read(WATCHED, data) {
            Ok(w) => {
                self.takes(w);
            }
            Err(e) => tracing::warn!("search: {}", e.message),
        }
        true
    }

    /// Gives the events of W to their follower. False: nobody follows any more.
    fn takes(&self, w: Watched) -> bool {
        let mut all = saman::lock(&self.watched);
        let Some(to) = all.get(&w.watch) else {
            return false;
        };
        let goes_on = !w.events.is_empty() && w.events.into_iter().all(|e| to.send(e).is_ok());
        if !goes_on {
            all.remove(&w.watch);
        }
        goes_on
    }

    /// The link has ended: no event comes any more.
    pub fn ended(&self) {
        saman::lock(&self.watched).clear();
    }
}

impl Index for FarIndex {
    fn ask(&self, p: Params) -> Boxed<'_, Asked> {
        let row = registry::registry()
            .iter()
            .find(|m| m.variant == p.variant() && m.served_by == Some(Service::Index));
        let Some(row) = row else {
            return Box::pin(std::future::ready(Err(Box::new(p))));
        };
        let told = ask(&*self.wire, row.name, p.to_value());
        Box::pin(async move { Ok(told.await) })
    }

    fn query(&self, q: w::QueryParams) -> Boxed<'_, Result<w::QueryAnswer, Error>> {
        ask(&*self.wire, QUERY, q)
    }

    fn definitions(&self, p: w::SymbolsParams) -> Boxed<'_, Result<w::SymbolsAnswer, Error>> {
        ask(&*self.wire, SYMBOLS, p)
    }

    fn can_answer(&self, q: CanAnswer) -> Boxed<'_, Result<(), String>> {
        let q = (AnyPath::from(&*q.root), q.op, q.paths, q.names);
        let told = ask::<Result<(), String>>(&*self.wire, CAN_ANSWER, q);
        Box::pin(async move { told.await.map_err(|e| e.message)? })
    }

    fn indexed<'a>(&'a self, main: &'a Path) -> Boxed<'a, Option<bool>> {
        let told = ask::<Option<bool>>(&*self.wire, INDEXED, AnyPath::from(main));
        // a search that is down, or one that does not know the question, is not a `no`
        Box::pin(async move { told.await.ok().flatten() })
    }

    fn state(&self) -> Boxed<'_, IndexState> {
        let told = ask(&*self.wire, STATE, ());
        Box::pin(async move {
            told.await.unwrap_or_else(|e: Error| IndexState {
                embedder: None,
                watch: WatchStatus {
                    max_user_watches: None,
                    projects: Vec::new(),
                },
                degraded: vec![Degraded {
                    part: "search".to_owned(),
                    kind: "down".to_owned(),
                    why: e.message,
                }],
            })
        })
    }

    fn open<'a>(&'a self, checkout: &'a Path) -> Boxed<'a, Result<String, Error>> {
        ask(&*self.wire, OPEN, AnyPath::from(checkout))
    }

    fn events<'a>(&'a self, id: &'a str, epoch: u64) -> Boxed<'a, Option<Receiver<WatchEvent>>> {
        let watch = self.last.fetch_add(1, Ordering::Relaxed) + 1;
        let (to, events) = mpsc::channel();
        // before the question: the first events can come before its answer
        saman::lock(&self.watched).insert(watch, to);
        let q = Watch {
            watch,
            id: id.to_owned(),
            epoch,
        };
        let told = ask::<bool>(&*self.wire, WATCH, q);
        Box::pin(async move {
            if told.await.unwrap_or(false) {
                return Some(events);
            }
            saman::lock(&self.watched).remove(&watch);
            None
        })
    }

    fn watch_refs<'a>(&'a self, id: &'a str, epoch: u64, branches: Vec<String>) -> Boxed<'a, ()> {
        let q = Refs {
            id: id.to_owned(),
            epoch,
            branches,
        };
        let told = ask::<()>(&*self.wire, WATCH_REFS, q);
        Box::pin(async move {
            if let Err(e) = told.await {
                tracing::debug!("search: no watch of branches: {}", e.message);
            }
        })
    }

    fn add_tree<'a>(&'a self, id: &'a str, epoch: u64, tree: hrafn::TreeSpec) -> Boxed<'a, bool> {
        let q = NewTree {
            id: id.to_owned(),
            epoch,
            tree: tree.into(),
        };
        let told = ask(&*self.wire, ADD_TREE, q);
        Box::pin(async move { told.await.unwrap_or(false) })
    }

    fn local_models(&self) -> Boxed<'_, LocalModels> {
        let told = ask(&*self.wire, MODELS, ());
        Box::pin(async move { told.await.unwrap_or_default() })
    }

    fn embed(&self, q: EmbedAsk) -> Boxed<'_, Result<Vec<Vec<f32>>, EmbedError>> {
        let told = ask::<Result<Vectors, String>>(&*self.wire, EMBED, q);
        Box::pin(async move {
            let vectors = told.await.map_err(|e| EmbedError(e.message))?;
            vectors.map(Into::into).map_err(EmbedError)
        })
    }

    fn deny_followed(&self, generation: u64) -> Boxed<'_, ()> {
        let told = ask::<()>(&*self.wire, FOLLOWED, generation);
        Box::pin(async move {
            // the next process opens no project before it has the list and has taken out what that keeps out
            if let Err(e) = told.await {
                tracing::debug!(
                    "search: the deny-list is followed at its next start: {}",
                    e.message
                );
            }
        })
    }

    /// The end of its process is the supervisor's: the process closes its projects when its link ends.
    fn end(&self) -> Boxed<'_, ()> {
        Box::pin(std::future::ready(()))
    }
}

/// The answer of INDEX to the call METHOD of the hub over WIRE (none: it is no call of [`FarIndex`]'s own; it can be a row,
/// [`answer_row`]).
pub fn answer_index(
    index: Arc<dyn Index>,
    wire: Arc<dyn Wire>,
    method: &str,
    params: Value,
) -> Option<Reply> {
    let i = index;
    Some(match method {
        QUERY => answer(QUERY, params, move |q| async move { i.query(q).await }),
        SYMBOLS => answer(
            SYMBOLS,
            params,
            move |p| async move { i.definitions(p).await },
        ),
        CAN_ANSWER => answer(
            CAN_ANSWER,
            params,
            move |(root, op, paths, names): (AnyPath, _, _, _)| async move {
                let q = CanAnswer {
                    root: root.0,
                    op,
                    paths,
                    names,
                };
                Ok(i.can_answer(q).await)
            },
        ),
        INDEXED => answer(INDEXED, params, move |at: AnyPath| async move {
            Ok(i.indexed(&at.0).await)
        }),
        STATE => answer(
            STATE,
            params,
            move |(): ()| async move { Ok(i.state().await) },
        ),
        OPEN => answer(OPEN, params, move |at: AnyPath| async move {
            i.open(&at.0).await
        }),
        WATCH => answer(WATCH, params, move |q: Watch| async move {
            let Some(events) = i.events(&q.id, q.epoch).await else {
                return Ok(false);
            };
            Ok(follow(wire, q.watch, events))
        }),
        WATCH_REFS => answer(WATCH_REFS, params, move |q: Refs| async move {
            i.watch_refs(&q.id, q.epoch, q.branches).await;
            Ok(())
        }),
        ADD_TREE => answer(ADD_TREE, params, move |q: NewTree| async move {
            Ok(i.add_tree(&q.id, q.epoch, q.tree.into()).await)
        }),
        MODELS => answer(MODELS, params, move |(): ()| async move {
            Ok(i.local_models().await)
        }),
        EMBED => answer(EMBED, params, move |q| async move {
            Ok(i.embed(q).await.map(Vectors::from).map_err(|e| e.0))
        }),
        FOLLOWED => answer(FOLLOWED, params, move |generation| async move {
            i.deny_followed(generation).await;
            Ok(())
        }),
        _ => return None,
    })
}

/// The answer to a row of the wire, and the keys of its params that no reader knows.
pub struct Answered {
    pub result: Result<Value, Error>,
    pub ignored: Vec<String>,
}

/// The answer of INDEX to the row METHOD with PARAMS.
pub fn answer_row(index: Arc<dyn Index>, method: &str, params: Value) -> Boxed<'static, Answered> {
    let decoded = match registry::find(method) {
        Some(row) => (row.decode)(&params),
        None => Err(not_served(method)),
    };
    let method = method.to_owned();
    Box::pin(async move {
        match decoded {
            Ok((p, ignored)) => Answered {
                result: match index.ask(p).await {
                    Ok(result) => result,
                    Err(_) => Err(not_served(&method)),
                },
                ignored,
            },
            Err(e) => Answered {
                result: Err(e),
                ignored: Vec::new(),
            },
        }
    })
}

fn not_served(method: &str) -> Error {
    Error::new(
        ErrorCode::NoMethod,
        format!("the search does not serve `{method}`"),
    )
}

/// Sends EVENTS to the follower WATCH until one side ends. Each batch waits for the answer to the one before it, so a burst
/// of events waits here and not in the queue of the link, which has a limit. False: they cannot be followed.
fn follow(wire: Arc<dyn Wire>, watch: u64, events: Receiver<WatchEvent>) -> bool {
    let (to, mut batches) = tokio::sync::mpsc::channel(EVENTS);
    // the watcher's channel is read by a thread, as each other reader of it does
    let reader = saman::spawn_thread("search:watched", move |b| {
        while let Ok(event) = saman::recv(b, &events) {
            if to.blocking_send(event).is_err() {
                break;
            }
        }
    });
    if let Err(e) = reader {
        tracing::warn!("search: a project's events are not followed: {e}");
        return false;
    }
    saman::spawn("search:watched", async move {
        loop {
            let mut events = Vec::new();
            batches.recv_many(&mut events, EVENTS).await;
            let last = events.is_empty();
            let Ok(told) = coded(WATCHED, Watched { watch, events }) else {
                return;
            };
            let goes_on = match wire.call(WATCHED, told.clone()) {
                Ok(answer) => answer.await.is_ok_and(|a| a == Value::Bool(true)),
                // too many calls wait: a follower that misses events would be wrong for good
                Err(_) => wire.tell(WATCHED, told),
            };
            if last || !goes_on {
                return;
            }
        }
    })
    .detach("ends with the project, its follower or the link");
    true
}
