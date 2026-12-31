//! The built-in extensions' folders, compiled in as they are (`packs/NAME/`): what the hub reads for its own languages
//! without an install (Hrafn's chunker, the debug adapters, inline values and origin trails), as the folders of installed
//! packs are read from disk. Every part of drgnx asks here: none has a list of languages of its own.

use crate::manifest::{Manifest, read_extension};
use std::path::Path;
use std::sync::OnceLock;

/// The files of the folder of one extension: (name in the folder, text).
type Folder = &'static [(&'static str, &'static str)];

macro_rules! pack {
    ($p:literal: $($f:literal),*) => {
        (
            $p,
            &[$(($f, include_str!(concat!("../../../../packs/", $p, "/", $f)))),*] as Folder,
        )
    };
}

/// (name, folder) of every built-in extension, by name. A test holds it equal to `packs/`.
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

/// The text of the file FILE in the folder of the built-in extension PACK.
pub fn file(pack: &str, file: &str) -> Option<&'static str> {
    let (_, folder) = FOLDERS.iter().find(|(name, _)| *name == pack)?;
    folder
        .iter()
        .find(|(f, _)| *f == file)
        .map(|(_, text)| *text)
}

/// The text of the debugger's helper file NAME of the built-in extension PACK. A test holds that each `helpers` entry
/// of a manifest is compiled in.
pub fn helper(pack: &str, name: &str) -> &'static str {
    file(pack, &format!("helpers/{name}")).unwrap_or_default()
}

/// Every built-in manifest, read once, by name. An unreadable shipped manifest is a bug (a test reads each).
pub fn manifests() -> &'static [Manifest] {
    static ALL: OnceLock<Vec<Manifest>> = OnceLock::new();
    ALL.get_or_init(|| {
        FOLDERS
            .iter()
            .map(|(name, _)| {
                let text = |f| file(name, f).unwrap_or_default().as_bytes();
                read_extension(text("extension.toml"), text("pack.toml"))
                    .unwrap_or_else(|e| panic!("the {name} pack: {e}"))
            })
            .collect()
    })
}

/// The built-in manifest named NAME.
pub fn get(name: &str) -> Option<&'static Manifest> {
    manifests().iter().find(|m| m.pack == name)
}

/// The grammar pins of earlier releases (name, commit, tree hash): a library built at one of them is still opened until
/// it is built again, and nothing new is made from them. A pin with a known fault leaves the list. There is no release
/// yet, so it is empty.
const EARLIER: &[(&str, &str, &str)] = &[];

/// Whether the grammar NAME at COMMIT is a pin of this binary, of a shipped pack or of an earlier release. Only such a
/// library is opened outside a sandbox.
pub fn ships(name: &str, commit: &str) -> bool {
    manifests()
        .iter()
        .flat_map(|m| &m.grammars)
        .any(|g| g.name == name && g.commit.as_deref() == Some(commit))
        || EARLIER.iter().any(|(n, c, _)| *n == name && *c == commit)
}

/// A grammar that a built-in pack pins, ready for the pack job: the one thing a `[[grammars]]` row of the lock is made
/// from, and made only here.
pub struct ShippedUnit(crate::job::Unit);

impl ShippedUnit {
    pub fn unit(&self) -> &crate::job::Unit {
        &self.0
    }
}

/// The pinned grammars of the built-in pack PACK (none for a pack that pins none), or `None` when no pack has the name.
pub fn units(pack: &str) -> Option<Vec<ShippedUnit>> {
    let m = get(pack)?;
    Some(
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
            .collect(),
    )
}

/// The languages that a file name says and that no pack claims: the id, the name the user reads, the extensions.
const NO_PACK: &[(&str, &str, &[&str])] = &[];

/// Which language the file PATH is: by its exact name, then its extension (a pack's), then the part of its name before
/// the first dot as a pack's name of a file (`Dockerfile.dev`), then a language of no pack. The one answer to this
/// question.
pub fn language_of(path: &Path) -> Option<&'static str> {
    let name = path.file_name()?.to_str()?;
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    named(name)
        .or_else(|| {
            let ext = ext.as_ref()?;
            manifests()
                .iter()
                .find(|m| m.files.extensions.contains(ext))
                .map(|m| m.pack.as_str())
        })
        .or_else(|| named(name.split_once('.')?.0))
        .or_else(|| {
            let ext = ext.as_deref()?;
            NO_PACK
                .iter()
                .find(|(_, _, exts)| exts.contains(&ext))
                .map(|(id, _, _)| *id)
        })
}

/// The pack that takes the file name NAME.
fn named(name: &str) -> Option<&'static str> {
    manifests()
        .iter()
        .find(|m| m.files.names.iter().any(|n| n == name))
        .map(|m| m.pack.as_str())
}

/// The name the user reads for the language ID, when one is known.
pub fn language_name(id: &str) -> Option<&'static str> {
    get(id).map(|m| m.name.as_str()).or_else(|| {
        NO_PACK
            .iter()
            .find(|(i, _, _)| *i == id)
            .map(|(_, name, _)| *name)
    })
}
