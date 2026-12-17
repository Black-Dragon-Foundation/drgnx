//! A job's big lists, kept once. A check's jobs each hold the same list of artifact build specs (300 KB) three times: in
//! the job's spec, in its placement's pack and in its pending start. The job's row keeps a reference (`{"$blob": digest}`)
//! in their place and `job_blob` holds the list once by the digest of its JSON, so a job's write is a few KB, not 0.9 MB,
//! and a restart reads each list once. The reference form is the file's own: a [`Job`] in memory is whole.

use super::phase::Job;
use super::store::{db, decode};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashMap;

/// Where the big lists are in a job's JSON (every one is `artifacts` of a build spec set).
pub const PATHS: [&[&str]; 3] = [
    &["spec", "artifacts"],
    &["place", "pack", "artifacts"],
    &["pending", "place", "pack", "artifacts"],
];

/// A list that is smaller than this (its JSON, in bytes) stays in the job's row.
pub const MIN: usize = 2048;

/// The key of a reference.
pub const KEY: &str = "$blob";

/// The rows `job_blob` takes for job body V: its big lists, each as (digest, JSON), replaced in V by references.
pub fn split(v: &mut Value) -> Vec<(String, String)> {
    let mut rows: Vec<(String, String)> = vec![];
    for path in PATHS {
        let Some(slot) = at_mut(v, path) else {
            continue;
        };
        // a reference already (or no list): nothing to move
        if !slot.is_array() {
            continue;
        }
        let text = slot.to_string();
        if text.len() < MIN {
            continue;
        }
        let digest: String = Sha256::digest(text.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        *slot = serde_json::json!({ KEY: digest });
        if !rows.iter().any(|r| r.0 == digest) {
            rows.push((digest, text));
        }
    }
    rows
}

/// The value at PATH in V, when every step of it is there.
fn at_mut<'a>(v: &'a mut Value, path: &[&str]) -> Option<&'a mut Value> {
    path.iter().try_fold(v, |c, k| c.get_mut(*k))
}

/// V with each reference made whole again: FETCH gives the list of a digest.
pub fn join(
    v: &mut Value,
    fetch: &mut dyn FnMut(&str) -> villa::Result<Value>,
) -> villa::Result<()> {
    for path in PATHS {
        let Some(slot) = at_mut(v, path) else {
            continue;
        };
        let Some(digest) = slot.get(KEY).and_then(Value::as_str).map(String::from) else {
            continue;
        };
        *slot = fetch(&digest)?;
    }
    Ok(())
}

/// Job J as the row of `job` keeps it, with the blob rows it needs.
pub fn encode_job(j: &Job) -> villa::Result<(String, Vec<(String, String)>)> {
    let mut v = serde_json::to_value(j).map_err(db)?;
    let rows = split(&mut v);
    Ok((v.to_string(), rows))
}

/// The job that BODY is, its references read from C (CACHE: the lists read so far, one parse per digest).
pub fn decode_job(
    c: &urdr::Connection,
    body: &str,
    cache: &mut HashMap<String, Value>,
) -> villa::Result<Job> {
    let mut v: Value = decode(body)?;
    join(&mut v, &mut |digest| {
        if let Some(list) = cache.get(digest) {
            return Ok(list.clone());
        }
        let text: String = c
            .query_row(
                "select body from job_blob where digest = ?1",
                [digest],
                |r| r.get(0),
            )
            .map_err(db)?;
        let list: Value = decode(&text)?;
        cache.insert(digest.to_string(), list.clone());
        Ok(list)
    })?;
    serde_json::from_value(v).map_err(db)
}

/// The statement that keeps a list by its digest: a list there is the same list.
pub const KEEP: &str = "insert or ignore into job_blob(digest, body) values (?1, ?2)";

/// The lists no job refers to any more are deleted (a job's row names its lists by digest).
pub const SWEEP: &str = "delete from job_blob where not exists \
    (select 1 from job where instr(job.body, job_blob.digest) > 0)";

/// The schema step to 5: every `job` row is written in the new form.
pub fn migrate(_b: &saman::Blocking, tx: &urdr::Transaction<'_>) -> urdr::Result<()> {
    rewrite(tx)
}

/// [`migrate`] on a connection.
pub fn rewrite(c: &urdr::Connection) -> urdr::Result<()> {
    let ids: Vec<String> = c
        .prepare("select id from job")?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    for id in ids {
        let body: String =
            c.query_row("select body from job where id = ?1", [&id], |r| r.get(0))?;
        let mut v: Value = serde_json::from_str(&body)
            .map_err(|e| urdr::Error::Refused(format!("job {id}: {e}")))?;
        let rows = split(&mut v);
        if rows.is_empty() {
            continue;
        }
        for (digest, text) in rows {
            c.execute(KEEP, (digest, text))?;
        }
        c.execute(
            "update job set body = ?2 where id = ?1",
            (&id, v.to_string()),
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runners::job::store::Store;
    use crate::runners::job::testkit::*;
    use serde_json::json;

    /// A list of N artifact uses, each with a long key: its JSON is far over [`MIN`].
    fn big(n: usize) -> Vec<forseti::ArtifactUse> {
        (0..n)
            .map(|i| {
                serde_json::from_value(json!({
                    "name": format!("art{i}"), "kind": "image", "use_": "image",
                    "key": format!("{i:064x}"),
                }))
                .unwrap()
            })
            .collect()
    }

    fn with_list(id: &str, n: usize) -> Job {
        let mut j = job(id, &[]);
        j.spec.artifacts = big(n);
        j.pending = json!({"place": {"pack": {"artifacts": j.spec.artifacts}}, "argv": [id]});
        j
    }

    fn rows(s: &Store, sql: &'static str) -> i64 {
        s.read_sync(move |c| c.query_row(sql, [], |r| r.get(0)).unwrap())
    }

    // [D] pure: the lists at the three paths go out as references with one row per distinct list, and come back as they were;
    // a short list stays where it is
    #[test]
    fn the_big_lists_of_a_job_split_out_and_join_back() {
        let j = with_list("xa", 40);
        let whole = serde_json::to_value(&j).unwrap();
        let mut v = whole.clone();
        let rows = split(&mut v);
        assert_eq!(rows.len(), 1, "one list: one row");
        assert!(v.to_string().len() < MIN * 2, "the job's own JSON is small");
        assert_eq!(v["spec"]["artifacts"][KEY], json!(rows[0].0));
        assert_eq!(
            v["pending"]["place"]["pack"]["artifacts"][KEY],
            json!(rows[0].0)
        );
        let mut back = v.clone();
        join(&mut back, &mut |d| {
            assert_eq!(d, rows[0].0);
            Ok(serde_json::from_str(&rows[0].1).unwrap())
        })
        .unwrap();
        assert_eq!(back, whole);
        let mut small = serde_json::to_value(with_list("xb", 2)).unwrap();
        assert!(
            split(&mut small).is_empty(),
            "a short list stays in the row"
        );
    }

    // [D] tmpfs file: three jobs of one check hold one row of the list, each job's row is small, and a restart reads the
    // same jobs
    #[test]
    fn jobs_with_one_list_share_one_row_and_a_restart_reads_them_whole() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let mut s = store(b, dir.path());
            for id in ["xa", "xb", "xc"] {
                s.enter(with_list(id, 40), None, &ctx(100)).unwrap();
            }
            s.seal();
            s.flush(b);
            assert_eq!(rows(&s, "select count(*) from job_blob"), 1);
            assert!(
                rows(&s, "select max(length(body)) from job") < 8192,
                "a job's row holds no list"
            );
            let jobs = s.jobs();
            drop(s);
            let again = reload(b, dir.path());
            assert_eq!(again.jobs(), jobs, "a restart reads the jobs whole");
        })
        .unwrap();
    }

    // [D] tmpfs file: the step to 5 writes every row in the new form and drops none: a running job and a queued one have
    // the same state after it, and a list is held once
    #[test]
    fn the_step_rewrites_every_job_row_and_keeps_a_running_and_a_queued_job_as_they_were() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let mut s = store(b, dir.path());
            s.enter(with_list("xr", 40), None, &ctx(100)).unwrap();
            s.enter(with_list("xq", 40), None, &ctx(100)).unwrap();
            s.apply(
                "xr",
                placed(super::super::phase::Site::Runner("r1".into()), 1, 101),
                &ctx(101),
            )
            .unwrap();
            s.apply("xr", super::super::transition::Event::Accepted, &ctx(102))
                .unwrap();
            s.seal();
            s.flush(b);
            let jobs = s.jobs();
            assert!(
                jobs.iter()
                    .any(|j| j.phase.here() || j.phase.runner().is_some())
            );
            // the file as step 4 left it: whole bodies, no blob rows
            let whole: Vec<(String, String)> = jobs
                .iter()
                .map(|j| (j.id.clone(), serde_json::to_string(j).unwrap()))
                .collect();
            s.write_rows(super::super::store::row_op(move |tx| {
                tx.execute("delete from job_blob", [])
                    .map_err(super::super::store::db)?;
                for (id, body) in &whole {
                    tx.execute("update job set body = ?2 where id = ?1", (id, body))
                        .map_err(super::super::store::db)?;
                }
                Ok(())
            }))
            .unwrap();
            s.seal();
            s.flush(b);
            assert!(
                rows(&s, "select min(length(body)) from job") > 8192,
                "the old form is whole"
            );
            s.write_rows(super::super::store::row_op(move |tx| {
                rewrite(tx).map_err(|e| villa::Error::io(e.to_string()))
            }))
            .unwrap();
            s.seal();
            s.flush(b);
            assert_eq!(rows(&s, "select count(*) from job"), 2, "no row dropped");
            assert_eq!(rows(&s, "select count(*) from job_blob"), 1);
            assert!(rows(&s, "select max(length(body)) from job") < 8192);
            drop(s);
            let again = reload(b, dir.path());
            assert_eq!(again.jobs(), jobs, "the same jobs in the same states");
        })
        .unwrap();
    }

    // [D] tmpfs file: a list that no job names any more is swept; one a job still names stays
    #[test]
    fn a_sweep_drops_the_lists_no_job_names() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let mut s = store(b, dir.path());
            s.enter(with_list("xa", 40), None, &ctx(100)).unwrap();
            s.enter(with_list("xb", 41), None, &ctx(100)).unwrap();
            s.seal();
            s.flush(b);
            assert_eq!(rows(&s, "select count(*) from job_blob"), 2);
            let sweep_after = |id: &'static str| {
                super::super::store::row_op(move |tx| {
                    tx.execute("delete from job where id = ?1", [id])
                        .map_err(db)?;
                    tx.execute(SWEEP, []).map_err(db)?;
                    Ok(())
                })
            };
            s.write_rows(sweep_after("xa")).unwrap();
            s.seal();
            s.flush(b);
            assert_eq!(
                rows(&s, "select count(*) from job_blob"),
                1,
                "xb's list stays"
            );
        })
        .unwrap();
    }
}
