//! The comparison at each start of the hub (docs/develop/packs.md, "The move of an existing install"): the download
//! brings the texts of each language in its folder `adopt/`, until the list of extensions is public. They go into the
//! record, on a fresh install too, with the parsers that the lock of an older install names. The record keeps a copy of
//! the lock as it was compared, so a language that the older release adds or removes later comes over too. A text that
//! the user did not change follows the release. Nothing is downloaded, and the old lock and its libraries stay.

use crate::store::{self, Entry, Parser, Store};
use crate::{dir, job, lock, registry};
use std::collections::BTreeSet;
use std::path::Path;

/// The folder of the release with the texts, one folder for each pack.
pub const TEXTS: &str = "adopt";

/// The folder of the release's folder of extensions for each parser whose pin moved since an older release, as
/// [`registry::lib_path`] names it: with one there, an update downloads nothing and the language keeps its colours.
pub const PARSERS: &str = "parsers";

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
    // no texts: a build that is not a release
    let texts = crate::builtin::download_texts(release);
    if !eitri::fs::is_dir(b, &texts) {
        return Ok(changed);
    }
    let at = config.join(lock::FILE);
    let text = if eitri::fs::exists(b, &at).map_err(said)? {
        let bytes = eitri::fs::read_capped(b, &at, MAX_LOCK).map_err(said)?;
        Some(String::from_utf8(bytes).map_err(said)?)
    } else {
        None
    };
    let mut record = store::read(b, config)?;
    let parsed = |t: Option<&String>| match t {
        Some(t) => lock::read(t.as_bytes()),
        None => Ok(lock::Lock::default()),
    };
    let old = parsed(text.as_ref())?;
    // with no lock now, nothing was added or removed by an older release
    let before = parsed(record.old_lock.as_ref().filter(|_| text.is_some()))?;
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
        match record.get(id) {
            None => {
                let entry = put_in(b, data, id, &from)?;
                record.put(entry);
                changed.insert(id.to_owned());
            }
            Some(entry) => {
                if let Some(newer) = newer(b, data, release, entry, &from, &old)? {
                    record.replace(newer);
                    changed.insert(id.to_owned());
                }
            }
        }
        if parsers(b, data, release, &mut record, &old, id)? {
            changed.insert(id.to_owned());
        }
    }
    if !changed.is_empty() || (text.is_some() && record.old_lock != text) {
        record.old_lock = text.or(record.old_lock);
        store::write(b, config, &record)?;
        store::clear(b, data, &record);
    }
    Ok(changed)
}

/// The languages of RECORD for which the download brings another text than the one that is held: after [`compare`], the
/// ones that the user changed, and the ones that wait for a parser at a new pin.
pub fn newer_held(b: &saman::Blocking, release: &Path, record: &Store) -> BTreeSet<String> {
    let texts = crate::builtin::download_texts(release);
    record
        .extensions
        .iter()
        .filter(|e| e.address.is_empty() && e.commit.is_empty())
        .filter(|e| job::tree_hash(b, &texts.join(&e.id)).is_ok_and(|hash| hash != e.hash))
        .map(|e| e.id.clone())
        .collect()
}

/// The entry that takes the place of ENTRY when the release's text FROM is another one: only for a text that came with
/// a download and that the user did not change, by the hash that was taken then. A language whose parser pin moved
/// keeps its old text and parser until OLD has a library at the new pin, so no file loses its colours in between.
fn newer(
    b: &saman::Blocking,
    data: &Path,
    release_dir: &Path,
    entry: &Entry,
    from: &Path,
    old: &lock::Lock,
) -> villa::Result<Option<Entry>> {
    if !entry.address.is_empty() || !entry.commit.is_empty() {
        return Ok(None);
    }
    let release = job::tree_hash(b, from).map_err(said)?;
    // a user who went back from this text stays there
    let left = entry.previous.as_ref().is_some_and(|p| p.hash == release);
    if release == entry.hash || left {
        return Ok(None);
    }
    let there = job::tree_hash(b, &store::folder(data, &entry.id, &entry.hash));
    if there.ok().as_ref() != Some(&entry.hash) {
        return Ok(None);
    }
    let manifest = dir::manifest_of(b, from).map_err(|e| said(e.message))?;
    let mut kept = Vec::new();
    for grammar in &manifest.grammars {
        let (Some(commit), None) = (grammar.commit.as_deref(), &grammar.from_pack) else {
            continue;
        };
        let Some(parser) = entry.parsers.iter().find(|p| p.name == grammar.name) else {
            continue;
        };
        if parser.commit == commit {
            kept.push(parser.clone());
        } else {
            let built = match library(b, data, old, &grammar.name, commit) {
                Some(built) => Some(built),
                None => carried(b, data, release_dir, &grammar.name, commit)?,
            };
            let Some(built) = built else {
                return Ok(None);
            };
            kept.push(built);
        }
    }
    let mut newer = put_in(b, data, &entry.id, from)?;
    newer.parsers = kept;
    newer.endings.clone_from(&entry.endings);
    Ok(Some(newer))
}

/// The parser NAME at COMMIT that OLD has a row for, when the library on the disk has the hash of the row.
fn library(
    b: &saman::Blocking,
    data: &Path,
    old: &lock::Lock,
    name: &str,
    commit: &str,
) -> Option<Parser> {
    let row = old
        .grammars
        .iter()
        .find(|r| r.name == name && r.commit == commit)?;
    let lib = registry::lib_path(&data.join("grammars"), &row.name, &row.commit);
    eitri::fs::read_capped(b, &lib, MAX_LIBRARY)
        .is_ok_and(|bytes| job::sha256(&bytes) == row.lib_sha256)
        .then(|| Parser {
            name: row.name.clone(),
            commit: row.commit.clone(),
            lib_sha256: row.lib_sha256.clone(),
        })
}

/// The parser NAME at COMMIT that the download carries in RELEASE, put in place under DATA.
fn carried(
    b: &saman::Blocking,
    data: &Path,
    release: &Path,
    name: &str,
    commit: &str,
) -> villa::Result<Option<Parser>> {
    let from = registry::lib_path(&release.join(PARSERS), name, commit);
    let Ok(bytes) = eitri::fs::read_capped(b, &from, MAX_LIBRARY) else {
        return Ok(None);
    };
    let lib = registry::lib_path(&data.join("grammars"), name, commit);
    let beside = lib.with_extension("new");
    if let Some(parent) = lib.parent() {
        eitri::fs::create_dir_all(b, parent).map_err(said)?;
    }
    eitri::fs::write(b, &beside, &bytes).map_err(said)?;
    eitri::fs::rename(b, &beside, &lib).map_err(said)?;
    Ok(Some(Parser {
        name: name.to_owned(),
        commit: commit.to_owned(),
        lib_sha256: job::sha256(&bytes),
    }))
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
    release: &Path,
    record: &mut Store,
    old: &lock::Lock,
    id: &str,
) -> villa::Result<bool> {
    let Some(mut entry) = record.get(id).cloned() else {
        return Ok(false);
    };
    // one that came from an address is not a language of the older release: it takes none of its parsers
    if !entry.address.is_empty() {
        return Ok(false);
    }
    // a text that the user broke stays as it is, and stops no other language
    let manifest = match dir::manifest_of(b, &store::folder(data, id, &entry.hash)) {
        Ok(manifest) => manifest,
        Err(e) => {
            tracing::warn!("extensions: {id}: {}", e.message);
            return Ok(false);
        }
    };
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
        let mut built = library(b, data, old, &grammar.name, commit);
        // a language of the older release whose pin moved: the download carries its parser
        if built.is_none() && old.grammars.iter().any(|r| r.name == grammar.name) {
            built = carried(b, data, release, &grammar.name, commit)?;
        }
        if let Some(parser) = built {
            entry.parsers.push(parser);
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
