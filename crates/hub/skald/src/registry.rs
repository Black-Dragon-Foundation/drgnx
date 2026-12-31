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
    path: PathBuf,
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

    /// The library's file (a parse worker loads it again).
    pub fn path(&self) -> &Path {
        &self.path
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
    /// is not one of the shipped pins is not opened: it is [`MissingWhy::NotShipped`]. A parser of the record of extensions
    /// also opens when the signed list beside its library names its bytes.
    pub fn load_lock(
        b: &saman::Blocking,
        lock_file: &Path,
        grammars: &Path,
    ) -> villa::Result<Grammars> {
        Grammars::load_keyed(b, lock_file, grammars, crate::signature::RELEASE_KEYS)
    }

    /// [`Grammars::load_lock`] with the keys of a test.
    #[cfg(feature = "test-support")]
    pub fn load_signed(
        b: &saman::Blocking,
        lock_file: &Path,
        grammars: &Path,
        keys: &[crate::signature::PublicKey],
    ) -> villa::Result<Grammars> {
        Grammars::load_keyed(b, lock_file, grammars, keys)
    }

    fn load_keyed(
        b2: &saman::Blocking,
        lock_file: &Path,
        grammars: &Path,
        keys: &[crate::signature::PublicKey],
    ) -> villa::Result<Grammars> {
        let (mut entries, mut refused) = match eitri::fs::read(b2, lock_file) {
            Ok(b) => rows(&b, grammars)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (Vec::new(), Vec::new()),
            Err(e) => return Err(villa::Error::io(format!("{}: {e}", lock_file.display()))),
        };
        for parser in of_record(b2, lock_file, grammars, keys) {
            entries.retain(|e| e.name != parser.name);
            refused.retain(|m| m.name != parser.name);
            entries.push(parser);
        }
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
        path: entry.lib.clone(),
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

/// The parsers that the record of extensions beside LOCK_FILE names, which an install from Extensions writes: they
/// come before the rows of the older lock. A shipped pin, as for the lock, or bytes that a signed list names. A record
/// that does not read names none.
fn of_record(
    b: &saman::Blocking,
    lock_file: &Path,
    grammars: &Path,
    keys: &[crate::signature::PublicKey],
) -> Vec<Entry> {
    let Some(config) = lock_file.parent() else {
        return Vec::new();
    };
    let record = match crate::store::read(b, config) {
        Ok(record) => record,
        Err(e) => {
            tracing::warn!("the parsers of the extensions: {e}");
            return Vec::new();
        }
    };
    record
        .extensions
        .into_iter()
        .flat_map(|e| e.parsers)
        .filter(|p| crate::builtin::ships(&p.name, &p.commit) || signed(b, grammars, p, keys))
        .map(|p| Entry {
            lib: lib_path(grammars, &p.name, &p.commit),
            name: p.name,
            sha256: p.lib_sha256,
        })
        .collect()
}

/// Whether the signed list that [`keep_list`] put beside the library of PARSER names its bytes for this computer. The
/// list was not older than the one in use when it was taken; a newer one that came since does not take the parser away.
fn signed(
    b: &saman::Blocking,
    grammars: &Path,
    parser: &crate::store::Parser,
    keys: &[crate::signature::PublicKey],
) -> bool {
    let lib = lib_path(grammars, &parser.name, &parser.commit);
    lib.parent()
        .is_some_and(|beside| names(b, beside, parser, keys))
}

/// Whether the list in the folder AT has a good signature of KEYS and names the bytes of PARSER for this computer.
fn names(
    b: &saman::Blocking,
    at: &Path,
    parser: &crate::store::Parser,
    keys: &[crate::signature::PublicKey],
) -> bool {
    let Some(platform) = crate::store::platform() else {
        return false;
    };
    crate::store::open_list(b, at, keys, crate::list::Seen::default()).is_ok_and(|taken| {
        taken
            .list
            .rows
            .iter()
            .filter_map(|r| r.ready.get(platform))
            .flatten()
            .any(|r| r.grammar == parser.name && r.sha256 == parser.lib_sha256)
    })
}

/// Puts beside the library of PARSER the first signed list of the folders LISTS that names it, for the loader: a pin
/// of a later list is in no text of this release. A parser that no list names has none.
pub fn keep_list(
    b: &saman::Blocking,
    grammars: &Path,
    parser: &crate::store::Parser,
    lists: &[PathBuf],
    keys: &[crate::signature::PublicKey],
) -> villa::Result<()> {
    let lib = lib_path(grammars, &parser.name, &parser.commit);
    let Some(beside) = lib.parent() else {
        return Ok(());
    };
    let Some(from) = lists.iter().find(|at| names(b, at, parser, keys)) else {
        return Ok(());
    };
    for file in [crate::store::LIST, crate::store::SIGNATURE] {
        eitri::fs::copy(b, from.join(file), beside.join(file))
            .map_err(|e| villa::Error::io(format!("{}: {e}", beside.display())))?;
    }
    Ok(())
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

/// The packs the lock says the user removed (`removed_packs`), which an update never installs again. A lock that does
/// not read names none.
pub fn removed_from_lock(lock: &[u8]) -> Vec<String> {
    crate::lock::read(lock)
        .map(|l| l.removed_packs)
        .unwrap_or_default()
}
