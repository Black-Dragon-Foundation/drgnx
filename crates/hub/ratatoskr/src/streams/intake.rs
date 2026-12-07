//! Journal intake: the editors' journals into the store. The hub reads (`skra::Journal::read_from`) and never writes.
//!
//! Each document's journal is read from the position in the store's own `journal_pos` row. The events are grouped by task, each
//! group goes to its stream, and the new position is committed with the last group. A hub that ended between two groups reads
//! the earlier group again: the store drops an event it has, so nothing is taken twice.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use skra::{DocId, Event, Journal, TaskId};
use spor::{Cause, Store, TakeFrom, Taken};

use super::Service;

/// The documents that have a journal under `root`: one folder for each, named by the document's id in 16 hex digits.
pub(super) fn docs_in(root: &Path) -> villa::Result<Vec<DocId>> {
    let rd = match std::fs::read_dir(root) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let mut docs = Vec::new();
    for entry in rd {
        let name = entry?.file_name();
        if let Some(n) = name
            .to_str()
            .filter(|s| s.len() == 16)
            .and_then(|s| u64::from_str_radix(s, 16).ok())
        {
            docs.push(DocId(n));
        }
    }
    docs.sort();
    Ok(docs)
}

/// One document's journal into the store.
fn intake_doc(
    st: &mut Store,
    root: &Path,
    branch: &str,
    doc: DocId,
    cause: &Cause,
) -> villa::Result<Taken> {
    let from = st.journal_pos(root, doc)?.unwrap_or_default();
    let (events, pos) = Journal::read_from(root, doc, from)?;
    let mut sum = Taken::default();
    if events.is_empty() && pos == from {
        return Ok(sum);
    }
    let mut groups: Vec<(Option<TaskId>, Vec<Event>)> = Vec::new();
    for ev in events {
        match groups.iter_mut().find(|g| g.0 == ev.task) {
            Some(g) => g.1.push(ev),
            None => groups.push((ev.task, vec![ev])),
        }
    }
    if groups.is_empty() {
        groups.push((None, Vec::new()));
    }
    let last = groups.len() - 1;
    for (i, (task, evs)) in groups.into_iter().enumerate() {
        let s = st.stream_for(task, branch)?;
        let upto = if i == last { pos } else { from };
        let t = st.take(
            s,
            &evs,
            cause,
            TakeFrom::Journal {
                root: root.to_path_buf(),
                doc,
                upto,
            },
        )?;
        sum.added += t.added;
        sum.duplicates += t.duplicates;
        sum.version = sum.version.max(t.version);
    }
    Ok(sum)
}

/// Every journal of every project in `projects` (journal folder, branch) into the store. A document whose journal the store
/// refuses is told and left; the others go on. The batches of a journal carry the cause a session noted for it, which the
/// first batch with events uses up.
pub(super) fn intake_all(
    st: &mut Store,
    projects: &[(PathBuf, String)],
    noted: &Mutex<BTreeMap<PathBuf, Cause>>,
) -> Taken {
    let mut sum = Taken::default();
    for (root, branch) in projects {
        let cause = saman::lock(noted).get(root).cloned().unwrap_or_default();
        let docs = match docs_in(root) {
            Ok(d) => d,
            Err(e) => {
                tracing::warn!(root = %root.display(), "streams: a journal folder is not read: {e}");
                continue;
            }
        };
        for doc in docs {
            match intake_doc(st, root, branch, doc, &cause) {
                Ok(t) => {
                    if t.added > 0 {
                        saman::lock(noted).remove(root);
                    }
                    sum.added += t.added;
                    sum.duplicates += t.duplicates;
                    sum.version = sum.version.max(t.version);
                }
                Err(e) => tracing::warn!(
                    root = %root.display(),
                    doc = doc.0,
                    "streams: a journal is not taken: {e}"
                ),
            }
        }
    }
    sum
}

impl Service {
    /// Reads every journal of every project an editor opened, each from its position in the store, and takes the new events;
    /// the take, its cause and the new position commit together, so a crash takes nothing twice. What it took.
    pub async fn intake_once(&self) -> villa::Result<Taken> {
        let (projects, noted) = (self.projects(), self.noted.clone());
        self.call(move |st| intake_all(st, &projects, &noted)).await
    }
}
