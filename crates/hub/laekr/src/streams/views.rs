//! The history's views on streams (`docs/develop/streams.md`, "Views of a stream"): who wrote a range of a file
//! (`history/blame`), what a branch changed since a record (`history/hunks`), the hunks of a record, why a hunk is there
//! and the revert of one hunk (`history/op/hunks`, `history/provenance`, `history/revert/hunk`), and the git methods that
//! read the text the editor holds of a file (`git/blame`, `git/blame/line`, `git/stage-hunk`, `history/hunks/head`,
//! `history/eol-fit`, `history/line-positions`). The wire names and shapes are the old history's.
//!
//! - A **record** is a take of a stream, named by the list index of its first event; a record's cause is the take's cause.
//! - The stream a request reads is the trunk of the checkout's branch, or, for a session or a record, the open fork of a
//!   task that holds it.
//! - The text of a file the editor holds is the stream's text of it (the editor's journal is taken into the trunk).
//! - All reads and the one write (a hunk's revert) run on the store's thread, through [`Service::call`].
//!   User only.

use spor::RepoBranch;
use std::collections::HashMap;
use std::ops::Range;
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use runstav::methods::history as w;
use runstav::page::{Page, after_key, cursor_after, cursor_gone, group_runs, page_offset};
use runstav::wire::Error;
use serde_json::{Value, json};
use skra::{EventId, StreamId, WriterId};
use spor::{Cause, Store, StreamState, WriterKind};

use super::Service;
use super::methods::{invalid, service, wire};
use crate::git_actions::views::{Checkout, head_hunks};
use crate::host::Host;
use crate::undo::revert::{refused, user_only};
use einherjar::session::internal;
use stofn::caller::Caller;

fn n(v: usize) -> i64 {
    i64::try_from(v).unwrap_or(i64::MAX)
}

/// `f` on the store's thread (with that thread's token), its error as the wire's.
async fn on<T: Send + 'static>(
    svc: &Service,
    f: impl FnOnce(&saman::Blocking, &mut Store) -> villa::Result<T> + Send + 'static,
) -> Result<T, Error> {
    svc.call(f).await.map_err(wire)?.map_err(wire)
}

/// The service, the checkout's folder and the branch it follows (the checkout's `HEAD` is read on a blocking thread).
async fn at(f: &dyn Host, worktree: &str) -> Result<(Arc<Service>, PathBuf, RepoBranch), Error> {
    let svc = service(f)?.clone();
    let root = PathBuf::from(worktree);
    let branch = svc
        .branch_at(&root)
        .await
        .ok_or_else(|| invalid("worktree", format!("{worktree} follows no branch")))?;
    let at = root.clone();
    let branch = crate::clock::blocking(move |b| super::sessions::repo_branch(b, &at, &branch))
        .await
        .map_err(wire)?;
    Ok((svc, root, branch))
}

/// The trunk of `branch` and the open forks of tasks made from it, the trunk first.
pub(super) fn candidates(st: &mut Store, branch: &RepoBranch) -> villa::Result<Vec<StreamId>> {
    let trunk = st.trunk(branch)?;
    let mut out = vec![trunk];
    for s in st.streams()? {
        if s.parent == Some(trunk) && matches!(s.state, StreamState::Open { .. }) {
            out.push(s.id);
        }
    }
    Ok(out)
}

/// The fork whose takes name session `sid`, else the trunk.
pub(super) fn view_stream(
    b: &saman::Blocking,
    st: &mut Store,
    branch: &RepoBranch,
    sid: Option<&str>,
) -> villa::Result<StreamId> {
    let all = candidates(st, branch)?;
    if let Some(sid) = sid {
        for s in all.iter().skip(1) {
            if st
                .takes(b, *s)?
                .iter()
                .any(|t| t.cause.session.as_deref() == Some(sid))
            {
                return Ok(*s);
            }
        }
    }
    Ok(all[0])
}

/// The stream that has a take at list index `op`: the trunk first.
fn stream_with_take(
    b: &saman::Blocking,
    st: &mut Store,
    branch: &RepoBranch,
    op: usize,
) -> villa::Result<StreamId> {
    let all = candidates(st, branch)?;
    for s in &all {
        if st.takes(b, *s)?.iter().any(|t| t.index == op) {
            return Ok(*s);
        }
    }
    Ok(all[0])
}

/// The stream whose text of `rel` is the newest: an open fork that took something and holds the file, else the trunk.
fn stream_with_path(
    b: &saman::Blocking,
    st: &mut Store,
    branch: &RepoBranch,
    rel: &Path,
) -> villa::Result<StreamId> {
    let all = candidates(st, branch)?;
    for s in all.iter().skip(1).rev() {
        if !st.takes(b, *s)?.is_empty() && st.paths(b, *s)?.contains_key(rel) {
            return Ok(*s);
        }
    }
    Ok(all[0])
}

/// A writer as the history names an author: `{kind: user}`, `{kind: agent, session}`, `{kind: external, source}`.
fn author(st: &Store, w: WriterId) -> Option<Value> {
    let spec = st.writer_of(w)?;
    Some(match spec.kind {
        WriterKind::Person => json!({"kind": "user"}),
        // what the hub writes for the user's undo
        WriterKind::Hub if spec.name == "user" => json!({"kind": "user"}),
        WriterKind::Agent => json!({"kind": "agent", "session": spec.name}),
        WriterKind::Outside if spec.name.starts_with("ext:") => {
            json!({"kind": "agent", "session": spec.name})
        }
        WriterKind::Outside => json!({"kind": "external", "source": spec.name}),
        k => json!({"kind": k.word(), "name": spec.name}),
    })
}

fn wire_cause(c: &Cause) -> w::OpCause {
    w::OpCause {
        session: c.session.clone(),
        step: c.step.clone(),
        task: c.task.clone(),
        decision: c.decision.clone(),
    }
}

/// The text of the document at `rel` in stream `s`.
fn text_of(
    b2: &saman::Blocking,
    st: &mut Store,
    s: StreamId,
    rel: &Path,
) -> villa::Result<Option<String>> {
    Ok(st
        .text(b2, s, rel)?
        .map(|b| String::from_utf8_lossy(&b).into_owned()))
}

/// Who wrote the chars `range` of `rel` in stream `s`: one span for each run of one take. Text of the base (no take wrote
/// it) is left out; a range past the text is cut.
pub(super) fn spans_of(
    b2: &saman::Blocking,
    st: &mut Store,
    s: StreamId,
    rel: &Path,
    range: Range<usize>,
) -> villa::Result<Vec<w::BlameSpan>> {
    let Some(authors) = st.char_authors(b2, s, rel)? else {
        return Ok(Vec::new());
    };
    let len = authors.len();
    let (a, b) = (range.start.min(len), range.end.min(len));
    if a >= b {
        return Ok(Vec::new());
    }
    let mut ids: Vec<EventId> = authors[a..b].iter().flatten().copied().collect();
    ids.sort();
    ids.dedup();
    // the text the disk held before a session's first write is no record's: it has no span
    ids.retain(|id| {
        st.writer_of(id.writer)
            .is_none_or(|spec| !super::sessions::is_disk_base(&spec))
    });
    let found = st.takes_of(b2, s, &ids)?;
    let take_of: HashMap<EventId, usize> = ids
        .iter()
        .copied()
        .zip(found)
        .filter_map(|(id, t)| Some((id, t?)))
        .collect();
    let causes: HashMap<usize, Cause> = st
        .takes(b2, s)?
        .into_iter()
        .map(|t| (t.index, t.cause))
        .collect();
    let mut out = Vec::new();
    // the run that is open: where it starts, its take and its first event
    let mut open: Option<(usize, usize, EventId)> = None;
    // one more step past the end closes the last run
    let chars = authors[a..b].iter().copied().chain(std::iter::once(None));
    for (i, id) in (a..=b).zip(chars) {
        let cur = id.and_then(|id| take_of.get(&id).map(|t| (*t, id)));
        if let (Some((_, t, _)), Some((ct, _))) = (&open, cur)
            && *t == ct
        {
            continue;
        }
        if let Some((start, t, first)) = open.take() {
            let cause = causes.get(&t).cloned().unwrap_or_default();
            // text an agent's write made through an editor's buffer is the editor's events with the session's cause:
            // the agent's, not the user's
            // (a revert's or an undo's takes name the session too, and are the user's)
            let by_user = cause.step.as_deref() == Some("undo")
                || cause
                    .turn
                    .as_deref()
                    .is_some_and(|t| t.starts_with("revert:"));
            let author = match (&cause.session, author(st, first.writer)) {
                (Some(session), Some(a)) if a["kind"] == "user" && !by_user => {
                    Some(json!({"kind": "agent", "session": session}))
                }
                (_, a) => a,
            };
            out.push(w::BlameSpan {
                start: n(start),
                end: n(i),
                author,
                record: n(t),
                session: cause.session,
                step: cause.step,
            });
        }
        if let Some((ct, id)) = cur {
            open = Some((i, ct, id));
        }
    }
    Ok(out)
}

/// `history/blame`.
pub async fn blame(f: &dyn Host, c: &Caller, p: w::BlameParams) -> Result<w::Blamed, Error> {
    user_only(c)?;
    let scope = format!(
        "history/blame|{}|{}|{}|{}",
        p.worktree_root, p.path, p.start, p.end
    );
    let page = Page::resolve(
        p.limit,
        p.cursor.as_ref(),
        w::SPANS_DEFAULT_LIMIT,
        w::SPANS_MAX_LIMIT,
        &scope,
    )?;
    let (Ok(start), Ok(end)) = (usize::try_from(p.start), usize::try_from(p.end)) else {
        return Err(invalid("start", "offsets are not negative"));
    };
    if end < start {
        return Err(invalid("end", "the range ends before it starts"));
    }
    let (svc, _, branch) = at(f, &p.worktree_root).await?;
    let rel = PathBuf::from(&p.path);
    let spans = on(&svc, move |b, st| {
        let s = stream_with_path(b, st, &branch, &rel)?;
        spans_of(b, st, s, &rel, start..end)
    })
    .await?;
    // the spans of the range are in the order of the text: a span is named by its place in them
    let (spans, info) = page_offset(spans, &page, &scope)?;
    Ok(w::Blamed {
        spans,
        next: info.next,
        remaining: info.remaining,
    })
}

/// What stream `s` changed since its first `since` events, as the files' hunks numbered as git numbers them.
fn hunks_since(
    b: &saman::Blocking,
    st: &mut Store,
    s: StreamId,
    since: usize,
) -> villa::Result<(Vec<w::FileHunks>, Vec<String>)> {
    // a place inside a take is the end of that take: a take is one record, never half of one
    let mut since = since;
    for t in st.takes(b, s)? {
        if t.index < since && since < t.index + t.count {
            since = t.index + t.count;
        }
    }
    let (then, now) = (st.version_at(b, s, since)?, st.stream_version(b, s)?);
    let (mut files, mut unknown) = (Vec::new(), Vec::new());
    // only what an event after SINCE changed is read: a stream holds thousands of files
    let changed = st.docs_since(b, s, since)?;
    for (path, doc) in st.paths(b, s)? {
        if st.not_known(doc)? {
            unknown.push(path.to_string_lossy().into_owned());
            continue;
        }
        if !changed.contains(&doc) {
            continue;
        }
        let before: String = st.doc_at(b, s, doc, &then)?.text.into_iter().collect();
        let after: String = st.doc_at(b, s, doc, &now)?.text.into_iter().collect();
        if before == after {
            continue;
        }
        files.push(w::FileHunks {
            path: path.to_string_lossy().into_owned(),
            hunks: head_hunks(&before, &after)
                .into_iter()
                .map(|h| w::LineHunk {
                    old_start: h.old_start,
                    old_count: h.old_count,
                    new_start: h.new_start,
                    new_count: h.new_count,
                })
                .collect(),
        });
    }
    Ok((files, unknown))
}

/// `history/hunks`: the stream a trunk's git branch names, or `stream:<id>`.
pub async fn hunks(
    f: &dyn Host,
    c: &Caller,
    p: w::BranchHunksParams,
) -> Result<w::BranchHunks, Error> {
    user_only(c)?;
    let scope = format!("history/hunks|{}|{}|{}", p.worktree, p.branch, p.since);
    let page = Page::resolve(
        p.limit,
        p.cursor.as_ref(),
        w::SPANS_DEFAULT_LIMIT,
        w::SPANS_MAX_LIMIT,
        &scope,
    )?;
    let svc = service(f)?.clone();
    let since = usize::try_from(p.since).map_err(|_| invalid("since", "a negative record"))?;
    let (root, name) = (PathBuf::from(&p.worktree), p.branch.clone());
    let (files, unknown) = on(&svc, move |b, st| {
        let s = match name.strip_prefix("stream:").map(str::parse::<u64>) {
            Some(Ok(id)) => st.stream(skra::StreamId(id))?.id,
            _ => super::branches::named(b, st, &root, &name)?,
        };
        hunks_since(b, st, s, since)
    })
    .await?;
    // a page is a number of hunks, over all the files; each page groups its hunks by file again
    let rows: Vec<(String, w::LineHunk)> = files
        .into_iter()
        .flat_map(|f| f.hunks.into_iter().map(move |h| (f.path.clone(), h)))
        .collect();
    let (rows, info) = page_offset(rows, &page, &scope)?;
    Ok(w::BranchHunks {
        unknown,
        files: group_runs(rows)
            .into_iter()
            .map(|(path, hunks)| w::FileHunks { path, hunks })
            .collect(),
        next: info.next,
        remaining: info.remaining,
    })
}

/// The names `history/op/hunks` gives a hunk's undoers.
fn undone_by(
    b: &saman::Blocking,
    st: &mut Store,
    s: StreamId,
    takes: &[usize],
) -> villa::Result<Vec<w::UndoneBy>> {
    let mut out = Vec::new();
    for t in takes {
        let writer = st.writer_at(b, s, *t)?;
        out.push(w::UndoneBy {
            op: n(*t),
            author: writer.and_then(|wr| author(st, wr)),
        });
    }
    Ok(out)
}

/// The hunks of record `op`, or of every record of session `session`, in the stream that holds them.
pub fn hunks_of(
    b: &saman::Blocking,
    st: &mut Store,
    branch: &RepoBranch,
    op: Option<i64>,
    session: Option<&str>,
) -> villa::Result<Vec<w::OpHunk>> {
    let (s, wanted) = match (op, session) {
        (Some(op), _) => {
            let op = usize::try_from(op).map_err(|_| villa::Error::invalid("a negative record"))?;
            (stream_with_take(b, st, branch, op)?, vec![op])
        }
        (None, Some(sid)) => {
            let s = view_stream(b, st, branch, Some(sid))?;
            let own = st
                .takes(b, s)?
                .into_iter()
                .filter(|t| {
                    t.cause.session.as_deref() == Some(sid)
                        && t.cause.step.as_deref() != Some("undo")
                })
                .map(|t| t.index)
                .collect();
            (s, own)
        }
        (None, None) => (st.trunk(branch)?, Vec::new()),
    };
    let causes: HashMap<usize, Cause> = st
        .takes(b, s)?
        .into_iter()
        .map(|t| (t.index, t.cause))
        .collect();
    let mut out = Vec::new();
    for take in wanted {
        let cause = causes.get(&take).cloned().unwrap_or_default();
        for h in st.take_hunks(b, s, take)? {
            let state = if h.undone_by.is_empty() {
                w::HunkState::Live
            } else if h.live {
                w::HunkState::PartlyUndone
            } else {
                w::HunkState::Undone
            };
            let by = undone_by(b, st, s, &h.undone_by)?;
            out.push(w::OpHunk {
                op: n(take),
                cause: wire_cause(&cause),
                path: h.path.to_string_lossy().into_owned(),
                index: n(h.index),
                start_line: n(h.start_line),
                end_line: n(h.end_line),
                text: h.text,
                deleted: h.deleted,
                state,
                undone_by: by,
            });
        }
    }
    Ok(out)
}

/// `history/op/hunks`.
pub async fn op_hunks(f: &dyn Host, c: &Caller, p: w::OpHunksParams) -> Result<w::OpHunks, Error> {
    user_only(c)?;
    let scope = format!("history/op/hunks|{}|{:?}|{:?}", p.worktree, p.op, p.session);
    let page = Page::resolve(
        p.limit,
        p.cursor.as_ref(),
        w::HUNKS_DEFAULT_LIMIT,
        w::HUNKS_MAX_LIMIT,
        &scope,
    )?;
    if p.op.is_some() == p.session.is_some() {
        return Err(invalid("op", "name one record (op) or one session"));
    }
    let (svc, _, branch) = at(f, &p.worktree).await?;
    let session = p
        .session
        .map(|s| s.trim_start_matches("session:").to_owned());
    let op = p.op;
    let hunks = on(&svc, move |b, st| {
        hunks_of(b, st, &branch, op, session.as_deref())
    })
    .await?;
    let (hunks, info) = page_offset(hunks, &page, &scope)?;
    Ok(w::OpHunks {
        hunks,
        next: info.next,
        remaining: info.remaining,
    })
}

/// Where LINE (1-based) of TEXT starts, in bytes; none past the text (the empty line after a last line break is no line).
fn line_start(text: &str, line: usize) -> Option<usize> {
    let mut at = 0;
    for _ in 1..line {
        at += text[at..].find('\n')? + 1;
    }
    (at < text.len()).then_some(at)
}

/// The record that wrote the text of LINE of `rel`, and the index of its hunk that holds the line.
fn hunk_at(
    b2: &saman::Blocking,
    st: &mut Store,
    branch: &RepoBranch,
    rel: &Path,
    line: usize,
) -> villa::Result<Option<(i64, usize)>> {
    let s = stream_with_path(b2, st, branch, rel)?;
    let text = text_of(b2, st, s, rel)?.unwrap_or_default();
    let Some(start) = line_start(&text, line) else {
        return Ok(None);
    };
    let len = text[start..]
        .find('\n')
        .map_or(text.len() - start, |e| e + 1);
    let (from, to) = (
        text[..start].chars().count(),
        text[..start + len].chars().count(),
    );
    let Some(take) = spans_of(b2, st, s, rel, from..to)?
        .first()
        .and_then(|b| usize::try_from(b.record).ok())
    else {
        return Ok(None);
    };
    Ok(st
        .take_hunks(b2, s, take)?
        .into_iter()
        .find(|h| h.path == rel && h.start_line <= line && line <= h.end_line)
        .map(|h| (n(take), h.index)))
}

/// A mark of KIND with no fields of its kind yet.
fn mark(kind: w::MarkKind, time_ms: u64) -> w::Mark {
    w::Mark {
        kind,
        time_ms,
        session: None,
        step: None,
        writer: None,
        seq: None,
        sha: None,
        summary: None,
        command: None,
        passed: None,
        failed: None,
        claim: false,
    }
}

/// The writes of agents that changed `rel`, from the stream that holds it.
fn agent_marks(
    b: &saman::Blocking,
    st: &mut Store,
    branch: &RepoBranch,
    rel: &Path,
) -> villa::Result<Vec<w::Mark>> {
    let s = stream_with_path(b, st, branch, rel)?;
    let takes = st.takes_of_doc(b, s, rel)?;
    Ok(takes
        .into_iter()
        // an undo of the user names the session too
        .filter(|t| t.cause.session.is_some() && t.cause.step.as_deref() != Some("undo"))
        .map(|t| {
            let writer = t.first.writer.0;
            w::Mark {
                session: t.cause.session,
                step: t.cause.step,
                writer: Some(writer.iter().map(|x| format!("{x:02x}")).collect()),
                seq: Some(t.first.seq),
                ..mark(w::MarkKind::Agent, t.time_ms)
            }
        })
        .collect())
}

/// The newest test reports whose data names the folder `root`.
async fn test_marks(f: &dyn Host, root: String, limit: usize) -> Vec<w::Mark> {
    let read = f
        .writer()
        .db
        .read(move |c| {
            let mut st = c.prepare(
                "select at, data from event where kind = 'test' and data is not null order by id desc",
            )?;
            let mut rows = st.query([])?;
            let mut out = Vec::new();
            while out.len() < limit
                && let Some(row) = rows.next()?
            {
                let at: f64 = row.get(0)?;
                let data: String = row.get(1)?;
                let Ok(data) = serde_json::from_str::<Value>(&data) else {
                    continue;
                };
                if data["root"].as_str() != Some(root.as_str()) {
                    continue;
                }
                out.push(w::Mark {
                    command: data["command"].as_str().map(str::to_owned),
                    passed: data["passed"].as_u64(),
                    failed: data["failed"].as_u64(),
                    claim: data["claim"].as_bool().unwrap_or(false),
                    ..mark(w::MarkKind::Tests, (at * 1000.0) as u64)
                });
            }
            Ok::<_, norn::store::CoordError>(out)
        })
        .await;
    read.unwrap_or_else(|e| {
        tracing::debug!("a file's marks have no tests: {e}");
        Vec::new()
    })
}

/// `history/marks`.
pub async fn marks(f: &dyn Host, c: &Caller, p: w::MarksParams) -> Result<w::Marks, Error> {
    user_only(c)?;
    let limit = p.limit.unwrap_or(w::MARKS_DEFAULT_LIMIT);
    if limit == 0 || limit > w::MARKS_MAX_LIMIT {
        let range = format!("from 1 to {}", w::MARKS_MAX_LIMIT);
        return Err(invalid("limit", range));
    }
    let rel = PathBuf::from(&p.path);
    if rel.is_absolute() || rel.components().any(|c| c.as_os_str() == "..") {
        return Err(invalid("path", "a path relative to the worktree"));
    }
    let (svc, root, branch) = at(f, &p.worktree).await?;
    let (br, of) = (branch.clone(), rel.clone());
    let mut marks = on(&svc, move |b, st| agent_marks(b, st, &br, &of)).await?;
    let folder = root.to_string_lossy().into_owned();
    let path = p.path.clone();
    let commits = blocked(
        crate::clock::blocking(move |b| {
            let co = checkout(b, &root);
            // a repository with no commit has no commit marks
            match co.head {
                Some(_) => crate::git_actions::blob::log_of(b, &co.git_dir, &co.root, &path, limit),
                None => Ok(Vec::new()),
            }
        })
        .await,
    )?;
    marks.extend(commits.into_iter().map(|(sha, at, summary)| w::Mark {
        sha: Some(sha),
        summary: Some(summary),
        ..mark(w::MarkKind::Commit, at.saturating_mul(1000))
    }));
    marks.extend(test_marks(f, folder, limit as usize).await);
    let since = p.since_ms.unwrap_or(0);
    marks.retain(|m| m.time_ms >= since);
    marks.sort_by_key(|m| m.time_ms);
    let older = marks.len().saturating_sub(limit as usize);
    marks.drain(..older);
    Ok(w::Marks { marks })
}
/// An entity's kind, title and body.
type EntityText = (String, Option<String>, Option<String>);

/// `history/provenance`.
pub async fn provenance(
    f: &dyn Host,
    c: &Caller,
    p: w::ProvenanceParams,
) -> Result<w::Provenance, Error> {
    user_only(c)?;
    let (svc, _, branch) = at(f, &p.worktree).await?;
    let (op, path, index, cause) = match (p.path, p.line, p.op, p.index) {
        (Some(path), Some(line), None, None) => {
            let line = usize::try_from(line)
                .ok()
                .filter(|l| *l > 0)
                .ok_or_else(|| invalid("line", "lines count from 1"))?;
            let (rel, br) = (PathBuf::from(&path), branch.clone());
            let found = on(&svc, move |b, st| {
                let Some((op, index)) = hunk_at(b, st, &br, &rel, line)? else {
                    return Ok(None);
                };
                let s = stream_with_take(b, st, &br, usize::try_from(op).unwrap_or(0))?;
                let cause = st
                    .takes(b, s)?
                    .into_iter()
                    .find(|t| n(t.index) == op)
                    .map(|t| t.cause)
                    .unwrap_or_default();
                Ok(Some((op, index, cause)))
            })
            .await?;
            let (op, index, cause) = found.ok_or_else(|| {
                invalid(
                    "line",
                    format!("no record of this history wrote line {line} of {path}"),
                )
            })?;
            (op, path, n(index), cause)
        }
        (None, None, Some(op), Some(index)) => {
            let br = branch.clone();
            let (hunk, cause) = on(&svc, move |b, st| {
                let s = stream_with_take(b, st, &br, usize::try_from(op).unwrap_or(0))?;
                let cause = st
                    .takes(b, s)?
                    .into_iter()
                    .find(|t| n(t.index) == op)
                    .map(|t| t.cause)
                    .unwrap_or_default();
                let hunk = hunks_of(b, st, &br, Some(op), None)?
                    .into_iter()
                    .find(|h| h.index == index);
                Ok((hunk, cause))
            })
            .await?;
            let hunk =
                hunk.ok_or_else(|| invalid("index", format!("record {op} has no hunk {index}")))?;
            (op, hunk.path, index, cause)
        }
        _ => {
            return Err(invalid(
                "path",
                "name a path and a line, or an op and an index",
            ));
        }
    };
    // the names and the reason, from the store: the session's name, the task's title, the conclusion's words
    let (sid, task, decision) = (
        cause.session.clone(),
        cause.task.clone(),
        cause.decision.clone(),
    );
    let named = f
        .writer()
        .db
        .read(move |c| {
            let row =
                |id: &str| -> std::result::Result<Option<EntityText>, norn::store::CoordError> {
                    match c.query_row(
                        "select kind, title, body from entity where id = ?1 and retired_tx is null",
                        [id],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    ) {
                        Ok(v) => Ok(Some(v)),
                        Err(urdr::SqliteError::QueryReturnedNoRows) => Ok(None),
                        Err(e) => Err(e.into()),
                    }
                };
            let agent = match &sid {
                Some(s) => row(&format!("session:{s}"))?.and_then(|(_, t, _)| t),
                None => None,
            };
            let title = match &task {
                Some(t) => {
                    let id = norn::write::tasks::entity_id(norn::write::tasks::task_key(t));
                    row(&id)?.and_then(|(_, t, _)| t)
                }
                None => None,
            };
            let reason = match &decision {
                Some(d) => row(d)?.map(|(kind, title, body)| {
                    starf::work::conclusions::from_entity(
                        d,
                        &kind,
                        title.as_deref(),
                        body.as_deref(),
                        &Value::Null,
                        0.0,
                    )
                    .text
                }),
                None => None,
            };
            Ok((agent, title, reason))
        })
        .await;
    let (agent, task_title, reason) = named.unwrap_or_else(|e| {
        tracing::debug!("a hunk's provenance has no names: {e}");
        (None, None, None)
    });
    Ok(w::Provenance {
        op,
        path,
        index,
        agent: agent.or_else(|| cause.session.clone()),
        session: cause.session,
        task: cause.task,
        task_title,
        decision: cause.decision,
        reason,
        step: cause.step,
    })
}

/// What a hunk's revert did.
enum Outcome {
    /// Applied by the hub, the file written: the `revert` record (a take of the stream).
    Applied(i64),
    /// Applied in the stream; an editor holds the file with unsaved text, shows the change and saves it: no file written.
    InBuffer(i64),
    Conflict(w::HunkConflict),
    /// Undone already, by these records.
    Undone(Vec<w::UndoneBy>),
}

/// Hunk INDEX of record OP in file REL: the address of one hunk to revert.
struct HunkAt<'a> {
    op: usize,
    rel: &'a Path,
    index: usize,
}

/// Revert hunk H: the inverse events as the user's, the file written from the stream.
fn revert_in(
    b: &saman::Blocking,
    st: &mut Store,
    top: &bru::Top,
    journals: &Path,
    branch: &RepoBranch,
    h: HunkAt<'_>,
) -> villa::Result<Outcome> {
    let HunkAt { op, rel, index } = h;
    let s = stream_with_take(b, st, branch, op)?;
    let h = st
        .take_hunks(b, s, op)?
        .into_iter()
        .find(|h| h.index == index && h.path == rel)
        .ok_or_else(|| {
            villa::Error::invalid(format!(
                "record {op} has no hunk {index} in {}",
                rel.display()
            ))
        })?;
    if !h.undone_by.is_empty() && !h.live {
        return Ok(Outcome::Undone(undone_by(b, st, s, &h.undone_by)?));
    }
    let user = super::revert::user_writer(st)?;
    let met = st
        .undo_preview(b, s, user, &h.events)?
        .iter()
        .any(|u| u.path == rel && u.overlap);
    // a claim that could not tell the session's changes from another's: the user decides
    let unsure = st
        .takes(b, s)?
        .iter()
        .any(|t| t.index == op && t.cause.unsure);
    if met || unsure {
        return Ok(Outcome::Conflict(w::HunkConflict {
            start_line: n(h.start_line),
            end_line: n(h.end_line),
            users: h.text,
            reverted: h.deleted,
        }));
    }
    let dir = eitri::fs::open(b, top.dir())?;
    let now = st.text(b, s, rel)?.unwrap_or_default();
    let disk = eitri::read_regular(b, dir.as_fd(), rel, 64 << 20).ok();
    // the disk is not the stream's text: an editor that has the file open holds unsaved text (it has a journal of the
    // document), which the undo changes in the stream and the editor shows; any other difference is a change the stream
    // has not taken yet
    let in_buffer = disk.as_deref() != Some(now.as_slice());
    if in_buffer {
        let typed_in =
            |doc: skra::DocId| eitri::fs::is_dir(b, journals.join(format!("{:016x}", doc.0)));
        let known = st.paths(b, s)?.get(rel).copied();
        let open = typed_in(skra::doc_id_of(&top.join(rel))) || known.is_some_and(typed_in);
        if !open {
            return Err(villa::Error::refused(format!(
                "stale: {} on disk differs from its history: save it, then try again",
                rel.display()
            )));
        }
    }
    let at = st.list_len(b, s)?;
    st.undo_group(b, s, user, &h.events, &Cause::default())?;
    if in_buffer {
        return Ok(Outcome::InBuffer(n(at)));
    }
    let after = st.text(b, s, rel)?.unwrap_or_default();
    let mode = eitri::open_beneath(b, dir.as_fd(), rel, eitri::Kind::File)
        .ok()
        .and_then(|o| rustix::fs::fstat(&o.fd).ok())
        .map_or(0o644, |m| perm_bits(m.st_mode));
    eitri::write_regular(b, dir.as_fd(), rel, &after, mode)
        .map_err(|e| villa::Error::io(format!("{}: {e}", rel.display())))?;
    if let Ok(text) = std::str::from_utf8(&after) {
        let by = super::edit::By(user, None);
        super::edit::take_disk(b, st, s, rel, Some(text), by, &Cause::default())?;
    }
    Ok(Outcome::Applied(n(at)))
}

/// The permission bits of a file mode (a `u16` on some systems, a `u32` on others).
fn perm_bits(mode: impl Into<u32>) -> u32 {
    mode.into() & 0o777
}

/// `history/revert/hunk`: one at a time per worktree, beside its reverts, redos and takes.
pub async fn revert_hunk(
    f: &dyn Host,
    c: &Caller,
    p: w::RevertHunkParams,
) -> Result<w::HunkReverted, Error> {
    user_only(c)?;
    let index = usize::try_from(p.hunk).map_err(|_| invalid("hunk", "a negative hunk"))?;
    let op = usize::try_from(p.op).map_err(|_| invalid("op", "a negative record"))?;
    if !las::restorable(Path::new(&p.path), &[]) {
        return Err(invalid(
            "path",
            format!("protected: the hub never writes {}", p.path),
        ));
    }
    let (svc, root, branch) = at(f, &p.worktree).await?;
    let Some(_held) = f.reverts().hold(&root) else {
        return Err(refused(
            "busy",
            "a revert, a redo or a take of this tree runs",
        ));
    };
    let (r2, rel, journals) = (root.clone(), PathBuf::from(&p.path), svc.journals());
    let out = on(&svc, move |b, st| {
        let top = bru::Top::of(b, &r2);
        revert_in(
            b,
            st,
            &top,
            &journals,
            &branch,
            HunkAt {
                op,
                rel: &rel,
                index,
            },
        )
    })
    .await?;
    let mut r = w::HunkReverted {
        state: w::HunkRevertState::Applied,
        op: None,
        buffer_id: None,
        version: None,
        edits: Vec::new(),
        conflict: None,
        undone_by: Vec::new(),
    };
    match out {
        Outcome::Applied(rev) => {
            r.op = Some(rev);
            f.broadcast(
                "history/applied",
                json!({"op": rev, "paths": [p.path], "worktree": root}),
            );
        }
        Outcome::InBuffer(rev) => {
            r.state = w::HunkRevertState::InBuffer;
            r.op = Some(rev);
        }
        Outcome::Conflict(conflict) => {
            r.state = w::HunkRevertState::Conflict;
            r.conflict = Some(conflict);
        }
        Outcome::Undone(by) => {
            r.state = w::HunkRevertState::Undone;
            r.undone_by = by
                .into_iter()
                .map(|u| w::UndoneBy {
                    op: u.op,
                    author: None,
                })
                .collect();
        }
    }
    Ok(r)
}

#[cfg(test)]
mod tests;

// ---- the git methods: the text the editor holds is the trunk's text of the file ----

use crate::git_actions::blames;

/// Git's blame of REL in ROOT for TEXT, with the lines that AGENTS wrote. One run for one text ([`blames`]); with no
/// text held, git reads the file, and nothing is kept.
async fn blamed(
    f: &dyn Host,
    root: PathBuf,
    rel: String,
    text: Option<String>,
    agents: Vec<w::AgentLines>,
) -> Result<w::GitBlamed, Error> {
    let at = root.clone();
    let head =
        blocked(crate::clock::blocking(move |b| Ok(crate::snapshot::head_of(b, &at))).await)?;
    let cell = text.as_ref().map(|text| {
        f.remotes().blames.of(blames::Key {
            root: root.clone(),
            rel: rel.clone(),
            head,
            text: text.clone(),
        })
    });
    let run = || async {
        blocked(
            crate::clock::blocking(move |b| {
                checkout(b, &root).git_blame(b, &rel, text.as_deref(), Vec::new())
            })
            .await,
        )
    };
    let mut whole = match cell {
        Some(cell) => cell.get_or_try_init(run).await?.clone(),
        None => run().await?,
    };
    whole.agents = agents;
    Ok(whole)
}

/// The checkout git answers about.
fn checkout(b: &saman::Blocking, root: &Path) -> Checkout {
    let head = crate::snapshot::head_of(b, root);
    Checkout::new(root, &root.join(".git"), head.as_deref())
}

/// The lines of `text` (`rel`'s document) that agents wrote, from the stream's authors.
fn agent_lines(
    b: &saman::Blocking,
    st: &mut Store,
    s: StreamId,
    rel: &Path,
    text: &str,
) -> villa::Result<Vec<w::AgentLines>> {
    let spans = spans_of(b, st, s, rel, 0..text.chars().count())?;
    // the char offset each line starts at
    let mut starts = vec![0usize];
    for (i, ch) in text.chars().enumerate() {
        if ch == '\n' {
            starts.push(i + 1);
        }
    }
    let line_of = |off: usize| starts.partition_point(|s| *s <= off);
    let mut out = Vec::new();
    for s in spans {
        let is_agent = s
            .author
            .as_ref()
            .and_then(|a| a.get("kind"))
            .and_then(|k| k.as_str())
            == Some("agent");
        if !is_agent || s.end <= s.start {
            continue;
        }
        out.push(w::AgentLines {
            from: n(line_of(usize::try_from(s.start).unwrap_or(0))),
            to: n(line_of(usize::try_from(s.end - 1).unwrap_or(0))),
            session: s.session,
            step: s.step,
        });
    }
    Ok(out)
}

/// The trunk's text of `rel` and the lines agents wrote in it.
async fn held(
    svc: &Service,
    branch: RepoBranch,
    rel: PathBuf,
) -> Result<Option<(String, Vec<w::AgentLines>)>, Error> {
    on(svc, move |b, st| {
        let s = st.trunk(&branch)?;
        let Some(text) = text_of(b, st, s, &rel)? else {
            return Ok(None);
        };
        let agents = agent_lines(b, st, s, &rel, &text)?;
        Ok(Some((text, agents)))
    })
    .await
}

fn blocked<T>(r: Result<villa::Result<T>, impl std::fmt::Display>) -> Result<T, Error> {
    r.map_err(|e| internal(e.to_string()))?.map_err(wire)
}

/// `git/blame`.
pub async fn git_blame(
    f: &dyn Host,
    c: &Caller,
    p: w::GitBlameParams,
) -> Result<w::GitBlamed, Error> {
    user_only(c)?;
    let scope = format!("git/blame|{}|{}", p.worktree_root, p.path);
    let page = Page::resolve(
        p.limit,
        p.cursor.as_ref(),
        w::GIT_BLAME_DEFAULT_LIMIT,
        w::GIT_BLAME_MAX_LIMIT,
        &scope,
    )?;
    let (svc, root, branch) = at(f, &p.worktree_root).await?;
    let held = held(&svc, branch, PathBuf::from(&p.path)).await?;
    let (text, agents) = match held {
        Some((t, a)) => (Some(t), a),
        None => (None, Vec::new()),
    };
    let whole = blamed(f, root, p.path.clone(), text, agents).await?;
    // a page of the blame's lines (the whole blame is cached by HEAD and text: [`blamed`])
    let total = whole.lines.len();
    let from = after_key::<usize>(&page)?.map_or(0, |last| last + 1);
    if from > total {
        return Err(cursor_gone());
    }
    let (mut page_of, next) = whole.window(from, page.limit);
    if let Some(end) = next {
        page_of.next = Some(cursor_after(&json!(end - 1), &scope));
        page_of.remaining = Some((total - end) as u64);
    }
    Ok(page_of)
}

/// `history/eol-fit`.
pub async fn eol_fit(f: &dyn Host, c: &Caller, p: w::EolFitParams) -> Result<w::EolFits, Error> {
    use skyggna::marks;
    user_only(c)?;
    let (svc, _, branch) = at(f, &p.worktree_root).await?;
    let none = w::EolFits {
        tracked: false,
        items: Vec::new(),
    };
    let Some((text, _)) = held(&svc, branch, PathBuf::from(&p.path)).await? else {
        return Ok(none);
    };
    let positions: Vec<i64> = p.items.iter().map(|i| i.pos).collect();
    let Some(columns) = marks::eol_columns(&text, &positions, p.tab_width) else {
        return Ok(none);
    };
    let width = p.width as usize;
    Ok(w::EolFits {
        tracked: true,
        items: p
            .items
            .iter()
            .zip(columns)
            .map(|(i, column)| w::EolFitted {
                key: i.key,
                text: marks::eol_fit(&i.text, column, width),
            })
            .collect(),
    })
}

/// `history/line-positions`.
pub async fn line_positions(
    f: &dyn Host,
    c: &Caller,
    p: w::LinePositionsParams,
) -> Result<w::LinePositions, Error> {
    user_only(c)?;
    let (svc, _, branch) = at(f, &p.worktree_root).await?;
    let none = w::LinePositions {
        tracked: false,
        positions: Vec::new(),
    };
    let Some((text, _)) = held(&svc, branch, PathBuf::from(&p.path)).await? else {
        return Ok(none);
    };
    let Some(lines) = skyggna::marks::Lines::of(&text) else {
        return Ok(none);
    };
    Ok(w::LinePositions {
        tracked: true,
        positions: p
            .lines
            .iter()
            .map(|l| w::LinePosition {
                line: *l,
                pos: lines.start(*l),
                end: lines.after(*l),
            })
            .collect(),
    })
}

/// `git/blame/line`.
pub async fn git_blame_line(
    f: &dyn Host,
    c: &Caller,
    p: w::GitBlameLineParams,
) -> Result<w::BlamedLine, Error> {
    use skyggna::marks;
    user_only(c)?;
    let none = w::BlamedLine {
        text: None,
        sha: None,
        time: None,
    };
    let (svc, root, branch) = at(f, &p.worktree_root).await?;
    let Some((text, agents)) = held(&svc, branch, PathBuf::from(&p.path)).await? else {
        return Ok(none);
    };
    if !marks::within_limit(text.len()) {
        return Ok(none);
    }
    let line = marks::line_number_at(&text, p.pos);
    // the empty line after the last line break has no blame
    if line > text.lines().count() {
        return Ok(none);
    }
    let blamed = blamed(f, root, p.path.clone(), Some(text.clone()), agents).await?;
    let Some(commit) = blamed
        .lines
        .get(line - 1)
        .and_then(|i| blamed.commits.get(*i as usize))
    else {
        return Ok(none);
    };
    let agent = blamed
        .agents
        .iter()
        .find(|a| (a.from..=a.to).contains(&n(line)));
    let width = usize::try_from(p.width).unwrap_or(0);
    Ok(w::BlamedLine {
        text: marks::blame_text(commit, agent, crate::clock::wall_secs(), width),
        sha: Some(commit.sha.clone()),
        time: commit.time,
    })
}

/// `git/stage-hunk`.
pub async fn stage_hunk(
    f: &dyn Host,
    c: &Caller,
    p: w::StageHunkParams,
) -> Result<w::Staged, Error> {
    user_only(c)?;
    let (svc, root, branch) = at(f, &p.worktree_root).await?;
    let Some((text, _)) = held(&svc, branch, PathBuf::from(&p.path)).await? else {
        return Ok(w::Staged { staged: false });
    };
    let staged = blocked(
        crate::clock::blocking(move |b| {
            let shown = (p.old_text.as_str(), p.new_text.as_str());
            checkout(b, &root).stage_hunk(b, &p.path, &text, p.new_start, shown)
        })
        .await,
    )?;
    Ok(w::Staged { staged })
}

/// `history/hunks/head`.
pub async fn hunks_head(
    f: &dyn Host,
    c: &Caller,
    p: w::HeadHunksParams,
) -> Result<w::HeadHunks, Error> {
    user_only(c)?;
    let (svc, root, branch) = at(f, &p.worktree_root).await?;
    let Some((now, _)) = held(&svc, branch, PathBuf::from(&p.path)).await? else {
        return Ok(w::HeadHunks {
            tracked: false,
            hunks: Vec::new(),
            marks: Vec::new(),
        });
    };
    let (git, file) = (root.join(".git"), p.path.clone());
    let old = blocked(
        crate::clock::blocking(move |b| {
            Ok(
                crate::git_actions::blob::text_at(b, &git, &root, "HEAD", &file)
                    .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
                    .unwrap_or_default(),
            )
        })
        .await,
    )?;
    let hunks = head_hunks(&old, &now);
    let marks = skyggna::marks::hunk_marks(&now, &hunks);
    Ok(w::HeadHunks {
        tracked: true,
        hunks,
        marks,
    })
}
