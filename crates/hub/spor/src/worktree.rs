//! A stream's worktree as one state: a row of `stream_worktree`, written by the one `transition`. The rule is [`step`]: one
//! table of which event moves which state, and a refusal for the rest.

use std::collections::BTreeSet;
use std::path::PathBuf;

use serde_json::{Value, json};
use skra::{StreamId, WriterId};
use urdr::Connection;

use crate::db;
use crate::store::Store;
use crate::stream_state::{StreamEvent, parse_version, version_json};
use crate::types::{DropWhy, StreamState, WorktreeState, WtEvent};

impl WorktreeState {
    /// Whether the disk register may remove the worktree now: nothing is attached, every edit on the disk is in the log, and
    /// there is something to remove. A worktree of a stream that is merged or closed (`stream_open` false) goes at once.
    pub fn evictable(&self, stream_open: bool) -> bool {
        match self {
            WorktreeState::Materialised { writers, .. } => !stream_open || writers.is_empty(),
            WorktreeState::Absent
            | WorktreeState::Unlogged { .. }
            | WorktreeState::Dropped { .. } => false,
        }
    }

    /// The state's word, for a refusal's text.
    pub fn word(&self) -> &'static str {
        match self {
            WorktreeState::Absent => "absent",
            WorktreeState::Materialised { .. } => "materialised",
            WorktreeState::Unlogged { .. } => "unlogged",
            WorktreeState::Dropped { .. } => "dropped",
        }
    }
}

impl WtEvent {
    /// The event's word, for a refusal's text.
    pub fn word(&self) -> &'static str {
        match self {
            WtEvent::Materialised { .. } => "materialised",
            WtEvent::Attach(_) => "attach",
            WtEvent::Release(_) => "release",
            WtEvent::SawUnlogged { .. } => "saw-unlogged",
            WtEvent::Settled => "settled",
            WtEvent::Drop(_) => "drop",
            WtEvent::Restart => "restart",
        }
    }
}

/// The state `ev` moves `now` to; none when the state does not take the event.
pub(crate) fn step(now: &WorktreeState, ev: &WtEvent) -> Option<WorktreeState> {
    use WorktreeState::{Absent, Dropped, Materialised, Unlogged};
    match (now, ev) {
        (Absent | Dropped { .. }, WtEvent::Materialised { at }) => Some(Materialised {
            at: at.clone(),
            writers: BTreeSet::new(),
        }),
        (Materialised { at, writers }, WtEvent::Attach(w)) => {
            let mut writers = writers.clone();
            writers.insert(*w);
            Some(Materialised {
                at: at.clone(),
                writers,
            })
        }
        (Materialised { at, writers }, WtEvent::Release(w)) => {
            let mut writers = writers.clone();
            writers.remove(w);
            Some(Materialised {
                at: at.clone(),
                writers,
            })
        }
        (Materialised { .. }, WtEvent::SawUnlogged { paths, since }) => Some(Unlogged {
            paths: paths.clone(),
            since: since.clone(),
        }),
        (Unlogged { since, .. }, WtEvent::Settled) => Some(Materialised {
            at: since.clone(),
            writers: BTreeSet::new(),
        }),
        (Materialised { writers, .. }, WtEvent::Drop(DropWhy::Evicted)) if writers.is_empty() => {
            Some(Dropped {
                why: DropWhy::Evicted,
            })
        }
        (Materialised { .. }, WtEvent::Drop(DropWhy::StreamEnded)) => Some(Dropped {
            why: DropWhy::StreamEnded,
        }),
        (Materialised { at, .. }, WtEvent::Restart) => Some(Materialised {
            at: at.clone(),
            writers: BTreeSet::new(),
        }),
        (other, WtEvent::Restart) => Some(other.clone()),
        _ => None,
    }
}

fn hex(w: &WriterId) -> String {
    w.0.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Option<WriterId> {
    if s.len() != 32 || !s.is_ascii() {
        return None;
    }
    let mut out = [0u8; 16];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(WriterId(out))
}

/// The row's text for `w` (not for `Absent`, which has no row).
pub(crate) fn to_json(w: &WorktreeState) -> String {
    match w {
        WorktreeState::Absent => json!({ "s": "absent" }),
        WorktreeState::Materialised { at, writers } => json!({
            "s": "materialised",
            "at": version_json(at),
            "writers": writers.iter().map(hex).collect::<Vec<_>>(),
        }),
        WorktreeState::Unlogged { paths, since } => json!({
            "s": "unlogged",
            "paths": paths.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
            "since": version_json(since),
        }),
        WorktreeState::Dropped { why } => json!({ "s": "dropped", "why": why.word() }),
    }
    .to_string()
}

fn from_json(text: &str) -> villa::Result<WorktreeState> {
    let bad =
        || villa::Error::invalid("a worktree's state in streams.db is not one this reader knows");
    let v: Value = serde_json::from_str(text).map_err(|_| bad())?;
    match v.get("s").and_then(Value::as_str) {
        Some("absent") => Ok(WorktreeState::Absent),
        Some("materialised") => Ok(WorktreeState::Materialised {
            at: v.get("at").and_then(parse_version).ok_or_else(bad)?,
            writers: v
                .get("writers")
                .and_then(Value::as_array)
                .ok_or_else(bad)?
                .iter()
                .map(|w| w.as_str().and_then(unhex).ok_or_else(bad))
                .collect::<Result<_, _>>()?,
        }),
        Some("unlogged") => Ok(WorktreeState::Unlogged {
            paths: v
                .get("paths")
                .and_then(Value::as_array)
                .ok_or_else(bad)?
                .iter()
                .map(|p| p.as_str().map(PathBuf::from).ok_or_else(bad))
                .collect::<Result<_, _>>()?,
            since: v.get("since").and_then(parse_version).ok_or_else(bad)?,
        }),
        Some("dropped") => Ok(WorktreeState::Dropped {
            why: v
                .get("why")
                .and_then(Value::as_str)
                .and_then(DropWhy::of)
                .ok_or_else(bad)?,
        }),
        _ => Err(bad()),
    }
}

/// The state in the row of stream `s` (`Absent` when it has none).
pub(crate) fn read_state(c: &Connection, s: StreamId) -> villa::Result<WorktreeState> {
    let mut st = c
        .prepare("select state_json from stream_worktree where stream = ?1")
        .map_err(db)?;
    let mut rows = st.query([s.0 as i64]).map_err(db)?;
    match rows.next().map_err(db)? {
        Some(r) => from_json(&r.get::<_, String>(0).map_err(db)?),
        None => Ok(WorktreeState::Absent),
    }
}

impl Store {
    /// The state of stream `s`'s worktree.
    pub fn worktree_state(&self, s: StreamId) -> villa::Result<WorktreeState> {
        read_state(self.owned.conn(), s)
    }

    /// Applies `ev` to stream `s`'s worktree (one commit); the state after it. A change that the state does not allow is a
    /// conflict and changes nothing.
    pub fn worktree_event(&mut self, s: StreamId, ev: &WtEvent) -> villa::Result<WorktreeState> {
        self.run(s, &StreamEvent::Worktree(ev.clone()), &[s], BTreeSet::new())?;
        self.worktree_state(s)
    }

    /// Every stream whose worktree is not `Absent` or `Dropped`.
    pub fn worktrees(&self) -> villa::Result<Vec<(StreamId, WorktreeState)>> {
        let mut st = self
            .owned
            .conn()
            .prepare("select stream, state_json from stream_worktree order by stream")
            .map_err(db)?;
        let rows = st
            .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
            .map_err(db)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(db)?;
        let mut out = Vec::new();
        for (id, text) in rows {
            let state = from_json(&text)?;
            if !matches!(state, WorktreeState::Dropped { .. } | WorktreeState::Absent) {
                out.push((StreamId(id as u64), state));
            }
        }
        Ok(out)
    }

    /// Whether stream `s` is open (its worktree is then kept while a writer is attached).
    pub fn stream_is_open(&self, s: StreamId) -> villa::Result<bool> {
        Ok(matches!(self.stream(s)?.state, StreamState::Open { .. }))
    }
}
