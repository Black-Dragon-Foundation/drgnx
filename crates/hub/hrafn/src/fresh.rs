//! The bounded diff of blobs for a project with no watches: a query's check of the listing against the base's rows.
//! When tier 1 runs is the store's (`crate::state`: the dirty set and the due query).

use crate::index::known_blobs;
use crate::{CodeStore, Listed, StoreError};
use std::collections::HashSet;

/// What differs between the store and a fresh listing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Diff {
    /// Listed files whose blob is new or changed.
    pub changed: Vec<String>,
    /// Indexed files no longer listed.
    pub gone: Vec<String>,
    /// More than the limit differ: the lists hold the first ones, and the caller refreshes everything.
    pub capped: bool,
}

impl Diff {
    pub fn is_empty(&self) -> bool {
        self.changed.is_empty() && self.gone.is_empty() && !self.capped
    }
}

/// The store's blobs against LISTED, with at most LIMIT differences named: the freshness check of a project that has
/// no watches, run at query time.
pub async fn diff(store: &CodeStore, listed: &[Listed], limit: usize) -> Result<Diff, StoreError> {
    let known = store.handle().read(known_blobs).await?;
    let names: HashSet<&str> = listed.iter().map(|l| l.path.as_str()).collect();
    let mut d = Diff::default();
    let changed: Vec<String> = listed
        .iter()
        .filter(|l| known.get(&l.path) != Some(&l.blob))
        .map(|l| l.path.clone())
        .collect();
    let mut gone: Vec<String> = known
        .into_keys()
        .filter(|p| !names.contains(p.as_str()))
        .collect();
    gone.sort();
    let all = changed
        .into_iter()
        .map(|p| (true, p))
        .chain(gone.into_iter().map(|p| (false, p)));
    for (i, (is_listed, p)) in all.enumerate() {
        if i >= limit {
            d.capped = true;
            break;
        }
        if is_listed {
            d.changed.push(p);
        } else {
            d.gone.push(p);
        }
    }
    Ok(d)
}
