//! What the user's deny list keeps out of an answer to an agent. A record is judged here by its ties (its source, a
//! path in its id, `data.path`, an imported record's file), with the list in force now, so a record that the list
//! denies does not reach an agent in the time before [`crate::privacy::apply`] retires it. While the user's file has a
//! problem, every record with such a tie is kept out. A quote in free text ties nothing.
//!
//! One [`KeptOut`] serves one answer: it counts the records it kept out, so that the answer can say how many are
//! missing.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::Value;

use crate::deny::{DenyList, SharedDeny, Source, paths_of};
use crate::store::{CoordDb, CoordError};

/// The records an answer must not carry.
#[derive(Debug, Default)]
pub struct KeptOut {
    ids: HashSet<String>,
    met: Mutex<BTreeSet<String>>,
}

impl KeptOut {
    /// For the user's own answers: the list is for agents.
    pub fn nothing() -> KeptOut {
        KeptOut::default()
    }

    /// IDS kept out, for a test of a door: the product judges ([`kept_by`]).
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn of(ids: &[&str]) -> KeptOut {
        KeptOut {
            ids: ids.iter().map(|id| (*id).to_owned()).collect(),
            met: Mutex::default(),
        }
    }

    /// Whether the record ID stays out of the answer. A record that was asked about and stays out is counted.
    pub fn keeps(&self, id: &str) -> bool {
        let kept = self.ids.contains(id);
        if kept {
            saman::lock(&self.met).insert(id.to_owned());
        }
        kept
    }

    /// How many records this answer left out so far.
    pub fn left_out(&self) -> usize {
        saman::lock(&self.met).len()
    }

    /// The line the answer adds when a record was left out. It names none.
    pub fn note(&self) -> Option<String> {
        match self.left_out() {
            0 => None,
            1 => Some("1 record is kept out by your deny list".into()),
            n => Some(format!("{n} records are kept out by your deny list")),
        }
    }

    /// TEXT with [`KeptOut::note`] as its last line.
    pub fn noted(&self, mut text: String) -> String {
        if let Some(note) = self.note() {
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(&note);
        }
        text
    }
}

/// The records of DB that LIST keeps from an agent.
pub async fn kept_by(db: &CoordDb, list: Arc<DenyList>) -> Result<KeptOut, CoordError> {
    let tied: Vec<(String, Option<String>, String)> = db
        .read(|c| {
            let mut stmt = c.prepare(
                "select id, source, data from entity \
                 where source is not null or id glob '*:/*' or json_extract(data, '$.path') is not null \
                    or json_extract(data, '$.records.file') is not null or json_extract(data, '$.paths') is not null",
            )?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        })
        .await?;
    let ids = saman::blocking::FS
        .run("records-kept-out", move |b| {
            // many records share a file: each path is resolved once in this call, never kept past it
            let mut seen: HashMap<PathBuf, bool> = HashMap::new();
            let mut denied = |path: PathBuf| {
                *seen
                    .entry(path)
                    .or_insert_with_key(|p| crate::privacy::path_denied(b, &list, p))
            };
            tied.into_iter()
                .filter(|(id, source, data)| {
                    let data: Value = serde_json::from_str(data).unwrap_or(Value::Null);
                    let source = source
                        .as_deref()
                        .and_then(Source::parse)
                        .unwrap_or(Source::Recorded);
                    paths_of(&source, id, &data)
                        .into_iter()
                        .chain(named_paths(&data).map(PathBuf::from))
                        .any(|p| p.is_absolute() && denied(p))
                })
                .map(|(id, _, _)| id)
                .collect()
        })
        .await
        .map_err(|e| CoordError::Sql(e.to_string()))?;
    Ok(KeptOut {
        ids,
        met: Mutex::default(),
    })
}

/// The absolute paths of `data.paths` (a decision's: one text, its paths apart by commas or spaces).
fn named_paths(data: &Value) -> impl Iterator<Item = &str> {
    data.get("paths")
        .and_then(Value::as_str)
        .into_iter()
        .flat_map(|all| all.split([',', ' ', '\n']))
        .filter(|p| p.starts_with('/'))
}

/// [`kept_by`] the list in force now.
pub async fn kept_out(db: &CoordDb, deny: &SharedDeny) -> Result<KeptOut, CoordError> {
    let list = deny.look().await.door();
    kept_by(db, list).await
}

#[cfg(test)]
mod tests;
