//! The agent's edited files on streams (`work/files`, `work/hunks`, `work/file-at`, the map's changed set): what a session
//! changed, from the takes whose cause names it.
//!
//! - A session's **own changes** to a file are its live takes taken back (the keep-mine text of `undo_preview`) against the
//!   text now: the lines of the user around and between them are in both, so they are never the session's edits.
//! - A branch's **changes against its base** are the text of each file of its streams against the base commit's, whoever
//!   wrote it (the clash and merge rules read the tree).
//! - A file **at a step** is the text of its stream after the session's newest take at or before the step, else the base
//!   commit's file.
//! - All reads run on the store's thread, through [`super::Service::call`].

use spor::RepoBranch;
use std::collections::BTreeMap;
use std::path::Path;

use skra::{EventId, StreamId};
use spor::Store;

use super::revert::user_writer;
use super::sessions::is_disk_base;
use super::views::candidates;
use super::views::spans_of;

/// One file changed, with the lines added and removed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edit {
    pub path: String,
    pub plus: u32,
    pub minus: u32,
    /// The file is not in the base commit at all.
    pub untracked: bool,
}

/// Whether a take of session `sid` is the session's own write (an undo or a revert of it is the user's).
fn is_write(c: &spor::Cause, sid: &str) -> bool {
    c.session.as_deref() == Some(sid)
        && c.step.as_deref() != Some("undo")
        && !c.turn.as_deref().is_some_and(|t| t.starts_with("revert:"))
}

/// Lines added and removed from `old` to `new`.
fn counts(old: &str, new: &str) -> (u32, u32) {
    let (mut plus, mut minus) = (0u32, 0u32);
    for c in similar::TextDiff::from_lines(old, new).iter_all_changes() {
        match c.tag() {
            similar::ChangeTag::Insert => plus += 1,
            similar::ChangeTag::Delete => minus += 1,
            similar::ChangeTag::Equal => {}
        }
    }
    (plus, minus)
}

/// The streams a read of `branch` looks at: its trunk and the open forks of its tasks, the trunk first.
pub(crate) fn streams_of(st: &mut Store, branch: &RepoBranch) -> villa::Result<Vec<StreamId>> {
    candidates(st, branch)
}

/// The paths of every file the streams of `branch` hold.
pub fn paths_of(
    b: &saman::Blocking,
    st: &mut Store,
    branch: &RepoBranch,
) -> villa::Result<Vec<String>> {
    let mut out = std::collections::BTreeSet::new();
    for s in streams_of(st, branch)? {
        for p in st.paths(b, s)?.into_keys() {
            out.insert(p.to_string_lossy().into_owned());
        }
    }
    Ok(out.into_iter().collect())
}

/// Session `sid`'s own changes in `branch`, per file: (path, the text with them taken back, the text now).
fn own_texts(
    b: &saman::Blocking,
    st: &mut Store,
    branch: &RepoBranch,
    sid: &str,
) -> villa::Result<BTreeMap<String, (String, String)>> {
    let user = user_writer(st)?;
    let mut out = BTreeMap::new();
    for s in streams_of(st, branch)? {
        let mut evs: Vec<EventId> = Vec::new();
        for t in st.takes(b, s)? {
            if is_write(&t.cause, sid) {
                for h in st.take_hunks(b, s, t.index)? {
                    if h.live {
                        evs.extend(h.events);
                    }
                }
            }
        }
        evs.sort();
        evs.dedup();
        if evs.is_empty() {
            continue;
        }
        for f in st.undo_preview(b, s, user, &evs)? {
            if f.after != f.now {
                out.insert(f.path.to_string_lossy().into_owned(), (f.after, f.now));
            }
        }
    }
    Ok(out)
}

/// Session `sid`'s own files in `branch`, with their line counts; `in_base` says whether the base commit holds a path.
pub fn own_edits(
    b: &saman::Blocking,
    st: &mut Store,
    branch: &RepoBranch,
    sid: &str,
    in_base: &dyn Fn(&str) -> bool,
) -> villa::Result<Vec<Edit>> {
    Ok(own_texts(b, st, branch, sid)?
        .into_iter()
        .map(|(path, (old, new))| {
            let (plus, minus) = counts(&old, &new);
            Edit {
                untracked: !in_base(&path),
                plus,
                minus,
                path,
            }
        })
        .collect())
}

/// A unified diff of `rel` from `old` to `new`.
fn unified(rel: &str, old: &str, new: &str) -> String {
    let (a, b) = (format!("a/{rel}"), format!("b/{rel}"));
    let body = similar::TextDiff::from_lines(old, new)
        .unified_diff()
        .header(&a, &b)
        .to_string();
    format!("diff --git {a} {b}\n{body}")
}

/// `rel`'s change by session `sid`'s own takes in `branch` as a unified diff (`diff --git a/REL b/REL`); empty when they
/// changed nothing there.
pub fn own_diff(
    b: &saman::Blocking,
    st: &mut Store,
    branch: &RepoBranch,
    sid: &str,
    rel: &str,
) -> villa::Result<String> {
    Ok(own_texts(b, st, branch, sid)?
        .get(rel)
        .map(|(old, new)| unified(rel, old, new))
        .unwrap_or_default())
}

/// The files of `branch` against the base commit's text (`base_text`), whoever wrote them.
pub fn branch_edits(
    b2: &saman::Blocking,
    st: &mut Store,
    branch: &RepoBranch,
    base_text: &dyn Fn(&str) -> Option<String>,
) -> villa::Result<Vec<Edit>> {
    // a fork of a task that holds the file has the newer text: the later stream wins
    let mut now: BTreeMap<String, String> = BTreeMap::new();
    for s in streams_of(st, branch)? {
        let walk = st.walk(b2, s)?;
        for (path, why) in &walk.left_out {
            tracing::info!(path = %path.display(), "streams: the edits of a branch leave a file out: {why}");
        }
        for path in walk.files.into_keys() {
            if let Some(b) = st.text(b2, s, &path)? {
                now.insert(
                    path.to_string_lossy().into_owned(),
                    String::from_utf8_lossy(&b).into_owned(),
                );
            }
        }
    }
    Ok(now
        .into_iter()
        .filter_map(|(path, new)| {
            let base = base_text(&path);
            let old = base.clone().unwrap_or_default();
            if old == new {
                return None;
            }
            let (plus, minus) = counts(&old, &new);
            Some(Edit {
                untracked: base.is_none(),
                plus,
                minus,
                path,
            })
        })
        .collect())
}

/// `rel` as session `sid` had it after its newest take at or before step `seq`, with that step (0: before its first take,
/// the base commit's file `base`). None when neither the streams nor the base hold it.
pub fn file_at(
    b2: &saman::Blocking,
    st: &mut Store,
    branch: &RepoBranch,
    sid: &str,
    rel: &str,
    seq: u64,
    base: &dyn Fn() -> Option<Vec<u8>>,
) -> villa::Result<Option<(Vec<u8>, u64)>> {
    // the newest take of the session at or before the step: (step, stream, end of the take in the list)
    let mut at: Option<(u64, StreamId, usize)> = None;
    for s in streams_of(st, branch)? {
        for t in st.takes(b2, s)? {
            if !is_write(&t.cause, sid) {
                continue;
            }
            let Some(step) = t.cause.step.as_deref().and_then(|v| v.parse::<u64>().ok()) else {
                continue;
            };
            if step <= seq && at.is_none_or(|(n, _, _)| step >= n) {
                at = Some((step, s, t.index + t.count));
            }
        }
    }
    let Some((step, s, end)) = at else {
        return Ok(base().map(|b| (b, 0)));
    };
    if let Some(doc) = st.paths(b2, s)?.get(Path::new(rel)).copied() {
        let version = st.version_at(b2, s, end)?;
        let text: String = st.doc_at(b2, s, doc, &version)?.text.into_iter().collect();
        // a path the base lacks and the agent had not yet made (or removed): nothing there
        let there = !text.is_empty() || base().is_some();
        return Ok(there.then(|| (text.into_bytes(), step)));
    }
    Ok(base().map(|b| (b, step)))
}

/// Whether `branch`'s streams hold text that is not session `sid`'s: the user's typing, another session's writes, never the
/// disk's text before the session's first write.
pub fn shared(
    b: &saman::Blocking,
    st: &mut Store,
    branch: &RepoBranch,
    sid: &str,
) -> villa::Result<bool> {
    for s in streams_of(st, branch)? {
        for t in st.takes(b, s)? {
            if t.cause.session.as_deref() == Some(sid) {
                continue;
            }
            let disk = st
                .writer_at(b, s, t.index)?
                .and_then(|w| st.writer_of(w))
                .is_some_and(|spec| is_disk_base(&spec));
            if !disk {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// The newest take (its list index) of session `sid` among the chars of `rel` in `branch`'s streams: the record that wrote
/// the file last, for the comment steer. None when the session wrote none of its text.
pub fn newest_write(
    b: &saman::Blocking,
    st: &mut Store,
    branch: &RepoBranch,
    rel: &str,
    sid: &str,
) -> villa::Result<Option<i64>> {
    let mut newest: Option<i64> = None;
    for s in streams_of(st, branch)? {
        let Some(text) = st.text(b, s, Path::new(rel))? else {
            continue;
        };
        let len = String::from_utf8_lossy(&text).chars().count();
        for span in spans_of(b, st, s, Path::new(rel), 0..len)? {
            if span.session.as_deref() == Some(sid) {
                newest = Some(newest.map_or(span.record, |n| n.max(span.record)));
            }
        }
    }
    Ok(newest)
}

/// What an editor shows of one file: the trunk's text of it (the editor's journal is taken into the trunk, so unsaved typing
/// is in it), the trunk's version (its list length: it grows with each take) and the lines each author wrote.
pub struct Buffer {
    pub text: String,
    pub version: u64,
    /// Author keys (`user`, `agent:<session>`, `external:<source>`) and the lines each wrote, sorted by key.
    pub by: crate::ranges::LinesBy,
}

/// The author key of a span's author, as the gutter names it.
fn author_key(author: Option<&serde_json::Value>) -> String {
    let text = |k: &str| author.and_then(|a| a[k].as_str()).unwrap_or("?");
    match author.and_then(|a| a["kind"].as_str()) {
        Some("agent") => format!("agent:{}", text("session")),
        Some("external") => format!("external:{}", text("source")),
        _ => "user".to_owned(),
    }
}

/// The trunk of `branch`'s `rel` as an editor's buffer; none when the trunk has no such file.
pub fn buffer_of(
    b2: &saman::Blocking,
    st: &mut Store,
    branch: &RepoBranch,
    rel: &str,
) -> villa::Result<Option<Buffer>> {
    let s = st.trunk(branch)?;
    let path = Path::new(rel);
    let Some(text) = st.text(b2, s, path)? else {
        return Ok(None);
    };
    let text = String::from_utf8_lossy(&text).into_owned();
    let chars = text.chars().count();
    let blame: Vec<(std::ops::Range<usize>, String)> = spans_of(b2, st, s, path, 0..chars)?
        .into_iter()
        .filter_map(|sp| {
            let (a, b) = (
                usize::try_from(sp.start).ok()?,
                usize::try_from(sp.end).ok()?,
            );
            Some((a..b, author_key(sp.author.as_ref())))
        })
        .collect();
    let kept = crate::ranges::AgentRanges::rebuild(&text, &blame);
    let by = kept
        .authors()
        .into_iter()
        .map(|a| {
            let lines = kept.ranges(&a);
            (a, lines)
        })
        .collect();
    Ok(Some(Buffer {
        text,
        version: st.list_len(b2, s)? as u64,
        by,
    }))
}

#[cfg(test)]
mod tests;
