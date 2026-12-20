//! The pack lock, `<config>/drgnx.lock.toml` (docs/develop/packs.md, "The lock"): the grammars `ratatoskr packs
//! install` built, with the hash of each library, and the packs the user removed. `packs install` is its one writer
//! ([`write`]); the hub, the doctor and the Extensions view read it through [`read`].
//!
//! ```toml
//! schema = 1
//! removed_packs = ["mylang"]
//!
//! [[grammars]]
//! name = "rust"
//! commit = "18b0515f…"
//! lib_sha256 = "…"
//! ```

use serde::{Deserialize, Serialize};
use std::path::Path;

/// The file's name in the config folder.
pub const FILE: &str = "drgnx.lock.toml";

/// The lock format this crate reads and writes.
pub const SCHEMA: i64 = 1;

/// The lock.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lock {
    pub schema: i64,
    /// The packs the user removed, which an update never installs again.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed_packs: Vec<String>,
    /// The language packs the user installed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub packs: Vec<LockPack>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub grammars: Vec<LockGrammar>,
}

/// A built grammar: its library is `<data>/grammars/NAME/COMMIT/libtree-sitter-NAME.so` and hashes to LIB_SHA256.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LockGrammar {
    pub name: String,
    pub commit: String,
    pub lib_sha256: String,
}

/// An installed language pack: its commit, and whether the user asked for it (not a setup).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LockPack {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(default)]
    pub wanted: bool,
}

/// The lock in BYTES; a lock of another schema, or with a key it does not have, is refused (and left as it is).
pub fn read(bytes: &[u8]) -> villa::Result<Lock> {
    let unread =
        |why: String| villa::Error::invalid("The pack lock could not be read.").with_detail(why);
    let text = std::str::from_utf8(bytes).map_err(|e| unread(e.to_string()))?;
    let lock: Lock = toml::from_str(text).map_err(|e| unread(e.to_string()))?;
    if lock.schema != SCHEMA {
        return Err(unread(format!(
            "it has schema {}: this drgnx reads schema {SCHEMA}",
            lock.schema
        )));
    }
    Ok(lock)
}

/// LOCK as the text of the file.
pub fn to_text(lock: &Lock) -> villa::Result<String> {
    toml::to_string(lock).map_err(|e| {
        villa::Error::invalid("The pack lock could not be written.").with_detail(e.to_string())
    })
}

/// Write LOCK to PATH atomically (a temporary file, then a rename).
pub fn write(b: &saman::Blocking, path: &Path, lock: &Lock) -> villa::Result<()> {
    let text = to_text(lock)?;
    eitri::fs::write_atomic(b, path, &text)?;
    Ok(())
}
