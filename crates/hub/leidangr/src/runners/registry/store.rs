//! Where the registry's records are kept: in memory for tests, in the graph for the hub.

use super::Record;
use mimir::BoxFuture;
use std::collections::BTreeMap;
use std::sync::Mutex;

/// Where the records are kept.
pub trait Store: Send + Sync {
    fn list(&self) -> BoxFuture<'_, Result<Vec<Record>, String>>;
    fn put<'a>(&'a self, r: &'a Record) -> BoxFuture<'a, Result<(), String>>;
    fn remove<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<(), String>>;
}

/// Records in memory: the hub's tests and the fleet's.
#[derive(Default)]
pub struct MemStore(Mutex<BTreeMap<String, Record>>);

impl Store for MemStore {
    fn list(&self) -> BoxFuture<'_, Result<Vec<Record>, String>> {
        Box::pin(async move { Ok(saman::lock(&self.0).values().cloned().collect()) })
    }

    fn put<'a>(&'a self, r: &'a Record) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            saman::lock(&self.0).insert(r.name.clone(), r.clone());
            Ok(())
        })
    }

    fn remove<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            saman::lock(&self.0).remove(name);
            Ok(())
        })
    }
}

/// Records as entities of kind `runner` in the graph, written as `("hub", Class::System)`.
pub struct UrdrStore(pub norn::store::CoordDb);

impl Store for UrdrStore {
    fn list(&self) -> BoxFuture<'_, Result<Vec<Record>, String>> {
        Box::pin(async move {
            let rows = self
                .0
                .read(|c| norn::read::runners::list(c, "runner"))
                .await
                .map_err(|e| e.to_string())?;
            Ok(rows
                .into_iter()
                .filter_map(
                    |(name, data)| match serde_json::from_value::<Record>(data) {
                        Ok(r) => Some(r),
                        Err(e) => {
                            tracing::warn!("runners: the record of {name} is unreadable: {e}");
                            None
                        }
                    },
                )
                .collect())
        })
    }

    fn put<'a>(&'a self, r: &'a Record) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let (name, data) = (
                r.name.clone(),
                serde_json::to_value(r).map_err(|e| e.to_string())?,
            );
            let meta =
                urdr::graph::TxMeta::new("hub", urdr::graph::Class::System, "runners/registry");
            self.0
                .write(meta, move |tx| {
                    norn::write::runners::put(tx, "runner", &name, data).map(|_| ())
                })
                .await
                .map_err(|e| e.to_string())
        })
    }

    fn remove<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let name = name.to_string();
            let meta =
                urdr::graph::TxMeta::new("hub", urdr::graph::Class::System, "runners/registry");
            self.0
                .write(meta, move |tx| {
                    norn::write::runners::remove(tx, "runner", &name)
                })
                .await
                .map_err(|e| e.to_string())
        })
    }
}
