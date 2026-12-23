//! Evals that compare how agents work with drgnx's tools and without them (agent workbench spec §7).

pub mod live;
pub mod tokens;

use kvedja::cli::EvalArgs;
use runstav::paths::Env;
use std::path::{Path, PathBuf};

/// Where the 20 task files are, from the project root.
pub const TASKS_DIR: &str = "test/eval/tokens";

/// The most a task file or a run file may hold.
const FILE_CAP: u64 = 4 * 1024 * 1024;

/// `ratatoskr eval tokens …`. Nothing here starts a model: `tasks` and `report` read files, and `claude` without
/// `--live` refuses (the user starts the live arm by hand; no test passes `--live`).
pub fn run(b: &saman::Blocking, env: &Env, args: EvalArgs) -> villa::Result<()> {
    match args {
        EvalArgs::Tasks { dir } => {
            let dir = dir.unwrap_or_else(|| PathBuf::from(TASKS_DIR));
            let tasks = load_tasks(b, &dir)?;
            for t in &tasks {
                annall::cli_out(&format!("{} (from {})", t.name, short(&t.start)))?;
            }
            annall::cli_out(&format!("{} tasks", tasks.len()))
        }
        EvalArgs::Report { files } => {
            let mut runs = Vec::new();
            for f in &files {
                let text = eitri::read_string(b, f, FILE_CAP)?;
                let mut more: Vec<tokens::TaskRun> = serde_json::from_str(&text).map_err(|e| {
                    villa::Error::invalid(format!("{} is not a list of runs: {e}", f.display()))
                })?;
                runs.append(&mut more);
            }
            annall::cli_out(tokens::report(&runs).trim_end())
        }
        EvalArgs::Claude {
            tasks,
            model,
            profile_fallback,
            profile_drgnx,
            repo,
            keys_fd,
            live,
        } => {
            // the refusal comes first: nothing below runs without the user's `--live`
            let plan = tokens::claude_part(live, tasks, &model)?;
            let all = load_tasks(b, Path::new(TASKS_DIR))?;
            let chosen = &all[..plan.tasks.min(all.len())];
            let repo = repo.unwrap_or_else(|| PathBuf::from("."));
            let work = stig::state().join("eval-tokens");
            eitri::fs::create_dir_all(b, &work)?;
            let keys = keys_fd
                .map(|fd| kvedja::agents_run::keys_from_fd(b, fd))
                .transpose()?;
            let live = live::Live {
                repo: &repo,
                work: &work,
                model: &plan.model,
                profile_fallback: &profile_fallback,
                profile_drgnx: &profile_drgnx,
                keys: keys.as_ref(),
            };
            let runs = live::run_all(b, env, &live, chosen)?;
            annall::cli_out(
                &serde_json::to_string(&runs).map_err(|e| villa::Error::internal(e.to_string()))?,
            )?;
            annall::cli_out(tokens::report(&runs).trim_end())
        }
    }
}

/// Every `*.toml` of DIR as a task, in name order; a file that does not parse is an error that names it.
pub fn load_tasks(b: &saman::Blocking, dir: &Path) -> villa::Result<Vec<tokens::Task>> {
    let mut paths = Vec::new();
    for entry in eitri::fs::read_dir(b, dir)? {
        let path = entry?.path();
        if path.extension().is_some_and(|x| x == "toml") {
            paths.push(path);
        }
    }
    paths.sort();
    paths
        .iter()
        .map(|p| {
            let text = eitri::read_string(b, p, FILE_CAP)?;
            tokens::Task::parse(&text)
                .map_err(|e| villa::Error::invalid(format!("{}: {e}", p.display())))
        })
        .collect()
}

fn short(commit: &str) -> &str {
    commit.get(..9).unwrap_or(commit)
}

#[cfg(test)]
mod tests;
