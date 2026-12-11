//! The grammars the hub parses with (language packs Task 6a): the libraries the pack job built, found through the lock
//! (`:grammars`), checked against its `:lib-sha256` and loaded into a [`Grammars`] value its owner holds. A `Language`,
//! a `Tree` or a compiled `Query` points into a library, so a library stays open while any [`Loaded`] of it is held
//! and closes after the last one drops.
//!
//! A grammar that is not built, does not match the lock or does not load is a [`Missing`] naming the typed reason; the
//! caller reads the file as text. Nothing here crashes or blocks. A grammar built later is found by loading a new set
//! (the hub's `search.packs_reload`).

use std::fmt;
use std::path::{Path, PathBuf};

use huginn::read::{Limits, read_all};
use huginn::value::{Datum, Node};
use tree_sitter::Language;

use crate::job::{LIB_EXT, file_sha256, load};

/// The lowest ABI the hub parses with (the editor's own floor: Emacs 31's pins are ABI 14).
pub const MIN_ABI: usize = 14;

/// A grammar the lock names: where its library is and the hash the lock holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub lib: PathBuf,
    pub sha256: String,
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

/// The grammars one parser set uses, each loaded (or the reason it is not) when the set was made. Owned by whoever
/// holds it; its libraries close when the last [`Loaded`] of one is dropped.
#[derive(Default)]
pub struct Grammars {
    loaded: std::collections::BTreeMap<String, Result<std::sync::Arc<Loaded>, Missing>>,
}

impl Grammars {
    /// ENTRIES, each checked against its hash and loaded now, on this thread.
    pub fn load(b: &saman::Blocking, entries: Vec<Entry>) -> Grammars {
        Grammars {
            loaded: entries
                .into_iter()
                .map(|e| (e.name.clone(), load_entry(b, &e).map(std::sync::Arc::new)))
                .collect(),
        }
    }

    /// The lock in LOCK_FILE and the libraries under GRAMMARS, loaded. A lock that is missing names none.
    pub fn load_lock(
        b2: &saman::Blocking,
        lock_file: &Path,
        grammars: &Path,
    ) -> villa::Result<Grammars> {
        let entries = match eitri::fs::read(b2, lock_file) {
            Ok(b) => from_lock(&b, grammars)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(villa::Error::io(format!("{}: {e}", lock_file.display()))),
        };
        Ok(Grammars::load(b2, entries))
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

fn text(n: &Node) -> Option<&str> {
    match &n.datum {
        Datum::Sym(s) | Datum::Str(s) => Some(s),
        _ => None,
    }
}

fn items(n: &Node) -> Option<&[Node]> {
    match &n.datum {
        Datum::List(v) => Some(v),
        Datum::Sym(s) if s == "nil" => Some(&[]),
        _ => None,
    }
}

fn plist_get<'a>(items: &'a [Node], key: &str) -> Option<&'a Node> {
    items
        .chunks(2)
        .find(|c| c.len() == 2 && matches!(&c[0].datum, Datum::Sym(s) if s == key))
        .map(|c| &c[1])
}

/// The grammars of the lock LOCK (its `:grammars` list, `((NAME :commit C :lib-sha256 S …)…)`), with the libraries
/// in GRAMMARS (`<data>/grammars/NAME/COMMIT/libtree-sitter-NAME.so`). A lock with no such list names none.
pub fn from_lock(lock: &[u8], grammars: &Path) -> villa::Result<Vec<Entry>> {
    let limits = Limits {
        max_bytes: 8 << 20,
        ..Limits::default()
    };
    let forms = read_all(lock, limits).map_err(|e| villa::Error::invalid(e.to_string()))?;
    let root = forms
        .first()
        .and_then(items)
        .ok_or_else(|| villa::Error::invalid("it holds no plist"))?;
    let Some(list) = plist_get(root, ":grammars").and_then(items) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for e in list {
        let parts =
            items(e).ok_or_else(|| villa::Error::invalid("a grammar entry is not a list"))?;
        let name = parts
            .first()
            .and_then(text)
            .ok_or_else(|| villa::Error::invalid("a grammar entry has no name"))?
            .to_owned();
        let rest = &parts[1..];
        let (Some(commit), Some(sha)) = (
            plist_get(rest, ":commit").and_then(text),
            plist_get(rest, ":lib-sha256").and_then(text),
        ) else {
            continue;
        };
        out.push(Entry {
            lib: grammars
                .join(&name)
                .join(commit)
                .join(format!("libtree-sitter-{name}.{LIB_EXT}")),
            name,
            sha256: sha.to_owned(),
        });
    }
    Ok(out)
}

/// A pack `active.eld` names: its manifest file and the folders of its grammars that are built.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActivePack {
    pub name: String,
    pub manifest: PathBuf,
    /// `(LANG, DIR)`: the folder `<data>/grammars/LANG/COMMIT/` holding the library.
    pub grammars: Vec<(String, PathBuf)>,
}

/// The packs of an `active.eld` (`(:version 1 :packs ((NAME :manifest FILE :grammars ((LANG . DIR)…) …)…))`), in its order.
/// An entry that does not read is skipped; a file that is not a plist is an error.
pub fn active_from(active: &[u8]) -> villa::Result<Vec<ActivePack>> {
    let limits = Limits {
        max_bytes: 8 << 20,
        ..Limits::default()
    };
    let forms = read_all(active, limits).map_err(|e| villa::Error::invalid(e.to_string()))?;
    let root = forms
        .first()
        .and_then(items)
        .ok_or_else(|| villa::Error::invalid("it holds no plist"))?;
    let Some(list) = plist_get(root, ":packs").and_then(items) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for e in list {
        let Some(parts) = items(e) else { continue };
        let (Some(name), Some(manifest)) = (
            parts.first().and_then(text),
            plist_get(&parts[1..], ":manifest").and_then(text),
        ) else {
            continue;
        };
        let mut grammars = Vec::new();
        for g in plist_get(&parts[1..], ":grammars")
            .and_then(items)
            .unwrap_or(&[])
        {
            if let Datum::Cons(head, tail) = &g.datum
                && let (Some(lang), Some(dir)) = (head.first().and_then(text), text(tail))
            {
                grammars.push((lang.to_owned(), PathBuf::from(dir)));
            }
        }
        out.push(ActivePack {
            name: name.to_owned(),
            manifest: PathBuf::from(manifest),
            grammars,
        });
    }
    Ok(out)
}

/// The packs the lock says the user removed (`:removed-packs`), which an update never installs again.
pub fn removed_from_lock(lock: &[u8]) -> Vec<String> {
    let Ok(forms) = read_all(lock, Limits::default()) else {
        return Vec::new();
    };
    forms
        .first()
        .and_then(items)
        .and_then(|root| plist_get(root, ":removed-packs"))
        .and_then(items)
        .map(|l| l.iter().filter_map(text).map(str::to_owned).collect())
        .unwrap_or_default()
}
