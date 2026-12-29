//! `work.db`, read-only (storage design §9 step 0): the front's reads (`events/since`, the `events` broadcast, the
//! schema tick); its writes go through norn's writer ([`crate::coord`]), the one writer.  It reads on the read lane of the
//! file ([`urdr::Reopen`], the one the hub's other readers of work.db share), so SQLite never runs on an async worker.
//! The file may not exist yet (a fresh install): it is opened the first time it is there, and until then every read says
//! so; a file put in its place is read, not the unlinked old one (the lane's one re-open rule).

use runstav::methods::hub::{EventRow, EventsPage};
use saman::tree::{Kind, Spec};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use urdr::Reopen;

/// `events/since` without a `limit`.
pub const EVENTS_DEFAULT: u64 = 200;
/// The most `events/since` answers at once.
pub const EVENTS_MAX: u64 = 1000;

/// The read-only `work.db`; cheap to clone.
#[derive(Clone)]
pub struct WorkDb {
    /// The read lane of the file: the one owner of the reader threads and of the re-open of a replaced file.
    lane: Arc<Reopen>,
    /// The id the `events` feed has read up to (`-1`: it has not started): the retention keeps every event after it.
    fed: Arc<AtomicI64>,
}

impl WorkDb {
    /// The reader of the `work.db` at PATH (which need not exist), on a read lane of its own ([`WorkDb::on`] shares one).
    /// The lane ends at its tree's stop ([`WorkDb::register`]), or when the last `WorkDb` is dropped.
    pub fn spawn(path: PathBuf) -> villa::Result<WorkDb> {
        Ok(WorkDb::on(Arc::new(Reopen::new(
            path,
            norn::store::READ_LANE,
            urdr::disk::Disks::default(),
        ))))
    }

    /// The reader over LANE, the read lane of the file that the hub's other readers of work.db share.
    pub fn on(lane: Arc<Reopen>) -> WorkDb {
        WorkDb {
            lane,
            fed: Arc::new(AtomicI64::new(-1)),
        }
    }

    /// The lane is an owner of TREE: the stop ends its threads, and a read after the stop is refused.
    pub fn register(&self, tree: &saman::tree::Tree) {
        let lane = Arc::clone(&self.lane);
        tree.blocking(Spec::new("work-db", Kind::Thread), move |_b| lane.close());
    }

    /// The `events` feed has read up to event ID.
    pub fn set_fed(&self, id: u64) {
        self.fed
            .store(i64::try_from(id).unwrap_or(i64::MAX), Ordering::SeqCst);
    }

    /// The id the `events` feed has read up to, the oldest cursor that is live: none until the feed has started. The
    /// retention never removes an event after it.
    pub fn oldest_cursor(&self) -> Option<i64> {
        Some(self.fed.load(Ordering::SeqCst)).filter(|n| *n >= 0)
    }

    async fn run<R: Send + 'static>(
        &self,
        f: impl FnOnce(Option<&urdr::Connection>) -> villa::Result<R> + Send + 'static,
    ) -> villa::Result<R> {
        match self.lane.handle().await {
            Ok(handle) => handle
                .read(move |c| Ok(f(Some(c))))
                .await
                .map_err(|e| villa::Error::invalid(e.to_string()))?,
            // no file yet: every read says so
            Err(urdr::Error::Missing) => f(None),
            Err(urdr::Error::Closed) => Err(villa::Error::invalid("the work.db thread is gone")),
            Err(e) => {
                tracing::warn!("cannot open work.db read-only: {e}");
                f(None)
            }
        }
    }

    /// F over the read-only work.db (none: no file yet), on its thread: for readers outside this crate (Hrafn's history
    /// hits name their task from the graph's `commit` records).
    pub async fn read<R: Send + 'static>(
        &self,
        f: impl FnOnce(Option<&urdr::Connection>) -> villa::Result<R> + Send + 'static,
    ) -> villa::Result<R> {
        self.run(f).await
    }

    /// `meta.schema` of work.db; 0 when there is no file (or no `meta` yet).
    pub async fn schema(&self) -> villa::Result<u32> {
        self.run(|c| match c {
            None => Ok(0),
            Some(c) => urdr::meta(c, "schema")
                .map(|v| v.and_then(|s| s.trim().parse().ok()).unwrap_or(0))
                .map_err(|e| villa::Error::invalid(e.to_string())),
        })
        .await
    }

    /// `meta.KEY` of work.db; none without a file or the key.
    pub async fn meta(&self, key: &'static str) -> villa::Result<Option<String>> {
        self.run(move |c| match c {
            None => Ok(None),
            Some(c) => urdr::meta(c, key).map_err(|e| villa::Error::invalid(e.to_string())),
        })
        .await
    }

    /// The records that no fact places in a project, counted by kind now (JSON): none while there are none.
    pub async fn unplaced(&self) -> villa::Result<Option<String>> {
        self.run(|c| match c {
            None => Ok(None),
            Some(c) => {
                let found = norn::backfill::unplaced(c)
                    .map_err(|e| villa::Error::invalid(e.to_string()))?;
                Ok((!found.is_empty()).then(|| serde_json::json!(found).to_string()))
            }
        })
        .await
    }

    /// The newest event's id: where the front's `events` broadcast starts (0 without a file, a table or a row).
    pub async fn last_event_id(&self) -> villa::Result<u64> {
        self.run(|c| match c {
            None => Ok(0),
            Some(c) => match c.query_row("select coalesce(max(id), 0) from event", [], |r| {
                r.get::<_, i64>(0)
            }) {
                Ok(n) => Ok(n.max(0) as u64),
                Err(e) if e.to_string().contains("no such table") => Ok(0),
                Err(e) => Err(villa::Error::invalid(e.to_string())),
            },
        })
        .await
    }

    /// The events after `since` (0), oldest first, at most `limit` (200; at most 1000; 0 is the default): what
    /// `events/since` answers.  No work.db, or no event table yet, is no events.  `last` is the last id answered, or
    /// `since` when there is none (the Lisp hub's rule: a client's cursor never moves back).
    pub async fn events_since(
        &self,
        since: Option<u64>,
        limit: Option<u64>,
    ) -> villa::Result<EventsPage> {
        let since = since.unwrap_or(0);
        let limit = match limit {
            Some(n) if n > 0 => n.min(EVENTS_MAX),
            _ => EVENTS_DEFAULT,
        };
        // one row more than the page says whether the log goes on
        let (rows, floor) = self
            .run(move |c| match c {
                None => Ok((vec![], 0)),
                Some(c) => {
                    let rows = event_rows(c, since, limit + 1)
                        .map_err(|e| villa::Error::invalid(e.to_string()))?;
                    Ok((rows, event_floor(c)))
                }
            })
            .await?;
        // a page ends at `limit` rows or at its byte budget (`data` is any JSON object), and keeps at least one row
        let runstav::page::Filled {
            items: events,
            more,
        } = runstav::page::fill_json(rows, usize::try_from(limit).unwrap_or(usize::MAX));
        Ok(EventsPage {
            since,
            last: events.last().map_or(since, |e| e.id),
            events,
            more,
            // the retention removed events after this cursor: it reads the log again
            resync: (since > 0 && since < floor).then_some(true),
        })
    }
}

/// The highest event id the retention removed (`meta.event-floor`); 0 when none, or when there is no `meta` table.
fn event_floor(c: &urdr::Connection) -> u64 {
    c.query_row(
        "select value from meta where key = 'event-floor'",
        [],
        |r| r.get::<_, String>(0),
    )
    .ok()
    .and_then(|s| s.trim().parse().ok())
    .unwrap_or(0)
}

/// The rows of `event` after SINCE.  Each column is cast in SQL, so a value stored with another type (an `at` that
/// is text, an agent that is a number) is read as the column's type instead of failing the page; `data` is the JSON
/// object the column holds, absent when it is none or does not parse as one.
fn event_rows(c: &urdr::Connection, since: u64, limit: u64) -> urdr::Result<Vec<EventRow>> {
    let mut st = match c.prepare(
        "select id, cast(at as real), cast(agent as text), cast(job as text), cast(task as text), \
         cast(kind as text), cast(summary as text), cast(data as text) \
         from event where id > ?1 order by id limit ?2",
    ) {
        Ok(st) => st,
        Err(e) if e.to_string().contains("no such table") => return Ok(vec![]),
        Err(e) => return Err(e.into()),
    };
    let since = i64::try_from(since).unwrap_or(i64::MAX);
    let limit = i64::try_from(limit).unwrap_or(i64::MAX);
    let rows = st.query_map([since, limit], |r| {
        let data: Option<String> = r.get(7)?;
        Ok(EventRow {
            id: r.get::<_, i64>(0)?.max(0) as u64,
            at: r.get(1)?,
            agent: r.get(2)?,
            job: r.get(3)?,
            task: r.get(4)?,
            kind: r.get(5)?,
            summary: r.get(6)?,
            data: data
                .and_then(|d| serde_json::from_str::<Value>(&d).ok())
                .and_then(|v| match v {
                    Value::Object(o) => Some(o),
                    _ => None,
                }),
        })
    })?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn db(dir: &std::path::Path, sql: &str) -> PathBuf {
        let path = dir.join("work.db");
        urdr::open_fixture(&path)
            .unwrap()
            .execute_batch(sql)
            .unwrap();
        path
    }

    #[test]
    fn no_file_is_schema_0_and_no_events_then_the_file_is_read_once_it_is_there() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let w = WorkDb::spawn(dir.path().join("work.db")).unwrap();
            assert_eq!(w.schema().await.unwrap(), 0);
            let page = w.events_since(None, None).await.unwrap();
            assert_eq!(
                serde_json::to_value(&page).unwrap(),
                json!({"since": 0, "last": 0, "events": []})
            );
            assert_eq!(w.events_since(Some(7), None).await.unwrap().last, 7);
            assert_eq!(w.last_event_id().await.unwrap(), 0);
            assert!(
                !eitri::fs::present_async(&dir.path().join("work.db")).await,
                "a read makes no file"
            );
            db(
                dir.path(),
                "create table meta(key text primary key, value text); insert into meta values ('schema', '6');",
            );
            assert_eq!(w.schema().await.unwrap(), 6);
            // a schema-6 file without an event table yet: no events, not an error
            assert!(w.events_since(None, None).await.unwrap().events.is_empty());
            assert_eq!(w.last_event_id().await.unwrap(), 0);
        })
    }

    // the reader's thread is an owner of the hub's tree: the stop ends it, and a read after the stop is refused
    #[test]
    fn the_reader_thread_ends_with_its_tree() {
        use saman::tree::{End, Mode, Tree};
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let w = WorkDb::spawn(dir.path().join("work.db")).unwrap();
            let tree = Tree::strict("t", Mode::InOrder);
            w.register(&tree);
            let ends = tree.stop(&saman::Cancel::new()).await;
            assert_eq!(ends.as_slice(), [("t/work-db".to_string(), End::Stopped)]);
            assert!(
                w.schema().await.is_err(),
                "a read after the stop is refused"
            );
        })
    }

    // a file put in the place of the one the reader holds (a restore while the hub runs) is read, not the unlinked old one
    #[test]
    fn a_file_replaced_under_the_reader_is_opened_again() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let table = "create table event (id integer primary key autoincrement, at real, agent text, job text, \
                         task text, kind text, summary text, data text);";
            let path = db(
                dir.path(),
                &format!("{table} insert into event(at, kind) values (1, 'a');"),
            );
            let w = WorkDb::spawn(path.clone()).unwrap();
            assert_eq!(w.last_event_id().await.unwrap(), 1);
            let next = dir.path().join("next.db");
            urdr::open_fixture(&next)
                .unwrap()
                .execute_batch(&format!(
                    "{table} insert into event(at, kind) values (1, 'a'), (2, 'b');"
                ))
                .unwrap();
            eitri::rename_file_async(&next, &path).await.unwrap();
            assert_eq!(w.last_event_id().await.unwrap(), 2);
        })
    }

    // a page of events ends at its byte budget: rows with large `data` give a short page with `more`, never a reply over the
    // budget; reading on from `last` gives every event once
    #[test]
    fn a_page_of_large_events_ends_early_with_more() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let big = "x".repeat(300_000);
            let mut sql = String::from(
                "create table event (id integer primary key autoincrement, at real, agent text, job text, task text, \
                 kind text, summary text, data text);",
            );
            for i in 1..=5 {
                sql.push_str(&format!(
                    "insert into event(id, at, kind, data) values ({i}, {i}, 'note', '{{\"blob\": \"{big}\"}}');"
                ));
            }
            let path = db(dir.path(), &sql);
            let w = WorkDb::spawn(path).unwrap();
            let mut seen = Vec::new();
            let mut since = 0;
            let mut pages = 0;
            loop {
                let page = w.events_since(Some(since), Some(1000)).await.unwrap();
                let bytes = serde_json::to_string(&page.events).unwrap().len();
                assert!(
                    page.events.len() == 1 || bytes <= runstav::line::REPLY_BUDGET,
                    "a page of {} events holds {bytes} bytes",
                    page.events.len()
                );
                seen.extend(page.events.iter().map(|e| e.id));
                since = page.last;
                pages += 1;
                if !page.more {
                    break;
                }
                assert!(!page.events.is_empty(), "a page with more is not empty");
            }
            assert_eq!(seen, [1, 2, 3, 4, 5]);
            assert!(pages >= 3, "{pages} pages: 300 KB rows do not fit in one");
        })
    }

    // hub supervisor design S4: the retention keeps the highest id it removed in `meta.event-floor`; a cursor below it is told
    // to read again, one at or above it is not; the feed's cursor is the oldest live one
    #[test]
    fn a_cursor_below_the_cut_gets_a_resync() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let path = db(
                dir.path(),
                "create table meta (key text primary key, value text);
                 insert into meta values ('event-floor', '5');
                 create table event (id integer primary key autoincrement, at real, agent text, job text, task text, \
                 kind text, summary text, data text);
                 insert into event(id, at, kind) values (6, 1, 'a'), (7, 2, 'b');",
            );
            let w = WorkDb::spawn(path).unwrap();
            let below = serde_json::to_value(w.events_since(Some(2), None).await.unwrap()).unwrap();
            assert_eq!(below["resync"], json!(true));
            let at = serde_json::to_value(w.events_since(Some(5), None).await.unwrap()).unwrap();
            assert!(
                at.get("resync").is_none(),
                "a cursor at the floor reads what is left"
            );
            let m = runstav::registry::find("events/since").unwrap();
            assert_eq!((m.check_result)(&below).unwrap(), below);
            assert_eq!(w.oldest_cursor(), None, "the feed has not started");
            w.set_fed(7);
            assert_eq!(w.oldest_cursor(), Some(7));
        })
    }

    #[test]
    fn events_are_paged_oldest_first_with_their_data_parsed() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let path = db(
            dir.path(),
            "create table event (id integer primary key autoincrement, at real, agent text, job text, task text, \
             kind text, summary text, data text);
             insert into event(at, agent, job, kind, summary, data) values (1.5, 'a', 'j', 'job', 's1', '{\"status\":\"stopped\"}');
             insert into event(at, kind, summary, data) values (2, 'note', 's2', 'not json');
             insert into event(at, agent, kind, data) values ('3', 7, 'note', '[1]');",
        );
            let w = WorkDb::spawn(path).unwrap();
            assert_eq!(w.last_event_id().await.unwrap(), 3);
            let page =
                serde_json::to_value(w.events_since(Some(0), Some(2)).await.unwrap()).unwrap();
            assert_eq!(
                page,
                json!({"since": 0, "last": 2, "events": [
                {"id": 1, "at": 1.5, "agent": "a", "job": "j", "kind": "job", "summary": "s1", "data": {"status": "stopped"}},
                {"id": 2, "at": 2.0, "kind": "note", "summary": "s2"}], "more": true})
            );
            let rest = serde_json::to_value(w.events_since(Some(2), None).await.unwrap()).unwrap();
            assert_eq!(
                rest,
                json!({"since": 2, "last": 3, "events": [{"id": 3, "at": 3.0, "agent": "7", "kind": "note"}]})
            );
            // the answer is what the registry says events/since returns
            let m = runstav::registry::find("events/since").unwrap();
            assert_eq!((m.check_result)(&page).unwrap(), page);
            // a limit of 0 is the default, a huge one the maximum
            assert_eq!(w.events_since(None, Some(0)).await.unwrap().events.len(), 3);
            assert_eq!(
                w.events_since(None, Some(u64::MAX))
                    .await
                    .unwrap()
                    .events
                    .len(),
                3
            );
        })
    }
}
