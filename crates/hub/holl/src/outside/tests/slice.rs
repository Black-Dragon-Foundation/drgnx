//! What a manager reads of its worker's conversation with `transcript_slice`.
//!
//! test-pattern: D (a real front in a temp folder and the mock agent, a real process)

use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use super::*;

/// The mock agent is a profile of the user's settings.
async fn mock_profile(b: &saman::Blocking, w: &World) {
    let mock = skuld::workspace_bin_built(b, "domr", "ratatoskr-mock", None);
    let settings = w.dir.path().join("config").join("settings.toml");
    let text = format!(
        "agents.profiles.mock-claude.command = [{mock:?}, \"acp\", \"--as\", \"claude\"]\n"
    );
    eitri::fs::write_async(&settings, text).await.unwrap();
    eitri::fs::set_permissions_async(&settings, std::fs::Permissions::from_mode(0o600))
        .await
        .unwrap();
    w.f.refresh_settings().await;
}

/// The worker that the manager ID starts, after the user's yes to its card.
async fn worker_of(w: &World, id: &str) -> String {
    let start = || w.manager_tool(id, "agent_start", json!({"profile": "mock-claude"}));
    let ask = start().await.expect_err("the start asks the user");
    assert!(ask.contains("card 1"), "{ask}");
    w.settle(1, "allow").await;
    let got = start().await.expect("a worker");
    let got: Value = serde_json::from_str(&got).unwrap();
    got["id"].as_str().expect("the worker's id").to_owned()
}

/// Fault: the manager's `transcript_slice` answers with the slice as it is, not as a manager agent is told it.
#[test]
fn a_managers_slice_of_a_worker_names_no_private_file() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let w = world().await;
            mock_profile(b, &w).await;
            w.bind("claude", &w.root, "manager").await;
            let a = w.attach(b, &w.root).await;
            let id = a.who.id().unwrap().to_owned();
            w.outside_manager(true).await;
            let worker = worker_of(&w, &id).await;

            let mut steps = w.f.core.agents.subscribe_steps();
            w.f.core
                .agents
                .send(&worker, "say look at .env and notes.txt".into())
                .unwrap();
            // the worker's turn ends
            loop {
                // timer: deadline — a turn that never ends fails the wait; a hung turn sends no step
                let s = crate::clock::timeout(Duration::from_secs(60), steps.recv())
                    .await
                    .expect("a step in time")
                    .expect("the step bus");
                if s.session == worker && s.step.turn_id.is_some() {
                    break;
                }
            }

            let args = json!({"id": worker, "from_step": 0, "n": 50});
            let got = w
                .manager_tool(&id, "transcript_slice", args)
                .await
                .expect("the slice");
            // the reply is in the slice, with the private file's name taken out
            assert!(got.contains("notes.txt"), "{got}");
            assert!(got.contains("a private file"), "{got}");
            assert!(!got.contains(".env"), "{got}");
            w.f.end_now().await;
        })
    })
    .unwrap();
}
