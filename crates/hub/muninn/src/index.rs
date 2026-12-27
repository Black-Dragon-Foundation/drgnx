//! What the hub asks of its search ([`Index`]), and the answers of a search in the same process ([`Here`]).
//!
//! It is the other direction of [`crate::host::Host`], under the same rule: each question and each answer is a value of its
//! own, so that the search can be a process of its own. The rows of the wire go through [`Index::ask`] whole.

use crate::embed::{Judged, RecordEmbedder, no_list_to_ask};
use crate::host::Host;
use crate::search::Hub;
use crate::search::engine::{as_caller, caller_now};
use crate::search::methods;
use crate::search::project::Project;
use hattr::host::Boxed;
use norn::deny::SharedDeny;
use runstav::methods::Params;
use runstav::methods::hub::{Degraded, EmbedderStatus, WatchStatus};
use runstav::methods::search as w;
use runstav::wire::{Error, ErrorCode};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use urdr::graph::search::{BoxFuture, EmbedError, Embedder};

/// The answer of a row, or the row back when the search does not serve it.
pub type Asked = Result<Result<Value, Error>, Box<Params>>;

/// What `status` says of the search.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct IndexState {
    pub embedder: Option<EmbedderStatus>,
    pub watch: WatchStatus,
    pub degraded: Vec<Degraded>,
}

/// The models of this machine that can embed now, each by the name of the vectors that it makes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalModels {
    /// The local engine: the provider that the `embed` role names it by, and its model.
    pub engine: Option<(String, String)>,
    /// The model of the built-in worker.
    pub builtin: Option<String>,
}

/// Which of the two.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum LocalModel {
    Engine,
    Builtin,
}

/// Vectors asked of a model of this machine.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmbedAsk {
    pub by: LocalModel,
    /// The model that the asker expects. Another one is an error, never vectors under the wrong name.
    pub model: String,
    /// The name that the engine counts the request under.
    pub caller: String,
    pub texts: EmbedTexts,
}

/// The texts to embed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EmbedTexts {
    /// The texts of records, judged under the hub's list of this generation ([`crate::embed::Judged`]).
    Records { texts: Vec<String>, generation: u64 },
    Question {
        text: String,
        instruction: Option<String>,
    },
}

/// What a question asks of the index ([`CanAnswer`]): the words of the files, or what the grammars read in them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnswerOp {
    /// Lines of a file, or a definition when the question names one.
    Read,
    Symbols,
    Usages,
    Outline,
    Search,
}

/// A question about a question: whether OP has a complete answer now about PATHS, files or folders relative to the checkout
/// ROOT (none: all of it).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CanAnswer {
    pub root: PathBuf,
    pub op: AnswerOp,
    pub paths: Vec<String>,
    /// The definitions that the question names.
    pub names: Vec<String>,
}

/// What the hub asks of its search.
pub trait Index: Send + Sync {
    /// The row P of the wire (`search/*`, `embed/*`).
    fn ask(&self, p: Params) -> Boxed<'_, Asked>;
    /// `search/query`, for a caller in the hub that goes on with the answer.
    fn query(&self, q: w::QueryParams) -> Boxed<'_, Result<w::QueryAnswer, Error>>;
    /// `search/symbols`, for such a caller.
    fn definitions(&self, p: w::SymbolsParams) -> Boxed<'_, Result<w::SymbolsAnswer, Error>>;
    /// Whether the question Q would have a complete answer now; else why not, in words. From the state that there is: no
    /// project is opened, no pass is started and none is waited for. After a "no", a project that has an index and is not
    /// open, or a worktree that is not, is opened in the background, so the same question has a "yes" later.
    fn can_answer(&self, q: CanAnswer) -> Boxed<'_, Result<(), String>>;
    /// Whether the project whose main checkout is MAIN is one of the open projects, which reads no store. None: not
    /// known (the search is not up, or does not know the question).
    fn indexed<'a>(&'a self, main: &'a Path) -> Boxed<'a, Option<bool>>;
    /// Its part of the hub's `status`.
    fn state(&self) -> Boxed<'_, IndexState>;
    /// The project of CHECKOUT, opened if it is not open: its id.
    fn open<'a>(&'a self, checkout: &'a Path) -> Boxed<'a, Result<String, Error>>;
    /// The watcher's events of the opening EPOCH of the project ID from now on (none: it is not open).
    fn events<'a>(
        &'a self,
        id: &'a str,
        epoch: u64,
    ) -> Boxed<'a, Option<Receiver<hrafn::WatchEvent>>>;
    /// The watcher of that opening tells of each move of BRANCHES, too.
    fn watch_refs<'a>(&'a self, id: &'a str, epoch: u64, branches: Vec<String>) -> Boxed<'a, ()>;
    /// That opening has TREE among its checkouts from now on. False when it has not.
    fn add_tree<'a>(&'a self, id: &'a str, epoch: u64, tree: hrafn::TreeSpec) -> Boxed<'a, bool>;
    /// The models of this machine that can embed now.
    fn local_models(&self) -> Boxed<'_, LocalModels>;
    /// The vectors of ASK's texts, in their order.
    fn embed(&self, ask: EmbedAsk) -> Boxed<'_, Result<Vec<Vec<f32>>, EmbedError>>;
    /// Until the open projects have followed the deny-list of GENERATION (`norn::deny::SharedDeny::changes`): what it keeps
    /// out is out of them. For the answer to a user who changed the list.
    fn deny_followed(&self, generation: u64) -> Boxed<'_, ()>;
    /// The end of the search: each open project is closed, and its store with it.
    fn end(&self) -> Boxed<'_, ()>;
}

/// The search in this process.
pub struct Here(pub Arc<Hub>);

impl Here {
    /// The hub's side for a question; an error while no question may be answered ([`Hub::may_answer`]).
    fn host(&self) -> Result<Arc<dyn Host>, Error> {
        self.0.may_answer()?;
        self.0.host().ok_or_else(|| {
            Error::new(
                ErrorCode::Internal,
                "search: the hub is not bound to its host".to_owned(),
            )
        })
    }

    /// WORK on the opening EPOCH of the project ID, on a blocking thread (none: it is not open, or the work did not end).
    async fn on_open<T: Send + 'static>(
        &self,
        id: &str,
        epoch: u64,
        work: impl FnOnce(&saman::Blocking, &Project) -> T + Send + 'static,
    ) -> Option<T> {
        let project = self.0.open_of(id, epoch).await?;
        match crate::clock::blocking(move |b| work(b, &project)).await {
            Ok(done) => Some(done),
            Err(e) => {
                tracing::warn!("search: a step on the open project {id}: {e}");
                None
            }
        }
    }

    /// The model BY as it is now, with the name of its vectors.
    async fn local(&self, by: LocalModel) -> Option<Arc<dyn RecordEmbedder>> {
        let host = self.host().ok()?;
        match by {
            LocalModel::Builtin => self.0.builtin().await.map(|b| b as Arc<dyn RecordEmbedder>),
            // whether bulk work may use it is said once, by `local_models`: a round that began goes on to its end
            LocalModel::Engine => {
                let (_, engine) = self.0.engine(&*host).await?;
                Some(engine)
            }
        }
    }
}

/// The list by which the hub judged records, at GENERATION, as this process has it now; an error when the list in force
/// is another one, or none.
pub(crate) async fn judged_at(
    deny: Option<SharedDeny>,
    generation: u64,
) -> Result<Judged, EmbedError> {
    let held = || EmbedError("the deny-list changed meanwhile".into());
    let deny = deny.ok_or_else(held)?;
    let looked = deny.look().await;
    let list = looked
        .vectors()
        .filter(|_| looked.generation() == generation);
    Ok(Judged {
        list: list.ok_or_else(held)?,
        deny,
        generation,
    })
}

impl Index for Here {
    fn ask(&self, p: Params) -> Boxed<'_, Asked> {
        Box::pin(async move {
            match self.host() {
                Ok(host) => methods::answer(&self.0, &*host, p).await,
                Err(e) => Ok(Err(e)),
            }
        })
    }

    fn query(&self, q: w::QueryParams) -> Boxed<'_, Result<w::QueryAnswer, Error>> {
        Box::pin(async move { self.0.query(&*self.host()?, &q).await })
    }

    fn definitions(&self, p: w::SymbolsParams) -> Boxed<'_, Result<w::SymbolsAnswer, Error>> {
        Box::pin(async move { self.0.definitions(&*self.host()?, p).await })
    }

    fn can_answer(&self, q: CanAnswer) -> Boxed<'_, Result<(), String>> {
        Box::pin(async move {
            let host = self.host().map_err(|e| e.message)?;
            self.0.can_answer(&*host, q).await
        })
    }

    fn indexed<'a>(&'a self, main: &'a Path) -> Boxed<'a, Option<bool>> {
        Box::pin(async move { Some(self.0.open_of_main(main).is_some()) })
    }

    fn state(&self) -> Boxed<'_, IndexState> {
        Box::pin(async move {
            let embedder = match self.0.host() {
                Some(host) => self.0.embedder(&*host).await,
                None => None,
            };
            IndexState {
                embedder,
                watch: self.0.watch_status(),
                degraded: self.0.degraded(),
            }
        })
    }

    fn open<'a>(&'a self, checkout: &'a Path) -> Boxed<'a, Result<String, Error>> {
        Box::pin(async move {
            let project = self.0.project(&*self.host()?, checkout).await?;
            Ok(project.id().to_owned())
        })
    }

    fn events<'a>(
        &'a self,
        id: &'a str,
        epoch: u64,
    ) -> Boxed<'a, Option<Receiver<hrafn::WatchEvent>>> {
        Box::pin(async move { Some(self.0.open_of(id, epoch).await?.tap()) })
    }

    fn watch_refs<'a>(&'a self, id: &'a str, epoch: u64, branches: Vec<String>) -> Boxed<'a, ()> {
        Box::pin(async move {
            self.on_open(id, epoch, move |b, project| {
                for branch in &branches {
                    project.watch_ref(b, branch);
                }
            })
            .await;
        })
    }

    fn add_tree<'a>(&'a self, id: &'a str, epoch: u64, tree: hrafn::TreeSpec) -> Boxed<'a, bool> {
        Box::pin(async move {
            let added = self.on_open(id, epoch, move |b, project| {
                // the watcher has the index's base from its start, under a key of its own
                if eitri::fs::canonicalize(b, &tree.root).is_ok_and(|r| r == project.base_root()) {
                    return true;
                }
                let at = tree.root.clone();
                match project.add_tree(b, tree) {
                    Ok(()) => true,
                    Err(e) => {
                        tracing::warn!("search: {} runs unwatched: {e}", at.display());
                        false
                    }
                }
            });
            added.await.unwrap_or(false)
        })
    }

    fn local_models(&self) -> Boxed<'_, LocalModels> {
        Box::pin(async move {
            // one that refuses each text is no model that can embed now
            let Ok(host) = self.host() else {
                return LocalModels::default();
            };
            let builtin = self.0.builtin().await.map(|b| b.model());
            let engine = self.0.engine_bulk(&*host).await;
            LocalModels {
                engine: engine.map(|(id, e)| (id, e.model())),
                builtin,
            }
        })
    }

    fn embed(&self, ask: EmbedAsk) -> Boxed<'_, Result<Vec<Vec<f32>>, EmbedError>> {
        let EmbedAsk {
            by,
            model,
            caller,
            texts,
        } = ask;
        Box::pin(as_caller(caller, async move {
            let Some(e) = self.local(by).await else {
                return Err(EmbedError("the model cannot embed now".into()));
            };
            let now = e.model();
            if now != model {
                return Err(EmbedError(format!("the model is {now} now, not {model}")));
            }
            match texts {
                EmbedTexts::Records { texts, generation } => {
                    let judged = judged_at(self.0.shared_deny(), generation).await?;
                    e.embed_records(&texts, &judged).await
                }
                EmbedTexts::Question { text, instruction } => {
                    let vector = e.embed_query(&text, instruction.as_deref()).await?;
                    Ok(vec![vector])
                }
            }
        }))
    }

    fn deny_followed(&self, generation: u64) -> Boxed<'_, ()> {
        Box::pin(self.0.deny_followed(generation))
    }

    fn end(&self) -> Boxed<'_, ()> {
        Box::pin(self.0.close_projects())
    }
}

/// A model of this machine for a caller in the hub: each request is a question to the search.
pub struct LocalEmbedder {
    index: Arc<dyn Index>,
    by: LocalModel,
    model: String,
}

impl LocalEmbedder {
    pub fn new(index: Arc<dyn Index>, by: LocalModel, model: String) -> LocalEmbedder {
        LocalEmbedder { index, by, model }
    }

    async fn vectors(&self, texts: EmbedTexts) -> Result<Vec<Vec<f32>>, EmbedError> {
        let ask = EmbedAsk {
            by: self.by,
            model: self.model.clone(),
            caller: caller_now(),
            texts,
        };
        self.index.embed(ask).await
    }
}

impl RecordEmbedder for LocalEmbedder {
    fn embed_records<'a>(
        &'a self,
        texts: &'a [String],
        judged: &'a Judged,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, EmbedError>> {
        Box::pin(self.vectors(EmbedTexts::Records {
            texts: texts.to_vec(),
            generation: judged.generation,
        }))
    }
}

impl Embedder for LocalEmbedder {
    fn embed<'a>(&'a self, _: &'a [String]) -> BoxFuture<'a, Result<Vec<Vec<f32>>, EmbedError>> {
        no_list_to_ask()
    }

    fn model(&self) -> String {
        self.model.clone()
    }

    fn embed_query<'a>(
        &'a self,
        q: &'a str,
        instruction: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Vec<f32>, EmbedError>> {
        Box::pin(async move {
            let ask = EmbedTexts::Question {
                text: q.to_owned(),
                instruction: instruction.map(str::to_owned),
            };
            let mut vectors = self.vectors(ask).await?;
            vectors
                .pop()
                .ok_or_else(|| EmbedError("the embedder gave no vector".into()))
        })
    }
}
