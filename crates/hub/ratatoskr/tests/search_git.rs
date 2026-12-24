//! What the search's git takes from the environment that the hub was started in.
//!
//! test-pattern: handshake (C): the wait is on the index of the project (`Asks::indexed`), whose deadline only bounds a
//! failure.

use crate::search_deny::{Asks, project, ready};
use crate::support::Root;
use serde_json::{Value, json};
use std::path::Path;

fn symbols(asks: &mut Asks, root: &Path, name: &str) -> Vec<Value> {
    let a = asks.call("search/symbols", json!({"root": root, "name": name}));
    a["result"]["symbols"]
        .as_array()
        .unwrap_or_else(|| panic!("{a}"))
        .clone()
}

/// Pattern C. A hub that was started from a git hook has the hook's `GIT_DIR`: the project that a question names is the one
/// that is searched. The user's own git config still counts when only `GIT_CONFIG_GLOBAL` says where it is.
#[test]
fn a_git_dir_of_the_hub_is_not_the_projects_and_the_users_config_still_counts() {
    saman::entry(|b| {
        let mut root = Root::new(b);
        let (proj, _wt) = project(b, &root);
        eitri::fs::write(b, proj.join("shy.rs"), "pub fn dormouse_hide() {}\n").unwrap();
        let home = root.dir.path().join("h");
        let other = home.join("other");
        eitri::fs::create_dir_all(b, &other).unwrap();
        let done = ratatoskr::proc::Command::new("git")
            .arg("-C")
            .arg(&other)
            .args(["init", "-q"])
            .status(b)
            .unwrap();
        assert!(done.success());
        let (config, ignored) = (home.join("own.gitconfig"), home.join("own.ignore"));
        // git still lists a file that it tracks, though a rule ignores it: only the project's own repository tracks this one
        eitri::fs::write(b, &ignored, "shy.rs\nden/burrow.rs\n").unwrap();
        let text = format!("[core]\n\texcludesFile = {}\n", ignored.display());
        eitri::fs::write(b, &config, text).unwrap();
        for (name, value) in [
            ("GIT_DIR", other.join(".git")),
            ("GIT_CONFIG_GLOBAL", config),
        ] {
            root.extra.push((name.into(), value.display().to_string()));
        }

        let (hub, c) = ready(b, &root);
        let mut asks = Asks::new(c);
        asks.indexed(&proj, "wombat_rest");
        let tracked = symbols(&mut asks, &proj, "quokka_dig");
        assert_eq!(tracked.len(), 1, "{tracked:?}");
        let hidden = symbols(&mut asks, &proj, "dormouse_hide");
        assert!(hidden.is_empty(), "{hidden:?}");
        hub.end(b);
    })
    .unwrap();
}
