//! Step 15 of the update: the versions and the backup sets that are no longer needed, and once the debris of the old
//! installs (design §6.2, §9 answer 5).

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use super::swap::Layout;

/// Versions kept besides `current` and `previous`.
pub const KEEP_VERSIONS: usize = 3;
/// Backup sets (`backup/pre-<commit>/`) kept.
pub const KEEP_BACKUP_SETS: usize = 3;
/// The kept sets use at most this many bytes; the oldest kept set goes while they use more (the newest never goes).
pub const BACKUP_CAP: u64 = 5 << 30;
/// The file that says the old debris was removed.
pub const DEBRIS_DONE: &str = ".debris-cleaned";

/// What a clean removed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cleaned {
    pub versions: Vec<String>,
    pub backup_sets: Vec<String>,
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

fn modified(path: &Path) -> SystemTime {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .unwrap_or(SystemTime::UNIX_EPOCH)
}

/// The folders under DIR whose names pass KEEP, newest first.
fn folders(dir: &Path, keep: impl Fn(&str) -> bool) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter(|e| keep(&e.file_name().to_string_lossy()))
        .map(|e| e.path())
        .collect();
    found.sort_by_key(|p| std::cmp::Reverse(modified(p)));
    found
}

/// What the files under PATH take (the apparent size).
pub fn bytes_under(path: &Path) -> u64 {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return 0;
    };
    if meta.is_file() {
        return meta.len();
    }
    if !meta.is_dir() {
        return 0;
    }
    std::fs::read_dir(path)
        .map(|entries| entries.flatten().map(|e| bytes_under(&e.path())).sum())
        .unwrap_or(0)
}

fn remove(path: &Path) -> villa::Result<()> {
    let meta = std::fs::symlink_metadata(path)
        .map_err(|e| villa::Error::io(format!("{}: {e}", path.display())))?;
    let done = if meta.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    };
    done.map_err(|e| villa::Error::io(format!("{}: {e}", path.display())))
}

fn name_of(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The entries of DIR named `PREFIX*SUFFIX`.
fn matching(dir: &Path, prefix: &str, suffix: &str) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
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

/// The debris of the old installs: the `.bak-*` copies of the binary and the bundle, the `pre-<commit>/` and `aside-*`
/// folders beside the data, and the files of the old layouts under the state folder.
pub fn debris(layout: &Layout, state: &Path) -> Vec<PathBuf> {
    let root = &layout.root;
    let mut all = Vec::new();
    all.extend(matching(root, "ratatoskr.bak-", ""));
    all.extend(matching(&root.join("bin"), "ratatoskr.bak-", ""));
    // `bundle/sleipnir.bak-2026…`: what follows `.bak-` is a date
    all.extend(matching_contains(&root.join("bundle"), ".bak-"));
    all.extend(matching(root, "pre-", ""));
    all.extend(matching(root, "aside-", ""));
    // the old layouts' files: no store row names them
    for f in matching(&state.join("search"), "", ".db") {
        all.push(f);
    }
    for f in matching(&state.join("code"), "work-", ".db") {
        all.push(f);
    }
    all.sort();
    all.dedup();
    all
}

fn matching_contains(dir: &Path, part: &str) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().contains(part))
        .map(|e| e.path())
        .collect()
}

/// The versions and backup sets that go, the old debris once. SAY is told each thing before it is removed.
pub fn clean(layout: &Layout, state: &Path, say: &mut dyn FnMut(&str)) -> villa::Result<Cleaned> {
    let mut out = Cleaned::default();
    // versions: current, previous and the newest three others stay; a staging folder never does
    let keep_ids: Vec<String> = [layout.current_id(), layout.previous_id()]
        .into_iter()
        .flatten()
        .collect();
    let mut others = 0;
    for dir in folders(&layout.versions(), |_| true) {
        let name = name_of(&dir);
        if name.ends_with(".new") {
            remove(&dir)?;
            continue;
        }
        if keep_ids.contains(&name) {
            continue;
        }
        others += 1;
        if others > KEEP_VERSIONS {
            say(&format!("removing the old version {name}"));
            remove(&dir)?;
            out.versions.push(name);
        }
    }
    // backup sets: the newest three stay, then the oldest of those goes while they use more than the cap
    let sets = folders(&layout.backup_root(), |n| n.starts_with("pre-"));
    let (kept, old) = sets.split_at(sets.len().min(KEEP_BACKUP_SETS));
    for dir in old {
        say(&format!("removing the old backup set {}", name_of(dir)));
        remove(dir)?;
        out.backup_sets.push(name_of(dir));
    }
    let mut kept: Vec<&PathBuf> = kept.iter().collect();
    while kept.len() > 1 && kept.iter().map(|d| bytes_under(d)).sum::<u64>() > BACKUP_CAP {
        let oldest = kept.pop().expect("more than one set");
        say(&format!(
            "removing the backup set {}: the sets use more than {} GiB",
            name_of(oldest),
            BACKUP_CAP >> 30
        ));
        remove(oldest)?;
        out.backup_sets.push(name_of(oldest));
    }
    // the old debris, listed and then removed, once
    let done = layout.root.join(DEBRIS_DONE);
    if !done.exists() {
        let found = debris(layout, state);
        for p in &found {
            say(&format!("removing {}", p.display()));
        }
        for p in &found {
            remove(p)?;
        }
        eitri::fs::write(&done, "the debris of the old installs was removed once\n")
            .map_err(|e| villa::Error::io(format!("{}: {e}", done.display())))?;
        out.debris = found;
    }
    Ok(out)
}
