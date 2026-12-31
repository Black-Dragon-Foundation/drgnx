//! Retention of `work.db`'s tables that grow (hub supervisor design, "S4"): one `run` in one transaction, by the bounds the
//! settings give (`retention.*`), answering what it removed. The hub runs it at its start and once a day. Each table's rows
//! are removed by its own writer ([`super::event`], [`super::steps`], [`super::spend`], [`super::messages`]); this module
//! holds the order and the rules between them.
//!
//! - `event`: older than `event_days`, and the oldest past `event_rows`; a question, an answer and a decision never; none
//!   that the `events` feed has not read yet (`unread_after`). The highest id removed is kept in `meta.event-floor`: a client
//!   whose cursor is below it is told to read again (`events/since` answers `resync`).
//! - `step_detail` older than `step_detail_days`, and `step` older than `step_days`: only of a session with no open step,
//!   and no step that another step names in `history_op` or `undone_by`.
//! - `spend` older than `spend_days` is rolled up in place: one row for each day, job, task, agent, provider and model,
//!   with `status` -1, the sums of the rows it stands for, and this transaction's `tx`. Every sum of the budgets is the same
//!   after it; only the count of requests falls.
//! - `message` older than `message_days` that is not `queued` or `sending`: written to the archive first
//!   ([`messages_due`], [`archive`]); only the ids the caller names as archived go.

use std::path::Path;

use crate::store::{CoordError, Tx, WTx};

const DAY: f64 = 86_400.0;

/// The bounds, in days and rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bounds {
    pub event_days: u64,
    pub event_rows: u64,
    pub step_detail_days: u64,
    pub step_days: u64,
    pub spend_days: u64,
    pub message_days: u64,
    pub answer_days: u64,
}

/// The fewest days an answer to a matrix card keeps its command: the counts of the rules of a project look back over
/// this long, so a setting can only make it longer.
const ANSWER_DAYS_LEAST: u64 = 30;

/// What a run removed, by table.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pruned {
    pub events: usize,
    pub step_details: usize,
    pub steps: usize,
    /// The spend rows that went into a roll-up row.
    pub spend_rolled: usize,
    pub messages: usize,
    /// The answers to matrix cards that lost their command.
    pub answers: usize,
}

/// A message to archive: its id, the month of `at` (`YYYY-MM`) and its row as one JSON line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Due {
    pub id: i64,
    pub month: String,
    pub line: String,
}

fn cut(now: f64, days: u64) -> f64 {
    now - DAY * days as f64
}

/// The messages `run` would remove at NOW by DAYS, oldest first, at most LIMIT: the caller archives them, then names the
/// archived ids to `run`.
pub fn messages_due(conn: &Tx, now: f64, days: u64, limit: usize) -> Result<Vec<Due>, CoordError> {
    let mut st = conn.prepare(
        "select id, strftime('%Y-%m', at, 'unixepoch'), json_object('id', id, 'job', job, 'sender', sender, \
         'recipient', recipient, 'text', text, 'state', state, 'reason', reason, 'at', at, 'delivered', delivered, \
         'read', read, 'acted', acted, 'answers', answers, 'entity', entity) \
         from message where at < ?1 and state not in ('queued', 'sending') order by id limit ?2",
    )?;
    let rows = st.query_map(
        (cut(now, days), i64::try_from(limit).unwrap_or(i64::MAX)),
        |r| {
            Ok(Due {
                id: r.get(0)?,
                month: r.get(1)?,
                line: r.get(2)?,
            })
        },
    )?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

/// The archive of the messages DUE under DIR: one file for each month, `messages-YYYY-MM.jsonl`, appended to.
pub fn archive(b: &saman::Blocking, dir: &Path, due: &[Due]) -> villa::Result<()> {
    use std::io::Write;
    eitri::fs::create_dir_all(b, dir)
        .map_err(|e| villa::Error::io("the archive folder was not made").with_source(e))?;
    let mut months: Vec<&str> = due.iter().map(|d| d.month.as_str()).collect();
    months.sort_unstable();
    months.dedup();
    for month in months {
        let mut file =
            eitri::open_append(b, &dir.join(format!("messages-{month}.jsonl")), Some(0o600))?;
        for d in due.iter().filter(|d| d.month == month) {
            writeln!(file, "{}", d.line)
                .map_err(|e| villa::Error::io("the archive was not written").with_source(e))?;
        }
        eitri::sync::file(b, &file)
            .map_err(|e| villa::Error::io("the archive was not made durable").with_source(e))?;
    }
    Ok(())
}

/// The events by age and by rows, and the floor `events/since` reads: how many went.
fn events(
    tx: &mut WTx<'_>,
    b: &Bounds,
    now: f64,
    unread_after: Option<i64>,
) -> Result<usize, CoordError> {
    let floor = unread_after.unwrap_or(i64::MAX);
    let (mut gone, mut highest) = super::event::prune_older(tx, cut(now, b.event_days), floor)?;
    let rows: i64 = tx
        .sql()
        .query_row("select count(*) from event", [], |r| r.get(0))?;
    let over = rows - i64::try_from(b.event_rows).unwrap_or(i64::MAX);
    if over > 0 {
        let (more, top) = super::event::prune_oldest(tx, over, floor)?;
        gone += more;
        highest = highest.max(top);
    }
    if let Some(top) = highest {
        let was = super::meta::get_text(tx.sql(), "event-floor")?
            .and_then(|s| s.trim().parse::<i64>().ok())
            .unwrap_or(0);
        super::meta::upsert(tx, "event-floor", &top.max(was).to_string())?;
    }
    Ok(gone)
}

/// The prune of `work.db` at NOW by B. UNREAD_AFTER: the id the events feed has read up to (events after it stay);
/// ARCHIVED: the ids of the messages already in the archive.
pub fn run(
    tx: &mut WTx<'_>,
    b: &Bounds,
    now: f64,
    unread_after: Option<i64>,
    archived: &[i64],
) -> Result<Pruned, CoordError> {
    let step_details = super::steps::prune_details(tx, cut(now, b.step_detail_days))?;
    let (more, steps) = super::steps::prune_steps(tx, cut(now, b.step_days))?;
    let mut messages = 0;
    for id in archived {
        messages += super::messages::delete_archived(tx, *id, cut(now, b.message_days))?;
    }
    Ok(Pruned {
        events: events(tx, b, now, unread_after)?,
        step_details: step_details + more,
        steps,
        spend_rolled: super::spend::roll_up(tx, cut(now, b.spend_days))?,
        messages,
        answers: crate::lifecycle::card::empty_answers_before(
            tx,
            cut(now, b.answer_days.max(ANSWER_DAYS_LEAST)),
        )?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::tests::{db7, tx_of};

    fn bounds() -> Bounds {
        Bounds {
            event_days: 30,
            event_rows: 100_000,
            step_detail_days: 90,
            step_days: 180,
            spend_days: 90,
            message_days: 180,
            answer_days: 30,
        }
    }

    const NOW: f64 = 400.0 * DAY;

    fn count(tx: &WTx<'_>, sql: &str) -> i64 {
        tx.sql().query_row(sql, [], |r| r.get(0)).unwrap()
    }

    fn event(tx: &WTx<'_>, at: f64, kind: &str) -> i64 {
        tx.sql()
            .execute(
                "insert into event (at, kind, summary) values (?1, ?2, 's')",
                (at, kind),
            )
            .unwrap();
        tx.sql().last_insert_rowid()
    }

    /// A matrix card of SESSION in STATE, settled at AT: its row's title and data.
    fn matrix(tx: &WTx<'_>, state: &str, at: f64, session: &str) -> i64 {
        let data = serde_json::json!({
            "session": session,
            "facts": {"command": "cargo test", "paths": ["/p/a.rs"]},
            "place": {"project": 1, "checkout": "/p", "folder": "/p/sub"},
        });
        tx.sql()
            .execute(
                "insert into card (kind, title, data, state, at, settled_at, choice) \
                 values ('matrix', 'command.run: cargo test', ?1, ?2, ?3, ?3, 'allow')",
                (data.to_string(), state, at),
            )
            .unwrap();
        tx.sql().last_insert_rowid()
    }

    fn row(tx: &WTx<'_>, id: i64) -> (Option<String>, String, String) {
        tx.sql()
            .query_row(
                "select title, data, choice from card where id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap()
    }

    #[test]
    fn a_row_is_emptied_after_30_days() {
        let mut c = db7();
        let mut tx = tx_of(&mut c);
        let old = matrix(&tx, "settled", NOW - 31.0 * DAY, "s1");
        let fresh = matrix(&tx, "settled", NOW - 29.0 * DAY, "s1");
        let open = matrix(&tx, "open", NOW - 90.0 * DAY, "s1");
        // a setting under 30 days does not make the time shorter
        let short = Bounds {
            answer_days: 1,
            ..bounds()
        };
        assert_eq!(run(&mut tx, &short, NOW, None, &[]).unwrap().answers, 1);
        let (title, data, choice) = row(&tx, old);
        assert_eq!((title, choice.as_str()), (None, "allow"));
        for gone in ["cargo test", "/p/a.rs", "/p/sub"] {
            assert!(!data.contains(gone), "{data}");
        }
        assert!(data.contains("\"checkout\""), "{data}");
        for kept in [fresh, open] {
            assert!(row(&tx, kept).1.contains("cargo test"));
        }
        // a second run has nothing to do
        assert_eq!(run(&mut tx, &short, NOW, None, &[]).unwrap().answers, 0);
    }

    #[test]
    fn a_deleted_conversation_empties_its_rows() {
        let mut c = db7();
        let mut tx = tx_of(&mut c);
        let its = matrix(&tx, "settled", NOW, "s1");
        let other = matrix(&tx, "settled", NOW, "s2");
        crate::write::cards::card_empty_session(&mut tx, "s1").unwrap();
        assert!(!row(&tx, its).1.contains("cargo test"));
        assert!(row(&tx, other).1.contains("cargo test"));
    }

    #[test]
    fn event_retention_keeps_rows_at_or_above_the_oldest_cursor() {
        let mut c = db7();
        let mut tx = tx_of(&mut c);
        let old = NOW - 40.0 * DAY;
        let read = event(&tx, old, "edit");
        let unread = event(&tx, old, "edit");
        let question = event(&tx, old, "question");
        let fresh = event(&tx, NOW - DAY, "edit");
        let pruned = run(&mut tx, &bounds(), NOW, Some(read), &[]).unwrap();
        assert_eq!(pruned.events, 1, "only the read, old, unprotected one");
        let ids: Vec<i64> = tx
            .sql()
            .prepare("select id from event order by id")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(ids, vec![unread, question, fresh]);
        let floor: String = tx
            .sql()
            .query_row(
                "select value from meta where key = 'event-floor'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(floor, read.to_string(), "the highest id removed");
    }

    #[test]
    fn spend_rolls_up_and_the_budget_sum_is_the_same() {
        let mut c = db7();
        let mut tx = tx_of(&mut c);
        let old = NOW - 100.0 * DAY;
        for at in [old, old + 60.0, old + 120.0, NOW - DAY] {
            tx.sql()
                .execute(
                    "insert into spend (at, job, task, agent, provider, model, input, output, cost, status) \
                     values (?1, 'j', 't', 'a', 'p', null, 10, 5, 0.25, 200)",
                    [at],
                )
                .unwrap();
        }
        let before = crate::read::spend::spend_sum(tx.sql(), Some("j"), None, None).unwrap();
        assert_eq!(before.requests, 4);
        let pruned = run(&mut tx, &bounds(), NOW, None, &[]).unwrap();
        assert_eq!(pruned.spend_rolled, 3);
        let after = crate::read::spend::spend_sum(tx.sql(), Some("j"), None, None).unwrap();
        assert_eq!((after.input, after.output), (before.input, before.output));
        assert!((after.cost - before.cost).abs() < 1e-9);
        assert_eq!(after.requests, 4, "the count of requests is the same too");
        assert_eq!(
            count(&tx, "select count(*) from spend"),
            1,
            "only the fresh row is left"
        );
        assert_eq!(
            count(&tx, "select count(*) from spend_day"),
            1,
            "one row for the day"
        );
        assert_eq!(count(&tx, "select requests from spend_day"), 3);
        let again = run(&mut tx, &bounds(), NOW, None, &[]).unwrap();
        assert_eq!(again.spend_rolled, 0, "a second run changes nothing");
    }

    #[test]
    fn a_later_roll_up_adds_to_the_day_row() {
        let mut c = db7();
        let mut tx = tx_of(&mut c);
        let old = NOW - 100.0 * DAY;
        let add = |tx: &WTx<'_>, at: f64| {
            tx.sql()
                .execute(
                    "insert into spend (at, job, task, agent, provider, model, input, output, cost, status) \
                     values (?1, 'j', 't', 'a', 'p', null, 10, 5, 0.25, 200)",
                    [at],
                )
                .unwrap();
        };
        add(&tx, old);
        add(&tx, old + 60.0);
        assert_eq!(
            run(&mut tx, &bounds(), NOW, None, &[])
                .unwrap()
                .spend_rolled,
            2
        );
        // a request of the same day that was written late
        add(&tx, old + 120.0);
        assert_eq!(
            run(&mut tx, &bounds(), NOW, None, &[])
                .unwrap()
                .spend_rolled,
            1
        );
        assert_eq!(
            count(&tx, "select count(*) from spend_day"),
            1,
            "the day's row is added to"
        );
        assert_eq!(count(&tx, "select requests from spend_day"), 3);
        let sum = crate::read::spend::spend_sum(tx.sql(), Some("j"), None, None).unwrap();
        assert_eq!((sum.input, sum.output, sum.requests), (30, 15, 3));
        assert!((sum.cost - 0.75).abs() < 1e-9);
    }

    #[test]
    fn message_is_archived_before_it_goes() {
        let mut c = db7();
        let mut tx = tx_of(&mut c);
        let old = NOW - 200.0 * DAY;
        for (text, state, at) in [
            ("done", "read", old),
            ("waits", "queued", old),
            ("sending", "sending", old),
            ("fresh", "read", NOW - DAY),
        ] {
            tx.sql()
                .execute(
                    "insert into message (sender, recipient, text, state, at) values ('a', 'b', ?1, ?2, ?3)",
                    (text, state, at),
                )
                .unwrap();
        }
        let due = messages_due(tx.sql(), NOW, 180, 1000).unwrap();
        assert_eq!(due.len(), 1, "the queued and the sending ones never");
        assert!(due[0].line.contains("\"text\":\"done\""));
        assert_eq!(due[0].month.len(), 7);
        // not archived: it stays
        assert_eq!(run(&mut tx, &bounds(), NOW, None, &[]).unwrap().messages, 0);
        assert_eq!(count(&tx, "select count(*) from message"), 4);
        // archived: it goes, the others stay
        let ids = [due[0].id];
        assert_eq!(
            run(&mut tx, &bounds(), NOW, None, &ids).unwrap().messages,
            1
        );
        assert_eq!(count(&tx, "select count(*) from message"), 3);
        assert_eq!(
            count(
                &tx,
                "select count(*) from message where state in ('queued', 'sending')"
            ),
            2
        );
    }

    #[test]
    fn archive_appends_one_file_for_each_month() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let due = |id, month: &str, line: &str| Due {
                id,
                month: month.into(),
                line: line.into(),
            };
            archive(
                b,
                dir.path(),
                &[
                    due(1, "2026-01", "{\"a\":1}"),
                    due(2, "2026-02", "{\"a\":2}"),
                ],
            )
            .unwrap();
            archive(b, dir.path(), &[due(3, "2026-01", "{\"a\":3}")]).unwrap();
            let read = |m: &str| {
                eitri::read_string(b, &dir.path().join(format!("messages-{m}.jsonl")), 1 << 20)
                    .unwrap_or_default()
            };
            assert_eq!(read("2026-01"), "{\"a\":1}\n{\"a\":3}\n");
            assert_eq!(read("2026-02"), "{\"a\":2}\n");
        })
        .unwrap();
    }

    #[test]
    fn step_retention_keeps_steps_a_history_op_names() {
        let mut c = db7();
        let mut tx = tx_of(&mut c);
        let old = NOW - 200.0 * DAY;
        let mid = NOW - 100.0 * DAY;
        let step = |tx: &WTx<'_>,
                    session: &str,
                    seq: i64,
                    start: f64,
                    end: Option<f64>,
                    op: Option<i64>| {
            tx.sql()
                .execute(
                    "insert into step (session, seq, class, start, end, history_op) values (?1, ?2, 'tool', ?3, ?4, ?5)",
                    (session, seq, start, end, op),
                )
                .unwrap();
            let id = tx.sql().last_insert_rowid();
            tx.sql()
                .execute(
                    "insert into step_detail (step, origin) values (?1, 'acp')",
                    [id],
                )
                .unwrap();
            id
        };
        let named = step(&tx, "s1", 1, old, Some(old), None);
        step(&tx, "s1", 2, old, Some(old), Some(named));
        step(&tx, "s1", 3, old, Some(old), None);
        let open = step(&tx, "s2", 1, old, None, None);
        let recent = step(&tx, "s3", 1, mid, Some(mid), None);
        let pruned = run(&mut tx, &bounds(), NOW, None, &[]).unwrap();
        // the details older than 90 days go for every ended session: s1's three and s3's one
        assert_eq!(pruned.step_details, 4);
        // the steps older than 180 days: the op itself and the plain one; not the one it names, not the open session's
        assert_eq!(pruned.steps, 2);
        let left: Vec<i64> = tx
            .sql()
            .prepare("select id from step order by id")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(left, vec![named, open, recent]);
    }

    /// With the foreign keys on (urdr turns them on at every open), retention deletes a step's detail before the step and keeps
    /// a step that another step names: no orphan is left, and no delete is refused (store batch 7a, the foreign_keys
    /// step).
    #[test]
    fn step_retention_with_the_keys_on_leaves_no_orphan() {
        let mut c = db7();
        let on: i64 = c
            .query_row("pragma foreign_keys", [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            on, 1,
            "urdr opens every connection with its foreign keys on"
        );
        let mut tx = tx_of(&mut c);
        let old = NOW - 200.0 * DAY;
        let step = |tx: &WTx<'_>, seq: i64, op: Option<i64>, undone: Option<i64>| {
            tx.sql()
                .execute(
                    "insert into step (session, seq, class, start, end, history_op, undone_by) \
                     values ('s1', ?1, 'tool', ?2, ?2, ?3, ?4)",
                    (seq, old, op, undone),
                )
                .unwrap();
            let id = tx.sql().last_insert_rowid();
            tx.sql()
                .execute(
                    "insert into step_detail (step, origin) values (?1, 'acp')",
                    [id],
                )
                .unwrap();
            id
        };
        let named = step(&tx, 1, None, None);
        let undone = step(&tx, 2, None, None);
        step(&tx, 3, Some(named), None);
        step(&tx, 4, None, Some(undone));
        step(&tx, 5, None, None);
        let pruned = run(&mut tx, &bounds(), NOW, None, &[]).unwrap();
        assert_eq!(pruned.step_details, 5);
        assert_eq!(pruned.steps, 3, "not the two that other steps name");
        let orphans: i64 = count(&tx, "select count(*) from pragma_foreign_key_check");
        assert_eq!(orphans, 0);
    }

    #[test]
    fn a_table_at_its_bound_loses_only_its_oldest_unprotected_rows() {
        let mut c = db7();
        let mut tx = tx_of(&mut c);
        let b = Bounds {
            event_rows: 3,
            ..bounds()
        };
        let q = event(&tx, NOW - 3.0 * DAY, "question");
        let ids: Vec<i64> = (0..5)
            .map(|i| event(&tx, NOW - 2.0 * DAY + f64::from(i), "edit"))
            .collect();
        let pruned = run(&mut tx, &b, NOW, None, &[]).unwrap();
        assert_eq!(pruned.events, 3, "6 rows, a bound of 3");
        let left: Vec<i64> = tx
            .sql()
            .prepare("select id from event order by id")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(left, vec![q, ids[3], ids[4]]);
    }
}
