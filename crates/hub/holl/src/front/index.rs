//! The hub and its search. This is the one file of the hub that has the search itself: every other part asks it here.
//!
//! - **Questions** go through [`muninn::index::Index`]. The search is a process of its own (`crate::services`), so each one
//!   goes over the link of that process ([`linked`]). The hub's own callers come in at [`serve`] with a row of the wire; a
//!   client's row goes to the process without a stop here.
//! - **What the hub has on its own side** is asked of [`Search`] and never waits for the process: the deny-list, the parser
//!   set, the disks and the entity embedder's state. So a file read works while the search is down.
//! - **`search/read`** ([`read`]) is the hub's: it judges a read by the agent's seen ledger in `runtime.db`. So is
//!   `search/bypass-deny`: the user's deny file is the hub's, and the process gets what the hub makes of it.
//! - **The texts that are not on disk** ([`overlay_texts`], [`unsaved_texts`]) are the streams service's, for the search and
//!   for the parts of the hub that read them themselves.

pub(crate) mod linked;
mod read;

use super::Front;
use crate::services::Services;
use mimir::BoxFuture;
use muninn::embed::RecordEmbedder;
use muninn::far::FarIndex;
use muninn::host::EditorTexts;
use muninn::index::{Asked, Index, LocalEmbedder, LocalModel};
use muninn::search::{DocEmbedder as _, methods};
use norn::deny::SharedDeny;
use runstav::methods::Params;
use runstav::methods::search::{BypassDenyParams, DenyListStatus};
use runstav::paths::Env;
use runstav::service::{Service, ServiceState};
use runstav::wire::{Error, ErrorCode};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use straumr::Cursor;

pub(crate) use muninn::search::kept::take_over_at as take_over_kept;
pub(crate) use read::{At, fits};

/// What the hub knows once it has its folders.
struct Doors {
    env: Env,
    /// The hub's one deny-list.
    deny: SharedDeny,
    parsers: Arc<hrafn::chunk::Parsers>,
    disks: urdr::disk::Disks,
}

/// The hub's search.
pub struct Search {
    far: Arc<FarIndex>,
    index: Arc<dyn Index>,
    doors: OnceLock<Doors>,
    /// What the entity embedder shares with those that wake it and show it.
    entities: Arc<muninn::embed::Shared>,
    #[cfg(feature = "test-hooks")]
    services: Arc<Services>,
    #[cfg(test)]
    here: Here,
}

/// The search in the hub's own process, for the tests that ask it with no process beside them.
#[cfg(test)]
struct Here {
    hub: Arc<muninn::search::Hub>,
    /// Set by [`Search::configure`].
    index: OnceLock<Arc<dyn Index>>,
}

impl Search {
    /// The search that runs as the index service of SERVICES. A test's own search ends with TREE.
    pub(super) fn new(services: &Arc<Services>, _tree: &saman::tree::Tree) -> Search {
        let far = Arc::new(FarIndex::new(Arc::new(linked::ToSearch(services.clone()))));
        Search {
            index: far.clone(),
            far,
            doors: OnceLock::new(),
            entities: Arc::default(),
            #[cfg(feature = "test-hooks")]
            services: services.clone(),
            #[cfg(test)]
            here: Here {
                hub: muninn::search::Hub::new(_tree),
                index: OnceLock::new(),
            },
        }
    }

    /// The questions that go to it.
    pub fn index(&self) -> &dyn Index {
        &**self.shared()
    }

    /// [`Search::index`], for a task that outlives the call.
    pub(crate) fn owned(&self) -> Arc<dyn Index> {
        self.shared().clone()
    }

    fn shared(&self) -> &Arc<dyn Index> {
        #[cfg(test)]
        if let Some(here) = self.here.index.get() {
            return here;
        }
        &self.index
    }

    /// Where things are on the hub's side, once the server knows.
    pub(crate) fn open(
        &self,
        env: &Env,
        deny: SharedDeny,
        parsers: Arc<hrafn::chunk::Parsers>,
        disks: urdr::disk::Disks,
    ) {
        let doors = Doors {
            env: env.clone(),
            deny,
            parsers,
            disks,
        };
        if self.doors.set(doors).is_err() {
            tracing::warn!("search: its folders were known before");
        }
    }

    /// [`Search::open`], and the search itself runs in this process, with FRONT as its host and its kept decisions in KEPT.
    #[cfg(test)]
    pub(crate) fn configure(
        &self,
        front: &Arc<Front>,
        env: &Env,
        deny: SharedDeny,
        kept: urdr::Handle,
        parsers: Arc<hrafn::chunk::Parsers>,
        disks: urdr::disk::Disks,
    ) {
        self.open(env, deny.clone(), parsers.clone(), disks.clone());
        self.here.hub.bind(Arc::<Front>::downgrade(front));
        self.here.hub.configure(env, deny, kept, parsers, disks);
        let here = Arc::new(muninn::index::Here(self.here.hub.clone()));
        assert!(self.here.index.set(here).is_ok(), "one search for a front");
    }

    fn doors(&self) -> Result<&Doors, Error> {
        self.doors.get().ok_or_else(|| {
            Error::new(
                ErrorCode::Internal,
                "search is not set up in this hub (no folders yet)",
            )
        })
    }

    /// The holder of the hub's parser set; a text-only one before the server knows its folders (nothing then parses).
    pub(crate) fn parsers(&self) -> Arc<hrafn::chunk::Parsers> {
        match self.doors.get() {
            Some(d) => d.parsers.clone(),
            None => Arc::new(hrafn::chunk::Parsers::text_only()),
        }
    }

    /// The hub's parser set is replaced by what the packs name now.
    pub(crate) async fn load_parsers(&self) -> Result<(), Error> {
        let d = self.doors()?;
        let env = d.env.clone();
        let next = crate::clock::blocking(move |b| crate::parse_worker::load(b, &env, None))
            .await
            .map_err(|e| Error::new(ErrorCode::Internal, e.to_string()))?;
        d.parsers.replace(next);
        Ok(())
    }

    /// The hub's disks: every store of the hub joins them, so the pressure of a disk is one state for all. Private ones
    /// before the server knows them.
    pub(crate) fn disks(&self) -> urdr::disk::Disks {
        self.doors
            .get()
            .map(|d| d.disks.clone())
            .unwrap_or_default()
    }

    /// `status.deny_list`: none while the user's file is right.
    pub(super) fn deny_status(&self) -> Option<DenyListStatus> {
        methods::deny_status(&self.doors.get()?.deny)
    }

    /// The hub's one deny list; none before the search is set up.
    pub(super) fn deny_shared(&self) -> Option<SharedDeny> {
        self.doors.get().map(|d| d.deny.clone())
    }

    /// Moves when the list that [`Search::refusals`] asks changes, and when a look at it has an answer again. None before
    /// the search is set up.
    pub(super) fn deny_changes(&self) -> Option<tokio::sync::watch::Receiver<u64>> {
        self.doors.get().map(|d| d.deny.words())
    }

    /// An error when PATH, which the parameter FIELD named, is not for an agent. Else what the answer about the file says of a
    /// bypass.
    pub(crate) async fn refuse_private(
        &self,
        path: PathBuf,
        field: &str,
    ) -> Result<Option<String>, Error> {
        methods::refuse_private(&self.doors()?.deny, path, field).await
    }

    /// The deny-list in force, by a look. An error while there is no list.
    pub(crate) async fn deny_list(&self) -> Result<Arc<norn::deny::DenyList>, Error> {
        let looked = self.doors()?.deny.look().await;
        looked
            .search()
            .map_err(|why| Error::new(runstav::wire::ErrorCode::NotAllowed, why.to_string()))
    }

    /// Whether the deny-list can keep a file under ROOT, a true path, out. An error while there is no list.
    pub(crate) async fn deny_reaches(&self, root: &std::path::Path) -> Result<bool, Error> {
        let looked = self.doors()?.deny.look().await;
        let list = looked
            .search()
            .map_err(|why| Error::new(runstav::wire::ErrorCode::NotAllowed, why.to_string()))?;
        let root = root.to_path_buf();
        crate::clock::blocking(move |b| list.reaches(b, &root))
            .await
            .map_err(|e| Error::new(runstav::wire::ErrorCode::Internal, e.to_string()))
    }

    /// Why each of PATHS is not for an agent ([`methods::agent_refusals`]).
    pub(crate) async fn agent_refusals(
        &self,
        paths: Vec<PathBuf>,
    ) -> Result<Vec<Option<String>>, Error> {
        methods::agent_refusals(&self.doors()?.deny, paths).await
    }

    /// Why the deny-list keeps each of PATHS out ([`methods::refusals`]).
    pub(crate) async fn refusals(&self, paths: Vec<PathBuf>) -> Result<Vec<Option<String>>, Error> {
        methods::refusals(&self.doors()?.deny, paths).await
    }

    /// `search/bypass-deny`: the answer comes when the open projects have followed what the user said.
    async fn bypass_deny(&self, p: &BypassDenyParams) -> Result<DenyListStatus, Error> {
        let is = methods::bypass_deny(&self.doors()?.deny, p).await?;
        self.deny_followed().await;
        Ok(is)
    }

    /// Until the open projects have followed the deny-list that is in force now. At once while the search has no process:
    /// the next one opens no project before it has the list.
    pub(super) async fn deny_followed(&self) {
        let Some(d) = self.doors.get() else {
            return;
        };
        let generation = *d.deny.changes().borrow();
        self.index().deny_followed(generation).await;
    }

    /// What the entity embedder shares with those that wake it and show it.
    pub(crate) fn entities(&self) -> &Arc<muninn::embed::Shared> {
        &self.entities
    }

    /// The answer of the search's process to the test's call METHOD (`__test_sql` on its store `search.db`,
    /// `__test_projects_ended`).
    #[cfg(feature = "test-hooks")]
    pub(crate) async fn test_call(
        &self,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, Error> {
        let call = self.services.call(Service::Index, method, params, None);
        let answer = call.await?;
        Ok(answer.result)
    }
}

/// The answer of the row P of the wire (`search/*`, `embed/*`), for the hub's rows and for the agents' tools.
pub(crate) async fn serve(f: &Front, p: Params) -> Asked {
    match p {
        // a read is noted in the agent's ledger, so it is never asked twice: it looks at the deny-list itself
        Params::SearchRead(p) => Ok(read_at(f, p, At::Ask).await),
        Params::SearchBypassDeny(p) => Ok(f.search.bypass_deny(&p).await.map(|is| json!(is))),
        p => f.search.index().ask(p).await,
    }
}

/// `search/read` for the checkout AT.
pub(crate) async fn read_at(
    f: &Front,
    p: runstav::methods::search::ReadParams,
    at: At,
) -> Result<serde_json::Value, Error> {
    read::read(f, p, at).await.map(|text| json!(text))
}

/// The most time that an agent's question waits for a search that starts again: a new process has 30 s for its hello, and
/// the supervisor waits 8 s before it at most.
const RUNS_AGAIN_IN: Duration = Duration::from_secs(40);

/// The answer to ASK for an agent, whose client has no list of the services to look at. While the search starts, or after it
/// has ended with the question in flight, ASK is made once more when the search runs. WRITES: an ASK that has reached the
/// search is not made again, for nobody knows what it did.
pub(crate) async fn for_an_agent<T>(
    f: &Front,
    writes: bool,
    ask: impl Fn() -> BoxFuture<'static, Result<T, Error>>,
) -> Result<T, Error> {
    let first = match ask().await {
        Err(e) if e.code == ErrorCode::Unavailable && !(writes && reached(&e)) => e,
        done => return done,
    };
    // a deadline: a search that hangs in its first lines says nothing
    match crate::clock::timeout(RUNS_AGAIN_IN, runs(f)).await {
        Ok(true) => {}
        Ok(false) | Err(_) => return Err(first),
    }
    ask().await.map_err(|e| match e.code {
        ErrorCode::Unavailable => Error {
            message: format!("The search restarts. Ask again in a moment. {}", e.message),
            ..e
        },
        _ => e,
    })
}

/// Whether the call of E, an `unavailable` error, had reached its service.
fn reached(e: &Error) -> bool {
    e.data.as_ref().is_some_and(|data| data["sent"] == true)
}

/// Waits until the search runs. False: it is down, or this hub keeps none.
async fn runs(f: &Front) -> bool {
    let mut news = f
        .bus
        .bus()
        .subscribe([Cursor::start(crate::services::STORE.into())]);
    loop {
        let all = f.services.list().services;
        match all.iter().find(|s| s.service == Service::Index) {
            Some(s) if s.state == ServiceState::Running => return true,
            None => return false,
            Some(s) if s.state == ServiceState::Down => return false,
            Some(_) => {}
        }
        news.next().await;
    }
}

/// The embed role's chain as it is now, in the user's order ([`muninn::embed::ordered`]): each server of the role that
/// answers on this machine (each states its model first), the local engine when the role names it and it may run, and the
/// built-in model. The entity rounds and the memory recall's meaning route read the same chain; nothing falls back to
/// the CPU that the user's chain does not name.
pub(crate) async fn embed_entries(
    f: &Front,
) -> Vec<(muninn::embed::Label, Arc<dyn RecordEmbedder>)> {
    let current = f.settings.current();
    let steps = crate::settings::providers::role_chain(
        &current.loaded.values.ai_roles,
        &crate::settings::defaults().roles,
        "embed",
    );
    let providers = f.gate.embedders(&steps).unwrap_or_default();
    let search_builtin = current.loaded.values.search_builtin;
    // a server's vectors are keyed by the fingerprint it proves: each provider states its model before the chain
    // is built, and one that does not answer stays `unprobed:<provider>` (it embeds nothing)
    for p in &providers {
        annall::done(p.probe().await, "a provider's probe");
    }
    let models = f.search.index().local_models().await;
    let local = |by, model| -> Arc<dyn RecordEmbedder> {
        Arc::new(LocalEmbedder::new(f.search.shared().clone(), by, model))
    };
    let builtin = models.builtin.map(|m| local(LocalModel::Builtin, m));
    let engine = models
        .engine
        .map(|(id, m)| (id, local(LocalModel::Engine, m)));
    let engine = engine.as_ref().map(|(id, e)| (id.as_str(), e.clone()));
    muninn::embed::ordered(&steps, providers, engine, builtin, search_builtin)
}

/// The texts of the overlay that the session KEY has in the worktree ROOT (none when it has none).
pub(crate) async fn overlay_texts(
    f: &Front,
    key: &str,
    root: &Path,
) -> villa::Result<hrafn::aside::Overlaid> {
    match laekr::streams::service_of(f) {
        Some(svc) => svc.overlay_texts(key, root).await,
        None => Ok(Vec::new()),
    }
}

/// The texts under ROOT that the user's editor holds and has not saved: of the editors' journals, which the streams service
/// reads. The one source, for searches and for `tx`.
pub(crate) async fn unsaved_texts(f: &Front, root: &Path) -> villa::Result<EditorTexts> {
    match laekr::streams::service_of(f) {
        Some(svc) => svc.unsaved_texts(root).await,
        None => Err(villa::Error::conflict("the hub is starting")),
    }
}
