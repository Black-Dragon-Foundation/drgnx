//! Retention of `jobs.db` (hub supervisor design, "S4"): the tables that grow beside the jobs. The queue's owner runs
//! [`Store::retain`] once a day ([`next_run`]), and at its first tick when the last whole run, whose time the file keeps,
//! is a day old; the bounds are settings, read at each run ([`Bounds`]).
//!
//! One run is one row operation on the job store's writer, so it is one transaction: [`run`] over the writer's
//! connection. It removes, by table:
//! - `outbox` and `req`: the acknowledged and lost effects and the kept outcomes older than their days; a pending effect
//!   never;
//! - `job_check`: an ended check older than its days, unless its end is still to be told (a pending `check-ended`); an
//!   open check never;
//! - `disk_evictions`: older than its days, then the oldest past its rows;
//! - `rq_disk`, the other history of the disks: by the same days and rows.
//!
//! The ended jobs go by [`Store::prune`] in the same call (`jobs.ended-days`). `graph_event` grows by up to millions of
//! rows a day, so its prune is many short transactions, which the queue's owner sends one after the other at the same time
//! ([`crate::runners::graph::Prune`], `Queue::graph_prune_in`). The last of them writes the time of the run.

use super::store::Store;

/// The bounds, in days and rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bounds {
    pub ended_days: u64,
    pub outbox_days: u64,
    pub req_days: u64,
    pub job_check_days: u64,
    pub disk_evictions_days: u64,
    pub disk_evictions_rows: u64,
    pub graph_event_days: u64,
}

impl Default for Bounds {
    /// The start values of the settings (`settings/defaults.toml`), for a queue that reads none.
    fn default() -> Bounds {
        Bounds {
            ended_days: 7,
            outbox_days: 7,
            req_days: 7,
            job_check_days: 7,
            disk_evictions_days: 30,
            disk_evictions_rows: 50_000,
            graph_event_days: 14,
        }
    }
}

/// What a run removed, by table.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pruned {
    pub outbox: usize,
    pub req: usize,
    pub job_checks: usize,
    pub disk_evictions: usize,
    pub disk_runs: usize,
}

const DAY: u64 = 24 * 3600;

/// The `meta` key of `jobs.db` that holds when the last whole run began.
const RAN_AT: &str = "retained_at";

/// When the run after the one at LAST is due (seconds since the epoch; 0: none yet), as the clock says NOW: a day later,
/// and at once when LAST is later than NOW (the clock went back).
pub fn next_run(last: u64, now: u64) -> u64 {
    if last > now { now } else { last + DAY }
}

/// When the last whole run of the file on C began: 0 for none, or for a value that is no time.
pub(super) fn ran_at(c: &urdr::Connection) -> Result<u64, urdr::Error> {
    Ok(urdr::meta(c, RAN_AT)?
        .and_then(|v| v.parse().ok())
        .unwrap_or(0))
}

/// The run that began at AT is whole: written with its last step, in one transaction, so a run that the hub's end or a
/// failure cut off leaves the time of the one before, and the next start runs it again.
pub(in crate::runners) fn set_ran_at(c: &urdr::Connection, at: u64) -> Result<(), urdr::Error> {
    urdr::set_meta(c, RAN_AT, &at.to_string())
}

/// The prune of `jobs.db` over C at NOW (seconds since the epoch) by B, except the ended jobs. The caller commits it.
pub fn run(c: &urdr::Connection, b: &Bounds, now: u64) -> Result<Pruned, urdr::Error> {
    let before = |days: u64| now.saturating_sub(days.saturating_mul(DAY));
    let job_checks = c.execute(
        "delete from job_check where ended is not null \
         and (select max(json_extract(s.value, '$.ended')) from json_each(ended, '$.stages') s) < ?1 \
         and id not in (select json_extract(payload, '$') from outbox \
                        where state = 'pending' and kind = 'check-ended')",
        [before(b.job_check_days) as i64],
    )?;
    let mut disk_evictions = c.execute(
        "delete from disk_evictions where at < ?1",
        [before(b.disk_evictions_days) as i64],
    )?;
    disk_evictions += c.execute(
        "delete from disk_evictions where rowid in \
         (select rowid from disk_evictions order by at desc, rowid desc limit -1 offset ?1)",
        [i64::try_from(b.disk_evictions_rows).unwrap_or(i64::MAX)],
    )?;
    let mut disk_runs = c.execute(
        "delete from rq_disk where started < ?1",
        [before(b.disk_evictions_days) as i64],
    )?;
    disk_runs += c.execute(
        "delete from rq_disk where rowid in \
         (select rowid from rq_disk order by started desc, rowid desc limit -1 offset ?1)",
        [i64::try_from(b.disk_evictions_rows).unwrap_or(i64::MAX)],
    )?;
    Ok(Pruned {
        outbox: urdr::outbox::prune_all(c, before(b.outbox_days))?,
        req: urdr::req::prune_all(c, before(b.req_days))?,
        job_checks,
        disk_evictions,
        disk_runs,
    })
}

impl Store {
    /// The retention at NOW by B: the ended jobs older than `ended_days` go with their history ([`Store::prune`]), then
    /// the other tables ([`run`], one transaction, one INFO line). The ended jobs: how many.
    pub fn retain(&mut self, b: Bounds, now: u64) -> villa::Result<usize> {
        let jobs = self.prune(now.saturating_sub(b.ended_days.saturating_mul(DAY)))?;
        self.stage_op(super::store::row_op(move |tx| {
            let p = run(tx, &b, now).map_err(super::store::db)?;
            tracing::info!(
                jobs,
                outbox = p.outbox,
                req = p.req,
                job_checks = p.job_checks,
                disk_evictions = p.disk_evictions,
                disk_runs = p.disk_runs,
                "runners: the job store's retention ran"
            );
            Ok(())
        }));
        Ok(jobs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runners::graph::{Edge, Event, Rel};

    const NOW: u64 = 100 * DAY;

    fn db(b: &saman::Blocking, dir: &std::path::Path) -> urdr::Connection {
        let (store, _h) = crate::jobs_db::open(b, dir).unwrap();
        store.shutdown();
        urdr::open_fixture(&dir.join("jobs.db")).unwrap()
    }

    fn n(c: &urdr::Connection, table: &str) -> i64 {
        c.query_row(&format!("select count(*) from {table}"), [], |r| r.get(0))
            .unwrap()
    }

    // [D] pure: a day after the last one, and at once when the last one is later than the clock (the clock went back: a
    // wait for that time plus a day could be a wait of years)
    #[test]
    fn the_next_run_is_a_day_later_and_at_once_when_the_clock_went_back() {
        assert_eq!(next_run(NOW, NOW), NOW + DAY);
        assert_eq!(next_run(NOW, NOW + 3 * DAY), NOW + DAY, "due since then");
        assert_eq!(next_run(0, NOW), DAY, "a store that was never pruned");
        assert_eq!(next_run(NOW + 1, NOW), NOW, "the clock went back");
        assert_eq!(next_run(u64::MAX, NOW), NOW);
    }

    #[test]
    fn disk_evictions_retention_by_age_and_by_rows() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let c = db(b, d.path());
            let add = |id: &str, at: u64| {
                c.execute(
                    "insert into disk_evictions(machine, id, kind, owner, bytes, why, at) \
                     values ('m', ?1, 'k', 'o', 1, 'w', ?2)",
                    (id, at as i64),
                )
                .unwrap();
            };
            add("ancient", NOW - 40 * DAY);
            for i in 0..5 {
                add(&format!("r{i}"), NOW - DAY + i);
            }
            let bounds = Bounds {
                disk_evictions_rows: 3,
                ..Bounds::default()
            };
            let p = run(&c, &bounds, NOW).unwrap();
            assert_eq!(p.disk_evictions, 3, "one by age, two by the row bound");
            let ids: Vec<String> = c
                .prepare("select id from disk_evictions order by at")
                .unwrap()
                .query_map([], |r| r.get(0))
                .unwrap()
                .map(Result::unwrap)
                .collect();
            assert_eq!(ids, ["r2", "r3", "r4"], "the oldest go first");
        })
        .unwrap();
    }

    #[test]
    fn disk_runs_retention_by_age_and_by_rows() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let c = db(b, d.path());
            for (job, at) in [
                ("ancient", NOW - 40 * DAY),
                ("r0", NOW - 2),
                ("r1", NOW - 1),
            ] {
                c.execute(
                    "insert into rq_disk(job, attempt, machine, priority, started, disk_job) \
                     values (?1, 1, 'm', 3, ?2, 1)",
                    (job, at as i64),
                )
                .unwrap();
            }
            let bounds = Bounds {
                disk_evictions_rows: 1,
                ..Bounds::default()
            };
            let p = run(&c, &bounds, NOW).unwrap();
            assert_eq!(p.disk_runs, 2, "one by age, one by the row bound");
            let left: String = c
                .query_row("select job from rq_disk", [], |r| r.get(0))
                .unwrap();
            assert_eq!(left, "r1");
        })
        .unwrap();
    }

    #[test]
    fn job_check_retention_keeps_open_checks() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let c = db(b, d.path());
            let ended = |at: u64| {
                format!(
                    "{{\"stages\":[{{\"ended\":{at}}},{{\"ended\":{}}}]}}",
                    at - 5
                )
            };
            let put = |id: &str, seq: i64, end: Option<String>| {
                c.execute(
                    "insert into job_check(id, seq, rec, ended) values (?1, ?2, '{}', ?3)",
                    (id, seq, end),
                )
                .unwrap();
            };
            put("open-old", 1, None);
            put("ended-old", 2, Some(ended(NOW - 10 * DAY)));
            put("ended-fresh", 3, Some(ended(NOW - DAY)));
            put("ended-told-not", 4, Some(ended(NOW - 10 * DAY)));
            urdr::outbox::put(
                &c,
                "jobs",
                "check-ended",
                "\"ended-told-not\"",
                urdr::outbox::Delivery::AtLeastOnce,
                NOW - 10 * DAY,
            )
            .unwrap();
            let p = run(&c, &Bounds::default(), NOW).unwrap();
            assert_eq!(p.job_checks, 1);
            let ids: Vec<String> = c
                .prepare("select id from job_check order by seq")
                .unwrap()
                .query_map([], |r| r.get(0))
                .unwrap()
                .map(Result::unwrap)
                .collect();
            assert_eq!(ids, ["open-old", "ended-fresh", "ended-told-not"]);
        })
        .unwrap();
    }

    #[test]
    fn graph_event_retention_keeps_the_state_before_the_cut() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let c = db(b, d.path());
            let edge = Edge {
                from: "job:a".into(),
                to: "slot:desk/1".into(),
                rel: Rel::RunsIn,
                note: String::new(),
            };
            let ev = |at: u64, add: bool| Event {
                at,
                add,
                edge: edge.clone(),
            };
            // the edge came 20 days ago and is still there; another came and went before the cut
            crate::runners::graph::save(&c, &[ev(NOW - 20 * DAY, true)]).unwrap();
            let gone = Edge {
                from: "job:b".into(),
                ..edge.clone()
            };
            let both = |at: u64, add: bool| Event {
                at,
                add,
                edge: gone.clone(),
            };
            crate::runners::graph::save(
                &c,
                &[both(NOW - 19 * DAY, true), both(NOW - 18 * DAY, false)],
            )
            .unwrap();
            let days = Bounds::default().graph_event_days;
            assert_eq!(crate::runners::graph::prune(&c, NOW, days).unwrap(), 3);
            let g = crate::runners::graph::at_db(&c, NOW, None).unwrap();
            assert_eq!(g.edges.len(), 1, "the state before the cut stays");
            assert!(g.edges.iter().any(|e| e.from == "job:a"));
        })
        .unwrap();
    }

    #[test]
    fn a_table_at_its_bound_loses_only_its_oldest_unprotected_rows() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let c = db(b, d.path());
            let old = NOW - 8 * DAY;
            let acked = urdr::outbox::put(
                &c,
                "jobs",
                "a",
                "{}",
                urdr::outbox::Delivery::AtLeastOnce,
                old,
            )
            .unwrap();
            urdr::outbox::ack(&c, acked).unwrap();
            urdr::outbox::put(
                &c,
                "jobs",
                "p",
                "{}",
                urdr::outbox::Delivery::AtLeastOnce,
                old,
            )
            .unwrap();
            urdr::outbox::put(
                &c,
                "jobs",
                "f",
                "{}",
                urdr::outbox::Delivery::AtLeastOnce,
                NOW,
            )
            .unwrap();
            urdr::req::keep(&c, "jobs", "a", "1", "x", old).unwrap();
            urdr::req::keep(&c, "jobs", "a", "2", "x", NOW).unwrap();
            let p = run(&c, &Bounds::default(), NOW).unwrap();
            assert_eq!((p.outbox, p.req), (1, 1));
            assert_eq!(
                (n(&c, "outbox"), n(&c, "req")),
                (2, 1),
                "the pending one stays whatever its age"
            );
        })
        .unwrap();
    }
}
