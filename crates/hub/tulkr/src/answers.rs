//! The answers of the servers in our own types; no JSON of a server goes further. A line counts from 0 and a column is
//! the bytes of UTF-8 before the place, whatever the server counts.

use serde::Serialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// How a server counts the columns.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Columns {
    Utf8,
    /// The protocol's default.
    #[default]
    Utf16,
}

/// The column of the server as ours, on the line LINE.
fn to_bytes(columns: Columns, line: &str, column: u64) -> u64 {
    match columns {
        Columns::Utf8 => column,
        Columns::Utf16 => {
            let mut units = 0;
            for (at, c) in line.char_indices() {
                if units >= column {
                    return at as u64;
                }
                units += c.len_utf16() as u64;
            }
            line.len() as u64
        }
    }
}

/// Our column as the server's.
fn from_bytes(columns: Columns, line: &str, column: u64) -> u64 {
    match columns {
        Columns::Utf8 => column,
        Columns::Utf16 => line
            .char_indices()
            .take_while(|(at, _)| (*at as u64) < column)
            .map(|(_, c)| c.len_utf16() as u64)
            .sum(),
    }
}

/// The texts of the view that answers are read over, and how the server counts.
pub struct Over<'a> {
    pub columns: Columns,
    pub text: &'a dyn Fn(&Path) -> Option<String>,
}

impl Over<'_> {
    fn line(&self, path: &Path, line: u64) -> Option<String> {
        let text = (self.text)(path)?;
        text.split('\n')
            .nth(usize::try_from(line).ok()?)
            .map(|l| l.trim_end_matches('\r').to_string())
    }

    /// The indent of LINE of PATH.
    pub fn indent(&self, path: &Path, line: u64) -> String {
        let line = self.line(path, line).unwrap_or_default();
        line.chars()
            .take_while(|c| matches!(c, ' ' | '\t'))
            .collect()
    }

    /// The protocol's position of the byte COLUMN of LINE; none when the file has no such line.
    pub fn position(&self, path: &Path, line: u64, column: u64) -> Option<Value> {
        let text = self.line(path, line)?;
        let character = from_bytes(self.columns, &text, column);
        Some(json!({"line": line, "character": character}))
    }

    /// The server's position in LINES as our (line, column). `None`: it does not fit the text.
    fn place(&self, lines: &[&str], position: &Value) -> Option<(u64, u64)> {
        let line = position["line"].as_u64()?;
        let character = position["character"].as_u64()?;
        let text = lines
            .get(usize::try_from(line).ok()?)?
            .trim_end_matches('\r');
        let column = to_bytes(self.columns, text, character);
        (column <= text.len() as u64).then_some((line, column))
    }

    /// One range. A list of them takes the text once and asks [`Over::range_in`].
    pub(crate) fn range(&self, path: PathBuf, range: &Value) -> Option<Place> {
        let text = (self.text)(&path)?;
        let lines: Vec<&str> = text.split('\n').collect();
        self.range_in(&lines, path, range)
    }

    fn range_in(&self, lines: &[&str], path: PathBuf, range: &Value) -> Option<Place> {
        let (line, column) = self.place(lines, &range["start"])?;
        let (end_line, end_column) = self.place(lines, &range["end"])?;
        Some(Place {
            path,
            line,
            column,
            end_line,
            end_column,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Place {
    pub path: PathBuf,
    pub line: u64,
    pub column: u64,
    pub end_line: u64,
    pub end_column: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Problem {
    #[serde(flatten)]
    pub place: Place,
    /// `error`, `warning`, `information` or `hint`.
    pub severity: &'static str,
    pub message: String,
    pub source: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Edit {
    #[serde(flatten)]
    pub place: Place,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Completion {
    pub label: String,
    pub detail: Option<String>,
    pub insert: String,
    /// What kind of thing it is, in words.
    pub kind: Option<&'static str>,
    /// The text that the typed part is compared with, and the one that the rows are ordered by, when not the label.
    pub filter: Option<String>,
    pub sort: Option<String>,
    /// The server would mark this row.
    pub preselect: bool,
    pub deprecated: bool,
    /// What `insert` takes the place of; none: the word before the cursor.
    pub range: Option<Place>,
    /// What it changes besides (an import), all or none.
    pub edits: Vec<Edit>,
    pub doc: Option<String>,
    /// What `lsp/resolve` takes back.
    pub resolve: Value,
    /// The places of a snippet in `insert`, in the order of Tab.
    pub places: Vec<crate::snippet::Stop>,
}

/// The most rows of a completion.
pub const ROWS_MOST: usize = 256;

/// The word for a server's kind of a completion.
fn kind_of(kind: u64) -> Option<&'static str> {
    const KINDS: [&str; 25] = [
        "text",
        "method",
        "function",
        "constructor",
        "field",
        "variable",
        "class",
        "interface",
        "module",
        "property",
        "unit",
        "value",
        "enum",
        "keyword",
        "snippet",
        "color",
        "file",
        "reference",
        "folder",
        "enum member",
        "constant",
        "struct",
        "event",
        "operator",
        "type parameter",
    ];
    let at = usize::try_from(kind.checked_sub(1)?).ok()?;
    KINDS.get(at).copied()
}

/// Whether each letter of TYPED is in TEXT, in this order, in any case.
fn goes_with(text: &str, typed: &str) -> bool {
    let mut text = text.chars().flat_map(char::to_lowercase);
    typed
        .chars()
        .flat_map(char::to_lowercase)
        .all(|t| text.any(|c| c == t))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Action {
    pub title: String,
    pub kind: Option<String>,
    pub edits: Vec<Edit>,
    /// Why it has no edits: it is not to be applied.
    pub refused: Option<String>,
}

/// The most edits of one list of an answer.
pub const EDITS_MOST: usize = 100_000;
// why a list of edits is not given: applied in part it would break the code
const UNFIT: &str = "a change does not fit the text that the hub reads";
const NO_FILE: &str = "a change is for something that is no file";
const TOO_MANY: &str = "it has more than 100,000 changes";
const OTHER_CHANGE: &str = "it also makes, renames or deletes a file, which drgnx does not do";

/// The path of a `file:` URI; another scheme has none.
pub fn path_of(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let mut bytes = Vec::with_capacity(rest.len());
    let mut at = rest.bytes();
    while let Some(b) = at.next() {
        if b == b'%' {
            let hex = [at.next()?, at.next()?];
            bytes.push(u8::from_str_radix(std::str::from_utf8(&hex).ok()?, 16).ok()?);
        } else {
            bytes.push(b);
        }
    }
    String::from_utf8(bytes).ok().map(PathBuf::from)
}

/// PATH as a `file:` URI.
pub fn uri_of(path: &Path) -> String {
    let mut uri = String::from("file://");
    for b in path.as_os_str().as_encoded_bytes() {
        if b.is_ascii_alphanumeric() || b"/-._~".contains(b) {
            uri.push(char::from(*b));
        } else {
            uri.push_str(&format!("%{b:02X}"));
        }
    }
    uri
}

fn list(v: &Value) -> Vec<&Value> {
    match v {
        Value::Array(all) => all.iter().collect(),
        Value::Null => Vec::new(),
        one => vec![one],
    }
}

/// `Location`, `Location[]` or `LocationLink[]`.
pub fn places(result: &Value, over: &Over) -> Vec<Place> {
    list(result)
        .into_iter()
        .filter_map(|l| {
            let uri = l["uri"].as_str().or_else(|| l["targetUri"].as_str())?;
            let range = if l["range"].is_null() {
                &l["targetSelectionRange"]
            } else {
                &l["range"]
            };
            over.range(path_of(uri)?, range)
        })
        .collect()
}

/// The text of a `Hover`.
pub fn hover(result: &Value) -> Option<String> {
    let parts: Vec<&str> = list(&result["contents"])
        .into_iter()
        .filter_map(|c| c.as_str().or_else(|| c["value"].as_str()))
        .filter(|s| !s.is_empty())
        .collect();
    (!parts.is_empty()).then(|| parts.join("\n\n"))
}

/// The items of a diagnostics report or of a `publishDiagnostics`, all of the file PATH.
pub fn problems(items: &Value, path: &Path, over: &Over) -> Vec<Problem> {
    let Some(text) = (over.text)(path) else {
        return Vec::new();
    };
    let lines: Vec<&str> = text.split('\n').collect();
    list(items)
        .into_iter()
        .filter_map(|d| {
            Some(Problem {
                place: over.range_in(&lines, path.to_path_buf(), &d["range"])?,
                severity: match d["severity"].as_u64() {
                    Some(2) => "warning",
                    Some(3) => "information",
                    Some(4) => "hint",
                    _ => "error",
                },
                message: d["message"].as_str()?.to_string(),
                source: d["source"].as_str().map(str::to_string),
            })
        })
        .collect()
}

/// `TextEdit[]` of the file PATH: all of them, or why none.
pub fn edits(result: &Value, path: &Path, over: &Over) -> villa::Result<Vec<Edit>> {
    let all = list(result);
    if all.len() > EDITS_MOST {
        return Err(villa::Error::invalid(TOO_MANY));
    }
    if all.is_empty() {
        return Ok(Vec::new());
    }
    let text = (over.text)(path).ok_or_else(|| villa::Error::invalid(UNFIT))?;
    let lines: Vec<&str> = text.split('\n').collect();
    all.into_iter()
        .map(|e| {
            Some(Edit {
                place: over.range_in(&lines, path.to_path_buf(), &e["range"])?,
                text: e["newText"].as_str()?.to_string(),
            })
        })
        .collect::<Option<_>>()
        .ok_or_else(|| villa::Error::invalid(UNFIT))
}

/// All the edits of the `WorkspaceEdit` of an action.
pub(crate) fn changes(edit: &Value, over: &Over) -> villa::Result<Vec<Edit>> {
    let mut all = Vec::new();
    let mut of = |uri: &str, list: &Value| {
        let path = path_of(uri).ok_or_else(|| villa::Error::invalid(NO_FILE))?;
        all.extend(edits(list, &path, over)?);
        if all.len() > EDITS_MOST {
            return Err(villa::Error::invalid(TOO_MANY));
        }
        Ok(())
    };
    if let Some(changes) = edit["changes"].as_object() {
        for (uri, list) in changes {
            of(uri, list)?;
        }
    }
    for change in list(&edit["documentChanges"]) {
        match change["textDocument"]["uri"].as_str() {
            Some(uri) if change["kind"].is_null() => of(uri, &change["edits"])?,
            _ => return Err(villa::Error::invalid(OTHER_CHANGE)),
        }
    }
    Ok(all)
}

/// The first file of a `WorkspaceEdit` that the hub does not read: one outside all that the server reads.
pub(crate) fn unread_of(edit: &Value, over: &Over) -> Option<PathBuf> {
    let keys = edit["changes"]
        .as_object()
        .into_iter()
        .flat_map(|c| c.keys());
    let documents = list(&edit["documentChanges"]).into_iter();
    keys.map(String::as_str)
        .chain(documents.filter_map(|c| c["textDocument"]["uri"].as_str()))
        .filter_map(path_of)
        .find(|p| (over.text)(p).is_none())
}

/// `CompletionList` or `CompletionItem[]` of the file PATH: the rows that go with TYPED, in the server's order of
/// sorting, cut to [`ROWS_MOST`]; and whether the client has to ask again when more is typed.
pub fn completions(
    result: &Value,
    path: &Path,
    over: &Over,
    typed: &str,
    indent: &str,
) -> (Vec<Completion>, bool) {
    let items = if result.is_array() {
        result
    } else {
        &result["items"]
    };
    let text = |c: &Value, key: &str| c[key].as_str().map(str::to_string);
    let mut rows: Vec<&Value> = list(items)
        .into_iter()
        .filter(|c| {
            let compared = c["filterText"].as_str().or_else(|| c["label"].as_str());
            compared.is_some_and(|t| goes_with(t, typed))
        })
        .collect();
    // by the sort text, and where two have the same one as the server gave them
    rows.sort_by(|a, b| {
        let key = |c: &Value| {
            c["sortText"]
                .as_str()
                .or_else(|| c["label"].as_str())
                .map(str::to_string)
        };
        key(a).cmp(&key(b))
    });
    let cut = rows.len() > ROWS_MOST;
    rows.truncate(ROWS_MOST);
    let rows = rows
        .into_iter()
        .filter_map(|c| {
            let label = text(c, "label")?;
            let edit = &c["textEdit"];
            let insert = edit["newText"]
                .as_str()
                .or_else(|| c["insertText"].as_str())
                .unwrap_or(&label)
                .to_string();
            // an edit that can replace or insert inserts: what stands after the cursor stays
            let range = if edit["insert"].is_null() {
                &edit["range"]
            } else {
                &edit["insert"]
            };
            // a snippet that drgnx cannot read puts its plain name in
            let (insert, places) = if c["insertTextFormat"] == 2 {
                crate::snippet::read(&insert, indent).unwrap_or_else(|| {
                    let plain = c["filterText"].as_str().unwrap_or(&label);
                    (plain.to_string(), Vec::new())
                })
            } else {
                (insert, Vec::new())
            };
            let doc = &c["documentation"];
            Some(Completion {
                detail: text(c, "detail"),
                kind: c["kind"].as_u64().and_then(kind_of),
                filter: text(c, "filterText"),
                sort: text(c, "sortText"),
                preselect: c["preselect"].as_bool().unwrap_or_default(),
                deprecated: c["deprecated"].as_bool().unwrap_or_default(),
                range: over.range(path.to_path_buf(), range),
                edits: edits(&c["additionalTextEdits"], path, over).unwrap_or_default(),
                doc: doc
                    .as_str()
                    .or_else(|| doc["value"].as_str())
                    .map(str::to_string),
                resolve: c.clone(),
                label,
                insert,
                places,
            })
        })
        .collect();
    let incomplete = result["isIncomplete"].as_bool().unwrap_or_default();
    (rows, cut || incomplete)
}

/// The labels of a `SignatureHelp`, which one and which parameter are active, and the words of that parameter.
pub fn signature(result: &Value) -> Value {
    let all = list(&result["signatures"]);
    let labels: Vec<&str> = all.iter().filter_map(|s| s["label"].as_str()).collect();
    let active = result["activeSignature"].as_u64().unwrap_or(0);
    let one = usize::try_from(active)
        .ok()
        .and_then(|i| all.get(i).copied());
    let parameter = one
        .and_then(|s| s["activeParameter"].as_u64())
        .or_else(|| result["activeParameter"].as_u64());
    let argument = one.zip(parameter).and_then(|(s, p)| {
        let of = &s["parameters"][usize::try_from(p).ok()?]["label"];
        if let Some(words) = of.as_str() {
            return Some(words.to_string());
        }
        // two places of the label, in UTF-16
        let units: Vec<u16> = s["label"].as_str()?.encode_utf16().collect();
        let at = |i: usize| usize::try_from(of[i].as_u64()?).ok();
        String::from_utf16(units.get(at(0)?..at(1)?)?).ok()
    });
    json!({
        "signatures": labels,
        "signature": active,
        "parameter": parameter,
        "argument": argument,
    })
}

/// `CodeAction[]`: each with the edits it would make. One that only runs a command of the server has none.
pub fn actions(result: &Value, over: &Over) -> Vec<Action> {
    list(result)
        .into_iter()
        .filter_map(|a| {
            let (edits, refused) = match changes(&a["edit"], over) {
                Ok(all) => (all, None),
                Err(why) => (Vec::new(), Some(why.to_string())),
            };
            Some(Action {
                title: a["title"].as_str()?.to_string(),
                kind: a["kind"].as_str().map(str::to_string),
                edits,
                refused,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(_: &Path) -> Option<String> {
        Some("let é𝄞 = x;\n".to_string())
    }

    #[test]
    fn a_column_of_utf16_is_a_column_of_bytes_here() {
        let over = Over {
            columns: Columns::Utf16,
            text: &text,
        };
        let path = Path::new("/w/a b.rs");
        // `x`: 10 units of UTF-16, 13 bytes of UTF-8
        assert_eq!(
            over.position(path, 0, 13).unwrap(),
            json!({"line": 0, "character": 10})
        );
        let found = places(
            &json!([{"uri": uri_of(path), "range": {
                "start": {"line": 0, "character": 10}, "end": {"line": 0, "character": 11}
            }}]),
            &over,
        );
        assert_eq!((found[0].column, found[0].end_column), (13, 14));
        assert_eq!(found[0].path, path);
    }

    #[test]
    fn the_wanted_row_of_5000_is_not_cut() {
        let over = Over {
            columns: Columns::Utf8,
            text: &text,
        };
        let items: Vec<Value> = (0..5000)
            .map(|i| json!({"label": format!("name_{i:05}"), "kind": 3}))
            .collect();
        let list = json!({"items": items});
        let path = Path::new("/w/a.rs");
        let (rows, incomplete) = completions(&list, path, &over, "04000", "");
        assert!(rows.iter().any(|r| r.label == "name_04000"));
        assert_eq!((rows[0].kind, incomplete), (Some("function"), false));
        let (rows, incomplete) = completions(&list, path, &over, "", "");
        assert_eq!((rows.len(), incomplete), (ROWS_MOST, true));
    }

    #[test]
    fn a_row_keeps_the_range_that_it_replaces_and_its_import() {
        let over = Over {
            columns: Columns::Utf8,
            text: &text,
        };
        let at = |from: u64, to: u64| json!({"start": {"line": 0, "character": from}, "end": {"line": 0, "character": to}});
        let list = json!([{
            "label": "name",
            "textEdit": {"newText": "?.name", "range": at(1, 2)},
            "additionalTextEdits": [{"newText": "use a;\n", "range": at(0, 0)}],
        }]);
        let (rows, _) = completions(&list, Path::new("/w/a.rs"), &over, "", "");
        let range = rows[0].range.as_ref().map(|p| (p.column, p.end_column));
        assert_eq!((range, rows[0].insert.as_str()), (Some((1, 2)), "?.name"));
        assert_eq!(rows[0].edits[0].text, "use a;\n");
    }

    #[test]
    fn two_thousand_problems_of_a_file_of_a_megabyte_take_its_text_once() {
        let file = "0123456789012345678901234567890123456789\n".repeat(25_000);
        let taken = std::cell::Cell::new(0);
        let read = |_: &Path| {
            taken.set(taken.get() + 1);
            Some(file.clone())
        };
        let over = Over {
            columns: Columns::Utf8,
            text: &read,
        };
        let items: Vec<Value> = (0..2_000)
            .map(|i| {
                let line = 20_000 + i;
                json!({"message": "m", "range": {
                    "start": {"line": line, "character": 0}, "end": {"line": line, "character": 4}
                }})
            })
            .collect();
        let found = problems(&Value::Array(items), Path::new("/w/a.rs"), &over);
        assert_eq!((found.len(), taken.get()), (2_000, 1));
        assert_eq!(found[1_999].place.line, 21_999);
    }

    #[test]
    fn edits_come_all_or_none_and_say_why() {
        let over = Over {
            columns: Columns::Utf8,
            text: &text,
        };
        let edit = |line: u64| {
            json!({"newText": "y", "range": {
                "start": {"line": line, "character": 0}, "end": {"line": line, "character": 1}
            }})
        };
        let path = Path::new("/w/a.rs");
        let many = Value::Array(vec![edit(0); 400]);
        assert_eq!(edits(&many, path, &over).map(|e| e.len()), Ok(400));
        assert_eq!(
            edits(&json!([edit(0), edit(7)]), path, &over),
            Err(villa::Error::invalid(UNFIT))
        );
        let action = |edit: Value| actions(&json!([{"title": "t", "edit": edit}]), &over);
        let whole = action(json!({"changes": {"file:///w/a.rs": [edit(0), edit(7)]}}));
        assert_eq!(
            (whole[0].edits.len(), whole[0].refused.as_deref()),
            (0, Some(UNFIT))
        );
        let made = action(json!({"documentChanges": [
            {"textDocument": {"uri": "file:///w/a.rs"}, "edits": [edit(0)]},
            {"kind": "create", "uri": "file:///w/b.rs"},
        ]}));
        assert_eq!(
            (made[0].edits.len(), made[0].refused.as_deref()),
            (0, Some(OTHER_CHANGE))
        );
    }

    #[test]
    fn an_answer_whose_place_does_not_fit_the_view_is_dropped() {
        let over = Over {
            columns: Columns::Utf8,
            text: &text,
        };
        let far = json!({"uri": "file:///w/a.rs", "range": {
            "start": {"line": 7, "character": 0}, "end": {"line": 7, "character": 1}
        }});
        assert!(places(&far, &over).is_empty());
    }
}
