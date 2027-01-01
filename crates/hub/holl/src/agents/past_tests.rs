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

/// The copy that the session SID goes on in, of the past session [`ID`].
fn copy_of(fx: &Fx, sid: &str) -> PathBuf {
    kept_of(fx, sid)
        .join("claude-project")
        .join(format!("{ID}.jsonl"))
}

/// The folder that keeps them.
fn kept_of(fx: &Fx, sid: &str) -> PathBuf {
    let dirs = stjorn::host::Host::dirs(&*fx.front).get().unwrap();
    dirs.hub.join("agent-files").join(sid)
}

/// Until the mock got METHOD N times.
async fn mock_got(fx: &Fx, method: &str, n: usize) {
    let log = fx.dir.path().join("a.log");
    let word = format!("\"{method}\"");
    let got = crate::clock::blocking(move |b| {
        skuld::wait_until(&format!("{n} of {word}"), 30, || {
            let log = eitri::fs::read_to_string(b, &log).unwrap_or_default();
            (log.matches(&word).count() >= n).then_some(())
        })
    })
    .await;
    assert!(got.is_ok(), "{got:?}");
}

/// A session that went on in a copy closes, and a job wakes it: what was written in the copy is still there. The
/// original is copied one time.
#[test]
fn a_wake_keeps_what_was_written_in_the_copy() {
    saman::block_on_current(async move {
        let fx = Fx::open().await;
        past_session(&fx).await;
        let done = resume(
            &*fx.front,
            &user(),
            resume_of(PastRoute::Copy, "mock-claude"),
        )
        .await
        .expect("it goes on");
        let agents = &fx.front.core.agents;
        let copy = copy_of(&fx, &done.session);
        let mut text = eitri::fs::read_to_string_async(&copy).await.unwrap();
        text.push_str(&claude_lines(ID, "/", "one more turn in drgnx"));
        eitri::fs::write_async(&copy, &text).await.unwrap();
        agents
            .find_process(&done.session)
            .unwrap()
            .close_now()
            .await;
        let told = fylgja::queue::Out::relayed("[job a done]".into());
        agents
            .wake(&fx.front, &done.session, told, "wake:a".into())
            .await
            .unwrap();
        mock_got(&fx, "session/resume", 2).await;
        mock_got(&fx, "prompt", 1).await;
        let now = eitri::fs::read_to_string_async(&copy).await.unwrap();
        assert!(now.contains("one more turn in drgnx"), "{now}");
        // a hub that starts on a store without the row keeps the whole folder and drops a cut-off one
        let rowless = kept_of(&fx, "rowless");
        let cut = kept_of(&fx, "cut.part");
        for dir in [&rowless, &cut] {
            eitri::fs::create_dir_all_async(dir).await.unwrap();
        }
        agents.resume_all(&fx.front).await;
        assert!(eitri::fs::present_async(&rowless).await);
        assert!(!eitri::fs::present_async(&cut).await);
        assert!(eitri::fs::present_async(&copy).await);
        // and "Delete" of the conversation takes the copy away
        agents.kill(&done.session).await.unwrap();
        let one = serde_json::from_value(json!({"sessions": [&done.session], "count": 1})).unwrap();
        crate::agents::agents_list::delete(&*fx.front, one)
            .await
            .unwrap();
        assert!(!eitri::fs::present_async(kept_of(&fx, &done.session)).await);
        fx.front.end_now().await;
    })
}

/// The copy is gone (the temporary folder was cleared): the original is in the search again, and the session says so and
/// starts no new conversation in its place.
#[test]
fn a_copy_that_is_gone_shows_the_original_and_starts_nothing_empty() {
    saman::block_on_current(async move {
        let fx = Fx::open().await;
        past_session(&fx).await;
        let done = resume(
            &*fx.front,
            &user(),
            resume_of(PastRoute::Copy, "mock-claude"),
        )
        .await
        .expect("it goes on");
        let agents = &fx.front.core.agents;
        agents
            .find_process(&done.session)
            .unwrap()
            .close_now()
            .await;
        eitri::fs::remove_file_async(copy_of(&fx, &done.session))
            .await
            .unwrap();
        let all: PastSearch = serde_json::from_value(json!({"query": ""})).unwrap();
        let hits = search(&*fx.front, &user(), all).await.unwrap().hits;
        assert_eq!(hits.len(), 1, "the original: {hits:?}");
        let told = fylgja::queue::Out::relayed("[job a done]".into());
        let refused = agents
            .wake(&fx.front, &done.session, told, "wake:a".into())
            .await
            .expect_err("nothing starts in its place");
        let why = refused.message;
        assert!(why.contains("copy of this conversation is gone"), "{why}");
        assert!(why.contains("Go on"), "{why}");
        assert!(fx.logged("a.log", "session/new").await.is_empty());
        assert_eq!(fx.logged("a.log", "session/resume").await.len(), 1);
        fx.front.end_now().await;
    })
}

/// A past session that drgnx went on with is in the search while nobody can read it elsewhere, and out of it once its own
/// session is saved with drgnx: the page "Earlier conversations" has each conversation once.
#[test]
fn a_conversation_that_drgnx_ran_is_listed_once() {
    saman::block_on_current(async move {
        let fx = Fx::open().await;
        past_session(&fx).await;
        let all = || -> PastSearch { serde_json::from_value(json!({"query": ""})).unwrap() };
        let hits = search(&*fx.front, &user(), all()).await.unwrap().hits;
        assert_eq!(hits.len(), 1, "nobody went on with it: {hits:?}");
        let done = resume(
            &*fx.front,
            &user(),
            resume_of(PastRoute::Copy, "mock-claude"),
        )
        .await
        .expect("it goes on");
        assert_eq!(fx.logged("a.log", "session/resume").await.len(), 1);
        fx.front.core.agents.kill(&done.session).await.unwrap();
        let hits = search(&*fx.front, &user(), all()).await.unwrap().hits;
        assert!(hits.is_empty(), "it is one of drgnx's now: {hits:?}");
        fx.front.end_now().await;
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

/// The page "Earlier conversations": with no word asked, every past session is in the answer; its conversation reads as
/// one of drgnx, a step on a private file with its name and without its text, and only for the user.
#[test]
fn a_past_session_is_listed_and_its_conversation_is_read_by_the_user_only() {
    use runstav::methods::agent_talk::{BlockBody, OpenParams, TalkSource};
    saman::block_on_current(async move {
        let fx = Fx::open().await;
        let file = past_session(&fx).await;
        let private = fx.work().join("private.txt");
        eitri::fs::write_async(&private, "canary-private")
            .await
            .unwrap();
        let list = fx.dir.path().join("config/personal-notes-deny.json");
        let entries = json!({"version": 1, "entries": [{"kind": "file", "path": &private}]});
        eitri::fs::write_async(&list, entries.to_string())
            .await
            .unwrap();
        let step = |id: &str, tool: &str, input: serde_json::Value| {
            json!({"type": "assistant", "uuid": id, "sessionId": ID, "timestamp": "2026-11-01T10:00:09Z",
                "message": {"role": "assistant", "content": [
                    {"type": "tool_use", "id": id, "name": tool, "input": input}]}})
        };
        let mut text = eitri::fs::read_to_string_async(&file).await.unwrap();
        for line in [
            step("t1", "Bash", json!({"command": "cargo test"})),
            step(
                "t2",
                "Edit",
                json!({"file_path": &private, "old_string": "canary-private", "new_string": "x"}),
            ),
        ] {
            text.push_str(&format!("{line}\n"));
        }
        eitri::fs::write_async(&file, text).await.unwrap();
        scan_now(&*fx.front).await.unwrap();

        let all: PastSearch = serde_json::from_value(json!({"query": ""})).unwrap();
        let hits = search(&*fx.front, &user(), all).await.unwrap().hits;
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!(hits[0].session.id, ID);

        let asked = || -> OpenParams {
            serde_json::from_value(json!({"session": format!("claude:{ID}"), "holder": "v"}))
                .unwrap()
        };
        let talk = crate::agents::session::talk_open(&*fx.front, &user(), asked())
            .await
            .unwrap();
        assert_eq!(talk.source, TalkSource::Stored);
        assert!(
            talk.blocks.iter().any(
                |b| matches!(&b.body, BlockBody::You { text, .. } if text == "count the apples")
            ),
            "{talk:?}"
        );
        assert!(
            talk.blocks.iter().any(|b| matches!(&b.body,
                BlockBody::Step { title, tool, .. } if title == "cargo test" && tool == "execute")),
            "{talk:?}"
        );
        let shown = format!("{talk:?}");
        assert!(!shown.contains("canary-private"), "{shown}");
        assert!(
            talk.blocks.iter().any(|b| matches!(&b.body,
                BlockBody::Edit { path, plus: 0, minus: 0, .. } if path == "private.txt")),
            "{shown}"
        );

        let agent = Caller {
            class: runstav::registry::Class::Agent,
            ..user()
        };
        let refused = crate::agents::session::talk_open(&*fx.front, &agent, asked()).await;
        let e = refused.expect_err("an agent reads no past session");
        assert!(e.message.contains("for the user only"), "{}", e.message);
        fx.front.end_now().await;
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
