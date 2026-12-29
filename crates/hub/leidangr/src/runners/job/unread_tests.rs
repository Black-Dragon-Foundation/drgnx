//! test-pattern: pure (D): the store on a file of its own, one row damaged by a write of the test, then the file read again
//! as a restarted hub reads it. A job whose rows cannot be read is set aside: the others load, its rows stay, and the store
//! says why.

use super::store::{Store, row_op};
use super::testkit::*;

/// The store on DIR with the jobs xa, xbad and xc, after SQL.
fn damaged(b: &saman::Blocking, dir: &std::path::Path, sql: &'static str) {
    let mut s = store(b, dir);
    for id in ["xa", "xbad", "xc"] {
        s.enter(job(id, &[]), None, &ctx(100)).unwrap();
    }
    s.write_rows(row_op(move |c| {
        c.execute_batch(sql).map_err(super::store::db)
    }))
    .unwrap();
    assert_eq!(s.failure(), None, "the damage is written");
}

/// The store of DIR as a restarted hub opens it.
fn again(b: &saman::Blocking, dir: &std::path::Path) -> Store {
    match Store::open(b, &dir.join("jobs.db")) {
        Ok(s) => s,
        Err(e) => panic!("one bad row stopped the load of the store: {}", e.message()),
    }
}

/// How many rows SQL counts.
fn count(s: &Store, sql: &'static str) -> i64 {
    s.read_sync(move |c| c.query_row(sql, [], |r| r.get(0)).unwrap())
}

/// Each way a job's rows can be bad, and what its reason names.
const DAMAGE: [(&str, &str); 8] = [
    (
        "update job set body = '{\"spec\":{' where id = 'xbad'",
        "job",
    ),
    ("update job set body = '{}' where id = 'xbad'", "job"),
    (
        "update job set body = cast(x'ff7b' as text) where id = 'xbad'",
        "job",
    ),
    (
        "update job set body = json_set(body, '$.spec.artifacts', json('{\"$blob\":\"gone\"}')) where id = 'xbad'",
        "gone",
    ),
    (
        "insert or replace into job_units(job, body) values ('xbad', '{')",
        "job_units",
    ),
    (
        "insert or replace into job_input(job, body) values ('xbad', '{')",
        "job_input",
    ),
    (
        "insert or replace into job_listing(job, stage, tree, body) values ('xbad', 's', 't', '{')",
        "job_listing",
    ),
    (
        "insert or replace into attempt(job, n, body) values ('xbad', 1, '{')",
        "attempt",
    ),
];

// [D] pure: whatever row of one job is bad, the other jobs load, and the store says which job it left out and why
#[test]
fn a_job_with_a_bad_row_is_set_aside_and_the_others_load() {
    saman::entry(|b| {
        for (sql, named) in DAMAGE {
            let dir = tempfile::tempdir().unwrap();
            damaged(b, dir.path(), sql);
            let mut s = again(b, dir.path());
            assert!(s.get("xa").is_some() && s.get("xc").is_some(), "{sql}");
            assert_eq!(s.get("xbad"), None, "{sql}");
            let why = s.unread("xbad").unwrap_or_default();
            assert!(why.contains(named), "{sql}: {why:?} does not name {named}");
            assert_eq!(s.unread("xa"), None, "{sql}");
            assert!(
                s.attempt_rows().iter().all(|(job, _, _)| job != "xbad"),
                "{sql}: no attempt of it is restored"
            );
        }
    })
    .unwrap();
}

// [D] pure: the bad row is kept as it is for a look: a retention that takes every old job leaves it and its other rows, and
// a job of the same id does not write over it
#[test]
fn a_bad_row_is_never_deleted_or_written_over() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        damaged(
            b,
            dir.path(),
            "update job set phase = 'ended', ended_at = 1, body = '{' where id = 'xbad'",
        );
        let mut s = again(b, dir.path());
        s.prune(1_000_000).unwrap();
        let kept = "select count(*) from job where id = 'xbad' and body = '{'";
        assert_eq!(count(&s, kept), 1, "the retention deleted it");
        assert!(
            count(&s, "select count(*) from job_event where job = 'xbad'") > 0,
            "the retention deleted its history"
        );
        let e = s
            .enter(job("xbad", &[]), None, &ctx(200))
            .expect_err("a new job of the id of a bad row");
        assert!(e.message().contains("cannot be read"), "{}", e.message());
        assert_eq!(count(&s, kept), 1, "a new job wrote over it");
        let e = s
            .enter(job("xd", &["xbad"]), None, &ctx(200))
            .expect_err("a job that needs it");
        assert!(e.message().contains("cannot be read"), "{}", e.message());
    })
    .unwrap();
}

// [D] pure: one line in the log for each start, with the job and the reason; the retention's sweep does not say it again
#[test]
fn a_bad_row_is_one_warning_of_a_start() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        damaged(b, dir.path(), "update job set body = '{' where id = 'xbad'");
        let log = annall::daily::capture();
        let mut s = again(b, dir.path());
        s.prune(1).unwrap();
        s.prune(2).unwrap();
        let said = String::from_utf8(saman::lock(&log).clone()).unwrap();
        let lines: Vec<&str> = said
            .lines()
            .filter(|l| l.contains("WARN") && l.contains("xbad"))
            .collect();
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].contains("cannot be read"), "{lines:?}");
    })
    .unwrap();
}

// [D] pure: a file that SQLite cannot read is no bad row: the load fails, so no hub starts with jobs missing
#[test]
fn a_table_that_cannot_be_read_still_fails_the_load() {
    saman::entry(|b| {
        for sql in [
            "update job set body = json_set(body, '$.spec.artifacts', json('{\"$blob\":\"d\"}')) where id = 'xbad'; \
             drop table job_blob",
            "drop table job_units",
        ] {
            let dir = tempfile::tempdir().unwrap();
            damaged(b, dir.path(), sql);
            assert!(
                Store::open(b, &dir.path().join("jobs.db")).is_err(),
                "{sql}"
            );
        }
    })
    .unwrap();
}
