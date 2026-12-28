//! The one record of an installed pack of another person: `<data>/packs/NAME/source.toml`. Its files and libraries are
//! in the version folder beside it, `<data>/packs/NAME/TREE/`, which is never changed once the record names it. The record
//! is written last, with an atomic rename, so it never names a version that is not all there.
//!
//! ```toml
//! schema = 1
//! tree = "516c92…"                 # the pack's version folder
//! highlights = "queries/highlights.scm"
//!
//! [from]
//! kind = "git"                     # or "folder", with `path`
//! address = "https://example.org/pack"
//! commit = "18b0515f…"
//!
//! [[grammars]]
//! name = "mylang"
//! commit = "…"
//! tree_sha256 = "…"
//! lib_sha256 = "…"
//! abi = 15
//! ```
//!
//! A shipped grammar has no such record: the lock names it.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The record's name in the pack's folder.
pub const FILE: &str = "source.toml";

/// The format this crate reads and writes.
const SCHEMA: i64 = 1;

/// The most of a record that is read.
const MAX: u64 = 1 << 20;

/// An installed pack's record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    schema: i64,
    /// The tree hash of the version: its folder's name.
    pub tree: String,
    /// The query file that colours the pack's languages, when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub highlights: Option<String>,
    pub from: Origin,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub grammars: Vec<Built>,
}

/// Where a pack came from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum Origin {
    /// A folder on the disk.
    Folder { path: PathBuf },
    /// A git repository at one commit.
    Git { address: String, commit: String },
}

/// One grammar of the version, built on this machine.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Built {
    pub name: String,
    pub commit: String,
    pub tree_sha256: String,
    /// The library's sha256: what its worker checks before it loads it.
    pub lib_sha256: String,
    pub abi: u32,
}

impl Record {
    pub fn new(tree: String, from: Origin, grammars: Vec<Built>) -> Record {
        Record {
            schema: SCHEMA,
            tree,
            highlights: None,
            from,
            grammars,
        }
    }
}

/// An installed pack: its name, its record and its version folder.
#[derive(Clone, Debug)]
pub struct Installed {
    pub name: String,
    pub record: Record,
    pub dir: PathBuf,
}

impl Installed {
    /// Where the library of the grammar GRAMMAR lies in the version folder.
    pub fn lib(&self, grammar: &str) -> PathBuf {
        self.dir
            .join(format!("libtree-sitter-{grammar}.{}", crate::job::LIB_EXT))
    }
}

/// The pack NAME installed under PACKS (`<data>/packs`). `None`: it has no record. A record of another schema, with a key
/// it does not have, or whose version is not a plain folder name, is an error.
pub fn read(b: &saman::Blocking, packs: &Path, name: &str) -> villa::Result<Option<Installed>> {
    let at = packs.join(name).join(FILE);
    let unread = |why: String| {
        villa::Error::invalid(format!("{} could not be read.", at.display())).with_detail(why)
    };
    let text = match eitri::read_string(b, &at, MAX) {
        Ok(text) => text,
        Err(e) if !eitri::fs::present(b, &at) => {
            tracing::debug!(pack = name, error = %e, "no record");
            return Ok(None);
        }
        Err(e) => return Err(unread(e.to_string())),
    };
    let record: Record = toml::from_str(&text).map_err(|e| unread(e.to_string()))?;
    if record.schema != SCHEMA {
        return Err(unread(format!(
            "it has schema {}: this drgnx reads schema {SCHEMA}",
            record.schema
        )));
    }
    if record.tree.is_empty() || !record.tree.bytes().all(|c| c.is_ascii_alphanumeric()) {
        return Err(unread("its version is not a folder's name".to_owned()));
    }
    let dir = packs.join(name).join(&record.tree);
    Ok(Some(Installed {
        name: name.to_owned(),
        record,
        dir,
    }))
}

/// Every pack installed under PACKS, by name. One whose record does not read is left out, and the log says why.
pub fn all(b: &saman::Blocking, packs: &Path) -> Vec<Installed> {
    let entries = match eitri::fs::read_dir(b, packs) {
        Ok(entries) => entries,
        Err(e) => {
            if e.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(path = %packs.display(), error = %e, "the installed packs could not be listed");
            }
            return Vec::new();
        }
    };
    let mut names: Vec<String> = entries
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .collect();
    names.sort();
    names
        .iter()
        .filter_map(|name| match read(b, packs, name) {
            Ok(installed) => installed,
            Err(e) => {
                tracing::warn!(pack = name, error = %e, "an installed pack is left out");
                None
            }
        })
        .collect()
}

/// RECORD written as the pack NAME's, whose version folder is already in place: the one step that makes a version the
/// pack's.
pub fn write(b: &saman::Blocking, packs: &Path, name: &str, record: &Record) -> villa::Result<()> {
    let text = toml::to_string(record).map_err(|e| villa::Error::internal(e.to_string()))?;
    eitri::fs::write_atomic(b, &packs.join(name).join(FILE), &text)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(tree: &str) -> Record {
        Record::new(
            tree.to_owned(),
            Origin::Git {
                address: "https://example.org/pack".to_owned(),
                commit: "a".repeat(40),
            },
            vec![Built {
                name: "mylang".to_owned(),
                commit: "b".repeat(40),
                tree_sha256: "c".repeat(64),
                lib_sha256: "d".repeat(64),
                abi: 15,
            }],
        )
    }

    /// test-pattern: example rows.
    #[test]
    fn a_record_is_read_back_and_one_that_does_not_read_leaves_its_pack_out() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let packs = d.path();
            for name in ["good", "outside", "other", "bare"] {
                eitri::fs::create_dir_all(b, packs.join(name)).unwrap();
            }
            write(b, packs, "good", &record("abc1")).unwrap();
            // a version that names a folder outside the pack's
            write(b, packs, "outside", &record("../good/abc1")).unwrap();
            eitri::replace_file(b, &packs.join("other").join(FILE), b"schema = 9\n").unwrap();
            let got = all(b, packs);
            assert_eq!(got.len(), 1, "{got:?}");
            assert_eq!(got[0].name, "good");
            assert_eq!(got[0].record, record("abc1"));
            assert_eq!(got[0].dir, packs.join("good/abc1"));
            assert!(read(b, packs, "bare").unwrap().is_none());
            assert!(read(b, packs, "other").is_err());
            assert!(read(b, packs, "outside").is_err());
        })
        .unwrap();
    }
}
