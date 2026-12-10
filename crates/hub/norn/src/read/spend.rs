//! The spend reader (Task 22): `drgnx-work-db-spend` (`core/drgnx-work-db.el`).

use crate::store::{CoordError, Tx};

/// What the requests came to.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SpendSum {
    pub input: u64,
    pub output: u64,
    /// US dollars.
    pub cost: f64,
    pub requests: u64,
}

/// What the gateway charged for the jobs filed under plan scope SCOPE.  A job's scope is its plan when that already
/// starts with `plan:`, `plan:` and its plan otherwise, `plan:` and its own id when it has none (the hub's
/// `plan_scope`).
pub fn plan_usd(conn: &Tx, scope: &str) -> Result<f64, CoordError> {
    Ok(conn.query_row(
        "select coalesce(sum(cost), 0.0) from \
         (select job, cost from spend union all select job, cost from spend_day) where job in (select id from job where \
         case when plan like 'plan:%' then plan when plan is not null then 'plan:' || plan \
         else 'plan:' || id end = ?1)",
        [scope],
        |r| r.get(0),
    )?)
}

/// The requests of JOB, TASK and AGENT (each when given; none: every request) summed.
pub fn spend_sum(
    conn: &Tx,
    job: Option<&str>,
    task: Option<&str>,
    agent: Option<&str>,
) -> Result<SpendSum, CoordError> {
    let n = |v: i64| u64::try_from(v).unwrap_or(0);
    Ok(conn.query_row(
        "select coalesce(sum(input), 0), coalesce(sum(output), 0), coalesce(sum(cost), 0.0), coalesce(sum(requests), 0) \
         from (select job, task, agent, input, output, cost, 1 as requests from spend \
               union all select job, task, agent, input, output, cost, requests from spend_day) \
         where (?1 is null or job = ?1) and (?2 is null or task = ?2) and (?3 is null or agent = ?3)",
        (job, task, agent),
        |r| {
        Ok(SpendSum {
            input: n(r.get(0)?),
            output: n(r.get(1)?),
            cost: r.get(2)?,
            requests: n(r.get(3)?),
        })
        },
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::tests::{db7, tx_of};

    // every budget sum adds the days that the retention summed (`spend_day`) to the requests still in `spend`
    #[test]
    fn spend_sum_and_plan_usd_include_the_day_rows() {
        let mut c = db7();
        let tx = tx_of(&mut c);
        tx.sql()
            .execute_batch(
                "insert into job (id, plan) values ('j', 'p');
                 insert into spend (at, job, task, agent, input, output, cost) values (10, 'j', 't', 'a', 1, 2, 0.5);
                 insert into spend_day (day, job, task, agent, input, output, cost, requests) values (1, 'j', 't', 'a', 10, 20, 1.5, 4);
                 insert into spend_day (day, job, task, agent, input, output, cost, requests) values (1, 'other', 't', 'a', 100, 200, 9.0, 9);",
            )
            .unwrap();
        let all = spend_sum(tx.sql(), Some("j"), None, None).unwrap();
        assert_eq!((all.input, all.output, all.requests), (11, 22, 5));
        assert!((all.cost - 2.0).abs() < 1e-9);
        let task = spend_sum(tx.sql(), None, Some("t"), Some("a")).unwrap();
        assert_eq!(task.requests, 14, "the other job's days too");
        assert!((plan_usd(tx.sql(), "plan:p").unwrap() - 2.0).abs() < 1e-9);
    }
}
