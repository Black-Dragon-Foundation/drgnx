//! The merge queue (work tracking §5.3; `docs/develop/coordination.md`, "The merge queue"): the doors to a merge's
//! lifecycle ([`crate::lifecycle::merge`], its one writer). One `merge` entity per generation of a (repository, branch,
//! target) pair, `merge:<12 hex>-<generation>`, no project, `status` its state's word and `data {repo, branch, target,
//! generation, tasks, waits_for, position, state}`.  The manager still runs the merge; the queue records the order and
//! the readiness:
//! - `queued → gating → ready → landed | refused`;
//! - `ready` needs a green `run` (`data.verdict = "pass"`) on the merge's current head (`data.commit`);
//! - a new head sends a `gating` or `ready` merge back to `queued` (its gate ran on another tree);
//! - `landed` is the ref watcher's (`stjorn::refs`): the head is in the target. Landing or refusing ends the wait of
//!   every task waiting on the merge.

use serde_json::Value;
use urdr::Connection;
use urdr::graph::entity::Ent;
use urdr::graph::{Tx, WriteError};

use crate::lifecycle::merge::{self, Event, Pair, RefuseWhy, State};
use crate::lifecycle::{Corrupt, Reason};
use crate::scope::Caller;

/// One merge, as the queue lists it.
#[derive(Clone, Debug, PartialEq)]
pub struct Merge {
    pub id: String,
    /// The repository's common git dir.
    pub repo: String,
    pub branch: String,
    pub target: String,
    pub generation: u32,
    /// The head it is at, while open.
    pub head: Option<String>,
    /// The tasks the merge carries (their ids).
    pub tasks: Vec<String>,
    /// The run gating it, or the green run that made it ready.
    pub gate_run: Option<String>,
    pub position: u32,
    /// Other merges that land first (their ids).
    pub waits_for: Vec<String>,
    pub state: State,
}

/// What `queue add` takes.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct NewMerge {
    /// The repository's common git dir (the door resolves it from a folder of the repository).
    pub repo: String,
    pub branch: String,
    pub head: String,
    pub target: String,
    pub tasks: Vec<String>,
    pub waits_for: Vec<String>,
}

/// E as a merge; [`Corrupt`] when its state cannot be read.
pub fn of(e: &Ent) -> Result<Merge, Corrupt> {
    let d = &e.data;
    let state = merge::of(&e.id, e.status.as_deref().unwrap_or(""), d)?;
    let list = |k: &str| -> Vec<String> {
        d[k].as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect()
    };
    let s = |k: &str| d[k].as_str().unwrap_or("").to_owned();
    let gate_run = match &state {
        State::Gating { run, .. } | State::Ready { run, .. } => Some(run.clone()),
        _ => None,
    };
    Ok(Merge {
        id: e.id.clone(),
        repo: s("repo"),
        branch: s("branch"),
        target: s("target"),
        generation: d["generation"].as_u64().unwrap_or(0) as u32,
        head: state.head().map(str::to_owned),
        tasks: list("tasks"),
        gate_run,
        position: d["position"].as_u64().unwrap_or(0) as u32,
        waits_for: list("waits_for"),
        state,
    })
}

/// A merge added to the queue's end, a new generation of its pair (a merge of the pair already open is refused); one
/// into a target outside WATCHED (the integration branches) is refused at once. Its id.
pub fn add(
    tx: &mut Tx<'_>,
    caller: &Caller,
    m: NewMerge,
    watched: &[String],
) -> Result<String, WriteError> {
    let pair = Pair {
        repo: m.repo,
        branch: m.branch,
        target: m.target,
    };
    Ok(merge::queue_after(
        tx,
        &pair,
        &m.head,
        &m.tasks,
        &m.waits_for,
        watched,
        caller,
    )?)
}

/// The open merges ([`merge::State::open`] as its status words), latest changed first.
const OPEN: &str = "select id, updated_tx, n from entity
    where kind = 'merge' and retired_tx is null and status in ('queued', 'gating', 'ready')
    order by updated_tx desc, n desc";

/// At most ?3 closed merges after the key (?1, ?2), latest changed first.
const CLOSED: &str = "select id, updated_tx, n from entity
    where kind = 'merge' and retired_tx is null and status not in ('queued', 'gating', 'ready')
    and (updated_tx < ?1 or (updated_tx = ?1 and n < ?2))
    order by updated_tx desc, n desc limit ?3";

/// One page of the queue.
pub struct Page {
    pub merges: Vec<Merge>,
    /// Where the closed ones go on.
    pub next: Option<String>,
}

/// An id with what it sorts by.
fn key(r: &urdr::Row<'_>) -> Result<(String, i64, i64), urdr::SqliteError> {
    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
}

/// The merges of IDS, each with the cursor that stands for it. A row whose state cannot be read is left out and logged
/// by name.
fn read(
    conn: &Connection,
    ids: Vec<(String, i64, i64)>,
) -> Result<Vec<(String, Merge)>, urdr::SqliteError> {
    let mut all = Vec::with_capacity(ids.len());
    for (id, tx, n) in ids {
        if let Some(e) = urdr::graph::entity::by_id(conn, &id)? {
            match of(&e) {
                Ok(m) => all.push((format!("{tx}:{n}"), m)),
                Err(c) => tracing::warn!("{}", crate::lifecycle::Refused::Corrupt(c)),
            }
        }
    }
    Ok(all)
}

/// The open merges, in position order. The closed ones are not read.
pub fn open(conn: &Connection) -> Result<Vec<Merge>, urdr::SqliteError> {
    let mut st = conn.prepare(OPEN)?;
    let ids = st.query_map([], key)?.collect::<Result<_, _>>()?;
    let mut open: Vec<Merge> = read(conn, ids)?.into_iter().map(|(_, m)| m).collect();
    open.sort_by_key(|m| m.position);
    Ok(open)
}

/// The landed merges that a watcher of the refs still looks at, latest first: a target that moved back is told of
/// these, not of the whole history.
const LANDED: &str = "select id, updated_tx, n from entity
    where kind = 'merge' and retired_tx is null and status = 'landed'
    order by updated_tx desc, n desc limit 256";

/// The open merges in position order, then the latest landed ones.
pub fn watched(conn: &Connection) -> Result<Vec<Merge>, urdr::SqliteError> {
    let mut merges = open(conn)?;
    let mut st = conn.prepare(LANDED)?;
    let ids = st.query_map([], key)?.collect::<Result<_, _>>()?;
    merges.extend(read(conn, ids)?.into_iter().map(|(_, m)| m));
    Ok(merges)
}

/// A page of at most MAX merges of the queue: the open ones first in position order, then the landed and refused ones,
/// latest first; with AFTER, the closed ones after that cursor only. A cursor that is not one is the first page.
pub fn page(conn: &Connection, after: Option<&str>, max: usize) -> Result<Page, urdr::SqliteError> {
    let after = after.and_then(|c| {
        let (tx, n) = c.split_once(':')?;
        Some((tx.parse::<i64>().ok()?, n.parse::<i64>().ok()?))
    });
    // no cursor: before the first key there can be
    let (tx, n) = after.unwrap_or((i64::MAX, i64::MAX));
    let mut merges = match after {
        Some(_) => Vec::new(),
        None => open(conn)?,
    };
    merges.truncate(max);
    let room = max - merges.len();
    // one more than fits says that there is a next page
    let mut st = conn.prepare(CLOSED)?;
    let more_than_fits = i64::try_from(room + 1).unwrap_or(i64::MAX);
    let ids = st
        .query_map([tx, n, more_than_fits], key)?
        .collect::<Result<_, _>>()?;
    let mut closed = read(conn, ids)?;
    let more = closed.len() > room;
    closed.truncate(room);
    let next = match (more, closed.last()) {
        (true, Some((key, _))) => Some(key.clone()),
        _ => None,
    };
    merges.extend(closed.into_iter().map(|(_, m)| m));
    Ok(Page { merges, next })
}

/// The branch of merge ID moved to HEAD: a `gating` or `ready` merge goes back to `queued` (its gate ran on another
/// tree).  The same head changes nothing; a closed merge is left as it is.
pub fn set_head(tx: &mut Tx<'_>, id: &str, head: &str) -> Result<(), WriteError> {
    let state = merge::read(tx.sql(), id)?;
    if state.head().is_none_or(|h| h == head) {
        return Ok(());
    }
    let caller = crate::lifecycle::caller_of(tx);
    merge::transition(
        tx,
        id,
        Event::HeadMoved {
            head: head.to_owned(),
        },
        &caller,
    )?;
    Ok(())
}

/// Merge ID is gating: its gate RUN runs on the current head.
pub fn gating(tx: &mut Tx<'_>, id: &str, run: &str) -> Result<(), WriteError> {
    let caller = crate::lifecycle::caller_of(tx);
    merge::transition(tx, id, Event::Gate { run: run.into() }, &caller)?;
    Ok(())
}

/// Merge ID is ready, cleared by RUN: refused unless RUN is a green run on the merge's current head. A queued merge's
/// gate is RUN itself (it ran and was green before the queue heard of it).
pub fn ready(tx: &mut Tx<'_>, id: &str, run: &str) -> Result<(), WriteError> {
    let caller = crate::lifecycle::caller_of(tx);
    if matches!(merge::read(tx.sql(), id)?, State::Queued { .. }) {
        merge::transition(tx, id, Event::Gate { run: run.into() }, &caller)?;
    }
    merge::transition(tx, id, Event::Green { run: run.into() }, &caller)?;
    Ok(())
}

/// Merge ID moves to POSITION (1 is next; the others make room).
pub fn order(tx: &mut Tx<'_>, id: &str, position: u32) -> Result<(), WriteError> {
    if !merge::read(tx.sql(), id)?.open() {
        return Err(WriteError::Refused(format!("{id} is not in the queue")));
    }
    let mut ids = merge::open_ids(tx.sql())?;
    ids.retain(|i| i != id);
    let at = (position.max(1) as usize - 1).min(ids.len());
    ids.insert(at, id.to_owned());
    Ok(merge::renumber(tx, &ids)?)
}

/// Merge ID is refused for REASON (never empty): it leaves the queue, the others close up, and the tasks waiting on
/// it are told.
pub fn refuse(tx: &mut Tx<'_>, id: &str, reason: &str) -> Result<(), WriteError> {
    refuse_for(tx, id, RefuseWhy::Manual(Reason::new(reason)?))
}

/// Merge ID is refused for WHY (the ref watcher's: its branch is gone, its target is not watched).
pub fn refuse_for(tx: &mut Tx<'_>, id: &str, why: RefuseWhy) -> Result<(), WriteError> {
    let caller = crate::lifecycle::caller_of(tx);
    merge::transition(tx, id, Event::Refuse { why }, &caller)?;
    Ok(())
}

/// Merge ID landed in its target at SHA at AT (the ref watcher's): it leaves the queue, and the waits on it and on
/// the tasks it carries clear ([`crate::tracker::notices::wait_cleared`]).  A closed merge is left as it is.
pub fn land(tx: &mut Tx<'_>, id: &str, sha: &str, at: f64) -> Result<(), WriteError> {
    if !merge::read(tx.sql(), id)?.open() {
        return Ok(());
    }
    let caller = crate::lifecycle::caller_of(tx);
    merge::transition(
        tx,
        id,
        Event::Land {
            sha: sha.into(),
            at,
        },
        &caller,
    )?;
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests;
