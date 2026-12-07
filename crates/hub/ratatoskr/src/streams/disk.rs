//! The streams' bytes in the disk register: each worktree (kind `StreamWorktree`) and the log store (kind `StreamLog`,
//! pinned). `live` reads the store's state row, never the disk.
//!
//! The one thing the source reads on the disk is how a worktree differs from its stream's text (`items`), and it tells the
//! store (`SawUnlogged`, `Settled`): the state row is what `live` and `remove` then follow.
//!
//! A removal never follows a link: the root is pinned (`eitri::open_path`), each file goes through `eitri::remove_beneath`, a
//! link inside is unlinked as a link, and a directory only after a link-free open of it.

use std::collections::BTreeSet;
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use forseti::JobTrust;
use forseti::disk::{DiskItem, ItemKind};
use leidangr::runners::disk::DiskSource;
use skra::StreamId;
use spor::{DropWhy, Store, WorktreeState, WtEvent};

use super::Service;

const LOG_ID: &str = "log";
const WORKTREE_PREFIX: &str = "wt:";

/// The bytes PATH takes on the disk: the blocks of every entry below it, a link counted as a link.
fn tree_bytes(path: &Path) -> u64 {
    let Ok(md) = std::fs::symlink_metadata(path) else {
        return 0;
    };
    let mut n = md.blocks() * 512;
    if md.is_dir()
        && let Ok(rd) = std::fs::read_dir(path)
    {
        for e in rd.flatten() {
            n += tree_bytes(&e.path());
        }
    }
    n
}

fn remove_rel(root: BorrowedFd<'_>, abs: &Path, rel: &Path) -> villa::Result<()> {
    if std::fs::symlink_metadata(abs)?.is_dir() {
        for e in std::fs::read_dir(abs)? {
            let e = e?;
            remove_rel(root, &abs.join(e.file_name()), &rel.join(e.file_name()))?;
        }
        // a link-free open of the folder, then the emptied folder goes
        eitri::open_beneath(root, rel, eitri::Kind::Dir)?;
        std::fs::remove_dir(abs)?;
    } else {
        eitri::remove_beneath(root, rel)?;
    }
    Ok(())
}

/// The entry NAME of ROOT removed with everything in it; the bytes freed. A folder that is not there frees none; an entry
/// that is a link is refused.
pub(super) fn remove_tree(root: &Path, name: &str) -> villa::Result<u64> {
    let path = root.join(name);
    let md = match std::fs::symlink_metadata(&path) {
        Ok(md) => md,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e.into()),
    };
    if md.file_type().is_symlink() {
        return Err(villa::Error::refused(format!(
            "{} is a link: not removed",
            path.display()
        )));
    }
    let bytes = tree_bytes(&path);
    let real = root.canonicalize()?;
    let pin = eitri::open_path(&real, eitri::Kind::Dir)?;
    remove_rel(pin.fd.as_fd(), &real.join(name), Path::new(name))?;
    Ok(bytes)
}

/// The file REL of DIR removed, no link followed.
pub(super) fn remove_file_in(dir: &Path, rel: &Path) -> villa::Result<()> {
    let pin = eitri::open_path(dir, eitri::Kind::Dir)?;
    eitri::remove_beneath(pin.fd.as_fd(), rel)?;
    Ok(())
}

/// The files below `dir`, relative to it (a link is not followed or listed).
fn files_below(dir: &Path, rel: &Path, out: &mut BTreeSet<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir.join(rel)) else {
        return;
    };
    for e in rd.flatten() {
        let r = rel.join(e.file_name());
        match e.file_type() {
            Ok(t) if t.is_dir() => files_below(dir, &r, out),
            Ok(t) if t.is_file() => {
                out.insert(r);
            }
            _ => {}
        }
    }
}

/// The paths where the worktree `dir` of stream `s` and the stream's text differ: a file on disk the stream does not have or
/// has differently, and a file of the stream that is gone from the disk.
fn unlogged(st: &mut Store, s: StreamId, dir: &Path) -> villa::Result<Vec<PathBuf>> {
    let mut on_disk = BTreeSet::new();
    files_below(dir, Path::new(""), &mut on_disk);
    let in_stream: BTreeSet<PathBuf> = st.paths(s)?.into_keys().collect();
    let mut diff = Vec::new();
    for path in on_disk.union(&in_stream) {
        let disk = eitri::fs::read(dir.join(path)).ok();
        if disk != st.text(s, path)? {
            diff.push(path.clone());
        }
    }
    Ok(diff)
}

/// The id of a stream's worktree item.
fn worktree_id(s: StreamId) -> String {
    format!("{WORKTREE_PREFIX}{:x}", s.0)
}

fn stream_of(id: &str) -> Option<StreamId> {
    u64::from_str_radix(id.strip_prefix(WORKTREE_PREFIX)?, 16)
        .ok()
        .map(StreamId)
}

/// The `streams` source of the disk register.
pub struct StreamsSource {
    service: Arc<Service>,
}

impl StreamsSource {
    pub fn new(service: Arc<Service>) -> StreamsSource {
        StreamsSource { service }
    }
}

fn item(id: String, kind: ItemKind, bytes: u64, md: Option<&std::fs::Metadata>) -> DiskItem {
    let time = md.map_or(0, |m| m.mtime().max(0) as u64);
    DiskItem {
        id,
        kind,
        owner: "streams".into(),
        machine: String::new(),
        bytes,
        last_used: time,
        created: time,
        name: None,
        budget_bytes: None,
        trust: JobTrust::Private,
    }
}

impl DiskSource for StreamsSource {
    fn name(&self) -> &'static str {
        "streams"
    }

    fn items(&self, _now: u64) -> villa::Result<Vec<DiskItem>> {
        let svc = self.service.clone();
        self.service.call_sync(move |st| -> villa::Result<_> {
            let mut out = Vec::new();
            for (s, state) in st.worktrees()? {
                let dir = svc.worktree_path(s);
                let Ok(md) = std::fs::symlink_metadata(&dir) else {
                    continue;
                };
                let diff = unlogged(st, s, &dir)?;
                match (&state, diff.is_empty()) {
                    (WorktreeState::Materialised { .. }, false) => {
                        let since = st.stream_version(s)?;
                        st.worktree_event(s, &WtEvent::SawUnlogged { paths: diff, since })?;
                    }
                    (WorktreeState::Unlogged { .. }, true) => {
                        st.worktree_event(s, &WtEvent::Settled)?;
                    }
                    _ => {}
                }
                out.push(item(
                    worktree_id(s),
                    ItemKind::StreamWorktree,
                    tree_bytes(&dir),
                    Some(&md),
                ));
            }
            out.push(item(
                LOG_ID.into(),
                ItemKind::StreamLog,
                st.log_bytes()?,
                None,
            ));
            Ok(out)
        })?
    }

    fn live(&self, id: &str) -> bool {
        let Some(s) = stream_of(id) else {
            // the log store, and anything this source does not know: kept
            return true;
        };
        self.service
            .call_sync(move |st| -> villa::Result<bool> {
                let open = st.stream_is_open(s)?;
                let state = st.worktree_state(s)?;
                Ok(match state {
                    WorktreeState::Materialised { .. } => !state.evictable(open),
                    WorktreeState::Unlogged { .. } => true,
                    WorktreeState::Absent | WorktreeState::Dropped { .. } => false,
                })
            })
            .and_then(|r| r)
            .unwrap_or(true)
    }

    fn remove(&self, id: &str) -> villa::Result<u64> {
        let Some(s) = stream_of(id) else {
            return Err(villa::Error::refused(format!(
                "{id} is not removed: the log store is the truth of every stream"
            )));
        };
        let svc = self.service.clone();
        self.service.call_sync(move |st| -> villa::Result<u64> {
            let open = st.stream_is_open(s)?;
            if !st.worktree_state(s)?.evictable(open) {
                return Err(villa::Error::refused(format!(
                    "the worktree of stream {} is in use or holds edits the log has not: kept",
                    s.0
                )));
            }
            let why = if open {
                DropWhy::Evicted
            } else {
                DropWhy::StreamEnded
            };
            st.worktree_event(s, &WtEvent::Drop(why))?;
            let dir = svc.worktree_path(s);
            match (dir.parent(), dir.file_name().and_then(|n| n.to_str())) {
                (Some(root), Some(name)) => remove_tree(root, name),
                _ => Ok(0),
            }
        })?
    }
}
