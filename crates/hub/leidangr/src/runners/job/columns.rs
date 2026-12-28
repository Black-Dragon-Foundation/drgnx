//! The columns of a `job` row beside its body: the facts that are listed or searched, so that a reader parses no body for
//! them. They are written with the body, by the one writer of the row.

use super::phase::Job;
use super::store::{db, encode};

/// The columns of job J, set on its row.
pub(crate) fn set(c: &urdr::Connection, j: &Job) -> villa::Result<()> {
    let word = |v: serde_json::Value| v.as_str().map(str::to_owned);
    let kind = word(serde_json::to_value(j.kind).map_err(db)?);
    // a verdict with data is kept as its JSON
    let verdict = j
        .phase
        .ended()
        .map(|e| encode(&e.verdict))
        .transpose()?
        .map(|v| v.trim_matches('"').to_string());
    c.prepare(
        "update job set kind = ?2, session = ?3, submitted = ?4, name = ?5, project = ?6, verdict = ?7, \
         stage = ?8, stage_digest = ?9 where id = ?1",
    )
    .map_err(db)?
    .execute((
        &j.id,
        kind,
        &j.session,
        j.submitted as i64,
        &j.spec.name,
        j.spec.project.as_str(),
        verdict,
        j.stage_name(),
        j.stage.as_ref().map(|s| s.digest.as_str()),
    ))
    .map_err(db)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::runners::job::blobs;
    use crate::runners::job::testkit::job;
    use serde_json::{Value, json};

    fn one(c: &urdr::Connection, sql: &str) -> String {
        c.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    /// [D] (job record design) A store at 16 opens at 17: the job's facts are columns, its repeated values and its start's
    /// copies are not in the row, the job reads back the same, and the test rows of the job and of the check records are
    /// kept by digest.
    #[test]
    fn a_jobs_db_at_16_opens_with_the_columns_the_values_and_the_rows_by_digest() {
        urdr::schema::testing::as_the_update();
        urdr::schema::testing::with_token(|b| {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("jobs.db");
            eitri::create_new(b, &path, 0o600).unwrap();
            let mut was = serde_json::to_value(job("xj1", &[])).unwrap();
            let command = was["spec"]["command"].clone();
            was["pending"] = json!({
                "session": null, "cwd": "/w", "worktree": null, "argv": command, "timebox_s": 60.0, "kind": "test",
                "container": null,
                "user": { "name": "n", "env": [["K", "v".repeat(400)]], "memory_max": null, "nice": null },
            });
            was["place"]["sizing"] = json!({ "note": "n".repeat(1200) });
            let was = was.to_string();
            let rows = json!([{ "name": "a::x", "verdict": "fail" }, { "name": "a::w", "verdict": "pass" }]);
            {
                let c = urdr::open_scratch(&path).unwrap();
                c.execute_batch(
                    "create table if not exists meta(key text primary key, value text not null)",
                )
                .unwrap();
                c.execute_batch(include_str!("../../../schema/jobs.db/16.sql"))
                    .unwrap();
                c.execute("insert into meta(key, value) values ('schema', '16')", [])
                    .unwrap();
                c.execute(
                    "insert into job(id, phase, body) values ('xj1', 'ready', ?1), ('xbad', 'ready', '{')",
                    [&was],
                )
                .unwrap();
                c.execute(
                    "insert into job_tests(job, ran, failed, rows) values ('xj1', 2, 1, ?1)",
                    [rows.to_string()],
                )
                .unwrap();
                c.execute(
                    "insert into job_check(id, seq, rec, ended) values ('c1', 1, ?1, ?2)",
                    [
                        json!({ "reused": { "xj0": { "rows": rows } } }).to_string(),
                        json!({ "stages": [{ "rows": rows }, { "rows": [] }] }).to_string(),
                    ],
                )
                .unwrap();
            }
            crate::jobs_db::make(b, dir.path()).unwrap();
            let c = urdr::open_scratch(&path).unwrap();
            let body = one(&c, "select body from job where id = 'xj1'");
            let v: Value = serde_json::from_str(&body).unwrap();
            assert!(v["pending"].get("argv").is_none(), "{body}");
            assert!(v["pending"].get("session").is_none(), "{body}");
            assert!(v["place"]["sizing"].get(blobs::KEY).is_some(), "{body}");
            let read = blobs::decode_job(&c, &body, &mut Default::default()).unwrap();
            let before: crate::runners::job::Job =
                blobs::decode_job(&c, &was, &mut Default::default()).unwrap();
            assert_eq!(
                serde_json::to_value(&read).unwrap(),
                serde_json::to_value(&before).unwrap()
            );
            assert_eq!(
                one(&c, "select name from job where id = 'xj1'"),
                read.spec.name
            );
            assert_eq!(one(&c, "select body from job where id = 'xbad'"), "{");
            // the three places name one list of names, and the sweep keeps what they name
            blobs::sweep(&c).unwrap();
            let names = one(&c, "select json_extract(rows, '$.names') from job_tests");
            assert_eq!(
                one(
                    &c,
                    "select json_extract(rec, '$.reused.xj0.rows.names') from job_check"
                ),
                names
            );
            assert_eq!(
                one(
                    &c,
                    "select json_extract(ended, '$.stages[0].rows.names') from job_check"
                ),
                names
            );
            let kept: i64 = c
                .query_row(
                    "select count(*) from job_blob where digest = ?1",
                    [&names],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(kept, 1);
            let kept = one(&c, "select rows from job_tests");
            let whole =
                crate::runners::job::testrows::rows(&c, serde_json::from_str(&kept).unwrap());
            assert_eq!(whole.unwrap().len(), 2);
            // a list that only a check names stays (xbad's body keeps every list, so it goes first); with the check gone,
            // it goes
            c.execute_batch("delete from job_tests; delete from job where id = 'xbad'")
                .unwrap();
            let count = "select count(*) from job_blob where digest = ?1";
            for (then, left) in [
                ("delete from job_check where 0", 1),
                ("delete from job_check", 0),
            ] {
                c.execute(then, []).unwrap();
                blobs::sweep(&c).unwrap();
                let n: i64 = c.query_row(count, [&names], |r| r.get(0)).unwrap();
                assert_eq!(n, left, "{then}");
            }
        })
    }
}
