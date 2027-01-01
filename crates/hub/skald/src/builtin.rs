//! The languages drgnx knows now: the one door to them (the hub's chunker, the debug adapters, inline values and origin
//! trails, the editor's colouring). Every part of drgnx asks here: none has a list of languages of its own.
//!
//! A release has no language in its binary. [`open`] reads them from the installed extensions; until the list of
//! extensions is public they come with the download, in `share/extensions/adopt` ([`download_texts`]). A test build
//! (feature `test-grammars`) has `packs/` compiled in and reads no folder.

use crate::manifest::Manifest;
use crate::{adopt, dir, lock, store};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

/// The files of the folder of one extension: (name in the folder, text).
#[cfg(any(test, feature = "test-grammars"))]
type Folder = &'static [(&'static str, &'static str)];

#[cfg(any(test, feature = "test-grammars"))]
macro_rules! pack {
    ($p:literal: $($f:literal),*) => {
        (
            $p,
            &[$(($f, include_str!(concat!("../../../../packs/", $p, "/", $f)))),*] as Folder,
        )
    };
}

/// Of the CLAIMS on the ending of the file PATH, each with the folders that it leaves to another, the one that has it:
/// one that leaves folders has the file outside them, under them another one has it. The one rule for a file's language
/// and for what a project is asked to install.
pub fn claimant<'a, T>(
    path: &Path,
    claims: impl Iterator<Item = (T, &'a [String])> + Clone,
) -> Option<T> {
    let left = |leaves: &[String]| {
        let mut folders = path.parent().into_iter().flat_map(Path::components);
        folders.any(|c| leaves.iter().any(|l| c.as_os_str() == l.as_str()))
    };
    claims
        .clone()
        .find(|(_, l)| !l.is_empty() && !left(l))
        .or_else(|| claims.clone().find(|(_, l)| !left(l)))
        .or_else(|| claims.clone().next())
        .map(|(id, _)| id)
}

/// (name, folder) of every extension of `packs/`, by name. A test holds it equal to `packs/`. No release build has it.
#[cfg(any(test, feature = "test-grammars"))]
pub const FOLDERS: &[(&str, Folder)] = &[
    pack!("c": "extension.toml", "pack.toml", "queries/chunks.scm", "queries/folds.scm", "queries/highlights.scm", "queries/tags.scm"),
    pack!("cmake": "extension.toml", "pack.toml", "queries/highlights.scm"),
    pack!("cpp": "extension.toml", "pack.toml", "queries/chunks.scm", "queries/folds.scm", "queries/highlights.scm", "queries/tags.scm"),
    pack!("csharp": "extension.toml", "pack.toml", "queries/chunks.scm", "queries/folds.scm", "queries/highlights.scm", "queries/tags.scm"),
    pack!("css": "extension.toml", "pack.toml", "queries/highlights.scm"),
    pack!("csv": "extension.toml", "pack.toml", "queries/highlights.scm"),
    pack!("dart": "extension.toml", "pack.toml", "queries/chunks.scm", "queries/folds.scm", "queries/highlights.scm", "queries/tags.scm"),
    pack!("diff": "extension.toml", "pack.toml", "queries/highlights.scm"),
    pack!("dockerfile": "extension.toml", "pack.toml", "queries/highlights.scm"),
    pack!("dotenv": "extension.toml", "pack.toml", "queries/highlights.scm"),
    pack!("elisp": "extension.toml", "pack.toml", "queries/chunks.scm", "queries/folds.scm", "queries/tags.scm"),
    pack!("elixir": "extension.toml", "pack.toml", "queries/highlights.scm"),
    pack!("gitattributes": "extension.toml", "pack.toml", "queries/highlights.scm"),
    pack!("gitcommit": "extension.toml", "pack.toml", "queries/highlights.scm"),
    pack!("gitconfig": "extension.toml", "pack.toml", "queries/highlights.scm"),
    pack!("gitrebase": "extension.toml", "pack.toml", "queries/highlights.scm"),
    pack!("go": "extension.toml", "pack.toml", "queries/chunks.scm", "queries/folds.scm", "queries/highlights.scm", "queries/tags.scm"),
    pack!("graphql": "extension.toml", "pack.toml", "queries/highlights.scm"),
    pack!("haskell": "extension.toml", "pack.toml", "queries/highlights.scm"),
    pack!("html": "extension.toml", "pack.toml", "queries/highlights.scm"),
    pack!("ini": "extension.toml", "pack.toml", "queries/highlights.scm"),
    pack!("java": "extension.toml", "pack.toml", "queries/chunks.scm", "queries/folds.scm", "queries/highlights.scm", "queries/tags.scm"),
    pack!("javascript": "extension.toml", "pack.toml", "helpers/debug-fork-shim.js", "helpers/debug-node-preload.js", "queries/chunks.scm", "queries/folds.scm", "queries/highlights.scm", "queries/tags.scm"),
    pack!("json": "extension.toml", "pack.toml", "queries/highlights.scm"),
    pack!("just": "extension.toml", "pack.toml", "queries/highlights.scm"),
    pack!("kotlin": "extension.toml", "pack.toml", "queries/highlights.scm", "queries/tags.scm"),
    pack!("lua": "extension.toml", "pack.toml", "queries/highlights.scm"),
    pack!("luau": "extension.toml", "pack.toml", "queries/chunks.scm", "queries/folds.scm", "queries/highlights.scm", "queries/tags.scm"),
    pack!("make": "extension.toml", "pack.toml", "queries/highlights.scm"),
    pack!("markdown": "extension.toml", "pack.toml", "queries/highlights-inline.scm", "queries/highlights.scm"),
    pack!("nix": "extension.toml", "pack.toml", "queries/highlights.scm"),
    pack!("php": "extension.toml", "pack.toml", "queries/highlights.scm"),
    pack!("proto": "extension.toml", "pack.toml", "queries/highlights.scm"),
    pack!("python": "extension.toml", "pack.toml", "helpers/debug-fork-shim.py", "helpers/debug-hot-reload.py", "helpers/debug-origin.py", "queries/chunks.scm", "queries/folds.scm", "queries/highlights.scm", "queries/tags.scm"),
    pack!("query": "extension.toml", "pack.toml", "queries/highlights.scm"),
    pack!("ruby": "extension.toml", "pack.toml", "queries/highlights.scm"),
    pack!("rust": "extension.toml", "pack.toml", "queries/chunks.scm", "queries/folds.scm", "queries/highlights.scm", "queries/tags.scm"),
    pack!("scss": "extension.toml", "pack.toml", "queries/highlights.scm"),
    pack!("shell": "extension.toml", "pack.toml", "queries/chunks.scm", "queries/folds.scm", "queries/highlights.scm", "queries/tags.scm"),
    pack!("sql": "extension.toml", "pack.toml", "queries/highlights.scm", "queries/tags.scm"),
    pack!("swift": "extension.toml", "pack.toml", "queries/highlights.scm", "queries/tags.scm"),
    pack!("terraform": "extension.toml", "pack.toml", "queries/highlights.scm"),
    pack!("toml": "extension.toml", "pack.toml", "queries/highlights.scm"),
    pack!("tsv": "extension.toml", "pack.toml"),
    pack!("tsx": "extension.toml", "pack.toml", "queries/chunks.scm", "queries/folds.scm", "queries/highlights.scm", "queries/tags.scm"),
    pack!("typescript": "extension.toml", "pack.toml", "queries/chunks.scm", "queries/folds.scm", "queries/highlights.scm", "queries/tags.scm"),
    pack!("wit": "extension.toml", "pack.toml", "queries/highlights.scm"),
    pack!("xml": "extension.toml", "pack.toml", "queries/highlights.scm"),
    pack!("yaml": "extension.toml", "pack.toml", "queries/highlights.scm"),
    pack!("zig": "extension.toml", "pack.toml", "queries/highlights.scm", "queries/tags.scm"),
];

/// A file of the folder of a language is at most this long.
const MAX_FILE: u64 = 1 << 20;

/// One snapshot of the languages: their texts, their manifests and the grammar pins of the release's texts, all from
/// one read. It never changes; a change of the set is a new snapshot, which its [`Owner`] gives from then on.
#[derive(Default, PartialEq)]
pub struct Languages {
    /// The languages whose parser and queries a process of drgnx runs itself ([`Languages::runs_here`]).
    here: BTreeSet<String>,
    folders: Vec<(String, Vec<(String, String)>)>,
    /// The languages of the download by name, then the others by name: an ending of ours stays ours.
    manifests: Vec<Manifest>,
    /// (name, commit) of each grammar that a text of the release pins: never from a folder the user can write.
    pins: Vec<(String, String)>,
    /// (ending, language) for each ending of our list that the user gave another extension on its card.
    given: Vec<(String, String)>,
    /// (language, hash of its installed version) for each foreign one: what a closed process is asked for.
    hashes: Vec<(String, String)>,
}

impl Languages {
    /// The set before [`open`]: empty in a release, `packs/` in a test build.
    pub fn first() -> Languages {
        // one element in a test build, none in a release
        let compiled = [
            #[cfg(any(test, feature = "test-grammars"))]
            Languages::compiled(),
        ];
        compiled.into_iter().next().unwrap_or_default()
    }

    #[cfg(any(test, feature = "test-grammars"))]
    fn compiled() -> Languages {
        let folders: Vec<(String, Vec<(String, String)>)> = FOLDERS
            .iter()
            .map(|(name, files)| {
                let files = files
                    .iter()
                    .map(|(f, t)| ((*f).to_owned(), (*t).to_owned()));
                ((*name).to_owned(), files.collect())
            })
            .collect();
        let manifests: Vec<Manifest> = folders
            .iter()
            .map(|(name, files)| {
                let text = |f| text_of(files, f).unwrap_or_default().as_bytes();
                // a shipped manifest that does not read is a bug (a test reads each)
                crate::manifest::read_extension(text("extension.toml"), text("pack.toml"))
                    .unwrap_or_else(|e| panic!("the {name} pack: {e}"))
            })
            .collect();
        let pins = pins_of(manifests.iter());
        Languages {
            here: folders.iter().map(|(name, _)| name.clone()).collect(),
            folders,
            manifests,
            pins,
            given: Vec::new(),
            hashes: Vec::new(),
        }
    }

    /// This set with the folders of foreign extensions added, (id, files), for the tests of its readers.
    #[cfg(feature = "test-support")]
    pub fn with_foreign(mut self, folders: &[(&str, &[(&str, String)])]) -> Languages {
        for (id, files) in folders {
            let files: Vec<(String, String)> = files
                .iter()
                .map(|(f, t)| ((*f).to_owned(), t.clone()))
                .collect();
            let text = |f| text_of(&files, f).unwrap_or_default().as_bytes();
            self.manifests.push(
                crate::manifest::read_extension(text("extension.toml"), text("pack.toml"))
                    .unwrap_or_else(|e| panic!("the {id} folder: {e}")),
            );
            self.folders.push(((*id).to_owned(), files));
            self.hashes.push(((*id).to_owned(), format!("hash-{id}")));
        }
        self
    }

    /// This set with another version of the foreign language ID installed, for the tests of its readers.
    #[cfg(feature = "test-support")]
    pub fn with_hash(mut self, id: &str, hash: &str) -> Languages {
        for entry in self.hashes.iter_mut().filter(|(name, _)| name == id) {
            hash.clone_into(&mut entry.1);
        }
        self
    }

    /// The hash of the installed version of the foreign language ID, as the record has it.
    pub fn hash_of(&self, id: &str) -> Option<&str> {
        let (_, hash) = self.hashes.iter().find(|(name, _)| name == id)?;
        Some(hash)
    }

    /// Whether a process of drgnx runs the parser and the queries of the language ID itself. It is so for a language
    /// of the download, and for one whose installed folder a signed list that is kept here names with its hash. Every
    /// other language is foreign: its code and its queries run only in the sandboxed worker. It asks for the language
    /// and not for the grammar: a foreign extension can name a grammar of ours.
    pub fn runs_here(&self, id: &str) -> bool {
        self.here.contains(id)
    }

    /// The text of the file FILE in the folder of the language PACK.
    pub fn file(&self, pack: &str, file: &str) -> Option<&str> {
        let (_, files) = self.folders.iter().find(|(name, _)| name == pack)?;
        text_of(files, file)
    }

    /// The text of the debugger's helper file NAME of the language PACK. A test holds that each `helpers` entry of a
    /// manifest of `packs/` is there. A helper is drgnx's own file: a folder that is not ours gives none.
    pub fn helper(&self, pack: &str, name: &str) -> &str {
        self.file(pack, &format!("helpers/{name}"))
            .filter(|_| self.runs_here(pack))
            .unwrap_or_default()
    }

    /// Every manifest of the set.
    pub fn manifests(&self) -> &[Manifest] {
        &self.manifests
    }

    /// The manifest named NAME.
    pub fn get(&self, name: &str) -> Option<&Manifest> {
        self.manifests.iter().find(|m| m.pack == name)
    }

    /// Whether the grammar NAME at COMMIT is a pin of a text of this release, or of an earlier release. Only such a
    /// library is opened outside a sandbox.
    pub fn ships(&self, name: &str, commit: &str) -> bool {
        self.pins.iter().any(|(n, c)| n == name && c == commit)
            || EARLIER.iter().any(|(n, c, _)| *n == name && *c == commit)
    }

    /// The pinned grammars of the language PACK (none for a pack that pins none), or `None` when no pack has the name.
    pub fn units(&self, pack: &str) -> Option<Vec<ShippedUnit>> {
        self.get(pack).map(units_of)
    }

    /// Which language the file PATH is: by its exact name, then its extension (the one the user gave on a card, else a
    /// pack's), then the part of its name before the first dot as a pack's name of a file (`Dockerfile.dev`), then a
    /// language of no pack. The one answer to this question.
    pub fn language_of(&self, path: &Path) -> Option<&str> {
        let name = path.file_name()?.to_str()?;
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase);
        self.named(name)
            .or_else(|| {
                let ext = ext.as_ref()?;
                let given = self.given.iter().find(|(e, _)| e == ext);
                given
                    .map(|(_, pack)| pack.as_str())
                    .or_else(|| self.claimant(path, ext))
            })
            .or_else(|| self.named(name.split_once('.')?.0))
            .or_else(|| {
                let ext = ext.as_deref()?;
                NO_PACK
                    .iter()
                    .find(|(_, _, exts)| exts.contains(&ext))
                    .map(|(id, _, _)| *id)
            })
    }

    /// The pack whose extension EXT is, for the file PATH. Of two that claim it, one leaves folders to the other
    /// (`files.leaves`): under such a folder the other has the file, everywhere else that one.
    fn claimant(&self, path: &Path, ext: &String) -> Option<&str> {
        let claims = self
            .manifests
            .iter()
            .filter(|m| m.files.extensions.contains(ext));
        claimant(
            path,
            claims.map(|m| (m.pack.as_str(), m.files.leaves.as_slice())),
        )
    }

    /// The pack that takes the file name NAME.
    fn named(&self, name: &str) -> Option<&str> {
        self.manifests
            .iter()
            .find(|m| m.files.names.iter().any(|n| n == name))
            .map(|m| m.pack.as_str())
    }

    /// The name the user reads for the language ID, when one is known.
    pub fn language_name(&self, id: &str) -> Option<&str> {
        self.get(id).map(|m| m.name.as_str()).or_else(|| {
            NO_PACK
                .iter()
                .find(|(i, _, _)| *i == id)
                .map(|(_, name, _)| *name)
        })
    }
}

fn text_of<'a>(files: &'a [(String, String)], file: &str) -> Option<&'a str> {
    files
        .iter()
        .find(|(f, _)| f == file)
        .map(|(_, text)| text.as_str())
}

fn pins_of<'a>(manifests: impl Iterator<Item = &'a Manifest>) -> Vec<(String, String)> {
    manifests
        .flat_map(|m| &m.grammars)
        .filter_map(|g| Some((g.name.clone(), g.commit.clone()?)))
        .collect()
}

/// The set of this install, written once by [`open`]: a language added later is read by the next start of a program.
static OPENED: OnceLock<Arc<Languages>> = OnceLock::new();

fn set() -> &'static Arc<Languages> {
    static FIRST: OnceLock<Arc<Languages>> = OnceLock::new();
    OPENED
        .get()
        .unwrap_or_else(|| FIRST.get_or_init(|| Arc::new(Languages::first())))
}

/// The snapshot that this program opened.
pub fn opened() -> Arc<Languages> {
    set().clone()
}

/// The snapshot as the files have it now, for an owner that takes a new one after a change ([`read_set`]). A test build
/// gives its compiled set.
pub fn read_now(
    b: &saman::Blocking,
    data: &Path,
    config: &Path,
    release: Option<&Path>,
) -> Arc<Languages> {
    if cfg!(feature = "test-grammars") {
        return opened();
    }
    Arc::new(read_set(b, data, config, release))
}

/// The folder of the download with the texts of the languages: `share/extensions/adopt` beside `bin/` of the version
/// folder that this program runs from; a build that is no release has none. THE ONE SWITCH to take when the list of
/// extensions is public: without it a fresh install has no language until the user adds one.
pub fn download_texts(release: &Path) -> PathBuf {
    release.join(adopt::TEXTS)
}

/// `share/extensions` of the version folder of this program.
pub fn release_folder() -> Option<PathBuf> {
    let program = std::env::current_exe().ok()?;
    Some(program.parent()?.parent()?.join("share").join("extensions"))
}

/// Reads the languages of this process from the record in CONFIG, the folders under DATA and the RELEASE folder of
/// extensions. Each program calls it once at its start; the hub that serves, after it compared the download with the
/// record. A second call does nothing, and a test build keeps its compiled set.
pub fn open(b: &saman::Blocking, data: &Path, config: &Path, release: Option<&Path>) {
    if !cfg!(feature = "test-grammars") {
        OPENED.get_or_init(|| Arc::new(read_set(b, data, config, release)));
    }
}

/// The set of this install. With no record yet (the hub has not run): the texts of the download, without the ones an
/// older install removed. With a record: the folders it names, so that a removed language
/// stays away, a changed one is read as the user left it, and one of a later list or of an address is there too.
pub fn read_set(
    b: &saman::Blocking,
    data: &Path,
    config: &Path,
    release: Option<&Path>,
) -> Languages {
    read_keyed(b, data, config, release, crate::signature::RELEASE_KEYS)
}

/// [`read_set`] with the keys of a test.
#[cfg(feature = "test-support")]
pub fn read_set_signed(
    b: &saman::Blocking,
    data: &Path,
    config: &Path,
    release: Option<&Path>,
    keys: &[crate::signature::PublicKey],
) -> Languages {
    read_keyed(b, data, config, release, keys)
}

/// (id, hash) of each row of each list with a good signature of KEYS that is kept here: the one of the release, the one
/// that was taken, and the ones beside the parsers that the record names.
fn listed(
    b: &saman::Blocking,
    data: &Path,
    release: &Path,
    record: &store::Store,
    keys: &[crate::signature::PublicKey],
) -> BTreeSet<(String, String)> {
    let grammars = data.join("grammars");
    let mut folders: BTreeSet<PathBuf> = record
        .extensions
        .iter()
        .flat_map(|e| &e.parsers)
        .filter_map(|p| {
            let lib = crate::registry::lib_path(&grammars, &p.name, &p.commit);
            lib.parent().map(Path::to_path_buf)
        })
        .collect();
    folders.insert(release.to_path_buf());
    folders.insert(data.join("extensions").join(crate::store::TAKEN));
    folders
        .iter()
        .filter_map(|at| store::open_list(b, at, keys, crate::list::Seen::default()).ok())
        .flat_map(|taken| taken.list.rows)
        .map(|row| (row.id, row.hash))
        .collect()
}

fn read_keyed(
    b: &saman::Blocking,
    data: &Path,
    config: &Path,
    release: Option<&Path>,
    keys: &[crate::signature::PublicKey],
) -> Languages {
    let list_folder = release;
    let Some(texts) = release.map(download_texts) else {
        return Languages::default();
    };
    let mut ids: Vec<(String, PathBuf)> = eitri::fs::read_dir(b, &texts)
        .into_iter()
        .flatten()
        .filter_map(|e| {
            let path = e.ok()?.path();
            Some((path.file_name()?.to_str()?.to_owned(), path))
        })
        .collect();
    ids.sort();
    let pins = pins_of(
        ids.iter()
            .filter_map(|(_, from)| dir::manifest_of(b, from).ok())
            .collect::<Vec<_>>()
            .iter(),
    );
    let record = eitri::fs::exists(b, config.join(store::FILE))
        .unwrap_or(false)
        .then(|| store::read(b, config))
        .and_then(|r| r.inspect_err(|e| tracing::warn!("extensions: {e}")).ok());
    let removed = eitri::fs::read_capped(b, config.join(lock::FILE), MAX_FILE)
        .ok()
        .and_then(|bytes| lock::read(&bytes).ok())
        .map(|l| l.removed_packs)
        .unwrap_or_default();
    let mut set = Languages {
        pins,
        ..Languages::default()
    };
    let download: BTreeSet<String> = ids.iter().map(|(id, _)| id.clone()).collect();
    let proven = match (&record, list_folder) {
        (Some(r), Some(release)) => listed(b, data, release, r, keys),
        _ => BTreeSet::new(),
    };
    if let Some(r) = &record {
        let others: Vec<(String, PathBuf)> = r
            .extensions
            .iter()
            .filter(|e| !ids.iter().any(|(id, _)| *id == e.id))
            .map(|e| (e.id.clone(), PathBuf::new()))
            .collect();
        ids.extend(others);
        set.given = r
            .extensions
            .iter()
            .flat_map(|e| e.endings.iter().map(|end| (end.clone(), e.id.clone())))
            .collect();
    }
    for (id, from) in ids {
        let folder = match &record {
            Some(r) => match r.get(&id) {
                Some(e) => store::folder(data, &id, &e.hash),
                None => continue,
            },
            None if removed.contains(&id) => continue,
            None => from,
        };
        // the proof: our text (an entry with no address is from the download), or a signed list that names these bytes
        let here = match record.as_ref().and_then(|r| r.get(&id)) {
            None => download.contains(&id),
            Some(e) => {
                (download.contains(&id)
                    && (e.address.is_empty()
                        || crate::job::tree_hash(b, &texts.join(&id))
                            .is_ok_and(|hash| hash == e.hash)))
                    || proven.contains(&(id.clone(), e.hash.clone()))
            }
        };
        match dir::manifest_of(b, &folder) {
            Ok(m) if m.pack == id => {
                let mut files = Vec::new();
                files_of(b, &folder, "", &mut files);
                if here {
                    set.here.insert(id.clone());
                } else if let Some(e) = record.as_ref().and_then(|r| r.get(&id)) {
                    set.hashes.push((id.clone(), e.hash.clone()));
                }
                set.folders.push((id, files));
                set.manifests.push(m);
            }
            Ok(m) => tracing::warn!("extension {id}: its manifest names {}", m.pack),
            Err(e) => tracing::warn!("extension {id}: {}", e.message),
        }
    }
    set
}

/// The files under AT, with their names from the folder of the extension (`queries/highlights.scm`), two levels deep.
fn files_of(b: &saman::Blocking, at: &Path, under: &str, into: &mut Vec<(String, String)>) {
    for entry in eitri::fs::read_dir(b, at).into_iter().flatten().flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let name = format!("{under}{name}");
        if eitri::fs::is_dir(b, &path) {
            if under.is_empty() {
                files_of(b, &path, &format!("{name}/"), into);
            }
        } else if let Ok(bytes) = eitri::fs::read_capped(b, &path, MAX_FILE)
            && let Ok(text) = String::from_utf8(bytes)
        {
            into.push((name, text));
        }
    }
}

/// The text of the file FILE in the folder of the language PACK.
pub fn file(pack: &str, file: &str) -> Option<&'static str> {
    set().file(pack, file)
}

/// The text of the debugger's helper file NAME of the language PACK. A test holds that each `helpers` entry of a
/// manifest of `packs/` is there.
pub fn helper(pack: &str, name: &str) -> &'static str {
    set().helper(pack, name)
}

/// Every manifest of the set, by name.
pub fn manifests() -> &'static [Manifest] {
    set().manifests()
}

/// The manifest named NAME.
pub fn get(name: &str) -> Option<&'static Manifest> {
    set().get(name)
}

/// The grammar pins of earlier releases (name, commit, tree hash): a library built at one of them is still opened until
/// it is built again, and nothing new is made from them. A pin with a known fault leaves the list. There is no release
/// yet, so it is empty.
const EARLIER: &[(&str, &str, &str)] = &[];

/// Whether the grammar NAME at COMMIT is a pin of a text of this release, or of an earlier release. Only such a
/// library is opened outside a sandbox.
pub fn ships(name: &str, commit: &str) -> bool {
    set().ships(name, commit)
}

/// A grammar that a built-in pack pins, ready for the pack job: the one thing a `[[grammars]]` row of the lock is made
/// from, and made only here.
pub struct ShippedUnit(crate::job::Unit);

impl ShippedUnit {
    pub fn unit(&self) -> &crate::job::Unit {
        &self.0
    }
}

/// The pinned grammars of the language PACK (none for a pack that pins none), or `None` when no pack has the name.
pub fn units(pack: &str) -> Option<Vec<ShippedUnit>> {
    set().units(pack)
}

/// The pinned grammars of M. A library built from them is loaded only where a text of the release pins the same
/// commit ([`ships`]).
pub fn units_of(m: &Manifest) -> Vec<ShippedUnit> {
    m.grammars
        .iter()
        .filter_map(|g| {
            Some(ShippedUnit(crate::job::Unit {
                name: g.name.clone(),
                repo: g.repo.clone()?,
                commit: g.commit.clone()?,
                tree_sha256: g.tree_sha256.clone()?,
                src: g.src.clone().unwrap_or_else(|| "src".into()),
                part_bytes_most: g.part_bytes_most,
            }))
        })
        .collect()
}

/// The manifests of the language folders in DIR (a source tree's `packs/`), by name: what a program that has no
/// language of its own builds grammars from (`packs sync --builtin OUT --packs DIR`).
pub fn manifests_in(b: &saman::Blocking, dir: &Path) -> villa::Result<Vec<Manifest>> {
    let unread = |why: String| villa::Error::invalid(format!("{}: {why}", dir.display()));
    let mut found = Vec::new();
    for entry in eitri::fs::read_dir(b, dir).map_err(|e| unread(e.to_string()))? {
        let path = entry.map_err(|e| unread(e.to_string()))?.path();
        if eitri::fs::is_dir(b, &path) {
            found.push(dir::manifest_of(b, &path).map_err(|e| unread(e.message))?);
        }
    }
    found.sort_by(|a, b| a.pack.cmp(&b.pack));
    Ok(found)
}

/// The languages that a file name says and that no pack claims: the id, the name the user reads, the extensions.
const NO_PACK: &[(&str, &str, &[&str])] = &[];

/// Which language the file PATH is: by its exact name, then its extension (a pack's), then the part of its name before
/// the first dot as a pack's name of a file (`Dockerfile.dev`), then a language of no pack. The one answer to this
/// question.
pub fn language_of(path: &Path) -> Option<&'static str> {
    set().language_of(path)
}

/// The name the user reads for the language ID, when one is known.
pub fn language_name(id: &str) -> Option<&'static str> {
    set().language_name(id)
}
