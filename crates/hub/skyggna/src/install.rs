//! Debug: Install Adapter (spec §9.3, tier 2): an adapter's `:install` entry in the table, carried out. The recipes
//! and the downloads (archives, files and parts) are [`kanna::recipe`], the one installer; this is what the debugger
//! adds to it:
//!
//! - **debugpy** (`:pip` and `:hash`): into the tools venv (made first if missing) with `pip install --require-hashes
//!   --no-deps`, so only the pinned file is accepted.
//! - **A system package** (`:system`): never run; the error says the command.

pub use kanna::recipe::{INSTALLED_MARKER, Plan, Source, pip_commands, plan, platform_key};
use std::ffi::OsString;
use std::io;
use std::path::Path;

fn io_err(p: &Path, e: io::Error) -> villa::Error {
    villa::Error::io(format!("{}: {e}", p.display()))
}

/// Carries PLAN out under TOOLS, archives from SOURCE; ENV is the user's environment (pip's PATH). What it did, in a
/// sentence.
pub async fn install(
    plan: &Plan,
    tools: &Path,
    source: &Source,
    env: &[(OsString, OsString)],
) -> villa::Result<String> {
    match plan {
        Plan::System(c) => Err(villa::Error::invalid(format!(
            "this adapter comes from a system package: install it with `{c}`"
        ))),
        Plan::Pip { requirement, .. } => {
            let (venv, pip, req) = pip_commands(plan, tools, "python3")?;
            let step = |label: &str, argv: Vec<String>| super::tasks::Step {
                label: label.into(),
                argv,
                cwd: tools.to_path_buf(),
                env: vec![],
                background: None,
            };
            crate::make_dirs(tools)
                .await
                .map_err(|e| io_err(tools, e))?;
            let mut steps = vec![];
            if !eitri::fs::present_async(&tools.join("venv/bin/python3")).await {
                steps.push(step("python3 -m venv", venv));
            }
            super::tasks::run(&steps, env).await?;
            let file = tools.join("venv/drgnx-requirements.txt");
            eitri::fs::write_async(&file, req)
                .await
                .map_err(|e| io_err(&file, e))?;
            super::tasks::run(&[step("pip install", pip)], env).await?;
            Ok(format!(
                "{requirement} installed in {}",
                tools.join("venv").display()
            ))
        }
        Plan::Archive { .. } | Plan::File { .. } | Plan::Parts(_) => {
            kanna::recipe::download(plan, tools, source).await
        }
    }
}
