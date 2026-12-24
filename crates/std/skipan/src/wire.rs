//! A snapshot's values as plain JSON: what a process that holds the same definitions (a build of the same commit) makes
//! the same snapshot from. A definition's decoder is used only when a value is read or set, so it does not cross.

use crate::{Entry, Level, SettingsSnapshot, Source, Unread};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::PathBuf;

impl SettingsSnapshot {
    /// Every value of every level. A file's path that is not UTF-8 crosses in its lossy form: it is only shown.
    pub fn entries(&self) -> Vec<Value> {
        self.entries
            .iter()
            .map(|((key, level, tag), e)| {
                json!({
                    "key": key,
                    "level": level.name(),
                    "tag": tag,
                    "value": e.value,
                    "source": source(&e.source),
                    "remove": e.remove,
                })
            })
            .collect()
    }

    /// What the last read of each file did not take in: a reader of the other side must know it too, so that it does
    /// not go on with a fallback ([`SettingsSnapshot::unread_in`]).
    pub fn refused(&self) -> Vec<Value> {
        self.unread
            .iter()
            .map(|((level, tag), unread)| match unread {
                Unread::File { why, path } => {
                    json!({"level": level.name(), "tag": tag, "file": why, "path": path})
                }
                Unread::Keys { keys, lines, path } => json!(
                    {"level": level.name(), "tag": tag, "keys": keys, "lines": lines, "path": path}
                ),
            })
            .collect()
    }

    /// This snapshot's definitions with ENTRIES ([`SettingsSnapshot::entries`]) as its values and REFUSED
    /// ([`SettingsSnapshot::refused`]) as what its files did not give, at GENERATION.
    pub fn with_entries(
        &self,
        entries: &[Value],
        refused: &[Value],
        generation: u64,
    ) -> villa::Result<SettingsSnapshot> {
        let mut read = BTreeMap::new();
        for e in entries {
            let bad = || villa::Error::invalid("a setting's entry that is no entry");
            let text = |name: &str| e[name].as_str().ok_or_else(bad);
            let level = Level::from_name(text("level")?).ok_or_else(bad)?;
            let entry = Entry {
                value: e["value"].clone(),
                source: source_of(&e["source"]).ok_or_else(bad)?,
                remove: e["remove"].as_array().ok_or_else(bad)?.clone(),
            };
            read.insert(
                (text("key")?.to_string(), level, text("tag")?.to_string()),
                entry,
            );
        }
        let mut unread = BTreeMap::new();
        for r in refused {
            let bad = || villa::Error::invalid("a refused file's note that is no note");
            let text = |name: &str| r[name].as_str().ok_or_else(bad);
            let level = Level::from_name(text("level")?).ok_or_else(bad)?;
            let path = r["path"].as_str().map(str::to_string);
            let note = match r["file"].as_str() {
                Some(why) => Unread::File {
                    why: why.to_string(),
                    path,
                },
                None => Unread::Keys {
                    keys: serde_json::from_value(r["keys"].clone()).map_err(|_| bad())?,
                    lines: serde_json::from_value(r["lines"].clone()).map_err(|_| bad())?,
                    path,
                },
            };
            unread.insert((level, text("tag")?.to_string()), note);
        }
        Ok(SettingsSnapshot {
            defs: self.defs.clone(),
            entries: read,
            unread,
            generation,
        })
    }
}

fn source(source: &Source) -> Value {
    match source {
        Source::Default => json!({"kind": "default"}),
        Source::File { path, line } => {
            json!({"kind": "file", "path": path.to_string_lossy(), "line": line})
        }
        Source::Setup {
            name,
            commit,
            path,
            line,
        } => json!({"kind": "setup", "name": name, "commit": commit, "path": path, "line": line}),
        Source::Extension(id) => json!({"kind": "extension", "id": id}),
        Source::Override { source } => json!({"kind": "override", "source": source}),
        Source::Runtime => json!({"kind": "runtime"}),
    }
}

fn source_of(v: &Value) -> Option<Source> {
    let text = |name: &str| v[name].as_str().map(str::to_string);
    let line = || u32::try_from(v["line"].as_u64()?).ok();
    Some(match v["kind"].as_str()? {
        "default" => Source::Default,
        "file" => Source::File {
            path: PathBuf::from(text("path")?),
            line: line()?,
        },
        "setup" => Source::Setup {
            name: text("name")?,
            commit: text("commit")?,
            path: text("path")?,
            line: line()?,
        },
        "extension" => Source::Extension(text("id")?),
        "override" => Source::Override {
            source: text("source")?,
        },
        "runtime" => Source::Runtime,
        _ => return None,
    })
}
