//! `[defaults]`: what a default may say. It fills the fields that a stage leaves out, so the rules of a stage's own fields
//! are its rules, and what breaks one is refused at its own line.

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
