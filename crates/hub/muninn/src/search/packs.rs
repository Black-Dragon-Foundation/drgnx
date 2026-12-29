//! Vector packs in the hub (Hrafn redesign §9; the file format is `hrafn::vector_pack`): the vectors of a repo's keys
//! written to a file ([`export`]), and a file's vectors merged into the machine's caches ([`import`]).
//!
//! - **Export** takes the keys a tree (or every tree) of one repo store references and the vectors the caches have for
//!   them, from the fingerprint that covers most of them. It writes keys and vectors only.
//! - **Import** runs in the hub, the only writer of the caches. It refuses a fingerprint no model source of this machine
//!   can make query vectors for (unless `keep_all`), and keeps **only the keys a repo store here references** (proof of
//!   possession, after Cursor §15 [P1]): the open projects' stores report what they hold, and every other store file under
//!   `<state>/code/` is opened for the purpose (MP-21), so a closed repo still counts. A pack therefore cannot add vectors
//!   for code the importer does not have. With `keep_all` the whole pack is kept, for a repo opened later.

use super::caches::Caches;
use hrafn::vector_pack::{PACK_FORMAT, PackHeader, PackReader, read_pack, write_pack_with_history};
use hrafn::{CodeStore, ExportScope, KeyKind, QuantRow, StoreError};
use hrafn_embed::fingerprint::{Fingerprint, FingerprintRecord, Identity};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// What the answer to an export says, and the CLI prints before the path (spec §3: a vector pack is source-equivalent).
pub const WARNING: &str = "Vectors leak content: inversion attacks recover most short inputs (Vec2Text 92% exact on 32-token inputs; defences unreliable). A vector pack is treated as source-equivalent: this file can recreate the code's text. Share it only where you would share the code.";

/// Keys a batch of an import reads from the pack and writes to the cache at once.
const BATCH: usize = 1000;

#[derive(Debug)]
pub enum PackError {
    /// The request cannot be served (and the sentence says why): the user's to read.
    Refused(String),
    Store(StoreError),
}

impl std::fmt::Display for PackError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PackError::Refused(m) => f.write_str(m),
            PackError::Store(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for PackError {}

impl From<StoreError> for PackError {
    fn from(e: StoreError) -> Self {
        PackError::Store(e)
    }
}

fn refused(m: impl Into<String>) -> PackError {
    PackError::Refused(m.into())
}

/// A blocking call's result, a task that did not end being an error.
fn joined<T>(r: villa::Result<T>) -> Result<T, PackError> {
    r.map_err(|e| refused(format!("a pack task ended: {e}")))
}

/// What an export wrote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Exported {
    pub path: PathBuf,
    /// The file's sha256, hex.
    pub sha256: String,
    /// The vectors in it (chunks and paths).
    pub keys: u64,
    /// The fingerprint they are of (64 hex characters) and its model.
    pub fingerprint: String,
    pub label: String,
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

/// The vectors of STORE's keys under SCOPE written to OUT, of the fingerprint among the caches on disk that has the most
/// of them. CREATED_AT (seconds) goes in the header, with REPO's URL and commit when known.
pub async fn export(
    caches: &Caches,
    store: &CodeStore,
    scope: ExportScope,
    out: &Path,
    created_at: i64,
    repo: (Option<String>, Option<String>),
) -> Result<Exported, PackError> {
    export_with(caches, store, scope, out, created_at, repo, None).await
}

/// A pack under a temporary name that a question made: the name is that question's alone. Each one who can still write the
/// file holds this, and the file goes when the last holder lets go, unless it took its last name ([`Pending::kept`]).
pub(crate) struct Pending {
    path: PathBuf,
    done: AtomicBool,
}

impl Pending {
    /// The pack that is written at PATH.
    pub(crate) fn at(path: PathBuf) -> Arc<Pending> {
        Arc::new(Pending {
            path,
            done: AtomicBool::new(false),
        })
    }

    /// A pack on its way to TARGET: beside it, under a name that no other question has.
    pub(crate) fn beside(target: &Path) -> Arc<Pending> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let mut name = target.file_name().unwrap_or_default().to_os_string();
        name.push(format!(".pending-{}-{n}.vpack", std::process::id()));
        Pending::at(target.with_file_name(name))
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// The pack is not this one's to remove any more: it has its last name, or it is gone.
    pub(crate) fn kept(&self) {
        self.done.store(true, Ordering::Release);
    }

    /// The file is not there after this.
    pub(crate) fn gone(b: &saman::Blocking, at: &Path) -> std::io::Result<()> {
        match eitri::fs::remove_file(b, at) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }
}

fn warn_stays(b: &saman::Blocking, at: &Path) {
    if let Err(e) = Pending::gone(b, at) {
        tracing::warn!("search: the pack {} stays: {e}", at.display());
    }
}

impl Drop for Pending {
    /// Nobody is left who could give the pack out, so it goes.
    fn drop(&mut self) {
        if !self.done.load(Ordering::Acquire) {
            let at = std::mem::take(&mut self.path);
            crate::clock::spawn("search:pack-goes", async move {
                if let Err(e) = crate::clock::blocking(move |b| warn_stays(b, &at)).await {
                    tracing::warn!("search: a pack was not removed: {e}");
                }
            });
        }
    }
}

/// WRITE on a blocking thread, which holds HELD until WRITE has ended, also when the caller is gone by then: a removal
/// that came first would leave behind what WRITE wrote after it. When the thread is the last holder, it removes the pack
/// itself. THEN runs after that.
pub(crate) async fn held_write<T: Send + 'static>(
    held: Option<Arc<Pending>>,
    write: impl FnOnce(&saman::Blocking) -> T + Send + 'static,
    then: impl FnOnce() + Send + 'static,
) -> villa::Result<T> {
    crate::clock::blocking(move |b| {
        let written = write(b);
        if let Some(last) = held.and_then(Arc::into_inner)
            && !last.done.load(Ordering::Acquire)
        {
            warn_stays(b, &last.path);
            last.kept();
        }
        then();
        written
    })
    .await
}

/// [`export`], with the history's vectors and rows too when HISTORY is given (`--history`, off by default: a commit
/// message can name people and machines).
pub async fn export_with(
    caches: &Caches,
    store: &CodeStore,
    scope: ExportScope,
    out: &Path,
    created_at: i64,
    repo: (Option<String>, Option<String>),
    history: Option<&super::history::History>,
) -> Result<Exported, PackError> {
    export_held(caches, store, scope, (out, None), created_at, repo, history).await
}

/// [`export_with`] for a question: the thread that writes OUT holds HELD ([`held_write`]).
pub(crate) async fn export_held(
    caches: &Caches,
    store: &CodeStore,
    scope: ExportScope,
    (out, held): (&Path, Option<Arc<Pending>>),
    created_at: i64,
    repo: (Option<String>, Option<String>),
    history: Option<&super::history::History>,
) -> Result<Exported, PackError> {
    let mut keys = hrafn::export_keys(store, scope).await?;
    let history_rows = match history {
        Some(h) => h
            .pack_rows()
            .await
            .map_err(|e| refused(format!("the history: {e}")))?,
        None => Vec::new(),
    };
    let mut seen: std::collections::HashSet<(KeyKind, [u8; 32])> = keys.iter().copied().collect();
    for (_, kind, key) in &history_rows {
        if seen.insert((*kind, *key)) {
            keys.push((*kind, *key));
        }
    }
    let mut best: Option<(Identity, Vec<(KeyKind, QuantRow)>)> = None;
    for id in joined(caches.stored_async().await)? {
        let cache = caches.get(&id).await?;
        let mut rows = Vec::new();
        for kind in [KeyKind::Chunk, KeyKind::Path] {
            let ks: Vec<[u8; 32]> = keys
                .iter()
                .filter(|(k, _)| *k == kind)
                .map(|(_, k)| *k)
                .collect();
            rows.extend(cache.get(kind, &ks).await?.into_iter().map(|r| (kind, r)));
        }
        if best.as_ref().is_none_or(|(_, b)| rows.len() > b.len()) {
            best = Some((id, rows));
        }
    }
    let Some((id, rows)) = best.filter(|(_, r)| !r.is_empty()) else {
        return Err(refused(
            "no vectors to export for this tree yet: let the index finish embedding, then try again",
        ));
    };
    let header = PackHeader {
        format: PACK_FORMAT,
        record: id.record.to_json(),
        created_at,
        tool_version: env!("CARGO_PKG_VERSION").to_string(),
        repo_url: repo.0,
        commit: repo.1,
    };
    let n = rows.len() as u64;
    // a history row only for a vector the pack carries
    let carried: std::collections::HashSet<(KeyKind, [u8; 32])> =
        rows.iter().map(|(k, r)| (*k, r.key)).collect();
    let history_rows: Vec<(String, KeyKind, [u8; 32])> = history_rows
        .into_iter()
        .filter(|(_, k, key)| carried.contains(&(*k, *key)))
        .collect();
    let path = out.to_path_buf();
    let write = move |b: &saman::Blocking| {
        write_pack_with_history(b, &path, &header, rows.into_iter(), &history_rows)
    };
    let sha = joined(held_write(held, write, || {}).await)??;
    Ok(Exported {
        path: out.to_path_buf(),
        sha256: hex(&sha),
        keys: n,
        fingerprint: id.fp.hex(),
        label: id.label,
    })
}

/// What an import did, in keys of the pack: chunk and path vectors count alike.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Imported {
    pub fingerprint: String,
    pub label: String,
    pub keys_in_pack: u64,
    /// Written to the cache now.
    pub kept: u64,
    /// No repo store here references them (and `keep_all` was not given).
    pub skipped_unreferenced: u64,
    /// Referenced, and the cache had them.
    pub already_had: u64,
    /// History rows of the pack whose commit this machine has: their vectors were kept.
    pub history_kept: u64,
    /// History rows whose commit no repo here has: dropped, with their vectors.
    pub history_dropped: u64,
}

impl Imported {
    /// One line for the CLI.
    pub fn summary(&self) -> String {
        summary(
            self.keys_in_pack,
            self.kept,
            self.already_had,
            self.skipped_unreferenced,
        )
    }
}

/// An import's one line: N keys in the pack, KEPT written now, ALREADY here, SKIPPED referenced by no repo.
pub fn summary(n: u64, kept: u64, already: u64, skipped: u64) -> String {
    if n == 0 {
        "the pack holds no keys".to_string()
    } else if kept == 0 && already == 0 {
        format!("0 of {n} keys kept: no repo here references them")
    } else {
        format!(
            "{kept} of {n} keys kept ({already} already here, {skipped} referenced by no repo here)"
        )
    }
}

/// An open repo store of the hub and its checkout.
pub struct HeldStore<'a> {
    pub store: &'a CodeStore,
    pub root: &'a Path,
}

/// Whether a vector row of the pack is the size RECORD's dims say: the sign bits, then one int8 per dimension.
fn row_fits(r: &QuantRow, dims: usize) -> bool {
    r.bits == 8 && r.vec.len() == dims.div_ceil(8) + dims && r.scale.is_finite()
}

/// FILE's vectors merged into the caches, only for the keys a repo store here references unless KEEP_ALL. OPEN are the
/// hub's open stores (with their checkouts); the other stores under `<state>/code/` are opened here. KNOWN are the
/// fingerprints this machine's sources and engines can make query vectors for; a pack of another one is refused unless
/// KEEP_ALL. NOW_MS stamps the holders' refresh.
pub async fn import(
    caches: &Arc<Caches>,
    file: &Path,
    open: &[HeldStore<'_>],
    known: &[Fingerprint],
    keep_all: bool,
    now_ms: i64,
) -> Result<Imported, PackError> {
    import_with(caches, file, open, &[], known, keep_all, now_ms).await
}

/// [`import`], with the pack's history rows matched against HISTORIES (this machine's, MP-30): a row whose commit one
/// of them has is kept, and its history holds the vector; a row of a commit none has is dropped, and a vector only such
/// rows use stays out, even with KEEP_ALL.
pub async fn import_with(
    caches: &Arc<Caches>,
    file: &Path,
    open: &[HeldStore<'_>],
    histories: &[&super::history::History],
    known: &[Fingerprint],
    keep_all: bool,
    now_ms: i64,
) -> Result<Imported, PackError> {
    let f = file.to_path_buf();
    let (header, reader) = joined(crate::clock::blocking(move |b| read_pack(b, &f)).await)??;
    let reader: Arc<PackReader> = Arc::new(reader);
    let record = FingerprintRecord::from_json(&header.record)
        .map_err(|e| refused(format!("the pack's fingerprint record: {e}")))?;
    let label = record.model_id.clone();
    let id = Identity::new(record, label);
    if !keep_all && !known.contains(&id.fp) {
        return Err(refused(format!(
            "no source or engine of this machine makes query vectors for fingerprint {} ({}): its vectors would never \
             be searched; import with --keep-all to keep them anyway",
            id.fp.hex16(),
            id.label
        )));
    }
    let dims = id.record.dims as usize;
    let by_kind = {
        let r = reader.clone();
        joined(
            crate::clock::blocking(move |_b| -> Result<_, StoreError> {
                Ok([
                    (KeyKind::Chunk, r.keys(KeyKind::Chunk)?),
                    (KeyKind::Path, r.keys(KeyKind::Path)?),
                ])
            })
            .await,
        )??
    };
    let keys_in_pack = by_kind.iter().map(|(_, k)| k.len() as u64).sum();
    let cache = caches.get(&id).await?;
    let history_err = |e: villa::Error| refused(format!("the history: {e}"));
    if !keep_all {
        hold_all(caches, &cache, open, now_ms).await?;
        for h in histories {
            h.hold(&cache, now_ms).await.map_err(history_err)?;
        }
    }
    let rows_of_history = {
        let r = reader.clone();
        joined(crate::clock::blocking(move |_b| r.history_rows()).await)??
    };
    let (mut history_kept, mut history_dropped) = (0u64, 0u64);
    let mut keep_keys: std::collections::HashSet<(KeyKind, [u8; 32])> = Default::default();
    let mut drop_keys: std::collections::HashSet<(KeyKind, [u8; 32])> = Default::default();
    let mut known_sha: std::collections::HashMap<String, bool> = Default::default();
    for (sha, kind, key) in &rows_of_history {
        let have = match known_sha.get(sha) {
            Some(h) => *h,
            None => {
                let mut h = false;
                for hist in histories {
                    h |= hist.has_commit(sha).await.map_err(history_err)?;
                }
                known_sha.insert(sha.clone(), h);
                h
            }
        };
        if have {
            history_kept += 1;
            keep_keys.insert((*kind, *key));
        } else {
            history_dropped += 1;
            drop_keys.insert((*kind, *key));
        }
    }
    drop_keys.retain(|k| !keep_keys.contains(k));
    let (mut kept, mut already_had) = (0u64, 0u64);
    for (kind, keys) in &by_kind {
        for batch in keys.chunks(BATCH) {
            let batch: Vec<[u8; 32]> = batch
                .iter()
                .filter(|k| !drop_keys.contains(&(*kind, **k)))
                .copied()
                .collect();
            let batch = batch.as_slice();
            if batch.is_empty() {
                continue;
            }
            let wanted = if keep_all {
                vec![true; batch.len()]
            } else {
                cache.referenced(*kind, batch).await?
            };
            let have = cache.has(*kind, batch).await?;
            let mut put = Vec::new();
            for ((k, wanted), have) in batch.iter().zip(wanted).zip(have) {
                match (wanted, have) {
                    (true, true) => already_had += 1,
                    (true, false) => put.push(*k),
                    (false, _) => {}
                }
            }
            if put.is_empty() {
                continue;
            }
            let (r, kind2) = (reader.clone(), *kind);
            let rows = joined(crate::clock::blocking(move |_b| r.rows(kind2, &put)).await)??;
            if let Some(bad) = rows.iter().find(|r| !row_fits(r, dims)) {
                return Err(refused(format!(
                    "the pack's vector for key {} is not {dims} dimensions of int8: not written",
                    hex(&bad.key[..4])
                )));
            }
            cache.put_quantized(*kind, &rows).await?;
            kept += rows.len() as u64;
        }
    }
    Ok(Imported {
        fingerprint: id.fp.hex(),
        label: id.label,
        keys_in_pack,
        kept,
        skipped_unreferenced: keys_in_pack - kept - already_had,
        already_had,
        history_kept,
        history_dropped,
    })
}

/// Every repo store on this machine reports its live key set to CACHE: the open ones under their checkouts, the others
/// (files under `<state>/code/`) opened for it and closed again, held with no checkout (as the first open of a cache
/// registers them: never released as gone).
async fn hold_all(
    caches: &Arc<Caches>,
    cache: &hrafn::VectorCache,
    open: &[HeldStore<'_>],
    now_ms: i64,
) -> Result<(), PackError> {
    for h in open {
        hrafn::hold(h.store, cache, h.root, now_ms).await?;
    }
    let open_ids: Vec<String> = open.iter().map(|h| h.store.holder_id()).collect();
    for id in joined(caches.stores_async().await)? {
        if open_ids.contains(&id) {
            continue;
        }
        // opened only to report its keys: nothing here chunks, so no parsers. It opens through the caches' registry:
        // a store that is open already is that one handle, never a second thread on its file
        let opener = caches.clone();
        let store = joined(
            crate::clock::blocking(move |b| {
                opener.open_store(b, &id, Arc::new(hrafn::chunk::Parsers::text_only()))
            })
            .await,
        )??;
        let held = hrafn::hold(&store, cache, Path::new(""), now_ms).await;
        end_if_sole(store).await?;
        held?;
    }
    Ok(())
}

/// Ends the store that its caller opened (the sweep, a closed root's change); one another holds (a project opened
/// meanwhile) stays open. True when it ended it.
pub(super) async fn end_if_sole(store: Arc<CodeStore>) -> Result<bool, PackError> {
    match Arc::try_unwrap(store) {
        Ok(only) => {
            joined(crate::clock::blocking(move |_b| only.shutdown()).await)?;
            Ok(true)
        }
        Err(_) => Ok(false),
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: pure (files in a temp dir).
    use super::*;

    /// Project ID's store of CACHES (text parsers), opened on a blocking thread.
    async fn opened(caches: &Arc<Caches>, id: &str) -> Arc<CodeStore> {
        let (c, id) = (caches.clone(), id.to_owned());
        let parsers = Arc::new(hrafn::chunk::Parsers::text_only());
        crate::clock::blocking(move |b| c.open_store(b, &id, parsers))
            .await
            .unwrap()
            .unwrap()
    }

    /// A store the registry holds open, and the caller's `open` list does not name, is reported through that one open
    /// handle. No second opener runs on its file: that would delete the `building` segment of a merge in flight.
    #[test]
    fn the_sweep_reuses_the_open_store_and_opens_no_second() {
        saman::block_on_current(async {
            let dir = tempfile::tempdir().unwrap();
            let caches = Caches::new(dir.path());
            let store = opened(&caches, "proj").await;
            let path = CodeStore::path_of(dir.path(), "proj");
            let building = |c: &urdr::Connection| -> i64 {
                c.query_row(
                    "select count(*) from ngram_seg where state = 'building'",
                    [],
                    |r| r.get(0),
                )
                .unwrap()
            };
            // a merge in flight: its `building` segment is in the file
            let c = urdr::open_fixture(&path).unwrap();
            c.execute("insert into ngram_seg(state) values ('building')", [])
                .unwrap();
            assert_eq!(building(&c), 1);
            let at = dir.path().to_owned();
            let cache = crate::clock::blocking(move |b| {
                hrafn::VectorCache::open_writer(
                    b,
                    &at,
                    &"a".repeat(64),
                    r#"{"model_id":"test-model","dims":4}"#,
                )
            })
            .await
            .unwrap()
            .unwrap();
            hold_all(&caches, &cache, &[], 1).await.unwrap();
            assert_eq!(building(&c), 1, "the sweep did not open the file again");
            assert!(!store.is_closed(), "the open store is still the open one");
        });
    }

    /// The sweep ends a store only when it is the store's sole holder.
    #[test]
    fn the_sweep_ends_only_a_store_it_alone_holds() {
        saman::block_on_current(async {
            let dir = tempfile::tempdir().unwrap();
            let caches = Caches::new(dir.path());
            let kept = opened(&caches, "kept").await;
            assert!(
                !end_if_sole(opened(&caches, "kept").await).await.unwrap(),
                "another holds it"
            );
            assert!(!kept.is_closed(), "a store another holds stays open");
            assert!(
                end_if_sole(opened(&caches, "lone").await).await.unwrap(),
                "no other holder"
            );
        });
    }
}
