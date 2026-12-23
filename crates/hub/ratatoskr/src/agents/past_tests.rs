//! The rows of past sessions that build a hub front: a resume through the mock ACP agent, and what the hub's side of
//! the past sessions refuses.

use crate::agents::past::{DB, open, resume, scan_now, search};
use crate::agents::session::attach_tests::Fx;
use crate::dispatch::Caller;
use fylgja::past::fixture::claude_lines;
use runstav::methods::past::{PastProvider, PastRef, PastResume, PastRoute, PastSearch};
use serde_json::json;
use std::path::PathBuf;

const ID: &str = "5f0c1e2a-0000-4000-8000-0000000000aa";

/// The user, as the editor calls.
fn user() -> Caller {
    Caller {
        class: runstav::registry::Class::User,
        sid: None,
        job: None,
        conn_id: 1,
    }
}

/// A resume of the session [`ID`] with PROFILE.
fn resume_of(route: PastRoute, profile: &str) -> PastResume {
    PastResume {
        provider: PastProvider::Claude,
        id: runstav::types::Bounded(ID.into()),
        route,
        profile: Some(runstav::types::Bounded(profile.into())),
    }
}

/// A past Claude session of FX's work folder, written where Claude Code keeps it and indexed: its file.
async fn past_session(fx: &Fx) -> PathBuf {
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
        .join(format!("{ID}.jsonl"));
    eitri::fs::create_dir_all_async(file.parent().unwrap())
        .await
        .unwrap();
    eitri::fs::write_async(
        &file,
        claude_lines(ID, cwd.to_str().unwrap(), "count the apples"),
    )
    .await
    .unwrap();
    fx.front.refresh_settings().await;
    assert_eq!(scan_now(&*fx.front).await.unwrap(), 1);
    file
}

/// A past Claude session resumed through the mock `claude-agent-acp` (`ratatoskr-mock acp --as claude`, a real
/// process) on each route: the hub sends `session/resume` with the CLI's own id (never a drgnx one) and the session's
/// cwd, and the mock, which resumes only a conversation that is where Claude Code reads it, starts the session.
async fn resume_through_the_mock(route: PastRoute) {
    let fx = Fx::open().await;
    past_session(&fx).await;
    let cwd = fx.work();
    let done = resume(&*fx.front, &user(), resume_of(route, "mock-claude"))
        .await
        .expect("the resume starts a session");
    assert_ne!(done.session, ID, "the drgnx id is not the CLI's");
    let logged = fx.logged("a.log", "session/resume").await;
    assert_eq!(logged.len(), 1, "{logged:?}");
    assert_eq!(logged[0]["sessionId"], json!(ID), "the CLI's own id");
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

/// Past sessions turned off (`agents.history`): the index is deleted, and no past session is searched, opened or
/// resumed.
#[test]
fn past_sessions_off_refuse_and_delete_the_index() {
    saman::block_on_current(async move {
        let fx = Fx::open().await;
        past_session(&fx).await;
        let db = fx.dir.path().join("hub").join(DB);
        assert!(eitri::fs::exists_async(&db).await.unwrap(), "indexed");
        let file = fx.dir.path().join("config").join("settings.toml");
        let text = eitri::fs::read_to_string_async(&file).await.unwrap();
        eitri::fs::write_async(&file, format!("{text}agents.history = false\n"))
            .await
            .unwrap();
        fx.front.refresh_settings().await;
        let query: PastSearch = serde_json::from_value(json!({"query": "apples"})).unwrap();
        let session = PastRef {
            provider: PastProvider::Claude,
            id: runstav::types::Bounded(ID.into()),
        };
        let refused = [
            search(&*fx.front, &user(), query).await.map(drop),
            open(&*fx.front, &user(), session).await.map(drop),
            resume(
                &*fx.front,
                &user(),
                resume_of(PastRoute::Copy, "mock-claude"),
            )
            .await
            .map(drop),
        ];
        for got in refused {
            let e = got.expect_err("past sessions are off");
            assert!(e.message.contains("past sessions are off"), "{}", e.message);
        }
        assert!(
            !eitri::fs::exists_async(&db).await.unwrap(),
            "no index left"
        );
        fx.front.end_now().await;
    })
}

/// A session file, or a folder on its way, that became a link out of the CLI's root after the scan is not read: the
/// resume is refused by the file's real path.
#[test]
fn a_resume_through_a_link_out_of_the_clis_root_is_refused() {
    saman::block_on_current(async move {
        for folder in [false, true] {
            let fx = Fx::open().await;
            let file = past_session(&fx).await;
            let out = fx.dir.path().join("outside");
            eitri::fs::create_dir_all_async(&out).await.unwrap();
            // what moves out of the root, and leaves a link in its place
            let (at, to) = if folder {
                (file.parent().unwrap().to_path_buf(), out.join("project"))
            } else {
                (file.clone(), out.join("session.jsonl"))
            };
            eitri::fs::rename_async(&at, &to).await.unwrap();
            eitri::fs::symlink_async(&to, &at).await.unwrap();
            let got = resume(
                &*fx.front,
                &user(),
                resume_of(PastRoute::Copy, "mock-claude"),
            )
            .await;
            let e = got.expect_err("a link out of the root is not read");
            let want = if folder {
                "is not under"
            } else {
                "is not a regular file"
            };
            assert!(e.message.contains(want), "{}", e.message);
            assert!(fx.front.core.agents.granted().is_empty(), "no grant");
            fx.front.end_now().await;
        }
    })
}

/// A resume whose session cannot start leaves no grant behind for the new session id.
#[test]
fn a_resume_that_cannot_start_keeps_no_grant() {
    saman::block_on_current(async move {
        let fx = Fx::open().await;
        past_session(&fx).await;
        let got = resume(
            &*fx.front,
            &user(),
            resume_of(PastRoute::Copy, "no-such-profile"),
        )
        .await;
        assert!(got.is_err(), "no such profile");
        assert!(fx.front.core.agents.granted().is_empty(), "no grant");
        fx.front.end_now().await;
    })
}
