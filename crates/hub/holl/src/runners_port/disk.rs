//! The hub's side of its own disk items, for the disk engine of the jobs service: the hub alone removes its files.

use crate::front::Front;
use forseti::disk::DiskSource;
use leidangr::port::{
    DISK_GROUP, DISK_PART, DiskAsk, DiskIds, DiskOutcome, DiskPart, DiskRemoved, hub,
};
use runstav::wire::{self, ErrorCode};
use serde_json::Value;
use std::sync::Arc;

use super::{answer, failed, params};

#[cfg(test)]
mod tests;

/// The answer of the disk call METHOD with DATA. The sources walk and remove files: each runs on a blocking thread.
pub(super) async fn serve(front: &Front, method: &str, data: Value) -> Result<Value, wire::Error> {
    match method {
        hub::DISK_ITEMS => {
            let ask: DiskAsk = params(data)?;
            let source = source_of(front, &ask.source)?;
            let from = ask.from;
            let mut items = on_disk(move |b| source.items(b, ask.now))
                .await?
                .map_err(failed)?;
            items.sort_by(|a, b| a.id.cmp(&b.id));
            let next = (items.len() > from.saturating_add(DISK_PART)).then(|| from + DISK_PART);
            let items = items.into_iter().skip(from).take(DISK_PART).collect();
            answer(DiskPart { items, next })
        }
        hub::DISK_ACTIVE => {
            let ask: DiskAsk = params(data)?;
            let source = source_of(front, &ask.source)?;
            answer(on_disk(move |b| source.active(b)).await?)
        }
        hub::DISK_LIVE => {
            let (source, ids) = group(front, data)?;
            answer(
                on_disk(move |b| {
                    ids.into_iter()
                        .filter(|id| source.live(b, id))
                        .collect::<Vec<_>>()
                })
                .await?,
            )
        }
        hub::DISK_REMOVE => {
            let (source, ids) = group(front, data)?;
            answer(on_disk(move |b| remove(b, &*source, ids)).await?)
        }
        _ => Err(wire::Error::new(ErrorCode::NoMethod, method.to_string())),
    }
}

/// Removes each of IDS that the hub may remove now: it looks again at what is in use and what it keeps.
fn remove(b: &saman::Blocking, source: &dyn DiskSource, ids: Vec<String>) -> Vec<DiskRemoved> {
    let active = source.active(b);
    ids.into_iter()
        .map(|id| {
            let outcome = if active.contains(&id) || source.live(b, &id) {
                DiskOutcome::InUse
            } else {
                match source.remove(b, &id) {
                    Ok(bytes) => DiskOutcome::Removed { bytes },
                    Err(e) => DiskOutcome::Failed { why: e.to_string() },
                }
            };
            DiskRemoved { id, outcome }
        })
        .collect()
}

/// A source that the hub does not have is an error, never an empty source.
fn source_of(front: &Front, name: &str) -> Result<Arc<dyn DiskSource>, wire::Error> {
    saman::lock(&front.disk_sources)
        .iter()
        .find(|s| s.name() == name)
        .cloned()
        .ok_or_else(|| failed(villa::Error::unavailable(format!("no disk source {name}"))))
}

type Group = (Arc<dyn DiskSource>, Vec<String>);

fn group(front: &Front, data: Value) -> Result<Group, wire::Error> {
    let ids: DiskIds = params(data)?;
    if ids.ids.len() > DISK_GROUP {
        return Err(failed(villa::Error::invalid(format!(
            "more than {DISK_GROUP} items in one call"
        ))));
    }
    Ok((source_of(front, &ids.source)?, ids.ids))
}

async fn on_disk<T: Send + 'static>(
    work: impl FnOnce(&saman::Blocking) -> T + Send + 'static,
) -> Result<T, wire::Error> {
    crate::clock::blocking(work)
        .await
        .map_err(|e| failed(villa::Error::internal(e.to_string())))
}
