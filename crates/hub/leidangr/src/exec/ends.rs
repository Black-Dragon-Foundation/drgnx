//! What a job's end tells: the text that wakes its session ([`wake_text`], sent by `ratatoskr::agents::wake`) and the
//! evidence it is for a task ([`of_job`], recorded by `ratatoskr::orch::evidence`).

use super::Runner;
use runstav::methods::exec::{ExecDone, ExecStatus};
use vordr::evidence::Evidence;
use vordr::rows::Verdict;

/// The prompt a session gets when job D, which it started, ended: how, the failing names, the summary's lines and
/// where the whole log is.
pub fn wake_text(d: &ExecDone) -> String {
    let how = match (d.status, d.exit) {
        (ExecStatus::Done, Some(n)) => format!("exit {n}"),
        (ExecStatus::Done, None) => "exit unknown".to_string(),
        (ExecStatus::Stopped, _) => "stopped".to_string(),
        (ExecStatus::TimedOut, _) => "timed out".to_string(),
        (ExecStatus::Infra, _) => "ended by the hub (infra), see the last line".to_string(),
        _ => "lost".to_string(),
    };
    let mut text = format!("[job {} finished — {how}]", d.id);
    if !d.summary.failing.is_empty() {
        text.push_str(&format!(" failing: {}.", d.summary.failing.join(", ")));
    }
    for line in &d.summary.lines {
        text.push('\n');
        text.push_str(line);
    }
    text.push_str(&format!(
        "\nthe whole log: {} (job_log {} reads a slice)",
        d.summary.log, d.id
    ));
    text
}

/// Job ID of RUNNER as evidence for TASK: `green` when it ended `done` with exit 0 and no failed row, else `red`; none
/// while it runs, for a job without facts (outside a git tree), one whose result never counts (a `shared` runner's) or one
/// that did not run because its tree does not compile: the red is the job that found it.
/// A store that cannot be read is an error, never "no evidence".
pub async fn of_job(runner: &Runner, id: &str, task: &str) -> villa::Result<Option<Evidence>> {
    if !runner.counts_for_gates(id).await? || runner.not_run(id).await? {
        return Ok(None);
    }
    let (facts, done) = (runner.facts(id).await?, runner.done(id).await?);
    let (Some(facts), Some(done), Some(rows)) = (facts, done, runner.rows(id).await?) else {
        return Ok(None);
    };
    let green = done.status == ExecStatus::Done
        && done.exit == Some(0)
        && !rows.iter().any(|r| r.verdict == Verdict::Fail);
    let (rows, truncated) = vordr::evidence::bounded(rows);
    Ok(Some(Evidence {
        kind: if green { "green" } else { "red" }.into(),
        task: task.to_string(),
        job: id.to_string(),
        facts,
        rows,
        truncated,
        at: crate::clock::wall_secs(),
        note: None,
    }))
}

/// Why job ID of RUNNER is no evidence ([`of_job`] gave none): the words for the log.
pub async fn no_evidence(runner: &Runner, id: &str) -> villa::Result<&'static str> {
    Ok(if !runner.counts_for_gates(id).await? {
        "a shared runner's result, or no job"
    } else if runner.not_run(id).await? {
        "it did not run: its tree does not compile"
    } else if runner.facts(id).await?.is_none() {
        "no facts (its folder was outside a git tree)"
    } else if runner.done(id).await?.is_none() {
        "it has not ended"
    } else {
        "no rows"
    })
}
