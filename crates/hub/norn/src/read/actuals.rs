//! Estimates against actuals (work tracking §5.9; `docs/develop/records.md`, "Estimates and actuals"): a task's
//! estimate is its `data.estimate_days`; its actual is the time a lane spent `working` on it (the lane's versions,
//! `entity_hist`) plus the time of its runs (`run` entities `ran_for` it); a plan's forecast is what its open tasks'
//! estimates come to, calibrated by how its done tasks' actuals compared with their estimates; its critical path is
//! the longest chain of open tasks through `blocks` links by that forecast.

use crate::store::{CoordError, Tx};
use std::collections::{HashMap, HashSet};

/// A day, in seconds: an agent's working time is wall time.
pub const DAY: f64 = 86_400.0;

/// The words of a closed task (as `work_status` counts `done`): no time is left to forecast for it.
const CLOSED: &[&str] = &["done", "accepted", "dropped", "superseded"];

/// A link that is live (`link.tx_to`'s open end).
const LIVE: i64 = 4_611_686_018_427_387_904;

/// What `work_status` shows of a plan's estimates and actuals.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PlanActuals {
    /// The sum of its tasks' estimates (none: no task has one).
    pub estimate_days: Option<f64>,
    /// The sum of its tasks' actuals.
    pub actual_days: f64,
    /// What its open tasks' estimates come to, calibrated (none: no open task has an estimate).
    pub forecast_days: Option<f64>,
    /// The longest chain of open tasks through `blocks` by forecast, first blocker first.
    pub critical_path: Vec<String>,
}

/// Days to three places: sums of seconds read as days without float dust.
fn days(secs: f64) -> f64 {
    (secs / DAY * 1000.0).round() / 1000.0
}

/// The estimates and actuals of the plan whose tasks are TASKS (id, status) at NOW.
pub fn of_plan(
    c: &Tx,
    tasks: &[(String, Option<String>)],
    now: f64,
) -> Result<PlanActuals, CoordError> {
    if tasks.is_empty() {
        return Ok(PlanActuals::default());
    }
    let working = working_secs(c, now)?;
    let mut estimate_sum: Option<f64> = None;
    let (mut actual, mut open_estimates) = (0.0, Vec::new());
    let mut pairs = Vec::new();
    for (id, status) in tasks {
        let estimate: Option<f64> = c
            .query_row(
                "select json_extract(data, '$.estimate_days') from entity where id = ?1",
                [id],
                |r| r.get(0),
            )
            .ok()
            .flatten()
            .filter(|e: &f64| e.is_finite() && *e >= 0.0);
        let secs = working.get(id.as_str()).copied().unwrap_or(0.0) + run_secs(c, id)?;
        actual += secs;
        if let Some(e) = estimate {
            *estimate_sum.get_or_insert(0.0) += e;
        }
        let closed = status.as_deref().is_some_and(|s| CLOSED.contains(&s));
        if closed {
            if let Some(e) = estimate.filter(|e| *e > 0.0)
                && secs > 0.0
            {
                pairs.push((e, secs / DAY));
            }
        } else {
            open_estimates.push((id.clone(), estimate));
        }
    }
    let factor = calibration(&pairs);
    let forecast_days = open_estimates
        .iter()
        .filter_map(|(_, e)| *e)
        .reduce(|a, b| a + b)
        .map(|s| (s * factor * 1000.0).round() / 1000.0);
    let weights: Vec<(String, f64)> = open_estimates
        .iter()
        .map(|(id, e)| (id.clone(), e.unwrap_or(0.0) * factor))
        .collect();
    // with no estimate among the open tasks no chain is longer than another: no path
    let critical_path = if forecast_days.is_some() {
        critical_path(&weights, &blocks(c)?)
    } else {
        Vec::new()
    };
    Ok(PlanActuals {
        estimate_days: estimate_sum,
        actual_days: days(actual),
        forecast_days,
        critical_path,
    })
}

/// Per task, the seconds lanes spent `working` on it: each version of each lane (its history, then the current one up
/// to NOW, or to its retirement) whose state is `working` on that task (`data.state.task`; a version from before
/// schema 17, kept as it was in the history, names it `current`).
fn working_secs(c: &Tx, now: f64) -> Result<HashMap<String, f64>, CoordError> {
    let sql = "select h.status, coalesce(json_extract(h.data, '$.state.task'), json_extract(h.data, '$.current')), \
               f.at, t.at \
               from entity_hist h join entity e on e.n = h.n \
               join tx f on f.id = h.tx_from left join tx t on t.id = h.tx_to \
               where e.kind = 'lane' \
               union all \
               select e.status, json_extract(e.data, '$.state.task'), f.at, r.at \
               from entity e join tx f on f.id = e.updated_tx left join tx r on r.id = e.retired_tx \
               where e.kind = 'lane'";
    let mut st = c.prepare(sql).map_err(sql_err)?;
    let rows = st
        .query_map([], |r| {
            Ok((
                r.get::<_, Option<String>>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, f64>(2)?,
                r.get::<_, Option<f64>>(3)?,
            ))
        })
        .map_err(sql_err)?;
    let mut out: HashMap<String, f64> = HashMap::new();
    for row in rows {
        let (status, current, from, to) = row.map_err(sql_err)?;
        let (Some("working"), Some(task)) = (status.as_deref(), current) else {
            continue;
        };
        let secs = (to.unwrap_or(now) - from).max(0.0);
        *out.entry(task).or_default() += secs;
    }
    Ok(out)
}

/// The seconds of TASK's runs (`run` entities `ran_for` it, from `data.started` to `data.ended`).
fn run_secs(c: &Tx, task: &str) -> Result<f64, CoordError> {
    let mut st = c
        .prepare(
            "select json_extract(r.data, '$.started'), json_extract(r.data, '$.ended') \
             from link l join entity r on r.n = l.src join entity t on t.n = l.dst \
             where l.kind = 'ran_for' and l.tx_to = ?2 and r.kind = 'run' and r.retired_tx is null and t.id = ?1",
        )
        .map_err(sql_err)?;
    let rows = st
        .query_map((task, LIVE), |r| {
            Ok((r.get::<_, Option<f64>>(0)?, r.get::<_, Option<f64>>(1)?))
        })
        .map_err(sql_err)?;
    let mut secs = 0.0;
    for row in rows {
        if let (Some(a), Some(b)) = row.map_err(sql_err)? {
            secs += (b - a).max(0.0);
        }
    }
    Ok(secs)
}

/// Every live `blocks` link between two entities: (blocker, blocked).
fn blocks(c: &Tx) -> Result<Vec<(String, String)>, CoordError> {
    let mut st = c
        .prepare(
            "select s.id, d.id from link l join entity s on s.n = l.src join entity d on d.n = l.dst \
             where l.kind = 'blocks' and l.tx_to = ?1",
        )
        .map_err(sql_err)?;
    let rows = st
        .query_map([LIVE], |r| Ok((r.get(0)?, r.get(1)?)))
        .map_err(sql_err)?;
    rows.collect::<Result<_, _>>().map_err(sql_err)
}

fn sql_err(e: impl std::fmt::Display) -> CoordError {
    CoordError::Sql(e.to_string())
}

/// The factor a forecast is scaled by, from (estimate, actual) PAIRS of finished tasks: the actuals' sum over the
/// estimates' (1 with no pair, or estimates that sum to nothing).
pub fn calibration(pairs: &[(f64, f64)]) -> f64 {
    let (e, a) = pairs
        .iter()
        .fold((0.0, 0.0), |(e, a), (pe, pa)| (e + pe, a + pa));
    if pairs.is_empty() || e <= 0.0 {
        1.0
    } else {
        a / e
    }
}

/// The longest chain through BLOCKS (blocker, blocked) of TASKS (id, weight) by the sum of its weights, first blocker
/// first.  A link to a task not in TASKS is no step; a cycle is cut where it closes.  The first of equal chains (in
/// TASKS' order) wins.
pub fn critical_path(tasks: &[(String, f64)], blocks: &[(String, String)]) -> Vec<String> {
    let index: HashMap<&str, usize> = tasks
        .iter()
        .enumerate()
        .map(|(i, (id, _))| (id.as_str(), i))
        .collect();
    let mut next: Vec<Vec<usize>> = vec![Vec::new(); tasks.len()];
    for (a, b) in blocks {
        if let (Some(&i), Some(&j)) = (index.get(a.as_str()), index.get(b.as_str()))
            && i != j
            && !next[i].contains(&j)
        {
            next[i].push(j);
        }
    }
    for n in &mut next {
        n.sort_unstable();
    }
    // the best chain from each task: its weight and the task after it
    let mut best: Vec<Option<(f64, Option<usize>)>> = vec![None; tasks.len()];
    fn walk(
        i: usize,
        tasks: &[(String, f64)],
        next: &[Vec<usize>],
        best: &mut [Option<(f64, Option<usize>)>],
        on: &mut HashSet<usize>,
    ) -> f64 {
        if let Some((w, _)) = best[i] {
            return w;
        }
        on.insert(i);
        let mut after: Option<(f64, usize)> = None;
        for &j in &next[i] {
            if on.contains(&j) {
                continue;
            }
            let w = walk(j, tasks, next, best, on);
            if after.is_none_or(|(a, _)| w > a) {
                after = Some((w, j));
            }
        }
        on.remove(&i);
        let w = tasks[i].1 + after.map_or(0.0, |(w, _)| w);
        best[i] = Some((w, after.map(|(_, j)| j)));
        w
    }
    let mut start: Option<(f64, usize)> = None;
    for i in 0..tasks.len() {
        let w = walk(i, tasks, &next, &mut best, &mut HashSet::new());
        if start.is_none_or(|(s, _)| w > s) {
            start = Some((w, i));
        }
    }
    let mut path = Vec::new();
    let mut at = start.map(|(_, i)| i);
    while let Some(i) = at {
        if path.len() > tasks.len() {
            break;
        }
        path.push(tasks[i].0.clone());
        at = best[i].and_then(|(_, j)| j);
    }
    path
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(id: &str, w: f64) -> (String, f64) {
        (id.into(), w)
    }

    fn b(a: &str, z: &str) -> (String, String) {
        (a.into(), z.into())
    }

    #[test]
    fn a_cycle_is_cut_and_a_foreign_link_is_no_step() {
        let tasks = [t("a", 1.0), t("b", 2.0)];
        let path = critical_path(&tasks, &[b("a", "b"), b("b", "a"), b("b", "zz")]);
        assert_eq!(path, ["a", "b"]);
        assert!(critical_path(&[], &[]).is_empty());
    }

    #[test]
    fn calibration_is_actuals_over_estimates() {
        assert_eq!(calibration(&[]), 1.0);
        assert_eq!(calibration(&[(1.0, 2.0), (3.0, 2.0)]), 1.0);
        assert_eq!(calibration(&[(2.0, 3.0)]), 1.5);
        assert_eq!(calibration(&[(0.0, 3.0)]), 1.0);
    }
}
