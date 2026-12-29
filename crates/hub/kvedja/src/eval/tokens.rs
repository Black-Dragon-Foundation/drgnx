//! The token benchmark (agent workbench Task 31): the same small fixes done by an agent with the fallback tools only
//! (`Arm::Fallback`: no drgnx server, no drgnx hooks) and with drgnx's (`Arm::Drgnx`). This module is the part that
//! needs no model: the task files, the `solved` rule, the report and the refusal of an unasked live run. A run itself
//! is a recorded session, replayed through `ratatoskr-mock`; a live run waits for the user.

use serde::{Deserialize, Serialize};

/// Which tools the agent of a run had.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Arm {
    Fallback,
    Drgnx,
}

/// What one agent did on one task.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskRun {
    pub task: String,
    pub arm: Arm,
    pub model: String,
    pub solved: bool,
    pub turns: u32,
    pub cached_input: u64,
    pub output: u64,
    /// None: the hub has no figure (it records no size of a tool's output yet). Never 0 in its place.
    #[serde(default)]
    pub tool_output_bytes: Option<u64>,
}

/// One task of `test/eval/tokens/tasks/*.toml`: a merged fix of this project, small to medium.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Task {
    pub name: String,
    /// The commit the agent starts from.
    pub start: String,
    pub brief: String,
    /// The command that must pass in the task's worktree.
    pub check: String,
    /// The paths the diff may touch: a file, or a folder (a trailing `/`).
    pub allowed: Vec<String>,
}

impl Task {
    /// The task in TEXT (a TOML file).
    pub fn parse(text: &str) -> villa::Result<Task> {
        let doc: toml_edit::DocumentMut = text
            .parse()
            .map_err(|e| villa::Error::invalid(format!("a task file is not TOML: {e}")))?;
        let text_of = |key: &str| -> villa::Result<String> {
            match doc.get(key).and_then(toml_edit::Item::as_str) {
                Some(s) if !s.trim().is_empty() => Ok(s.to_owned()),
                _ => Err(villa::Error::invalid(format!(
                    "a task file needs `{key}` as a non-empty string"
                ))),
            }
        };
        let allowed: Vec<String> = doc
            .get("allowed")
            .and_then(toml_edit::Item::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        if allowed.is_empty() {
            return Err(villa::Error::invalid(
                "a task file needs `allowed`, the paths its diff may touch",
            ));
        }
        Ok(Task {
            name: text_of("name")?,
            start: text_of("start")?,
            brief: text_of("brief")?,
            check: text_of("check")?,
            allowed,
        })
    }
}

/// Whether PATH is inside one of ALLOWED: a file by its name, a folder (a trailing `/`) by what is under it.
fn allowed_path(path: &str, allowed: &[String]) -> bool {
    allowed.iter().any(|a| {
        if a.ends_with('/') {
            path.starts_with(a.as_str())
        } else {
            path == a
        }
    })
}

/// Whether a run solved its task: the check passed and every changed path is allowed.
pub fn solved(check_passed: bool, changed: &[String], allowed: &[String]) -> bool {
    check_passed && changed.iter().all(|p| allowed_path(p, allowed))
}

/// What one session did, as the hub's own records say it (`timeline/get`, scope session): the model turns are its
/// `think` steps; the cached input and the output tokens are the rollup's. `tool_output_bytes` is none: the hub records no
/// size of a tool's output yet (a column to add to the step record later, not a number to make up here).
pub fn run_of(
    task: &Task,
    arm: Arm,
    model: &str,
    solved: bool,
    timeline: &runstav::methods::timeline::Timeline,
) -> TaskRun {
    use runstav::methods::timeline::StepClass;
    let turns = timeline
        .steps
        .iter()
        .filter(|s| s.class == StepClass::Think)
        .count();
    let tokens = timeline.rollup.as_ref().map(|r| &r.tokens);
    TaskRun {
        task: task.name.clone(),
        arm,
        model: model.to_owned(),
        solved,
        turns: u32::try_from(turns).unwrap_or(u32::MAX),
        cached_input: tokens.map_or(0, |t| t.cache_read),
        output: tokens.map_or(0, |t| t.out),
        tool_output_bytes: None,
    }
}

/// The run of TASK in ARM, the first one (a task is run once per arm).
fn find<'a>(runs: &'a [TaskRun], task: &str, arm: Arm) -> Option<&'a TaskRun> {
    runs.iter().find(|r| r.task == task && r.arm == arm)
}

/// The task names of RUNS, first seen first.
fn tasks_of(runs: &[TaskRun]) -> Vec<&str> {
    let mut names: Vec<&str> = Vec::new();
    for r in runs {
        if !names.contains(&r.task.as_str()) {
            names.push(&r.task);
        }
    }
    names
}

/// The tasks where the `Drgnx` arm took more turns than the `Fallback` arm (the anti-goal of spec §3), by name. A task
/// with only one arm is compared with nothing.
pub fn flagged(runs: &[TaskRun]) -> Vec<String> {
    tasks_of(runs)
        .into_iter()
        .filter(|t| {
            matches!(
                (find(runs, t, Arm::Drgnx), find(runs, t, Arm::Fallback)),
                (Some(d), Some(f)) if d.turns > f.turns
            )
        })
        .map(str::to_owned)
        .collect()
}

/// The report: per task and arm, solved, turns, cached input, output and tool output bytes; a line for each flagged task.
pub fn report(runs: &[TaskRun]) -> String {
    let mut out = String::new();
    for task in tasks_of(runs) {
        for (arm, word) in [(Arm::Fallback, "fallback"), (Arm::Drgnx, "drgnx")] {
            let Some(r) = find(runs, task, arm) else {
                continue;
            };
            out.push_str(&format!(
                "{task} {word} {} turns={} cached_input={} output={} tool_output_bytes={} model={}\n",
                if r.solved { "solved" } else { "not solved" },
                r.turns,
                r.cached_input,
                r.output,
                r.tool_output_bytes
                    .map_or_else(|| "not recorded".to_owned(), |n| n.to_string()),
                r.model,
            ));
        }
    }
    for task in flagged(runs) {
        out.push_str(&format!(
            "FLAG {task}: drgnx took more turns than the fallback\n"
        ));
    }
    out
}

/// What the claude part (b) would run: the tasks, one `claude -p` per task and arm.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaudePlan {
    pub tasks: usize,
    pub model: String,
}

/// Part (b), `ratatoskr eval tokens claude --tasks N --model M [--live]`: it runs on the user's subscription, so it
/// refuses without `--live`.
pub fn claude_part(live: bool, tasks: usize, model: &str) -> villa::Result<ClaudePlan> {
    if !live {
        return Err(villa::Error::invalid(
            "the claude part runs on a subscription: add --live to run it (never in a test)",
        ));
    }
    if tasks == 0 {
        return Err(villa::Error::invalid("--tasks needs at least one task"));
    }
    Ok(ClaudePlan {
        tasks,
        model: model.to_owned(),
    })
}

#[cfg(test)]
mod tests;
