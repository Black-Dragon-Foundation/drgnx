//! The hub and its search. This is the one file of the hub that has the search itself: every other part asks it here.
//!
//! - **Questions** go through [`muninn::index::Index`], which can be answered by another process. The rows of the wire and
//!   the agents' tools come in at [`serve`].
//! - **What the hub has on its own side** is asked of [`Search`] with no wait: the deny-list, the parser set, the disks and the
//!   entity embedder's state. The search gets the same ones at the hub's start.
//! - **`search/read`** ([`read`]) is the hub's: it judges a read by the agent's seen ledger in `runtime.db`.
//! - **The texts that are not on disk** ([`overlay_texts`], [`unsaved_texts`]) are the streams service's, for the search and
//!   for the parts of the hub that read them themselves.

#[cfg(test)]
pub(crate) mod linked;
mod read;

use super::Front;
use muninn::host::EditorTexts;
use muninn::index::{Asked, Here, Index, LocalEmbedder, LocalModel};
use muninn::search::{DocEmbedder as _, Hub};
use runstav::methods::Params;
use runstav::methods::search::DenyListStatus;
use runstav::wire::Error;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use urdr::graph::search::Embedder;

pub(crate) use muninn::search::kept::open as open_kept;

/// The hub's search.
pub struct Search {
    hub: Arc<Hub>,
    index: Arc<dyn Index>,
}

impl Search {
    /// A search whose one-shot tasks are owned by TREE (the hub's stop tree).
    pub(super) fn new(tree: &saman::tree::Tree) -> Search {
        let hub = Hub::new(tree);
        Search {
            index: Arc::new(Here(hub.clone())),
            hub,
        }
    }

    /// The questions that go to it.
    pub fn index(&self) -> &dyn Index {
        &*self.index
    }

    /// The front that it asks, once it is in its `Arc`.
    pub(crate) fn bind(&self, front: Weak<Front>) {
        self.hub.bind(front);
    }

    /// Where things are, once the server knows ([`Hub::configure`]).
    pub(crate) fn configure(
        &self,
        env: &runstav::paths::Env,
        deny: norn::deny::SharedDeny,
        kept: urdr::Handle,
        parsers: Arc<hrafn::chunk::Parsers>,
        disks: urdr::disk::Disks,
    ) {
        self.hub.configure(env, deny, kept, parsers, disks);
    }

    /// The holder of the hub's parser set.
    pub(crate) fn parsers(&self) -> Arc<hrafn::chunk::Parsers> {
        self.hub.parsers()
    }

    /// The hub's disks: every store of the hub joins them, so the pressure of a disk is one state for all.
    pub(crate) fn disks(&self) -> urdr::disk::Disks {
        self.hub.disks()
    }

    /// `status.deny_list`: none while the user's file is right.
    pub(super) fn deny_status(&self) -> Option<DenyListStatus> {
        self.hub.deny_status()
    }

    /// An error when the deny-list keeps PATH, which the parameter FIELD named, from everybody. Else what the answer about the
    /// file says of a bypass.
    pub(crate) async fn refuse_denied(
        &self,
        path: PathBuf,
        field: &str,
    ) -> Result<Option<String>, Error> {
        self.hub.refuse_denied(path, field).await
    }

    /// What the entity embedder shares with those that wake it and show it.
    pub(crate) fn entities(&self) -> &Arc<muninn::embed::Shared> {
        &self.hub.embed
    }

    /// `search.db`'s handle: the door of `__test_sql` into that store while the hub runs, through its one writer.
    #[cfg(feature = "test-hooks")]
    pub(crate) fn kept(&self) -> Option<urdr::Handle> {
        self.hub.kept()
    }

    /// How many projects were ended since the hub started (`__test_projects_ended`).
    #[cfg(feature = "test-hooks")]
    pub(crate) fn projects_ended(&self) -> u64 {
        self.hub.projects_ended()
    }
}

/// The answer of the row P of the wire (`search/*`, `embed/*`), for the connections and for the agents' tools.
pub(crate) async fn serve(f: &Front, p: Params) -> Asked {
    match p {
        // a read is noted in the agent's ledger, so it is never asked twice: it looks at the deny-list itself
        Params::SearchRead(p) => Ok(read::read(f, p).await.map(|text| json!(text))),
        p => f.search.index().ask(p).await,
    }
}

/// The embed role's chain as it is now, in the user's order ([`muninn::embed::ordered`]): each server of the role that
/// answers on this machine (each states its model first), the local engine when the role names it and it may run, and the
/// built-in model. The entity rounds and the memory recall's meaning route read the same chain; nothing falls back to
/// the CPU that the user's chain does not name.
pub(crate) async fn embed_entries(f: &Front) -> Vec<(muninn::embed::Label, Arc<dyn Embedder>)> {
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
    let local = |by, model| -> Arc<dyn Embedder> {
        Arc::new(LocalEmbedder::new(f.search.index.clone(), by, model))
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
