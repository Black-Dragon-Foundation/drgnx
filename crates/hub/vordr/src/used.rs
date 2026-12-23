//! `prune = true` on a stage (`docs/guide/job-packs.md`, "Removing the units a pass did not use"): the stage builds, in its
//! pooled output folder, everything it ever builds there, so when it passes the runner may remove the units its tool did
//! not use (`trim.prune` of the preset's output). The tool must say which it used, fresh ones too: the stage's preset holds
//! the script that makes it say so (`used-report`), and this turns the stage's `run` into that script run over the stage's
//! own command, so no project pack carries the script. Pure: the pack's entries in, the pack's entries out.

use forseti::Canon;

use crate::jobs::{Cx, Entry, LintError};
use crate::preset;

fn bad(cx: &mut Cx, line: u32, msg: String) {
    cx.errs.push(LintError {
        file: cx.file.to_string(),
        line,
        msg,
    });
}

/// Expands every stage's `prune`: a stage that sets it to `true` runs its own command through its preset's `used-report`.
/// A refusal names the stage's line.
pub(crate) fn expand(cx: &mut Cx, stages: &mut [Entry]) {
    for s in stages.iter_mut() {
        let Some(want) = s.raw.get("prune").cloned() else {
            continue;
        };
        if let Canon::Plist(kv) = &mut s.raw {
            kv.retain(|(k, _)| k != "prune");
        }
        match want {
            Canon::Bool(true) => {}
            Canon::Bool(false) => continue,
            _ => {
                bad(
                    cx,
                    s.line,
                    format!("`prune` in `{}` is `true` or `false`", s.name),
                );
                continue;
            }
        }
        let report = s.preset.as_deref().and_then(preset::builtin).and_then(|p| {
            let pruned = p.outputs.iter().any(|o| o.trim.prune.is_some());
            p.used_report.filter(|_| pruned)
        });
        let Some(script) = report else {
            bad(
                cx,
                s.line,
                format!(
                    "`prune` in `{}` needs a built-in `preset` with a `used-report` and an output whose `trim` has a `prune` rule",
                    s.name
                ),
            );
            continue;
        };
        let Canon::Plist(kv) = &mut s.raw else {
            continue;
        };
        let Some((_, Canon::List(run))) = kv.iter_mut().find(|(k, _)| k == "run") else {
            bad(
                cx,
                s.line,
                format!(
                    "`prune` in `{}` needs a `run`: the preset's `used-report` runs it",
                    s.name
                ),
            );
            continue;
        };
        if run.is_empty() {
            bad(
                cx,
                s.line,
                format!(
                    "`prune` in `{}` needs a `run`: the preset's `used-report` runs it",
                    s.name
                ),
            );
            continue;
        }
        let mut wrapped = vec![
            Canon::Str("bash".into()),
            Canon::Str("-c".into()),
            Canon::Str(script),
            Canon::Str("bash".into()),
        ];
        s.wrapped += wrapped.len();
        wrapped.append(run);
        *run = wrapped;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs;

    const D: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn load(preset: &str, extra: &str) -> Result<jobs::JobPack, Vec<LintError>> {
        let text = format!(
            r#"jobs = 1
project = "t"

[toolchains.tc]
image = "x@sha256:{D}"

[[stage]]
name = "s"
preset = "{preset}"
toolchain = "tc"
{extra}
"#
        );
        jobs::load(&text, jobs::FILE)
    }

    // [D] pure (the user, 2026-12-14: the report of the units a tool used is the preset's, never a project's): a stage
    // with `prune = true` runs its own command through its preset's `used-report`, which is the script's argument list, and
    // the key `prune` is gone from what the stage resolves to
    #[test]
    fn a_stage_that_prunes_runs_its_command_through_the_presets_report() {
        let p = load(
            "cargo",
            "prune = true\nrun = [\"cargo\", \"build\", \"-j\", \"{jobs}\"]",
        )
        .unwrap();
        let r = p.resolve("s").unwrap();
        assert!(r.get("prune").is_none());
        let Some(Canon::List(run)) = r.get("run").cloned() else {
            panic!("no run");
        };
        let script = preset::builtin("cargo").unwrap().used_report.unwrap();
        assert_eq!(
            run,
            [
                Canon::Str("bash".into()),
                Canon::Str("-c".into()),
                Canon::Str(script),
                Canon::Str("bash".into()),
                Canon::Str("cargo".into()),
                Canon::Str("build".into()),
                Canon::Str("-j".into()),
                Canon::Str("{jobs}".into()),
            ]
        );
        // a stage that says `false`, or nothing, keeps its command as it is
        for extra in ["prune = false\nrun = [\"true\"]", "run = [\"true\"]"] {
            let r = load("cargo", extra).unwrap().resolve("s").unwrap();
            assert_eq!(
                r.get("run").cloned(),
                Some(Canon::List(vec![Canon::Str("true".into())])),
                "{extra}"
            );
        }
    }

    // [D] pure: `prune` is refused, with the stage's line, for a value that is no boolean, for a preset that does not say
    // how its tool reports the units it used, and for a stage with no command to run
    #[test]
    fn prune_is_refused_where_it_cannot_work() {
        let msg = |preset: &str, extra: &str| {
            load(preset, extra)
                .unwrap_err()
                .into_iter()
                .map(|e| e.msg)
                .collect::<Vec<_>>()
                .join("; ")
        };
        assert!(msg("cargo", "prune = \"yes\"\nrun = [\"true\"]").contains("is `true` or `false`"));
        assert!(
            msg("plain", "prune = true\nrun = [\"true\"]").contains("needs a built-in `preset`")
        );
        assert!(msg("cargo", "prune = true\nrun = []").contains("needs a `run`"));
    }
}
