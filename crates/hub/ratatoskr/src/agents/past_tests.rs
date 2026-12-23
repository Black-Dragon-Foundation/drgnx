//! The rows of past sessions that build a hub front: a resume through the mock ACP agent.

use super::*;
use fylgja::past::fixture::claude_lines;
use runstav::methods::past::PastRoute;

/// A past Claude session resumed through the mock `claude-agent-acp` (`ratatoskr-mock acp --as claude`, a real
/// process) on each route: the hub sends `session/resume` with the CLI's own id (never a drgnx one) and the session's
/// cwd, and the mock, which resumes only a conversation that is where Claude Code reads it, starts the session.
async fn resume_through_the_mock(route: PastRoute) {
    use crate::agents::session::attach_tests::Fx;
    let fx = Fx::open().await;
    let id = "5f0c1e2a-0000-4000-8000-0000000000aa";
    let cwd = fx.work();
    // where claude-agent-acp's Claude Code reads it: the config dir's projects/<cwd as a folder name>/<id>.jsonl
    let folder: String = cwd
        .to_str()
        .unwrap()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let file = fx
        .dir
        .path()
        .join("home")
        .join(".claude")
        .join("projects")
        .join(&folder)
        .join(format!("{id}.jsonl"));
    eitri::fs::create_dir_all_async(file.parent().unwrap())
        .await
        .unwrap();
    eitri::fs::write_async(
        &file,
        claude_lines(id, cwd.to_str().unwrap(), "count the apples"),
    )
    .await
    .unwrap();
    fx.front.refresh_settings().await;
    assert_eq!(scan_now(&fx.front).await.unwrap(), 1);
    let caller = Caller {
        class: runstav::registry::Class::User,
        sid: None,
        job: None,
        conn_id: 1,
    };
    let done = resume(
        &fx.front,
        &caller,
        PastResume {
            provider: PastProvider::Claude,
            id: runstav::types::Bounded(id.into()),
            route,
            profile: Some(runstav::types::Bounded("mock-claude".into())),
        },
    )
    .await
    .expect("the resume starts a session");
    assert_ne!(done.session, id, "the drgnx id is not the CLI's");
    let logged = fx.logged("a.log", "session/resume").await;
    assert_eq!(logged.len(), 1, "{logged:?}");
    assert_eq!(logged[0]["sessionId"], json!(id), "the CLI's own id");
    assert_eq!(
        logged[0]["cwd"],
        json!(cwd.to_str().unwrap()),
        "the session's cwd"
    );
    assert!(
        fx.logged("a.log", "session/new").await.is_empty(),
        "never a fresh session"
    );
    fx.front.end_now().await;
}

#[test]
fn a_past_claude_session_resumes_through_the_mock_on_a_copy() {
    saman::block_on_current(async move {
        resume_through_the_mock(PastRoute::Copy).await;
    })
}

#[test]
fn a_past_claude_session_resumes_through_the_mock_on_the_original() {
    saman::block_on_current(async move {
        resume_through_the_mock(PastRoute::Original).await;
    })
}
