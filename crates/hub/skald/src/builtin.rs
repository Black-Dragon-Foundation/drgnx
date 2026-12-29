//! The built-in packs' manifests, compiled in (`packs/NAME/pack.toml`): what the hub reads for its own languages without
//! an install (Hrafn's chunker, the debug adapters, inline values and origin trails), as the manifests of installed
//! packs are read from disk.

use crate::manifest::{Manifest, read};
use std::path::Path;
use std::sync::OnceLock;

/// (name, manifest text) of every built-in pack, by name.
pub const SOURCES: &[(&str, &str)] = &[
    ("c", include_str!("../../../../packs/c/pack.toml")),
    ("cpp", include_str!("../../../../packs/cpp/pack.toml")),
    ("csharp", include_str!("../../../../packs/csharp/pack.toml")),
    ("css", include_str!("../../../../packs/css/pack.toml")),
    ("dart", include_str!("../../../../packs/dart/pack.toml")),
    (
        "dockerfile",
        include_str!("../../../../packs/dockerfile/pack.toml"),
    ),
    ("elisp", include_str!("../../../../packs/elisp/pack.toml")),
    ("elixir", include_str!("../../../../packs/elixir/pack.toml")),
    ("go", include_str!("../../../../packs/go/pack.toml")),
    (
        "haskell",
        include_str!("../../../../packs/haskell/pack.toml"),
    ),
    ("html", include_str!("../../../../packs/html/pack.toml")),
    ("java", include_str!("../../../../packs/java/pack.toml")),
    (
        "javascript",
        include_str!("../../../../packs/javascript/pack.toml"),
    ),
    ("json", include_str!("../../../../packs/json/pack.toml")),
    ("kotlin", include_str!("../../../../packs/kotlin/pack.toml")),
    ("lua", include_str!("../../../../packs/lua/pack.toml")),
    (
        "markdown",
        include_str!("../../../../packs/markdown/pack.toml"),
    ),
    ("php", include_str!("../../../../packs/php/pack.toml")),
    ("python", include_str!("../../../../packs/python/pack.toml")),
    ("ruby", include_str!("../../../../packs/ruby/pack.toml")),
    ("rust", include_str!("../../../../packs/rust/pack.toml")),
    ("shell", include_str!("../../../../packs/shell/pack.toml")),
    ("sql", include_str!("../../../../packs/sql/pack.toml")),
    ("swift", include_str!("../../../../packs/swift/pack.toml")),
    (
        "terraform",
        include_str!("../../../../packs/terraform/pack.toml"),
    ),
    ("toml", include_str!("../../../../packs/toml/pack.toml")),
    ("tsx", include_str!("../../../../packs/tsx/pack.toml")),
    (
        "typescript",
        include_str!("../../../../packs/typescript/pack.toml"),
    ),
    ("yaml", include_str!("../../../../packs/yaml/pack.toml")),
    ("zig", include_str!("../../../../packs/zig/pack.toml")),
];

/// Every built-in manifest, read once, by name. An unreadable shipped manifest is a bug (a test reads each).
pub fn manifests() -> &'static [Manifest] {
    static ALL: OnceLock<Vec<Manifest>> = OnceLock::new();
    ALL.get_or_init(|| {
        SOURCES
            .iter()
            .map(|(name, text)| {
                read(text.as_bytes()).unwrap_or_else(|e| panic!("the {name} pack: {e}"))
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
                }))
            })
            .collect(),
    )
}

/// The languages that a file name says and that no pack claims: the id, the name the user reads, the extensions.
const NO_PACK: &[(&str, &str, &[&str])] = &[("luau", "Luau", &["luau"])];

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
