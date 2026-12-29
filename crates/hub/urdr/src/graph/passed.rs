//! The names of the tests that passed or were skipped in a run: each name once in `test_name`, and a row of
//! `run_test` for each test of a stage (docs/develop/records.md, "Run records"). The names are lost when no task that
//! the run is linked to is open; the run's verdict, its counts, its failed tests and the digest of its test set stay.

use rusqlite::Connection;

use super::schema::SENTINEL;
use super::tx::Tx;
use super::writer::WriteError;

/// One test of the stage STAGE (its place in the run's `stages`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Passed {
    pub stage: i64,
    pub name: String,
    pub skipped: bool,
}

/// The statuses of a task that has ended: it holds no run's names any more.
pub const ENDED_TASK: [&str; 5] = ["done", "accepted", "dropped", "parked", "superseded"];

/// The runs of `run_test` that a task which has not ended is linked to.
macro_rules! held {
    () => {
        "select l.src from link l join entity t on t.n = l.dst where l.kind = 'ran_for' and l.tx_to = ?1 \
         and t.kind = 'task' and t.retired_tx is null \
         and coalesce(t.status, '') not in ('done', 'accepted', 'dropped', 'parked', 'superseded')"
    };
}

/// The tests of the run RUN become PASSED.
pub fn set(tx: &mut Tx<'_>, run: i64, passed: &[Passed]) -> Result<(), WriteError> {
    let sql = tx.sql();
    sql.execute("delete from run_test where run = ?1", [run])?;
    let mut name =
        sql.prepare("insert into test_name (name) values (?1) on conflict do nothing")?;
    let mut row = sql.prepare(
        "insert or ignore into run_test (run, stage, name, skipped) \
         select ?1, ?2, id, ?3 from test_name where name = ?4",
    )?;
    for p in passed {
        name.execute([&p.name])?;
        row.execute((run, p.stage, p.skipped, &p.name))?;
    }
    Ok(())
}

/// The tests the run RUN still keeps, stage by stage, in the order they were set.
pub fn of(conn: &Connection, run: i64) -> rusqlite::Result<Vec<Passed>> {
    let mut st = conn.prepare(
        "select t.stage, n.name, t.skipped from run_test t join test_name n on n.id = t.name \
         where t.run = ?1 order by t.stage, t.rowid",
    )?;
    st.query_map([run], |r| {
        Ok(Passed {
            stage: r.get(0)?,
            name: r.get(1)?,
            skipped: r.get(2)?,
        })
    })?
    .collect()
}

/// Whether [`drop_unheld`] has something to drop.
pub fn any_unheld(conn: &Connection) -> rusqlite::Result<bool> {
    conn.query_row(
        concat!(
            "select exists (select 1 from run_test where run not in (",
            held!(),
            "))"
        ),
        [SENTINEL],
        |r| r.get(0),
    )
}

/// Drop the names of every run that no open task is linked to.
pub fn drop_unheld(tx: &mut Tx<'_>) -> Result<(), WriteError> {
    let dropped = tx.sql().execute(
        concat!("delete from run_test where run not in (", held!(), ")"),
        [SENTINEL],
    )?;
    forget_names(tx.sql(), dropped)?;
    Ok(())
}

/// The entity N of kind KIND now has STATUS, or is retired: for a task that ended, the names of its runs go, but for
/// those that another open task holds. The entity writer calls it with each such change.
pub(crate) fn task_moved(
    conn: &Connection,
    n: i64,
    kind: &str,
    status: Option<&str>,
    retired: bool,
) -> rusqlite::Result<()> {
    let ended = retired || status.is_some_and(|s| ENDED_TASK.contains(&s));
    if kind != "task" || !ended {
        return Ok(());
    }
    let dropped = conn.execute(
        concat!(
            "delete from run_test where run in (select src from link where dst = ?2 and kind = 'ran_for' \
             and tx_to = ?1) and run not in (",
            held!(),
            ")"
        ),
        (SENTINEL, n),
    )?;
    forget_names(conn, dropped)
}

/// Drop the tests of the run RUN, whatever holds it (an excise).
pub(crate) fn forget(conn: &Connection, run: i64) -> rusqlite::Result<()> {
    let dropped = conn.execute("delete from run_test where run = ?1", [run])?;
    forget_names(conn, dropped)
}

/// The names that no row of `run_test` points to go, after DROPPED rows of it did.
fn forget_names(conn: &Connection, dropped: usize) -> rusqlite::Result<()> {
    if dropped > 0 {
        conn.execute(
            "delete from test_name where not exists (select 1 from run_test where name = test_name.id)",
            [],
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The list in the SQL and [`ENDED_TASK`] are one set.
    #[test]
    fn the_ended_statuses_are_written_once() {
        let list = ENDED_TASK.map(|s| format!("'{s}'")).join(", ");
        assert!(held!().contains(&format!("not in ({list})")));
    }
}
