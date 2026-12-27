//! The deny list on its way from the hub to the process of the search: all that the hub holds, as one value, and the same
//! again on the other side. The process never reads the user's files: two readers could see two versions of them.
//!
//! - **Whole or not at all.** Each field must be there and none more, also one that may be empty: a value that lost a part of
//!   the list would open files. Both sides are of one build (`link/hello`), so nothing is lost by it.
//! - **Paths are resolved in the hub** and cross as they are. One that is not UTF-8 crosses as its bytes: any other form of it
//!   would name another file, and the user's one would be open.
//! - The value has the user's paths in it, so no error here shows a part of it.

use super::{Broken, DenyList, EntryKind, Holds, InForce, UserEntry};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// An option whose field must be there, `null` for none. (serde takes a missing field for none.)
fn stated<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Option<T>, D::Error> {
    Option::deserialize(d)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Told {
    generation: u64,
    now: List,
    #[serde(deserialize_with = "stated")]
    whole: Option<List>,
    #[serde(deserialize_with = "stated")]
    bypass: Option<List>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct List {
    home: Name,
    org: Name,
    board: Name,
    notes: Name,
    opt_ins: Vec<Name>,
    absent: Vec<Name>,
    user: Vec<Entry>,
    sessions: Vec<Name>,
    warnings: Vec<String>,
    missing: bool,
    #[serde(deserialize_with = "stated")]
    broken: Option<Problem>,
    #[serde(deserialize_with = "stated")]
    fault: Option<String>,
    #[serde(deserialize_with = "stated")]
    bypassed: Option<Kept>,
}

/// A path: its text, or its bytes when it is not UTF-8.
#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum Name {
    Text(String),
    Bytes(Vec<u8>),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    kind: Kind,
    path: Name,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Kind {
    File,
    Folder,
    Glob,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Problem {
    why: String,
    mark: String,
    entries: bool,
}

/// [`Holds`].
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Kept {
    GoodEntries,
    LastWhole,
    BuiltIns,
}

impl From<&Path> for Name {
    fn from(path: &Path) -> Name {
        match path.to_str() {
            Some(text) => Name::Text(text.to_owned()),
            None => Name::Bytes(path.as_os_str().as_bytes().to_vec()),
        }
    }
}

impl From<Name> for PathBuf {
    fn from(name: Name) -> PathBuf {
        match name {
            Name::Text(text) => PathBuf::from(text),
            Name::Bytes(bytes) => PathBuf::from(OsString::from_vec(bytes)),
        }
    }
}

fn names(paths: &[PathBuf]) -> Vec<Name> {
    paths.iter().map(|p| Name::from(p.as_path())).collect()
}

fn paths(names: Vec<Name>) -> Vec<PathBuf> {
    names.into_iter().map(PathBuf::from).collect()
}

impl From<&DenyList> for List {
    fn from(list: &DenyList) -> List {
        // each field by its name: a new one does not compile until it crosses too
        let DenyList {
            home,
            org,
            board,
            notes,
            opt_ins,
            absent,
            user,
            sessions,
            warnings,
            missing,
            broken,
            fault,
            bypassed,
            // only a list that a door makes for itself is closed, never one that is held
            closed: _,
        } = list;
        List {
            home: home.as_path().into(),
            org: org.as_path().into(),
            board: board.as_path().into(),
            notes: notes.as_path().into(),
            opt_ins: names(opt_ins),
            absent: names(absent),
            user: user
                .iter()
                .map(|e| Entry {
                    kind: match e.kind {
                        EntryKind::File => Kind::File,
                        EntryKind::Folder => Kind::Folder,
                        EntryKind::Glob => Kind::Glob,
                    },
                    path: e.path.as_path().into(),
                })
                .collect(),
            sessions: names(sessions),
            warnings: warnings.clone(),
            missing: *missing,
            broken: broken.as_ref().map(|b| Problem {
                why: b.why.clone(),
                mark: b.mark.clone(),
                entries: b.entries,
            }),
            fault: fault.clone(),
            bypassed: bypassed.map(|holds| match holds {
                Holds::GoodEntries => Kept::GoodEntries,
                Holds::LastWhole => Kept::LastWhole,
                Holds::BuiltIns => Kept::BuiltIns,
            }),
        }
    }
}

impl List {
    fn list(self) -> Arc<DenyList> {
        Arc::new(DenyList {
            home: self.home.into(),
            org: self.org.into(),
            board: self.board.into(),
            notes: self.notes.into(),
            opt_ins: paths(self.opt_ins),
            absent: paths(self.absent),
            user: self
                .user
                .into_iter()
                .map(|e| UserEntry {
                    kind: match e.kind {
                        Kind::File => EntryKind::File,
                        Kind::Folder => EntryKind::Folder,
                        Kind::Glob => EntryKind::Glob,
                    },
                    path: e.path.into(),
                })
                .collect(),
            sessions: paths(self.sessions),
            warnings: self.warnings,
            missing: self.missing,
            broken: self.broken.map(|b| Broken {
                why: b.why,
                mark: b.mark,
                entries: b.entries,
            }),
            fault: self.fault,
            bypassed: self.bypassed.map(|kept| match kept {
                Kept::GoodEntries => Holds::GoodEntries,
                Kept::LastWhole => Holds::LastWhole,
                Kept::BuiltIns => Holds::BuiltIns,
            }),
            closed: false,
        })
    }
}

/// HELD of GENERATION as one value.
pub(super) fn value(generation: u64, held: &InForce) -> Value {
    let InForce { now, whole, bypass } = held;
    serde_json::json!(Told {
        generation,
        now: List::from(&**now),
        whole: whole.as_deref().map(List::from),
        bypass: bypass.as_deref().map(List::from),
    })
}

/// VALUE's generation, and what the hub holds.
pub(super) fn read(value: Value) -> villa::Result<(u64, InForce)> {
    // the error of serde can quote a path
    let told: Told = serde_json::from_value(value)
        .map_err(|_| villa::Error::invalid("the hub's deny list is not whole"))?;
    let held = InForce {
        now: told.now.list(),
        whole: told.whole.map(List::list),
        bypass: told.bypass.map(List::list),
    };
    Ok((told.generation, held))
}
