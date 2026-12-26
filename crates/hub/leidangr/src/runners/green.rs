//! `ratatoskr jobs green`: whether a tree is green (drgnx-green's equal, for any project). It reads the project file's
//! `[gate]` (from the tree's base, as gates read packs), computes the tree's keys, and asks for a record of every unit of
//! every gate stage, each within the stage's `max-age`. The core knows no stage name. Pure: the tree's keys and the
//! records come as parameters.
//!
//! Exit codes: 0 green, 1 something is missing, 2 no answer (no hub, no project file, no `[gate]`, key material failed).
//! A stage that was never recorded is never assumed green.

use forseti::Role;
use vordr::jobs::JobPack;

use super::jobpack::Source;

/// What a tree lacks.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Green {
    /// `(stage, unit)`, in the gate's order.
    pub missing: Vec<(String, String)>,
    /// The traced stages whose units cannot be judged, because no runner of the stage's architecture has told its key
    /// facts yet: their units are missing, and `lines` says why.
    pub no_facts: Vec<String>,
    /// `(stage, unit)` of the units that are green by the whole-tree pass and not by a manifest: they can never be
    /// recorded, and each passed at exactly this tree.
    pub by_tree: Vec<(String, String)>,
}

/// The stages the project file's `[gate]` names, in its order, each with its `max-age`.
pub fn gate_stages(pack: &JobPack) -> villa::Result<Vec<(String, Option<u64>)>> {
    let gate = pack
        .gate
        .as_ref()
        .filter(|g| !g.stages.is_empty())
        .ok_or_else(|| villa::Error::invalid("the project file has no `[gate]` naming stages"))?;
    Ok(gate
        .stages
        .iter()
        .map(|s| {
            let max_age = gate.max_age.iter().find(|(n, _)| n == s).map(|(_, a)| *a);
            (s.clone(), max_age)
        })
        .collect())
}

/// The gate of the pack a gate reads from SRC: the base commit's file, so a branch cannot loosen its own gate.
pub fn gate_of(b: &saman::Blocking, src: &dyn Source) -> villa::Result<Vec<(String, Option<u64>)>> {
    let found = super::jobpack::discover(b, Role::Gate, src)?
        .ok_or_else(|| villa::Error::invalid("no project file at the base: there is no gate"))?;
    gate_stages(&found.pack)
}

/// The gate's missing units from the job store's answers: `(stage, units without a fresh pass)`, in the gate's order. The
/// store ([`super::job::Store::green`]) keys each stage's units and reads the passes; this only lists what it found.
/// None: the store has no unit list for the stage at this tree (no gate run listed it), so the stage is missing whole
/// (`(stage, "")`, the `MISSING stage` line) and `--run` submits it: a stage never recorded is never assumed green.
pub fn missing_of(answers: Vec<(String, Option<Vec<String>>)>) -> Green {
    Green {
        missing: answers
            .into_iter()
            .flat_map(|(stage, units)| {
                units
                    .unwrap_or_else(|| vec![String::new()])
                    .into_iter()
                    .map(move |u| (stage.clone(), u))
            })
            .collect(),
        no_facts: vec![],
        by_tree: vec![],
    }
}

/// The `MISSING stage unit` lines, one each.
pub fn lines(g: &Green) -> String {
    let missing = g.missing.iter().map(|(s, u)| match u.is_empty() {
        true => format!("MISSING {s}\n"),
        false => format!("MISSING {s} {u}\n"),
    });
    let notes = g.no_facts.iter().map(|s| {
        format!("NOTE {s}: no runner's facts are known, so its recorded units are missing\n")
    });
    // the rule that made a unit green is named when it is not the usual one (a manifest or a declared key)
    let by_tree = g.by_tree.iter().map(|(s, u)| {
        format!(
            "NOTE {s} {u}: green by the whole-tree pass (the unit can never be recorded; it passed at exactly this tree)\n"
        )
    });
    missing.chain(notes).chain(by_tree).collect()
}

/// The stages with something missing, once each, in the gate's order: what `--run` submits.
pub fn run_stages(g: &Green) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for (s, _) in &g.missing {
        if !out.contains(s) {
            out.push(s.clone());
        }
    }
    out
}

/// What `jobs output` says of stage STAGE at WORKTREE's tree when no pass answers it: what to run.
pub fn no_pass_text(stage: &str, worktree: &str) -> String {
    format!(
        "no passed run of the stage `{stage}` at this tree (or its job is gone): run `ratatoskr jobs check {worktree} {stage}`"
    )
}

/// The folder of the files the pass's job JOB_DIR (the job's folder) returned for STAGE at WORKTREE, or what to run when
/// the job's outputs are not there (the job went at its prune, or the stage names none).
pub fn output_dir(
    b: &saman::Blocking,
    job_dir: &std::path::Path,
    stage: &str,
    worktree: &str,
) -> villa::Result<std::path::PathBuf> {
    let outputs = job_dir.join("outputs");
    if eitri::fs::present(b, &outputs) {
        Ok(outputs)
    } else {
        Err(villa::Error::not_found(no_pass_text(stage, worktree)))
    }
}

/// 0 green, 1 something missing, 2 no answer.
pub fn exit_code(answer: &villa::Result<Green>) -> i32 {
    match answer {
        Ok(g) if g.missing.is_empty() => 0,
        Ok(_) => 1,
        Err(_) => 2,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use forseti::Role;

    // [D] pure: the store's answers (the units without a fresh pass; its own tests cover the keys, the age and the
    // architecture) become the MISSING lines and the exit code
    #[test]
    fn green_is_0_only_when_nothing_is_missing() {
        let g = missing_of(vec![
            ("clippy".into(), Some(vec![])),
            ("deny".into(), Some(vec![])),
        ]);
        assert_eq!(g, Green::default());
        assert_eq!(lines(&g), "");
        assert_eq!(exit_code(&Ok(g)), 0);
        let g = missing_of(vec![
            ("clippy".into(), Some(vec!["b".into()])),
            ("nextest".into(), Some(vec!["a".into(), "b".into()])),
        ]);
        assert_eq!(g.missing.len(), 3);
        assert_eq!(
            lines(&g),
            "MISSING clippy b\nMISSING nextest a\nMISSING nextest b\n"
        );
        assert_eq!(exit_code(&Ok(g)), 1);
    }

    // [D] pure
    #[test]
    fn run_submits_only_the_missing_stages() {
        let g = Green {
            missing: vec![
                ("nextest".into(), "a".into()),
                ("nextest".into(), "b".into()),
                ("deny".into(), ".".into()),
            ],
            ..Green::default()
        };
        assert_eq!(run_stages(&g), ["nextest", "deny"]);
        assert!(run_stages(&Green::default()).is_empty());
    }

    // [D] pure: a unit that is green by the whole-tree pass says so: its rule is not a manifest
    #[test]
    fn lines_name_the_rule_of_a_unit_green_by_the_tree_pass() {
        let g = Green {
            by_tree: vec![("nextest".into(), "sandbox".into())],
            ..Green::default()
        };
        let text = lines(&g);
        assert!(
            text.contains("NOTE nextest sandbox: green by the whole-tree pass"),
            "{text}"
        );
        assert!(!text.contains("MISSING"), "{text}");
    }

    // [D] pure: a traced stage whose runner facts are unknown is missing, and the line says why: the user must not read it
    // as an old record
    #[test]
    fn a_traced_stage_with_no_runner_facts_says_so() {
        let mut g = missing_of(vec![("nextest".into(), Some(vec!["a".into()]))]);
        g.no_facts = vec!["nextest".into()];
        assert_eq!(
            lines(&g),
            "MISSING nextest a\nNOTE nextest: no runner's facts are known, so its recorded units are missing\n"
        );
        assert_eq!(exit_code(&Ok(g)), 1);
    }

    // [D] pure: a stage the store has no unit list for at this tree (no gate run listed it, as on a new tree) is never
    // assumed green and is not "no answer": it is missing whole, so `--run` submits it
    #[test]
    fn a_stage_with_no_unit_list_is_missing_whole() {
        let g = missing_of(vec![
            ("fmt".into(), Some(vec![])),
            ("clippy".into(), None),
            ("nextest".into(), Some(vec!["a".into()])),
        ]);
        assert_eq!(lines(&g), "MISSING clippy\nMISSING nextest a\n");
        assert_eq!(run_stages(&g), ["clippy", "nextest"]);
        assert_eq!(exit_code(&Ok(g)), 1);
    }

    // [D] pure (R2): the output of a stage's pass is the `outputs/` folder of the job that passed; when it is not there
    // (the job was pruned, or the stage returns nothing) the answer names the stage and the command that makes it
    #[test]
    fn a_stages_output_is_its_jobs_outputs_folder_or_what_to_run() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let job = t.path().join("j1");
            eitri::fs::create_dir_all(b, job.join("outputs/xtask-out")).unwrap();
            assert_eq!(
                output_dir(b, &job, "xtask-bin", "/w/wt").unwrap(),
                job.join("outputs")
            );
            let gone = t.path().join("j2");
            eitri::fs::create_dir_all(b, &gone).unwrap();
            let e = output_dir(b, &gone, "xtask-bin", "/w/wt")
                .unwrap_err()
                .to_string();
            assert!(e.contains("xtask-bin"), "{e}");
            assert!(
                e.contains("ratatoskr jobs check /w/wt xtask-bin"),
                "it names the command: {e}"
            );
            assert!(e.contains(&no_pass_text("xtask-bin", "/w/wt")), "{e}");
        })
        .unwrap();
    }

    // [D] pure
    #[test]
    fn no_answer_exits_2() {
        assert_eq!(
            exit_code(&Err(villa::Error::io("the hub is not running"))),
            2
        );
    }

    fn pack(gate: &str) -> String {
        format!(
            r#"jobs = 1
project = "p"

[[stage]]
name = "clippy"
run = ["lint"]

[[stage]]
name = "deny"
run = ["audit"]
{gate}
"#
        )
    }

    struct Fixed {
        tree: Option<String>,
        base: Option<String>,
    }

    impl Source for Fixed {
        fn tree(&self, _b: &saman::Blocking) -> villa::Result<Option<String>> {
            Ok(self.tree.clone())
        }
        fn base(&self, _b: &saman::Blocking) -> villa::Result<Option<String>> {
            Ok(self.base.clone())
        }
        fn overlay(&self, _b: &saman::Blocking) -> villa::Result<Option<String>> {
            Ok(None)
        }
        fn presets(&self, _role: Role) -> villa::Result<Vec<(String, String)>> {
            Ok(vec![])
        }
        fn base_files(&self) -> &dyn crate::runners::netid::Files {
            &crate::runners::netid::NoFiles
        }
    }

    // [D] pure
    #[test]
    fn no_gate_exits_2() {
        saman::entry(|b| {
            let src = Fixed {
                tree: Some(pack("")),
                base: Some(pack("")),
            };
            let err = gate_of(b, &src).unwrap_err();
            assert!(err.to_string().contains("[gate]"), "{err}");
            assert_eq!(exit_code(&Err(err)), 2);
            // no project file at all
            let src = Fixed {
                tree: None,
                base: None,
            };
            assert!(gate_of(b, &src).is_err());
        })
        .unwrap();
    }

    // [D] pure: a branch that loosens its own gate does not loosen it for a gate: the base's file decides
    #[test]
    fn the_gate_comes_from_the_base() {
        saman::entry(|b| {
            let strict =
                pack("\n[gate]\nstages = [\"clippy\", \"deny\"]\nmax-age = { deny = \"24h\" }\n");
            let loose = pack("\n[gate]\nstages = [\"clippy\"]\n");
            let src = Fixed {
                tree: Some(loose),
                base: Some(strict),
            };
            let got = gate_of(b, &src).unwrap();
            assert_eq!(
                got,
                [
                    ("clippy".to_string(), None),
                    ("deny".to_string(), Some(24 * 3600))
                ]
            );
        })
        .unwrap();
    }
}
