//! The hub's one owner of the extensions of the signed list (docs/develop/packs.md, "The signed list") and the one
//! writer of what is installed. What is installed is read from the disk at each question; in memory is only what is
//! under way and what failed. A few installs run at the same time; one that fails stops no other, and Stop ends all
//! that are not in place yet. Each change is one change of the bus store `packs`.

use runstav::methods::shelf::{
    ListFacts, Missing, MissingLanguage, Shelf as Rows, ShelfInspect, ShelfInstall, ShelfOther,
    ShelfRow, ShelfState, ShelfUpdate,
};
use runstav::paths::{self, Env};
use runstav::wire::{Error, ErrorCode};
use skald::card;
use skald::list::{LIST_ADDRESS, List, Row};
use skald::signature::PublicKey;
use skald::store::{self, Folder, Git, Kept, Source, Store};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

/// Why an extension cannot be installed: the list has no ready parser for this computer.
const NOT_HERE: &str = "The list has no ready parser for this computer yet.";
/// Why an extension cannot be installed: its row needs a later drgnx.
const NEEDS_NEWER: &str = "Needs a newer drgnx.";

/// The installs that run at the same time: each can fetch and build.
const AT_ONCE: usize = 4;

/// How often the hub looks at the size of a download, for the one event of each step of the shown bar.
const LOOK_EVERY: std::time::Duration = std::time::Duration::from_millis(500);

fn invalid(message: impl ToString) -> Error {
    Error::new(ErrorCode::InvalidParams, message.to_string())
}

fn internal(message: impl ToString) -> Error {
    Error::new(ErrorCode::Internal, message.to_string())
}

/// The operation at work on one extension.
struct At {
    op: u64,
    step: &'static str,
    /// Ends its download.
    stop: draugr::run::Stop,
}

#[derive(Default)]
struct Held {
    /// By id: the operation at work on it.
    working: BTreeMap<String, At>,
    failed: BTreeMap<String, String>,
    /// By id: the bytes on the disk of one that is at work.
    got: BTreeMap<String, u64>,
    /// By id: the hash of the newer version that was read, and whether it reaches more.
    asks: BTreeMap<String, (String, bool)>,
    /// By id: what the last build of a parser of its own said of this computer.
    note: BTreeMap<String, &'static str>,
    /// By id: the hash of the version whose colour process did not start, the last time that one was asked for.
    dead: BTreeMap<String, String>,
    /// The builds that are marked as at work and not started yet, by id and operation.
    pending: Vec<(String, u64)>,
}

/// The folders that the owner reads and writes.
struct Dirs {
    env: Env,
    data: PathBuf,
    config: PathBuf,
}

impl Dirs {
    fn taken(&self) -> PathBuf {
        self.data.join("extensions").join(store::TAKEN)
    }

    fn staging(&self, op: u64) -> PathBuf {
        self.data
            .join("extensions")
            .join(skald::operate::STAGING)
            .join(format!("op-{op}"))
    }
}

/// What tells the followers which extensions changed.
pub type Told = Box<dyn Fn(BTreeSet<String>) + Send + Sync>;

pub struct Shelf {
    /// The keys of the list: the release's; a test gives its own.
    keys: Vec<PublicKey>,
    /// The list that came with the release.
    release: Option<PathBuf>,
    dirs: OnceLock<Dirs>,
    /// The languages for which the download had a newer text at the hub's start.
    newer: OnceLock<BTreeSet<String>>,
    held: Mutex<Held>,
    ops: AtomicU64,
    turns: tokio::sync::Semaphore,
    /// One read-and-write of the record at a time.
    record: saman::Serial,
    told: Told,
    /// Set by the first call that installs.
    index: OnceLock<Arc<dyn muninn::index::Index>>,
    /// What builds a parser of an extension that is not ours, when it is not the sandbox's (a test's).
    compile: OnceLock<foreign::Compile>,
}

impl Shelf {
    pub fn new(keys: &[PublicKey], release: Option<PathBuf>, told: Told) -> Arc<Shelf> {
        Arc::new(Shelf {
            keys: keys.to_vec(),
            release,
            dirs: OnceLock::new(),
            newer: OnceLock::new(),
            held: Mutex::default(),
            ops: AtomicU64::new(1),
            turns: tokio::sync::Semaphore::new(AT_ONCE),
            record: saman::Serial::new(),
            told,
            index: OnceLock::new(),
            compile: OnceLock::new(),
        })
    }

    /// The search whose parsers are read again after an install.
    pub fn reaches(&self, index: Arc<dyn muninn::index::Index>) {
        self.index.get_or_init(|| index);
    }

    /// Called once at the hub's start: what an install that the last stop ended left is removed.
    pub fn open(&self, b: &saman::Blocking, env: Env) {
        let dirs = Dirs {
            data: paths::data_dir(&env),
            config: paths::config_dir(&env),
            env,
        };
        // the languages of an install of an older release go on
        if let Some(release) = &self.release {
            let _turn = self.record.enter(b);
            match skald::adopt::compare(b, &dirs.data, &dirs.config, release) {
                Ok(changed) if !changed.is_empty() => (self.told)(changed),
                Ok(_) => {}
                Err(e) => tracing::warn!("extensions: the older install: {}", e.message()),
            }
            skald::builtin::open(b, &dirs.data, &dirs.config, Some(release));
            if let Ok(record) = store::read(b, &dirs.config)
                && self
                    .newer
                    .set(skald::adopt::newer_held(b, release, &record))
                    .is_err()
            {
                tracing::warn!("the extensions are open already");
            }
        }
        skald::operate::discard(
            b,
            &dirs.data.join("extensions").join(skald::operate::STAGING),
        );
        match store::read(b, &dirs.config) {
            Ok(record) => store::clear(b, &dirs.data, &record),
            Err(e) => tracing::warn!("extensions: {e}"),
        }
        if self.dirs.set(dirs).is_err() {
            tracing::warn!("the extensions are open already");
        }
    }

    fn dirs(&self) -> Result<&Dirs, Error> {
        self.dirs
            .get()
            .ok_or_else(|| internal("the extensions are not open"))
    }

    fn record(&self, b: &saman::Blocking) -> Result<Store, Error> {
        store::read(b, &self.dirs()?.config).map_err(internal)
    }

    /// The newest good list that is on this computer, and whether it is the release's.
    fn current(&self, b: &saman::Blocking, record: &Store) -> Option<(List, bool)> {
        let dirs = self.dirs.get()?;
        let open = |at: &Path| {
            store::open_list(b, at, &self.keys, record.seen)
                .inspect_err(|e| tracing::debug!("extensions: {}: {e}", at.display()))
                .ok()
                .map(|taken| taken.list)
        };
        let taken = open(&dirs.taken());
        match (taken, self.release.as_deref().and_then(open)) {
            (Some(t), Some(r)) if r.number > t.number => Some((r, true)),
            (Some(t), _) => Some((t, false)),
            (None, r) => r.map(|r| (r, true)),
        }
    }

    /// The texts of the download and the parsers on this computer, before what OR gives.
    fn with_disk<'a>(&self, b: &saman::Blocking, dirs: &Dirs, or: &'a dyn Source) -> Kept<'a> {
        let texts = self.release.as_deref().map(skald::builtin::download_texts);
        Kept::new(b, texts, &dirs.data, &dirs.config, or)
    }

    /// Whether a parser that the installed ENTRY builds itself is not on this computer.
    fn lacks_parser(&self, b: &saman::Blocking, entry: &store::Entry) -> bool {
        let (Ok(dirs), Ok(manifest)) = (self.dirs(), self.manifest_of(b, entry)) else {
            return false;
        };
        let grammars = dirs.data.join("grammars");
        manifest
            .grammars
            .iter()
            .filter(|g| g.from_pack.is_none())
            .filter_map(|g| Some((g.name.as_str(), g.commit.as_deref()?)))
            .any(|(name, commit)| {
                let held = entry
                    .parsers
                    .iter()
                    .any(|p| p.name == name && p.commit == commit);
                let lib = skald::registry::lib_path(&grammars, name, commit);
                !held || !eitri::fs::is_file(b, &lib)
            })
    }

    /// Whether ROW cannot be installed on this computer: the list has ready parsers, none for it, and its parsers are
    /// not on the disk either.
    fn not_here(&self, b: &saman::Blocking, row: &Row) -> bool {
        if row.needs_newer(env!("CARGO_PKG_VERSION")) {
            return true;
        }
        if row.ready.is_empty() || store::platform().is_some_and(|p| row.ready.contains_key(p)) {
            return false;
        }
        let Ok(dirs) = self.dirs() else { return false };
        let folder = Folder(PathBuf::new());
        !self.with_disk(b, dirs, &folder).holds(b, row)
    }

    /// The list of the folder FROM is checked, kept, and remembered in the record.
    fn take(&self, b: &saman::Blocking, from: &Path) -> Result<(), Error> {
        let dirs = self.dirs()?;
        let _turn = self.record.enter(b);
        let mut record = self.record(b)?;
        let taken = store::open_list(b, from, &self.keys, record.seen).map_err(invalid)?;
        let at = dirs.taken();
        eitri::fs::create_dir_all(b, &at).map_err(internal)?;
        // each read of the kept copy checks the signature again
        for name in [store::LIST, store::SIGNATURE] {
            eitri::fs::copy(b, from.join(name), at.join(name)).map_err(internal)?;
        }
        record.seen = taken.seen;
        // a later list does not say again what it withdrew
        for row in &taken.list.rows {
            if let Some(why) = &row.withdrawn {
                let said = format!("{} {} {why}", row.id, row.version);
                if !record.withdrawn.contains(&said) {
                    record.withdrawn.push(said);
                }
            }
        }
        store::write(b, &dirs.config, &record).map_err(internal)
    }

    /// `extensions/shelf`.
    pub fn shelf(&self, b: &saman::Blocking) -> Result<Rows, Error> {
        let record = self.record(b)?;
        let current = self.current(b, &record);
        let from_release = current.as_ref().is_some_and(|(_, r)| *r);
        let listed: &[Row] = current.as_ref().map_or(&[], |(list, _)| &list.rows);
        // the disk is read before the lock of what is under way
        let unparsed: BTreeSet<&str> = record
            .extensions
            .iter()
            .filter(|e| self.lacks_parser(b, e))
            .map(|e| e.id.as_str())
            .collect();
        let not_here: BTreeSet<&str> = listed
            .iter()
            .filter(|r| record.get(&r.id).is_none() || unparsed.contains(r.id.as_str()))
            .filter(|r| self.not_here(b, r))
            .map(|r| r.id.as_str())
            .collect();
        let foreign: BTreeMap<&str, foreign::Foreign> = record
            .extensions
            .iter()
            .filter_map(|e| Some((e.id.as_str(), self.foreign_of(b, e, listed)?)))
            .collect();
        let mut gives: BTreeMap<&str, Vec<String>> = BTreeMap::new();
        let mut opens: BTreeMap<&str, Vec<String>> = BTreeMap::new();
        for e in &record.extensions {
            if let Ok(m) = self.manifest_of(b, e) {
                gives.insert(e.id.as_str(), card::kinds(&m));
                opens.insert(e.id.as_str(), m.files.extensions);
            }
        }
        let held = saman::lock(&self.held);
        let mut ids: BTreeSet<&str> = listed.iter().map(|r| r.id.as_str()).collect();
        ids.extend(record.extensions.iter().map(|e| e.id.as_str()));
        let rows = ids
            .into_iter()
            .map(|id| {
                let row = listed.iter().find(|r| r.id == id);
                let installed = record.get(id);
                let withdrawn = row
                    .filter(|r| installed.is_some_and(|e| e.version == r.version))
                    .and_then(|r| r.withdrawn.clone());
                let working = held.working.get(id);
                let own = foreign.get(id);
                let note = own.filter(|_| working.is_none()).and_then(|f| {
                    // a part that does not run is never said to run
                    installed
                        .is_some_and(|e| held.dead.get(id) == Some(&e.hash))
                        .then_some(foreign::NO_START)
                        .or_else(|| held.note.get(id).copied())
                        .or_else(|| f.words())
                });
                // one that is not built and says nothing of this computer can be tried again
                let unbuilt = own.is_some_and(|f| !f.built()) && note.is_none();
                let failed = held.failed.get(id).cloned();
                let state = if working.is_some() {
                    ShelfState::Working
                } else if withdrawn.is_some() {
                    ShelfState::Withdrawn
                } else if failed.is_some() {
                    ShelfState::Failed
                } else if unbuilt {
                    ShelfState::Unbuilt
                } else if installed.is_some() {
                    ShelfState::Installed
                } else {
                    ShelfState::Absent
                };
                // a release's list is made from the texts of that release: it brings nothing newer to them
                let update = row
                    .zip(installed)
                    .filter(|(r, e)| r.hash != e.hash && r.withdrawn.is_none())
                    .filter(|(_, e)| !(from_release && e.address.is_empty()))
                    .map(|(r, _)| r.version.clone());
                ShelfRow {
                    id: id.to_owned(),
                    name: row
                        .map(|r| r.name.clone())
                        .filter(|n| !n.is_empty())
                        .unwrap_or_else(|| id.to_owned()),
                    ours: row.is_some(),
                    state,
                    step: working.map(|at| at.step.to_owned()),
                    version: installed.map(|e| e.version.clone()),
                    update,
                    listed: row.map(|r| r.version.clone()),
                    kinds: gives.remove(id).unwrap_or_else(|| {
                        row.map_or_else(Vec::new, |r| {
                            card::known(r.kinds.iter().map(String::as_str))
                        })
                    }),
                    endings: opens
                        .remove(id)
                        .unwrap_or_else(|| row.map_or_else(Vec::new, |r| r.endings.clone())),
                    size: row.map_or(0, |r| r.size),
                    needs_compiler: not_here.contains(id),
                    parser_missing: own.is_none() && unparsed.contains(id),
                    note: note
                        .or_else(|| {
                            let newer = not_here.contains(id)
                                && row.is_some_and(|r| r.needs_newer(env!("CARGO_PKG_VERSION")));
                            newer.then_some(NEEDS_NEWER)
                        })
                        .map(str::to_owned),
                    reason: withdrawn
                        .or(failed)
                        .or_else(|| unbuilt.then(|| foreign::NOT_BUILT.to_owned())),
                    address: installed
                        .filter(|_| row.is_none())
                        .map(|e| e.address.clone()),
                    asks_more: row
                        .zip(held.asks.get(id))
                        .filter(|(r, (hash, _))| r.hash == *hash)
                        .map(|(_, (_, more))| *more),
                    got: working.and(held.got.get(id).copied()),
                    newer: installed.is_some_and(|e| e.address.is_empty())
                        && self.newer.get().is_some_and(|n| n.contains(id)),
                }
            })
            .collect();
        // an announced one that is installed shows as the installed one, one time
        let other = current
            .iter()
            .flat_map(|(list, _)| &list.others)
            .filter(|o| {
                !record
                    .extensions
                    .iter()
                    .any(|e| e.id == o.id || skald::others::same_address(&e.address, &o.address))
            })
            .map(|o| ShelfOther {
                id: o.id.clone(),
                name: o.name.clone(),
                summary: o.summary.clone(),
                address: o.address.clone(),
                kinds: o.kinds.clone(),
            })
            .collect();
        Ok(Rows {
            other,
            // a newer list was taken and no list of its number is here: the older one of the download stays refused
            gone: current.is_none() && record.seen.number > 0,
            list: current.map(|(list, from_release)| ListFacts {
                number: list.number,
                date: list.date,
                from_release,
            }),
            rows,
        })
    }

    /// `extensions/missing`: the languages of the list that have a file among FILES and are not installed.
    pub fn missing(&self, b: &saman::Blocking, files: &[String]) -> Result<Missing, Error> {
        let record = self.record(b)?;
        let Some((list, _)) = self.current(b, &record) else {
            return Ok(Missing {
                languages: Vec::new(),
            });
        };
        // not installed, or installed without its parser and at the text of the list, which an install takes
        let wanted: BTreeSet<&str> = list
            .rows
            .iter()
            .filter(|r| match record.get(&r.id) {
                None => true,
                Some(e) => e.hash == r.hash && self.lacks_parser(b, e),
            })
            .map(|r| r.id.as_str())
            .collect();
        // nothing is offered that cannot be installed here, and such a row takes no file from another
        let offered: Vec<&Row> = list
            .rows
            .iter()
            .filter(|r| r.withdrawn.is_none() && !self.not_here(b, r))
            .collect();
        let languages = offered
            .iter()
            .filter(|r| wanted.contains(r.id.as_str()))
            .filter_map(|r| {
                let count = files.iter().filter(|f| is_of(r, &offered, f)).count();
                (count > 0).then(|| MissingLanguage {
                    id: r.id.clone(),
                    name: r.name.clone(),
                    files: u32::try_from(count).unwrap_or(u32::MAX),
                    size: r.size,
                    needs_compiler: false,
                    servers: Vec::new(),
                    uses: r
                        .uses
                        .iter()
                        .filter(|u| record.get(u).is_none() || wanted.contains(u.as_str()))
                        .filter(|u| {
                            list.rows
                                .iter()
                                .any(|x| x.id == **u && x.withdrawn.is_none())
                        })
                        .cloned()
                        .collect(),
                })
            })
            .collect();
        Ok(Missing { languages })
    }

    /// `extensions/install`: the user's yes. The answer is at once; the work goes on when the caller goes away.
    pub async fn install(self: &Arc<Self>, p: ShelfInstall) -> Result<Rows, Error> {
        if !p.servers.is_empty() {
            return Err(invalid("this drgnx cannot install a language server yet"));
        }
        let folder = p.folder.map(|f| PathBuf::from(f.as_str()));
        let this = self.clone();
        let ids = p.ids;
        let from = folder.clone();
        let started = crate::clock::blocking(move |b| {
            // a newer version of an installed one goes through `extensions/update`, which compares what it reaches
            if let Some(folder) = &from {
                this.take(b, &Folder::list(b, folder))?;
            }
            let record = this.record(b)?;
            if let Some((list, _)) = this.current(b, &record) {
                let newer = ids.iter().find(|id| {
                    let row = list.rows.iter().find(|r| r.id == **id);
                    row.zip(record.get(id))
                        .is_some_and(|(r, e)| r.hash != e.hash)
                });
                if let Some(id) = newer {
                    return Err(invalid(format!(
                        "{id} is installed: its newer version comes by an update"
                    )));
                }
            }
            // one that is not ours builds its own parsers again: "Try again"
            let rows = this
                .current(b, &record)
                .map_or_else(Vec::new, |(list, _)| list.rows);
            let (own, ids): (Vec<String>, Vec<String>) = ids.into_iter().partition(|id| {
                record
                    .get(id)
                    .is_some_and(|e| this.foreign_of(b, e, &rows).is_some())
            });
            for id in &own {
                this.start_foreign(id);
            }
            if ids.is_empty() && !own.is_empty() {
                return Ok(Vec::new());
            }
            this.start(b, &ids, from.as_deref())
        })
        .await
        .map_err(internal)??;
        self.work(started, folder);
        self.build_pending();
        let this = self.clone();
        crate::clock::blocking(move |b| this.shelf(b))
            .await
            .map_err(internal)?
    }

    /// `extensions/update`: the comparison is made here, before anything changes.
    pub async fn update(self: &Arc<Self>, p: ShelfUpdate) -> Result<Rows, Error> {
        let folder = p.folder.as_ref().map(|f| PathBuf::from(f.as_str()));
        let this = self.clone();
        let started = crate::clock::blocking(move |b| this.may_update(b, &p))
            .await
            .map_err(internal)??;
        self.work(started, folder);
        self.build_pending();
        let this = self.clone();
        crate::clock::blocking(move |b| this.shelf(b))
            .await
            .map_err(internal)?
    }

    /// Each of STARTED runs on its own, and goes on when the caller goes away.
    fn work(self: &Arc<Self>, started: Vec<(Row, u64)>, folder: Option<PathBuf>) {
        for (row, op) in started {
            let this = self.clone();
            let folder = folder.clone();
            drop(crate::clock::spawn("extensions:install", async move {
                this.run(row, op, folder).await;
            }));
        }
    }

    /// The rows of IDS, each marked as at work. One that is at work already is left to it.
    fn start(
        &self,
        b: &saman::Blocking,
        ids: &[String],
        folder: Option<&Path>,
    ) -> Result<Vec<(Row, u64)>, Error> {
        if let Some(folder) = folder {
            self.take(b, &Folder::list(b, folder))?;
        }
        let record = self.record(b)?;
        let (list, _) = self
            .current(b, &record)
            .ok_or_else(|| invalid("there is no list of extensions yet: get it first"))?;
        let rows = ids
            .iter()
            .map(|id| {
                let row = list.rows.iter().find(|r| r.id == *id);
                let row = row.ok_or_else(|| invalid(format!("{id} is not in the list")))?;
                match &row.withdrawn {
                    Some(why) => Err(invalid(format!("{id} is withdrawn: {why}"))),
                    None => Ok(row.clone()),
                }
            })
            .collect::<Result<Vec<_>, _>>()?;
        // refused before anything is fetched; the others go on
        let not_here: BTreeSet<String> = rows
            .iter()
            .filter(|r| self.not_here(b, r))
            .map(|r| r.id.clone())
            .collect();
        let started: Vec<(Row, u64)> = {
            let mut held = saman::lock(&self.held);
            for id in &not_here {
                let newer = list
                    .rows
                    .iter()
                    .any(|r| r.id == *id && r.needs_newer(env!("CARGO_PKG_VERSION")));
                let why = if newer { NEEDS_NEWER } else { NOT_HERE };
                held.failed.insert(id.clone(), why.to_owned());
            }
            rows.into_iter()
                .filter(|row| !not_here.contains(&row.id))
                .filter_map(|row| {
                    if held.working.contains_key(&row.id) {
                        return None;
                    }
                    let op = self.ops.fetch_add(1, Ordering::Relaxed);
                    held.failed.remove(&row.id);
                    let stop = draugr::run::Stop::default();
                    let at = At {
                        op,
                        step: "wait",
                        stop,
                    };
                    held.working.insert(row.id.clone(), at);
                    held.got.remove(&row.id);
                    Some((row, op))
                })
                .collect()
        };
        (self.told)(
            started
                .iter()
                .map(|(r, _)| r.id.clone())
                .chain(not_here)
                .collect(),
        );
        Ok(started)
    }

    /// Whether the operation OP is still wanted on ID: Stop and a remove end it.
    fn wanted(&self, id: &str, op: u64) -> bool {
        saman::lock(&self.held)
            .working
            .get(id)
            .is_some_and(|at| at.op == op)
    }

    async fn run(self: Arc<Self>, row: Row, op: u64, folder: Option<PathBuf>) {
        let Ok(_turn) = self.turns.acquire().await else {
            return;
        };
        if !self.wanted(&row.id, op) {
            return;
        }
        if let Some(at) = saman::lock(&self.held).working.get_mut(&row.id) {
            at.step = "fetch";
        }
        (self.told)(BTreeSet::from([row.id.clone()]));
        let (this, id, size) = (self.clone(), row.id.clone(), row.size);
        let placing = crate::clock::blocking(move |b| this.place(b, &row, op, folder));
        tokio::pin!(placing);
        // one change of the store for each step of 1 % of the bar, not for each block
        let mut shown = 0;
        let done = loop {
            tokio::select! {
                done = &mut placing => break done.unwrap_or_else(|e| Err(e.to_string())),
                () = crate::clock::sleep(LOOK_EVERY) => {}
            }
            let this = self.clone();
            let got = crate::clock::blocking(move |b| match this.dirs() {
                Ok(dirs) => cards::bytes_under(b, &dirs.staging(op), size).min(size),
                Err(_) => 0,
            })
            .await
            .unwrap_or_default();
            let step = got.saturating_mul(100) / size.max(1);
            if step != shown {
                shown = step;
                saman::lock(&self.held).got.insert(id.clone(), got);
                (self.told)(BTreeSet::from([id.clone()]));
            }
        };
        if done.is_ok()
            && let Some(index) = self.index.get()
        {
            crate::packs::reload(&**index).await;
        }
        {
            let mut held = saman::lock(&self.held);
            if held.working.get(&id).is_none_or(|at| at.op != op) {
                return;
            }
            held.working.remove(&id);
            held.got.remove(&id);
            held.asks.remove(&id);
            if let Err(why) = done {
                held.failed.insert(id.clone(), why);
            }
        }
        (self.told)(BTreeSet::from([id]));
    }

    fn place(
        &self,
        b: &saman::Blocking,
        row: &Row,
        op: u64,
        folder: Option<PathBuf>,
    ) -> Result<(), String> {
        let dirs = self.dirs().map_err(|e| e.message)?;
        let staging = dirs.staging(op);
        let mut options = kvedja::packs_cli::job_options(b, &dirs.env, &staging.join("job"));
        let stop = saman::lock(&self.held)
            .working
            .get(&row.id)
            .filter(|at| at.op == op)
            .map(|at| at.stop.clone());
        // stopped before its turn came: nothing is fetched
        let Some(stop) = stop else {
            return Ok(());
        };
        options.stop = stop;
        let (from_folder, from_git);
        let source: &dyn Source = match folder {
            Some(folder) => {
                from_folder = Folder(folder);
                &from_folder
            }
            None => {
                from_git = Git(&options);
                &from_git
            }
        };
        let source = self.with_disk(b, dirs, source);
        let placed = store::place(b, &dirs.data, row, &source, &staging)
            .map_err(|e| e.message().to_owned())?;
        if !placed.unbuilt.is_empty() {
            return Err(NOT_HERE.to_owned());
        }
        let _turn = self.record.enter(b);
        let mut record = store::read(b, &dirs.config)
            .map_err(|e| format!("The record of what is installed cannot be read: {e}."))?;
        // a Stop while the files came: nothing is installed
        if !self.wanted(&row.id, op) {
            store::clear(b, &dirs.data, &record);
            return Ok(());
        }
        let mut entry = placed.entry;
        // the same text again, for its parser: what was known of it stays
        if let Some(old) = record.get(&row.id).filter(|old| old.hash == entry.hash) {
            entry = store::Entry {
                parsers: entry.parsers,
                ..old.clone()
            };
        }
        let lists: Vec<PathBuf> = [Some(dirs.taken()), self.release.clone()]
            .into_iter()
            .flatten()
            .collect();
        for parser in &entry.parsers {
            let grammars = dirs.data.join("grammars");
            skald::registry::keep_list(b, &grammars, parser, &lists, &self.keys)
                .map_err(|e| format!("The list beside the parser cannot be written: {e}."))?;
        }
        record.replace(entry);
        store::write(b, &dirs.config, &record)
            .map_err(|e| format!("The record of what is installed cannot be written: {e}."))?;
        store::clear(b, &dirs.data, &record);
        Ok(())
    }

    /// The rule of `extensions/remove`: ID is installed, and CONFIRMED while its agent program has a folder with
    /// something in it. Nothing is changed.
    pub fn may_remove(&self, b: &saman::Blocking, id: &str, confirmed: bool) -> Result<(), Error> {
        let dirs = self.dirs()?;
        if self.record(b)?.get(id).is_none() {
            return Err(invalid(format!("{id} is not installed")));
        }
        if !confirmed && crate::extension_agents::home_holds(b, &dirs.data, id) {
            return Err(invalid(format!(
                "{id} has its own folder, with its sign-in and its files: removing it deletes them and nothing brings \
                 them back. The files of your projects stay. Say yes to that in the Extensions page."
            )));
        }
        Ok(())
    }

    /// `extensions/remove`, after [`Shelf::may_remove`].
    pub fn remove(&self, b: &saman::Blocking, id: &str) -> Result<Rows, Error> {
        let dirs = self.dirs()?;
        {
            let mut held = saman::lock(&self.held);
            if let Some(at) = held.working.remove(id) {
                at.stop.stop();
            }
            held.failed.remove(id);
            held.note.remove(id);
        }
        {
            let _turn = self.record.enter(b);
            let mut record = self.record(b)?;
            if record.get(id).is_none() {
                return Err(invalid(format!("{id} is not installed")));
            }
            record.remove(id);
            store::write(b, &dirs.config, &record).map_err(internal)?;
            store::clear(b, &dirs.data, &record);
            // the folder that the extension's agent program had as its home, with what it kept there
            if let Err(e) = crate::extension_agents::delete_home(b, &dirs.data, id) {
                tracing::warn!("extensions: the agent folder of {id} was not deleted: {e}");
            }
        }
        (self.told)(BTreeSet::from([id.to_owned()]));
        self.shelf(b)
    }

    /// `extensions/stop`: nothing that is not in place yet goes on, and a download that runs ends. What is ready stays.
    pub fn stop(&self, b: &saman::Blocking) -> Result<Rows, Error> {
        let stopped: BTreeSet<String> = {
            let mut held = saman::lock(&self.held);
            std::mem::take(&mut held.working)
                .into_iter()
                .map(|(id, at)| {
                    at.stop.stop();
                    id
                })
                .collect()
        };
        (self.told)(stopped);
        self.shelf(b)
    }

    /// `extensions/refresh`: the newest list from the network.
    pub fn refresh(&self, b: &saman::Blocking) -> Result<Rows, Error> {
        let dirs = self.dirs()?;
        if self.keys.is_empty() {
            return Err(invalid("this drgnx has no key for a list from the network"));
        }
        let staging = dirs.staging(self.ops.fetch_add(1, Ordering::Relaxed));
        skald::operate::discard(b, &staging);
        let options = kvedja::packs_cli::job_options(b, &dirs.env, &staging.join("job"));
        let at = staging.join("list");
        let fetched = skald::job::fetch_tree(b, LIST_ADDRESS, skald::fetch::HEAD, &at, &options)
            .map_err(|e| internal(format!("github.com did not give the list: {e}")))
            .and_then(|_| self.take(b, &at));
        skald::operate::discard(b, &staging);
        fetched?;
        (self.told)(BTreeSet::new());
        // the files of each newer version of an installed one, so that the view can say which asks for more
        let rows = self.shelf(b)?.rows;
        for row in rows
            .iter()
            .filter(|r| r.update.is_some() && r.asks_more.is_none())
        {
            let ask = ShelfInspect {
                id: Some(row.id.clone()),
                address: None,
                commit: None,
                folder: None,
            };
            if let Err(e) = self.inspect(b, ask) {
                tracing::warn!("extensions: the newer {}: {}", row.id, e.message);
            }
        }
        self.shelf(b)
    }
}

mod cards;
mod foreign;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_cards;

/// Whether the file at PATH is one of the language of ROW, of the rows ALL: an ending that two share, one of them
/// leaving folders, is one row's by the file's folder ([`skald::builtin::claimant`]).
fn is_of(row: &Row, all: &[&Row], path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    if row.names.iter().any(|n| n == name) {
        return true;
    }
    let Some((stem, end)) = name.rsplit_once('.') else {
        return false;
    };
    let has = |r: &Row| r.endings.iter().any(|e| e == end);
    if stem.is_empty() || !has(row) {
        return false;
    }
    let claims = all.iter().filter(|r| has(r));
    // with no folder left by any of them each one counts the file, as before
    if claims.clone().all(|r| r.leaves.is_empty()) {
        return true;
    }
    let claims = claims.map(|r| (r.id.as_str(), r.leaves.as_slice()));
    skald::builtin::claimant(Path::new(path), claims) == Some(row.id.as_str())
}

#[cfg(test)]
mod claim_tests {
    use super::*;

    #[test]
    fn a_project_is_offered_only_the_rows_that_would_have_its_files() {
        let list = "schema = 1\nnumber = 1\ndate = \"2027-01-01\"\n[[extension]]\nid = \"query\"\n\
                    endings = [\"scm\"]\n[[extension]]\nid = \"scheme\"\nendings = [\"scm\", \"sld\"]\n\
                    leaves = [\"queries\"]\n";
        let list = skald::list::read(list.as_bytes()).unwrap();
        let all: Vec<&Row> = list.rows.iter().collect();
        let offered = |files: &[&str]| -> Vec<&str> {
            let has = |r: &&&Row| files.iter().any(|f| is_of(r, &all, f));
            all.iter().filter(has).map(|r| r.id.as_str()).collect()
        };
        assert_eq!(offered(&["p/queries/highlights.scm"]), ["query"]);
        assert_eq!(offered(&["src/a.scm", "lib/queries/b.sld"]), ["scheme"]);
        assert_eq!(
            offered(&["src/a.scm", "queries/b.scm"]),
            ["query", "scheme"]
        );
        // alone, the one that leaves folders has them too
        assert!(is_of(all[1], &all[1..], "queries/b.scm"));
    }
}
