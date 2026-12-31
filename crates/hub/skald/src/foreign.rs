//! The parsers of extensions that are not of our list. They are built on this computer into a folder of their own.
//! A closed process alone opens them: never the editor, and never `<data>/grammars`.
//!
//! ```text
//! <data>/foreign-parsers/ID/HASH/GRAMMAR/parser.so
//! <data>/foreign-parsers/ID/HASH/GRAMMAR/built.toml   what was built; the folder comes with both, in one step
//! ```

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::Manifest;
use crate::job::{Query, Staged, Unit};
use crate::operate::discard;
use crate::store::{Entry, Store};

/// The folder under `<data>`.
pub const FOLDER: &str = "foreign-parsers";
const LIB: &str = "parser.so";
const RECORD: &str = "built.toml";
/// The query file without which an extension brings no colours.
pub const HIGHLIGHTS: &str = "queries/highlights.scm";

/// The query files that are compiled against a parser in the sandbox before it is put in place.
const QUERIES: [&str; 4] = [
    HIGHLIGHTS,
    "queries/folds.scm",
    "queries/tags.scm",
    "queries/chunks.scm",
];

/// The most of a query file that is read.
const MAX_QUERY: u64 = 1 << 20;

/// One parser that was built.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Built {
    pub grammar: String,
    pub commit: String,
    pub lib_sha256: String,
}

/// The grammars that MANIFEST pins and ENTRY holds no library of in `<data>/grammars`: the ones to build here.
pub fn units(manifest: &Manifest, entry: &Entry) -> Vec<Unit> {
    manifest
        .grammars
        .iter()
        .filter(|g| g.from_pack.is_none() && crate::list::plain_id(&g.name))
        .filter_map(|g| {
            Some(Unit {
                name: g.name.clone(),
                repo: g.repo.clone()?,
                commit: g.commit.clone()?,
                tree_sha256: g.tree_sha256.clone()?,
                src: g.src.clone().unwrap_or_else(|| "src".into()),
                part_bytes_most: g.part_bytes_most,
            })
        })
        .filter(|u| {
            !entry
                .parsers
                .iter()
                .any(|p| p.name == u.name && p.commit == u.commit)
        })
        .collect()
}

/// The query files of the extension in TREE, for the first of UNITS.
pub fn queries(b: &saman::Blocking, tree: &Path, units: &[Unit]) -> villa::Result<Vec<Query>> {
    let Some(main) = units.first() else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for file in QUERIES {
        let at = tree.join(file);
        if !eitri::fs::present(b, &at) {
            continue;
        }
        out.push(Query {
            grammar: main.name.clone(),
            file: file.to_owned(),
            text: eitri::read_string(b, &at, MAX_QUERY)
                .map_err(|e| villa::Error::io(e.to_string()))?,
        });
    }
    Ok(out)
}

/// The folder of the parsers of the version HASH of the extension ID.
pub fn folder(data: &Path, id: &str, hash: &str) -> PathBuf {
    data.join(FOLDER).join(id).join(hash)
}

/// The parsers that are there for the version HASH of ID, each with its library.
pub fn built(b: &saman::Blocking, data: &Path, id: &str, hash: &str) -> Vec<(Built, PathBuf)> {
    let mut out: Vec<(Built, PathBuf)> = under(b, &folder(data, id, hash))
        .into_iter()
        .filter_map(|at| {
            let text = eitri::read_string(b, &at.join(RECORD), MAX_QUERY).ok()?;
            let built: Built = toml::from_str(&text).ok()?;
            let lib = at.join(LIB);
            eitri::fs::is_file(b, &lib).then_some((built, lib))
        })
        .collect();
    out.sort_by(|a, b| a.0.grammar.cmp(&b.0.grammar));
    out
}

/// Puts the STAGED libraries in place for the version HASH of ID, each with its record in one step. WORK is a folder of
/// this call, on the same file system.
pub fn put(
    b: &saman::Blocking,
    data: &Path,
    id: &str,
    hash: &str,
    staged: &[Staged],
    work: &Path,
) -> villa::Result<()> {
    let io = |e: String| villa::Error::io(e);
    let dest = folder(data, id, hash);
    eitri::fs::create_dir_all(b, &dest).map_err(|e| io(e.to_string()))?;
    for s in staged {
        let at = dest.join(&s.name);
        if eitri::fs::present(b, &at) {
            continue;
        }
        let new = work.join(format!("put-{}", s.name));
        eitri::fs::create_dir_all(b, &new).map_err(|e| io(e.to_string()))?;
        eitri::fs::rename(b, &s.lib, new.join(LIB)).map_err(|e| io(e.to_string()))?;
        let record = Built {
            grammar: s.name.clone(),
            commit: s.commit.clone(),
            lib_sha256: s.lib_sha256.clone(),
        };
        let text = toml::to_string(&record).map_err(|e| villa::Error::internal(e.to_string()))?;
        eitri::fs::write(b, new.join(RECORD), text).map_err(|e| io(e.to_string()))?;
        eitri::rename_dir(b, &new, &at).map_err(|e| io(e.to_string()))?;
    }
    Ok(())
}

/// Removes the parsers of each extension that STORE does not name, and of each version that it does not keep.
pub fn clear(b: &saman::Blocking, data: &Path, store: &Store) {
    for id in under(b, &data.join(FOLDER)) {
        let name = id.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        let Some(entry) = store.get(name) else {
            discard(b, &id);
            continue;
        };
        for hash in under(b, &id) {
            let name = hash.file_name().and_then(|n| n.to_str());
            let kept = entry.previous.as_ref().map(|p| p.hash.as_str());
            if name != Some(entry.hash.as_str()) && name != kept {
                discard(b, &hash);
            }
        }
    }
}

fn under(b: &saman::Blocking, dir: &Path) -> Vec<PathBuf> {
    eitri::fs::read_dir(b, dir)
        .into_iter()
        .flatten()
        .filter_map(|e| Some(e.ok()?.path()))
        .collect()
}
