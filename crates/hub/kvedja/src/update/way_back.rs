//! A way back: from the current version and its store folders to an older one and its folders. Nothing is copied back:
//! the older folders are there as they were. Before the one write that makes the older version current, the counters of
//! the older stores are raised so that no client takes their state for older than what it saw, and the allow-lists of now
//! replace the older ones.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use leidangr::runners::job::Store;
use runstav::install::{Folder, State, Version};
use runstav::stores::{Kind, Stores};

use super::guard::STREAMS_OFF;

/// The stores of VERSION under the folders of STORES.
pub fn stores_of(stores: &Stores, version: &Version) -> villa::Result<Stores> {
    Ok(stores.renumbered(version.numbers()?))
}

/// The stores whose folder differs between FROM and TO.
pub fn moved(from: &Version, to: &Version) -> villa::Result<Vec<Kind>> {
    let mut kinds = Vec::new();
    for kind in Kind::ALL {
        if from.folder(kind)?.number != to.folder(kind)?.number {
            kinds.push(kind);
        }
    }
    Ok(kinds)
}

/// The segments of the streams' event log in FOLDER, each with its length.
fn segments(b: &saman::Blocking, folder: &Path) -> BTreeMap<PathBuf, u64> {
    let entries = |dir: &Path| {
        eitri::fs::read_dir(b, dir)
            .into_iter()
            .flatten()
            .flatten()
            .collect::<Vec<_>>()
    };
    let mut found = BTreeMap::new();
    for stream in entries(folder) {
        if !stream.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        for file in entries(&stream.path()) {
            let name = file.file_name().to_string_lossy().into_owned();
            if name.starts_with("events.") && name.ends_with(".seg") {
                let len = file.metadata().map_or(0, |m| m.len());
                found.insert(PathBuf::from(stream.file_name()).join(name), len);
            }
        }
    }
    found
}

/// What a way back goes to: the version with its folders, and whether the streams stay in the newer folder.
pub struct Target {
    pub version: Version,
    /// The event log grew since the older copy: no older `streams.db` goes over it, so the older version runs without
    /// the streams and their store and log stay whole.
    pub streams_kept: bool,
}

/// The way back from FROM to TO, under the folders of STORES. A version that reads the state file keeps the newer
/// streams folder when the event log grew since its own; a version from before the file reads only number 0.
pub fn target(
    b: &saman::Blocking,
    stores: &Stores,
    from: &Version,
    to: &Version,
) -> villa::Result<Target> {
    let mut version = to.clone();
    let mut streams_kept = false;
    if to.form > 0 && from.folder(Kind::Streams)?.number != to.folder(Kind::Streams)?.number {
        let newer = segments(b, &stores_of(stores, from)?.folder(Kind::Streams));
        let older = segments(b, &stores_of(stores, to)?.folder(Kind::Streams));
        if newer != older {
            streams_kept = true;
            version.stores.insert(
                Kind::Streams.name().to_string(),
                from.folder(Kind::Streams)?,
            );
        }
    }
    Ok(Target {
        version,
        streams_kept,
    })
}

/// What the user is told before the yes: per store that comes back the time of its copy and what is lost.
pub fn texts(
    stores: &Stores,
    from: &Version,
    target: &Target,
    now: u64,
) -> villa::Result<Vec<String>> {
    let to = &target.version;
    let mut lines = Vec::new();
    let changed = moved(from, to)?;
    if changed.is_empty() {
        lines.push("  no store changes: none of your data is lost".to_string());
    }
    for kind in &changed {
        let name = kind.name();
        // the copy that the newer version made from TO's folder
        let when = match from.folder(*kind)?.copied {
            Some(at) => format!(
                "as it was on {} ({} days ago)",
                stund::rfc3339(at),
                now.saturating_sub(at) / 86_400
            ),
            None => "as it was before the update".to_string(),
        };
        lines.push(format!(
            "WARNING: the {name} store comes back {when}: all writes to it since then are lost in version {}",
            to.id
        ));
    }
    if !changed.is_empty() {
        lines.push(
            "  permissions (plugins, decisions) and texts that you removed since then are there again"
                .to_string(),
        );
        if changed.contains(&Kind::Jobs) {
            lines.push("  the allow-lists of now replace the older ones".to_string());
        }
        lines.push(format!(
            "  the newer folders stay until the next checked update: {}",
            left_folders(stores, from, &changed)?.join(", ")
        ));
    }
    if target.streams_kept {
        lines.push(format!("WARNING: {STREAMS_OFF}"));
    } else if to.form == 0 && changed.contains(&Kind::Streams) {
        lines.push(format!(
            "WARNING: version {} reads the edit history of before the update; what was written since stays in {}, which it does not read",
            to.id,
            stores_of(stores, from)?.folder(Kind::Streams).display()
        ));
    }
    Ok(lines)
}

fn left_folders(stores: &Stores, from: &Version, changed: &[Kind]) -> villa::Result<Vec<String>> {
    let from = stores_of(stores, from)?;
    Ok(changed
        .iter()
        .map(|k| from.folder(*k).display().to_string())
        .collect())
}

/// The allow-lists of FROM's jobs store written into TO's, replacing them whole: a list that the user removed stays
/// removed. The lines to say. TO's file is opened here, so no lease on it is held.
fn carry_lists(b: &saman::Blocking, from: &Stores, to: &Stores) -> villa::Result<Vec<String>> {
    let (source, target) = (from.file(Kind::Jobs), to.file(Kind::Jobs));
    if !Store::holds_allow_at(b, &target) {
        return Ok(Vec::new());
    }
    let (rows, lost) = Store::allow_rows_at(b, &source)?;
    let (older, _) = Store::allow_rows_at(b, &target)?;
    let mut all: BTreeMap<(String, String), Vec<String>> = older
        .into_iter()
        .map(|(project, class, _)| ((project, class), Vec::new()))
        .collect();
    all.extend(
        rows.into_iter()
            .map(|(project, class, values)| ((project, class), values)),
    );
    let mut lines = Vec::new();
    for bad in &lost {
        // nothing on a list that cannot be read is allowed, and the older list does not come back for it
        if let [project, class] = bad.keys.as_slice() {
            all.insert((project.clone(), class.clone()), Vec::new());
        }
        lines.push(format!(
            "WARNING: {} could not be read ({}): nothing on that allow-list is allowed until you set it again (`drgnx jobs allow`)",
            bad.name(),
            bad.why
        ));
    }
    let all: Vec<leidangr::runners::job::tables::AllowRow> = all
        .into_iter()
        .map(|((project, class), values)| (project, class, values))
        .collect();
    if all.is_empty() {
        return Ok(lines);
    }
    let failed = Store::carry_allow_at(b, &target, &leidangr::jobs_db::SCHEMA, &all)?;
    for (project, class, e) in &failed {
        lines.push(format!(
            "WARNING: the {class} allow-list of project {project} was not written: {e}"
        ));
    }
    Ok(lines)
}

fn number_of(path: &Path, key: &str) -> villa::Result<u64> {
    let wrong = |e: urdr::Error| villa::Error::io(format!("{}: {e}", path.display()));
    let c = urdr::open_probe(path).map_err(wrong)?;
    Ok(urdr::meta(&c, key)
        .map_err(wrong)?
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(0))
}

/// The older stores made ready, before the write that makes TARGET current: a new `instance` for each that comes back,
/// an `epoch` of the jobs store above the newer one's, and the allow-lists of now. A stop part way changes no version
/// and costs nothing: it is done again.
pub fn prepare(
    b: &saman::Blocking,
    stores: &Stores,
    from: &Version,
    target: &Target,
) -> villa::Result<Vec<String>> {
    let changed = moved(from, &target.version)?;
    let (now, older) = (
        stores_of(stores, from)?,
        stores_of(stores, &target.version)?,
    );
    let mut lines = Vec::new();
    for kind in &changed {
        let file = older.file(*kind);
        if !eitri::fs::present(b, &file) {
            continue;
        }
        let wrong = |e: urdr::Error| villa::Error::io(format!("{}: {e}", file.display()));
        let epoch = if *kind == Kind::Jobs && eitri::fs::present(b, now.file(Kind::Jobs)) {
            let above = number_of(&now.file(Kind::Jobs), "epoch")?.max(number_of(&file, "epoch")?);
            Some(above.saturating_add(1).to_string())
        } else {
            None
        };
        let meta: Vec<(&str, &str)> = epoch.iter().map(|e| ("epoch", e.as_str())).collect();
        urdr::schema::stamp(&file, &meta, true).map_err(wrong)?;
    }
    if changed.contains(&Kind::Jobs) {
        lines.extend(carry_lists(b, &now, &older)?);
    }
    Ok(lines)
}

/// The state after the way back from FROM to TARGET: the older version is current and checked, nothing is before it, and
/// what it left stays until the next checked update.
pub fn state_after(from: &Version, target: &Target, checked: bool) -> State {
    State {
        form: runstav::install::FORM,
        needs: runstav::install::FORM,
        current: target.version.clone(),
        checked,
        before: None,
        left: Some(from.clone()),
        linked: false,
    }
}

/// Each folder that a version of STATE names, by store and number.
pub fn named(state: Option<&State>) -> BTreeSet<(Kind, u32)> {
    let mut all = BTreeSet::new();
    let versions = state.into_iter().flat_map(|s| {
        std::iter::once(&s.current)
            .chain(s.before.as_ref())
            .chain(s.left.as_ref())
    });
    for v in versions {
        for kind in Kind::ALL {
            if let Ok(Folder { number, .. }) = v.folder(kind) {
                all.insert((kind, number));
            }
        }
    }
    all
}
