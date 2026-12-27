//! The streams' side of "revert to here" (`history::revert` is the shell over `revert_core`; this is what it asks of the
//! store): the keep-mine text of the session's takes, the revert's row (`reverts` of `streams.db`, one owner, one writer:
//! `Store::revert_event`), the revert's own takes, and the runners' patches held on the row.
//!
//! - The **scope** of a revert to step N of session S: the live hunks of the takes whose cause names S and a step after N.
//! - **Keep mine** is `Store::undo_preview` over the scope as the user's writer: the agent's events taken back, the user's
//!   typing kept, whatever checkpoint holds it.
//! - A revert's takes carry the cause `{session: S, turn: "revert:<row id>"}` (an undo take's step is "undo", so the key
//!   is the turn); the first is the revert's record (`op`).
//! - Every part is idempotent, so a restart that finds the row `Running` runs the step again and writes the same.

use spor::RepoBranch;
use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;

use skra::{EventId, StreamId, WriterId};
use spor::{Cause, RevertEvent, RevertState, Store, WriterKind, WriterSpec};

use super::Service;
use super::edit::{By, take_at};

/// The user's writer in the hub: what the hub writes for the user (a revert, a hunk's revert).
pub(crate) fn user_writer(st: &mut Store) -> villa::Result<WriterId> {
    st.writer(WriterSpec {
        kind: WriterKind::Person,
        name: "user".into(),
        machine: "hub".into(),
    })
}

/// A file as keep mine leaves it: its text now, after the revert, and whether the user's later edit meets the agent's.
pub(crate) struct Kept {
    pub now: String,
    pub after: String,
    pub overlap: bool,
    /// The file has changes of a claim that could not tell the session's from another's.
    pub unsure: bool,
}

/// The live events of the takes of session `sid` after its step `after`, for each stream that has some. A stream of an
/// earlier version's trunk, whose repository is not known, is left out, so that no write to a disk comes from it; a revert
/// that wrote there already (a take with the turn `began`) ends there.
fn scope_of(
    b: &saman::Blocking,
    st: &mut Store,
    sid: &str,
    after: i64,
    began: Option<&str>,
) -> villa::Result<Vec<(StreamId, Vec<EventId>)>> {
    let mut out = Vec::new();
    for stream in st.streams()? {
        let old = st.of_an_old_trunk(stream.id)?;
        if old && began.is_none() {
            continue;
        }
        let takes = st.takes(b, stream.id)?;
        if old && !takes.iter().any(|t| t.cause.turn.as_deref() == began) {
            continue;
        }
        let mut evs = Vec::new();
        for t in takes {
            let step = t.cause.step.as_deref().and_then(|s| s.parse::<i64>().ok());
            if t.cause.session.as_deref() == Some(sid) && step.is_some_and(|n| n > after) {
                for h in st.take_hunks(b, stream.id, t.index)? {
                    if h.live {
                        evs.extend(h.events);
                    }
                }
            }
        }
        evs.sort();
        evs.dedup();
        if !evs.is_empty() {
            out.push((stream.id, evs));
        }
    }
    Ok(out)
}

/// The keep-mine text over the takes of `sid` after its step `after`, by path: empty without takes or when the store cannot
/// say. The typing that is in an editor's journal is taken first, so it counts.
pub(crate) fn kept(
    b: &saman::Blocking,
    svc: &Service,
    sid: &str,
    after: i64,
) -> HashMap<PathBuf, Kept> {
    let owned = sid.to_owned();
    let found = svc.call_sync(b, move |b, st| -> villa::Result<HashMap<PathBuf, Kept>> {
        let user = user_writer(st)?;
        let mut out = HashMap::new();
        for (s, evs) in scope_of(b, st, &owned, after, None)? {
            let mut unsure = BTreeSet::new();
            for t in st.takes(b, s)? {
                if t.cause.unsure && t.cause.session.as_deref() == Some(owned.as_str()) {
                    let hunks = st.take_hunks(b, s, t.index)?;
                    unsure.extend(hunks.into_iter().map(|h| h.path));
                }
            }
            for f in st.undo_preview(b, s, user, &evs)? {
                let unsure = unsure.contains(&f.path);
                out.insert(
                    f.path,
                    Kept {
                        now: f.now,
                        after: f.after,
                        overlap: f.overlap,
                        unsure,
                    },
                );
            }
        }
        Ok(out)
    });
    match found {
        Ok(Ok(m)) => m,
        Ok(Err(e)) | Err(e) => {
            tracing::info!(sid, "the keep mine of the streams is not used: {e}");
            HashMap::new()
        }
    }
}

/// A revert planned for `sid`'s step `seq` in the trunk of `branch`: its card kept under a new id.
pub(crate) async fn plan(
    svc: &Service,
    branch: &RepoBranch,
    sid: &str,
    seq: i64,
    card: &str,
) -> villa::Result<i64> {
    let (branch, sid, card) = (branch.clone(), sid.to_owned(), card.to_owned());
    svc.call(move |_b, st| -> villa::Result<i64> {
        let s = st.trunk(&branch)?;
        Ok(st.revert_plan(&sid, s, seq, &card)?.id)
    })
    .await?
}

/// The card of revert `id` while nothing has applied it (a card is applied once).
pub(crate) async fn planned(svc: &Service, id: i64) -> Option<String> {
    let row = svc
        .call(move |_b, st| st.revert_row(id))
        .await
        .ok()?
        .ok()??;
    matches!(row.state, RevertState::Planned).then_some(row.plan)
}

/// The cards of session `sid` that no revert used end, with REASON: a newer preview of the session replaces them, and so
/// does the session's end.  The ids of the cards that ended.
pub async fn end_cards(svc: &Service, sid: &str, reason: &'static str) -> Vec<i64> {
    let sid = sid.to_owned();
    match svc
        .call(move |_b, st| st.reverts_end_planned(&sid, reason))
        .await
    {
        Ok(Ok(ids)) => ids,
        Ok(Err(e)) | Err(e) => {
            tracing::warn!("the cards of a session are not ended: {e}");
            Vec::new()
        }
    }
}

/// [`end_cards`] for a blocking caller.
pub(crate) fn end_cards_sync(b2: &saman::Blocking, svc: &Service, sid: &str, reason: &'static str) {
    let sid = sid.to_owned();
    match svc.call_sync(b2, move |_b, st| st.reverts_end_planned(&sid, reason)) {
        Ok(Ok(_)) => {}
        Ok(Err(e)) | Err(e) => tracing::warn!("the cards of a session are not ended: {e}"),
    }
}

/// One event of revert `id`: the row's one transition.
pub async fn event(svc: &Service, id: i64, ev: RevertEvent) -> villa::Result<()> {
    svc.call(move |_b, st| st.revert_event(id, &ev).map(drop))
        .await?
}

/// The runners' patches revert `id` kept so far.
pub(crate) async fn held(svc: &Service, id: i64) -> Vec<String> {
    let row = svc.call(move |_b, st| st.revert_row(id)).await;
    match row {
        Ok(Ok(Some(r))) => r.held,
        _ => Vec::new(),
    }
}

/// A runner returned job `job`'s patch for session `sid`: kept on the row of its running revert, in the same transition
/// that notes it (so a restart loses none). Whether a revert of the session runs; then the patch is never applied.
pub(crate) fn hold_patch(b2: &saman::Blocking, svc: &Service, sid: &str, job: &str) -> bool {
    let (sid, job) = (sid.to_owned(), job.to_owned());
    let held = svc.call_sync(b2, move |_b, st| -> villa::Result<bool> {
        let Some(row) = st.revert_running_of(&sid)? else {
            return Ok(false);
        };
        st.revert_event(row.id, &RevertEvent::Hold { job })?;
        Ok(true)
    });
    matches!(held, Ok(Ok(true)))
}

/// The reverts that run now: their id and what the user chose (what a restart finishes).
pub async fn running(svc: &Service) -> Vec<(i64, String)> {
    match svc.call(|_b, st| st.reverts_running()).await {
        Ok(Ok(rows)) => rows.into_iter().map(|r| (r.id, r.plan)).collect(),
        _ => Vec::new(),
    }
}

/// The revert whose record (the list index of its first take) is `op`, for session `sid`: its row id and its saved choices
/// (the plan and the user's answers, as the row was begun).
pub(crate) async fn row_of_op(svc: &Service, sid: &str, op: i64) -> Option<(i64, String)> {
    let sid = sid.to_owned();
    let id = svc
        .call(move |b, st| -> villa::Result<Option<i64>> {
            for s in st.streams()? {
                for t in st.takes(b, s.id)? {
                    if i64::try_from(t.index).ok() == Some(op)
                        && t.cause.session.as_deref() == Some(sid.as_str())
                        && let Some(id) = t
                            .cause
                            .turn
                            .as_deref()
                            .and_then(|k| k.strip_prefix("revert:"))
                            .and_then(|k| k.parse::<i64>().ok())
                    {
                        return Ok(Some(id));
                    }
                }
            }
            Ok(None)
        })
        .await
        .ok()?
        .ok()??;
    let row = svc
        .call(move |_b, st| st.revert_row(id))
        .await
        .ok()?
        .ok()??;
    Some((id, row.plan))
}

/// The user's takes that put `finals` (a path and its text, none where the file is gone) in the trunk of `branch`, with the
/// cause `{session: sid, step: key}`: what a redo writes. The list index of the first take made, or of the list's end when
/// the streams already held every text.
pub(crate) async fn put(
    svc: &Service,
    branch: &RepoBranch,
    sid: &str,
    key: &str,
    finals: Vec<(PathBuf, Option<String>)>,
) -> villa::Result<i64> {
    let (branch, sid, key) = (branch.clone(), sid.to_owned(), key.to_owned());
    svc.call(move |b, st| -> villa::Result<i64> {
        let user = user_writer(st)?;
        let trunk = st.trunk(&branch)?;
        let cause = Cause {
            session: Some(sid),
            step: Some(key),
            ..Cause::default()
        };
        let first = st.list_len(b, trunk)?;
        for (rel, text) in &finals {
            // the writer of these files took them from the stream: it had seen the newest text
            let text = text.as_deref();
            take_at(b, st, trunk, rel, text, By(user, None), None, &cause)?;
        }
        i64::try_from(first).map_err(|_| villa::Error::internal("a stream list is longer than i64"))
    })
    .await?
}

/// The revert's takes for row `id`: events of the user's writer taking back the session's takes after `after`, then each
/// of `finals` (a path and the text the files hold now, none where the file is gone) put right where the stream differs.
/// Run again, it writes nothing it wrote before. The list index of the revert's first take: its record.
pub async fn record(
    svc: &Service,
    branch: &RepoBranch,
    id: i64,
    sid: &str,
    after: i64,
    finals: Vec<(PathBuf, Option<String>)>,
) -> villa::Result<i64> {
    let (branch, sid) = (branch.clone(), sid.to_owned());
    svc.call(move |b, st| -> villa::Result<i64> {
        let user = user_writer(st)?;
        let key = format!("revert:{id}");
        // the key is the cause's turn: the undo takes keep it (their step is "undo"), so every take of the revert has it
        let cause = Cause {
            session: Some(sid.clone()),
            turn: Some(key.clone()),
            step: Some(key.clone()),
            ..Cause::default()
        };
        let mut touched = BTreeSet::new();
        for (s, evs) in scope_of(b, st, &sid, after, Some(&key))? {
            let done = st
                .takes(b, s)?
                .iter()
                .any(|t| t.cause.turn.as_deref() == Some(key.as_str()));
            if !done {
                st.undo_group(b, s, user, &evs, &cause)?;
            }
            touched.insert(s);
        }
        if touched.is_empty() {
            touched.insert(st.trunk(&branch)?);
        }
        for s in &touched {
            for (rel, text) in &finals {
                let text = text.as_deref();
                take_at(b, st, *s, rel, text, By(user, None), None, &cause)?;
            }
        }
        let mut op = None;
        for s in &touched {
            for t in st.takes(b, *s)? {
                if t.cause.turn.as_deref() == Some(key.as_str()) {
                    op = Some(op.map_or(t.index, |o: usize| o.min(t.index)));
                }
            }
        }
        let op = match op {
            Some(o) => o,
            None => {
                let trunk = st.trunk(&branch)?;
                st.list_len(b, trunk)?
            }
        };
        i64::try_from(op).map_err(|_| villa::Error::internal("a stream list is longer than i64"))
    })
    .await?
}
