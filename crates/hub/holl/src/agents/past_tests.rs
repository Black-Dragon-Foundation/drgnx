//! The rows of past sessions that build a hub front: a resume through the mock ACP agent, and what the hub's side of
//! the past sessions refuses.

use crate::agents::past::{DB, open, resume, scan_now, search};
use crate::agents::session::attach_tests::Fx;
use crate::dispatch::Caller;
use fylgja::past::fixture::claude_lines;
use runstav::methods::past::{PastRef, PastResume, PastSearch, PastYes};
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
fn resume_of(profile: &str) -> PastResume {
    PastResume {
        program: runstav::types::Bounded("claude".into()),
        id: runstav::types::Bounded(ID.into()),
        folder: None,
        yes: None,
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

/// The session that a resume of [`ID`] starts.
async fn went_on(fx: &Fx) -> String {
    resume(&*fx.front, &user(), resume_of("mock-claude"))
        .await
        .expect("it goes on")
        .session
        .expect("a session, no question")
}

/// A past Claude session goes on through the mock `claude-agent-acp` (`ratatoskr-mock acp --as claude`, a real
/// process): the hub sends `session/fork` of the CLI's own id with the session's cwd, and never starts a new
/// conversation.
#[test]
fn a_past_claude_session_goes_on_as_a_fork_of_a_copy() {
    saman::block_on_current(async move {
        let fx = Fx::open().await;
        let file = past_session(&fx).await;
        let before = eitri::fs::read_to_string_async(&file).await.unwrap();
        let sid = went_on(&fx).await;
        assert_ne!(sid, ID, "the drgnx id is not the CLI's");
        let logged = fx.logged("a.log", "session/fork").await;
        assert_eq!(logged.len(), 1, "{logged:?}");
        assert_eq!(logged[0]["from"], json!(ID), "the CLI's own id");
        assert_eq!(
            logged[0]["cwd"],
            json!(fx.work().to_str().unwrap()),
            "the session's cwd"
        );
        assert!(
            fx.logged("a.log", "session/new").await.is_empty(),
            "never a fresh session"
        );
        let after = eitri::fs::read_to_string_async(&file).await.unwrap();
        assert_eq!(before, after, "the CLI's own file is not written");
        // what it had in the terminal is in the conversation here, marked, then the line
        let kept = fx
            .front
            .core
            .agents
            .get_page(&sid, None, None)
            .unwrap()
            .entries;
        let line = kept.iter().position(|e| {
            e.rest.get("text").and_then(serde_json::Value::as_str)
                == Some("From a terminal. It goes on here")
        });
        let line = line.expect("the line");
        assert!(line > 0, "{kept:?}");
        assert!(kept[..line].iter().all(|e| e.rest.get("before").is_some()));
        fx.front.end_now().await;
    })
}

/// Nothing starts when the file names another service than the profile goes to, or none: the hub asks, and the yes
/// counts only for what it named.
#[test]
fn another_service_reads_a_conversation_only_after_a_yes() {
    saman::block_on_current(async move {
        let fx = Fx::open().await;
        let file = past_session(&fx).await;
        let text = eitri::fs::read_to_string_async(&file).await.unwrap();
        eitri::fs::write_async(&file, text.replace("claude-test", "vendor/model"))
            .await
            .unwrap();
        scan_now(&*fx.front).await.unwrap();
        let asked = resume(&*fx.front, &user(), resume_of("mock-claude"))
            .await
            .unwrap();
        assert_eq!(asked.session, None);
        let needs = asked.needs_yes.expect("the question");
        assert_eq!(
            (needs.from.as_str(), needs.to.as_str()),
            ("OpenRouter", "Anthropic")
        );
        assert!(fx.front.core.agents.granted().is_empty(), "nothing is made");
        let yes = |to: &str| {
            let mut p = resume_of("mock-claude");
            p.yes = Some(PastYes {
                profile: runstav::types::Bounded("mock-claude".into()),
                to: runstav::types::Bounded(to.into()),
            });
            p
        };
        // a yes to another service than the profile goes to now asks again
        let again = resume(&*fx.front, &user(), yes("OpenAI")).await.unwrap();
        assert_eq!(again.session, None);
        let done = resume(&*fx.front, &user(), yes("Anthropic")).await.unwrap();
        assert!(done.session.is_some(), "{done:?}");
        fx.front.end_now().await;
    })
}

/// The folder of each program that drgnx reads is on the hard deny list: a new program without a row there fails here.
#[test]
fn the_folder_of_each_program_is_denied() {
    saman::entry(|b| {
        let home = tempfile::tempdir().unwrap();
        let denied = norn::deny::cli_session_dirs(b, home.path(), |_| None);
        for p in minni::PROGRAMS {
            let root = p.root(home.path(), &|_| None);
            assert!(
                denied.iter().any(|d| d.starts_with(&root)),
                "{}: {denied:?}",
                p.word()
            );
        }
    })
    .unwrap();
}

/// A program reads nothing of a session that went on from a terminal: it is the user's own text.
#[test]
fn a_program_reads_no_session_that_came_from_a_terminal() {
    use crate::agents::past::{may_read_session, seen_by};
    saman::block_on_current(async move {
        let fx = Fx::open().await;
        past_session(&fx).await;
        let sid = went_on(&fx).await;
        let agent = Caller {
            class: runstav::registry::Class::Agent,
            ..user()
        };
        assert!(may_read_session(&*fx.front, &user(), &sid).await.is_ok());
        assert!(may_read_session(&*fx.front, &agent, &sid).await.is_err());
        assert!(
            may_read_session(&*fx.front, &agent, "elsewhere:1")
                .await
                .is_err()
        );
        let mut rows = json!([{"id": sid}, {"id": "other"}]);
        seen_by(&*fx.front, &agent, &mut rows).await.unwrap();
        assert_eq!(rows, json!([{"id": "other"}]));
        fx.front.end_now().await;
    })
}

/// The answer to METHOD with PARAMS on the connection S, through the dispatcher as its line comes.
#[cfg(feature = "test-hooks")]
async fn ask(
    fx: &Fx,
    s: &mut crate::hello::Session,
    method: &str,
    params: &serde_json::Value,
) -> serde_json::Value {
    let out = std::sync::Arc::new(crate::conn::Outbox::new(s.conn));
    let line = json!({"id": 1, "method": method, "params": params}).to_string();
    fx.front.line(s, &out, &line).await;
    let lines = out.take_lines();
    let mut all = lines
        .iter()
        .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap());
    all.find(|v| v["id"] == 1)
        .unwrap_or_else(|| panic!("{method}: no answer"))
}

// [I] A program of an agent on the user's own connection (it proved the key file) gets nothing of a conversation that
// came from a terminal, also in a terminal that it only typed into; the editor keeps all of it.
#[cfg(feature = "test-hooks")]
#[test]
fn a_programs_connection_gets_no_text_of_a_saved_conversation() {
    use crate::hello::{Session, Socket};
    use crate::origin::Origin;
    saman::block_on_current(async move {
        let fx = Fx::open().await;
        past_session(&fx).await;
        let sid = went_on(&fx).await;
        let closed = [
            ("agents/conversation/list", json!({})),
            ("agents/ended", json!({})),
            ("agents/history/search", json!({"query": "apples"})),
            (
                "agents/history/open",
                json!({"program": "claude", "id": ID}),
            ),
            ("agents/get", json!({"id": sid})),
            ("agents/talk/open", json!({"session": sid, "holder": "h"})),
            ("agents/explain", json!({"id": sid, "item": "context"})),
            ("agents/compact-preview", json!({"id": sid})),
            ("agents/grants", json!({"id": sid})),
            ("agents/follow", json!({"session": sid, "view": "v1"})),
        ];
        let on = |origin: Origin| {
            let mut s = Session::new(fx.front.next_conn(), Socket::Main);
            s.class = runstav::registry::Class::User;
            s.peer.said = Some(origin);
            s
        };
        for origin in [
            Origin::Program { agent: None },
            Origin::TypedInto { agent: None },
        ] {
            let mut s = on(origin);
            for (method, params) in &closed {
                let answer = ask(&fx, &mut s, method, params).await;
                let said = answer["error"]["message"].as_str().unwrap_or("");
                assert!(
                    said.contains("Only you can") || said.contains("for the user only"),
                    "{method}: {answer}"
                );
            }
            for method in ["agents/list", "agents/rows"] {
                let answer = ask(&fx, &mut s, method, &json!({})).await;
                assert!(answer.get("result").is_some(), "{method}: {answer}");
                assert!(!answer.to_string().contains(&sid), "{method}: {answer}");
            }
        }
        let mut editor = on(Origin::Editor);
        for (method, params) in [
            ("agents/get", json!({"id": sid})),
            ("agents/history/search", json!({"query": "apples"})),
        ] {
            let answer = ask(&fx, &mut editor, method, &params).await;
            assert!(answer.get("result").is_some(), "{method}: {answer}");
        }
        let rows = ask(&fx, &mut editor, "agents/rows", &json!({})).await;
        assert!(rows.to_string().contains(&sid), "{rows}");
        // the events of a subscriber: the same rule
        let mut program = on(Origin::Program { agent: None });
        let mut outs = vec![];
        for s in [&mut program, &mut editor] {
            let out = std::sync::Arc::new(crate::conn::Outbox::new(s.conn));
            let line = json!({"id": 1, "method": "subscribe"}).to_string();
            fx.front.line(s, &out, &line).await;
            out.take_lines();
            outs.push(out);
        }
        let snap = json!({"id": sid, "name": "n", "status": "busy", "permissions": [{"id": 1, "title": "t"}]});
        let data = json!({"id": sid, "seq": 0, "session": snap});
        fx.front.editors.broadcast_agent(&sid, data);
        fx.front
            .editors
            .broadcast_of(&sid, "agent-step", json!({"session": sid}));
        let got: Vec<String> = outs
            .iter()
            .map(|o| format!("{:?}", o.take_lines()))
            .collect();
        assert!(!got[0].contains(&sid), "{}", got[0]);
        for event in ["agents-attention", "agent-step"] {
            assert!(got[1].contains(event), "{event}: {}", got[1]);
        }
        fx.front.end_now().await;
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

// Proves: a kept conversation whose row is gone is listed again at the start, ended.
#[test]
fn a_kept_folder_with_no_row_is_listed_again() {
    saman::block_on_current(async move {
        let fx = Fx::open().await;
        past_session(&fx).await;
        let sid = went_on(&fx).await;
        let db = fx.front.core.agents.db().unwrap();
        let kept = kept_of(&fx, "lost");
        let from = copy_of(&fx, &sid);
        let to = kept.join("claude-project");
        eitri::fs::create_dir_all_async(&to).await.unwrap();
        let text = eitri::fs::read_to_string_async(&from).await.unwrap();
        eitri::fs::write_async(&to.join(format!("{ID}.jsonl")), text)
            .await
            .unwrap();
        einherjar::session::resume_all(&fx.front.core.agents, &*fx.front).await;
        let row = einherjar::session::store::read(db, "lost")
            .await
            .unwrap()
            .expect("a row again");
        assert!(matches!(
            row.life,
            einherjar::session::life::Life::Ended { .. }
        ));
        fx.front.end_now().await;
    })
}

/// A session that went on in a copy closes, and a job wakes it: what was written in the copy is still there. The
/// original is copied one time.
#[test]
fn a_wake_keeps_what_was_written_in_the_copy() {
    saman::block_on_current(async move {
        let fx = Fx::open().await;
        past_session(&fx).await;
        let sid = went_on(&fx).await;
        let agents = &fx.front.core.agents;
        let copy = copy_of(&fx, &sid);
        let mut text = eitri::fs::read_to_string_async(&copy).await.unwrap();
        text.push_str(&claude_lines(ID, "/", "one more turn in drgnx"));
        eitri::fs::write_async(&copy, &text).await.unwrap();
        agents.find_process(&sid).unwrap().close_now().await;
        let told = fylgja::queue::Out::relayed("[job a done]".into());
        agents
            .wake(&fx.front, &sid, told, "wake:a".into())
            .await
            .unwrap();
        mock_got(&fx, "session/resume", 1).await;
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
        agents.kill(&sid).await.unwrap();
        let one = serde_json::from_value(json!({"sessions": [&sid], "count": 1})).unwrap();
        crate::agents::agents_list::delete(&*fx.front, one)
            .await
            .unwrap();
        assert!(!eitri::fs::present_async(kept_of(&fx, &sid)).await);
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
        let sid = went_on(&fx).await;
        let agents = &fx.front.core.agents;
        agents.find_process(&sid).unwrap().close_now().await;
        eitri::fs::remove_file_async(copy_of(&fx, &sid))
            .await
            .unwrap();
        let all: PastSearch = serde_json::from_value(json!({"query": ""})).unwrap();
        let hits = search(&*fx.front, &user(), all).await.unwrap().hits;
        assert_eq!(hits.len(), 1, "the original: {hits:?}");
        let told = fylgja::queue::Out::relayed("[job a done]".into());
        let refused = agents
            .wake(&fx.front, &sid, told, "wake:a".into())
            .await
            .expect_err("nothing starts in its place");
        let why = refused.message;
        assert!(why.contains("copy of this conversation is gone"), "{why}");
        assert!(why.contains("Go on"), "{why}");
        assert!(fx.logged("a.log", "session/new").await.is_empty());
        assert_eq!(fx.logged("a.log", "session/fork").await.len(), 1);
        fx.front.end_now().await;
    })
}

/// A past session that drgnx went on with is in the search while nobody can read it elsewhere, and out of it once its own
/// session is saved with drgnx: the page "Earlier conversations" has each conversation once.
#[test]
fn a_conversation_that_drgnx_ran_is_listed_once() {
    use runstav::methods::agent_rows::EndedParams;
    // Proves too: `agents/ended` counts what a program started apart, merges both kinds and is the user's alone.
    let ended = || -> EndedParams { serde_json::from_value(json!({})).unwrap() };
    saman::block_on_current(async move {
        let fx = Fx::open().await;
        past_session(&fx).await;
        let all = || -> PastSearch { serde_json::from_value(json!({"query": ""})).unwrap() };
        let hits = search(&*fx.front, &user(), all()).await.unwrap().hits;
        assert_eq!(hits.len(), 1, "nobody went on with it: {hits:?}");
        let file = fx.front.core.past.sessions();
        assert!(!file[0].by_program, "{file:?}");
        let cwd = fx.work();
        let folder: String = cwd
            .to_str()
            .unwrap()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let other = "5f0c1e2a-0000-4000-8000-0000000000bb";
        let text = claude_lines(other, cwd.to_str().unwrap(), "a script asks")
            + &format!(
                "{}\n",
                json!({"type": "user", "sessionId": other, "entrypoint": "sdk-cli"})
            );
        let by_script = fx.dir.path().join("home/.claude/projects").join(folder);
        eitri::fs::write_async(&by_script.join(format!("{other}.jsonl")), text)
            .await
            .unwrap();
        scan_now(&*fx.front).await.unwrap();
        let all_ended = crate::agents::ended::ended(&*fx.front, &user(), ended())
            .await
            .unwrap();
        assert_eq!(
            (all_ended.count, all_ended.by_program),
            (1, 1),
            "{all_ended:?}"
        );
        let agent = Caller {
            class: runstav::registry::Class::Agent,
            ..user()
        };
        assert!(
            crate::agents::ended::ended(&*fx.front, &agent, ended())
                .await
                .is_err()
        );
        eitri::fs::remove_file_async(&by_script.join(format!("{other}.jsonl")))
            .await
            .unwrap();
        scan_now(&*fx.front).await.unwrap();
        let sid = went_on(&fx).await;
        fx.front.core.agents.kill(&sid).await.unwrap();
        let hits = search(&*fx.front, &user(), all()).await.unwrap().hits;
        assert!(hits.is_empty(), "it is one of drgnx's now: {hits:?}");
        let one = crate::agents::ended::ended(&*fx.front, &user(), ended())
            .await
            .unwrap();
        let ids: Vec<&str> = one.conversations.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, [sid.as_str()], "{one:?}");
        // the terminal wrote more: both are listed
        let file = fx.front.core.past.sessions();
        assert_eq!(file.len(), 1);
        let cwd = fx.work();
        let folder: String = cwd
            .to_str()
            .unwrap()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let file = fx.dir.path().join("home/.claude/projects").join(folder);
        let file = file.join(format!("{ID}.jsonl"));
        let mut text = eitri::fs::read_to_string_async(&file).await.unwrap();
        text.push_str(&claude_lines(ID, "/", "one more in the terminal"));
        eitri::fs::write_async(&file, text).await.unwrap();
        scan_now(&*fx.front).await.unwrap();
        let hits = search(&*fx.front, &user(), all()).await.unwrap().hits;
        assert_eq!(hits.len(), 1, "the terminal went on: {hits:?}");
        fx.front.end_now().await;
    })
}

/// Proves: a session that runs in a terminal is a row with the state its note says and the title of the index, under
/// `WORD:SESSION`; a caller that is no user gets no such row.
#[test]
fn a_session_in_a_terminal_is_a_row_for_the_user_alone() {
    use runstav::methods::agent_rows::{RowLife, RowNow, RowWhere, RowsParams};
    saman::block_on_current(async move {
        let fx = Fx::open().await;
        past_session(&fx).await;
        let me = std::process::id();
        let start =
            crate::clock::blocking(move |b| draugr::starttime::running_start_time(b, me as i32))
                .await
                .unwrap()
                .unwrap();
        let sessions = fx.dir.path().join("home/.claude/sessions");
        eitri::fs::create_dir_all_async(&sessions).await.unwrap();
        let cwd = fx.work();
        for (word, now) in [
            ("busy", RowNow::Works),
            ("waiting", RowNow::Waits),
            ("idle", RowNow::Ready),
            ("a new word", RowNow::Unknown),
        ] {
            let note = json!({"pid": me, "procStart": start.to_string(), "sessionId": ID,
                "status": word, "cwd": cwd});
            eitri::fs::write_async(&sessions.join(format!("{me}.json")), note.to_string())
                .await
                .unwrap();
            let all = crate::agents::agents_list::rows(
                &*fx.front,
                serde_json::from_value::<RowsParams>(json!({})).unwrap(),
            )
            .await
            .unwrap();
            let row = all
                .rows
                .iter()
                .find(|r| r.id == format!("claude:{ID}"))
                .unwrap_or_else(|| panic!("no row: {:?}", all.rows));
            let at = RowWhere::Terminal;
            assert_eq!(row.life, RowLife::Outside { at, now }, "{word}");
            assert_eq!(row.title.as_deref(), Some("count the apples"));
            let agent = Caller {
                class: runstav::registry::Class::Agent,
                ..user()
            };
            let mut seen = json!(all.rows);
            crate::agents::past::seen_by(&fx.front, &agent, &mut seen)
                .await
                .unwrap();
            assert!(!seen.to_string().contains(ID), "{seen}");
        }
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
            program: runstav::types::Bounded("claude".into()),
            id: runstav::types::Bounded(ID.into()),
        };
        let refused = [
            search(&*fx.front, &user(), query).await.map(drop),
            open(&*fx.front, &user(), session).await.map(drop),
            resume(&*fx.front, &user(), resume_of("mock-claude"))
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
            let got = resume(&*fx.front, &user(), resume_of("mock-claude")).await;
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
        let got = resume(&*fx.front, &user(), resume_of("no-such-profile")).await;
        assert!(got.is_err(), "no such profile");
        assert!(fx.front.core.agents.granted().is_empty(), "no grant");
        fx.front.end_now().await;
    })
}
