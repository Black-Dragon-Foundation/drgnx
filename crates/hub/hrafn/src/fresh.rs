//! The bounded diff of blobs for a project with no watches: a query's check of the listing against the base's rows.
//! When tier 1 runs is the store's (`crate::state`: the dirty set and the due query).

use crate::index::known_blobs;
use crate::unread::{self, Found};
use crate::{CodeStore, StoreError, View};
use std::collections::{HashMap, HashSet};

/// What differs between the store and a fresh listing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Diff {
    /// Listed files whose blob is new or changed, and files that cannot be read any more, or can again.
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

/// The store's blobs against FOUND, with at most LIMIT differences named: the freshness check of a project that has
/// no watches, run at query time. A file that cannot be read is no difference while the store says so too.
pub async fn diff(store: &CodeStore, found: &Found, limit: usize) -> Result<Diff, StoreError> {
    let (known, unread) = store
        .handle()
        .read(|c| Ok((known_blobs(c)?, unread::rows(c, View::Base)?)))
        .await?;
    let was: HashMap<&str, _> = unread.iter().map(|(p, why)| (p.as_str(), *why)).collect();
    let is: HashMap<&str, _> = found
        .unread
        .iter()
        .map(|(p, why)| (p.as_str(), *why))
        .collect();
    let listed: HashSet<&str> = found.files.iter().map(|l| l.path.as_str()).collect();
    let mut d = Diff::default();
    let changed = found
        .files
        .iter()
        .filter(|l| known.get(&l.path) != Some(&l.blob) || was.contains_key(l.path.as_str()))
        .map(|l| l.path.clone())
        .chain(
            found
                .unread
                .iter()
                .filter(|(p, why)| was.get(p.as_str()) != Some(why))
                .map(|(p, _)| p.clone()),
        );
    let absent = |p: &str| !listed.contains(p) && !is.contains_key(p);
    let mut gone: Vec<String> = known
        .keys()
        .map(String::as_str)
        .chain(was.keys().copied())
        .filter(|p| absent(p))
        .map(str::to_string)
        .collect();
    gone.sort();
    gone.dedup();
    let all = changed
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
