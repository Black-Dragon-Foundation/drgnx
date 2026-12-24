//! Meaning search over the texts that are not on disk (MCP plan §0 point 10): the one owner of the overlay texts'
//! vectors in memory and of the steps that make them.

use std::path::Path;
use std::sync::Arc;

use hrafn::aside::Asides;
use hrafn::cache::VectorCache;
use hrafn::chunk::ParserSet;
use hrafn::{StoreError, TokenCount};
use hrafn_embed::fingerprint::Fingerprint;

use super::DocEmbedder;
use super::mem_rank::Plan;
use super::mem_vectors::{Key, Owner};

/// The most bytes of overlay vectors the hub holds.
pub const MEMORY_LIMIT: usize = 64 * 1024 * 1024;

/// The model of this machine that ranks a query, and how its texts are cut.
pub struct By<'a> {
    pub fp: Fingerprint,
    pub set: &'a Arc<ParserSet>,
    pub counter: Option<&'a dyn TokenCount>,
    pub cache: &'a VectorCache,
}

/// The vectors and the steps.
#[derive(Debug)]
pub struct Meaning {}

impl Meaning {
    pub fn new(_limit: usize) -> Meaning {
        Meaning {}
    }

    /// What a ranked query takes from OWNER's ASIDES; BY: none when the query has no vectors of a model of this
    /// machine, and then no text is read for them.
    pub async fn rank(
        &self,
        _owner: &Owner,
        _asides: &Asides,
        _by: Option<By<'_>>,
    ) -> Result<Plan, StoreError> {
        Ok(Plan::default())
    }

    /// Queues MISSING (the chunks of PROJECT that have no vector of FP). A step to run when none runs for them.
    pub fn queue(
        self: &Arc<Self>,
        _project: &Path,
        _fp: Fingerprint,
        _missing: Vec<(Key, String)>,
        _embed: Arc<dyn DocEmbedder>,
    ) -> Option<impl Future<Output = ()> + Send + use<>> {
        None::<std::future::Ready<()>>
    }

    /// The overlays that hold or want a vector.
    pub fn owners(&self) -> Vec<Owner> {
        Vec::new()
    }

    /// Keeps only what KEEP holds for.
    pub fn retain(&self, _keep: impl Fn(&Owner, &str) -> bool) {}

    /// The bytes of the vectors held.
    pub fn used(&self) -> usize {
        usize::MAX
    }
}

#[cfg(test)]
mod tests;
