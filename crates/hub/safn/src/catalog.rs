//! The catalog in memory: the refresh job's `catalog.json`, the language packs of the user's lock (`drgnx.lock.toml`)
//! and the editor's module table, merged into one list of rows.
//!
//! - [`CatalogFile`] is the file the refresh job writes (docs/develop/extensions.md, "The catalog file"); an unknown key
//!   is ignored, a `version` other than 1 is refused.
//! - The lock is read through its owner, `skald::lock`; only its `[[packs]]` make rows. No Emacs package file is read.
//! - [`Cache`] keeps the last good copy of each source and decides, from an injected [`Files`], which to read again: a
//!   source is read when its `(mtime, size)` is not the one last looked at, so a refresh run from the command line is
//!   seen too and an unchanged file costs a stat.  A source that does not read keeps its last good copy and leaves a
//!   note that `extensions/details` shows.
//! - [`build`] merges the sources into an [`Index`]; a search then runs on an `Arc<Index>` that is never changed.

use runstav::methods::extensions as w;
use serde::Deserialize;
use skald::lock::LockPack;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;
use std::sync::Arc;

/// One archive of the catalog.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct Archive {
    pub name: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub signed: bool,
}

/// A version an archive has.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct Version {
    pub archive: String,
    pub version: String,
}

/// What `package.el` would install.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct Candidate {
    pub archive: String,
    pub version: String,
}

/// What the update plan takes.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct Update {
    pub from: String,
    pub to: String,
}

/// One package of the catalog.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct Pkg {
    pub name: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub keywords: Vec<String>,
    #[serde(default)]
    pub maintainer: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub commit: Option<String>,
    #[serde(default)]
    pub revdesc: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub versions: Vec<Version>,
    #[serde(default)]
    pub candidate: Option<Candidate>,
    #[serde(default)]
    pub update: Option<Update>,
    #[serde(default)]
    pub held: bool,
    #[serde(default)]
    pub downloads: Option<u64>,
}

/// An entry the refresh job could not use.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct Skipped {
    #[serde(default)]
    pub archive: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub why: String,
}

/// `<cache>/extensions/catalog.json`.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct CatalogFile {
    pub version: u32,
    #[serde(default)]
    pub archives: Vec<Archive>,
    #[serde(default)]
    pub packages: Vec<Pkg>,
    #[serde(default)]
    pub skipped: Vec<Skipped>,
}

/// The catalog file as bytes, or why not.
pub fn parse_catalog(bytes: &[u8]) -> villa::Result<CatalogFile> {
    let file: CatalogFile =
        serde_json::from_slice(bytes).map_err(|e| villa::Error::invalid(e.to_string()))?;
    if file.version != 1 {
        return Err(villa::Error::invalid(format!(
            "its version is {}, this hub reads version 1",
            file.version
        )));
    }
    Ok(file)
}

/// What an entry has besides its row, for `extensions/details`.
#[derive(Clone, Debug, Default)]
pub struct Detail {
    pub requires: Vec<w::Requirement>,
    pub maintainer: Option<String>,
    pub url: Option<String>,
    pub commit: Option<String>,
    pub revdesc: Option<String>,
}

/// A row with what a search needs: lower-cased words, computed once when the index is built.
#[derive(Clone, Debug)]
pub struct Entry {
    pub row: w::Row,
    pub keywords: Vec<String>,
    pub detail: Detail,
    pub(crate) lname: String,
    pub(crate) words: Vec<String>,
    pub(crate) lkeywords: Vec<String>,
    pub(crate) lsummary: String,
}

impl Entry {
    pub fn new(row: w::Row, keywords: Vec<String>, detail: Detail) -> Entry {
        let lname = row.name.to_lowercase();
        let words = lname
            .split(|c: char| !c.is_alphanumeric())
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        let lkeywords = keywords.iter().map(|k| k.to_lowercase()).collect();
        let lsummary = row.summary.to_lowercase();
        Entry {
            row,
            keywords,
            detail,
            lname,
            words,
            lkeywords,
            lsummary,
        }
    }

    /// An installed row: a pack the lock records, or a package row in an installed state, whatever its update state.
    pub fn is_installed(&self) -> bool {
        self.row.kind == w::Kind::Pack && self.row.state == w::State::Installed
            || self.row.kind == w::Kind::Package
                && matches!(
                    self.row.state,
                    w::State::Installed | w::State::Update | w::State::Dependency | w::State::Held
                )
    }
}

/// The merged rows; never changed once built.
#[derive(Debug, Default)]
pub struct Index {
    pub entries: Vec<Entry>,
    by_id: HashMap<String, usize>,
    /// What the sources could not give, in the hub's words.
    pub notes: Vec<String>,
}

impl Index {
    pub fn entry(&self, id: &str) -> Option<&Entry> {
        self.by_id.get(id).map(|&i| &self.entries[i])
    }
}

/// Everything [`build`] merges.
#[derive(Default)]
pub struct Inputs<'a> {
    pub catalog: Option<&'a CatalogFile>,
    pub modules: &'a [w::ModuleEntry],
    /// The plugins' rows ([`super::plugins::rows`]).
    pub plugins: &'a [w::Row],
    /// The lock's installed language packs; `None` leaves the built-in packs out of the rows (a catalog test's).
    pub packs: Option<&'a [LockPack]>,
    pub notes: Vec<String>,
}

/// The index of INPUTS.
pub fn build(inputs: Inputs) -> Index {
    let empty = CatalogFile::default();
    let catalog = inputs.catalog.unwrap_or(&empty);
    let archives: HashMap<&str, &Archive> = catalog
        .archives
        .iter()
        .map(|a| (a.name.as_str(), a))
        .collect();
    let cat: HashMap<&str, &Pkg> = catalog
        .packages
        .iter()
        .map(|p| (p.name.as_str(), p))
        .collect();
    let mut module_names: HashMap<&str, Vec<&str>> = HashMap::new();
    for m in inputs.modules {
        for p in &m.packages {
            module_names.entry(p).or_default().push(&m.name);
        }
    }

    // every name some source mentions, once, in a stable order
    let mut names: BTreeSet<&str> = BTreeSet::new();
    names.extend(cat.keys());
    names.extend(module_names.keys());

    let mut entries = Vec::new();
    for name in names {
        let c = cat.get(name).copied();
        let why: Vec<w::Why> = module_names
            .get(name)
            .into_iter()
            .flatten()
            .map(|m| w::Why::Module((*m).to_owned()))
            .collect();
        // a package a module names is missing: no package is installed through the lock
        let state = if !why.is_empty() {
            w::State::Missing
        } else {
            w::State::Available
        };

        let candidate = c.and_then(|c| c.candidate.as_ref());
        let archive = candidate
            .map(|k| k.archive.clone())
            .or_else(|| {
                c.and_then(|c| c.versions.first())
                    .map(|v| v.archive.clone())
            })
            .unwrap_or_default();
        let signed = match archives.get(archive.as_str()) {
            Some(a) if !a.url.starts_with("http") => w::Signed::Local,
            Some(a) if !a.signed => w::Signed::UnsignedArchive,
            Some(_) => w::Signed::SigningArchive,
            None => w::Signed::None,
        };
        let row = w::Row {
            id: format!("pkg:{name}"),
            kind: w::Kind::Package,
            name: name.to_owned(),
            summary: c.map(|c| c.summary.clone()).unwrap_or_default(),
            state,
            source: archive,
            signed,
            version: None,
            latest: candidate.map(|k| k.version.clone()),
            downloads: c.and_then(|c| c.downloads),
            why,
            layers: Vec::new(),
        };
        let detail = Detail {
            requires: Vec::new(),
            maintainer: c.and_then(|c| c.maintainer.clone()),
            url: c.and_then(|c| c.url.clone()),
            commit: c.and_then(|c| c.commit.clone()),
            revdesc: c.and_then(|c| c.revdesc.clone()),
        };
        entries.push(Entry::new(
            row,
            c.map(|c| c.keywords.clone()).unwrap_or_default(),
            detail,
        ));
    }

    for m in inputs.modules {
        let row = w::Row {
            id: format!("module:{}", m.name),
            kind: w::Kind::Module,
            name: m.name.clone(),
            summary: m.doc.lines().next().unwrap_or("").to_owned(),
            state: match m.state {
                w::ModuleState::On => w::State::On,
                w::ModuleState::Off => w::State::Off,
                w::ModuleState::NeedsPackage => w::State::NeedsPackage,
                w::ModuleState::Failed => w::State::Failed,
            },
            source: "module".into(),
            signed: w::Signed::None,
            version: None,
            latest: None,
            downloads: None,
            why: Vec::new(),
            layers: Vec::new(),
        };
        let detail = Detail {
            requires: m
                .packages
                .iter()
                .map(|p| w::Requirement {
                    name: p.clone(),
                    version: None,
                })
                .collect(),
            ..Detail::default()
        };
        entries.push(Entry::new(row, m.flags.clone(), detail));
    }

    // The packages drgnx itself provides and activates: one row per package the modules that are on name.
    let mut bundled: BTreeMap<&str, (String, Vec<&str>)> = BTreeMap::new();
    for m in inputs
        .modules
        .iter()
        .filter(|m| m.state == w::ModuleState::On)
    {
        for p in &m.packages {
            let held = bundled.entry(p.as_str()).or_default();
            if held.0.is_empty() {
                held.0 = m
                    .summaries
                    .iter()
                    .find(|s| s.first() == Some(p))
                    .and_then(|s| s.get(1).cloned())
                    .unwrap_or_default();
            }
            held.1.push(m.name.as_str());
        }
    }
    for (name, (summary, modules)) in bundled {
        let row = w::Row {
            id: format!("bundled:{name}"),
            kind: w::Kind::Package,
            name: name.to_owned(),
            summary,
            state: w::State::BuiltIn,
            source: "drgnx".into(),
            signed: w::Signed::None,
            version: None,
            latest: None,
            downloads: None,
            why: modules
                .iter()
                .map(|m| w::Why::Module((*m).to_owned()))
                .collect(),
            layers: Vec::new(),
        };
        entries.push(Entry::new(row, Vec::new(), Detail::default()));
    }

    for row in inputs.plugins {
        entries.push(Entry::new(row.clone(), Vec::new(), Detail::default()));
    }

    if let Some(locked) = inputs.packs {
        for (row, keywords, detail) in super::packs::rows(locked) {
            entries.push(Entry::new(row, keywords, detail));
        }
    }

    let by_id = entries
        .iter()
        .enumerate()
        .map(|(i, e)| (e.row.id.clone(), i))
        .collect();
    let mut notes = inputs.notes;
    if inputs.catalog.is_none() {
        notes.push("there is no catalog yet: the refresh job has not run".into());
    } else if !catalog.skipped.is_empty() {
        notes.push(format!(
            "the refresh skipped {} entries it could not use",
            catalog.skipped.len()
        ));
    }
    Index {
        entries,
        by_id,
        notes,
    }
}

/// A file the cache reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Src {
    Catalog,
    Lock,
}

impl Src {
    pub const ALL: [Src; 2] = [Src::Catalog, Src::Lock];

    /// The most it reads.
    pub fn max(self) -> usize {
        match self {
            Src::Catalog => 64 << 20,
            Src::Lock => 8 << 20,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Src::Catalog => "the catalog",
            Src::Lock => "the lock",
        }
    }
}

/// When a file last changed and how big it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sig {
    pub mtime_ns: u128,
    pub size: u64,
}

/// The files the cache looks at, injected so a test counts the reads.
pub trait Files {
    /// The file's signature; none when it is not there.
    fn stat(&self, b: &saman::Blocking, src: Src) -> Option<Sig>;
    fn read(&self, b: &saman::Blocking, src: Src) -> io::Result<Vec<u8>>;
}

/// The last good copy of each source and the index built from them.
#[derive(Default)]
pub struct Cache {
    seen: HashMap<Src, Option<Sig>>,
    catalog: Option<CatalogFile>,
    modules: Vec<w::ModuleEntry>,
    plugins: Vec<w::Row>,
    pack_locks: Vec<LockPack>,
    show_packs: bool,
    notes: HashMap<Src, String>,
    index: Arc<Index>,
    dirty: bool,
    /// How many times a source was read (a test counts them).
    pub reads: u32,
}

impl Cache {
    /// Whether the built-in language packs are rows (the hub says yes at start; a catalog test leaves them out).
    pub fn show_packs(&mut self, on: bool) {
        self.show_packs = on;
        self.dirty = true;
    }

    /// The editor's module table replaces the last one.
    pub fn set_modules(&mut self, modules: Vec<w::ModuleEntry>) {
        self.modules = modules;
        self.dirty = true;
    }

    /// The hub's plugins as rows replace the last ones; the index is built again only when they differ.
    pub fn set_plugins(&mut self, plugins: Vec<w::Row>) {
        if self.plugins != plugins {
            self.plugins = plugins;
            self.dirty = true;
        }
    }

    /// Looks at every source, reads the ones that changed and returns the index.  A source that is gone is empty; one
    /// that does not read keeps its last good copy and leaves a note. The three steps ([`Cache::look`],
    /// [`Cache::changed`], [`Cache::take`]) run here one after the other; a cache that other callers use runs them
    /// through [`Cache::refresh_shared`], which keeps the files' I/O out of the lock.
    pub fn refresh(&mut self, b2: &saman::Blocking, files: &dyn Files) -> Arc<Index> {
        let seen = Cache::look(b2, files);
        let read = self
            .changed(&seen)
            .into_iter()
            .map(|src| (src, files.read(b2, src)))
            .collect();
        self.take(seen, read)
    }

    /// The signature of every source now: the stat of each file, with no cache and no lock.
    pub fn look(b2: &saman::Blocking, files: &dyn Files) -> Vec<(Src, Option<Sig>)> {
        Src::ALL.iter().map(|s| (*s, files.stat(b2, *s))).collect()
    }

    /// The sources of SEEN that are there and changed since the last look: the ones to read.
    pub fn changed(&self, seen: &[(Src, Option<Sig>)]) -> Vec<Src> {
        seen.iter()
            .filter(|(src, now)| now.is_some() && self.seen.get(src) != Some(now))
            .map(|(src, _)| *src)
            .collect()
    }

    /// [`Cache::refresh`] for a cache in a lock that other callers use. A refresh is one step at a time (STEP); CACHE is
    /// locked for a look at its state and for the change, never across a stat or a read of a file.
    pub fn refresh_shared(
        cache: &std::sync::Mutex<Cache>,
        step: &saman::Serial,
        b2: &saman::Blocking,
        files: &dyn Files,
    ) -> Arc<Index> {
        let _turn = step.enter(b2);
        let seen = Cache::look(b2, files);
        let wants = saman::lock(cache).changed(&seen);
        let read = wants
            .into_iter()
            .map(|src| (src, files.read(b2, src)))
            .collect();
        saman::lock(cache).take(seen, read)
    }

    /// The change a look and its reads make: SEEN is what [`Cache::look`] found, READ the bytes of the sources
    /// [`Cache::changed`] named. A source that is gone is empty; one that does not read keeps its last good copy and
    /// leaves a note. The index it returns is built again only when something changed.
    pub fn take(
        &mut self,
        seen: Vec<(Src, Option<Sig>)>,
        mut read: HashMap<Src, io::Result<Vec<u8>>>,
    ) -> Arc<Index> {
        for (src, now) in seen {
            if self.seen.get(&src) == Some(&now) {
                continue;
            }
            let got = read.remove(&src).filter(|_| now.is_some());
            if now.is_some() && got.is_none() {
                // not asked for: it came after the look that named the reads, and the next look finds it changed
                continue;
            }
            self.seen.insert(src, now);
            self.dirty = true;
            let Some(got) = got else {
                self.notes.remove(&src);
                match src {
                    Src::Catalog => self.catalog = None,
                    Src::Lock => self.pack_locks.clear(),
                }
                continue;
            };
            self.reads += 1;
            let loaded = got
                .map_err(|e| villa::Error::io(e.to_string()))
                .and_then(|b| match src {
                    Src::Catalog => parse_catalog(&b).map(|c| self.catalog = Some(c)),
                    Src::Lock => skald::lock::read(&b).map(|l| self.pack_locks = l.packs),
                });
            match loaded {
                Ok(()) => {
                    self.notes.remove(&src);
                }
                Err(e) => {
                    self.notes.insert(
                        src,
                        format!(
                            "{} was not read ({}); the last good copy is kept",
                            src.label(),
                            e.message()
                        ),
                    );
                }
            }
        }
        if self.dirty {
            self.dirty = false;
            let mut notes: Vec<String> = Src::ALL
                .iter()
                .filter_map(|s| self.notes.get(s).cloned())
                .collect();
            notes.sort();
            self.index = Arc::new(build(Inputs {
                catalog: self.catalog.as_ref(),
                modules: &self.modules,
                plugins: &self.plugins,
                packs: self.show_packs.then_some(&self.pack_locks[..]),
                notes,
            }));
        }
        self.index.clone()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::rank;
    use skuld::{Bound, Partial, every_order};
    use std::cell::{Cell, RefCell};

    const CATALOG: &str = include_str!("../../../../test/fixtures/extensions/catalog.json");
    const LOCK: &str = "schema = 1\n\n[[packs]]\nname = \"python\"\nwanted = true\n";

    /// Files held in memory: a write bumps the signature, and every read is counted.
    #[derive(Default)]
    struct Fake {
        files: RefCell<HashMap<Src, (Sig, Vec<u8>)>>,
        reads: Cell<u32>,
        tick: Cell<u128>,
    }

    impl Fake {
        fn put(&self, src: Src, text: &str) {
            self.tick.set(self.tick.get() + 1);
            let sig = Sig {
                mtime_ns: self.tick.get(),
                size: text.len() as u64,
            };
            self.files
                .borrow_mut()
                .insert(src, (sig, text.as_bytes().to_vec()));
        }

        fn fixtures() -> Fake {
            let f = Fake::default();
            f.put(Src::Catalog, CATALOG);
            f.put(Src::Lock, LOCK);
            f
        }
    }

    impl Files for Fake {
        fn stat(&self, _b: &saman::Blocking, src: Src) -> Option<Sig> {
            self.files.borrow().get(&src).map(|(s, _)| *s)
        }
        fn read(&self, _b2: &saman::Blocking, src: Src) -> io::Result<Vec<u8>> {
            self.reads.set(self.reads.get() + 1);
            self.files
                .borrow()
                .get(&src)
                .map(|(_, b)| b.clone())
                .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
        }
    }

    /// Files that two threads may ask: it counts the looks and the reads, and its first read is held until the second
    /// caller has looked too (or a bound of spins passes: a caller that must wait for the first ends the hold).
    #[derive(Default)]
    struct Shared {
        looks: std::sync::atomic::AtomicU32,
        reads: std::sync::atomic::AtomicU32,
    }

    impl Files for Shared {
        fn stat(&self, _b: &saman::Blocking, src: Src) -> Option<Sig> {
            self.looks.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Some(Sig {
                mtime_ns: 1,
                size: src as u64,
            })
        }
        fn read(&self, _b: &saman::Blocking, _src: Src) -> io::Result<Vec<u8>> {
            use std::sync::atomic::Ordering::SeqCst;
            if self.reads.fetch_add(1, SeqCst) == 0 {
                for _ in 0..5_000_000 {
                    if self.looks.load(SeqCst) >= 2 * Src::ALL.len() as u32 {
                        break;
                    }
                    std::hint::spin_loop();
                }
            }
            Ok(b"{}".to_vec())
        }
    }

    // two refreshes at once read each changed source once: the second finds the first's look in the cache
    #[test]
    fn two_refreshes_at_once_read_a_changed_file_once() {
        saman::entry(|b| {
            let cache = Arc::new(std::sync::Mutex::new(Cache::default()));
            let files = Arc::new(Shared::default());
            let step = Arc::new(saman::Serial::new());
            let callers: Vec<_> = (0..2)
                .map(|_| {
                    let (cache, files, step) =
                        (Arc::clone(&cache), Arc::clone(&files), Arc::clone(&step));
                    saman::spawn_thread("catalog-refresh", move |b| {
                        Cache::refresh_shared(&cache, &step, b, &*files);
                    })
                    .unwrap()
                })
                .collect();
            for c in callers {
                saman::join(b, c).expect("a refresh ends");
            }
            assert_eq!(
                files.reads.load(std::sync::atomic::Ordering::SeqCst),
                Src::ALL.len() as u32,
                "each source was read once"
            );
        })
        .unwrap();
    }

    fn module(name: &str, packages: &[&str]) -> w::ModuleEntry {
        w::ModuleEntry {
            name: name.into(),
            doc: format!("The {name} module.\nMore."),
            packages: packages.iter().map(|s| s.to_string()).collect(),
            flags: Vec::new(),
            summaries: Default::default(),
            state: w::ModuleState::On,
        }
    }

    fn fixture_index(b: &saman::Blocking) -> Arc<Index> {
        let files = Fake::fixtures();
        let mut cache = Cache::default();
        cache.set_modules(vec![module("git", &["magit"])]);
        cache.refresh(b, &files)
    }

    fn row<'a>(i: &'a Index, id: &str) -> &'a w::Row {
        &i.entry(id).unwrap_or_else(|| panic!("no row {id}")).row
    }

    // pattern D
    #[test]
    fn a_package_a_module_that_is_on_names_is_a_bundled_row() {
        saman::entry(|b| {
            let files = Fake::fixtures();
            let mut cache = Cache::default();
            let mut on = module("tools/git", &["magit", "forge"]);
            on.summaries
                .push(vec!["magit".into(), "A Git porcelain".into()]);
            let mut also = module("tools/search", &["magit"]);
            also.summaries.push(vec!["magit".into(), "ignored".into()]);
            let off = w::ModuleEntry {
                state: w::ModuleState::Off,
                ..module("lang/off", &["only-when-on"])
            };
            cache.set_modules(vec![on, also, off]);
            let i = cache.refresh(b, &files);
            let m = row(&i, "bundled:magit");
            assert_eq!(m.state, w::State::BuiltIn);
            assert_eq!(m.source, "drgnx");
            assert_eq!(m.summary, "A Git porcelain");
            assert_eq!(
                m.why,
                vec![
                    w::Why::Module("tools/git".into()),
                    w::Why::Module("tools/search".into())
                ]
            );
            assert!(i.entry("bundled:forge").is_some());
            assert!(
                i.entry("bundled:only-when-on").is_none(),
                "a module that is off provides nothing"
            );
            // the bundled filter keeps those rows and no other
            let f = w::Filters {
                bundled: true,
                ..Default::default()
            };
            let ids: Vec<&str> =
                super::super::rank::search(&i.entries, "", &f, None, w::Sort::Name)
                    .into_iter()
                    .map(|n| i.entries[n].row.id.as_str())
                    .collect();
            assert_eq!(ids, ["bundled:forge", "bundled:magit"]);
            // the search box reaches them by name
            let f = w::Filters::default();
            let hit = super::super::rank::search(&i.entries, "forge", &f, None, w::Sort::Relevance);
            assert!(hit.iter().any(|&n| i.entries[n].row.id == "bundled:forge"));
        })
        .unwrap();
    }

    // pattern D
    #[test]
    fn signed_follows_the_archive() {
        saman::entry(|b| {
            let i = fixture_index(b);
            // an archive that signs is a signing archive (no package is installed through the lock)
            assert_eq!(row(&i, "pkg:with-editor").signed, w::Signed::SigningArchive);
            assert_eq!(
                serde_json::to_value(row(&i, "pkg:dash").signed).unwrap(),
                "signing-archive"
            );
            // MELPA does not sign, a directory archive is local
            assert_eq!(row(&i, "pkg:magit").signed, w::Signed::UnsignedArchive);
            assert_eq!(row(&i, "pkg:in-a-directory").signed, w::Signed::Local);
        })
        .unwrap();
    }

    // pattern D
    #[test]
    fn a_package_a_module_names_is_missing_and_the_rest_available() {
        saman::entry(|b| {
            let i = fixture_index(b);
            assert_eq!(row(&i, "pkg:magit").why, vec![w::Why::Module("git".into())]);
            assert_eq!(row(&i, "pkg:magit").state, w::State::Missing);
            assert_eq!(row(&i, "pkg:magit-todos").state, w::State::Available);
            assert!(row(&i, "pkg:magit-todos").why.is_empty());
        })
        .unwrap();
    }

    // pattern D
    #[test]
    fn the_catalog_gives_the_latest_version_and_the_downloads() {
        saman::entry(|b| {
            let i = fixture_index(b);
            // the version an install would take
            assert_eq!(
                row(&i, "pkg:magit-todos").latest.as_deref(),
                Some("20260901.100")
            );
            assert_eq!(row(&i, "pkg:magit").downloads, Some(4212345));
            assert_eq!(row(&i, "module:git").state, w::State::On);
            assert_eq!(row(&i, "module:git").summary, "The git module.");
        })
        .unwrap();
    }

    // pattern D
    #[test]
    fn a_changed_file_is_read_again_and_an_unchanged_one_is_not() {
        saman::entry(|b| {
            let files = Fake::fixtures();
            let mut cache = Cache::default();
            cache.show_packs(true);
            let first = cache.refresh(b, &files);
            assert_eq!(files.reads.get(), 2);
            let second = cache.refresh(b, &files);
            assert_eq!(files.reads.get(), 2, "nothing changed: a stat, no read");
            assert!(Arc::ptr_eq(&first, &second), "the same index is handed out");
            files.put(Src::Lock, "schema = 1\n");
            let third = cache.refresh(b, &files);
            assert_eq!(files.reads.get(), 3, "only the changed file is read");
            assert_eq!(row(&third, "pack:python").state, w::State::Available);
        })
        .unwrap();
    }

    fn catalog_of(generation: u32) -> String {
        let packages: Vec<_> = (0..=generation)
            .map(|n| {
                serde_json::json!({"name": format!("p{n}"), "summary": format!("gen {generation}")})
            })
            .collect();
        serde_json::json!({"version": 1, "packages": packages}).to_string()
    }

    skuld::events!(Ev { Publish, Call });

    #[derive(Clone, Debug)]
    enum Ev {
        Publish(u32),
        Call,
    }

    /// A catalog written by the refresh job and calls that read it: one cache, one set of files.
    struct Shell {
        files: Fake,
        cache: Cache,
        seen: Vec<(u32, Vec<String>)>,
    }

    impl skuld::Core for Shell {
        type Event = Ev;
        fn step(&mut self, b: &saman::Blocking, ev: Ev) -> Vec<Ev> {
            match ev {
                Ev::Publish(n) => self.files.put(Src::Catalog, &catalog_of(n)),
                Ev::Call => {
                    let index = self.cache.refresh(b, &self.files);
                    let hits = rank::search(
                        &index.entries,
                        "",
                        &w::Filters::default(),
                        None,
                        w::Sort::Name,
                    );
                    let summaries = hits
                        .iter()
                        .map(|&i| index.entries[i].row.summary.clone())
                        .collect();
                    self.seen.push((hits.len() as u32, summaries));
                }
            }
            Vec::new()
        }
    }

    // pattern A: the refresh job's write against the calls, in every order
    #[test]
    fn every_order_reload_and_search_see_one_whole_catalog() {
        let mut p = Partial::new();
        p.source("job", vec![Ev::Publish(1), Ev::Publish(2)]);
        p.source("calls", vec![Ev::Call, Ev::Call, Ev::Call]);
        saman::entry(|b| {
            every_order(
                b,
                &p,
                Bound::default(),
                || {
                    let files = Fake::default();
                    files.put(Src::Catalog, &catalog_of(0));
                    Shell {
                        files,
                        cache: Cache::default(),
                        seen: Vec::new(),
                    }
                },
                |shell, _| {
                    let mut last = 0;
                    for (count, summaries) in &shell.seen {
                        let generation = count - 1;
                        if summaries.iter().any(|s| *s != format!("gen {generation}")) {
                            return Err(format!("a mixed catalog: {summaries:?}"));
                        }
                        if generation < last {
                            return Err("a call saw an older catalog than the one before".into());
                        }
                        last = generation;
                    }
                    Ok(())
                },
            )
        })
        .expect("the test thread takes the token");
    }

    // pattern D
    #[test]
    fn a_bad_catalog_keeps_the_last_good_one() {
        saman::entry(|b| {
            let files = Fake::fixtures();
            let mut cache = Cache::default();
            let good = cache.refresh(b, &files);
            let before = good.entries.len();
            files.put(Src::Catalog, &CATALOG[..CATALOG.len() / 2]);
            let kept = cache.refresh(b, &files);
            assert_eq!(kept.entries.len(), before, "the previous rows");
            assert!(
                kept.notes.iter().any(|n| n.contains("the catalog")),
                "a status line: {:?}",
                kept.notes
            );
            // and the next good one replaces it, the note gone
            files.put(Src::Catalog, CATALOG);
            let again = cache.refresh(b, &files);
            assert!(again.notes.iter().all(|n| !n.contains("the catalog")));
        })
        .unwrap();
    }

    // pattern D
    #[test]
    fn a_catalog_of_another_version_is_refused() {
        saman::entry(|b| {
            let files = Fake::fixtures();
            let mut cache = Cache::default();
            cache.refresh(b, &files);
            files.put(Src::Catalog, "{\"version\": 2, \"packages\": []}");
            let kept = cache.refresh(b, &files);
            assert!(row(&kept, "pkg:magit").summary.contains("porcelain"));
            assert!(kept.notes.iter().any(|n| n.contains("version")));
        })
        .unwrap();
    }

    // pattern D: the sources are the catalog and the TOML lock's packs; no Emacs package file is read
    #[test]
    fn the_catalog_has_no_emacs_package_source() {
        assert_eq!(&Src::ALL[..], &[Src::Catalog, Src::Lock][..]);
        saman::entry(|b| {
            let files = Fake::default();
            files.put(Src::Catalog, CATALOG);
            files.put(
                Src::Lock,
                "schema = 1\n\n[[packs]]\nname = \"python\"\nwanted = true\n",
            );
            let mut cache = Cache::default();
            cache.show_packs(true);
            let i = cache.refresh(b, &files);
            // every source was read: the one note is the fixture catalog's own skipped entry (`odd`)
            assert_eq!(
                i.notes,
                vec!["the refresh skipped 1 entries it could not use".to_string()]
            );
            assert_eq!(row(&i, "pack:python").state, w::State::Installed);
            assert_eq!(row(&i, "pack:python").why, vec![w::Why::You]);
            assert_eq!(row(&i, "pkg:magit").state, w::State::Available);
        })
        .unwrap();
    }
}
