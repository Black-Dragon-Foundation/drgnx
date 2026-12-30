//! The state file of an install, `<data>/install.json`: which version is current, in which folder each of its stores is,
//! and what a way back goes to. It has one writer, the update (`kvedja::update::record`), which writes it whole and
//! flushed. Every other program only reads it, here.

use crate::stores::{Kind, Numbers};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The file, in the data folder.
pub const FILE: &str = "install.json";

/// The newest form of the file that this program knows. A program that reads a file whose `needs` is higher refuses it.
pub const FORM: u32 = 1;

/// The most bytes of the file that are read.
const CAP: u64 = 1 << 20;

/// The folder of one store in one version.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Folder {
    /// 0: the place that the store always had.
    pub number: u32,
    /// The store was there when this was written: it must be there, and nothing makes it again.
    pub made: bool,
    /// When the update copied the store into this folder, in seconds since 1970 (none: the update copied nothing).
    #[serde(default)]
    pub copied: Option<u64>,
}

/// One version and the folders of its stores.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Version {
    /// The folder under `versions/`.
    pub id: String,
    /// The newest form of this file that the version's program knows; 0: it does not read the file.
    pub form: u32,
    /// By the store's name ([`Kind::name`]); each store is named.
    pub stores: BTreeMap<String, Folder>,
}

impl Version {
    /// The version ID whose program knows form FORM, with each store where `folder_of` says.
    pub fn new(id: impl Into<String>, form: u32, folder_of: impl Fn(Kind) -> Folder) -> Version {
        Version {
            id: id.into(),
            form,
            stores: Kind::ALL
                .into_iter()
                .map(|k| (k.name().to_string(), folder_of(k)))
                .collect(),
        }
    }

    /// KIND's folder. A store that the file does not name is an error: number 0 is never taken with no word. The one
    /// exception is the operation list, which a state file from before it cannot name: it may be made at number 0.
    pub fn folder(&self, kind: Kind) -> villa::Result<Folder> {
        let new = (kind == Kind::Operations).then_some(Folder {
            number: 0,
            made: false,
            copied: None,
        });
        self.stores
            .get(kind.name())
            .copied()
            .or(new)
            .ok_or_else(|| {
                villa::Error::invalid(format!(
                    "the state of the install names no folder for the {} store",
                    kind.name()
                ))
            })
    }

    /// Where the stores of this version are.
    pub fn numbers(&self) -> villa::Result<Numbers> {
        let mut of = [0; Kind::ALL.len()];
        let mut may = [false; Kind::ALL.len()];
        for (at, kind) in Kind::ALL.into_iter().enumerate() {
            let folder = self.folder(kind)?;
            of[at] = folder.number;
            may[at] = !folder.made;
        }
        Ok(Numbers::from_state(of, may))
    }
}

/// The folder of one store, by its name ([`Kind::name`]) and its number.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Place {
    pub store: String,
    pub number: u32,
}

/// A folder that this install made and that no version uses now, with what it held when it was left. The clean-up
/// deletes only folders of this list, and only when they still hold what they held: a folder that nobody lists, or that
/// a program wrote to since, stays.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Retired {
    pub store: String,
    pub number: u32,
    /// The bytes of its files.
    pub bytes: u64,
    /// The latest change of a file that is not empty, in nanoseconds since 1970.
    pub changed: u64,
}

/// What the file holds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    /// The form that the writer used.
    pub form: u32,
    /// The lowest form that a reader must know. A reader ignores fields that it does not know.
    pub needs: u32,
    /// The version that serves and its stores.
    pub current: Version,
    /// The current version started and passed its checks.
    pub checked: bool,
    /// The last checked version before `current`: where `update --back` goes.
    #[serde(default)]
    pub before: Option<Version>,
    /// What a way back left, so that its writes can still be read, until the next checked update.
    #[serde(default)]
    pub left: Option<Version>,
    /// More folders that stay until the next checked update: what an earlier way back or roll back left.
    #[serde(default)]
    pub held: Vec<Place>,
    /// The versions whose stores are among `held`: their folders under `versions/` stay as long.
    #[serde(default)]
    pub held_versions: Vec<String>,
    /// The folders that may be deleted. The writer of the file adds them.
    #[serde(default)]
    pub retired: Vec<Retired>,
    /// The links `current` and `previous` were made from this state. Until then the version of this file is the one
    /// that serves, also when it is a version from before the file.
    #[serde(default = "linked")]
    pub linked: bool,
}

fn linked() -> bool {
    true
}

/// The path of the file under the data folder DATA.
pub fn path(data: &Path) -> PathBuf {
    data.join(FILE)
}

/// The name of the folder of a version under `versions/`: its commit and its build.
pub fn version_id(commit: &str, build_id: &str) -> String {
    format!("{commit}-{build_id}")
}

impl State {
    /// The version that alone may serve the stores: the current one, when its program reads this file, or while a write
    /// of the file waits for its links. A version from before the file does not read it, so the file says nothing about
    /// which program serves then.
    pub fn owner(&self) -> Option<&Version> {
        (self.current.form > 0 || !self.linked).then_some(&self.current)
    }

    /// An error when the program of version OWN does not serve these stores.
    pub fn serves(&self, own: &str) -> villa::Result<()> {
        match self.owner() {
            Some(owner) if owner.id != own => Err(villa::Error::invalid(format!(
                "this program (version {own}) does not serve these stores: the current version is {}. `drgnx ensure` starts it",
                owner.id
            ))),
            _ => Ok(()),
        }
    }
}

/// The state file of the data folder DATA; none when there is none. A file that does not read is an error, and so is one
/// that needs a newer form than [`FORM`]: nothing guesses where the stores are.
pub fn read(b: &saman::Blocking, data: &Path) -> villa::Result<Option<State>> {
    let at = path(data);
    let wrong = |why: String| villa::Error::invalid(format!("{}: {why}", at.display()));
    if let Err(e) = eitri::fs::symlink_metadata(b, &at) {
        return if e.kind() == std::io::ErrorKind::NotFound {
            Ok(None)
        } else {
            Err(wrong(e.to_string()))
        };
    }
    // the way out of a file that does not read
    let broken = |e: String| {
        wrong(format!(
            "{e}. No store is opened and nothing is deleted. Put {FILE} back from a backup of the data folder. With no \
             backup, move {} to another place and run the command again: it opens each store at its first place, or \
             lists the numbered folders and the steps",
            at.display()
        ))
    };
    let absolute = std::path::absolute(&at).map_err(|e| wrong(e.to_string()))?;
    let text = eitri::read_string(b, &absolute, CAP).map_err(|e| broken(e.to_string()))?;
    #[derive(Deserialize)]
    struct Forms {
        needs: u32,
        current: Named,
    }
    #[derive(Deserialize)]
    struct Named {
        id: String,
    }
    // read first what says whether the rest can be read at all
    let forms: Forms = serde_json::from_str(&text).map_err(|e| broken(e.to_string()))?;
    if forms.needs > FORM {
        return Err(wrong(format!(
            "this program does not know the form of the state of the install (it needs form {}, this program knows {FORM}): use the version {}",
            forms.needs, forms.current.id
        )));
    }
    serde_json::from_str(&text)
        .map(Some)
        .map_err(|e| broken(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn version(id: &str) -> Version {
        Version::new(id, FORM, |k| Folder {
            number: u32::from(k == Kind::Jobs) * 2,
            made: k != Kind::Search,
            copied: None,
        })
    }

    fn written(b: &saman::Blocking, data: &Path, text: &str) {
        eitri::replace_file(b, &path(data), text.as_bytes()).unwrap();
    }

    #[test]
    fn a_file_that_is_not_there_is_no_state() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            assert_eq!(read(b, d.path()).unwrap(), None);
        })
        .unwrap();
    }

    #[test]
    fn a_file_that_does_not_read_is_an_error_and_not_no_state() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            for text in ["", "{", "{}", r#"{"needs":1,"current":{"id":"a"}}"#] {
                written(b, d.path(), text);
                let e = read(b, d.path()).unwrap_err();
                assert!(e.message().contains(FILE), "{text:?}: {e}");
            }
        })
        .unwrap();
    }

    #[test]
    fn a_form_above_ours_is_read_when_it_needs_no_more_than_we_know() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let state = State {
                form: FORM + 1,
                needs: FORM,
                current: version("one-1"),
                checked: true,
                before: None,
                left: None,
                held: Vec::new(),
                held_versions: Vec::new(),
                retired: Vec::new(),
                linked: true,
            };
            let mut value = serde_json::to_value(&state).unwrap();
            value["a_field_of_a_later_form"] = serde_json::json!([1]);
            written(b, d.path(), &value.to_string());
            assert_eq!(read(b, d.path()).unwrap(), Some(state));
            value["needs"] = serde_json::json!(FORM + 1);
            written(b, d.path(), &value.to_string());
            let e = read(b, d.path()).unwrap_err();
            assert!(e.message().contains("use the version one-1"), "{e}");
        })
        .unwrap();
    }

    #[test]
    fn the_numbers_of_a_version_name_every_store() {
        let v = version("one-1");
        assert_eq!(
            v.numbers().unwrap().to_string(),
            "work=0,jobs=2,runtime=0,decisions=0,search=0?,streams=0,operations=0"
        );
        let mut short = v;
        short.stores.remove(Kind::Work.name());
        assert!(short.numbers().is_err());
    }
}
