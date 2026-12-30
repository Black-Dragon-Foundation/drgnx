//! `git/remote` (`laekr::git_actions`): the editor that asked hears how the command ended.

use crate::runner::graph_plan_tests::front;
use laekr::git_actions::remote;
use laekr::host::Host;
use serde_json::{Value, json};
use std::sync::Arc;

#[test]
fn a_remote_command_tells_its_editor_how_it_ended() {
    saman::block_on_current(async move {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        let at = repo.clone();
        crate::clock::blocking(move |b| {
            eitri::fs::create_dir_all(b, &at).unwrap();
            let made = crate::proc::Command::new("git")
                .args(["init", "-q"])
                .current_dir(&at)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .output(b)
                .unwrap();
            assert!(made.status.success(), "{made:?}");
        })
        .await
        .unwrap();
        let f = Arc::new(front(dir.path()).await);
        let host: Arc<dyn Host> = f.clone();
        f.core.git.bind(Arc::downgrade(&host));
        // no login shell of the machine is read in a test
        f.shell_env
            .replace(vec![("SHELL".to_owned(), "/nonexistent/sh".to_owned())]);
        let out = Arc::new(crate::conn::Outbox::new(7));
        f.editors.subscribe(7, out.clone());
        let mut caller = crate::runner::user();
        caller.conn_id = 7;
        // a fetch of a repository with no remote succeeds, so the command ends `done`
        let p = serde_json::from_value(json!({"root": repo, "op": "fetch"})).unwrap();
        remote(&*f, &caller, p, None).await.unwrap();
        let mut states: Vec<String> = Vec::new();
        skuld::wait_until_async("the remote command's end reaches the editor", 30, || {
            states.extend(out.take_lines().iter().filter_map(|l| {
                let ev: Value = serde_json::from_str(l.trim()).ok()?;
                (ev["event"] == "scm-remote")
                    .then(|| ev["data"]["state"].as_str())?
                    .map(str::to_owned)
            }));
            let ended = states.iter().any(|s| s != "running").then_some(());
            async move { ended }
        })
        .await;
        assert_eq!(states, ["running", "done"]);
        f.end_now().await;
    })
}
