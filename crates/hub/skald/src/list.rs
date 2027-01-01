//! The signed list of extensions (docs/develop/packs.md, "The signed list"): what may run in the editor, and under
//! which names. Each row names its own repository, so nothing assumes one repository for all. The outer form (schema,
//! number, rows with an id) never changes, so an older drgnx reads a newer list; a key that it does not know in a row
//! is left out. A list is read only after [`crate::signature::check`] took its bytes, and is taken only if it is not
//! older than the one that drgnx has ([`accept`]).

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Where the list is: the one address that drgnx knows by itself.
pub const LIST_ADDRESS: &str = "https://github.com/black-dragon-foundation/drgnx-extensions";
/// The outer format.
pub const SCHEMA: i64 = 1;
/// The longest list that is read.
const MAX_BYTES: usize = 1 << 20;
/// The most rows.
const MAX_ROWS: usize = 1000;
/// A list whose number is more than this past the last one is refused: a thief of a key cannot use the highest number
/// and so stop each later list.
const MAX_JUMP: u64 = 1000;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct List {
    pub schema: i64,
    pub number: u64,
    /// The day that it was made, for the view.
    pub date: String,
    #[serde(default, rename = "extension")]
    pub rows: Vec<Row>,
    /// What the list announces of other people ([`crate::others`]). They are not in `rows`: nothing that asks whether
    /// something is in our list reads them.
    #[serde(skip)]
    pub others: Vec<crate::others::Other>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Row {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub version: String,
    /// The repository of the extension, its commit, and the folder in it (none: the root).
    #[serde(default)]
    pub address: String,
    #[serde(default)]
    pub commit: String,
    #[serde(default)]
    pub folder: Option<String>,
    /// The hash over all its files: the yes is for this hash.
    #[serde(default)]
    pub hash: String,
    #[serde(default)]
    pub size: u64,
    /// File name endings without the dot, and whole names, that the language has.
    #[serde(default)]
    pub endings: Vec<String>,
    #[serde(default)]
    pub names: Vec<String>,
    /// Folder names under which another row that has one of the endings has the file (`[files] leaves`).
    #[serde(default)]
    pub leaves: Vec<String>,
    /// What the extension gives: kinds of parts ([`crate::card::KINDS`]; a later list may name more).
    #[serde(default)]
    pub kinds: Vec<String>,
    /// The lowest drgnx that reads it.
    #[serde(default)]
    pub needs: Option<String>,
    /// The ready libraries for each platform (`linux-x64`, ...), one for each grammar.
    #[serde(default)]
    pub ready: BTreeMap<String, Vec<Ready>>,
    /// The ids of the extensions that this one takes grammars from: the one question offers them too.
    #[serde(default)]
    pub uses: Vec<String>,
    /// Why this version must not be opened any more.
    #[serde(default)]
    pub withdrawn: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Ready {
    pub grammar: String,
    /// The repository of the library; none: the row's.
    #[serde(default)]
    pub address: Option<String>,
    pub commit: String,
    pub sha256: String,
}

/// What drgnx keeps of the lists that it has taken.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct Seen {
    pub number: u64,
    /// The first key ended: a list of it is not taken any more.
    #[serde(default)]
    pub first_ended: bool,
}

/// Why a list is not taken.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refused {
    /// Not a list that this drgnx reads; the words say where.
    Format(String),
    /// It is older than the one that drgnx has.
    Old,
    /// Its number is too far past the one that drgnx has.
    Jump,
    /// Its key has ended.
    Ended,
}

/// The list in BYTES. The signature is checked before this is called.
pub fn read(bytes: &[u8]) -> Result<List, Refused> {
    let format = |m: &str| Refused::Format(m.to_owned());
    if bytes.len() > MAX_BYTES {
        return Err(format("the list is too long"));
    }
    let text = std::str::from_utf8(bytes).map_err(|_| format("the list is not text"))?;
    let mut list: List = toml::from_str(text).map_err(|e| Refused::Format(e.to_string()))?;
    if list.schema != SCHEMA {
        return Err(format("this list needs a newer drgnx"));
    }
    if list.rows.len() > MAX_ROWS {
        return Err(format("the list has too many rows"));
    }
    let mut ids = BTreeSet::new();
    for row in &list.rows {
        if !plain_id(&row.id) || !ids.insert(&row.id) {
            return Err(Refused::Format(format!(
                "the id {:?} is not a plain name, or stands twice",
                row.id
            )));
        }
        // a folder is a path inside the repository
        if row
            .folder
            .as_deref()
            .is_some_and(|f| !crate::check::safe_rel(f))
        {
            return Err(Refused::Format(format!(
                "the folder of {:?} leaves its repository",
                row.id
            )));
        }
    }
    let whole: toml::Table = toml::from_str(text).map_err(|e| Refused::Format(e.to_string()))?;
    list.others = crate::others::read(whole.get("other"), &list.rows);
    Ok(list)
}

/// The repository of each of our extensions, without its id. `etc/extensions-sign.sh` holds the same words.
pub const OUR_REPOSITORIES: &str = "https://github.com/black-dragon-foundation/drgnx-ext-";

impl Row {
    /// Whether this drgnx, of version OURS, is too old for the row. A version that does not read counts as newer.
    pub fn needs_newer(&self, ours: &str) -> bool {
        let numbers =
            |v: &str| -> Option<Vec<u64>> { v.split('.').map(|n| n.parse().ok()).collect() };
        self.needs
            .as_deref()
            .is_some_and(|needs| numbers(needs).is_none_or(|n| Some(n) > numbers(ours)))
    }

    /// Each repository that the row names: its own, and that of each ready library that has one.
    pub fn addresses(&self) -> impl Iterator<Item = &str> {
        let ready = self.ready.values().flatten();
        std::iter::once(self.address.as_str()).chain(ready.filter_map(|r| r.address.as_deref()))
    }
}

/// An id is a folder name: lower case letters, digits, `-` and `_`.
pub fn plain_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

/// Whether the list NUMBER, signed by the key in place KEY (0 the first, 1 the spare), is taken after SEEN; and what
/// drgnx keeps then. The same number again is the same list, and is taken.
pub fn accept(number: u64, key: usize, seen: Seen) -> Result<Seen, Refused> {
    let spare = key == 1;
    if !spare && seen.first_ended {
        return Err(Refused::Ended);
    }
    // the first list of the spare wins over each list of the first key, and starts a new count
    if spare && !seen.first_ended {
        return Ok(Seen {
            number,
            first_ended: true,
        });
    }
    if number < seen.number {
        return Err(Refused::Old);
    }
    if number - seen.number > MAX_JUMP {
        return Err(Refused::Jump);
    }
    Ok(Seen { number, ..seen })
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIST: &str = "schema = 1\nnumber = 7\ndate = \"2026-12-31\"\n[[extension]]\nid = \"made-up\"\n\
                        address = \"https://example.org/made-up\"\nendings = [\"mu\"]\nlater = 1\n";

    #[test]
    fn a_row_that_needs_a_later_version_is_too_new() {
        let mut row = read(LIST.as_bytes()).unwrap().rows.remove(0);
        assert!(!row.needs_newer("0.1.0"));
        for (needs, newer) in [
            ("0.1.0", false),
            ("0.0.9", false),
            ("0.1.1", true),
            ("0.10.0", true),
            ("later", true),
        ] {
            row.needs = Some(needs.to_owned());
            assert_eq!(row.needs_newer("0.1.0"), newer, "{needs}");
        }
    }

    #[test]
    fn a_row_with_a_key_from_a_later_drgnx_is_read() {
        let list = read(LIST.as_bytes()).unwrap();
        assert_eq!((list.number, list.rows[0].id.as_str()), (7, "made-up"));
        assert_eq!(list.rows[0].endings, ["mu"]);
        assert_eq!(list.rows[0].address, "https://example.org/made-up");
    }

    #[test]
    fn a_list_that_is_not_the_format_is_refused() {
        for bad in [
            LIST.replace("schema = 1", "schema = 2"),
            LIST.replace("id = \"made-up\"", "id = \"../up\""),
            format!("{LIST}[[extension]]\nid = \"made-up\"\n"),
            format!("{LIST}folder = \"../up\"\n"),
            "number = 1".to_owned(),
        ] {
            assert!(
                matches!(read(bad.as_bytes()), Err(Refused::Format(_))),
                "{bad}"
            );
        }
    }

    #[test]
    fn an_older_list_and_a_jump_of_the_number_are_refused() {
        let seen = Seen {
            number: 10,
            first_ended: false,
        };
        assert_eq!(accept(9, 0, seen), Err(Refused::Old));
        assert_eq!(accept(10, 0, seen).map(|s| s.number), Ok(10));
        assert_eq!(accept(1010, 0, seen).map(|s| s.number), Ok(1010));
        assert_eq!(accept(1011, 0, seen), Err(Refused::Jump));
    }

    #[test]
    fn the_spare_key_ends_the_first() {
        let seen = Seen {
            number: 900,
            first_ended: false,
        };
        let after = accept(2, 1, seen).unwrap();
        assert_eq!(
            after,
            Seen {
                number: 2,
                first_ended: true
            }
        );
        assert_eq!(accept(901, 0, after), Err(Refused::Ended));
        assert_eq!(accept(3, 1, after).map(|s| s.number), Ok(3));
        assert_eq!(accept(1, 1, after), Err(Refused::Old));
    }
}
