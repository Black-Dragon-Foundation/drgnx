//! The anchor check of a project (work tracking §5.12): a memory whose anchored file changed becomes stale.
//!
//! One function, [`check`], with two kinds of caller: the start of a project (which is the first look after the hub
//! starts) and each change that can move a verdict, a published snapshot of the project's index or a written memory.
//! There is no timer. The changes that wait are one look.
//!
//! **An uncertain index is no change.** A content id comes from the index only while the file is as the row read it
//! ([`hrafn::current`]): a file that the index has not read, a row of a stopped or paused index that lags behind its
//! file, and a file on the deny list (the index has no row for it) give no verdict. A file that is not there is certain
//! without an index.

use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::sync::Weak;

use hrafn::tree::View;
use norn::write::memory::ANCHOR_HASH_HEX;
use norn::write::memory::anchors::{FileAnchor, Found, Verdict};

use crate::host::{Anchored, Host};
use crate::search::project::Project;

/// Where an anchor's file is.
enum At {
    /// Below the project's checkout, at this path.
    Here(String),
    /// Nowhere below the records' folder.
    Gone,
    /// In another project, or not to be told.
    Elsewhere,
}

/// The file of the anchor path REL below RECORDS, seen from the project at ROOT: RECORDS' own file, else that of the
/// first repository directly below RECORDS that has it (the anchor rule of the weekly check).
fn locate(b: &saman::Blocking, records: &Path, repos: &[PathBuf], root: &Path, rel: &str) -> At {
    if !Path::new(rel)
        .components()
        .all(|c| matches!(c, Component::Normal(_)))
    {
        return At::Elsewhere;
    }
    for base in std::iter::once(records).chain(repos.iter().map(PathBuf::as_path)) {
        let at = base.join(rel);
        match eitri::fs::symlink_metadata(b, &at) {
            Ok(_) => {
                return at
                    .strip_prefix(root)
                    .ok()
                    .and_then(Path::to_str)
                    .map_or(At::Elsewhere, |p| At::Here(p.to_owned()));
            }
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {}
            Err(_) => return At::Elsewhere,
        }
    }
    At::Gone
}

/// The repositories directly below RECORDS, in name order; none when the folder cannot be read.
fn repos(b: &saman::Blocking, records: &Path) -> Option<Vec<PathBuf>> {
    let mut out: Vec<PathBuf> = eitri::fs::read_dir(b, records)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| eitri::fs::present(b, p.join(".git")))
        .collect();
    out.sort();
    Some(out)
}

/// What SNAP and the disk say of ANCHORS, for the project at ROOT whose records are about the files below RECORDS.
fn look(
    b: &saman::Blocking,
    snap: &hrafn::Snapshot,
    root: &Path,
    records: &Path,
    anchors: Vec<FileAnchor>,
) -> Vec<Verdict> {
    // a project outside the records' folder holds none of their files; a folder that cannot be read says nothing
    if !root.starts_with(records) {
        return Vec::new();
    }
    let Some(repos) = repos(b, records) else {
        return Vec::new();
    };
    let located: Vec<(FileAnchor, At)> = anchors
        .into_iter()
        .map(|a| {
            let at = locate(b, records, &repos, root, &a.path);
            (a, at)
        })
        .collect();
    let here: Vec<String> = located
        .iter()
        .filter_map(|(_, at)| match at {
            At::Here(p) => Some(p.clone()),
            At::Gone | At::Elsewhere => None,
        })
        .collect();
    let contents = hrafn::current::current_blobs(b, snap, root, &here);
    located
        .into_iter()
        .filter_map(|(anchor, at)| {
            let found = match at {
                At::Here(path) => {
                    let content = contents.get(&path)?.get(..ANCHOR_HASH_HEX)?;
                    match &anchor.hash {
                        None => Found::Pin(content.to_owned()),
                        Some(pinned) if pinned != content => Found::Changed,
                        Some(_) => return None,
                    }
                }
                // an anchor that was never pinned may name no file at all (a short name in a text)
                At::Gone if anchor.hash.is_some() => Found::Changed,
                At::Gone | At::Elsewhere => return None,
            };
            Some(Verdict { anchor, found })
        })
        .collect()
}

/// Looks at the anchored files of PROJECT and writes what it finds.
pub(super) async fn check(host: &dyn Host, project: &Project) {
    let Anchored {
        folder: records,
        anchors,
    } = match host.file_anchors().await {
        Ok(Some(found)) => found,
        Ok(None) => return,
        Err(e) => {
            tracing::warn!("search: the anchored memories are not read: {e}");
            return;
        }
    };
    if anchors.is_empty() {
        return;
    }
    let snap = match project.store().snapshot(View::Base).await {
        Ok(snap) => snap,
        Err(e) => {
            tracing::warn!("search: the anchors are not checked: {e}");
            return;
        }
    };
    let root = project.root().to_path_buf();
    let verdicts = crate::clock::blocking(move |b| look(b, &snap, &root, &records, anchors)).await;
    match verdicts {
        Ok(found) if !found.is_empty() => {
            if let Err(e) = host.settle_anchors(found).await {
                tracing::warn!("search: the anchors' verdicts are not written: {e}");
            }
        }
        Ok(_) => {}
        Err(e) => tracing::warn!("search: the anchors are not checked: {e}"),
    }
}

/// Whether DELIVERY can move a verdict: of the records, only a write of a memory does.
fn matters(delivery: &straumr::Delivery) -> bool {
    match delivery {
        straumr::Delivery::Resync(_) => true,
        straumr::Delivery::Change(c) => match &c.delta {
            straumr::Delta::Records { ids } => ids.iter().any(|id| id.starts_with("memory:")),
            _ => true,
        },
    }
}

#[cfg(test)]
mod tests;

/// Checks the anchors of PROJECT now and after each change that matters, until the project or the hub ends.
pub(super) async fn follow(host: Weak<dyn Host>, bus: straumr::Bus, project: Weak<Project>) {
    let Some(index) = project.upgrade().map(|p| format!("hrafn/{}", p.id())) else {
        return;
    };
    let mut changes = bus.subscribe(
        [urdr::graph::publish::STORE, &index]
            .map(|s| straumr::Cursor::start(straumr::StoreId::from(s))),
    );
    loop {
        {
            let (Some(host), Some(project)) = (host.upgrade(), project.upgrade()) else {
                return;
            };
            check(&*host, &project).await;
        }
        let mut wake = matters(&changes.next().await);
        loop {
            while let Some(more) = changes.try_next() {
                wake |= matters(&more);
            }
            if wake {
                break;
            }
            wake = matters(&changes.next().await);
        }
    }
}
