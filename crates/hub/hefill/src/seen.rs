//! The seen ledger: what the hub sent to each agent session (spec §5.1, plan Task 7).
//!
//! One store: the rows of [`CREATE`]'s tables in `runtime.db` (the file's schema chain makes them). `seen_state` holds the
//! [`SeenState`] of a key, `seen` the ranges sent to it (one row per path and range), `seen_blob` the text of each range
//! by its hash, so that a changed range is answered with a diff. One state type, one writer, [`transition`]: nothing else
//! writes these tables. Nothing here expires by a timer: an entry is old by the number of calls since it was sent.
//!
//! A restart keeps the rows (the agent's session goes on). A power loss may lose the last rows; a lost row only means that
//! the full text is sent again.

use serde::{Deserialize, Serialize};

use crate::handle::Handle;
use crate::ledger::Sent;

/// The tables of the ledger: its state, its entries and the text of each entry by hash.
pub const CREATE: &str = "create table seen_state(key text primary key, state text not null);\n\
create table seen(key text not null, path text not null, symbol text, line_start integer not null, line_end integer not null, hash text not null, call integer not null, primary key(key, path, line_start, line_end)) without rowid;\n\
create table seen_blob(hash text primary key, text text not null);";

/// Why a ledger was emptied.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResetWhy {
    /// `/clear`: a new hook session of the same agent process.
    Clear,
    /// The agent's context was compacted.
    Compact,
    /// The gateway cleared old tool results from the context of a hub-run agent.
    ToolResultsCleared,
    /// A `fresh=true` read proved that the client lost what it was sent.
    LostByClient,
    /// The agent session ended. No event changes a ledger after it.
    SessionGone,
}

/// A ledger's state. CALLS is the number of the last call that sent something to the key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum SeenState {
    /// Entries may be held.
    Open { calls: u64 },
    /// The ledger was emptied for a reason; the next send opens it again (but never after `SessionGone`).
    Reset { why: ResetWhy, calls: u64 },
}

/// A range and its text, as the session got it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Put {
    pub handle: Handle,
    pub text: String,
}

/// What happens to a ledger.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SeenEvent {
    /// A call sent ENTRIES to the session. Entries sent KEEP or more calls ago go (the bound of
    /// `workbench.seen-max-calls`).
    Sent { entries: Vec<Put>, keep: u64 },
    /// The session's own edit made ENTRIES: they count as seen at the last call.
    Wrote { entries: Vec<Put>, keep: u64 },
    /// The ledger is emptied (a clear, a compaction, a clearing of tool results, the end of the session).
    Reset(ResetWhy),
    /// A fresh read proved that the client lost what it was sent up to CALL: those entries go.
    Lost { call: u64 },
    /// The hub started again: the rows stay.
    Restart,
}

/// The state after EV: the pure table. STATE is none for a key with no row. After `SessionGone` no event changes it.
/// A `Lost` that leaves no entry is `Reset { LostByClient }`: that is [`transition`]'s to say, since it sees the rows.
pub fn step(state: Option<&SeenState>, ev: &SeenEvent) -> SeenState {
    let calls = match state {
        Some(SeenState::Open { calls } | SeenState::Reset { calls, .. }) => *calls,
        None => 0,
    };
    let same = || state.copied().unwrap_or(SeenState::Open { calls: 0 });
    if let Some(
        ended @ SeenState::Reset {
            why: ResetWhy::SessionGone,
            ..
        },
    ) = state
    {
        return *ended;
    }
    match ev {
        SeenEvent::Sent { .. } => SeenState::Open { calls: calls + 1 },
        // an edit before any call has no call to count at
        SeenEvent::Wrote { .. } if calls == 0 => same(),
        SeenEvent::Wrote { .. } | SeenEvent::Lost { .. } => SeenState::Open { calls },
        SeenEvent::Reset(why) => SeenState::Reset { why: *why, calls },
        SeenEvent::Restart => same(),
    }
}

/// N as the store holds it (SQLite integers are signed; a call number never gets near the end of them).
fn stored(n: u64) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// A state text that does not read back is the store's fault, never a default.
fn unreadable(e: serde_json::Error) -> urdr::Error {
    urdr::Error::Io(std::io::Error::other(e))
}

/// KEY's state, none when it has no row.
pub fn state_of(c: &urdr::Connection, key: &str) -> urdr::Result<Option<SeenState>> {
    let mut q = c.prepare("select state from seen_state where key = ?1")?;
    let mut read = q.query_map([key], |r| r.get::<_, String>(0))?;
    match read.next() {
        Some(text) => Ok(Some(serde_json::from_str(&text?).map_err(unreadable)?)),
        None => Ok(None),
    }
}

/// The entries sent to KEY, with the text the store still has for each, newest call first.
pub fn ledger_of(c: &urdr::Connection, key: &str) -> urdr::Result<Vec<Sent>> {
    let mut q = c.prepare(
        "select s.path, s.symbol, s.line_start, s.line_end, s.hash, s.call, b.text \
         from seen s left join seen_blob b on b.hash = s.hash \
         where s.key = ?1 order by s.call desc, s.path, s.line_start, s.line_end",
    )?;
    let read = q.query_map([key], |r| {
        Ok(Sent {
            handle: Handle {
                path: r.get(0)?,
                symbol: r.get(1)?,
                start: r.get(2)?,
                end: r.get(3)?,
                hash: r.get(4)?,
            },
            call: u64::try_from(r.get::<_, i64>(5)?).unwrap_or(0),
            text: r.get(6)?,
        })
    })?;
    read.collect::<Result<Vec<_>, _>>().map_err(Into::into)
}

/// Puts ENTRIES into KEY's rows at CALL (a range sent again replaces its row), and drops the rows sent more than KEEP
/// calls before CALL.
fn add(c: &urdr::Connection, key: &str, entries: &[Put], call: u64, keep: u64) -> urdr::Result<()> {
    for e in entries {
        let h = &e.handle;
        c.execute(
            "insert into seen(key, path, symbol, line_start, line_end, hash, call) values (?1, ?2, ?3, ?4, ?5, ?6, ?7) \
             on conflict(key, path, line_start, line_end) do update set \
             symbol = excluded.symbol, hash = excluded.hash, call = excluded.call",
            (key, &h.path, &h.symbol, h.start, h.end, &h.hash, stored(call)),
        )?;
        c.execute(
            "insert or ignore into seen_blob(hash, text) values (?1, ?2)",
            (&h.hash, &e.text),
        )?;
    }
    c.execute(
        "delete from seen where key = ?1 and call + ?2 < ?3",
        (key, stored(keep), stored(call)),
    )?;
    Ok(())
}
/// Of LINES (lines about a file that go with an answer, such as a memory's), those that KEY was not sent; they are
/// recorded as sent now. So a line goes out once, and again after the ledger is emptied (a clear, a compaction) or after
/// KEEP calls.
pub fn unshown(
    c: &urdr::Connection,
    key: &str,
    lines: Vec<String>,
    keep: u64,
) -> urdr::Result<Vec<String>> {
    let held: std::collections::BTreeSet<String> = ledger_of(c, key)?
        .into_iter()
        .map(|s| s.handle.path)
        .collect();
    let (mut new, mut entries) = (Vec::new(), Vec::new());
    for line in lines {
        let hash = crate::handle::hash_of(&line);
        // no file has this path, so no read is judged by the row
        let path = format!("line:{hash}");
        if !held.contains(&path) {
            entries.push(Put {
                handle: Handle {
                    path,
                    symbol: None,
                    start: 1,
                    end: 1,
                    hash,
                },
                text: line.clone(),
            });
            new.push(line);
        }
    }
    if !entries.is_empty() {
        transition(c, key, SeenEvent::Sent { entries, keep })?;
    }
    Ok(new)
}

/// EV happens to KEY's ledger, in the caller's transaction: the state after it, written with the rows it changes. The
/// one writer of the tables.
pub fn transition(c: &urdr::Connection, key: &str, ev: SeenEvent) -> urdr::Result<SeenState> {
    let was = state_of(c, key)?;
    let mut now = step(was.as_ref(), &ev);
    if was == Some(now)
        && matches!(
            now,
            SeenState::Reset {
                why: ResetWhy::SessionGone,
                ..
            }
        )
    {
        return Ok(now);
    }
    let calls = match now {
        SeenState::Open { calls } | SeenState::Reset { calls, .. } => calls,
    };
    match &ev {
        SeenEvent::Sent { entries, keep } => add(c, key, entries, calls, *keep)?,
        SeenEvent::Wrote { entries, keep }
            if calls > 0 && matches!(now, SeenState::Open { .. }) =>
        {
            add(c, key, entries, calls, *keep)?;
        }
        SeenEvent::Wrote { .. } | SeenEvent::Restart => {}
        SeenEvent::Reset(_) => {
            c.execute("delete from seen where key = ?1", [key])?;
        }
        SeenEvent::Lost { call } => {
            c.execute(
                "delete from seen where key = ?1 and call <= ?2",
                (key, stored(*call)),
            )?;
            let left: i64 =
                c.query_row("select count(*) from seen where key = ?1", [key], |r| {
                    r.get(0)
                })?;
            if left == 0 {
                now = SeenState::Reset {
                    why: ResetWhy::LostByClient,
                    calls,
                };
            }
        }
    }
    // the text of a range goes with the last row that holds it
    c.execute(
        "delete from seen_blob where hash not in (select hash from seen)",
        [],
    )?;
    if was.as_ref() != Some(&now) && !(was.is_none() && ev == SeenEvent::Restart) {
        let text = serde_json::to_string(&now).map_err(unreadable)?;
        c.execute(
            "insert into seen_state(key, state) values (?1, ?2) \
             on conflict(key) do update set state = excluded.state",
            (key, text),
        )?;
    }
    Ok(now)
}

#[cfg(test)]
mod tests;
