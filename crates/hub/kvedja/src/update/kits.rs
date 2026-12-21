//! The agent kits after an update (update design, rule 4): once the new version passed its check, the update asks the new
//! version's `agents setup --kind K --user --check` about each agent CLI whose user files hold drgnx's server, and says
//! what differs and the command that writes it. It writes nothing: the agent files are the user's (they may have taken
//! drgnx's server or hooks out on purpose), so only the user's own `agents setup` changes them.

/// One kit that the new version would write differently.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KitDrift {
    /// The agent CLI (`claude`, `opencode`, `zed`).
    pub kind: String,
    /// What `agents setup --check` printed: each file and what changes in it.
    pub text: String,
}

/// What the answer of `agents setup --kind KIND --user --check` says: exit 0 the kit is current (none), exit 1 it differs
/// (OUT is the plan it printed); any other end is an error that names the kind and ERR.
pub fn drift_of(
    _kind: &str,
    _exit: Option<i32>,
    _out: &str,
    _err: &str,
) -> villa::Result<Option<KitDrift>> {
    Ok(None)
}

/// The lines the update says for DRIFTS: for each kit, that it differs and nothing was written, the plan, and the command
/// that writes it. None when every kit is current.
pub fn lines(_drifts: &[KitDrift]) -> Vec<String> {
    vec![]
}

#[cfg(test)]
mod tests {
    //! test-pattern: pure (D).
    use super::*;

    #[test]
    fn a_kit_check_says_current_differs_or_failed_by_its_exit() {
        assert_eq!(
            drift_of("claude", Some(0), "the claude kit is current\n", "").unwrap(),
            None
        );
        let plan = "/h/.claude.json\n  - update the MCP server drgnx\nout of date: run `ratatoskr agents setup` to write it\n";
        assert_eq!(
            drift_of("zed", Some(1), plan, "").unwrap(),
            Some(KitDrift {
                kind: "zed".into(),
                text: plan.trim_end().into(),
            })
        );
        let e = drift_of("opencode", Some(2), "", "HOME is not set")
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("opencode") && e.contains("HOME is not set"),
            "{e}"
        );
        let e = drift_of("claude", None, "", "").unwrap_err().to_string();
        assert!(e.contains("claude"), "{e}");
    }

    #[test]
    fn a_kit_that_differs_is_told_with_its_plan_and_the_command_and_nothing_is_written() {
        assert!(lines(&[]).is_empty());
        let said = lines(&[KitDrift {
            kind: "claude".into(),
            text: "/h/.claude/settings.json\n  - update the shell hooks of Stop".into(),
        }])
        .join("\n");
        for part in [
            "claude",
            "nothing was written",
            "  - update the shell hooks of Stop",
            "ratatoskr agents setup --kind claude --user",
        ] {
            assert!(said.contains(part), "{part}: {said}");
        }
    }
}
