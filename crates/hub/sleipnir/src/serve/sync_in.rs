//! An admitted attempt's inputs (serve frame loop design, item 2): the store's and the mirror's reads and writes of
//! `sync-have`, the blobs, the bundle and the origin fetch run on the `serve-sync` class; the owner keeps what the hub
//! said and answers with what the runner lacks.

use super::calls::{self, AttemptKey};
use super::work::Ctx;
use super::{Next, Serve, SyncIn, entry, note, origin_cred};
use crate::proto::{Frame, JobRef, ManifestEntry, Sha256};
use crate::sync::blobs::Store;
use crate::sync::bundle::{BundleRef, Receiver};
use crate::sync::capture::Entry;
use crate::sync::mirror::{self, Mirror};
use forseti::classify::infra;
use std::io::Write;
use std::path::Path;

/// What one bundle chunk left: the receiver to keep, and whether the bundle is done (its fetch's end) or failed.
struct Chunk {
    rx: Option<(Sha256, Receiver)>,
    end: Option<Result<(), String>>,
}

/// What the attempt with inputs S still lacks, read in ROOT: the overlay's blobs the store hasn't, whether the mirror
/// lacks the commit, and the commits the mirror's refs hold.
fn need(
    b: &saman::Blocking,
    root: &Path,
    s: &SyncIn,
) -> crate::sync::Result<(Vec<Sha256>, bool, Vec<String>)> {
    let m = Mirror::ensure(b, root, &s.repo)?;
    let store = Store::open(b, root)?;
    let shas: Vec<[u8; 32]> = s
        .manifest
        .iter()
        .filter_map(|e| match e {
            Entry::File { sha256, .. } => Some(*sha256),
            Entry::Deleted { .. } => None,
        })
        .collect();
    let blobs = store.missing(b, &shas).into_iter().map(Sha256).collect();
    Ok((blobs, !m.has_commit(b, &s.commit)?, m.ref_tips(b)?))
}

/// One chunk of blob SHA at OFFSET of TOTAL bytes (0: the bytes are the whole blob), kept in ROOT's store: only whole
/// and when its bytes hash to its name; a chunk that doesn't fit is dropped.
fn put_blob(
    b: &saman::Blocking,
    root: &Path,
    sha: &Sha256,
    offset: u64,
    total: u64,
    bytes: &[u8],
) -> crate::sync::Result<()> {
    let store = Store::open(b, root)?;
    if total == 0 || (offset == 0 && bytes.len() as u64 == total) {
        return store.put(b, &sha.0, bytes);
    }
    let part = root
        .join("blobs")
        .join(format!(".{}.part", crate::sync::hex(&sha.0)));
    if offset == 0 {
        eitri::replace_file(b, std::path::Path::new(&part), b"")?;
    }
    let mut f = eitri::open_append(b, std::path::Path::new(&part), None)?;
    let end = offset + bytes.len() as u64;
    if f.metadata()?.len() != offset || end > total {
        note("partial blob", eitri::fs::remove_file(b, &part));
        return Err(crate::sync::refused(
            part.as_os_str().as_encoded_bytes(),
            "a blob's chunk out of order",
        ));
    }
    f.write_all(bytes)?;
    if end == total {
        let whole = eitri::fs::read(b, &part);
        note("partial blob", eitri::fs::remove_file(b, &part));
        store.put(b, &sha.0, &whole?)?;
    }
    Ok(())
}

/// A chunk of bundle SHA of REPO at OFFSET of TOTAL into RX (the receiver kept so far; another bundle's starts again):
/// appended to the partial file, which a dropped link leaves to resume from; the whole bundle is checked and fetched
/// into the mirror.
fn bundle_chunk(
    b: &saman::Blocking,
    (root, repo, limit): (&Path, &str, std::time::Duration),
    rx: Option<(Sha256, Receiver)>,
    (offset, total, sha): (u64, u64, Sha256),
    bytes: &[u8],
) -> Chunk {
    let failed = |e: &dyn std::fmt::Display| Chunk {
        rx: None,
        end: Some(Err(format!("the bundle: {e}"))),
    };
    let mut rx = match rx {
        Some((s, rx)) if s == sha => rx,
        _ => {
            let want = BundleRef {
                sha256: sha.0,
                size: total,
            };
            match Receiver::open(b, root, repo, want) {
                Ok(rx) => rx.wait_at_most(limit),
                Err(e) => return failed(&e),
            }
        }
    };
    let held = rx.offset();
    if offset > held {
        // a gap: this chunk is dropped; the hub sends the bundle again from its start, and what is held is skipped
        annall::eline!("sleipnir serve: a bundle chunk at {offset}, past the {held} bytes held");
        return Chunk {
            rx: Some((sha, rx)),
            end: None,
        };
    }
    let skip = (held - offset) as usize;
    if skip < bytes.len()
        && let Err(e) = rx.append(&bytes[skip..])
    {
        return failed(&e);
    }
    if rx.offset() < total {
        return Chunk {
            rx: Some((sha, rx)),
            end: None,
        };
    }
    match rx.finish(b) {
        Ok(()) => Chunk {
            rx: None,
            end: Some(Ok(())),
        },
        Err(e) => failed(&e),
    }
}

impl<W: Write + 'static> Serve<W> {
    /// The admitted attempt R that hasn't started yet, by its folder's key, nonce and hub included.
    pub(super) fn syncing(&self, r: &JobRef) -> Option<AttemptKey> {
        let key = (r.job.clone(), r.attempt);
        self.live
            .get(&key)
            .filter(|l| l.meta.r == *r && l.meta.started().is_none() && !l.ended())
            .map(|_| key)
    }

    /// The hub's `sync-have` for attempt R: the repository whose mirror is REPO, COMMIT and the overlay MANIFEST. The
    /// answer says what the runner lacks.
    pub(super) fn sync_have(
        &mut self,
        r: JobRef,
        repo: String,
        commit: String,
        manifest: Vec<ManifestEntry>,
    ) -> Next {
        let Some(key) = self.syncing(&r) else {
            annall::eline!("sleipnir serve: sync-have for an attempt not waiting here: {r:?}");
            return Next::Go;
        };
        if let Err(e) = mirror::check_id(&repo) {
            return self.sync_failed(&key, &format!("the repository id: {e}"));
        }
        if let Some(l) = self.live.get_mut(&key) {
            l.sync = Some(SyncIn {
                repo,
                commit,
                manifest: manifest.into_iter().map(entry).collect(),
            });
        }
        self.sync_need(&r)
    }

    /// Says what attempt R still lacks of its inputs ([`need`]), read on its class.
    pub(super) fn sync_need(&mut self, r: &JobRef) -> Next {
        let Some(key) = self.syncing(r) else {
            return Next::Go;
        };
        let Some(s) = self.live.get(&key).and_then(|l| l.sync.clone()) else {
            return Next::Go;
        };
        let root = self.cfg.root.clone();
        let r = r.clone();
        self.call(
            &calls::SYNC,
            "sync-need",
            Some(key.clone()),
            move |b| need(b, &root, &s).map_err(|e| e.to_string()),
            move |s, _b, done| match done.map_err(|e| e.to_string()).and_then(|n| n) {
                // stopped meanwhile: nobody waits for what it lacks
                _ if s.syncing(&r).is_none() => Next::Go,
                Ok((blobs, commit, refs)) => s.send(&Frame::SyncNeed {
                    r,
                    blobs,
                    commit,
                    refs,
                }),
                Err(e) => s.sync_failed(&key, &e),
            },
        )
    }

    /// One chunk of blob SHA for attempt R ([`put_blob`]); a chunk that doesn't fit is dropped, and the next
    /// `sync-need` asks for the blob again.
    pub(super) fn blob(
        &mut self,
        r: &JobRef,
        sha: Sha256,
        offset: u64,
        total: u64,
        bytes: Vec<u8>,
    ) -> Next {
        let Some(key) = self.syncing(r) else {
            annall::eline!("sleipnir serve: a blob for an attempt not waiting here: {r:?}");
            return Next::Go;
        };
        let root = self.cfg.root.clone();
        let job = r.job.clone();
        self.call(
            &calls::SYNC,
            "blob",
            Some(key),
            move |b| put_blob(b, &root, &sha, offset, total, &bytes).map_err(|e| e.to_string()),
            move |_, _b, done| {
                if let Err(e) = done.map_err(|e| e.to_string()).and_then(|k| k) {
                    annall::eline!("sleipnir serve: {job}'s blob: {e}");
                }
                Next::Go
            },
        )
    }

    /// A chunk of the bundle (by its hash SHA) at OFFSET of TOTAL for attempt R ([`bundle_chunk`]): once whole and
    /// fetched, the attempt says again what it lacks.
    pub(super) fn bundle(
        &mut self,
        r: &JobRef,
        offset: u64,
        total: u64,
        sha: Option<Sha256>,
        bytes: Vec<u8>,
    ) -> Next {
        let Some(key) = self.syncing(r) else {
            annall::eline!("sleipnir serve: a bundle for an attempt not waiting here: {r:?}");
            return Next::Go;
        };
        let root = self.cfg.root.clone();
        let Some(l) = self.live.get_mut(&key) else {
            return Next::Go;
        };
        let (Some(sha), Some(repo)) = (sha, l.sync.as_ref().map(|s| s.repo.clone())) else {
            annall::eline!("sleipnir serve: a bundle chunk without its hash or its inputs: {r:?}");
            return Next::Go;
        };
        // the receiver goes with the call (the attempt's next frame waits for it) and comes back
        let rx = l.bundle.take();
        let r = r.clone();
        let limit = self.lock_limit;
        self.call(
            &calls::SYNC,
            "bundle",
            Some(key.clone()),
            move |b| bundle_chunk(b, (&root, &repo, limit), rx, (offset, total, sha), &bytes),
            move |s, _b, done| match done {
                // stopped meanwhile: the part of the bundle that is here goes with it
                Ok(c) if s.syncing(&r).is_none() => s.drop_part(c.rx),
                Err(_) if s.syncing(&r).is_none() => Next::Go,
                Ok(c) => {
                    if let Some(l) = s.live.get_mut(&key) {
                        l.bundle = c.rx;
                    }
                    match c.end {
                        None => Next::Go,
                        Some(Ok(())) => s.sync_need(&r),
                        Some(Err(e)) => s.sync_failed(&key, &e),
                    }
                }
                Err(e) => s.sync_failed(&key, &format!("the bundle: {e}")),
            },
        )
    }

    /// The part of a bundle that RX holds is removed: its attempt takes no more of it.
    fn drop_part(&mut self, rx: Option<(Sha256, Receiver)>) -> Next {
        let Some((_, rx)) = rx else {
            return Next::Go;
        };
        self.call(
            &calls::CONTROL,
            "drop-bundle",
            None,
            move |b| rx.discard(b).map_err(|e| e.to_string()),
            |_, _b, done| {
                if let Err(e) = done.map_err(|e| e.to_string()).and_then(|r| r) {
                    annall::eline!(
                        "sleipnir serve: a stopped attempt's part of a bundle stays: {e}"
                    );
                }
                Next::Go
            },
        )
    }

    /// The hub's `origin-fetch` for attempt R: the mirror REPO fetches from URL on its class, holding no attempt (pings,
    /// and a cancel, go on meanwhile); its end comes back to the owner ([`Serve::fetched`]).
    pub(super) fn origin_fetch(
        &mut self,
        r: JobRef,
        repo: String,
        url: String,
        cred: Option<String>,
    ) -> Next {
        let Some(key) = self.syncing(&r) else {
            annall::eline!("sleipnir serve: origin-fetch for an attempt not waiting here: {r:?}");
            return Next::Go;
        };
        let Some(l) = self.live.get_mut(&key) else {
            return Next::Go;
        };
        if l.sync.as_ref().is_none_or(|s| s.repo != repo) {
            return self.sync_failed(&key, "an origin fetch for another repository");
        }
        if l.fetching {
            return Next::Go;
        }
        // the credential the fetch names came in the `key` frame before it; it goes with the fetch
        let held = l.origin_cred.take();
        let cred = match (cred, held) {
            (None, _) => None,
            (Some(name), Some(k)) if k.name == name => Some(origin_cred(&url, k)),
            (Some(name), _) => {
                let why = format!("the origin fetch names the key {name}, which didn't come");
                return self.sync_failed(&key, &why);
            }
        };
        let Some(l) = self.live.get_mut(&key) else {
            return Next::Go;
        };
        l.fetching = true;
        let root = self.cfg.root.clone();
        self.call(
            &calls::SYNC,
            "origin-fetch",
            None,
            move |b| {
                Mirror::writer(b, &root, &repo)
                    .and_then(|w| {
                        Mirror::ensure_with(b, &w, &root, &repo)
                            .and_then(|m| m.fetch_origin(b, &w, &url, cred))
                    })
                    .map_err(|e| e.to_string())
            },
            move |s, _b, done| s.fetched(&r, done.map_err(|e| e.to_string()).and_then(|f| f)),
        )
    }

    /// Attempt R's origin fetch ended: the attempt says again what it lacks, or ends `infra: setup` saying why.
    fn fetched(&mut self, r: &JobRef, result: Result<(), String>) -> Next {
        let key = (r.job.clone(), r.attempt);
        if let Some(l) = self.live.get_mut(&key) {
            l.fetching = false;
        }
        match result {
            Ok(()) => self.sync_need(r),
            Err(e) => match self.syncing(r) {
                Some(key) => self.sync_failed(&key, &format!("the origin fetch: {e}")),
                None => Next::Go,
            },
        }
    }

    /// The attempt at KEY can't get its inputs: it ends `infra: setup`, with WHY in its log; its result goes to the
    /// hub as any other.
    pub(super) fn sync_failed(&mut self, key: &AttemptKey, why: &str) -> Next {
        self.setup_failed(key, &format!("its inputs: {why}"))
    }

    /// The attempt at KEY can't start: it ends `infra: setup`, with WHY in its log (written on its class).
    pub(super) fn setup_failed(&mut self, key: &AttemptKey, why: &str) -> Next {
        let Some(l) = self.live.get_mut(key) else {
            return Next::Go;
        };
        let (dir, meta) = (l.dir.clone(), l.meta.clone());
        l.bundle = None;
        let end = forseti::attempt::Event::Ended {
            at: super::now_s(),
            cause: forseti::attempt::Cause::Failed,
        };
        if self.attempt_step(key, end) == Next::Stop {
            return Next::Stop;
        }
        let (ctx, why): (Ctx, String) = (self.ctx(), why.to_string());
        let k = key.clone();
        self.call(
            &calls::ATTEMPT,
            "setup-failed",
            Some(key.clone()),
            move |b| ctx.setup_failed(b, &dir, &meta, &why, infra::SETUP),
            move |s, _b, done| {
                if let Err(e) = done {
                    annall::eline!("sleipnir serve: {}'s end: {e}", k.0);
                }
                if let Some(l) = s.live.get_mut(&k) {
                    l.pump = Some(0);
                }
                Next::Go
            },
        )
    }
}
