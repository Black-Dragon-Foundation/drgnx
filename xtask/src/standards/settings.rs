//! The rule `setting-facts`: the shipped defaults load. Each `[[setting]]` table of `settings/defaults.toml` has what the
//! editor and the hub ask of it (a title, a group, a reach, a text, a default that fits). The check is their own reader
//! ([`skipan::define_shipped`]), so the rule and the product cannot differ. Without it a join of two branches compiles
//! and every program of it stops at its start. The rule also asks a value for each setting of the hub that is not none
//! by default (the rows of `hattr`'s facts, read as text: xtask does not build the hub).

use std::path::Path;

use super::Finding;

/// The file of the shipped defaults, from the root of the repository.
pub(super) const FILE: &str = "settings/defaults.toml";

/// The first fault that the reader finds in TEXT, the shipped defaults.
fn finding(text: &str) -> Option<Finding> {
    let why = skipan::define_shipped(&skipan::Settings::new(), text).err()?;
    Some(at(format!("the shipped defaults do not load: {why}")))
}

fn at(message: String) -> Finding {
    Finding {
        file: FILE.into(),
        line: 1,
        id: "standards".into(),
        rule: "setting-facts".into(),
        message,
        krate: None,
    }
}

/// The hub's settings, one `row("KEY", ..)` each, and the list of those that are none by default.
const FACTS: &str = "crates/hub/hattr/src/facts.rs";

/// The keys that FACTS (the source of the hub's facts) names and TEXT (the shipped defaults) has no value for. The hub's
/// values do not load without them, so every program stops at its start.
fn missing(text: &str, facts: &str) -> Vec<Finding> {
    let Ok(table) = toml::from_str::<toml::Table>(text) else {
        // the reader says what is wrong with the file
        return Vec::new();
    };
    let has = |key: &str| {
        let mut parts = key.split('.');
        let first = parts.next().and_then(|p| table.get(p));
        parts.try_fold(first?, |v, p| v.get(p)).map(|_| ())
    };
    let unset: Vec<&str> = facts
        .split_once("\nconst UNSET: &[&str] = &[")
        .and_then(|(_, rest)| rest.split_once("];"))
        .map(|(list, _)| list.split('"').skip(1).step_by(2).collect())
        .unwrap_or_default();
    facts
        .lines()
        .filter_map(|line| line.trim_start().strip_prefix("row(\"")?.split('"').next())
        .filter(|key| has(key).is_none() && !unset.contains(key))
        .map(|key| {
            at(format!(
                "the hub reads `{key}` and the shipped defaults have no value for it (or add it to `UNSET` of {FACTS})"
            ))
        })
        .collect()
}

/// The findings of the run over ROOT. CHANGED: the files of a `--changed` run (none: a full run).
pub(super) fn check(
    b: &saman::Blocking,
    root: &Path,
    changed: Option<&[std::path::PathBuf]>,
) -> Vec<Finding> {
    let ours = |p: &std::path::PathBuf| p == Path::new(FILE) || p == Path::new(FACTS);
    if changed.is_some_and(|c| !c.iter().any(ours)) {
        return Vec::new();
    }
    // a tree with no such file (a test's small workspace) has nothing to load
    let Ok(text) = eitri::fs::read_to_string(b, root.join(FILE)) else {
        return Vec::new();
    };
    let mut found: Vec<Finding> = finding(&text).into_iter().collect();
    if let Ok(facts) = eitri::fs::read_to_string(b, root.join(FACTS)) {
        found.extend(missing(&text, &facts));
    }
    found
}

#[cfg(test)]
mod tests {
    use super::{finding, missing};

    /// Catches: a setting that the code reads and that a join left with no default, which ends every program at its start.
    #[test]
    fn a_setting_with_no_row_is_a_finding() {
        let facts = "\nconst UNSET: &[&str] = &[\n    \"a.none\",\n];\n    row(\"a.b\", \"B\"),\n    row(\"a.none\", \"N\"),\n    row(\"a.gone\", \"G\"),\n";
        let found = missing("[a]\nb = 1\n", facts);
        assert_eq!(found.len(), 1);
        assert!(found[0].message.contains("`a.gone`"), "{}", found[0]);
    }

    /// Catches: a setting that a branch adds with no group passes every check of the tree and stops the editor at its
    /// start.
    #[test]
    fn a_setting_with_no_group_is_a_finding() {
        let row = |group: &str| {
            format!(
                "[[setting]]\nname = \"a.b\"\nkind = \"bool\"\ndefault = false\ndoc = \"D.\"\ntitle = \"T\"\n{group}reach = \"app\"\n"
            )
        };
        assert!(finding(&row("group = \"Editor\"\n")).is_none());
        let found = finding(&row("")).expect("a finding");
        assert!(found.message.contains("`a.b` has no group"), "{found}");
    }
}
