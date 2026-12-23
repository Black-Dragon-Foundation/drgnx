//! test-pattern: pure (D): the store on a file of its own, rows of the tables that are no job's damaged by a write of the
//! test, then the file read again as a restarted hub reads it. A bad row never stops the load: the hub uses the safe
//! value, the row stays in the file, and the log names its table and key once. The start's own numbers are the
//! exception: without them the runners do not start.

use super::super::artifact::{Variant, store as astore};
use super::super::fitness::Fitness;
use super::super::health::Health;
use super::phase::Site;
use super::publish::Cmd;
use super::store::{Store, db, row_op};
use super::testkit::*;
use super::transition::Event;
use forseti::{JobTrust, Verdict};

/// SQL run on the store S, which commits it.
fn harm(s: &mut Store, sql: &'static str) {
    s.write_rows(row_op(move |c| c.execute_batch(sql).map_err(db)))
        .unwrap();
    assert_eq!(s.failure(), None, "the damage is written");
}

/// The store of DIR as a restarted hub opens it.
fn again(b: &saman::Blocking, dir: &std::path::Path) -> Store {
    match Store::open(b, &dir.join("jobs.db")) {
        Ok(s) => s,
        Err(e) => panic!("a bad row stopped the load of the store: {}", e.message()),
    }
}

/// How many rows SQL counts.
fn count(s: &Store, sql: &'static str) -> i64 {
    s.read_sync(move |c| c.query_row(sql, [], |r| r.get(0)).unwrap())
}

/// The artifact row of project p's key KEY, the gate's, with the user's pin or none.
fn artifact(key: &str, pinned: bool) -> astore::ArtifactRow {
    astore::ArtifactRow {
        project: "p".into(),
        key: key.into(),
        variant: Variant::Gate,
        kind: "command".into(),
        use_: "ro".into(),
        digest: None,
        bytes: 0,
        cost_s: 0.0,
        trust: JobTrust::Public,
        pins: pinned.then(|| "user".to_string()).into_iter().collect(),
        last_used: 100,
    }
}

// [D] pure: the numbers a start counts on from are not guessed: a start from 0 would take an old version of a job for a new
// one. The runners do not start; the reason names the table, the key and the value, and says what a person can do
#[test]
fn a_start_number_that_is_no_number_stops_the_start_with_the_way_back() {
    saman::entry(|b| {
        for (sql, table, key, value) in [
            (
                "update meta set value = 'x7' where key = 'epoch'",
                "meta",
                "epoch",
                "x7",
            ),
            (
                "update meta set value = '-1' where key = 'epoch'",
                "meta",
                "epoch",
                "-1",
            ),
            (
                "update version set value = 'x8' where store = 'jobs'",
                "version",
                "jobs",
                "x8",
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            {
                let mut s = store(b, dir.path());
                s.enter(job("xa", &[]), None, &ctx(100)).unwrap();
                harm(&mut s, sql);
            }
            let e = match Store::open(b, &dir.path().join("jobs.db")) {
                Ok(s) => panic!("{sql}: started at epoch {}", s.epoch()),
                Err(e) => e.message().to_string(),
            };
            for word in [table, key, value, "update --back", "store restore jobs.db"] {
                assert!(e.contains(word), "{sql}: {e:?} does not say {word:?}");
            }
        }
    })
    .unwrap();
}

// [D] pure: the same through the store thread, as the hub opens the file: the open ends with the reason. An open that waits
// for the start of a store that ended would hold the hub's own start, and nobody would hear why
#[test]
fn a_start_that_fails_on_the_store_thread_ends_the_open_with_its_reason() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        harm(
            &mut store(b, dir.path()),
            "update meta set value = 'x7' where key = 'epoch'",
        );
        let path = dir.path().join("jobs.db");
        let (tx, rx) = std::sync::mpsc::channel();
        // not joined: with the fault the thread waits for ever, and the bound below fails the test
        let open = saman::spawn_thread("leidangr-test-open", move |b| {
            let e = Store::open_writer(b, &path)
                .err()
                .map(|e| e.message().to_string());
            saman::delivered(tx.send(e), "test: the open's end");
        });
        assert!(open.is_ok(), "the thread starts");
        let e = saman::recv_timeout(b, &rx, std::time::Duration::from_secs(20))
            .expect("the open ends")
            .expect("the open is refused");
        for word in ["meta", "epoch", "x7", "update --back"] {
            assert!(e.contains(word), "{e:?} does not say {word:?}");
        }
    })
    .unwrap();
}

// [D] pure: an open that is refused ends its store itself: the log has no line of a thread that nobody ended, and the file
// can be opened again at once
#[test]
fn a_refused_start_ends_its_store_thread() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        harm(
            &mut store(b, dir.path()),
            "update meta set value = 'x7' where key = 'epoch'",
        );
        let path = dir.path().join("jobs.db");
        let log = annall::daily::capture();
        for _ in 0..2 {
            let e = Store::open_writer(b, &path).err().expect("refused");
            assert!(e.message().contains("epoch"), "{e:?}");
        }
        let text = String::from_utf8_lossy(&saman::lock(&log)).to_string();
        assert!(!text.contains("dropped without its end"), "{text}");
    })
    .unwrap();
}

// [D] pure: a kept answer that cannot be read: the command was made, so its repeat is refused with the reason and never
// carried out a second time; another command goes through
#[test]
fn a_repeat_of_a_command_whose_answer_is_lost_is_refused() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let place = || placed(Site::Runner("r1".into()), 1, 110);
        let cmd = Cmd {
            actor: "u",
            req: "r1",
        };
        {
            let mut s = store(b, dir.path());
            s.enter(job("xa", &[]), None, &ctx(100)).unwrap();
            s.enter(job("xb", &[]), None, &ctx(100)).unwrap();
            s.apply_as(&cmd, "xa", None, place(), &ctx(110)).unwrap();
            harm(&mut s, "update req set body = '{' where req = 'r1'");
        }
        let mut s = again(b, dir.path());
        // XB may be placed, so only the kept command can refuse it
        let e = s
            .apply_as(&cmd, "xb", None, place(), &ctx(120))
            .expect_err("a second run of a command that was made");
        assert!(
            e.message().contains("cannot be read") && e.message().contains("r1"),
            "{}",
            e.message()
        );
        let next = Cmd {
            actor: "u",
            req: "r2",
        };
        s.apply_as(&next, "xb", None, place(), &ctx(121)).unwrap();
        assert_eq!(count(&s, "select count(*) from req where body = '{'"), 1);
    })
    .unwrap();
}

// [D] pure: a runner whose health cannot be read is unproven, so it gets no job before its check passes; the others keep
// theirs
#[test]
fn a_runner_whose_health_is_lost_is_unproven() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let well = Fitness::with_health(Health::Healthy { at: 5 });
        {
            let mut s = store(b, dir.path());
            s.set_fitness("r1", Some(&well)).unwrap();
            s.set_fitness("r2", Some(&well)).unwrap();
            harm(
                &mut s,
                "update runner_health set fitness = '{' where name = 'r1'",
            );
        }
        let s = again(b, dir.path());
        assert_eq!(s.fitness("r1"), Fitness::default());
        assert_eq!(s.fitness("r2"), well);
    })
    .unwrap();
}

// [D] pure: each column of an artifact is read alone. Pins that cannot be read keep it (the user's pin, which the user can
// take away), a trust that cannot be read is the strictest, and the rest of the row stays
#[test]
fn an_artifact_with_a_bad_column_is_kept_and_trusted_least() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        {
            let mut s = store(b, dir.path());
            for k in ["pins", "trust", "variant", "well"] {
                astore::ensure(&mut s, &artifact(k, false)).unwrap();
            }
            harm(
                &mut s,
                "update artifact set pins = '{' where key = 'pins'; \
                 update artifact set trust = 'x' where key = 'trust'; \
                 update artifact set variant = 'x' where key = 'variant'",
            );
        }
        let mut s = again(b, dir.path());
        let row = |s: &Store, k: &str| astore::row(s, "p", k, Variant::Gate);
        let pins = row(&s, "pins").expect("the row stays");
        assert!(pins.pins.contains("user"), "{pins:?}");
        assert_eq!(pins.trust, JobTrust::Public, "its trust can be read");
        let trust = row(&s, "trust").expect("the row stays");
        assert_eq!(trust.trust, JobTrust::PrivateKeys);
        assert!(trust.pins.is_empty(), "its pins can be read");
        assert_eq!(row(&s, "variant"), None);
        assert_eq!(row(&s, "well"), Some(artifact("well", false)));
        // the user takes the pin away: the row can be read again
        astore::pin(&mut s, "p", "pins", Variant::Gate, "user", false).unwrap();
        drop(s);
        let s = again(b, dir.path());
        assert!(row(&s, "pins").unwrap().pins.is_empty());
    })
    .unwrap();
}

// [D] pure: an open check whose record cannot be read ends no batch: the end of a job commits, and the other checks go on
#[test]
fn an_open_check_with_a_bad_record_does_not_stop_the_writer() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        {
            let mut s = store(b, dir.path());
            s.enter(job("xa", &[]), None, &ctx(100)).unwrap();
            harm(
                &mut s,
                "insert into job_check(id, seq, rec, ended) values ('cbad', 1, '{', null)",
            );
        }
        let mut s = again(b, dir.path());
        s.apply("xa", placed(Site::Local, 1, 101), &ctx(101))
            .unwrap();
        s.apply("xa", Event::verdict(Verdict::Pass), &ctx(110))
            .unwrap();
        assert_eq!(s.failure(), None, "one bad check stopped the store");
        assert_eq!(
            count(
                &s,
                "select count(*) from job where id = 'xa' and phase = 'ended'"
            ),
            1
        );
    })
    .unwrap();
}

// [D] pure: whatever table a bad row is in, the store loads, the row stays, and one warning of the start names the table and
// the key
#[test]
fn a_bad_row_of_any_table_is_one_warning_and_stays() {
    const ROWS: [(&str, &str, &str); 10] = [
        (
            "req",
            "u/bad-req",
            "insert into req(store, actor, req, body, at) values ('jobs', 'u', 'bad-req', '{', 100)",
        ),
        (
            "runner_health",
            "bad-runner",
            "insert into runner_health(name, fitness) values ('bad-runner', '{')",
        ),
        (
            "runner_allow",
            "p/host",
            "insert into runner_allow(project, class, body) values ('p', 'host', '{')",
        ),
        (
            "artifact",
            "p/bad-pins/gate",
            "insert into artifact(project, key, variant, kind, use, trust, pins) \
             values ('p', 'bad-pins', 'gate', 'command', 'ro', 'x', '{')",
        ),
        (
            "artifact",
            "p/bad-variant/x",
            "insert into artifact(project, key, variant, kind, use, trust) \
             values ('p', 'bad-variant', 'x', 'command', 'ro', 'public')",
        ),
        (
            "artifact_copy",
            "p/bad-copy/gate/r1",
            "insert into artifact_copy(project, key, variant, machine, body) \
             values ('p', 'bad-copy', 'gate', 'r1', '{')",
        ),
        (
            "outbox",
            "check-ended",
            "insert into outbox(store, kind, payload, delivery, at) \
             values ('jobs', 'check-ended', '{', 'at_least_once', 100)",
        ),
        (
            "job_check",
            "bad-check",
            "insert into job_check(id, seq, rec, ended) values ('bad-check', 1, '{', '{'); \
             insert into outbox(store, kind, payload, delivery, at) \
             values ('jobs', 'check-ended', '\"bad-check\"', 'at_least_once', 100)",
        ),
        (
            "job_check",
            "open-check",
            "insert into job_check(id, seq, rec, ended) values ('open-check', 2, '{', null)",
        ),
        (
            "outbox",
            "cancel",
            "insert into outbox(store, kind, payload, delivery, at) \
             values ('jobs', 'cancel', '{', 'at_least_once', 100)",
        ),
    ];
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        {
            let mut s = store(b, dir.path());
            for (_, _, sql) in ROWS {
                harm(&mut s, sql);
            }
        }
        let log = annall::daily::capture();
        let mut s = again(b, dir.path());
        s.replay();
        let said = String::from_utf8(saman::lock(&log).clone()).unwrap();
        for (table, key, _) in ROWS {
            let lines: Vec<&str> = said
                .lines()
                .filter(|l| {
                    l.contains("WARN") && l.contains(&format!("`{table}`")) && l.contains(key)
                })
                .collect();
            assert_eq!(lines.len(), 1, "{table} {key}: {lines:?} of {said}");
        }
        for sql in [
            "select count(*) from req where body = '{'",
            "select count(*) from runner_health where fitness = '{'",
            "select count(*) from runner_allow where body = '{'",
            "select count(*) from artifact where pins = '{'",
            "select count(*) from artifact where variant = 'x'",
            "select count(*) from artifact_copy where body = '{'",
            "select count(*) from job_check where rec = '{' and ended is null",
            "select count(*) from job_check where rec = '{' and ended = '{'",
        ] {
            assert_eq!(count(&s, sql), 1, "{sql}");
        }
    })
    .unwrap();
}

// [D] pure: a table that is gone is the file's error, not a row's: the load fails
#[test]
fn a_missing_table_still_fails_the_load() {
    saman::entry(|b| {
        for sql in [
            "drop table runner_health",
            "drop table runner_allow",
            "drop table artifact",
            "drop table artifact_copy",
            "drop table job_check",
        ] {
            let dir = tempfile::tempdir().unwrap();
            harm(&mut store(b, dir.path()), sql);
            assert!(
                Store::open(b, &dir.path().join("jobs.db")).is_err(),
                "{sql}"
            );
        }
    })
    .unwrap();
}
