//! `ratatoskr jobs green`: whether a tree is green (drgnx-green's equal, for any project). It reads the project file's
//! `[gate]` (from the tree's base, as gates read packs), computes the tree's keys, and asks for a record of every unit of
//! every gate stage, each within the stage's `max-age`. The core knows no stage name. Pure: the tree's keys and the
//! records come as parameters.
//!
//! Exit codes: 0 green, 1 something is missing, 2 no answer (no hub, no project file, no `[gate]`, key material failed).
//! A stage that was never recorded is never assumed green.

use std::collections::BTreeMap;

use forseti::Role;
use vordr::jobs::JobPack;

use super::jobpack::Source;

/// One stage of the gate with the keys of its units at this tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GateStage {
    pub stage: String,
    /// A record older than this counts as missing.
    pub max_age: Option<u64>,
    /// `unit -> key`.
    pub units: BTreeMap<String, String>,
}

/// What a tree lacks.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Green {
    /// `(stage, unit)`, in the gate's order.
    pub missing: Vec<(String, String)>,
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
pub fn gate_of(src: &dyn Source) -> villa::Result<Vec<(String, Option<u64>)>> {
    let found = super::jobpack::discover(Role::Gate, src)?
        .ok_or_else(|| villa::Error::invalid("no project file at the base: there is no gate"))?;
    gate_stages(&found.pack)
}

/// Which units of the gate's stages lack a usable record at NOW. HAVE gives the `at` of the record of (stage, unit, key),
/// when one exists.
pub fn check(
    stages: &[GateStage],
    now: u64,
    have: &dyn Fn(&str, &str, &str) -> Option<u64>,
) -> Green {
    let mut missing = Vec::new();
    for s in stages {
        if s.units.is_empty() {
            missing.push((s.stage.clone(), String::new()));
            continue;
        }
        for (unit, key) in &s.units {
            let ok = have(&s.stage, unit, key)
                .is_some_and(|at| forseti::passkey::fresh_enough(at, now, s.max_age));
            if !ok {
                missing.push((s.stage.clone(), unit.clone()));
            }
        }
    }
    Green { missing }
}

/// The `MISSING stage unit` lines, one each.
pub fn lines(g: &Green) -> String {
    g.missing
        .iter()
        .map(|(s, u)| match u.is_empty() {
            true => format!("MISSING {s}\n"),
            false => format!("MISSING {s} {u}\n"),
        })
        .collect()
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

    fn stage(name: &str, max_age: Option<u64>, units: &[(&str, &str)]) -> GateStage {
        GateStage {
            stage: name.into(),
            max_age,
            units: units
                .iter()
                .map(|(u, k)| (u.to_string(), k.to_string()))
                .collect(),
        }
    }

    fn gate() -> Vec<GateStage> {
        vec![
            stage("clippy", None, &[("a", "ka"), ("b", "kb")]),
            stage("nextest", None, &[("a", "na"), ("b", "nb")]),
            stage("deny", Some(24 * 3600), &[(".", "kd")]),
        ]
    }

    /// Every (stage, unit, key) of the fixture at time 100.
    fn all(stage: &str, unit: &str, key: &str) -> Option<u64> {
        let known = [
            ("clippy", "a", "ka"),
            ("clippy", "b", "kb"),
            ("nextest", "a", "na"),
            ("nextest", "b", "nb"),
            ("deny", ".", "kd"),
        ];
        known.contains(&(stage, unit, key)).then_some(100)
    }

    // [D] pure
    #[test]
    fn green_is_0_only_when_every_record_exists() {
        let g = check(&gate(), 200, &all);
        assert_eq!(g, Green::default());
        assert_eq!(lines(&g), "");
        assert_eq!(exit_code(&Ok(g)), 0);
        let none = |_: &str, _: &str, _: &str| None;
        let g = check(&gate(), 200, &none);
        assert_eq!(g.missing.len(), 5);
        assert_eq!(exit_code(&Ok(g)), 1);
        // a stage that was never recorded is never assumed green: an empty gate has nothing to ask, and a gate whose
        // stage lists no unit is missing the stage itself
        let nothing = [stage("clippy", None, &[])];
        let g = check(&nothing, 200, &all);
        assert_eq!(g.missing, [("clippy".to_string(), String::new())]);
    }

    // [D] pure
    #[test]
    fn a_missing_record_is_listed() {
        // b's key moved: its clippy record is for the old one
        let moved = |stage: &str, unit: &str, key: &str| -> Option<u64> {
            if (stage, unit) == ("clippy", "b") && key == "kb" {
                None
            } else {
                all(stage, unit, key)
            }
        };
        let g = check(&gate(), 200, &moved);
        assert_eq!(g.missing, [("clippy".to_string(), "b".to_string())]);
        assert_eq!(lines(&g), "MISSING clippy b\n");
    }

    // [D] pure
    #[test]
    fn an_old_record_past_max_age_is_missing() {
        // the deny record is at 100; 24 h later and a second it is too old, a second earlier it still counts
        let at = 100 + 24 * 3600;
        assert_eq!(check(&gate(), at, &all), Green::default());
        let g = check(&gate(), at + 1, &all);
        assert_eq!(g.missing, [("deny".to_string(), ".".to_string())]);
        // a stage without a max-age never expires
        let g = check(&gate()[..2], 100 + 365 * 24 * 3600, &all);
        assert_eq!(g, Green::default());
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
        };
        assert_eq!(run_stages(&g), ["nextest", "deny"]);
        assert!(run_stages(&Green::default()).is_empty());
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
        fn tree(&self) -> villa::Result<Option<String>> {
            Ok(self.tree.clone())
        }
        fn base(&self) -> villa::Result<Option<String>> {
            Ok(self.base.clone())
        }
        fn overlay(&self) -> villa::Result<Option<String>> {
            Ok(None)
        }
        fn presets(&self, _role: Role) -> villa::Result<Vec<(String, String)>> {
            Ok(vec![])
        }
    }

    // [D] pure
    #[test]
    fn no_gate_exits_2() {
        let src = Fixed {
            tree: Some(pack("")),
            base: Some(pack("")),
        };
        let err = gate_of(&src).unwrap_err();
        assert!(err.to_string().contains("[gate]"), "{err}");
        assert_eq!(exit_code(&Err(err)), 2);
        // no project file at all
        let src = Fixed {
            tree: None,
            base: None,
        };
        assert!(gate_of(&src).is_err());
    }

    // [D] pure: a branch that loosens its own gate does not loosen it for a gate: the base's file decides
    #[test]
    fn the_gate_comes_from_the_base() {
        let strict =
            pack("\n[gate]\nstages = [\"clippy\", \"deny\"]\nmax-age = { deny = \"24h\" }\n");
        let loose = pack("\n[gate]\nstages = [\"clippy\"]\n");
        let src = Fixed {
            tree: Some(loose),
            base: Some(strict),
        };
        let got = gate_of(&src).unwrap();
        assert_eq!(
            got,
            [
                ("clippy".to_string(), None),
                ("deny".to_string(), Some(24 * 3600))
            ]
        );
    }
}
