//! The process gates of a task, read from the hub's own run records (work tracking §5.13): a gate is a fact only the
//! hub records. After a run is recorded, [`refresh`] reads the runs linked to each open task, asks the pure rules
//! ([`vordr::process`]) whether the task's red rows failed in one run, whether a later run passed them, and whether each
//! mutation's run failed its row, and sends the hub's `GateMet` for each gate newly met ([`norn::lifecycle::stage`]).
//!
//! The trees of the task's branch are the trees of the runs linked to it, oldest first: a run is linked to a task by
//! its worktree, so every linked run is of the task's branch.

use norn::lifecycle::stage::{self, Event, GateName};
use norn::store::{CoordDb, CoordError};
use saga::record::{MutationRow, RedRow};
use serde_json::Value;
use urdr::graph::schema::SENTINEL;
use urdr::graph::{Class, TxMeta};
use vordr::process::{self, BranchTrees, GreenRefused, MutantVerdict, RedVerdict, RunView};

/// What the graph holds of a task that the gates read.
struct Facts {
    body: String,
    met: Vec<(GateName, String)>,
    /// The run number a green run must be later than (a fix round starts one).
    floor: i64,
    /// The linked runs, oldest first: their entity number and view.
    runs: Vec<(i64, RunView)>,
    mutations: Vec<MutationRow>,
    /// The task's stage, when it has one: a final review's branch gate is its newest run.
    stage: Option<stage::Stage>,
}

fn facts(c: &urdr::Connection, task: &str) -> Result<Option<Facts>, CoordError> {
    let Some(e) =
        urdr::graph::entity::by_id(c, task)?.filter(|e| e.kind == "task" && e.retired_tx.is_none())
    else {
        return Ok(None);
    };
    let mut st = c.prepare(
        "select r.n, r.id, r.data from link l join entity r on r.n = l.src \
         where l.dst = ?1 and l.kind = 'ran_for' and l.tx_to = ?2 and r.kind = 'run' and r.retired_tx is null \
         order by r.n",
    )?;
    let rows: Vec<(i64, String, String)> = st
        .query_map((e.n, SENTINEL), |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<Result<_, _>>()?;
    let mut runs = Vec::new();
    for (n, id, data) in rows {
        let Ok(data) = serde_json::from_str::<Value>(&data) else {
            continue;
        };
        let kept = urdr::graph::passed::of(c, n)?;
        if let Some(view) = crate::records::runs::run_view_of(&id, &data, &kept) {
            runs.push((n, view));
        }
    }
    // the plan the task is a part of keeps the mutations table
    let number = crate::runner::effects::number_of(&e.data, e.body.as_deref())
        .unwrap_or("")
        .to_owned();
    let mut st = c.prepare(
        "select p.data from link l join entity p on p.n = l.src \
         where l.dst = ?1 and l.kind = 'parent_of' and l.tx_to = ?2 and p.kind = 'plan' and p.retired_tx is null",
    )?;
    let plans: Vec<String> = st
        .query_map((e.n, SENTINEL), |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let bare = |s: &str| s.trim().trim_start_matches("Task").trim().to_owned();
    let mutations = plans
        .iter()
        .filter_map(|d| serde_json::from_str::<Value>(d).ok())
        .flat_map(|d| d["mutations"].as_array().cloned().unwrap_or_default())
        .filter_map(|m| {
            let text = |k: &str| m[k].as_str().map(str::to_owned);
            Some(MutationRow {
                m: text("m")?,
                task: text("task")?,
                mutation: text("mutation")?,
                row: text("row")?,
            })
        })
        .filter(|m| !number.is_empty() && bare(&m.task) == number)
        .collect();
    Ok(Some(Facts {
        body: e.body.clone().unwrap_or_default(),
        met: stage::gates_met(c, task)?,
        floor: e.data["green_floor"].as_i64().unwrap_or(0),
        runs,
        mutations,
        stage: stage::read(c, task).ok(),
    }))
}

/// The gates the runs of F meet that are not met yet, each with its evidence (a run's id).
fn newly(f: &Facts) -> Vec<(GateName, String)> {
    let has = |g: GateName| {
        f.met
            .iter()
            .find(|(m, _)| *m == g)
            .map(|(_, ev)| ev.clone())
    };
    let rows: Vec<RedRow> = saga::record::red_rows_of(&f.body);
    let views: Vec<RunView> = f.runs.iter().map(|(_, v)| v.clone()).collect();
    let mut trees: Vec<String> = Vec::new();
    for v in &views {
        let t = v.tree.split(':').next().unwrap_or_default().to_owned();
        if !trees.contains(&t) {
            trees.push(t);
        }
    }
    let branch = BranchTrees { trees };
    let mut out = Vec::new();
    let mut red_run = has(GateName::Red);
    if red_run.is_none() && !rows.is_empty() {
        match process::red(&rows, &views, &branch) {
            RedVerdict::Red { run } | RedVerdict::CompileRed { run } => {
                out.push((GateName::Red, run.clone()));
                red_run = Some(run);
            }
            RedVerdict::NotRed { .. } => {}
        }
    }
    if has(GateName::Green).is_none() {
        let later: Vec<RunView> = f
            .runs
            .iter()
            .filter(|(n, _)| *n > f.floor)
            .map(|(_, v)| v.clone())
            .collect();
        if rows.is_empty() {
            // a task with no red rows (a refactor, docs): its last passing run is its green
            if let Some(v) = later.iter().rev().find(|v| v.pass) {
                out.push((GateName::Green, v.id.clone()));
            }
        } else if let Some(red) = red_run
            .as_deref()
            .and_then(|id| views.iter().find(|v| v.id == id))
        {
            match process::green(&rows, red, &later, &branch) {
                Ok(run) => out.push((GateName::Green, run)),
                Err(GreenRefused::NoLaterRun)
                | Err(GreenRefused::RowNotPassing(_))
                | Err(GreenRefused::RestNotGreen(_)) => {}
            }
        }
    }
    if has(GateName::Mutations).is_none() && !f.mutations.is_empty() {
        let verdicts = process::mutations(&f.mutations, &views);
        let caught: Vec<&str> = verdicts
            .iter()
            .filter_map(|(_, v)| match v {
                MutantVerdict::Caught { run } => Some(run.as_str()),
                _ => None,
            })
            .collect();
        if caught.len() == verdicts.len()
            && let Some(first) = caught.first()
        {
            out.push((GateName::Mutations, (*first).to_owned()));
        }
    }
    // a final review's branch is green when the newest run of the branch passed every stage
    if has(GateName::BranchGreen).is_none()
        && f.stage == Some(stage::Stage::FinalReview)
        && let Some((_, newest)) = f.runs.last()
        && newest.pass
    {
        out.push((GateName::BranchGreen, newest.id.clone()));
    }
    out
}

/// The gates newly met for TASK by the runs linked to it, each recorded as met in its stage's owner; those already
/// met are not sent again. In the same tx the stage moves on from each stage that only gates decide
/// ([`stage::settle`]).
pub async fn refresh(db: &CoordDb, task: &str) -> Result<Vec<GateName>, CoordError> {
    let id = task.to_owned();
    let Some(met) = db
        .read(move |c| Ok(facts(c, &id)?.map(|f| newly(&f))))
        .await?
    else {
        return Ok(Vec::new());
    };
    if met.is_empty() {
        return Ok(Vec::new());
    }
    let id = task.to_owned();
    let names: Vec<GateName> = met.iter().map(|(g, _)| *g).collect();
    db.write(
        TxMeta::new("hub", Class::System, "records:gates"),
        move |tx| {
            let hub = norn::lifecycle::caller_of(tx);
            stage::ensure(tx, &id, &hub)?;
            for (g, ev) in met {
                stage::transition(tx, &id, Event::GateMet(g, ev), &hub, 0.0)?;
            }
            stage::settle(tx, &id, &hub)?;
            Ok(())
        },
    )
    .await?;
    Ok(names)
}

/// Build the review package of TASK ([`norn::write::package::build`]): the head is the newest linked run's commit, the
/// test edits are the test files changed from the red run's tree to that head, read with git in that run's worktree.
/// None when the runs do not name all three (no red gate yet, a run with no commit or worktree).
pub async fn review_package(db: &CoordDb, task: &str) -> villa::Result<Option<String>> {
    let id = task.to_owned();
    let found = db
        .read(move |c| {
            let Some(red) = stage::gates_met(c, &id)?
                .into_iter()
                .find(|(g, _)| *g == GateName::Red)
                .map(|(_, run)| run)
            else {
                return Ok(None);
            };
            let red_tree = urdr::graph::entity::by_id(c, &red)?
                .and_then(|r| r.data["tree"].as_str().map(str::to_owned))
                .map(|t| t.split(':').next().unwrap_or_default().to_owned());
            // the newest run of the task's branch: its commit is the head, its worktree the repository git reads
            let newest: Option<String> = c
                .query_row(
                    "select r.data from link l join entity r on r.n = l.src join entity t on t.n = l.dst \
                     where t.id = ?1 and l.kind = 'ran_for' and l.tx_to = ?2 and r.kind = 'run' \
                     and r.retired_tx is null order by r.n desc limit 1",
                    (&id, SENTINEL),
                    |r| r.get(0),
                )
                .ok();
            let newest: Option<Value> = newest.and_then(|d| serde_json::from_str(&d).ok());
            let text = |k: &str| {
                newest
                    .as_ref()
                    .and_then(|d| d[k].as_str())
                    .map(str::to_owned)
            };
            Ok(match (red_tree, text("commit"), text("worktree")) {
                (Some(tree), Some(head), Some(wt)) if !tree.is_empty() => Some((tree, head, wt)),
                _ => None,
            })
        })
        .await
        .map_err(|e| villa::Error::internal(e.to_string()))?;
    let Some((tree, head, wt)) = found else {
        return Ok(None);
    };
    let at = head.clone();
    let edits = crate::clock::blocking(move |b| {
        crate::orch::red_first::test_edits_since(
            b,
            std::path::Path::new(&wt),
            &tree,
            &at,
            &crate::orch::policy::default_pack(),
        )
    })
    .await??;
    let task = task.to_owned();
    let id = db
        .write(
            TxMeta::new("hub", Class::System, "records:review-package"),
            move |tx| {
                let hub = norn::lifecycle::caller_of(tx);
                Ok(norn::write::package::build(tx, &task, &head, &edits, &hub)?)
            },
        )
        .await
        .map_err(|e| villa::Error::internal(e.to_string()))?;
    Ok(Some(id))
}

/// Refresh every task the run RUN is linked to (`ran_for`).
pub async fn refresh_linked(db: &CoordDb, run: &str) -> Result<(), CoordError> {
    let run = run.to_owned();
    let tasks: Vec<String> = db
        .read(move |c| {
            let mut st = c.prepare(
                "select t.id from link l join entity r on r.n = l.src join entity t on t.n = l.dst \
                 where r.id = ?1 and l.kind = 'ran_for' and l.tx_to = ?2 and t.kind = 'task' \
                 and t.retired_tx is null order by t.n",
            )?;
            Ok(st
                .query_map((&run, SENTINEL), |r| r.get(0))?
                .collect::<Result<_, _>>()?)
        })
        .await?;
    for t in tasks {
        refresh(db, &t).await?;
    }
    Ok(())
}
