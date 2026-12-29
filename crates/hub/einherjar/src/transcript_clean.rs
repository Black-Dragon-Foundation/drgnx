//! `agents/conversation/clean`: the conversations saved before the hub asked about each file, written again once with
//! the text of private files taken out (docs/develop/agents-panel.md). Without APPLY it only counts and names. It runs
//! only when the user calls it, and it deletes no file.
//!
//! test-pattern: conformance (agents/conversation-clean)

use crate::agents_list;
use crate::host::Host;
use runstav::methods::agent_rows::{CleanFile, CleanParams, Cleaned, RefusalData};
use runstav::methods::agents::Entry;
use runstav::wire::Error;
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::PathBuf;
use stofn::errors::{internal, invalid_at as invalid};

/// The most files that one answer names.
const NAMED: usize = 1000;

/// One old file: what would be written in the place of each entry that changes.
struct Old {
    sid: String,
    name: Option<String>,
    changed: Vec<(u64, Entry, Entry)>,
    private: BTreeSet<String>,
}

fn private_name(e: &Entry) -> Option<String> {
    (e.rest.get("private").and_then(Value::as_bool) == Some(true))
        .then(|| e.rest.get("title")?.as_str().map(str::to_owned))
        .flatten()
}

pub async fn clean(front: &dyn Host, p: CleanParams) -> Result<Cleaned, Error> {
    let store = agents_list::transcripts(front)?;
    let mut old: Vec<Old> = Vec::new();
    let mut unreadable = Vec::new();
    for c in agents_list::saved(front).await? {
        let (reader, sid) = (store.clone(), c.session.clone());
        let folder = c.folder.map(PathBuf::from);
        let looked = crate::clock::blocking(move |b| {
            // a folder that is gone says nothing about a relative name
            let folder = folder.filter(|f| eitri::fs::present(b, f));
            (reader.old_entries(b, &sid), folder)
        })
        .await
        .map_err(internal)?;
        let (entries, folder) = match looked {
            (Ok(Some(entries)), folder) => (entries, folder),
            (Ok(None), _) => continue,
            (Err(e), _) => {
                tracing::warn!(sid = c.session, "a saved conversation cannot be read: {e}");
                unreadable.push(c.session);
                continue;
            }
        };
        let judged = crate::private_entry::judged(Some(front), folder, entries.clone()).await;
        if judged.len() != entries.len() {
            unreadable.push(c.session);
            continue;
        }
        let private = judged.iter().filter_map(|(_, e)| private_name(e)).collect();
        let changed = entries
            .into_iter()
            .zip(judged)
            .filter(|((_, was), (_, now))| was != now)
            .map(|((n, was), (_, now))| (n, was, now))
            .collect();
        old.push(Old {
            sid: c.session,
            name: c.name,
            changed,
            private,
        });
    }
    let count = u32::try_from(old.len()).unwrap_or(u32::MAX);
    let files = old
        .iter()
        .take(NAMED)
        .map(|o| CleanFile {
            session: o.sid.clone(),
            name: o.name.clone(),
            steps: u32::try_from(o.changed.len()).unwrap_or(u32::MAX),
            private: o.private.iter().cloned().collect(),
        })
        .collect();
    let apply = p.apply == Some(true);
    if apply {
        if p.count != Some(count) {
            let error = invalid("count", format!("there are {count} conversations to clean"));
            return Err(
                match serde_json::to_value(RefusalData::CountChanged { count }) {
                    Ok(data) => error.with_data(data),
                    Err(_) => error,
                },
            );
        }
        for o in old {
            let (writer, sid) = (store.clone(), o.sid.clone());
            let written = crate::clock::blocking(move |b| writer.clean(b, &sid, &o.changed)).await;
            match written.map_err(internal)? {
                Ok(()) => {}
                Err(e) => {
                    tracing::warn!(
                        sid = o.sid,
                        "a saved conversation is not written again: {e}"
                    );
                    unreadable.push(o.sid);
                }
            }
        }
    }
    Ok(Cleaned {
        files,
        count,
        unreadable,
        applied: apply,
    })
}
