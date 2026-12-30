//! A job's big lists and its repeated values, kept once, and the form of its row. A check's jobs each hold the same list of artifact build specs (300 KB) three times: in
//! the job's spec, in its placement's pack and in its pending start. The job's row keeps a reference (`{"$blob": digest}`)
//! in their place and `job_blob` holds the list once by the digest of its JSON, so a job's write is a few KB, not 0.9 MB,
//! and a restart reads each list once. The values that many jobs hold the same ([`VALUES`]) are kept the same way. The
//! row also holds no fact twice: a start's command and session are left out when the job's spec and the job say the same.
//! The reference form is the file's own: a [`Job`] in memory is whole.

use super::phase::Job;
use super::store::{bad_row, db, decode};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::Arc;

/// Where the big lists are in a job's JSON (every one is `artifacts` of a build spec set).
pub const PATHS: [&[&str]; 3] = [
    &["spec", "artifacts"],
    &["place", "pack", "artifacts"],
    &["pending", "place", "pack", "artifacts"],
];

/// A list that is smaller than this (its JSON, in bytes) stays in the job's row.
pub const MIN: usize = 2048;

/// Where the values that repeat from job to job are: what a spec is derived from, a start's container, the project's
/// sizing table (a file's text), and the build that each stage of a check starts from.
pub const VALUES: [&[&str]; 4] = [
    &["spec", "derived"],
    &["pending", "container"],
    &["place", "sizing"],
    &["place", "start_on", "build"],
];

/// A value that is smaller than this stays in the job's row: a reference is not much shorter.
const MIN_VALUE: usize = 1024;

/// What a start says again of its job: (its key in `pending`, where the job says it).
const SAID: [(&str, &[&str]); 2] = [("argv", &["spec", "command"]), ("session", &["session"])];

/// The key of a reference.
pub const KEY: &str = "$blob";

/// The name of TEXT in `job_blob`.
pub(super) fn digest(text: &str) -> String {
    digest_of(text.as_bytes())
}

/// The name of the text BYTES.
pub(super) fn digest_of(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The rows `job_blob` takes for job body V: its big lists, each as (digest, JSON), replaced in V by references.
pub fn split(v: &mut Value) -> Vec<(String, String)> {
    let mut rows: Vec<(String, String)> = vec![];
    leave_out(v);
    let lists = PATHS.iter().map(|p| (p, MIN));
    for (path, min) in lists.chain(VALUES.iter().map(|p| (p, MIN_VALUE))) {
        let Some(slot) = at_mut(v, path) else {
            continue;
        };
        // a reference already (or nothing): nothing to move
        if !(slot.is_array() || slot.is_object()) || slot.get(KEY).is_some() {
            continue;
        }
        let text = slot.to_string();
        if text.len() < min {
            continue;
        }
        let digest = digest(&text);
        *slot = serde_json::json!({ KEY: digest });
        if !rows.iter().any(|r| r.0 == digest) {
            rows.push((digest, text));
        }
    }
    rows
}

/// The start's copies of what its job says leave job body V.
fn leave_out(v: &mut Value) {
    for (key, path) in SAID {
        let said = at_mut(v, path).map(|s| s.clone());
        if let Some(start) = v.get_mut("pending").and_then(Value::as_object_mut)
            && start.get(key).is_some()
            && start.get(key) == said.as_ref()
        {
            start.remove(key);
        }
    }
}

/// What [`leave_out`] took from job body V, put back: a key that a start does not hold is the job's own.
fn put_back(v: &mut Value) {
    for (key, path) in SAID {
        let said = at_mut(v, path).map(|s| s.clone());
        if let Some(start) = v.get_mut("pending").and_then(Value::as_object_mut)
            && !start.contains_key(key)
            && let Some(said) = said
        {
            start.insert(key.to_string(), said);
        }
    }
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
    for path in PATHS.iter().chain(&VALUES) {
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

/// The lists read from `job_blob` so far, one parse per digest, kept as one `Arc` that every job holding the list shares
/// (a check's jobs read the same lists of 300 KB: a hub that holds thousands of jobs held thousands of copies).
pub type Lists = HashMap<String, Arc<Vec<forseti::ArtifactUse>>>;

/// The text that `job_blob` keeps under DIGEST.
fn kept(c: &urdr::Connection, digest: &str) -> villa::Result<String> {
    c.query_row(
        "select body from job_blob where digest = ?1",
        [digest],
        |r| r.get(0),
    )
    .map_err(|e| match e {
        // the job's row is bad, the file is not
        urdr::SqliteError::QueryReturnedNoRows => {
            villa::Error::invalid(format!("its value {digest} is not in `job_blob`"))
        }
        e => db(e),
    })
}

/// The list of DIGEST, read from C once.
fn list_of(
    c: &urdr::Connection,
    digest: &str,
    cache: &mut Lists,
) -> villa::Result<Arc<Vec<forseti::ArtifactUse>>> {
    if let Some(list) = cache.get(digest) {
        return Ok(list.clone());
    }
    let list: Arc<Vec<forseti::ArtifactUse>> = Arc::new(decode(&kept(c, digest)?)?);
    cache.insert(digest.to_string(), list.clone());
    Ok(list)
}

/// The digest that the reference at PATH of V names, and the reference replaced by an empty list; none when there is no
/// reference there.
fn take_ref(v: &mut Value, path: &[&str]) -> Option<String> {
    let slot = at_mut(v, path)?;
    let digest = slot.get(KEY)?.as_str()?.to_string();
    *slot = Value::Array(vec![]);
    Some(digest)
}

/// The job that BODY is, its references read from C (CACHE: the lists read so far). The lists of its spec and its pack
/// are the cache's own `Arc`s: the same list is one list in memory for every job and both places. A body that is no job,
/// or that names a list that is not kept, is [`villa::Kind::Invalid`]; a file that cannot be read is not.
pub fn decode_job(c: &urdr::Connection, body: &str, cache: &mut Lists) -> villa::Result<Job> {
    let (mut job, spec, pack) = decode_refs(c, body)?;
    if let Some(d) = spec {
        job.spec.artifacts = list_of(c, &d, cache)?;
    }
    if let (Some(d), Some(p)) = (pack, job.place.pack.as_mut()) {
        p.artifacts = list_of(c, &d, cache)?;
    }
    Ok(job)
}

/// [`decode_job`] for a reader that shows no artifact list: a list that `job_blob` keeps for its spec or its pack is
/// not read, and is empty. Such a job is never written back.
pub fn decode_job_bare(c: &urdr::Connection, body: &str) -> villa::Result<Job> {
    Ok(decode_refs(c, body)?.0)
}

/// The job that BODY is but its artifact lists, with the digests of the lists of its spec and its pack.
fn decode_refs(
    c: &urdr::Connection,
    body: &str,
) -> villa::Result<(Job, Option<String>, Option<String>)> {
    let mut v: Value = decode(body)?;
    let spec = take_ref(&mut v, PATHS[0]);
    let pack = take_ref(&mut v, PATHS[1]);
    // what is left is made whole as it was: the values, and a start's copy of a list (a row of before it went)
    join(&mut v, &mut |digest| decode(&kept(c, digest)?))?;
    put_back(&mut v);
    let job: Job = serde_json::from_value(v).map_err(bad_row)?;
    Ok((job, spec, pack))
}

/// The statement that keeps a list by its digest: a list there is the same list.
pub const KEEP: &str = "insert or ignore into job_blob(digest, body) values (?1, ?2)";

/// What [`sweep`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Swept {
    /// How many lists went.
    Gone(usize),
    /// The body of this job does not parse, so the lists it needs are not known: every list stays.
    Kept { unread: String },
}

/// The statement of [`sweep`]: the digests that the jobs name at the places of [`PATHS`], those that the test rows and
/// the check records name ([`super::testrows`]), and the name lists that the named lists of lists name.
fn sweep_sql() -> String {
    let mut named: Vec<String> = PATHS
        .iter()
        .chain(&VALUES)
        .map(|path| {
            let steps: String = path.iter().map(|k| format!(".\"{k}\"")).collect();
            format!("select json_extract(body, '${steps}.\"{KEY}\"') from job")
        })
        .collect();
    let rows = [
        "select json_extract(rows, '$.names') as digest from job_tests",
        "select json_extract(s.value, '$.rows.names') from job_check, json_each(job_check.ended, '$.stages') s \
         where ended is not null",
        "select json_extract(r.value, '$.rows.names') from job_check, json_each(job_check.rec, '$.reused') r",
    ];
    named.extend(rows.iter().map(|q| q.to_string()));
    format!(
        "with lists(digest) as ({}), \
         named(digest) as ({} union all select e.value from job_blob b, json_each(b.body) e \
             where b.digest in (select digest from lists)) \
         delete from job_blob where digest not in (select digest from named where digest is not null)",
        rows.join(" union all "),
        named.join(" union all ")
    )
}

/// The lists no job, test row or check record refers to any more are deleted. One row whose JSON does not parse keeps
/// them all: which it needs is not known, and the read of it would fail the batch and end the store.
pub fn sweep(c: &urdr::Connection) -> urdr::Result<Swept> {
    let unread: Option<String> = c.query_row(
        "select min(id) from (select id from job where not json_valid(body) \
         union all select job from job_tests where not json_valid(rows) \
         union all select id from job_check where not json_valid(rec) \
         union all select id from job_check where ended is not null and not json_valid(ended))",
        [],
        |r| r.get(0),
    )?;
    if let Some(unread) = unread {
        return Ok(Swept::Kept { unread });
    }
    Ok(Swept::Gone(c.execute(&sweep_sql(), [])?))
}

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
    use crate::runners::job::store::{Store, row_op};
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
        j.spec.artifacts = big(n).into();
        j.place.pack = Some(crate::runners::check::PackJob {
            artifacts: j.spec.artifacts.clone(),
            ..Default::default()
        });
        j.shared_why = Some(id.to_string());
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
        let mut whole = serde_json::to_value(&j).unwrap();
        // the third place is in the rows of a build whose start request held its placement too
        whole["pending"] = json!({"place": {"pack": {"artifacts": j.spec.artifacts}}});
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
            s.flush(b, forseti::sizing::StoreBounds::default().ask_bound());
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

    // [D] tmpfs file (job record design): a row that an older hub wrote holds the pack of its ended job: a restart drops
    // it from the memory and keeps the stage name and the compile word
    #[test]
    fn a_restart_drops_the_pack_of_an_ended_row_of_before() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let mut s = store(b, dir.path());
            s.enter(job("xa", &[]), None, &ctx(100)).unwrap();
            let stop = super::super::phase::Stop {
                by: "you".into(),
                at: 101,
            };
            s.apply("xa", super::super::transition::Event::Stop(stop), &ctx(101))
                .unwrap();
            let mut old = s.record("xa").unwrap();
            old.place.pack = Some(crate::runners::check::PackJob {
                stage: "clippy".into(),
                compiles: "w".into(),
                ..Default::default()
            });
            let (body, _) = encode_job(&old).unwrap();
            s.write_rows(row_op(move |tx| {
                tx.execute("update job set body = ?1 where id = 'xa'", [&body])
                    .map_err(db)?;
                Ok(())
            }))
            .unwrap();
            s.seal();
            s.flush(b, forseti::sizing::StoreBounds::default().ask_bound());
            drop(s);
            let again = reload(b, dir.path());
            let j = again.record("xa").unwrap();
            assert_eq!(j.place.pack, None, "the pack left the memory");
            assert_eq!((j.stage_name(), j.compiles()), (Some("clippy"), "w"));
        })
        .unwrap();
    }

    // [D] (job record design) an ended job holds no pack, in the memory and in its row: its stage name and compile word
    // stay, also after a restart
    #[test]
    fn a_job_at_its_end_drops_its_pack_and_keeps_its_two_words() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let mut s = store(b, dir.path());
            let mut j = with_list("xa", 40);
            if let Some(p) = j.place.pack.as_mut() {
                p.stage = "clippy".into();
                p.compiles = "w".into();
            }
            s.enter(j, None, &ctx(100)).unwrap();
            let at = placed(super::super::phase::Site::Runner("r1".into()), 1, 101);
            s.apply("xa", at, &ctx(101)).unwrap();
            s.apply("xa", super::super::transition::Event::Accepted, &ctx(102))
                .unwrap();
            let ev = super::super::transition::Event::verdict(forseti::Verdict::Pass);
            s.apply("xa", ev, &ctx(103)).unwrap();
            let check = |j: Job| {
                assert!(j.phase.ended().is_some());
                assert_eq!(j.place.pack, None);
                assert_eq!((j.stage_name(), j.compiles()), (Some("clippy"), "w"));
            };
            check(s.record("xa").unwrap());
            s.seal();
            s.flush(b, forseti::sizing::StoreBounds::default().ask_bound());
            drop(s);
            check(reload(b, dir.path()).record("xa").unwrap());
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
            s.flush(b, forseti::sizing::StoreBounds::default().ask_bound());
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
            s.flush(b, forseti::sizing::StoreBounds::default().ask_bound());
            assert!(
                rows(&s, "select min(length(body)) from job") > 8192,
                "the old form is whole"
            );
            s.write_rows(super::super::store::row_op(move |tx| {
                rewrite(tx).map_err(|e| villa::Error::io(e.to_string()))
            }))
            .unwrap();
            s.seal();
            s.flush(b, forseti::sizing::StoreBounds::default().ask_bound());
            assert_eq!(rows(&s, "select count(*) from job"), 2, "no row dropped");
            assert_eq!(rows(&s, "select count(*) from job_blob"), 1);
            assert!(rows(&s, "select max(length(body)) from job") < 8192);
            drop(s);
            let again = reload(b, dir.path());
            assert_eq!(again.jobs(), jobs, "the same jobs in the same states");
        })
        .unwrap();
    }

    /// This process's resident memory, KiB.
    fn rss_kib(b: &saman::Blocking) -> u64 {
        let status = eitri::read_string(
            b,
            std::path::Path::new(&format!("/proc/{}/status", std::process::id())),
            1 << 16,
        )
        .unwrap();
        let line = status.lines().find(|l| l.starts_with("VmRSS:")).unwrap();
        line.split_whitespace().nth(1).unwrap().parse().unwrap()
    }

    // [D] tmpfs file (audit finding 7, the hub's memory): a hub that starts again over 120 jobs of one check, 118 of them
    // ended, holds the check's list once for every job, in the spec and in the pack, and the ended jobs apart from the map
    // that every turn copies. Before: each job held its own copies of the list (about 160 KB each here); the resident memory of
    // the load is the bench: the named bound is far under the copies' size.
    #[test]
    fn a_restart_holds_one_list_for_all_its_jobs_and_the_ended_ones_apart_from_the_live_map() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let mut s = store(b, dir.path());
            // one list in memory for the writing (a clone of a job shares its lists), so the baseline below is steady
            let template = with_list("x", 200);
            for i in 0..120 {
                let mut j = template.clone();
                j.id = format!("x{i:03}");
                s.enter(j, None, &ctx(100)).unwrap();
            }
            for i in 0..118 {
                let stop = super::super::phase::Stop {
                    by: "you".into(),
                    at: 101,
                };
                s.apply(
                    &format!("x{i:03}"),
                    super::super::transition::Event::Stop(stop),
                    &ctx(101),
                )
                .unwrap();
            }
            assert_eq!(s.held(), (2, 118), "the ended jobs are not in the live map");
            assert_eq!(s.snapshot().len(), 2, "a batch's snapshot is the live map");
            assert_eq!(s.jobs().len(), 120, "every job is still the store's");
            assert!(s.get("x000").unwrap().phase.ended().is_some());
            s.seal();
            s.flush(b, forseti::sizing::StoreBounds::default().ask_bound());
            drop(s);
            drop(template);
            let before = rss_kib(b);
            let again = reload(b, dir.path());
            let grown = rss_kib(b).saturating_sub(before);
            assert_eq!(again.held(), (2, 118), "a restart splits them the same way");
            let all = again.all_arcs();
            assert_eq!(all.len(), 120);
            assert!(
                all.iter()
                    .all(|j| Arc::ptr_eq(&j.spec.artifacts, &all[0].spec.artifacts)),
                "one list for every job"
            );
            assert!(
                all.iter().filter(|j| j.phase.ended().is_none()).all(|j| j
                    .place
                    .pack
                    .as_ref()
                    .is_some_and(|p| Arc::ptr_eq(&p.artifacts, &j.spec.artifacts))),
                "the spec and the pack share it"
            );
            assert!(
                grown < 8 * 1024,
                "the load of 120 jobs grew the resident memory by {grown} KiB: one list is about 80 KiB, a copy per job over 19 MiB"
            );
        })
        .unwrap();
    }

    // [D] tmpfs file (the hub's memory): 40 ended jobs, each with its own list, hold the lists packed; a record read gives
    // the list back as it was, also after a restart, and a prune takes the bytes back
    #[test]
    fn ended_jobs_hold_their_own_lists_packed_and_give_them_back() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let mut s = store(b, dir.path());
            let mut want = Vec::new();
            for i in 0..40 {
                let mut j = with_list(&format!("x{i:02}"), 200);
                for a in std::sync::Arc::make_mut(&mut j.spec.artifacts) {
                    a.name = format!("{i}-{}", a.name);
                }
                j.place.pack = None;
                want.push((*j.spec.artifacts).clone());
                s.enter(j, None, &ctx(100)).unwrap();
                let stop = super::super::phase::Stop {
                    by: "you".into(),
                    at: 101,
                };
                s.apply(
                    &format!("x{i:02}"),
                    super::super::transition::Event::Stop(stop),
                    &ctx(101),
                )
                .unwrap();
            }
            let raw: usize = want
                .iter()
                .map(|l| serde_json::to_string(l).unwrap().len())
                .sum();
            let same = |s: &Store| {
                for (i, list) in want.iter().enumerate() {
                    let j = s.record(&format!("x{i:02}")).unwrap();
                    assert_eq!(*j.spec.artifacts, *list, "the list of job {i}");
                }
            };
            let held = super::super::listed::artifact_list_bytes() as usize;
            assert!(
                held > 0 && held < raw / 3,
                "{held} bytes held for lists of {raw} bytes"
            );
            same(&s);
            s.seal();
            s.flush(b, forseti::sizing::StoreBounds::default().ask_bound());
            drop(s);
            let mut again = reload(b, dir.path());
            same(&again);
            again.prune(200).unwrap();
            assert_eq!(super::super::listed::artifact_list_bytes(), 0);
        })
        .unwrap();
    }

    // [D] tmpfs file: the readers that cannot ask the owner see the ended jobs too, as the batch that ended them is
    // acknowledged; an ended job that is pruned leaves them
    #[test]
    fn the_views_hold_the_ended_jobs_from_their_acknowledged_batch_and_prune_drops_them() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let mut s = store(b, dir.path());
            s.enter(with_list("xa", 40), None, &ctx(100)).unwrap();
            s.enter(with_list("xb", 40), None, &ctx(100)).unwrap();
            s.seal();
            s.flush(b, forseti::sizing::StoreBounds::default().ask_bound());
            let views = s.views();
            let ids = |acked: bool| -> Vec<String> {
                saman::lock(&views)
                    .jobs(acked)
                    .into_iter()
                    .map(|j| j.id.clone())
                    .collect()
            };
            assert_eq!(ids(true), ["xa", "xb"]);
            let stop = super::super::phase::Stop {
                by: "you".into(),
                at: 101,
            };
            s.apply("xa", super::super::transition::Event::Stop(stop), &ctx(101))
                .unwrap();
            // decided, not yet acknowledged by the writer: the owner's view shows it ended, the acknowledged one has it live
            assert_eq!(ids(false), ["xa", "xb"]);
            s.flush(b, forseti::sizing::StoreBounds::default().ask_bound());
            let acked = saman::lock(&views).jobs(true);
            assert_eq!(acked.len(), 2);
            assert!(
                acked
                    .iter()
                    .any(|j| j.id == "xa" && j.phase.ended().is_some())
            );
            assert_eq!(s.prune(200).unwrap(), 1);
            s.flush(b, forseti::sizing::StoreBounds::default().ask_bound());
            assert_eq!(ids(false), ["xb"]);
            assert_eq!(ids(true), ["xb"]);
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
            s.flush(b, forseti::sizing::StoreBounds::default().ask_bound());
            assert_eq!(rows(&s, "select count(*) from job_blob"), 2);
            let sweep_after = |id: &'static str| {
                super::super::store::row_op(move |tx| {
                    tx.execute("delete from job where id = ?1", [id])
                        .map_err(db)?;
                    sweep(tx).map_err(db)?;
                    Ok(())
                })
            };
            s.write_rows(sweep_after("xa")).unwrap();
            s.seal();
            s.flush(b, forseti::sizing::StoreBounds::default().ask_bound());
            assert_eq!(
                rows(&s, "select count(*) from job_blob"),
                1,
                "xb's list stays"
            );
        })
        .unwrap();
    }

    /// A fresh `jobs.db` with the lists DIGESTS and one job for each of BODIES.
    fn swept_db(b: &saman::Blocking, dir: &std::path::Path, bodies: &[String]) -> urdr::Connection {
        let (store, _h) = crate::jobs_db::open(b, dir).unwrap();
        store.shutdown();
        let c = urdr::open_fixture(&dir.join("jobs.db")).unwrap();
        for (i, body) in bodies.iter().enumerate() {
            c.execute(
                "insert into job(id, phase, body) values (?1, 'ready', ?2)",
                (format!("x{i}"), body),
            )
            .unwrap();
        }
        c
    }

    fn left(c: &urdr::Connection) -> Vec<String> {
        c.prepare("select digest from job_blob order by digest")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    // [D] tmpfs file: the sweep reads the jobs once, not once for each list (jobs.db's writer stood still for 10 s in it at
    // each start of the hub)
    #[test]
    fn the_sweep_reads_the_jobs_once_not_once_for_each_list() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let c = swept_db(b, dir.path(), &[]);
            let plan: Vec<String> = c
                .prepare(&format!("explain query plan {}", sweep_sql()))
                .unwrap()
                .query_map([], |r| r.get(3))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            assert!(!plan.is_empty());
            assert!(!plan.iter().any(|p| p.contains("CORRELATED")), "{plan:#?}");
        })
        .unwrap();
    }

    // [D] tmpfs file: a list that a job names at only one of the places of `PATHS` stays, whichever place it is; one that no
    // job names goes
    #[test]
    fn a_sweep_keeps_a_list_named_at_any_one_place() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let bodies: Vec<String> = PATHS
                .iter()
                .enumerate()
                .map(|(i, path)| {
                    let named = json!({ KEY: format!("digest{i}") });
                    path.iter()
                        .rev()
                        .fold(named, |inner, k| json!({ *k: inner }))
                        .to_string()
                })
                .collect();
            let c = swept_db(b, dir.path(), &bodies);
            for d in ["digest0", "digest1", "digest2", "orphan"] {
                c.execute(KEEP, (d, "[]")).unwrap();
            }
            assert_eq!(sweep(&c).unwrap(), Swept::Gone(1));
            assert_eq!(left(&c), ["digest0", "digest1", "digest2"]);
        })
        .unwrap();
    }

    // [D] tmpfs file: one job's body does not parse, so the lists it needs are not known: no list goes, the sweep says which
    // job it is, and the store's prune with it does not end the store
    #[test]
    fn a_body_that_does_not_parse_keeps_every_list_and_the_store() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let mut s = store(b, dir.path());
            s.enter(with_list("xa", 40), None, &ctx(100)).unwrap();
            s.write_rows(super::super::store::row_op(|tx| {
                tx.execute(KEEP, ("orphan", "[]")).map_err(db)?;
                tx.execute(
                    "insert into job(id, phase, body) values ('xbad', 'ready', '{\"spec\":{\"artifacts\"')",
                    [],
                )
                .map_err(db)?;
                Ok(())
            }))
            .unwrap();
            assert_eq!(s.prune(1).unwrap(), 0);
            s.seal();
            s.flush(b, forseti::sizing::StoreBounds::default().ask_bound());
            assert_eq!(s.failure(), None, "the store goes on");
            assert_eq!(s.read_sync(|c| left(c).len()), 2, "no list went");
            assert_eq!(
                s.read_sync(|c| sweep(c).map_err(|e| e.to_string())),
                Ok(Swept::Kept {
                    unread: "xbad".into()
                })
            );
        })
        .unwrap();
    }
}
