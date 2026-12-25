//! The hub's disk sources as the service's disk engine takes them: one source for each name, whose answers are calls
//! into the hub. No answer is "not known": nothing of the hub's is removed.

use super::compose::Inner;
use forseti::disk::{DiskItem, DiskSource};
use leidangr::port::{DiskAsk, DiskIds, DiskOutcome, DiskPart, DiskRemoved, hub};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::sync::{Arc, Weak};

#[cfg(test)]
mod tests;

pub(super) struct HubSource {
    name: &'static str,
    reports_only: bool,
    inner: Weak<Inner>,
    runtime: tokio::runtime::Handle,
}

impl HubSource {
    /// One source for each of the hub's ([`leidangr::port::HUB_SOURCES`]), asking over the link of INNER on RUNTIME.
    pub(super) fn all(inner: &Arc<Inner>, runtime: &tokio::runtime::Handle) -> Vec<HubSource> {
        leidangr::port::HUB_SOURCES
            .iter()
            .map(|(name, reports_only)| HubSource {
                name,
                reports_only: *reports_only,
                inner: Arc::downgrade(inner),
                runtime: runtime.clone(),
            })
            .collect()
    }
}

impl HubSource {
    /// One call to the hub from the pass's blocking thread, with a bound.
    fn call<T: DeserializeOwned>(&self, method: &str, params: Value) -> villa::Result<T> {
        let inner = self
            .inner
            .upgrade()
            .ok_or_else(|| villa::Error::unavailable("the jobs service stops"))?;
        self.runtime.block_on(inner.read(method, params))
    }

    fn of(&self, id: &str) -> Value {
        json!(DiskIds {
            source: self.name.to_string(),
            ids: vec![id.to_string()],
        })
    }

    fn ask(&self, now: u64, from: usize) -> Value {
        json!(DiskAsk {
            source: self.name.to_string(),
            now,
            from,
        })
    }
}

impl DiskSource for HubSource {
    fn name(&self) -> &'static str {
        self.name
    }

    fn items(&self, _b: &saman::Blocking, now: u64) -> villa::Result<Vec<DiskItem>> {
        let mut items = Vec::new();
        let mut from = 0;
        loop {
            let part: DiskPart = self.call(hub::DISK_ITEMS, self.ask(now, from))?;
            items.extend(part.items);
            match part.next {
                Some(next) if next > from => from = next,
                Some(_) => return Err(villa::Error::internal("the parts do not go on")),
                None => return Ok(items),
            }
        }
    }

    fn live(&self, _b: &saman::Blocking, id: &str) -> bool {
        // no answer keeps the item
        match self.call::<Vec<String>>(hub::DISK_LIVE, self.of(id)) {
            Ok(live) => live.iter().any(|l| l == id),
            Err(e) => {
                tracing::warn!("runners: is {id} of {} live: {e}", self.name);
                true
            }
        }
    }

    fn remove(&self, _b: &saman::Blocking, id: &str) -> villa::Result<u64> {
        let removed: Vec<DiskRemoved> = self.call(hub::DISK_REMOVE, self.of(id))?;
        match removed.into_iter().find(|r| r.id == id).map(|r| r.outcome) {
            Some(DiskOutcome::Removed { bytes }) => Ok(bytes),
            Some(DiskOutcome::InUse) => Err(villa::Error::refused("the hub has it in use")),
            Some(DiskOutcome::Failed { why }) => Err(villa::Error::unavailable(why)),
            None => Err(villa::Error::internal("the hub did not say what it did")),
        }
    }

    fn reports_only(&self) -> bool {
        self.reports_only
    }

    fn active(&self, _b: &saman::Blocking) -> BTreeSet<String> {
        // with no answer the items are not known either, and `live` keeps each one
        self.call(hub::DISK_ACTIVE, self.ask(0, 0))
            .unwrap_or_else(|e| {
                tracing::warn!("runners: what of {} is in use: {e}", self.name);
                BTreeSet::new()
            })
    }
}
