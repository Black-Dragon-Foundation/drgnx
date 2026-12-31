//! The colours of a file whose parser is of an extension that is not ours (`docs/develop/packs.md`, "Colours from a
//! closed process"). The hub keeps no text: it gives each part and each edit to the one closed process of the file. For
//! the user's own programs only.

use super::{Empty, invalid, method};
use crate::registry::Method;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The most bytes of one part of a text: with the worst case of JSON a line stays below 1 MiB.
pub const PART_MOST: usize = 128 << 10;
/// The most rows one question asks for, and one answer holds.
pub const ROWS_MOST: u64 = 1000;

/// `colours/open`'s params: a part of the text of a file. The next part goes after the answer to this one.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ColoursOpen {
    /// The editor's number of the file, of this connection.
    pub file: u64,
    /// The language: the id of the extension.
    pub language: String,
    /// The hash of the extension whose parser is asked for.
    pub hash: String,
    /// The version of the text.
    pub version: u64,
    pub part: String,
    pub last: bool,
}

/// `colours/open`'s answer: the part is taken, unless it says otherwise.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ColoursOpened {
    /// Why the file has no colours until it is opened again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub off: Option<String>,
    /// The process is gone: send the text again, from its first part.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub text_again: bool,
}

/// DEL bytes at byte AT of the text are replaced by INS.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ColourEdit {
    pub at: u64,
    pub del: u64,
    pub ins: String,
}

/// `colours/rows`'s params: the edits since the version BEFORE, and the rows that are wanted.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ColoursRows {
    pub file: u64,
    /// The version of the text that the hub was given last.
    pub before: u64,
    /// The version after the edits.
    pub version: u64,
    /// Applied in their order.
    pub edits: Vec<ColourEdit>,
    /// Ranges of rows, `[first, end)`, in order.
    pub want: Vec<[u32; 2]>,
}

/// The pieces of one row, each `[first character, characters, colour]`, in the order they paint.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ColourRow {
    pub row: u32,
    #[schemars(length(max = 2000))]
    pub spans: Vec<[u32; 3]>,
}

/// `colours/rows`'s answer. A wanted row that is not in it is asked for again.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ColoursRowsAnswer {
    pub version: u64,
    #[schemars(length(max = 1000))]
    pub rows: Vec<ColourRow>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub text_again: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub off: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ColoursClose {
    pub file: u64,
}

pub(crate) fn methods() -> Vec<Method> {
    vec![
        method!(
            "colours/open", ColoursOpen(ColoursOpen) -> ColoursOpened,
            size: Small,
            classes: [User], writes: false, program: Never at "the editor",
            doc: "give a part of a file's text to the closed process that colours it",
            check: |p: &ColoursOpen| if p.part.len() > PART_MOST {
                Err(invalid("part", "a part of at most 128 KiB"))
            } else {
                Ok(())
            },
        ),
        method!(
            "colours/rows", ColoursRows(ColoursRows) -> ColoursRowsAnswer,
            size: Small,
            classes: [User], writes: false, program: Never at "the editor",
            doc: "apply edits to the text of the closed process and get the colours of rows",
            check: |p: &ColoursRows| {
                let rows: u64 = p.want.iter().map(|[a, z]| u64::from(z.saturating_sub(*a))).sum();
                if rows > ROWS_MOST {
                    Err(invalid("want", "at most 1000 rows"))
                } else {
                    Ok(())
                }
            },
        ),
        method!(
            "colours/close", ColoursClose(ColoursClose) -> Empty,
            size: Small,
            classes: [User], writes: false, program: Never at "the editor",
            doc: "end the closed process of a file",
        ),
    ]
}
