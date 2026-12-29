//! A run's test rows, kept by digest. Test runs of one tree name the same tests again and again, so a row list is kept
//! as: the names, sorted, one list for each crate (the part of a name before the first `::`), each list once in
//! `job_blob` by its digest; the list of those digests, also once by its digest; and, in the place that holds the run,
//! that digest and `(position, verdict)` for each test that did not pass. A reader gets the rows in name order. The
//! same form is in `job_tests.rows` and in a check's records (`job_check.rec`, `job_check.ended`), so they name the
//! same lists. A run with no rows stays an empty array.

use super::blobs::{KEEP, digest};
use super::store::{bad_row, db, decode, encode};
use runstav::methods::runners::{TestRow, TestVerdict};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// What a place that holds a run keeps of its rows.
#[derive(Serialize, Deserialize)]
pub(super) struct RowsRef {
    /// The digest of the list of the name lists.
    pub names: String,
    /// The position of each test that did not pass, in the names' order, with its verdict.
    pub not: Vec<(u32, TestVerdict)>,
}

/// The crate of test NAME (empty: the name has no `::`).
fn crate_of(name: &str) -> &str {
    name.split_once("::").map_or("", |(c, _)| c)
}

/// ROWS in the kept form, with the lists it names written on C; an empty array when there are none.
pub(crate) fn keep(c: &urdr::Connection, rows: &[TestRow]) -> villa::Result<Value> {
    if rows.is_empty() {
        return Ok(Value::Array(vec![]));
    }
    let mut sorted: Vec<&TestRow> = rows.iter().collect();
    sorted.sort_by(|a, b| (crate_of(&a.name), &a.name).cmp(&(crate_of(&b.name), &b.name)));
    let put = |text: String| -> villa::Result<String> {
        let digest = digest(&text);
        c.execute(KEEP, (&digest, &text)).map_err(db)?;
        Ok(digest)
    };
    let lists = sorted
        .chunk_by(|a, b| crate_of(&a.name) == crate_of(&b.name))
        .map(|group| put(encode(&group.iter().map(|r| &r.name).collect::<Vec<_>>())?))
        .collect::<villa::Result<Vec<_>>>()?;
    let not = sorted
        .iter()
        .zip(0u32..)
        .filter(|(r, _)| r.verdict != TestVerdict::Pass)
        .map(|(r, at)| (at, r.verdict))
        .collect();
    let names = put(encode(&lists)?)?;
    serde_json::to_value(RowsRef { names, not }).map_err(db)
}

/// The list of DIGEST on C.
fn list(c: &urdr::Connection, digest: &str) -> villa::Result<Vec<String>> {
    let text: String = c
        .query_row(
            "select body from job_blob where digest = ?1",
            [digest],
            |r| r.get(0),
        )
        .map_err(|e| match e {
            urdr::SqliteError::QueryReturnedNoRows => {
                villa::Error::invalid(format!("its test list {digest} is not in `job_blob`"))
            }
            e => db(e),
        })?;
    decode(&text)
}

/// The rows that KEPT (the kept form) is, read from C.
pub(super) fn rows(c: &urdr::Connection, kept: Value) -> villa::Result<Vec<TestRow>> {
    if kept.is_array() {
        return serde_json::from_value(kept).map_err(bad_row);
    }
    let kept: RowsRef = serde_json::from_value(kept).map_err(bad_row)?;
    let mut out = vec![];
    for digest in list(c, &kept.names)? {
        out.extend(list(c, &digest)?.into_iter().map(|name| TestRow {
            name,
            verdict: TestVerdict::Pass,
        }));
    }
    for (at, verdict) in kept.not {
        out.get_mut(at as usize)
            .ok_or_else(|| bad_row(format!("a test row at {at} is past its names")))?
            .verdict = verdict;
    }
    Ok(out)
}

/// Where the rows are in a check record's JSON: the stages of its end, and the ends of its reused stages.
#[derive(Clone, Copy)]
pub(crate) enum At {
    Ended,
    Rec,
}

impl At {
    /// Each object of V that holds a run's rows.
    fn holders(self, v: &mut Value) -> Vec<&mut Value> {
        match self {
            At::Ended => v
                .get_mut("stages")
                .and_then(Value::as_array_mut)
                .map(|s| s.iter_mut().collect())
                .unwrap_or_default(),
            At::Rec => v
                .get_mut("reused")
                .and_then(Value::as_object_mut)
                .map(|m| m.values_mut().collect())
                .unwrap_or_default(),
        }
    }
}

/// The text of check record RECORD, its rows in the kept form (the lists written on C).
pub(super) fn keep_in<T: Serialize>(
    c: &urdr::Connection,
    at: At,
    record: &T,
) -> villa::Result<String> {
    let mut v = serde_json::to_value(record).map_err(db)?;
    pack(c, at, &mut v)?;
    Ok(v.to_string())
}

/// [`keep_in`] on the JSON itself (the schema step's form): a record already in the kept form is left as it is.
pub(crate) fn pack(c: &urdr::Connection, at: At, v: &mut Value) -> villa::Result<()> {
    for holder in at.holders(v) {
        let Some(slot) = holder.get_mut("rows") else {
            continue;
        };
        if slot.as_array().is_some_and(|a| !a.is_empty()) {
            let whole: Vec<TestRow> = serde_json::from_value(slot.take()).map_err(bad_row)?;
            *slot = keep(c, &whole)?;
        }
    }
    Ok(())
}

/// The check record that TEXT is, its rows whole again.
pub(super) fn read_in<T: for<'de> Deserialize<'de>>(
    c: &urdr::Connection,
    at: At,
    text: &str,
) -> villa::Result<T> {
    let mut v: Value = decode(text)?;
    for holder in at.holders(&mut v) {
        let Some(slot) = holder.get_mut("rows") else {
            continue;
        };
        if slot.is_object() {
            let whole = rows(c, slot.take())?;
            *slot = serde_json::to_value(whole).map_err(db)?;
        }
    }
    serde_json::from_value(v).map_err(bad_row)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file() -> (tempfile::TempDir, urdr::Connection) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        urdr::schema::testing::with_token(|b| eitri::create_new(b, &path, 0o600).unwrap());
        let c = urdr::open_scratch(&path).unwrap();
        c.execute_batch("create table job_blob(digest text primary key, body text not null)")
            .unwrap();
        (dir, c)
    }

    fn row(name: &str, verdict: TestVerdict) -> TestRow {
        TestRow {
            name: name.into(),
            verdict,
        }
    }

    fn blobs(c: &urdr::Connection) -> i64 {
        c.query_row("select count(*) from job_blob", [], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn the_rows_come_back_in_name_order_with_their_verdicts_and_a_second_run_adds_no_list() {
        let (_dir, c) = file();
        let run = [
            row("b::two", TestVerdict::Fail),
            row("plain", TestVerdict::Skip),
            row("a::one", TestVerdict::Pass),
            row("b::one", TestVerdict::Pass),
        ];
        let kept = keep(&c, &run).unwrap();
        let back = rows(&c, kept.clone()).unwrap();
        assert_eq!(
            back,
            [
                row("plain", TestVerdict::Skip),
                row("a::one", TestVerdict::Pass),
                row("b::one", TestVerdict::Pass),
                row("b::two", TestVerdict::Fail),
            ]
        );
        // one list for each crate (and the names without one), and the list of them
        assert_eq!(blobs(&c), 4);
        let mut green = run.to_vec();
        green[0].verdict = TestVerdict::Pass;
        let again = keep(&c, &green).unwrap();
        assert_eq!(blobs(&c), 4);
        assert_eq!(again["names"], kept["names"]);
    }

    #[test]
    fn no_rows_stay_an_empty_array_and_a_list_that_is_gone_is_a_bad_row() {
        let (_dir, c) = file();
        let none = keep(&c, &[]).unwrap();
        assert_eq!(none, serde_json::json!([]));
        assert_eq!(rows(&c, none).unwrap(), []);
        let kept = keep(&c, &[row("a::one", TestVerdict::Pass)]).unwrap();
        c.execute("delete from job_blob", []).unwrap();
        let e = rows(&c, kept).unwrap_err();
        assert!(e.message().contains("is not in `job_blob`"), "{e:?}");
    }
}
