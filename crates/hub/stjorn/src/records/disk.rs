//! The records' bytes on the disk register (`runners::disk`, 2026-11-23-urdr.md Wave 2): two hub-side producers that
//! report what they own through [`DiskSource`], and remove it only through their own `remove`.
//!
//! - [`RecordsSource`] (`records`): each `<hub>/records-backup/<date>[-n]/` (a records backup) and each nightly
//!   `<data>/backup/work-YYYYMMDD.db` (a store backup).  Evictable after 3 days like any other kind.  Kept: the
//!   newest two nightly copies, every nightly copy while an excise runs, and a records backup made in the last day.
//! - [`RecordingsSource`] (`recordings`): each directory with a `manifest.json` under the `recordings.root` setting.
//!   Evictable after 30 days unused.  Kept: the recording being written now, an `incomplete` one younger than a day, one
//!   with files git does not have committed (a read of the index and HEAD in process, no git process), and one the
//!   user pinned (`recording pin`).
//!
//! A removal never follows a link: the root is pinned (`eitri::open_path`), each file goes through
//! `eitri::remove_beneath`, a link inside is unlinked as a link, and a directory only after a link-free open of it.
//! An id names exactly one directory entry under its root, or it is refused.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs::Metadata;
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use forseti::JobTrust;
use forseti::disk::{DiskItem, DiskRules, ItemKind, state_of};
use serde_json::Value;

use crate::runners::disk::{DiskSource, state_word};

const DAY: u64 = 24 * 3600;
const MAX_MANIFEST: u64 = 16 << 20;
const MAX_PINS: u64 = 1 << 20;

const RECORDS_BACKUP: &str = "records-backup";
const STORE_BACKUP: &str = "store-backup";
const RECORDING: &str = "recording";

fn now_secs() -> u64 {
    crate::clock::wall_secs() as u64
}

fn mtime(md: &Metadata) -> u64 {
    md.mtime().max(0) as u64
}

/// The bytes PATH takes on the disk: the blocks of every entry below it, a link counted as a link (eitri's one walk).
fn tree_bytes(b: &saman::Blocking, path: &Path) -> u64 {
    eitri::tree_blocks(b, path, &|| false).map_or(0, |s| s.bytes)
}

/// The register's row for the entry PATH.
fn item(
    b: &saman::Blocking,
    id: String,
    kind: ItemKind,
    owner: &str,
    path: &Path,
    md: &Metadata,
) -> DiskItem {
    DiskItem {
        id,
        kind,
        owner: owner.into(),
        machine: String::new(),
        bytes: tree_bytes(b, path),
        last_used: mtime(md),
        created: mtime(md),
        name: None,
        budget_bytes: None,
        trust: JobTrust::Private,
    }
}

/// The entries of DIR; none for a folder that is not there.
fn entries(dir: &Path) -> villa::Result<Vec<std::fs::DirEntry>> {
    match std::fs::read_dir(dir) {
        Ok(rd) => Ok(rd.collect::<Result<Vec<_>, _>>()?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e.into()),
    }
}

/// NAME as the one entry it names under ROOT: a single plain component, never `..`, a path or empty.
fn child(root: &Path, name: &str) -> villa::Result<PathBuf> {
    let mut c = Path::new(name).components();
    match (c.next(), c.next()) {
        (Some(Component::Normal(n)), None) if n == OsStr::new(name) => Ok(root.join(n)),
        _ => Err(villa::Error::refused(format!(
            "{name:?} is not one name under {}",
            root.display()
        ))),
    }
}

/// Removes the entry NAME of ROOT with everything in it, and answers the bytes freed.  ROOT is pinned; nothing is
/// followed through a link (a link inside goes as a link); an entry that is itself a link is refused.
fn remove_under(b: &saman::Blocking, root: &Path, name: &str) -> villa::Result<u64> {
    let path = child(root, name)?;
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
    let bytes = tree_bytes(b, &path);
    // the folder may sit behind links the user made; what is under it may not
    let real = root.canonicalize()?;
    let pin = eitri::open_path(b, &real, eitri::Kind::Dir)?;
    remove_rel(b, pin.fd.as_fd(), &real.join(name), Path::new(name))?;
    Ok(bytes)
}

fn remove_rel(
    b: &saman::Blocking,
    root: BorrowedFd<'_>,
    abs: &Path,
    rel: &Path,
) -> villa::Result<()> {
    if std::fs::symlink_metadata(abs)?.is_dir() {
        for e in std::fs::read_dir(abs)? {
            let e = e?;
            remove_rel(b, root, &abs.join(e.file_name()), &rel.join(e.file_name()))?;
        }
        // a link-free open of the folder, then the emptied folder goes
        eitri::open_beneath(b, root, rel, eitri::Kind::Dir)?;
        std::fs::remove_dir(abs)?;
    } else {
        eitri::remove_beneath(b, root, rel)?;
    }
    Ok(())
}

// ------------------------------------------------------------------------------------------------- records

/// The `records` source.
pub struct RecordsSource {
    /// `<state>/hub`: the records backups are in `records-backup/`.
    hub: PathBuf,
    /// `<data>/backup`: the nightly copies of `work.db`.
    backup: PathBuf,
}

impl RecordsSource {
    pub fn new(hub: PathBuf, backup: PathBuf) -> RecordsSource {
        RecordsSource { hub, backup }
    }

    fn records_dir(&self) -> PathBuf {
        self.hub.join(RECORDS_BACKUP)
    }

    /// Whether NAME is one of the nightly copies the timer lists (`work-YYYYMMDD.db`).
    fn is_nightly(&self, name: &str) -> bool {
        crate::backup_timer::copies(&self.backup).is_ok_and(|c| {
            c.iter()
                .any(|(p, _)| p.file_name() == Some(OsStr::new(name)))
        })
    }
}

impl DiskSource for RecordsSource {
    fn name(&self) -> &'static str {
        "records"
    }

    fn items(&self, b: &saman::Blocking, _now: u64) -> villa::Result<Vec<DiskItem>> {
        let mut out = Vec::new();
        for e in entries(&self.records_dir())? {
            let (path, name) = (e.path(), e.file_name());
            let (Ok(md), Some(name)) = (std::fs::symlink_metadata(&path), name.to_str()) else {
                continue;
            };
            if md.is_dir() {
                out.push(item(
                    b,
                    format!("{RECORDS_BACKUP}/{name}"),
                    ItemKind::RecordsBackup,
                    "records",
                    &path,
                    &md,
                ));
            }
        }
        let copies = match crate::backup_timer::copies(&self.backup) {
            Ok(c) => c,
            Err(e) if e.kind() == villa::Kind::NotFound => Vec::new(),
            Err(e) => return Err(e),
        };
        for (path, _) in copies {
            let (Ok(md), Some(name)) = (
                std::fs::symlink_metadata(&path),
                path.file_name().and_then(OsStr::to_str),
            ) else {
                continue;
            };
            if md.is_file() {
                out.push(item(
                    b,
                    format!("{STORE_BACKUP}/{name}"),
                    ItemKind::StoreBackup,
                    "records",
                    &path,
                    &md,
                ));
            }
        }
        Ok(out)
    }

    fn live(&self, _b: &saman::Blocking, id: &str) -> bool {
        match id.split_once('/') {
            Some((STORE_BACKUP, name)) => {
                // an excise holds every copy; otherwise the newest two nightlies are always kept
                crate::backup_timer::is_excising()
                    || crate::backup_timer::copies(&self.backup).map_or(true, |c| {
                        c.iter()
                            .take(2)
                            .any(|(p, _)| p.file_name() == Some(OsStr::new(name)))
                    })
            }
            Some((RECORDS_BACKUP, name)) => {
                // a backup made in the last day (and one that cannot be read: kept)
                child(&self.records_dir(), name)
                    .and_then(|p| std::fs::symlink_metadata(p).map_err(Into::into))
                    .map_or(true, |md| now_secs().saturating_sub(mtime(&md)) < DAY)
            }
            _ => true,
        }
    }

    fn remove(&self, b: &saman::Blocking, id: &str) -> villa::Result<u64> {
        let (root, name) = match id.split_once('/') {
            Some((RECORDS_BACKUP, name)) => (self.records_dir(), name),
            Some((STORE_BACKUP, name)) if self.is_nightly(name) => (self.backup.clone(), name),
            _ => {
                return Err(villa::Error::refused(format!(
                    "{id}: not a backup the records source keeps"
                )));
            }
        };
        if self.live(b, id) {
            return Err(villa::Error::refused(format!(
                "{id}: the records source keeps it"
            )));
        }
        remove_under(b, &root, name)
    }
}

// ----------------------------------------------------------------------------------------------- recordings

/// A folder or none, asked each time (a setting changes at once).
pub type Probe = Box<dyn Fn() -> Option<PathBuf> + Send + Sync>;

/// One recording as `recording list` shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listing {
    pub name: String,
    pub status: String,
    pub provenance: String,
    pub started: String,
    pub bytes: u64,
    /// `active` (kept: being written, young and incomplete, or uncommitted), `pinned`, `evictable` or `idle`.
    pub state: &'static str,
}

/// The `recordings` source.
pub struct RecordingsSource {
    root: Probe,
    /// The recording this hub is writing now, if any.
    writing: Probe,
    /// The user's pins: one directory name a line.
    pins: PathBuf,
    /// The graph, when the recordings are to become run records (`runs`).
    runs: Option<norn::store::CoordDb>,
}

impl RecordingsSource {
    pub fn new(root: Probe, writing: Probe, pins: PathBuf) -> RecordingsSource {
        RecordingsSource {
            root,
            writing,
            pins,
            runs: None,
        }
    }

    /// Each finished recording this source lists becomes a run record in DB, and a recording it removes marks its
    /// run's replay gone.
    pub fn with_runs(mut self, db: norn::store::CoordDb) -> RecordingsSource {
        self.runs = Some(db);
        self
    }

    /// Write the run of every complete recording in RECS that has none yet, on a task of its own (a recording that
    /// has its run changes nothing).  A manifest of another format is skipped and logged.
    fn record_runs(&self, recs: &[(String, PathBuf, Metadata, Value)]) {
        let Some(db) = self.runs.clone() else {
            return;
        };
        let mut runs = Vec::new();
        for (name, path, _, doc) in recs {
            match super::runs::from_manifest(path, doc) {
                Ok(Some(r)) => runs.push(r),
                Ok(None) => {}
                Err(e) => tracing::warn!("recording {name} makes no run record: {e}"),
            }
        }
        if runs.is_empty() {
            return;
        }
        crate::clock::spawn("records:recording-runs", async move {
            for r in runs {
                if let Err(e) = super::runs::record_run(&db, &r).await {
                    tracing::warn!("recording {} has no run record: {e}", r.key);
                }
            }
        });
    }

    fn pinned(&self, b: &saman::Blocking) -> BTreeSet<String> {
        read_pins(b, &self.pins)
    }

    /// Every directory with a manifest under the root, by name.
    fn recordings(
        &self,
        b2: &saman::Blocking,
    ) -> villa::Result<Vec<(String, PathBuf, Metadata, Value)>> {
        let Some(root) = (self.root)() else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        for e in entries(&root)? {
            let path = e.path();
            let (Ok(md), Some(name)) = (
                std::fs::symlink_metadata(&path),
                e.file_name().to_str().map(str::to_owned),
            ) else {
                continue;
            };
            let manifest = path.join("manifest.json");
            if !md.is_dir() || !std::fs::symlink_metadata(&manifest).is_ok_and(|m| m.is_file()) {
                continue;
            }
            let doc = eitri::read_string(b2, &manifest, MAX_MANIFEST)
                .ok()
                .and_then(|t| serde_json::from_str(&t).ok())
                .unwrap_or(Value::Null);
            out.push((name, path, md, doc));
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(out)
    }

    /// Why a recording is kept apart from a pin: `active` for these.
    fn kept(&self, b: &saman::Blocking, path: &Path, md: &Metadata, doc: &Value) -> bool {
        if (self.writing)().is_some_and(|w| same(&w, path)) {
            return true;
        }
        if doc.get("status").and_then(Value::as_str) == Some("incomplete")
            && now_secs().saturating_sub(mtime(md)) < DAY
        {
            return true;
        }
        uncommitted(b, path)
    }

    /// The recordings with their state, for `recording list`.
    pub fn list(&self, b: &saman::Blocking, now: u64) -> villa::Result<Vec<Listing>> {
        let pins = self.pinned(b);
        let rules = DiskRules::standard();
        let text = |doc: &Value, k: &str| {
            doc.get(k)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let mut out = Vec::new();
        for (name, path, md, doc) in self.recordings(b)? {
            let row = item(
                b,
                format!("{RECORDING}/{name}"),
                ItemKind::Recording,
                "recordings",
                &path,
                &md,
            );
            let state = if pins.contains(&name) {
                "pinned"
            } else if self.kept(b, &path, &md, &doc) {
                "active"
            } else {
                state_word(state_of(
                    &row,
                    now,
                    &BTreeSet::new(),
                    &BTreeSet::new(),
                    &rules,
                ))
            };
            out.push(Listing {
                status: text(&doc, "status"),
                provenance: text(&doc, "provenance"),
                started: text(&doc, "started"),
                bytes: row.bytes,
                state,
                name,
            });
        }
        Ok(out)
    }
}

impl DiskSource for RecordingsSource {
    fn name(&self) -> &'static str {
        "recordings"
    }

    fn items(&self, b: &saman::Blocking, _now: u64) -> villa::Result<Vec<DiskItem>> {
        let recs = self.recordings(b)?;
        self.record_runs(&recs);
        Ok(recs
            .into_iter()
            .map(|(name, path, md, _)| {
                item(
                    b,
                    format!("{RECORDING}/{name}"),
                    ItemKind::Recording,
                    "recordings",
                    &path,
                    &md,
                )
            })
            .collect())
    }

    fn live(&self, b: &saman::Blocking, id: &str) -> bool {
        let (Some((RECORDING, name)), Some(root)) = (id.split_once('/'), (self.root)()) else {
            return true;
        };
        if self.pinned(b).contains(name) {
            return true;
        }
        let Ok(path) = child(&root, name) else {
            return true;
        };
        let md = match std::fs::symlink_metadata(&path) {
            Ok(md) => md,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return false,
            Err(_) => return true,
        };
        let doc = eitri::read_string(b, &path.join("manifest.json"), MAX_MANIFEST)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or(Value::Null);
        self.kept(b, &path, &md, &doc)
    }

    fn remove(&self, b: &saman::Blocking, id: &str) -> villa::Result<u64> {
        let (Some((RECORDING, name)), Some(root)) = (id.split_once('/'), (self.root)()) else {
            return Err(villa::Error::refused(format!(
                "{id}: not a recording the recordings source keeps"
            )));
        };
        if self.live(b, id) {
            return Err(villa::Error::refused(format!(
                "{id}: the recordings source keeps it"
            )));
        }
        let freed = remove_under(b, &root, name)?;
        if let Some(db) = self.runs.clone() {
            let key = name.to_owned();
            crate::clock::spawn("records:recording-gone", async move {
                if let Err(e) = super::runs::mark_gone(&db, &key).await {
                    tracing::warn!("recording {key}: its run's replay is not marked gone: {e}");
                }
            });
        }
        Ok(freed)
    }
}

/// Whether A and B are one folder.
fn same(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// Whether DIR holds anything git does not have committed: an untracked, changed or only staged file, a manifest HEAD
/// does not hold (a git-ignored recording), or no repository above it at all.  Read in process (gix), never by git.
fn uncommitted(b2: &saman::Blocking, dir: &Path) -> bool {
    let Ok(real) = dir.canonicalize() else {
        return true;
    };
    let Some(repo) = real.ancestors().skip(1).find(|a| a.join(".git").exists()) else {
        return true;
    };
    let Ok(rel) = real.strip_prefix(repo) else {
        return true;
    };
    let prefix = format!("{}/", rel.to_string_lossy());
    let door = hrafn::door(hrafn::DoorKind::Gix);
    let Some(head) = door.head(b2, repo).ok().and_then(|h| h.id) else {
        return true;
    };
    let Ok(tree) = door.ls_tree(b2, repo, &head) else {
        return true;
    };
    // what HEAD holds under DIR, against what is on the disk now (hashed, so a racy stat decides nothing)
    let committed: BTreeMap<&str, &str> = tree
        .iter()
        .filter(|e| e.path.starts_with(&prefix))
        .map(|e| (e.path.as_str(), e.blob.as_str()))
        .collect();
    let mut paths = Vec::new();
    if !files_under(&real, &prefix, &mut paths)
        || !committed.contains_key(format!("{prefix}manifest.json").as_str())
    {
        return true;
    }
    let Ok(blobs) = door.blobs(b2, repo, &paths) else {
        return true;
    };
    paths
        .iter()
        .zip(&blobs)
        .any(|(p, b)| committed.get(p.as_str()) != Some(&b.id.as_str()))
}

/// The repository paths (PREFIX, then the name) of every file below DIR, links not followed; false when something
/// there is not a plain file or folder (a link, a socket).
fn files_under(dir: &Path, prefix: &str, out: &mut Vec<String>) -> bool {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return false;
    };
    for e in rd.flatten() {
        let (Ok(md), Some(name)) = (e.metadata(), e.file_name().to_str().map(str::to_owned)) else {
            return false;
        };
        let at = format!("{prefix}{name}");
        if md.is_dir() {
            if !files_under(&e.path(), &format!("{at}/"), out) {
                return false;
            }
        } else if md.is_file() {
            out.push(at);
        } else {
            return false;
        }
    }
    true
}

fn read_pins(b: &saman::Blocking, file: &Path) -> BTreeSet<String> {
    eitri::read_string(b, file, MAX_PINS)
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The user pins the recording NAME (ON) or lets it go: a recording with a pin is never removed.
pub fn set_pin(b: &saman::Blocking, pins: &Path, name: &str, on: bool) -> villa::Result<()> {
    child(Path::new("/"), name)?;
    let mut set = read_pins(b, pins);
    if on {
        set.insert(name.to_owned());
    } else {
        set.remove(name);
    }
    if let Some(parent) = pins.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let text: String = set.iter().map(|n| format!("{n}\n")).collect();
    eitri::replace_file(b, pins, text.as_bytes())?;
    Ok(())
}

/// The hub's two sources join its disk register (`R/server.rs`, one line): the records and the recordings.
pub fn add_sources(f: &dyn crate::host::Host, data: &Path) {
    let Some(dirs) = f.dirs().get() else {
        return;
    };
    let Ok(queue) = f.exec_queue() else {
        return;
    };
    queue.add_disk_source(Arc::new(RecordsSource::new(
        dirs.hub.clone(),
        data.join("backup"),
    )));
    let settings = f.settings().clone();
    queue.on_check_ended(Box::new(super::runs::on_check_ended(f.writer().db.clone())));
    queue.add_disk_source(Arc::new(
        RecordingsSource::new(
            Box::new(move || match settings.effective("recordings.root", None) {
                Some((Value::String(p), _)) if Path::new(&p).is_absolute() => {
                    Some(PathBuf::from(p))
                }
                _ => None,
            }),
            Box::new(|| {
                spegill::status()
                    .filter(|s| s.mode == runstav::methods::hub::RecordingMode::Record)
                    .map(|s| PathBuf::from(s.dir))
            }),
            dirs.hub.join("recording-pins"),
        )
        .with_runs(f.writer().db.clone()),
    ));
}
