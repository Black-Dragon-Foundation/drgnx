//! The one reader of the rows that a start takes from `jobs.db` (docs/develop/hub.md, "A row that cannot be read"). A row
//! that is not what its table holds is a [`BadRow`], never the end of the start: its reader says which safe value the hub
//! uses, the row stays in the file, and the log names it once. An error of the file itself (SQLite cannot read it, a table
//! is not there) is an error of the read. The numbers a start counts on from have no safe value ([`start_number`]).

use super::store::{bad_row, db};
use std::cell::RefCell;

/// A row that cannot be read, whole or in part.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BadRow {
    pub table: &'static str,
    /// The row's key, one text for each column.
    pub keys: Vec<String>,
    pub why: String,
    /// What the hub does without it.
    pub then: &'static str,
}

impl BadRow {
    /// The row's table and key, as the log and the update say them.
    pub fn name(&self) -> String {
        format!("the row {} of `{}`", self.keys.join("/"), self.table)
    }

    /// The one warning of a start for this row.
    pub(in crate::runners) fn warn(&self) {
        tracing::warn!(
            "runners: {} in jobs.db cannot be read: {}; {}; the row stays as it is",
            self.name(),
            self.why,
            self.then
        );
    }
}

/// One query of a table: its first `keys` columns are the key of the row.
pub struct Rows<'a> {
    pub table: &'static str,
    pub keys: usize,
    pub sql: &'a str,
    /// [`BadRow::then`].
    pub then: &'static str,
}

/// One row as its reader takes it.
pub struct Row<'a> {
    row: &'a urdr::Row<'a>,
    /// What the reader took a safe value for.
    notes: RefCell<Vec<String>>,
}

impl Row<'_> {
    /// Column I; a value that is no T makes the row a bad one.
    pub fn col<T: urdr::FromSql>(&self, i: usize) -> villa::Result<T> {
        self.row.get(i).map_err(bad_row)
    }

    /// GOT, or why it is bad: the row is noted as a bad one, and its reader goes on without this part.
    pub fn part<T>(&self, got: villa::Result<T>) -> villa::Result<Result<T, String>> {
        match got {
            Ok(v) => Ok(Ok(v)),
            Err(e) if e.kind() == villa::Kind::Invalid => {
                let why = e.message().to_string();
                self.notes.borrow_mut().push(why.clone());
                Ok(Err(why))
            }
            Err(e) => Err(e),
        }
    }

    /// GOT, or SAFE when it is bad ([`Self::part`]).
    pub fn or<T>(&self, got: villa::Result<T>, safe: T) -> villa::Result<T> {
        Ok(self.part(got)?.unwrap_or(safe))
    }
}

/// Every row of Q on C (its `?1`, `?2`… are ARGS) as F reads it. A row that F cannot read is left out; it, and each row
/// that F took a safe value for, is added to BAD.
pub fn read<T>(
    c: &urdr::Connection,
    q: &Rows<'_>,
    args: &[&str],
    bad: &mut Vec<BadRow>,
    mut f: impl FnMut(&Row<'_>) -> villa::Result<T>,
) -> villa::Result<Vec<T>> {
    let mut st = c.prepare(q.sql).map_err(db)?;
    let mut rows = st.query(urdr::params_from_iter(args)).map_err(db)?;
    let mut out = vec![];
    while let Some(r) = rows.next().map_err(db)? {
        let row = Row {
            row: r,
            notes: RefCell::default(),
        };
        let whys = match f(&row) {
            Ok(v) => {
                out.push(v);
                row.notes.into_inner()
            }
            Err(e) if e.kind() == villa::Kind::Invalid => vec![e.message().to_string()],
            Err(e) => return Err(e),
        };
        if !whys.is_empty() {
            bad.push(BadRow {
                table: q.table,
                keys: (0..q.keys).map(|i| said(r, i)).collect(),
                why: whys.join("; "),
                then: q.then,
            });
        }
    }
    Ok(out)
}

/// The number that SQL selects for KEY (`?1`) of TABLE; 0 when there is no row (a new file). A value that is no number
/// is an error that says what a person can do: a start that counted from 0 again would take an old version of a job, or an
/// attempt of an earlier start, for a new one.
pub fn start_number(c: &urdr::Connection, table: &str, key: &str, sql: &str) -> villa::Result<u64> {
    let mut st = c.prepare(sql).map_err(db)?;
    let mut rows = st.query([key]).map_err(db)?;
    let Some(r) = rows.next().map_err(db)? else {
        return Ok(0);
    };
    let value = said(r, 0);
    value.parse().map_err(|_| {
        villa::Error::invalid(format!(
            "the row {key} of `{table}` in jobs.db is {value:?}, which is no number, and a start from 0 would take old \
             versions for new ones: the runners do not start. Put the last good file back with `drgnx store restore jobs.db \
             FILE`: FILE is your own backup, or the older copy that an update keeps of a store that it changed (`jobs.db` or \
             `stores/jobs.N/jobs.db` in the hub's state folder)"
        ))
    })
}

/// Column I of R as a text, whatever it holds.
fn said(r: &urdr::Row<'_>, i: usize) -> String {
    let Ok(v) = r.get_ref(i) else {
        return "?".into();
    };
    if let Ok(b) = v.as_bytes() {
        return String::from_utf8_lossy(b).into_owned();
    }
    if let Ok(n) = v.as_i64() {
        return n.to_string();
    }
    v.as_f64().map_or_else(|_| "null".into(), |n| n.to_string())
}
