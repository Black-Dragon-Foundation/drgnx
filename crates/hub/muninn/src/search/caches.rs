//! The hub's vector caches (Hrafn redesign §7.1): one [`hrafn::VectorCache`] per fingerprint under
//! `<state>/vectors/`, opened as its writer the first time a fingerprint is used, and shared by every project of the
//! state (the hub holds its [`Caches`], [`Caches::new`]; a process with several states holds a [`CacheSet`]).
//!
//! - **Holders.** At a cache's first open every repo store on disk (`<state>/code/*.db`) is registered as a holder
//!   (MP-21); each refresh then reports its store's live key set (`hrafn::hold`).
//! - **The sweep.** At most once per [`CACHE_SWEEP`] (beside the projects' tree sweep): holders whose checkout is gone
//!   past `TREE_IDLE` are released, then each cache is collected down to `search.cache-cap` bytes of unheld
//!   keys (nil: twice the held bytes, at least 1 GiB).

use super::project::TREE_IDLE;
use hrafn::cache::default_cap;
use hrafn::{StoreError, VectorCache};
use hrafn_embed::fingerprint::Identity;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

/// How often the caches are swept.
pub const CACHE_SWEEP: Duration = Duration::from_secs(3600);

/// The vector caches of one state directory.
pub struct Caches {
    state: PathBuf,
    dir: PathBuf,
    /// The caches opened, by fingerprint hex. Locked to look and to enter, never over an open.
    open: Arc<Mutex<HashMap<String, Arc<VectorCache>>>>,
    /// The open of a cache, one at a time inside the blocking closure that runs it, so a fingerprint is opened once,
    /// whoever asks and whether or not the asker is still there when the open ends (a task a stop aborts leaves its open
    /// running: the next asker waits for it on the turn and takes its cache).
    opening: Arc<saman::Serial>,
    /// The fingerprints (hex) whose cache has the repo stores registered as holders.
    registered: Mutex<std::collections::HashSet<String>>,
    cap: Mutex<Option<u64>>,
    /// The hub's change bus, once a project gave it: each cache's pressure is a fact there ([`Caches::publish_pressure_to`]).
    bus: Arc<std::sync::OnceLock<straumr::Bus>>,
    last_sweep: Mutex<Option<stund::Pace>>,
    /// The repo stores open now: the one owner of which handle is on a store's file.
    stores: hrafn::CodeStores,
    /// Projects of this state that were ended ([`Project::close`](super::project::Project::close)), for the hub's test
    /// hook `__test_projects_ended`.
    ended: std::sync::atomic::AtomicU64,
    /// Counts the times the state freed disk space (a sweep, a tree dropped, an index deleted): a project held by the
    /// disk floor looks at the floor again when it changes ([`Caches::freed_view`]).
    freed: tokio::sync::watch::Sender<u64>,
}

/// Several states' caches in one process, by state directory (a test hub with more than one state): one owner, whose
/// [`CacheSet::of`] gives the one [`Caches`] of a state. The hub has one state and holds its [`Caches`] itself
/// ([`Caches::new`]).
#[derive(Default)]
pub struct CacheSet(Mutex<HashMap<PathBuf, Weak<Caches>>>);

impl CacheSet {
    /// The caches of STATE: the same one while any holder has it, so two projects of the state share each cache's one
    /// writer.
    pub fn of(&self, state: &Path) -> Arc<Caches> {
        let mut r = saman::lock(&self.0);
        if let Some(c) = r.get(state).and_then(Weak::upgrade) {
            return c;
        }
        r.retain(|_, w| w.strong_count() > 0);
        let c = Caches::new(state);
        r.insert(state.to_path_buf(), Arc::downgrade(&c));
        c
    }
}

impl Caches {
    /// The caches of STATE (`STATE/vectors/`); every project of the state holds this one, so they share each cache's
    /// one writer.
    pub fn new(state: &Path) -> Arc<Caches> {
        Caches::with_disks(state, urdr::disk::Disks::default())
    }

    /// [`Caches::new`] whose stores join DISKS (the hub's, made once: every store of the hub shares the pressure of its
    /// disk).
    pub fn with_disks(state: &Path, disks: urdr::disk::Disks) -> Arc<Caches> {
        Arc::new(Caches {
            state: state.to_path_buf(),
            dir: VectorCache::dir_of(state),
            open: Default::default(),
            opening: Default::default(),
            registered: Default::default(),
            cap: Mutex::new(None),
            bus: Arc::default(),
            last_sweep: Mutex::new(None),
            stores: hrafn::CodeStores::with_disks(disks),
            ended: Default::default(),
            freed: tokio::sync::watch::channel(0).0,
        })
    }

    /// Changes each time the state freed disk space.
    pub fn freed_view(&self) -> tokio::sync::watch::Receiver<u64> {
        self.freed.subscribe()
    }

    /// The state freed disk space: every project held by the disk floor looks at the floor again.
    pub fn note_freed(&self) {
        self.freed.send_modify(|n| *n += 1);
    }

    /// Every cache's store thread publishes its pressure on BUS from now on, those open and those opened later (the first
    /// bus given is the one; later calls change nothing).
    pub fn publish_pressure_to(&self, bus: &straumr::Bus) {
        if self.bus.set(bus.clone()).is_ok() {
            for c in saman::lock(&self.open).values() {
                c.publish_pressure(bus);
            }
        }
    }

    /// A project of this state was ended.
    pub(super) fn note_ended(&self) {
        self.ended.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    /// How many projects of this state were ended since the caches were made.
    pub fn ended(&self) -> u64 {
        self.ended.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Project ID's repo store of this state, the one open handle on its file when there is one
    /// ([`hrafn::CodeStores::open_project`]).
    pub fn open_store(
        &self,
        b: &saman::Blocking,
        id: &str,
        parsers: Arc<hrafn::chunk::Parsers>,
    ) -> Result<Arc<hrafn::CodeStore>, StoreError> {
        self.stores.open_project(b, &self.state, id, parsers)
    }

    /// The disks of this state's stores (the code stores, the vector caches, the histories): each device has one
    /// pressure, shared by every store on it.
    pub fn disks(&self) -> &urdr::disk::Disks {
        self.stores.disks()
    }

    /// `<state>/vectors/`.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// ID's cache, opened (as its writer, created when there is none) on first use; then every repo store of the state
    /// is a holder.
    pub async fn get(&self, id: &Identity) -> Result<Arc<VectorCache>, StoreError> {
        let hex = id.fp.hex();
        // the cache file is opened on a blocking thread, one open at a time (`opening`); the map of the open caches is
        // locked to look and to enter, never over the open
        let (dir, name, record) = (self.dir.clone(), hex.clone(), id.record.to_json());
        let open = Arc::clone(&self.open);
        let opening = Arc::clone(&self.opening);
        let bus = Arc::clone(&self.bus);
        let disks = self.stores.disks().clone();
        let c = crate::clock::blocking(move |b| {
            let _turn = opening.enter(b);
            let held = saman::lock(&open).get(&name).cloned();
            if let Some(c) = held {
                return Ok(c);
            }
            let c = Arc::new(VectorCache::open_writer_in(
                b, &dir, &name, &record, &disks,
            )?);
            if let Some(bus) = bus.get() {
                c.publish_pressure(bus);
            }
            saman::lock(&open).insert(name, c.clone());
            Ok::<_, StoreError>(c)
        })
        .await??;
        // the holders are registered once; a registration that failed or was cut off is made again by the next asker
        // two askers may register at once: a registration is idempotent (the cache keeps a holder once), and the set
        // is written after the awaits, with no await inside the lock
        if saman::lock(&self.registered).contains(&hex) {
            return Ok(c);
        }
        let state = self.state.clone();
        let (stores, histories) = saman::blocking::FS
            .run("muninn-cache-holders", move |b| {
                (repo_stores(b, &state), db_stems(b, &state.join("history")))
            })
            .await?;
        for store in stores {
            c.register(&store).await?;
        }
        // a project's history holds its commits' keys like a store (`<state>/history/<id>.db`)
        for stem in histories {
            c.register(&super::history::holder_id(&stem)).await?;
        }
        saman::lock(&self.registered).insert(hex);
        Ok(c)
    }

    /// The turn of the opens, so that a test can hold an open back and drop its asker before the open ends.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn open_turn(&self) -> Arc<saman::Serial> {
        Arc::clone(&self.opening)
    }

    /// The caches opened so far.
    pub async fn opened(&self) -> Vec<Arc<VectorCache>> {
        saman::lock(&self.open).values().cloned().collect()
    }

    /// Every cache opened ended: what is queued to each is written, its thread is joined and its writer lock goes (the hub's
    /// stop, after the projects, which hold the caches). A cache asked for again stays ended.
    pub async fn close(&self) {
        for c in self.opened().await {
            c.close().await;
        }
    }

    /// The state directory the caches belong to (`<state>/code/` holds the repo stores).
    pub fn state(&self) -> &Path {
        &self.state
    }

    /// The ids of the repo stores on disk (`<state>/code/*.db`), sorted.
    pub fn stores(&self, b: &saman::Blocking) -> Vec<String> {
        repo_stores(b, &self.state)
    }

    /// The identity (record and a label) of every cache file on disk, opened or not.
    pub fn stored(&self, b: &saman::Blocking) -> Vec<Identity> {
        stored_in(b, &self.dir)
    }

    /// [`Caches::stored`] for async code: it runs on a blocking class.
    pub async fn stored_async(&self) -> villa::Result<Vec<Identity>> {
        let dir = self.dir.clone();
        saman::blocking::FS
            .run("muninn-cache-files", move |b| stored_in(b, &dir))
            .await
    }

    /// [`Caches::stores`] for async code: it runs on a blocking class.
    pub async fn stores_async(&self) -> villa::Result<Vec<String>> {
        let state = self.state.clone();
        saman::blocking::FS
            .run("muninn-cache-stores", move |b| repo_stores(b, &state))
            .await
    }

    /// `search.cache-cap`: the bytes of unheld keys a collection keeps (none: MP-7's rule).
    pub fn set_cap(&self, cap: Option<u64>) {
        *saman::lock(&self.cap) = cap;
    }

    /// The sweep, when [`CACHE_SWEEP`] has passed since the last (NOW the virtual clock's, NOW_MS the wall clock's
    /// milliseconds): gone holders released, then each open cache collected. How many vectors went; none when not due.
    pub async fn sweep_if_due(
        &self,
        now: stund::Instant,
        now_ms: i64,
    ) -> Result<Option<u32>, StoreError> {
        {
            let mut last = saman::lock(&self.last_sweep);
            if last.is_some_and(|t| !t.ready(now, CACHE_SWEEP)) {
                return Ok(None);
            }
            *last = Some(stund::Pace::sent_at(now));
        }
        let cap = *saman::lock(&self.cap);
        let mut gone = 0u32;
        for c in self.opened().await {
            c.release_gone(now_ms, TREE_IDLE).await?;
            let cap = match cap {
                Some(b) => b,
                None => default_cap(c.live_bytes().await?),
            };
            gone = gone.saturating_add(c.collect(cap).await?);
        }
        if gone > 0 {
            self.note_freed();
        }
        Ok(Some(gone))
    }
}

/// The identity of every cache file in DIR (`<state>/vectors/`), sorted by fingerprint.
fn stored_in(b: &saman::Blocking, dir: &Path) -> Vec<Identity> {
    let Ok(rd) = eitri::fs::read_dir(b, dir) else {
        return Vec::new();
    };
    let mut out: Vec<Identity> = rd
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "db"))
        .filter_map(|p| {
            let c = urdr::open_probe(&p).ok()?;
            let record = hrafn_embed::fingerprint::FingerprintRecord::from_json(
                &urdr::meta(&c, "record").ok()??,
            )
            .ok()?;
            let id = Identity::new(record.clone(), record.model_id.clone());
            (urdr::meta(&c, "fingerprint").ok()?? == id.fp.hex()).then_some(id)
        })
        .collect();
    out.sort_by_key(|i| i.fp);
    out
}

/// The ids (file stems) of STATE's repo stores, `<state>/code/*.db`.
fn repo_stores(b: &saman::Blocking, state: &Path) -> Vec<String> {
    hrafn::CodeStore::projects(b, state)
}

/// The stems of the `*.db` files in DIR, sorted.
fn db_stems(b: &saman::Blocking, dir: &Path) -> Vec<String> {
    let Ok(rd) = eitri::fs::read_dir(b, dir) else {
        return Vec::new();
    };
    let mut out: Vec<String> = rd
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "db"))
        .filter_map(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned()))
        .collect();
    out.sort();
    out
}
