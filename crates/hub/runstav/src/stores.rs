//! Where the hub's stores are: the one owner of their paths. No other file builds one.
//!
//! Each store has a folder number of its own. Number 0 is the place that the store always had (`<data>/work.db`,
//! `<state>/hub/jobs.db`, `<state>/hub/streams/`); a store with another number is in `stores/<name>.<number>/`, on the
//! same side ([`Kind::in_data`]). An update moves a store that it changes into a folder with a new number.
//!
//! The older folder of a store stays where it was. So a process that does not know the numbers would open the older store
//! and write into it. For that reason there is no path without [`Numbers`], and they have no default: the hub reads them
//! once and gives them to its processes in their start arguments.
//!
//! The stores that the hub makes again from another source (`code/`, `vectors/`, the history indexes) have no number: they
//! are not here.

use crate::paths::{Env, data_dir, state_dir};
use std::fmt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::str::FromStr;

/// A store whose folder has a number.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind {
    /// The work graph.
    Work,
    /// The runners' jobs.
    Jobs,
    /// The hub's sessions, registrations and settings of now.
    Runtime,
    /// What the user decided in the hub.
    Decisions,
    /// What the user decided for the search.
    Search,
    /// The streams: the file, the folder of segments of each stream, and the key of the seals.
    Streams,
    /// The operation list of the review and the undo.
    Operations,
}

impl Kind {
    pub const ALL: [Kind; 7] = [
        Kind::Work,
        Kind::Jobs,
        Kind::Runtime,
        Kind::Decisions,
        Kind::Search,
        Kind::Streams,
        Kind::Operations,
    ];

    /// The name of the store: of its file with no `.db`, and of its numbered folders.
    pub const fn name(self) -> &'static str {
        match self {
            Kind::Work => "work",
            Kind::Jobs => "jobs",
            Kind::Runtime => "runtime",
            Kind::Decisions => "decisions",
            Kind::Search => "search",
            Kind::Streams => "streams",
            Kind::Operations => "operations",
        }
    }

    /// Whether the store is under the data folder; the others are under the hub's folder (`<state>/hub`).
    pub const fn in_data(self) -> bool {
        matches!(self, Kind::Work)
    }

    /// The kind whose file has the path REL at number 0, from the data folder (IN_DATA) or the state folder.
    pub fn placed(in_data: bool, rel: &str) -> Option<Kind> {
        let first = Stores::at("", "hub", Numbers::WITHOUT_STATE_FILE);
        Kind::ALL
            .into_iter()
            .find(|k| k.in_data() == in_data && first.file(*k) == Path::new(rel))
    }
}

/// The file in the streams' folder that holds the key of the seals.
pub const SEAL_KEY: &str = "seal.key";

/// The variable that gives the numbers of an install in a test, as [`Numbers`] writes them.
#[cfg(any(test, feature = "test-hooks"))]
pub const TEST_NUMBERS: &str = "DRGNX_TEST_STORE_NUMBERS";

/// What [`Numbers::WITHOUT_STATE_FILE`] is in a start argument.
const WITHOUT: &str = "without-state-file";

/// The folder number of each store of an install, and whether a store that is not there may be made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Numbers {
    /// In the order of [`Kind::ALL`].
    of: [u32; Kind::ALL.len()],
    /// In the order of [`Kind::ALL`]: a store that was not there when its state was written may be made.
    may_be_made: [bool; Kind::ALL.len()],
}

impl Numbers {
    /// An install that has no state file: each store is at the place that it always had, and may be made.
    pub const WITHOUT_STATE_FILE: Numbers = Numbers {
        of: [0; Kind::ALL.len()],
        may_be_made: [true; Kind::ALL.len()],
    };

    /// The numbers of the install that ENV names: those of its state file ([`crate::install`]), or
    /// [`Numbers::WITHOUT_STATE_FILE`] when it has none, or when the program that the file names does not read it. With
    /// no state file, a numbered folder is an error: only the file says which folder of a store is current.
    pub fn of_install(b: &saman::Blocking, env: &Env) -> villa::Result<Numbers> {
        #[cfg(any(test, feature = "test-hooks"))]
        if let Some(said) = env.get(TEST_NUMBERS) {
            return said.parse();
        }
        Ok(match crate::install::read(b, &data_dir(env))? {
            Some(state) if state.current.form > 0 => state.current.numbers()?,
            Some(_) => Numbers::WITHOUT_STATE_FILE,
            None => {
                lost_record(b, env)?;
                Numbers::WITHOUT_STATE_FILE
            }
        })
    }

    /// Each store in the folder that `of` names, made again only where `may_be_made` says so: what a state file holds.
    pub(crate) fn from_state(
        of: [u32; Kind::ALL.len()],
        may_be_made: [bool; Kind::ALL.len()],
    ) -> Numbers {
        Numbers { of, may_be_made }
    }

    /// The folder number of KIND.
    pub fn number(&self, kind: Kind) -> u32 {
        self.of[kind as usize]
    }

    /// These numbers with KIND in the folder NUMBER, where it must be there: what the update's copy of a store is.
    pub fn in_folder(mut self, kind: Kind, number: u32) -> Numbers {
        self.of[kind as usize] = number;
        self.may_be_made[kind as usize] = false;
        self
    }

    /// These numbers with KIND in the folder NUMBER, as a state file has them: each store must be there.
    #[cfg(any(test, feature = "test-support"))]
    pub fn with(mut self, kind: Kind, number: u32) -> Numbers {
        self.may_be_made = [false; Kind::ALL.len()];
        self.in_folder(kind, number)
    }
}

/// As a start argument has them: `without-state-file`, or the number of each store (`work=3,jobs=0,…`), with a `?` after
/// the number of a store that may be made.
impl fmt::Display for Numbers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if *self == Numbers::WITHOUT_STATE_FILE {
            return f.write_str(WITHOUT);
        }
        for (at, kind) in Kind::ALL.into_iter().enumerate() {
            let comma = if at == 0 { "" } else { "," };
            let may = if self.may_be_made[at] { "?" } else { "" };
            write!(f, "{comma}{}={}{may}", kind.name(), self.of[at])?;
        }
        Ok(())
    }
}

/// Each store is named, in the order of [`Kind::ALL`]: a list that leaves one out is no list.
impl FromStr for Numbers {
    type Err = villa::Error;

    fn from_str(said: &str) -> villa::Result<Numbers> {
        if said == WITHOUT {
            return Ok(Numbers::WITHOUT_STATE_FILE);
        }
        let wrong =
            || villa::Error::invalid(format!("these are not the numbers of the stores: {said:?}"));
        let words: Vec<&str> = said.split(',').collect();
        if words.len() != Kind::ALL.len() {
            return Err(wrong());
        }
        let mut numbers = Numbers::WITHOUT_STATE_FILE;
        for ((at, kind), word) in Kind::ALL.into_iter().enumerate().zip(words) {
            let rest = word
                .strip_prefix(kind.name())
                .and_then(|rest| rest.strip_prefix('='))
                .ok_or_else(wrong)?;
            let (number, may) = match rest.strip_suffix('?') {
                Some(number) => (number, true),
                None => (rest, false),
            };
            numbers.of[at] = number.parse().map_err(|_| wrong())?;
            numbers.may_be_made[at] = may;
        }
        Ok(numbers)
    }
}

/// The paths of the stores of one install.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stores {
    data: PathBuf,
    hub: PathBuf,
    numbers: Numbers,
}

impl Stores {
    /// The stores of the install that ENV names, for a command: a process of the hub gets the numbers from the hub.
    pub fn of(b: &saman::Blocking, env: &Env) -> villa::Result<Stores> {
        let numbers = Numbers::of_install(b, env)?;
        Ok(Stores::at(data_dir(env), hub_dir(env), numbers))
    }

    /// The stores under the data folder DATA and the hub's folder HUB (the hub names its folder by its true name), in the
    /// folders that NUMBERS says.
    pub fn at(data: impl Into<PathBuf>, hub: impl Into<PathBuf>, numbers: Numbers) -> Stores {
        Stores {
            data: data.into(),
            hub: hub.into(),
            numbers,
        }
    }

    /// Every store under the one folder DIR, with no state file: a test's stores.
    #[cfg(any(test, feature = "test-support"))]
    pub fn under(dir: &Path) -> Stores {
        Stores::at(dir, dir, Numbers::WITHOUT_STATE_FILE)
    }

    /// Where the stores are, for the start arguments of a process of the hub.
    pub fn numbers(&self) -> &Numbers {
        &self.numbers
    }

    /// The stores of the same install in the folders that NUMBERS says: what the update's copies and another version
    /// of the record are.
    pub fn renumbered(&self, numbers: Numbers) -> Stores {
        Stores::at(self.data.clone(), self.hub.clone(), numbers)
    }

    /// The stores of the same install at their first places, where a version from before the record reads them.
    pub fn first(&self) -> Stores {
        self.renumbered(Numbers::WITHOUT_STATE_FILE)
    }

    /// The stores of the same install with KIND in the folder NUMBER: a folder that a record lists, not one that the
    /// version in use reads.
    pub fn in_folder(&self, kind: Kind, number: u32) -> Stores {
        self.renumbered(Numbers::WITHOUT_STATE_FILE.in_folder(kind, number))
    }

    /// The stores of the install that ENV names at their first places. No state file is read: what the writer of the
    /// record starts from.
    pub fn first_of(env: &Env) -> Stores {
        Stores::at(data_dir(env), hub_dir(env), Numbers::WITHOUT_STATE_FILE)
    }
    /// KIND's file for an open. A store that may be made is made by the open. Else it must be there: a store that is
    /// missing or empty is an error with its path, and nothing is made in its place. The streams must have the key of
    /// their seals too.
    pub fn to_open(&self, b: &saman::Blocking, kind: Kind) -> villa::Result<PathBuf> {
        match self.missing(b, kind) {
            None => Ok(self.file(kind)),
            Some(needed) => Err(villa::Error::not_found(format!(
                "{} is missing or empty: the {} store must be there, so it is not made again",
                needed.display(),
                kind.name()
            ))),
        }
    }

    /// The file that KIND needs and that is missing or empty, when it must be there ([`Stores::must_exist`]).
    pub fn missing(&self, b: &saman::Blocking, kind: Kind) -> Option<PathBuf> {
        if !self.must_exist(kind) {
            return None;
        }
        let key = (kind == Kind::Streams).then(|| self.folder(kind).join(SEAL_KEY));
        std::iter::once(self.file(kind))
            .chain(key)
            .find(|needed| !eitri::fs::metadata(b, needed).is_ok_and(|m| m.len() > 0))
    }

    /// Whether KIND's store that is not there is an error, not made: what the open of each store takes
    /// (`urdr::StoreSpec::must_exist`), so that a later open again keeps the rule.
    pub fn must_exist(&self, kind: Kind) -> bool {
        !self.numbers.may_be_made[kind as usize]
    }

    /// The data folder.
    pub fn data(&self) -> &Path {
        &self.data
    }

    /// The hub's folder (`<state>/hub`).
    pub fn hub(&self) -> &Path {
        &self.hub
    }

    /// The folder that holds KIND's file and the files beside it.
    pub fn folder(&self, kind: Kind) -> PathBuf {
        let base = if kind.in_data() {
            &self.data
        } else {
            &self.hub
        };
        match (self.numbers.of[kind as usize], kind) {
            (0, Kind::Streams) => self.streams_home(),
            (0, Kind::Operations) => base.join(kind.name()),
            (0, _) => base.clone(),
            (n, _) => base.join(NUMBERED).join(format!("{}.{n}", kind.name())),
        }
    }

    /// KIND's database file.
    pub fn file(&self, kind: Kind) -> PathBuf {
        self.folder(kind).join(format!("{}.db", kind.name()))
    }

    /// `<state>/hub/streams`: the editor's journals and the worktrees of the streams are here at every number. The editor
    /// finds its journals with no hub, and git holds the paths of the worktrees.
    pub fn streams_home(&self) -> PathBuf {
        streams_under(&self.hub)
    }
}

/// An error that names the state file and each numbered folder, when there is such a folder and no state file. Its steps
/// are the way out: each folder is named with the first place of its store, a line `FOLDER -> FIRST PLACE` for each.
fn lost_record(b: &saman::Blocking, env: &Env) -> villa::Result<()> {
    let (data, hub) = (data_dir(env), hub_dir(env));
    let mut found: Vec<(Kind, PathBuf)> = Vec::new();
    for side in [&data, &hub] {
        let dir = side.join(NUMBERED);
        let entries = match eitri::fs::read_dir(b, &dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(villa::Error::io(format!("{}: {e}", dir.display()))),
        };
        found.extend(entries.flatten().filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let (store, number) = name.split_once('.')?;
            let kind = Kind::ALL.into_iter().find(|k| k.name() == store)?;
            number
                .parse::<u32>()
                .is_ok_and(|n| n > 0)
                .then(|| (kind, e.path()))
        }));
    }
    if found.is_empty() {
        return Ok(());
    }
    found.sort_by(|a, b| (a.0.name(), &a.1).cmp(&(b.0.name(), &b.1)));
    let first = Stores::at(&data, &hub, Numbers::WITHOUT_STATE_FILE);
    let list: Vec<String> = found
        .iter()
        .map(|(kind, folder)| {
            format!(
                "  {} -> {}",
                folder.display(),
                first.folder(*kind).display()
            )
        })
        .collect();
    Err(villa::Error::invalid(format!(
        "{} is not there, but a store is in a numbered folder, and only that file says which folder is current. No store \
         is opened and nothing is deleted. The numbered folders, each with the first place of its store:\n{}\nPut {} \
         back from a backup of the data folder. With no backup, do these steps.\n1. For each store in the list, choose \
         what to keep: one of its folders, or what is at its first place. After `drgnx update --back`, what is at the \
         first place can be the store to keep; for such a store, leave out steps 2 and 3.\n2. Move away what is at the \
         first place of that store, and keep it: NAME.db with NAME.db-wal and NAME.db-shm; for the streams, everything \
         in that folder but `journals` and `worktrees`.\n3. Move the files of the chosen folder to the first place.\n4. \
         Move each `stores` folder to another place, and start again.",
        crate::install::path(&data).display(),
        list.join("\n"),
        crate::install::FILE,
    )))
}

/// The folder of a side that holds the numbered folders of its stores.
pub const NUMBERED: &str = "stores";

/// The end of the name of a numbered folder that is being removed.
pub const REMOVING: &str = ".removing";

/// PATH, a path in a numbered folder, as it is while that folder is being removed; none for a path in no such folder.
pub fn while_removed(path: &Path) -> Option<PathBuf> {
    let parts: Vec<_> = path.components().collect();
    let numbered = parts.iter().rposition(|p| p.as_os_str() == NUMBERED)? + 1;
    if numbered >= parts.len() {
        return None;
    }
    Some(
        parts
            .iter()
            .enumerate()
            .map(|(i, part)| {
                let mut name = part.as_os_str().to_owned();
                if i == numbered {
                    name.push(REMOVING);
                }
                name
            })
            .collect(),
    )
}

/// `<state>/hub`: where the hub's stores are, but for `work.db`.
pub fn hub_dir(env: &Env) -> PathBuf {
    state_dir(env).join("hub")
}

/// [`Stores::streams_home`] under the hub's folder HUB, for an editor that is given its folders.
pub fn streams_under(hub: &Path) -> PathBuf {
    hub.join(Kind::Streams.name())
}

/// The files of `work.db` that the data folder DATA holds for other versions: at its first place and in each numbered
/// folder, but not those in the folder of LIVE, the file in use. A version that a way back can serve keeps them, and so
/// does a text that was removed from LIVE since.
pub fn other_work_files(b: &saman::Blocking, data: &Path, live: &Path) -> Vec<PathBuf> {
    let real = |p: &Path| eitri::fs::canonicalize(b, p).unwrap_or_else(|_| p.to_path_buf());
    let live = live.parent().map(real);
    let numbered = format!("{}.", Kind::Work.name());
    let mut folders = vec![data.to_path_buf()];
    if let Ok(entries) = eitri::fs::read_dir(b, data.join(NUMBERED)) {
        folders.extend(
            entries
                .flatten()
                .filter(|e| e.file_name().to_string_lossy().starts_with(&numbered))
                .map(|e| e.path()),
        );
    }
    folders.sort();
    let mut out = Vec::new();
    for folder in folders {
        if Some(real(&folder)) == live {
            continue;
        }
        let file = Stores::at(&folder, &folder, Numbers::WITHOUT_STATE_FILE).file(Kind::Work);
        for side in ["", "-wal", "-shm"] {
            let mut name = file.clone().into_os_string();
            name.push(side);
            let path = PathBuf::from(name);
            if eitri::fs::symlink_metadata(b, &path).is_ok_and(|m| m.is_file()) {
                out.push(path);
            }
        }
    }
    out
}

/// The numbered folders under DATA and HUB that STATE, the record of the install, names nowhere: of no version, not held
/// and not listed as left. Nothing removes them, and nothing reads them.
pub fn unlisted_folders(
    b: &saman::Blocking,
    state: &crate::install::State,
    data: &Path,
    hub: &Path,
) -> Vec<PathBuf> {
    let versions = || {
        std::iter::once(&state.current)
            .chain(state.before.as_ref())
            .chain(state.left.as_ref())
    };
    let named = |kind: Kind, number: u32| {
        versions().any(|v| v.folder(kind).is_ok_and(|f| f.number == number))
            || state
                .held
                .iter()
                .any(|p| p.store == kind.name() && p.number == number)
            || state
                .retired
                .iter()
                .any(|r| r.store == kind.name() && r.number == number)
    };
    let mut out = Vec::new();
    for (side, in_data) in [(data, true), (hub, false)] {
        let Ok(entries) = eitri::fs::read_dir(b, side.join(NUMBERED)) else {
            continue;
        };
        out.extend(entries.flatten().filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let (store, number) = name.split_once('.')?;
            let kind = Kind::ALL.into_iter().find(|k| k.name() == store)?;
            let number = number.parse::<u32>().ok().filter(|n| *n > 0)?;
            (kind.in_data() == in_data && !named(kind, number)).then(|| entry.path())
        }));
    }
    out.sort();
    out
}

/// What a `work.db` file in the folder of another version is to the install.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkCopy {
    /// It can be the only copy of newer days: the folder that `update --back` left, a folder that the record does not list
    /// or that was written to after it was left, and each folder when there is no record. Nothing removes it on request.
    OnlyCopy,
    /// The store of the version that `update --back` starts.
    Before,
    /// The record lists its folder as left, and no version needs it.
    Unneeded,
}

/// What FILE, one of [`other_work_files`], is to the install of the data folder DATA.
pub fn work_copy(b: &saman::Blocking, data: &Path, file: &Path) -> WorkCopy {
    let Some(folder) = file.parent() else {
        return WorkCopy::OnlyCopy;
    };
    let prefix = format!("{}.", Kind::Work.name());
    let number = if folder == data {
        Some(0)
    } else {
        folder
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.strip_prefix(&prefix))
            .and_then(|n| n.parse::<u32>().ok())
    };
    let Some(number) = number else {
        return WorkCopy::OnlyCopy;
    };
    let Ok(Some(state)) = crate::install::read(b, data) else {
        return WorkCopy::OnlyCopy;
    };
    let of = |v: &crate::install::Version| v.folder(Kind::Work).map(|f| f.number).ok();
    let is = |store: &str, n: u32| store == Kind::Work.name() && n == number;
    if state.before.as_ref().and_then(of) == Some(number) {
        return WorkCopy::Before;
    }
    if state.left.as_ref().and_then(of) == Some(number)
        || state.held.iter().any(|p| is(&p.store, p.number))
    {
        return WorkCopy::OnlyCopy;
    }
    let Some(retired) = state.retired.iter().find(|r| is(&r.store, r.number)) else {
        return WorkCopy::OnlyCopy;
    };
    let changed_since = ["", "-wal"].iter().any(|side| {
        let at = folder.join(format!("{}.db{side}", Kind::Work.name()));
        eitri::fs::symlink_metadata(b, &at).is_ok_and(|m| {
            let secs = u64::try_from(m.mtime()).unwrap_or(0);
            let nanos = u64::try_from(m.mtime_nsec()).unwrap_or(0);
            m.len() > 0
                && secs.saturating_mul(1_000_000_000).saturating_add(nanos) > retired.changed
        })
    });
    if changed_since {
        WorkCopy::OnlyCopy
    } else {
        WorkCopy::Unneeded
    }
}

/// The files of the stores of the hub's folder HUB that the version in use does not use: its older folders, and the
/// first place of a store that has moved. For a search of them; `work.db` is [`other_work_files`]'s. The streams' files
/// are their database and segments, not their journals, worktrees or seal key. DATA holds the state file.
pub fn other_hub_files(
    b: &saman::Blocking,
    data: &Path,
    hub: &Path,
) -> villa::Result<Vec<PathBuf>> {
    let numbers = match crate::install::read(b, data)? {
        Some(state) if state.current.form > 0 => state.current.numbers()?,
        _ => Numbers::WITHOUT_STATE_FILE,
    };
    let first = Stores::at(data, hub, Numbers::WITHOUT_STATE_FILE);
    let kinds = || Kind::ALL.into_iter().filter(|k| !k.in_data());
    let mut folders: Vec<(Kind, PathBuf)> = kinds()
        .filter(|kind| numbers.number(*kind) != 0)
        .map(|kind| (kind, first.folder(kind)))
        .collect();
    let numbered = hub.join(NUMBERED);
    match eitri::fs::read_dir(b, &numbered) {
        Ok(entries) => {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                let older = name.split_once('.').and_then(|(store, number)| {
                    let kind = kinds().find(|k| k.name() == store)?;
                    // what a stopped removal left holds its text still
                    let older = match number.strip_suffix(REMOVING) {
                        Some(_) => true,
                        None => number.parse::<u32>().ok()? != numbers.number(kind),
                    };
                    older.then_some(kind)
                });
                if let Some(kind) = older {
                    folders.push((kind, entry.path()));
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(villa::Error::io(format!("{}: {e}", numbered.display()))),
    }
    let mut out = Vec::new();
    let is_file = |p: &Path| eitri::fs::symlink_metadata(b, p).is_ok_and(|m| m.is_file());
    for (kind, folder) in folders {
        if kind != Kind::Streams {
            let file = format!("{}.db", kind.name());
            out.extend(
                ["", "-wal", "-shm"]
                    .map(|side| folder.join(format!("{file}{side}")))
                    .into_iter()
                    .filter(|p| is_file(p)),
            );
            continue;
        }
        let mut to_read = vec![folder.clone()];
        while let Some(dir) = to_read.pop() {
            let Ok(entries) = eitri::fs::read_dir(b, &dir) else {
                // a folder that cannot be listed is named itself: it is not shown to be free of the text
                out.push(dir);
                continue;
            };
            for entry in entries.flatten() {
                let (name, path) = (entry.file_name(), entry.path());
                let name = name.to_string_lossy();
                if dir == folder && (name == "journals" || name == "worktrees") {
                    continue;
                }
                if entry.file_type().is_ok_and(|t| t.is_dir()) {
                    to_read.push(path);
                } else if name != SEAL_KEY && is_file(&path) {
                    out.push(path);
                }
            }
        }
    }
    out.sort();
    Ok(out)
}

/// [`Stores::streams_home`] of the install that ENV names: it has no number, so an editor finds it with no read.
pub fn streams_home(env: &Env) -> PathBuf {
    streams_under(&hub_dir(env))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stores() -> Stores {
        Stores::at("/data", "/state/hub", Numbers::WITHOUT_STATE_FILE)
    }

    fn moved(kind: Kind, number: u32) -> Stores {
        let numbers = Numbers::WITHOUT_STATE_FILE.with(kind, number);
        Stores::at("/data", "/state/hub", numbers)
    }

    #[test]
    fn number_0_is_the_place_that_each_store_always_had() {
        let files: Vec<PathBuf> = Kind::ALL.map(|k| stores().file(k)).into();
        let want = [
            "/data/work.db",
            "/state/hub/jobs.db",
            "/state/hub/runtime.db",
            "/state/hub/decisions.db",
            "/state/hub/search.db",
            "/state/hub/streams/streams.db",
            "/state/hub/operations/operations.db",
        ];
        assert_eq!(files, want.map(PathBuf::from));
    }

    #[test]
    fn the_environment_names_the_two_folders() {
        let env = Env::new(
            &[
                (stig::HOME_VAR, "/hm"),
                ("DRGNX_DATA_DIR", "/d"),
                (stig::Xdg::State.var(), "/xs"),
            ],
            1,
        );
        let s = saman::entry(|b| Stores::of(b, &env)).unwrap().unwrap();
        assert_eq!(s.file(Kind::Work), Path::new("/d/work.db"));
        assert_eq!(
            s.file(Kind::Runtime),
            state_dir(&env).join("hub").join("runtime.db")
        );
    }

    #[test]
    fn a_number_moves_one_store_and_no_other() {
        for (at, kind) in Kind::ALL.into_iter().enumerate() {
            assert_eq!(kind as usize, at, "the numbers are in the order of ALL");
            let moved = moved(kind, 3);
            let base = if kind.in_data() {
                "/data"
            } else {
                "/state/hub"
            };
            let name = kind.name();
            assert_eq!(
                moved.file(kind),
                PathBuf::from(format!("{base}/stores/{name}.3/{name}.db"))
            );
            for other in Kind::ALL.into_iter().filter(|k| *k != kind) {
                assert_eq!(moved.file(other), stores().file(other));
            }
        }
    }

    #[test]
    fn the_journals_and_the_worktrees_stay_when_the_streams_move() {
        let moved = moved(Kind::Streams, 2);
        assert_eq!(moved.streams_home(), stores().streams_home());
        assert_eq!(moved.streams_home(), stores().folder(Kind::Streams));
        assert!(
            !moved
                .folder(Kind::Streams)
                .starts_with(moved.streams_home())
        );
    }

    #[test]
    fn a_kind_is_found_by_its_place_on_its_own_side_only() {
        assert_eq!(Kind::placed(true, "work.db"), Some(Kind::Work));
        assert_eq!(Kind::placed(false, "work.db"), None);
        assert_eq!(Kind::placed(false, "hub/jobs.db"), Some(Kind::Jobs));
        assert_eq!(Kind::placed(true, "hub/jobs.db"), None);
        assert_eq!(
            Kind::placed(false, "hub/streams/streams.db"),
            Some(Kind::Streams)
        );
        assert_eq!(Kind::placed(false, "hub/history.db"), None);
    }

    #[test]
    fn the_numbers_of_a_start_argument_are_all_there_or_refused() {
        let some = Numbers::WITHOUT_STATE_FILE
            .with(Kind::Work, 3)
            .with(Kind::Streams, 12);
        let said = some.to_string();
        assert_eq!(
            said,
            "work=3,jobs=0,runtime=0,decisions=0,search=0,streams=12,operations=0"
        );
        assert_eq!(said.parse::<Numbers>().unwrap(), some);
        let none = Numbers::WITHOUT_STATE_FILE;
        assert_eq!(none.to_string().parse::<Numbers>().unwrap(), none);
        for wrong in [
            "",
            "0",
            "work=3",
            "work=3,jobs=0,runtime=0,decisions=0,search=0",
            "work=3,jobs=0,runtime=0,decisions=0,streams=12,search=0",
            "work=3,jobs=0,runtime=0,decisions=0,search=0,streams=",
            "work=3,jobs=0,runtime=0,decisions=0,search=0,streams=-1",
            "work=3,jobs=0,runtime=0,decisions=0,search=0,streams=1,work=0",
        ] {
            assert!(wrong.parse::<Numbers>().is_err(), "{wrong:?}");
        }
    }

    #[test]
    fn numbers_that_do_not_read_give_no_paths() {
        let env = Env::new(&[(stig::HOME_VAR, "/hm"), (TEST_NUMBERS, "work=1")], 1);
        assert!(saman::entry(|b| Stores::of(b, &env)).unwrap().is_err());
        assert_eq!(streams_home(&env), state_dir(&env).join("hub/streams"));
    }

    #[test]
    fn a_store_of_a_state_file_must_be_there() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let without = Stores::under(d.path());
            for kind in Kind::ALL {
                assert_eq!(without.to_open(b, kind).unwrap(), without.file(kind));
                // number 0 of a state file too: only an install with no state file makes a store
                for number in [0, 4] {
                    let numbers = Numbers::WITHOUT_STATE_FILE.with(kind, number);
                    let stores = Stores::at(d.path(), d.path(), numbers);
                    let missing = |file: &Path| {
                        let e = stores.to_open(b, kind).unwrap_err();
                        assert!(e.message().contains(&*file.to_string_lossy()), "{e}");
                    };
                    let file = stores.file(kind);
                    missing(&file);
                    assert!(!eitri::fs::present(b, &file), "a look makes nothing");
                    eitri::fs::create_dir_all(b, stores.folder(kind)).unwrap();
                    eitri::fs::write(b, &file, "").unwrap();
                    missing(&file);
                    eitri::replace_file(b, &file, b"a store").unwrap();
                    if kind == Kind::Streams {
                        let key = stores.folder(kind).join(SEAL_KEY);
                        missing(&key);
                        eitri::replace_file(b, &key, b"a key").unwrap();
                    }
                    assert_eq!(stores.to_open(b, kind).unwrap(), file);
                }
            }
        })
        .unwrap();
    }

    #[test]
    fn the_work_files_of_the_other_versions_are_found_and_those_in_use_are_not() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let data = d.path();
            let put = |name: &str| {
                let file = data.join(name);
                eitri::fs::create_dir_all(b, file.parent().unwrap()).unwrap();
                eitri::replace_file(b, &file, b"a store").unwrap();
                file
            };
            let first = put("work.db");
            let wal = put("work.db-wal");
            let one = put("stores/work.1/work.db");
            let shm = put("stores/work.1/work.db-shm");
            let two = put("stores/work.2/work.db");
            put("stores/search.1/work.db");
            put("stores/work.1/notes.txt");
            assert_eq!(
                other_work_files(b, data, &two),
                [first.clone(), wal.clone(), one.clone(), shm.clone()]
            );
            assert_eq!(other_work_files(b, data, &first), [one, shm, two]);
        })
        .unwrap();
    }

    // the excise searches these: what a way back serves again, without the journals, the worktrees and the key
    #[test]
    fn the_older_folders_of_the_hub_stores_are_found_and_those_in_use_are_not() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let (data, hub) = (d.path().join("data"), d.path().join("hub"));
            let put = |name: &str| {
                let file = hub.join(name);
                eitri::fs::create_dir_all(b, file.parent().unwrap()).unwrap();
                eitri::replace_file(b, &file, b"a store").unwrap();
                file
            };
            // no state file: each store is at its first place, so each numbered folder is an older one
            put("jobs.db");
            put("streams/seg");
            let jobs = put("stores/jobs.1/jobs.db");
            let wal = put("stores/jobs.1/jobs.db-wal");
            put("stores/jobs.1/notes.txt");
            let segment = put("stores/streams.1/seg");
            put("stores/streams.1/seal.key");
            put("stores/streams.1/journals/j");
            put("stores/streams.1/worktrees/w/f");
            put("stores/other.1/other.db");
            let found = other_hub_files(b, &data, &hub).unwrap();
            let mut want = vec![jobs, wal, segment];
            want.sort();
            assert_eq!(found, want);
        })
        .unwrap();
    }

    #[test]
    fn a_folder_that_cannot_be_read_in_an_older_streams_folder_is_named() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let (data, hub) = (d.path().join("data"), d.path().join("hub"));
            let shut = hub.join("stores/streams.1/00000000000000ab");
            eitri::fs::create_dir_all(b, &shut).unwrap();
            let mode = |m: u32| std::os::unix::fs::PermissionsExt::from_mode(m);
            eitri::fs::set_permissions(b, &shut, mode(0o000)).unwrap();
            let found = other_hub_files(b, &data, &hub);
            eitri::fs::set_permissions(b, &shut, mode(0o700)).unwrap();
            assert_eq!(found.unwrap(), vec![shut]);
        })
        .unwrap();
    }
}
