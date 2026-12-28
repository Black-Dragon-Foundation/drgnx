//! Step 15 of the update: the versions, the store folders and the backup sets that are no longer needed, and once the
//! debris of the old installs (design §6.2, §9 answer 5).

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use forseti::disk::ItemKind;
use forseti::disk::plan::{Version, versions_to_drop};
use forseti::disk::policy::hub_defaults;
use hattr::disk::builtin_backup_policy;
use runstav::install::{Retired, State};
use runstav::stores::{Kind, REMOVING, Stores};

use super::folders;
use super::swap::Layout;
use super::way_back;

/// The file that says the old debris was removed.
pub const DEBRIS_DONE: &str = ".debris-cleaned";

/// What a clean removed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cleaned {
    pub versions: Vec<String>,
    pub backup_sets: Vec<String>,
    /// Store folders and store files.
    pub stores: Vec<PathBuf>,
    pub debris: Vec<PathBuf>,
}

/// A file of an old layout that a store pattern would take for a store: `<state>/code/work-*.db`.
pub fn is_debris_store(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|n| n.to_string_lossy().starts_with("work-"))
        && path
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|d| d == "code")
}

fn modified(b: &saman::Blocking, path: &Path) -> SystemTime {
    eitri::fs::metadata(b, path)
        .and_then(|m| m.modified())
        .unwrap_or(SystemTime::UNIX_EPOCH)
}

/// The folders under DIR whose names pass KEEP, newest first.
fn folders(b: &saman::Blocking, dir: &Path, keep: impl Fn(&str) -> bool) -> Vec<PathBuf> {
    let Ok(entries) = eitri::fs::read_dir(b, dir) else {
        return Vec::new();
    };
    let mut found: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter(|e| keep(&e.file_name().to_string_lossy()))
        .map(|e| e.path())
        .collect();
    found.sort_by_key(|p| std::cmp::Reverse(modified(b, p)));
    found
}

/// What the files under PATH take (the apparent size).
pub fn bytes_under(b: &saman::Blocking, path: &Path) -> u64 {
    let Ok(meta) = eitri::fs::symlink_metadata(b, path) else {
        return 0;
    };
    if meta.is_file() {
        return meta.len();
    }
    if !meta.is_dir() {
        return 0;
    }
    eitri::fs::read_dir(b, path)
        .map(|entries| entries.flatten().map(|e| bytes_under(b, &e.path())).sum())
        .unwrap_or(0)
}

fn remove(b: &saman::Blocking, path: &Path) -> villa::Result<()> {
    let meta = eitri::fs::symlink_metadata(b, path)
        .map_err(|e| villa::Error::io(format!("{}: {e}", path.display())))?;
    let done = if meta.is_dir() {
        eitri::fs::remove_dir_all(b, path)
    } else {
        eitri::fs::remove_file(b, path)
    };
    done.map_err(|e| villa::Error::io(format!("{}: {e}", path.display())))
}

fn name_of(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The entries of DIR named `PREFIX*SUFFIX`.
pub(super) fn matching(
    b: &saman::Blocking,
    dir: &Path,
    prefix: &str,
    suffix: &str,
) -> Vec<PathBuf> {
    let Ok(entries) = eitri::fs::read_dir(b, dir) else {
        return Vec::new();
    };
    let mut found: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            n.len() >= prefix.len() + suffix.len() && n.starts_with(prefix) && n.ends_with(suffix)
        })
        .map(|e| e.path())
        .collect();
    found.sort();
    found
}

/// The debris of the old installs: the `pre-<commit>/` and `aside-*` folders the old updater left beside the data, and
/// the files of the old layouts under the state folder. The `.bak-*` copies of the binary and the bundle are the user's
/// own backups, not update's: they stay.
pub fn debris(b: &saman::Blocking, layout: &Layout, state: &Path) -> Vec<PathBuf> {
    let root = &layout.root;
    let mut all = Vec::new();
    all.extend(matching(b, root, "pre-", ""));
    all.extend(matching(b, root, "aside-", ""));
    // the old layouts' files: no store row names them
    for f in matching(b, &state.join("search"), "", ".db") {
        all.push(f);
    }
    all.sort();
    all.dedup();
    all
}

/// The versions, the store folders and the backup sets that go, the old debris once. SAY is told each thing before it
/// is removed. STATE is the record of the install: when it names the current version, checked, only what it names
/// stays; with no such record, the versions and sets of an older program's updates are thinned out as that program did.
pub fn clean(
    b: &saman::Blocking,
    layout: &Layout,
    state: &Path,
    stores: &Stores,
    record: Option<&State>,
    say: &mut dyn FnMut(&str),
) -> villa::Result<Cleaned> {
    let mut out = Cleaned::default();
    let current = layout.current_id(b);
    let record = record.filter(|s| s.checked && current.as_deref() == Some(s.current.id.as_str()));
    // versions: with a record, the ones it names and the two that the links name; with none, the engine's version rule
    // (`forseti::disk::plan::versions_to_drop`): the running one, every newer one and the previous one (the rollback
    // target) stay; of the older ones the newest few stay. A staging folder never does.
    let mut list = Vec::new();
    for dir in folders(b, &layout.versions(), |_| true) {
        let name = name_of(&dir);
        if name.ends_with(".new") {
            remove(b, &dir)?;
            continue;
        }
        let mtime = modified(b, &dir)
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let held = layout.previous_id(b).as_deref() == Some(name.as_str());
        list.push(Version { name, mtime, held });
    }
    let drop: Vec<String> = match (record, &current) {
        (Some(record), _) => {
            let named: Vec<&str> = [
                Some(&record.current),
                record.before.as_ref(),
                record.left.as_ref(),
            ]
            .into_iter()
            .flatten()
            .map(|v| v.id.as_str())
            .chain(record.held_versions.iter().map(String::as_str))
            .collect();
            list.into_iter()
                .filter(|v| !v.held && !named.contains(&v.name.as_str()))
                .map(|v| v.name)
                .collect()
        }
        (None, Some(running)) => {
            let keep_newest = hub_defaults()
                .kinds
                .get(&ItemKind::Version)
                .and_then(|k| k.keep_newest)
                .unwrap_or(4);
            versions_to_drop(&list, running, keep_newest)
        }
        (None, None) => Vec::new(),
    };
    for name in drop {
        say(&format!("removing the old version {name}"));
        remove(b, &layout.versions().join(&name))?;
        out.versions.push(name);
    }
    match record {
        Some(record) => clean_stores(b, layout, stores, record, say, &mut out)?,
        // backup sets: urdr's one rotation (the newest sets stay, the oldest goes while they use too much); the hub is
        // stopped, so the built-in numbers of `disk.kinds.store-backup` apply
        None => {
            let removed =
                urdr::graph::backup::rotate_sets(b, &layout.backup_root(), builtin_backup_policy())
                    .map_err(|e| {
                        villa::Error::io(format!("{}: {e}", layout.backup_root().display()))
                    })?;
            for dir in removed {
                say(&format!("removed the old backup set {}", name_of(&dir)));
                out.backup_sets.push(name_of(&dir));
            }
        }
    }
    // the old debris, listed and then removed, once
    let done = layout.root.join(DEBRIS_DONE);
    if !eitri::fs::present(b, &done) {
        let found = debris(b, layout, state);
        for p in &found {
            say(&format!("removing {}", p.display()));
        }
        for p in &found {
            remove(b, p)?;
        }
        eitri::fs::write(
            b,
            &done,
            "the debris of the old installs was removed once\n",
        )
        .map_err(|e| villa::Error::io(format!("{}: {e}", done.display())))?;
        out.debris = found;
    }
    Ok(out)
}

/// The folders that RECORD lists as left and that no version of it needs, and the backup sets of older programs: the new
/// version passed its check, so none of them is a way back. A folder goes only when it still holds what it held when it
/// was left and no program has it open. A numbered folder that the record does not list is said and stays.
fn clean_stores(
    b: &saman::Blocking,
    layout: &Layout,
    stores: &Stores,
    record: &State,
    say: &mut dyn FnMut(&str),
    out: &mut Cleaned,
) -> villa::Result<()> {
    let named = way_back::named(Some(record))?;
    // what a stopped removal left
    for side in [stores.data(), stores.hub()] {
        for left in matching(b, &side.join(runstav::stores::NUMBERED), "", REMOVING) {
            say(&format!("removing what is left of {}", left.display()));
            remove(b, &left)?;
            out.stores.push(left);
        }
    }
    for retired in &record.retired {
        let Some(kind) = way_back::kind_of(&retired.store) else {
            continue;
        };
        if !named.contains(&(kind, retired.number)) {
            remove_left(b, stores, kind, retired, say, out)?;
        }
    }
    for dir in runstav::stores::unlisted_folders(b, record, stores.data(), stores.hub()) {
        say(&format!(
            "{} is not in the record of this install: it is not removed",
            dir.display()
        ));
    }
    for set in matching(b, &layout.backup_root(), "pre-", "") {
        say(&format!("removed the old backup set {}", name_of(&set)));
        remove(b, &set)?;
        out.backup_sets.push(name_of(&set));
    }
    Ok(())
}

/// The folder of RETIRED, which is KIND's, removed when nothing wrote into it since it was left and no program has its
/// store open; else it stays and the reason is said.
fn remove_left(
    b: &saman::Blocking,
    stores: &Stores,
    kind: Kind,
    retired: &Retired,
    say: &mut dyn FnMut(&str),
    out: &mut Cleaned,
) -> villa::Result<()> {
    let number = retired.number;
    let at = stores.in_folder(kind, number);
    let file = at.file(kind);
    let folder = at.folder(kind);
    if number == 0 && !eitri::fs::present(b, &file) {
        // the database goes first, so a removal that stopped leaves less than what was left, and none of it newer. More
        // or newer is not that: a user can have moved the database away
        let (bytes, changed) = folders::fingerprint(b, &at, kind)?;
        if bytes > retired.bytes || changed > retired.changed {
            say(&format!(
                "{} is not there, and the files beside it are more or newer than what this install left, so they are kept",
                file.display()
            ));
            return Ok(());
        }
        for gone in folders::remove_first(b, stores, kind)? {
            say(&format!("removed the old store file {}", gone.display()));
            out.stores.push(gone);
        }
        return Ok(());
    }
    if number != 0 && !eitri::fs::present(b, &folder) {
        return Ok(());
    }
    let what = if number == 0 { &file } else { &folder };
    // held over the removal, so that no program opens the store meanwhile
    let lease = if eitri::fs::present(b, &file) {
        match urdr::take_lease(b, &file) {
            Ok(lease) => Some(lease),
            Err(e) => {
                say(&format!("{} is open ({e}), so it is kept", what.display()));
                return Ok(());
            }
        }
    } else {
        None
    };
    if folders::fingerprint(b, &at, kind)? != (retired.bytes, retired.changed) {
        say(&format!(
            "{} was written to after this install left it, so it is kept",
            what.display()
        ));
        return Ok(());
    }
    if number == 0 {
        for gone in folders::remove_first(b, stores, kind)? {
            say(&format!("removed the old store file {}", gone.display()));
            out.stores.push(gone);
        }
    } else {
        // renamed first, so that a removal that stops half way leaves nothing that is taken for a store
        let going = folder.with_extension(format!("{number}{REMOVING}"));
        eitri::fs::rename(b, &folder, &going)
            .map_err(|e| villa::Error::io(format!("{}: {e}", folder.display())))?;
        remove(b, &going)?;
        say(&format!(
            "removed the old store folder {}",
            folder.display()
        ));
        out.stores.push(folder);
    }
    drop(lease);
    Ok(())
}
