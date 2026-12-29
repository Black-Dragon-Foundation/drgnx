//! The rule of a literal jobs count: a stage whose preset gives the grant's `{jobs}` to the tool names no number of its own.

use super::{Cx, JobPack, LintError, leaves};

/// The literal jobs flag in ARGV (`-j 8`, `-j8`, `--jobs 8`, `--jobs=8`, `--build-jobs 8`): its text. A `{jobs}` or any
/// other placeholder is not literal.
fn literal_jobs_flag(argv: &[&str]) -> Option<String> {
    let number = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    for (i, a) in argv.iter().enumerate() {
        let next = argv.get(i + 1).copied().unwrap_or("");
        if matches!(*a, "-j" | "--jobs" | "--build-jobs") && number(next) {
            return Some(format!("{a} {next}"));
        }
        let glued = a
            .strip_prefix("--jobs=")
            .or_else(|| a.strip_prefix("--build-jobs="))
            .or_else(|| a.strip_prefix("-j"));
        if glued.is_some_and(number) {
            return Some((*a).to_string());
        }
    }
    None
}

impl JobPack {
    /// A stage whose preset says where `{jobs}` goes (`jobs-flag`, `jobs-env`) names no literal `-j N`, `--jobs N` or
    /// `--build-jobs N`: the number is the grant's (job-sizing design §8). A project preset is not read here (the
    /// caller sets those after the load), so a stage on one is not checked.
    pub(super) fn check_jobs_flags(&self, cx: &mut Cx) {
        for e in &self.stages {
            let Some(name) = e.preset.as_deref() else {
                continue;
            };
            let Some(p) = crate::preset::builtin(name) else {
                continue;
            };
            if p.jobs.flag.is_empty() && p.jobs.env.is_empty() {
                continue;
            }
            let Ok(merged) = self.merged(&e.name) else {
                continue;
            };
            let Some(cmd) = merged.get("run") else {
                continue;
            };
            let mut argv = vec![];
            leaves(cmd, &mut argv);
            if let Some(flag) = literal_jobs_flag(&argv) {
                cx.errs.push(LintError {
                    file: cx.file.to_string(),
                    line: e.line,
                    msg: format!(
                        "`{}` runs the preset `{name}`, which gives the job's `{{jobs}}` to the tool: `{flag}` fixes a number the grant should choose; remove it",
                        e.name
                    ),
                });
            }
        }
    }
}
