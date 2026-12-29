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

    /// Our place (LINE, COLUMN) of PATH as the server's position. `None`: the view has no such line.
    pub fn position(&self, path: &Path, line: u64, column: u64) -> Option<Value> {
        let text = self.line(path, line)?;
        let character = from_bytes(self.columns, &text, column);
        Some(json!({"line": line, "character": character}))
    }

    /// The server's position in PATH as our (line, column). `None`: it does not fit the view.
    fn place(&self, path: &Path, position: &Value) -> Option<(u64, u64)> {
        let line = position["line"].as_u64()?;
        let character = position["character"].as_u64()?;
        let text = self.line(path, line)?;
        let column = to_bytes(self.columns, &text, character);
        (column <= text.len() as u64).then_some((line, column))
    }

    fn range(&self, path: PathBuf, range: &Value) -> Option<Place> {
        let (line, column) = self.place(&path, &range["start"])?;
        let (end_line, end_column) = self.place(&path, &range["end"])?;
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
    /// What `lsp/resolve` takes back.
    pub resolve: Value,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Action {
    pub title: String,
    pub kind: Option<String>,
    pub edits: Vec<Edit>,
}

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
    list(items)
        .into_iter()
        .filter_map(|d| {
            Some(Problem {
                place: over.range(path.to_path_buf(), &d["range"])?,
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

/// `TextEdit[]` of the file PATH.
pub fn edits(result: &Value, path: &Path, over: &Over) -> Vec<Edit> {
    list(result)
        .into_iter()
        .filter_map(|e| {
            Some(Edit {
                place: over.range(path.to_path_buf(), &e["range"])?,
                text: e["newText"].as_str()?.to_string(),
            })
        })
        .collect()
}

/// `CompletionList` or `CompletionItem[]`.
pub fn completions(result: &Value) -> Vec<Completion> {
    let items = if result.is_array() {
        result
    } else {
        &result["items"]
    };
    list(items)
        .into_iter()
        .filter_map(|c| {
            let label = c["label"].as_str()?.to_string();
            let insert = c["textEdit"]["newText"]
                .as_str()
                .or_else(|| c["insertText"].as_str())
                .unwrap_or(&label)
                .to_string();
            Some(Completion {
                detail: c["detail"].as_str().map(str::to_string),
                resolve: c.clone(),
                label,
                insert,
            })
        })
        .collect()
}

/// The labels of a `SignatureHelp`, and which one and which parameter are active.
pub fn signature(result: &Value) -> Value {
    let labels: Vec<&str> = list(&result["signatures"])
        .into_iter()
        .filter_map(|s| s["label"].as_str())
        .collect();
    json!({
        "signatures": labels,
        "signature": result["activeSignature"].as_u64().unwrap_or(0),
        "parameter": result["activeParameter"].as_u64(),
    })
}

/// `CodeAction[]`: each with the edits it would make. One that only runs a command of the server has none.
pub fn actions(result: &Value, over: &Over) -> Vec<Action> {
    list(result)
        .into_iter()
        .filter_map(|a| {
            let mut all = Vec::new();
            if let Some(changes) = a["edit"]["changes"].as_object() {
                for (uri, of) in changes {
                    all.extend(edits(of, &path_of(uri)?, over));
                }
            }
            for change in list(&a["edit"]["documentChanges"]) {
                if let Some(uri) = change["textDocument"]["uri"].as_str() {
                    all.extend(edits(&change["edits"], &path_of(uri)?, over));
                }
            }
            Some(Action {
                title: a["title"].as_str()?.to_string(),
                kind: a["kind"].as_str().map(str::to_string),
                edits: all,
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
