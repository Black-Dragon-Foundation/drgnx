//! The grammars the hub parses with (language packs Task 6a): the libraries the pack job built, found through the lock
//! (`[[grammars]]`), checked against its `lib_sha256` and loaded into a [`Grammars`] value its owner holds. A `Language`,
//! a `Tree` or a compiled `Query` points into a library, so a library stays open while any [`Loaded`] of it is held
//! and closes after the last one drops.
//!
//! A grammar that is not built, does not match the lock or does not load is a [`Missing`] naming the typed reason; the
//! caller reads the file as text. Nothing here crashes or blocks. A grammar built later is found by loading a new set
//! (the hub's `search.packs_reload`).

use std::fmt;
use std::path::{Path, PathBuf};

use tree_sitter::Language;

use crate::job::{LIB_EXT, file_sha256, load};

/// The lowest ABI the hub parses with (the editor's own floor: Emacs 31's pins are ABI 14).
pub const MIN_ABI: usize = 14;

/// A grammar the lock names at a shipped pin: where its library is and the hash the lock holds. Its fields are private, so
/// only this module makes one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    name: String,
    lib: PathBuf,
    sha256: String,
}

impl Entry {
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn lib(&self) -> &Path {
        &self.lib
    }

    pub fn sha256(&self) -> &str {
        &self.sha256
    }

    /// An entry of any library, for tests.
    #[cfg(feature = "test-support")]
    pub fn for_tests(name: &str, lib: PathBuf, sha256: &str) -> Entry {
        Entry {
            name: name.into(),
            lib,
            sha256: sha256.into(),
        }
    }
}

/// Why a grammar is not available.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Missing {
    pub name: String,
    pub why: MissingWhy,
}

/// The reason, typed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MissingWhy {
    /// The lock does not name the grammar.
    NotInLock,
    /// The library file is not there.
    NoFile(PathBuf),
    /// The library's hash is not the lock's.
    Hash { got: String, want: String },
    /// The library did not load (or its hash could not be read).
    Load(String),
    /// Its ABI is below [`MIN_ABI`].
    Abi(usize),
    /// The lock names a pin that is not one of the shipped ones, so this process does not open the library.
    NotShipped,
}

impl fmt::Display for MissingWhy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MissingWhy::NotInLock => write!(f, "the lock does not name it"),
            MissingWhy::NoFile(p) => write!(f, "{} does not exist", p.display()),
            MissingWhy::Hash { got, want } => {
                write!(f, "the library's hash is {got}, the lock's is {want}")
            }
            MissingWhy::Load(e) => write!(f, "{e}"),
            MissingWhy::Abi(abi) => write!(f, "its ABI is {abi}, the lowest is {MIN_ABI}"),
            MissingWhy::NotShipped => write!(
                f,
                "this drgnx does not ship that pin; install the pack again"
            ),
        }
    }
}

impl Missing {
    /// The reason as a sentence.
    pub fn reason(&self) -> String {
        self.why.to_string()
    }
}

impl fmt::Display for Missing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "grammar {} is not built: {}", self.name, self.why)
    }
}

impl std::error::Error for Missing {}

/// A grammar's language with the library it points into: the language drops first (field order), the library after,
/// so nothing built from either (a tree, a query) outlives the library while an `Arc<Loaded>` is held.
pub struct Loaded {
    language: Language,
    sha256: String,
    _lib: libloading::Library,
}

impl Loaded {
    pub fn language(&self) -> &Language {
        &self.language
    }

    /// The library's hash, as the lock names it and as checked.
    pub fn sha256(&self) -> &str {
        &self.sha256
    }
}

/// The lock file and the `grammars/` folder that the editor and the hub parse with, under the user's CONFIG_DIR and
/// DATA_DIR: the config's lock and the data's `grammars/`. In a test build (feature `test-grammars`), `DRGNX_PACK_LOCK`
/// and `DRGNX_PACK_GRAMMARS`, when both are set, name the libraries that a test run built beforehand
/// (`test/packs/hub-grammars.sh`).
pub fn grammar_paths(config_dir: &Path, data_dir: &Path) -> (PathBuf, PathBuf) {
    #[cfg(feature = "test-grammars")]
    {
        if let (Some(lock), Some(grammars)) = (
            stig::var_os("DRGNX_PACK_LOCK"),
            stig::var_os("DRGNX_PACK_GRAMMARS"),
        ) {
            return (PathBuf::from(lock), PathBuf::from(grammars));
        }
    }
    (
        config_dir.join(crate::lock::FILE),
        data_dir.join("grammars"),
    )
}

/// The grammars one parser set uses, each loaded (or the reason it is not) when the set was made. Owned by whoever
/// holds it; its libraries close when the last [`Loaded`] of one is dropped.
#[derive(Default)]
pub struct Grammars {
    loaded: std::collections::BTreeMap<String, Result<std::sync::Arc<Loaded>, Missing>>,
}

impl Grammars {
    /// ENTRIES, each checked against its hash and loaded now, on this thread. Only [`rows`] makes entries, so no caller
    /// outside this module puts a library of another person into this process.
    fn load(b: &saman::Blocking, entries: Vec<Entry>) -> Grammars {
        Grammars {
            loaded: entries
                .into_iter()
                .map(|e| (e.name.clone(), load_entry(b, &e).map(std::sync::Arc::new)))
                .collect(),
        }
    }

    /// ENTRIES loaded, for tests that build a grammar of their own.
    #[cfg(feature = "test-support")]
    pub fn load_for_tests(b: &saman::Blocking, entries: Vec<Entry>) -> Grammars {
        Grammars::load(b, entries)
    }

    /// The lock in LOCK_FILE and the libraries under GRAMMARS, loaded. A lock that is missing names none. A grammar that
    /// is not one of the shipped pins is not opened: it is [`MissingWhy::NotShipped`].
    pub fn load_lock(
        b2: &saman::Blocking,
        lock_file: &Path,
        grammars: &Path,
    ) -> villa::Result<Grammars> {
        let (entries, refused) = match eitri::fs::read(b2, lock_file) {
            Ok(b) => rows(&b, grammars)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (Vec::new(), Vec::new()),
            Err(e) => return Err(villa::Error::io(format!("{}: {e}", lock_file.display()))),
        };
        let mut set = Grammars::load(b2, entries);
        for m in refused {
            set.loaded.insert(m.name.clone(), Err(m));
        }
        Ok(set)
    }

    /// The grammar NAME (`rust`, `tsx`), or why it is not there.
    pub fn get(&self, name: &str) -> Result<std::sync::Arc<Loaded>, Missing> {
        match self.loaded.get(name) {
            Some(r) => r.clone(),
            None => Err(Missing {
                name: name.into(),
                why: MissingWhy::NotInLock,
            }),
        }
    }

    /// Every grammar the lock names and whether it is available: for the doctor.
    pub fn status(&self) -> Vec<(String, Result<(), Missing>)> {
        self.loaded
            .iter()
            .map(|(n, r)| (n.clone(), r.clone().map(|_| ())))
            .collect()
    }

    /// The names of the grammars the lock names, in order.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.loaded.keys().map(String::as_str)
    }
}

fn load_entry(b: &saman::Blocking, entry: &Entry) -> Result<Loaded, Missing> {
    let missing = |why: MissingWhy| Missing {
        name: entry.name.clone(),
        why,
    };
    if !eitri::fs::is_file(b, &entry.lib) {
        return Err(missing(MissingWhy::NoFile(entry.lib.clone())));
    }
    let got = file_sha256(b, &entry.lib).map_err(|e| missing(MissingWhy::Load(e.to_string())))?;
    if got != entry.sha256 {
        return Err(missing(MissingWhy::Hash {
            got,
            want: entry.sha256.clone(),
        }));
    }
    let (library, language) =
        load(&entry.lib, &entry.name).map_err(|e| missing(MissingWhy::Load(e.to_string())))?;
    if language.abi_version() < MIN_ABI {
        return Err(missing(MissingWhy::Abi(language.abi_version())));
    }
    Ok(Loaded {
        language,
        sha256: got,
        _lib: library,
    })
}

/// Where the library of the grammar NAME at COMMIT lies under GRAMMARS
/// (`<data>/grammars/NAME/COMMIT/libtree-sitter-NAME.so`).
pub fn lib_path(grammars: &Path, name: &str, commit: &str) -> PathBuf {
    grammars
        .join(name)
        .join(commit)
        .join(format!("libtree-sitter-{name}.{LIB_EXT}"))
}

fn entry(grammars: &Path, g: crate::lock::LockGrammar) -> Entry {
    Entry {
        lib: lib_path(grammars, &g.name, &g.commit),
        name: g.name,
        sha256: g.lib_sha256,
    }
}

/// The grammars of the lock LOCK (`crate::lock`, its `[[grammars]]`) that this binary may open, with the libraries in
/// GRAMMARS, and the ones it may not: a pin that is not one of the shipped ones ([`crate::builtin::ships`]) is a library
/// of another person, and only a sandboxed child opens one.
fn rows(lock: &[u8], grammars: &Path) -> villa::Result<(Vec<Entry>, Vec<Missing>)> {
    let (ours, others): (Vec<_>, Vec<_>) = crate::lock::read(lock)?
        .grammars
        .into_iter()
        .partition(|g| crate::builtin::ships(&g.name, &g.commit));
    Ok((
        ours.into_iter().map(|g| entry(grammars, g)).collect(),
        others
            .into_iter()
            .map(|g| Missing {
                name: g.name,
                why: MissingWhy::NotShipped,
            })
            .collect(),
    ))
}

/// The entries of the lock LOCK that this binary may open. A lock with no grammars names none.
pub fn from_lock(lock: &[u8], grammars: &Path) -> villa::Result<Vec<Entry>> {
    Ok(rows(lock, grammars)?.0)
}

/// Every row of the lock LOCK as an entry, shipped or not: for tests that build a grammar of their own.
#[cfg(feature = "test-support")]
pub fn entries_for_tests(lock: &[u8], grammars: &Path) -> villa::Result<Vec<Entry>> {
    Ok(crate::lock::read(lock)?
        .grammars
        .into_iter()
        .map(|g| entry(grammars, g))
        .collect())
}

/// The format of `packs/active.toml` this crate reads.
const ACTIVE_SCHEMA: i64 = 1;

/// `packs/active.toml`: `schema = 1` and one `[[packs]]` per active pack.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ActiveFile {
    schema: i64,
    #[serde(default)]
    packs: Vec<ActiveRow>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ActiveRow {
    name: String,
    manifest: PathBuf,
    #[serde(default)]
    grammars: Vec<ActiveGrammar>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ActiveGrammar {
    lang: String,
    dir: PathBuf,
}

/// A pack `active.toml` names: its manifest file and the folders of its grammars that are built.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActivePack {
    pub name: String,
    pub manifest: PathBuf,
    /// `(LANG, DIR)`: the folder `<data>/grammars/LANG/COMMIT/` holding the library.
    pub grammars: Vec<(String, PathBuf)>,
}

/// The packs of a `packs/active.toml`, in its order. A file of another schema, a pack with no manifest and a key the
/// file does not have are refused.
pub fn active_from(active: &[u8]) -> villa::Result<Vec<ActivePack>> {
    let unread = |why: String| {
        villa::Error::invalid("packs/active.toml could not be read.").with_detail(why)
    };
    let text = std::str::from_utf8(active).map_err(|e| unread(e.to_string()))?;
    let file: ActiveFile = toml::from_str(text).map_err(|e| unread(e.to_string()))?;
    if file.schema != ACTIVE_SCHEMA {
        return Err(unread(format!(
            "it has schema {}: this drgnx reads schema {ACTIVE_SCHEMA}",
            file.schema
        )));
    }
    Ok(file
        .packs
        .into_iter()
        .map(|p| ActivePack {
            name: p.name,
            manifest: p.manifest,
            grammars: p.grammars.into_iter().map(|g| (g.lang, g.dir)).collect(),
        })
        .collect())
}

/// The packs the lock says the user removed (`removed_packs`), which an update never installs again. A lock that does
/// not read names none.
pub fn removed_from_lock(lock: &[u8]) -> Vec<String> {
    crate::lock::read(lock)
        .map(|l| l.removed_packs)
        .unwrap_or_default()
}
