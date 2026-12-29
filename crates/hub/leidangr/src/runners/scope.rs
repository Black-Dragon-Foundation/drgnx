//! The build scope of a check (docs/develop/ci.md, "Build scope"): when the filter of a stage names its packages
//! (`nextest=package(sleipnir)`), the stages that compile for it build those packages only, not the workspace. Pure.
//!
//! The pack says where the scope comes from and what it fills:
//! - `scope-from = "STAGE"` on a stage: the selector of STAGE in the same check decides the scope
//!   ([`forseti::filterset::packages`] reads it; this crate reads no `Cargo.toml`).
//! - `{scope}` in a stage's `run`: `-p A -p B` for a scope, `--workspace` for none.
//! - `{scope-features}` in a stage's `run`: the stage's `scope-features` (a table: package to its features) for the
//!   packages of the scope, or for every package when there is no scope. With no feature left, the `--features` item
//!   before it goes too (`cargo --features pkg/f` fails when `pkg` is not selected).
//!
//! A gate (`--role gate`) and a check with no filter have no scope: they build the whole workspace, as before.

use std::collections::BTreeMap;

use forseti::{Canon, Role};
use sha2::{Digest, Sha256};

use super::check::Word;

/// The packages the check builds, or none for the whole workspace: the selector of the stage CANON's `scope-from` names,
/// among WORDS, read as a nextest filterset.
pub fn of(canon: &Canon, words: &[Word], role: Role) -> Option<Vec<String>> {
    if role == Role::Gate {
        return None;
    }
    let Some(Canon::Str(from)) = canon.get("scope-from") else {
        return None;
    };
    let select = words.iter().find(|w| &w.stage == from)?.select.as_deref()?;
    match forseti::dialect::rows_of(select).as_slice() {
        [one] => forseti::filterset::packages(one.strip_prefix("expr:")?),
        _ => None,
    }
}

/// The pool share SHARE of a check with SCOPE: a scoped build unifies features its own way, so its pool folder is its own
/// (the stages of one scope share it, and a scratch artifact that views the share of such a stage takes its salt too). The one
/// place that salts a share.
pub fn share(share: &str, scope: &Option<Vec<String>>) -> String {
    match scope {
        Some(p) if !share.is_empty() => format!("{share}-{}", salt(p)),
        _ => share.to_string(),
    }
}

/// The share of the stage E in a check with SCOPE. A stage that names no `outputs-share` is its own share: a build never
/// starts from the output of a lint, where nothing that it needs is compiled.
pub fn share_of(e: &vordr::jobs::Entry, scope: &Option<Vec<String>>) -> String {
    match e.outputs_share.as_str() {
        "" => share(&format!("stage-{}", e.name), scope),
        word => share(word, scope),
    }
}

/// The note for a stage with a `scope-from` whose check has a filter but no scope.
pub fn note(canon: &Canon, words: &[Word], role: Role) -> Option<String> {
    let Some(Canon::Str(from)) = canon.get("scope-from") else {
        return None;
    };
    let filtered = words.iter().any(|w| &w.stage == from && w.select.is_some());
    (filtered && role != Role::Gate && of(canon, words, role).is_none()).then(|| {
        "the whole workspace builds: add package(…) to the filter to build less (docs/develop/ci.md, \"Build scope\")"
            .to_string()
    })
}

/// ARGV with `{scope}` and `{scope-features}` filled for PACKAGES (none: the workspace) and the stage's FEATURES.
pub fn expand(
    argv: Vec<String>,
    packages: Option<&[String]>,
    features: &BTreeMap<String, Vec<String>>,
) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(argv.len());
    for a in argv {
        match a.as_str() {
            "{scope}" => match packages {
                Some(p) => {
                    for x in p {
                        out.push("-p".into());
                        out.push(x.clone());
                    }
                }
                None => out.push("--workspace".into()),
            },
            "{scope-features}" => {
                let list: Vec<&str> = features
                    .iter()
                    .filter(|(pkg, _)| packages.is_none_or(|p| p.contains(pkg)))
                    .flat_map(|(_, f)| f.iter().map(String::as_str))
                    .collect();
                if list.is_empty() {
                    if out.last().is_some_and(|l| l == "--features") {
                        out.pop();
                    }
                } else {
                    out.push(list.join(","));
                }
            }
            _ => out.push(a),
        }
    }
    out
}

/// The stage's `scope-features`: package to features.
pub fn features_of(canon: &Canon) -> BTreeMap<String, Vec<String>> {
    let Some(Canon::Plist(kv)) = canon.get("scope-features") else {
        return BTreeMap::new();
    };
    kv.iter()
        .map(|(pkg, v)| {
            let list = match v {
                Canon::List(l) => l
                    .iter()
                    .filter_map(|x| match x {
                        Canon::Str(s) => Some(s.clone()),
                        _ => None,
                    })
                    .collect(),
                Canon::Str(s) => vec![s.clone()],
                _ => vec![],
            };
            (pkg.clone(), list)
        })
        .collect()
}

/// Twelve hex digits of the scope, for a name: a scoped build has its own feature unification, so its pool folder and
/// its stage identity are its own.
pub fn salt(packages: &[String]) -> String {
    let d = Sha256::digest(packages.join(",").as_bytes());
    d.iter().take(6).map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(l: &[&str]) -> Vec<String> {
        l.iter().map(|x| x.to_string()).collect()
    }

    fn canon(from: Option<&str>) -> Canon {
        Canon::Plist(
            from.map(|f| ("scope-from".to_string(), Canon::Str(f.into())))
                .into_iter()
                .collect(),
        )
    }

    fn word(stage: &str, select: Option<&str>) -> Word {
        Word {
            stage: stage.into(),
            select: select.map(String::from),
        }
    }

    fn feats() -> BTreeMap<String, Vec<String>> {
        BTreeMap::from([
            ("ferja".to_string(), s(&["ferja/test-hooks"])),
            ("ratatoskr".to_string(), s(&["ratatoskr/test-hooks"])),
        ])
    }

    // [D] pure: the scope is the packages of the selector of the `scope-from` stage; a gate, no filter, a name list and
    // a filter that may select any package have none
    #[test]
    fn the_scope_comes_from_the_selector_of_the_stage_scope_from_names() {
        let c = canon(Some("nextest"));
        let w = |sel: Option<&str>| vec![word("build", None), word("nextest", sel)];
        assert_eq!(
            of(&c, &w(Some("package(sleipnir)")), Role::Author),
            Some(s(&["sleipnir"]))
        );
        assert_eq!(
            of(&c, &w(Some("expr:package(a) | package(b)")), Role::Author),
            Some(s(&["a", "b"]))
        );
        assert_eq!(of(&c, &w(Some("package(sleipnir)")), Role::Gate), None);
        assert_eq!(of(&c, &w(None), Role::Author), None);
        assert_eq!(of(&c, &w(Some("a,b")), Role::Author), None);
        assert_eq!(
            of(&c, &w(Some("package(a) | test(/x/)")), Role::Author),
            None
        );
        assert_eq!(of(&canon(None), &w(Some("package(a)")), Role::Author), None);
        assert_eq!(
            of(&c, &[word("build", Some("package(a)"))], Role::Author),
            None
        );
    }

    // [D] pure: a filter with no scope says how to build less; no filter, a gate and a scope say nothing
    #[test]
    fn a_filter_with_no_scope_says_how_to_build_less() {
        let c = canon(Some("nextest"));
        let w = |sel: Option<&str>| vec![word("nextest", sel)];
        assert!(
            note(&c, &w(Some("test(/x/)")), Role::Author)
                .unwrap()
                .contains("add package(")
        );
        assert_eq!(note(&c, &w(None), Role::Author), None);
        assert_eq!(note(&c, &w(Some("test(/x/)")), Role::Gate), None);
        assert_eq!(note(&c, &w(Some("package(a)")), Role::Author), None);
    }

    // [D] pure: `{scope}` is `-p` items or `--workspace`; `{scope-features}` keeps the features of the selected
    // packages and drops the flag when none is left
    #[test]
    fn the_run_items_fill_for_a_scope_and_for_the_workspace() {
        let run = s(&[
            "cargo",
            "build",
            "{scope}",
            "--features",
            "{scope-features}",
            "-j",
            "4",
        ]);
        assert_eq!(
            expand(run.clone(), None, &feats()),
            s(&[
                "cargo",
                "build",
                "--workspace",
                "--features",
                "ferja/test-hooks,ratatoskr/test-hooks",
                "-j",
                "4"
            ])
        );
        assert_eq!(
            expand(run.clone(), Some(&s(&["sleipnir", "ratatoskr"])), &feats()),
            s(&[
                "cargo",
                "build",
                "-p",
                "sleipnir",
                "-p",
                "ratatoskr",
                "--features",
                "ratatoskr/test-hooks",
                "-j",
                "4"
            ])
        );
        assert_eq!(
            expand(run, Some(&s(&["sleipnir"])), &feats()),
            s(&["cargo", "build", "-p", "sleipnir", "-j", "4"])
        );
    }

    // [D] pure: another set of packages has another salt
    #[test]
    fn a_scope_has_a_name_of_its_own() {
        assert_eq!(salt(&s(&["a"])).len(), 12);
        assert_ne!(salt(&s(&["a"])), salt(&s(&["a", "b"])));
        assert_eq!(salt(&s(&["a", "b"])), salt(&s(&["a", "b"])));
    }
}
