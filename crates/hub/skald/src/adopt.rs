//! The comparison at each start of the hub (docs/develop/packs.md, "The move of an existing install"): an install
//! of a release that had the languages in the binary has a pack lock and no record of extensions. The release brings
//! the texts of each pack in its folder `adopt/`; they go into the record with the parsers that the old lock names.
//! The record keeps a copy of the lock as it was compared, so a language that the older release adds or removes later
//! comes over too. Nothing is downloaded, and the old lock and its libraries are not changed.

use crate::store::{self, Entry, Parser, Store};
use crate::{dir, job, lock, registry};
use std::collections::BTreeSet;
use std::path::Path;

/// The folder of the release with the texts, one folder for each pack.
pub const TEXTS: &str = "adopt";

/// A library of a parser is at most this long.
const MAX_LIBRARY: u64 = 64 << 20;
const MAX_LOCK: u64 = 1 << 20;

fn said(why: impl std::fmt::Display) -> villa::Error {
    villa::Error::invalid(why.to_string())
}

/// The names that LOCK has a row for.
fn rows(lock: &lock::Lock) -> BTreeSet<&str> {
    let packs = lock.packs.iter().map(|p| p.name.as_str());
    packs
        .chain(lock.grammars.iter().map(|g| g.name.as_str()))
        .collect()
}

/// Compares the lock in CONFIG with the copy of the last comparison and takes what differs into the record; RELEASE
/// is the release's folder of extensions. The record is written last, so a stop leaves the old state and the next
/// start does the same again. The ids that changed.
pub fn compare(
    b: &saman::Blocking,
    data: &Path,
    config: &Path,
    release: &Path,
) -> villa::Result<BTreeSet<String>> {
    let mut changed = BTreeSet::new();
    let at = config.join(lock::FILE);
    // no lock: a fresh install, which takes nothing from the release. No texts: a build that is not a release
    if !eitri::fs::exists(b, &at).map_err(said)? || !eitri::fs::is_dir(b, release.join(TEXTS)) {
        return Ok(changed);
    }
    let bytes = eitri::fs::read_capped(b, &at, MAX_LOCK).map_err(said)?;
    let text = String::from_utf8(bytes).map_err(said)?;
    let mut record = store::read(b, config)?;
    if record.old_lock.as_deref() == Some(text.as_str()) {
        return Ok(changed);
    }
    let old = lock::read(text.as_bytes())?;
    let before = match &record.old_lock {
        Some(t) => lock::read(t.as_bytes())?,
        None => lock::Lock::default(),
    };
    let (had, has) = (rows(&before), rows(&old));
    let newly_removed = old
        .removed_packs
        .iter()
        .filter(|n| !before.removed_packs.contains(n))
        .map(String::as_str);
    for name in newly_removed.chain(had.difference(&has).copied()) {
        if record.get(name).is_some() {
            record.remove(name);
            changed.insert(name.to_owned());
        }
    }
    let added: BTreeSet<&str> = has.difference(&had).copied().collect();
    let texts = release.join(TEXTS);
    for entry in eitri::fs::read_dir(b, &texts).map_err(said)? {
        let from = entry.map_err(said)?.path();
        let Some(id) = from.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        // a removal stays, unless the older release added the language again
        let removed = old.removed_packs.iter().any(|r| r == id)
            || (record.removed.iter().any(|r| r == id) && !added.contains(id));
        if removed {
            continue;
        }
        if record.get(id).is_none() {
            let entry = put_in(b, data, id, &from)?;
            record.put(entry);
            changed.insert(id.to_owned());
        }
        if parsers(b, data, &mut record, &old, id)? {
            changed.insert(id.to_owned());
        }
    }
    record.old_lock = Some(text);
    store::write(b, config, &record)?;
    store::clear(b, data, &record);
    Ok(changed)
}

/// The texts of the pack ID from the folder FROM into their place under DATA.
fn put_in(b: &saman::Blocking, data: &Path, id: &str, from: &Path) -> villa::Result<Entry> {
    let hash = job::tree_hash(b, from).map_err(said)?;
    let dest = store::folder(data, id, &hash);
    if job::tree_hash(b, &dest).ok().as_ref() != Some(&hash) {
        crate::operate::discard(b, &dest);
        eitri::fs::create_dir_all(b, data.join("extensions").join(id)).map_err(said)?;
        job::copy_tree(b, from, &dest).map_err(said)?;
    }
    let manifest = dir::manifest_of(b, &dest).map_err(|e| said(e.message))?;
    Ok(Entry {
        id: id.to_owned(),
        version: manifest.version,
        hash,
        address: String::new(),
        commit: String::new(),
        parsers: Vec::new(),
        endings: Vec::new(),
        previous: None,
    })
}

/// Gives the extension ID each parser that OLD names at the commit of its text, when the library on the disk has the
/// hash of the row. A parser that the record has stays: an old row replaces none.
fn parsers(
    b: &saman::Blocking,
    data: &Path,
    record: &mut Store,
    old: &lock::Lock,
    id: &str,
) -> villa::Result<bool> {
    let Some(mut entry) = record.get(id).cloned() else {
        return Ok(false);
    };
    let manifest =
        dir::manifest_of(b, &store::folder(data, id, &entry.hash)).map_err(|e| said(e.message))?;
    let mut took = false;
    for grammar in &manifest.grammars {
        let Some(commit) = grammar
            .commit
            .as_deref()
            .filter(|_| grammar.from_pack.is_none())
        else {
            continue;
        };
        if entry.parsers.iter().any(|p| p.name == grammar.name) {
            continue;
        }
        let row = old
            .grammars
            .iter()
            .find(|r| r.name == grammar.name && r.commit == commit);
        let Some(row) = row else { continue };
        let lib = registry::lib_path(&data.join("grammars"), &row.name, &row.commit);
        let good = eitri::fs::read_capped(b, &lib, MAX_LIBRARY)
            .is_ok_and(|bytes| job::sha256(&bytes) == row.lib_sha256);
        if good {
            entry.parsers.push(Parser {
                name: row.name.clone(),
                commit: row.commit.clone(),
                lib_sha256: row.lib_sha256.clone(),
            });
            took = true;
        }
    }
    if took {
        record.put(entry);
    }
    Ok(took)
}

#[cfg(test)]
mod tests;
