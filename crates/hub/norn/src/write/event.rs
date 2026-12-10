//! The event writer (Task 4): the one path every `event` row is written through.

use crate::store::{CoordDb, CoordError, WTx};
use runstav::text;
use urdr::graph::TxMeta;

/// The longest event summary, in characters (`drgnx-coord--summary-max`).
pub const SUMMARY_MAX: usize = 200;
/// The longest stored event data, in characters (`drgnx-coord--data-max`).
pub const DATA_MAX: usize = 4096;

/// What an event can be: `drgnx-coord-event-kinds`, in the Lisp order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventKind {
    Start,
    Stop,
    Claim,
    Release,
    Status,
    Decision,
    Edit,
    Test,
    Question,
    Answer,
    Review,
    Message,
    Card,
    Accept,
    Revert,
    Comment,
    Job,
    /// A tracker operation (`tracker::run`): written by the hub only, never through `events/add`.
    Task,
}

impl EventKind {
    pub const ALL: [EventKind; 18] = [
        EventKind::Start,
        EventKind::Stop,
        EventKind::Claim,
        EventKind::Release,
        EventKind::Status,
        EventKind::Decision,
        EventKind::Edit,
        EventKind::Test,
        EventKind::Question,
        EventKind::Answer,
        EventKind::Review,
        EventKind::Message,
        EventKind::Card,
        EventKind::Accept,
        EventKind::Revert,
        EventKind::Comment,
        EventKind::Job,
        EventKind::Task,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            EventKind::Start => "start",
            EventKind::Stop => "stop",
            EventKind::Claim => "claim",
            EventKind::Release => "release",
            EventKind::Status => "status",
            EventKind::Decision => "decision",
            EventKind::Edit => "edit",
            EventKind::Test => "test",
            EventKind::Question => "question",
            EventKind::Answer => "answer",
            EventKind::Review => "review",
            EventKind::Message => "message",
            EventKind::Card => "card",
            EventKind::Accept => "accept",
            EventKind::Revert => "revert",
            EventKind::Comment => "comment",
            EventKind::Job => "job",
            EventKind::Task => "task",
        }
    }

    pub fn parse(name: &str) -> Option<EventKind> {
        EventKind::ALL.into_iter().find(|k| k.as_str() == name)
    }
}

/// One event to record.
#[derive(Debug, Clone)]
pub struct Event {
    /// Seconds since the epoch, as `float-time` gives.
    pub at: f64,
    pub agent: Option<String>,
    pub job: Option<String>,
    pub task: Option<String>,
    pub kind: EventKind,
    pub summary: String,
    pub data: Option<serde_json::Value>,
    /// A turn's `start`/`stop` (`data` carries `turn: true`): sets the `turn` column.  Ignored for other kinds.
    pub turn: bool,
}

/// The data as stored: its JSON, or `{"truncated": true, "size": N}` over [`DATA_MAX`] characters.
pub(crate) fn data_text(data: &serde_json::Value) -> String {
    let text = data.to_string();
    let size = text.chars().count();
    if size > DATA_MAX {
        serde_json::json!({"truncated": true, "size": size}).to_string()
    } else {
        text
    }
}

/// The events older than BEFORE forgotten, except questions, answers and decisions: how many.
pub(crate) fn delete_before(tx: &WTx<'_>, before: f64) -> Result<usize, urdr::SqliteError> {
    tx.sql().execute(
        "delete from event where at < ?1 and kind not in ('question', 'answer', 'decision')",
        [before],
    )
}

/// The oldest COUNT events forgotten, questions, answers and decisions apart: how many.
pub(crate) fn delete_oldest(tx: &WTx<'_>, count: i64) -> Result<usize, urdr::SqliteError> {
    tx.sql().execute(
        "delete from event where id in (select id from event \
         where kind not in ('question', 'answer', 'decision') order by id limit ?1)",
        [count],
    )
}

/// The events older than BEFORE with an id up to FLOOR removed, questions, answers and decisions apart (retention): how
/// many, and the highest id removed.
pub(crate) fn prune_older(
    tx: &WTx<'_>,
    before: f64,
    floor: i64,
) -> Result<(usize, Option<i64>), CoordError> {
    let top: Option<i64> = tx.sql().query_row(
        "select max(id) from event where at < ?1 and id <= ?2 and kind not in ('question', 'answer', 'decision')",
        (before, floor),
        |r| r.get(0),
    )?;
    let gone = tx.sql().execute(
        "delete from event where at < ?1 and id <= ?2 and kind not in ('question', 'answer', 'decision')",
        (before, floor),
    )?;
    Ok((gone, top))
}

/// The oldest COUNT events with an id up to FLOOR removed, questions, answers and decisions apart (retention): how many,
/// and the highest id removed.
pub(crate) fn prune_oldest(
    tx: &WTx<'_>,
    count: i64,
    floor: i64,
) -> Result<(usize, Option<i64>), CoordError> {
    let top: Option<i64> = tx.sql().query_row(
        "select max(id) from (select id from event where id <= ?1 \
         and kind not in ('question', 'answer', 'decision') order by id limit ?2)",
        (floor, count),
        |r| r.get(0),
    )?;
    let gone = tx.sql().execute(
        "delete from event where id in (select id from event where id <= ?1 \
         and kind not in ('question', 'answer', 'decision') order by id limit ?2)",
        (floor, count),
    )?;
    Ok((gone, top))
}

/// Insert one event inside the caller's transaction: its id (`drgnx-coord--event`).  The row carries the tx that
/// wrote it.  Public so the parity test replays it.
pub fn event(tx: &mut WTx<'_>, e: Event) -> Result<i64, CoordError> {
    let turn = matches!(e.kind, EventKind::Start | EventKind::Stop) && e.turn;
    let by = tx.id();
    tx.sql().execute(
        "insert into event (at, agent, job, task, kind, summary, data, turn, tx) values (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        (
            e.at,
            e.agent,
            e.job,
            e.task,
            e.kind.as_str(),
            text::coord_line(&e.summary, SUMMARY_MAX),
            e.data.as_ref().map(data_text),
            turn.then_some(1),
            by,
        ),
    )?;
    Ok(tx.sql().last_insert_rowid())
}

/// Blank the events an excise reached: the text of those written in an excised tx, or about an excised task
/// (`event.task` is the entity's id, or a job task's id without its `task:` prefix).  The summary becomes the marker,
/// `data` (when there was any) `{"excised": TX}`.  How many.
pub(crate) fn blank_events(
    tx: &mut WTx<'_>,
    ex: &urdr::graph::excise::Excised,
    ids: &[String],
    mark: &str,
) -> Result<u64, CoordError> {
    let mut n = 0;
    for t in &ex.txs {
        n += tx.sql().execute(
            "update event set summary = ?1, data = case when data is null then null else ?2 end \
             where tx = ?3 and (summary <> ?1 or (data is not null and data <> ?2))",
            (&ex.marker, mark, t),
        )?;
    }
    for id in ids {
        let short = id.strip_prefix("task:").unwrap_or(id);
        n += tx.sql().execute(
            "update event set summary = ?1, data = case when data is null then null else ?2 end \
             where (task = ?3 or task = ?4) and (summary <> ?1 or (data is not null and data <> ?2))",
            (&ex.marker, mark, id, short),
        )?;
    }
    Ok(n as u64)
}

/// `drgnx-coord-event-add`: one event in a transaction of its own (by META's author).  A busy database is `Busy`
/// (after the timeout).
pub async fn event_add(db: &CoordDb, meta: TxMeta, e: Event) -> Result<i64, CoordError> {
    db.write(meta, move |tx| event(tx, e)).await
}

/// `drgnx-coord-event-add-best-effort`: `None`, not an error, when the database stays busy; for telemetry that must
/// never fail the work it describes.  Any other error still comes out.
pub async fn event_add_best_effort(
    db: &CoordDb,
    meta: TxMeta,
    e: Event,
) -> Result<Option<i64>, CoordError> {
    match event_add(db, meta, e).await {
        Ok(id) => Ok(Some(id)),
        Err(CoordError::Busy) => Ok(None),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::tests::{db7, tx_of};

    fn ev(kind: EventKind, summary: &str, data: Option<serde_json::Value>) -> Event {
        Event {
            at: 10.0,
            agent: Some("a".into()),
            job: None,
            task: None,
            kind,
            summary: summary.into(),
            data,
            turn: false,
        }
    }

    #[test]
    fn summary_is_one_line_of_200() {
        let mut c = db7();
        let mut tx = tx_of(&mut c);
        let long = format!("a\nb\u{202e}c{}", "x".repeat(300));
        let id = event(&mut tx, ev(EventKind::Edit, &long, None)).unwrap();
        let s: String = tx
            .sql()
            .query_row("select summary from event where id = ?1", [id], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(s.chars().count(), 200);
        assert!(s.starts_with("a b c"), "{s:?}");
        assert!(!s.ends_with('…'), "{s:?}");
    }

    #[test]
    fn data_over_4096_is_truncated() {
        let mut c = db7();
        let mut tx = tx_of(&mut c);
        let big = serde_json::json!({"text": "y".repeat(5000)});
        let size = big.to_string().chars().count();
        let id = event(&mut tx, ev(EventKind::Edit, "s", Some(big))).unwrap();
        let d: String = tx
            .sql()
            .query_row("select data from event where id = ?1", [id], |r| r.get(0))
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&d).unwrap();
        assert_eq!(v, serde_json::json!({"truncated": true, "size": size}));
        let id = event(
            &mut tx,
            ev(EventKind::Edit, "s", Some(serde_json::json!({"k": 1}))),
        )
        .unwrap();
        let d: String = tx
            .sql()
            .query_row("select data from event where id = ?1", [id], |r| r.get(0))
            .unwrap();
        assert_eq!(d, r#"{"k":1}"#);
    }

    #[test]
    fn turn_is_one_for_start_and_stop_only() {
        let mut c = db7();
        let mut tx = tx_of(&mut c);
        let mut e = ev(
            EventKind::Start,
            "s",
            Some(serde_json::json!({"turn": true})),
        );
        e.turn = true;
        let a = event(&mut tx, e.clone()).unwrap();
        e.kind = EventKind::Edit;
        let b = event(&mut tx, e).unwrap();
        let turn = |id: i64| -> Option<i64> {
            tx.sql()
                .query_row("select turn from event where id = ?1", [id], |r| r.get(0))
                .unwrap()
        };
        assert_eq!(turn(a), Some(1));
        assert_eq!(turn(b), None);
    }

    #[test]
    fn an_event_carries_the_tx_that_wrote_it() {
        let mut c = db7();
        let mut tx = tx_of(&mut c);
        let id = event(&mut tx, ev(EventKind::Edit, "s", None)).unwrap();
        let by: i64 = tx
            .sql()
            .query_row("select tx from event where id = ?1", [id], |r| r.get(0))
            .unwrap();
        assert_eq!(by, tx.id());
    }

    /// The kinds of the editor's records fixture (one row per kind, `("KIND" DATA…)`), which the editor's record
    /// schema round-trips: the same set as `EventKind`.
    #[test]
    fn kinds_are_the_records_fixtures() {
        saman::entry(|b| {
            // eitri refuses a link in any component of a path: the checkout's own are resolved first
            let path = eitri::fs::canonicalize(b, env!("CARGO_MANIFEST_DIR"))
                .unwrap()
                .join("../../../test/fixtures/records/events.eld");
            let src = eitri::read_string(b, &path, 1 << 20).unwrap();
            let mut fixture: Vec<&str> = src
                .lines()
                .filter(|l| !l.trim_start().starts_with(';'))
                .filter_map(|l| {
                    let row = l.trim_start_matches([' ', '(']);
                    let kind = row.strip_prefix('"')?;
                    kind.split('"').next()
                })
                .collect();
            fixture.sort_unstable();
            let mut rust: Vec<&str> = EventKind::ALL.iter().map(|k| k.as_str()).collect();
            rust.sort_unstable();
            assert_eq!(rust, fixture);
            assert_eq!(rust.len(), 18);
        })
        .unwrap();
    }
}
