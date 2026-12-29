//! A project's send mode (`runners.send`) as a job's placement reads it.

use crate::runners::queue::SendMode;
use serde_json::Value;

/// The send mode of a job's project: the value in the project's own project-local file (read from the file itself, so a
/// project that no session has served since the hub started has its choice too; `jobs project send` writes it), else the
/// value the settings have in effect for the project's names, else the default (`heavy`). A value that is no send mode is
/// no value.
pub(super) fn send_mode_from(local: Option<Value>, in_effect: Option<Value>) -> SendMode {
    let word = |v: Option<Value>| v.and_then(|v| v.as_str().and_then(SendMode::parse));
    word(local).or_else(|| word(in_effect)).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// [D] pure (batch 10 follow-up, item 1): a project's file on disk decides, whatever the settings in effect say (a hub
    /// that has just restarted has served no project, so those say the global value), and a value that is no mode is skipped
    #[test]
    fn the_project_file_decides_the_send_mode_before_any_session_served_it() {
        let m = |local: Option<Value>, eff: Option<Value>| send_mode_from(local, eff);
        assert_eq!(m(Some(json!("none")), Some(json!("heavy"))), SendMode::None);
        assert_eq!(m(Some(json!("all")), None), SendMode::All);
        assert_eq!(m(None, Some(json!("all"))), SendMode::All);
        assert_eq!(m(Some(json!("bogus")), Some(json!("all"))), SendMode::All);
        assert_eq!(m(None, None), SendMode::Heavy);
    }
}
