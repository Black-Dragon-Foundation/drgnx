//! `[defaults]`: what a default may say. It fills the fields that a stage leaves out, so the rules of a stage's own fields
//! are its rules ([`commands`]), and what breaks one is refused at its own line.

use forseti::Canon;
use toml_edit::{Item, TableLike};

use super::{
    Cx, FIELDS, STAGE_ONLY, artifact_only, collect_strings, command_placeholders, env_pairs,
    item_canon,
};

/// What the commands, the folder and the environment of T say, a stage's or an artifact's (ARTIFACT, a FETCH among
/// them): the placeholders that it may not use, and an `env` value that is no string.
pub(super) fn commands(cx: &mut Cx, t: &dyn TableLike, artifact: bool, fetch: bool) {
    for k in ["run", "build", "steps", "dir"] {
        if let Some(v) = t.get(k) {
            command_placeholders(cx, v, fetch && k == "steps");
        }
    }
    let env = t.get("env");
    if let Some(e) = env {
        env_pairs(cx, e, "env");
    }
    if artifact {
        return;
    }
    for k in ["run", "build", "dir"] {
        if let Some(v) = t.get(k) {
            let mut all = vec![];
            collect_strings(v, &mut all);
            for s in all {
                artifact_only(cx, v.span(), &s);
            }
        }
    }
    if let Some(e) = env.and_then(|e| e.as_table_like()) {
        for (_, v) in e.iter() {
            if let Some(s) = v.as_str() {
                artifact_only(cx, v.span(), s);
            }
        }
    }
}

/// The table `[defaults]` in ITEM. A default that no stage could say refuses the whole pack: every stage that leaves the
/// field out would have it.
pub(super) fn read(cx: &mut Cx, item: &Item) -> Canon {
    if let Some(t) = item.as_table_like() {
        cx.keys(t, &[FIELDS, STAGE_ONLY], "`[defaults]`");
        let before = cx.refusals.len();
        commands(cx, t, false, false);
        let refused = cx.refusals.split_off(before);
        cx.errs.extend(refused.into_iter().map(|r| r.error));
    }
    item_canon(cx, item).unwrap_or(Canon::Plist(vec![]))
}

#[cfg(test)]
mod tests {
    use super::super::lint;

    /// [D] pure: a default is read by the rules of the stages that it fills: a name that is no placeholder, one that only an
    /// artifact's build has, and a value that is no string are refused at the line of the default
    #[test]
    fn a_default_is_checked_as_the_stage_that_it_fills() {
        let of = |default: &str| {
            let text = format!(
                "jobs = 1\nproject = \"t\"\n[defaults]\n{default}\n[[stage]]\nname = \"s\"\nrun = [\"true\"]\n"
            );
            lint(&text, "jobs.toml")
        };
        assert_eq!(of(r#"env = { CI = "{jobs}", K = "{key:NAME}" }"#), []);
        for (default, word) in [
            (
                r#"env = { A = "{no-such}" }"#,
                "unknown placeholder `{no-such}`",
            ),
            (r#"env = { A = 1 }"#, "`env.A` is a string"),
            (r#"env = { A = "{build}" }"#, "an artifact build's folder"),
            (r#"dir = "{no-such}""#, "unknown placeholder `{no-such}`"),
            (r#"run = ["echo", "{key:NAME}"]"#, "allowed only in `env`"),
        ] {
            let e = of(default);
            assert!(
                e.iter().any(|e| e.line == 4 && e.msg.contains(word)),
                "{default}: {e:?}"
            );
        }
    }
}
