//! What the search service asks of the hub ([`Host`]).  The hub implements it on its front; the service never names
//! the front.  One runtime database serves both the kept keys and the seen text of a hook session.

use crate::embed::ProviderEmbedder;
use crate::search::history::graph::CommitLinks;
use runstav::wire::Error;
use serde_json::Value;
use std::collections::HashMap;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;

/// A port call's future, on the heap: the trait stays object-safe.
pub type Boxed<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// What the search service asks of the hub.
pub trait Host: Send + Sync {
    fn settings(&self) -> &Arc<hattr::Settings>;
    fn bus(&self) -> &straumr::Bus;
    fn broadcast(&self, event: &str, data: Value);
    fn door(&self) -> norn::project::Door;
    /// The names under which the settings of the project of AT are kept; an error is never "no project".
    fn project_names<'a>(&'a self, at: &'a Path) -> Boxed<'a, villa::Result<Vec<String>>>;
    /// A sandboxed job wrote in the repository of ROOT, so git runs there only in a sandbox.  True when the answer
    /// cannot be read.
    fn is_touched<'a>(&'a self, root: &'a Path) -> Boxed<'a, bool>;
    /// The tasks, plans and sessions that the commits SHAS name in `work.db` (none when it has no graph or the read
    /// fails).
    fn commit_links(&self, shas: Vec<String>) -> Boxed<'_, HashMap<String, CommitLinks>>;
    /// The servers of CHAIN that can embed, as the gateway has them now.
    fn embedders(
        &self,
        chain: &[hattr::providers::ChainStep],
    ) -> Result<Vec<ProviderEmbedder>, Error>;
    /// The vector providers: id, URL, token and whether it is trusted with text.
    fn vectors(&self) -> Vec<(String, String, Option<String>, bool)>;
    /// What changes when a vector provider, its URL, its trust or its key does.
    fn vectors_stamp(&self) -> Vec<String>;
    /// Provider ID's URL, as the gateway's table has it.
    fn provider_base(&self, id: &str) -> Option<String>;
    fn ledger(&self) -> Arc<dyn bifrost::engine::Ledger>;
    fn runtime_db(&self) -> Option<urdr::Handle>;
}

impl<H: Host + ?Sized> Host for Arc<H> {
    fn settings(&self) -> &Arc<hattr::Settings> {
        (**self).settings()
    }
    fn bus(&self) -> &straumr::Bus {
        (**self).bus()
    }
    fn broadcast(&self, event: &str, data: Value) {
        (**self).broadcast(event, data);
    }
    fn door(&self) -> norn::project::Door {
        (**self).door()
    }
    fn project_names<'a>(&'a self, at: &'a Path) -> Boxed<'a, villa::Result<Vec<String>>> {
        (**self).project_names(at)
    }
    fn is_touched<'a>(&'a self, root: &'a Path) -> Boxed<'a, bool> {
        (**self).is_touched(root)
    }
    fn commit_links(&self, shas: Vec<String>) -> Boxed<'_, HashMap<String, CommitLinks>> {
        (**self).commit_links(shas)
    }
    fn embedders(
        &self,
        chain: &[hattr::providers::ChainStep],
    ) -> Result<Vec<ProviderEmbedder>, Error> {
        (**self).embedders(chain)
    }
    fn vectors(&self) -> Vec<(String, String, Option<String>, bool)> {
        (**self).vectors()
    }
    fn vectors_stamp(&self) -> Vec<String> {
        (**self).vectors_stamp()
    }
    fn provider_base(&self, id: &str) -> Option<String> {
        (**self).provider_base(id)
    }
    fn ledger(&self) -> Arc<dyn bifrost::engine::Ledger> {
        (**self).ledger()
    }
    fn runtime_db(&self) -> Option<urdr::Handle> {
        (**self).runtime_db()
    }
}
