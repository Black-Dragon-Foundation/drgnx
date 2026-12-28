//! Where the hub's stores are: the one owner of their paths. No other file builds one.
//!
//! Each store has a folder number of its own. Number 0 is the place that the store always had (`<data>/work.db`,
//! `<state>/hub/jobs.db`, `<state>/hub/streams/`); a store with another number is in `stores/<name>.<number>/`, on the
//! same side ([`Kind::in_data`]). Every install uses number 0 for each store.
//!
//! The older folder of a store stays where it was. So a process that does not know the numbers would open the older store
//! and write into it. For that reason there is no path without [`Numbers`], and they have no default: the hub reads them
//! once and gives them to its processes in their start arguments.
//!
//! The stores that the hub makes again from another source (`code/`, `vectors/`, the history indexes) have no number: they
//! are not here.

use crate::paths::{Env, data_dir, state_dir};
use std::fmt;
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
}

impl Kind {
    pub const ALL: [Kind; 6] = [
        Kind::Work,
        Kind::Jobs,
        Kind::Runtime,
        Kind::Decisions,
        Kind::Search,
        Kind::Streams,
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
    may_be_made: bool,
}

impl Numbers {
    /// An install that has no state file: each store is at the place that it always had, and may be made.
    pub const WITHOUT_STATE_FILE: Numbers = Numbers {
        of: [0; Kind::ALL.len()],
        may_be_made: true,
    };

    /// The numbers of the install that ENV names. No install has a state file.
    pub fn of_install(env: &Env) -> villa::Result<Numbers> {
        #[cfg(any(test, feature = "test-hooks"))]
        if let Some(said) = env.get(TEST_NUMBERS) {
            return said.parse();
        }
        let _unused: &Env = env;
        Ok(Numbers::WITHOUT_STATE_FILE)
    }

    /// These numbers with KIND in the folder NUMBER, as a state file has them: each store must be there.
    #[cfg(any(test, feature = "test-support"))]
    pub fn with(mut self, kind: Kind, number: u32) -> Numbers {
        self.of[kind as usize] = number;
        self.may_be_made = false;
        self
    }
}

/// As a start argument has them: `without-state-file`, or the number of each store (`work=3,jobs=0,…`).
impl fmt::Display for Numbers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.may_be_made {
            return f.write_str(WITHOUT);
        }
        for (at, kind) in Kind::ALL.into_iter().enumerate() {
            let comma = if at == 0 { "" } else { "," };
            write!(f, "{comma}{}={}", kind.name(), self.of[at])?;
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
        let mut of = [0; Kind::ALL.len()];
        for ((number, kind), word) in of.iter_mut().zip(Kind::ALL).zip(words) {
            *number = word
                .strip_prefix(kind.name())
                .and_then(|rest| rest.strip_prefix('=')?.parse().ok())
                .ok_or_else(wrong)?;
        }
        Ok(Numbers {
            of,
            may_be_made: false,
        })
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
    pub fn of(env: &Env) -> villa::Result<Stores> {
        let numbers = Numbers::of_install(env)?;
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

    /// KIND's file for an open. With no state file the open may make it. With a state file it must be there: a store that is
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
        if !self.must_exist() {
            return None;
        }
        let key = (kind == Kind::Streams).then(|| self.folder(kind).join(SEAL_KEY));
        std::iter::once(self.file(kind))
            .chain(key)
            .find(|needed| !eitri::fs::metadata(b, needed).is_ok_and(|m| m.len() > 0))
    }

    /// Whether a store that is not there is an error, not made: what the open of each store takes
    /// (`urdr::StoreSpec::must_exist`), so that a later open again keeps the rule.
    pub fn must_exist(&self) -> bool {
        !self.numbers.may_be_made
    }

    /// The data folder.
    pub fn data(&self) -> &Path {
        &self.data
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
            (0, _) => base.clone(),
            (n, _) => base.join("stores").join(format!("{}.{n}", kind.name())),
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

fn hub_dir(env: &Env) -> PathBuf {
    state_dir(env).join("hub")
}

fn streams_under(hub: &Path) -> PathBuf {
    hub.join(Kind::Streams.name())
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
        let s = Stores::of(&env).unwrap();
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
            "work=3,jobs=0,runtime=0,decisions=0,search=0,streams=12"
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
        assert!(Stores::of(&env).is_err());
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
}
