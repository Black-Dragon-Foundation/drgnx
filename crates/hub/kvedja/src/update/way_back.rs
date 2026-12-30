//! A way back: from the current version and its store folders to an older one and its folders. Nothing is copied back:
//! the older folders are there as they were. Before the one write that makes the older version current, the counters of
//! the older stores are raised so that no client takes their state for older than what it saw, and the allow-lists of now
//! replace the older ones.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use leidangr::runners::job::Store;
use runstav::install::{Place, State, Version};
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

/// The segments of the streams' event log in FOLDER, each with its length. A folder that is not there holds none; any
/// other error of a read is an error: a log that does not read is not an empty one.
fn segments(b: &saman::Blocking, folder: &Path) -> villa::Result<BTreeMap<PathBuf, u64>> {
    let wrong = |at: &Path, e: std::io::Error| villa::Error::io(format!("{}: {e}", at.display()));
    let entries = |dir: &Path| -> villa::Result<Vec<std::fs::DirEntry>> {
        match eitri::fs::read_dir(b, dir) {
            Ok(all) => all
                .collect::<std::io::Result<Vec<_>>>()
                .map_err(|e| wrong(dir, e)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(wrong(dir, e)),
        }
    };
    let mut found = BTreeMap::new();
    for stream in entries(folder)? {
        let path = stream.path();
        if !stream.file_type().map_err(|e| wrong(&path, e))?.is_dir() {
            continue;
        }
        for file in entries(&path)? {
            let name = file.file_name().to_string_lossy().into_owned();
            if name.starts_with("events.") && name.ends_with(".seg") {
                let len = file.metadata().map_err(|e| wrong(&file.path(), e))?.len();
                found.insert(PathBuf::from(stream.file_name()).join(name), len);
            }
        }
    }
    Ok(found)
}

/// What a way back goes to: the version with its folders, and whether the streams stay in the newer folder.
pub struct Target {
    pub version: Version,
    /// The event log grew since the older copy: no older `streams.db` goes over it, so the older version runs without
    /// the streams and their store and log stay whole.
    pub streams_kept: bool,
    /// The number of the older streams folder, which stays when the newer one serves.
    pub older_streams: u32,
}

/// The way back from FROM to TO, under the folders of STORES. A version that reads the state file keeps the newer
/// streams folder when the event log grew since its own and lost nothing of it: each older segment is there with at
/// least its length. A version from before the file reads only number 0.
pub fn target(
    b: &saman::Blocking,
    stores: &Stores,
    from: &Version,
    to: &Version,
) -> villa::Result<Target> {
    let mut version = to.clone();
    let mut streams_kept = false;
    if to.form > 0 && from.folder(Kind::Streams)?.number != to.folder(Kind::Streams)?.number {
        let newer = segments(b, &stores_of(stores, from)?.folder(Kind::Streams))?;
        let older = segments(b, &stores_of(stores, to)?.folder(Kind::Streams))?;
        let holds_all = older
            .iter()
            .all(|(path, len)| newer.get(path).is_some_and(|n| n >= len));
        if newer != older && holds_all {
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
        older_streams: to.folder(Kind::Streams)?.number,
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
        lines.push("  texts that you removed since then are there again".to_string());
        lines.extend(changed.iter().filter_map(|k| comes_back(*k)));
        let mut left = left_folders(stores, from, &changed)?;
        if target.streams_kept {
            let mut numbers = to.numbers()?;
            numbers = numbers.in_folder(Kind::Streams, target.older_streams);
            left.push(
                stores
                    .renumbered(numbers)
                    .folder(Kind::Streams)
                    .display()
                    .to_string(),
            );
        }
        lines.push(format!(
            "  the newer folders stay until the next checked update: {}",
            left.join(", ")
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

/// What the older copy of the store KIND gives back that may have been taken since.
fn comes_back(kind: Kind) -> Option<String> {
    let what = match kind {
        Kind::Work => "grants of the work graph that you took back since then are there again",
        Kind::Jobs => "the allow-lists of now replace the older ones",
        Kind::Decisions => {
            "plugin approvals, consents and budgets that you changed or took back since then are as before"
        }
        Kind::Search => "search consents that you took back since then are there again",
        Kind::Runtime => "registrations and settings of the hub are as before",
        Kind::Operations => {
            "changes that you kept or undid since then are not in the review's list"
        }
        Kind::Streams => return None,
    };
    Some(format!("  {what}"))
}

fn left_folders(stores: &Stores, from: &Version, changed: &[Kind]) -> villa::Result<Vec<String>> {
    let from = stores_of(stores, from)?;
    Ok(changed
        .iter()
        .map(|k| from.folder(*k).display().to_string())
        .collect())
}

/// What the jobs store of the version that is left holds: its counter and its allow-lists, as they were read.
#[derive(Clone, Debug)]
pub struct JobsNow {
    epoch: u64,
    lists: BTreeMap<(String, String), Vec<String>>,
    /// The lists that do not read, said to the user: nothing on them is allowed.
    lines: Vec<String>,
}

/// The jobs store at FILE, read. A file that is missing, empty, or has no table or no counter is an error: then neither
/// its lists nor its counter are known.
pub fn jobs_now(b: &saman::Blocking, file: &Path) -> villa::Result<JobsNow> {
    let wrong =
        |why: &str| villa::Error::invalid(format!("{} cannot be read: {why}", file.display()));
    if !eitri::fs::metadata(b, file).is_ok_and(|m| m.len() > 0) {
        return Err(wrong("it is missing or empty"));
    }
    if !Store::holds_allow_at(b, file) {
        return Err(wrong(
            "it holds no allow-list table or it is not a database",
        ));
    }
    let epoch = number_of(file, "epoch")?.ok_or_else(|| wrong("it holds no counter (epoch)"))?;
    let (rows, lost) = Store::allow_rows_at(b, file)?;
    let mut lists: BTreeMap<(String, String), Vec<String>> = rows
        .into_iter()
        .map(|(project, class, values)| ((project, class), values))
        .collect();
    let mut lines = Vec::new();
    for bad in &lost {
        // nothing on a list that cannot be read is allowed, and the older list does not come back for it
        if let [project, class] = bad.keys.as_slice() {
            lists.insert((project.clone(), class.clone()), Vec::new());
        }
        lines.push(format!(
            "WARNING: {} could not be read ({}): nothing on that allow-list is allowed until you set it again (`drgnx jobs allow`)",
            bad.name(),
            bad.why
        ));
    }
    Ok(JobsNow {
        epoch,
        lists,
        lines,
    })
}

/// The allow-lists of NOW written into TO's jobs store, replacing them whole: a list that the user removed stays
/// removed. With no NOW, every list is empty: no older permission comes back. TO's file is opened here, so no lease on
/// it is held.
fn carry_lists(
    b: &saman::Blocking,
    now: Option<&JobsNow>,
    to: &Stores,
) -> villa::Result<Vec<String>> {
    let target = to.file(Kind::Jobs);
    if !Store::holds_allow_at(b, &target) {
        return Ok(Vec::new());
    }
    let (older, _) = Store::allow_rows_at(b, &target)?;
    let mut all: BTreeMap<(String, String), Vec<String>> = older
        .into_iter()
        .map(|(project, class, _)| ((project, class), Vec::new()))
        .collect();
    let mut lines = Vec::new();
    if let Some(now) = now {
        all.extend(now.lists.clone());
        lines.extend(now.lines.iter().cloned());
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

/// The number under KEY in the store at PATH; none when it is not there or is no number.
fn number_of(path: &Path, key: &str) -> villa::Result<Option<u64>> {
    let wrong = |e: urdr::Error| villa::Error::io(format!("{}: {e}", path.display()));
    let c = urdr::open_probe(path).map_err(wrong)?;
    Ok(urdr::meta(&c, key)
        .map_err(wrong)?
        .and_then(|v| v.trim().parse().ok()))
}

/// The older stores made ready, before the write that makes TARGET current: a new `instance` for each that comes back,
/// an `epoch` of the jobs store above the newer one's, and the allow-lists of now. START is what the jobs store held
/// when this command started: it stands in when the store of now does not read. A stop part way changes no version and
/// costs nothing: it is done again.
pub fn prepare(
    b: &saman::Blocking,
    stores: &Stores,
    from: &Version,
    target: &Target,
    start: Option<&JobsNow>,
) -> villa::Result<Vec<String>> {
    let changed = moved(from, &target.version)?;
    let (now, older) = (
        stores_of(stores, from)?,
        stores_of(stores, &target.version)?,
    );
    let mut lines = Vec::new();
    let mut jobs = None;
    if changed.contains(&Kind::Jobs) {
        match (jobs_now(b, &now.file(Kind::Jobs)), start) {
            (Ok(read), _) => jobs = Some(read),
            (Err(e), Some(start)) => {
                lines.push(format!(
                    "WARNING: {e}. The allow-lists that this command read when it started are used"
                ));
                jobs = Some(start.clone());
            }
            (Err(e), None) => lines.push(format!(
                "WARNING: {e}. Every allow-list is empty now (`drgnx jobs allow` sets one again)"
            )),
        }
    }
    for kind in &changed {
        let file = older.file(*kind);
        if !eitri::fs::present(b, &file) {
            continue;
        }
        let wrong = |e: urdr::Error| villa::Error::io(format!("{}: {e}", file.display()));
        let epoch = if *kind == Kind::Jobs {
            let above = jobs
                .as_ref()
                .map_or(0, |j| j.epoch)
                .max(start.map_or(0, |s| s.epoch))
                .max(number_of(&file, "epoch")?.unwrap_or(0));
            Some(above.saturating_add(1).to_string())
        } else {
            None
        };
        let meta: Vec<(&str, &str)> = epoch.iter().map(|e| ("epoch", e.as_str())).collect();
        urdr::schema::stamp(&file, &meta, true).map_err(wrong)?;
    }
    if changed.contains(&Kind::Jobs) {
        lines.extend(carry_lists(b, jobs.as_ref(), &older)?);
    }
    Ok(lines)
}

/// The state after the way back from FROM to TARGET: the older version is current and checked, nothing is before it, and
/// what it left stays until the next checked update, with what PRIOR, the state before, kept for the same time.
pub fn state_after(
    from: &Version,
    target: &Target,
    checked: bool,
    prior: Option<&State>,
) -> villa::Result<State> {
    let mut held: BTreeSet<Place> = prior.iter().flat_map(|s| &s.held).cloned().collect();
    let mut versions: BTreeSet<String> = prior
        .iter()
        .flat_map(|s| &s.held_versions)
        .cloned()
        .collect();
    if let Some(left) = prior.and_then(|s| s.left.as_ref()) {
        held.extend(places_of(left)?.into_iter().map(place));
        versions.insert(left.id.clone());
    }
    if target.streams_kept {
        held.insert(place((Kind::Streams, target.older_streams)));
    }
    Ok(State {
        form: runstav::install::FORM,
        needs: runstav::install::FORM,
        current: target.version.clone(),
        checked,
        before: None,
        left: Some(from.clone()),
        held: held.into_iter().collect(),
        held_versions: versions.into_iter().collect(),
        retired: prior.map_or_else(Vec::new, |s| s.retired.clone()),
        linked: false,
    })
}

fn place((kind, number): (Kind, u32)) -> Place {
    Place {
        store: kind.name().to_string(),
        number,
    }
}

/// The store that NAME names.
pub fn kind_of(name: &str) -> Option<Kind> {
    Kind::ALL.into_iter().find(|k| k.name() == name)
}

/// The folder of each store of VERSION. A store that it names no folder for is an error: nothing is judged from a list
/// that leaves one out.
pub fn places_of(version: &Version) -> villa::Result<BTreeSet<(Kind, u32)>> {
    Kind::ALL
        .into_iter()
        .map(|kind| Ok((kind, version.folder(kind)?.number)))
        .collect()
}

/// Each folder that STATE says stays: those of its versions and those that it holds.
pub fn named(state: Option<&State>) -> villa::Result<BTreeSet<(Kind, u32)>> {
    let mut all = BTreeSet::new();
    let Some(state) = state else {
        return Ok(all);
    };
    let versions = std::iter::once(&state.current)
        .chain(state.before.as_ref())
        .chain(state.left.as_ref());
    for v in versions {
        all.extend(places_of(v)?);
    }
    for held in &state.held {
        if let Some(kind) = kind_of(&held.store) {
            all.insert((kind, held.number));
        }
    }
    Ok(all)
}
