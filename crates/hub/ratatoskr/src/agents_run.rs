//! `ratatoskr agents run --profile P --script TURNS.toml [--root DIR] [--keys-fd N] [--json]`: a terminal client that
//! plays a turns file ([`turns`]) through a hub, as a user would, and is the driver of a recording and of the smoke
//! tests.  Design: `docs/specs/drgnx/2026-12-06-native-recording-design.md` §2.4.
//!
//! The keys of a provider come only through a pipe the caller hands over (`--keys-fd N`): never argv, the environment
//! or a file.  They are read into [`hulda::Secret`] values, sent once with `gateway/keys` and dropped.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use hulda::Secret;
use runstav::paths::Env;
use rustix::fs::FileType;
use serde_json::Value;

use crate::client::Client;

pub mod turns;

use turns::{Answer, Script};

/// The hub as the player sees it: one call, and the next event.  The running hub's [`Client`] is the one real
/// implementation; the unit tests hold a scripted one.
pub trait Wire {
    fn call(&mut self, method: &str, params: Value, within: Duration) -> villa::Result<Value>;
    fn event(&mut self, within: Duration) -> villa::Result<Option<(String, Value)>>;
}

impl Wire for Client {
    fn call(&mut self, method: &str, params: Value, within: Duration) -> villa::Result<Value> {
        Client::call(self, method, params, within)
    }

    fn event(&mut self, within: Duration) -> villa::Result<Option<(String, Value)>> {
        Client::event(self, within)
    }
}

/// `agents run`'s arguments.
#[derive(Debug, PartialEq, Eq)]
pub struct RunArgs {
    pub profile: Option<String>,
    pub script: PathBuf,
    pub root: Option<PathBuf>,
    pub keys_fd: Option<i32>,
    pub json: bool,
}

/// What a played script came to.
#[derive(Debug, PartialEq)]
pub struct Outcome {
    /// 0 every turn ended and every `expect` held; 1 a turn failed, timed out, a cap was reached or the agent exited;
    /// 2 the session did not start.
    pub exit: i32,
    pub session: Option<String>,
}

/// Why a descriptor may not hand over keys: a terminal (a person typing is not a pipe) or a regular file (a key on a
/// disk).
pub fn fd_refusal(_tty: bool, _file_type: FileType) -> Option<&'static str> {
    None
}

/// The `PROVIDER=KEY` lines of READER.  An error names the line's number, never its text.
pub fn read_keys(_reader: impl std::io::Read) -> villa::Result<BTreeMap<String, Secret<String>>> {
    Ok(BTreeMap::new())
}

/// The id of the option of OPTIONS (ACP's `{optionId, name, kind}`) that ANSWER means; once the turn is cancelled
/// every request is rejected.
pub fn answer_option(_options: &[Value], _answer: Answer, _cancelled: bool) -> Option<String> {
    None
}

/// One line of RUN's `runs.jsonl`: the script, its exit and the session.
pub fn append_run_line(
    _run: &Path,
    _script: &str,
    _exit: i32,
    _session: Option<&str>,
) -> villa::Result<()> {
    Ok(())
}

/// SCRIPT played on WIRE with PROFILE (the keys, when there are some, sent first).
pub fn play(
    _wire: &mut dyn Wire,
    _script: &Script,
    _profile: &str,
    _keys: Option<&BTreeMap<String, Secret<String>>>,
) -> Outcome {
    Outcome {
        exit: 0,
        session: None,
    }
}

/// `agents run`: the exit code.
pub fn run(_env: &Env, args: RunArgs) -> i32 {
    annall::err_line(&format!(
        "ratatoskr agents run: not built yet ({})",
        args.script.display()
    ));
    1
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use turns::{End, Limits, SessionSetup, Turn};

    /// A scripted hub: answers each method as a session would, and `get` as GET says (given how many sends and stops
    /// came and how many gets since the last send).
    struct Fake {
        calls: Vec<(String, Value)>,
        get: Box<dyn FnMut(usize, usize, usize) -> Value>,
        gets_since_send: usize,
    }

    impl Fake {
        fn new(get: impl FnMut(usize, usize, usize) -> Value + 'static) -> Fake {
            Fake {
                calls: Vec::new(),
                get: Box::new(get),
                gets_since_send: 0,
            }
        }

        fn count(&self, method: &str) -> usize {
            self.calls.iter().filter(|(m, _)| m == method).count()
        }
    }

    impl Wire for Fake {
        fn call(&mut self, method: &str, params: Value, _within: Duration) -> villa::Result<Value> {
            self.calls.push((method.to_owned(), params));
            Ok(match method {
                "agents/start" => json!({"id": "s1", "name": "n"}),
                "agents/probe" => json!({"ok": true}),
                "agents/entries/subscribe" => json!({"seq": 0}),
                "agents/get" => {
                    let (sends, stops) = (self.count("agents/send"), self.count("agents/stop"));
                    let v = (self.get)(sends, stops, self.gets_since_send);
                    self.gets_since_send += 1;
                    v
                }
                "agents/send" => {
                    self.gets_since_send = 0;
                    json!(true)
                }
                "spend" => json!({"cost": 0.0, "requests": 1}),
                "status" => json!({}),
                _ => json!(true),
            })
        }

        fn event(&mut self, _within: Duration) -> villa::Result<Option<(String, Value)>> {
            Ok(None)
        }
    }

    fn snap(status: &str, turns: u64, permissions: Value, exit: Option<i64>) -> Value {
        json!({"session": {"id": "s1", "status": status, "turns": turns, "permissions": permissions,
                           "exit": exit, "stderr": null}, "entries": [], "seq": 0})
    }

    fn turn(name: &str, send: &str) -> Turn {
        Turn {
            name: name.into(),
            send: Some(send.into()),
            compact: false,
            answers: Vec::new(),
            cancel_after_s: None,
            wait_after_s: None,
            expect: None,
        }
    }

    fn script(turns: Vec<Turn>) -> Script {
        Script {
            profile: Some("p".into()),
            cwd: PathBuf::from("/w"),
            role: None,
            limits: Limits::default(),
            session: SessionSetup::default(),
            turns,
            end: End { close: true },
        }
    }

    // Pattern D (pure): a descriptor is a pipe or a socket, never a terminal or a regular file.
    #[test]
    fn keys_fd_refuses_a_terminal_and_a_regular_file() {
        assert_eq!(
            fd_refusal(true, FileType::CharacterDevice),
            Some("a terminal")
        );
        assert_eq!(
            fd_refusal(false, FileType::RegularFile),
            Some("a regular file")
        );
        assert_eq!(fd_refusal(false, FileType::Fifo), None);
        assert_eq!(fd_refusal(false, FileType::Socket), None);
    }

    // Pattern D (pure): the lines are read, and an error never holds a key.
    #[test]
    fn keys_are_read_by_provider_and_an_error_names_no_value() {
        let keys = read_keys("a=key-one-111\n\nb=key=two\n".as_bytes()).unwrap();
        assert_eq!(keys.len(), 2);
        assert_eq!(keys["a"].expose(), "key-one-111");
        assert_eq!(
            keys["b"].expose(),
            "key=two",
            "the key is what follows the first ="
        );
        let shown = format!("{keys:?}");
        assert!(!shown.contains("key-one-111"), "{shown}");
        let e = read_keys("a=ok\nsecret-without-equals\n".as_bytes()).unwrap_err();
        assert!(e.to_string().contains("line 2"), "{e}");
        assert!(!e.to_string().contains("secret-without-equals"), "{e}");
    }

    // Pattern D (pure): the option is chosen by its kind; after a cancel everything is rejected.
    #[test]
    fn an_answer_picks_the_option_by_kind() {
        let o = [
            json!({"optionId": "a1", "name": "Allow", "kind": "allow_once"}),
            json!({"optionId": "a2", "name": "Always", "kind": "allow_always"}),
            json!({"optionId": "r1", "name": "No", "kind": "reject_once"}),
        ];
        assert_eq!(
            answer_option(&o, Answer::Allow, false).as_deref(),
            Some("a1")
        );
        assert_eq!(
            answer_option(&o, Answer::AllowAlways, false).as_deref(),
            Some("a2")
        );
        assert_eq!(
            answer_option(&o, Answer::Reject, false).as_deref(),
            Some("r1")
        );
        assert_eq!(
            answer_option(&o, Answer::RejectAlways, false).as_deref(),
            Some("r1"),
            "no reject_always offered: the once"
        );
        assert_eq!(
            answer_option(&o, Answer::Allow, true).as_deref(),
            Some("r1")
        );
        assert_eq!(answer_option(&[], Answer::Allow, false), None);
    }

    // Pattern D (files in a temp dir): a line is added to the run's `runs.jsonl`, none lost.
    #[test]
    fn a_run_line_is_added_to_the_runs_file() {
        let dir = tempfile::tempdir().unwrap();
        append_run_line(dir.path(), "standard.toml", 0, Some("s1")).unwrap();
        append_run_line(dir.path(), "again.toml", 1, None).unwrap();
        let text = eitri::fs::read_to_string(dir.path().join("runs.jsonl")).unwrap();
        let lines: Vec<Value> = text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 2, "{text}");
        assert_eq!(lines[0]["script"], "standard.toml");
        assert_eq!(lines[0]["exit"], 0);
        assert_eq!(lines[0]["session"], "s1");
        assert_eq!(lines[1]["exit"], 1);
    }

    // Pattern D (a scripted hub): the agent's exit in the middle of a turn ends the run then, with the exit 1: the
    // turns after it are not sent (Review Focus 2).
    #[test]
    fn an_agent_that_exits_mid_turn_fails_the_run_at_once() {
        let mut hub = Fake::new(|sends, _stops, _gets| {
            if sends == 0 {
                snap("idle", 0, json!([]), None)
            } else {
                snap("exited", 0, json!([]), Some(1))
            }
        });
        let s = script(vec![turn("a", "one"), turn("b", "two"), turn("c", "three")]);
        let out = play(&mut hub, &s, "p", None);
        assert_eq!(out.exit, 1);
        assert_eq!(
            hub.count("agents/send"),
            1,
            "the turns after the exit are not sent"
        );
        assert_eq!(out.session.as_deref(), Some("s1"));
        assert_eq!(hub.count("agents/kill"), 1, "the session is ended");
    }

    // Pattern D (a scripted hub): a request that comes after the cancel is rejected, whatever the turn's answers say
    // (Review Focus 3).
    #[test]
    fn a_permission_after_the_cancel_is_rejected() {
        let options = json!([
            {"optionId": "a", "name": "Allow", "kind": "allow_once"},
            {"optionId": "r", "name": "No", "kind": "reject_once"},
        ]);
        let mut hub = Fake::new(move |sends, stops, _gets| {
            if sends == 0 {
                snap("idle", 0, json!([]), None)
            } else if stops == 0 {
                snap("busy", 0, json!([]), None)
            } else if stops == 1 && _gets < 2 {
                snap(
                    "busy",
                    0,
                    json!([{"id": 7, "options": options.clone()}]),
                    None,
                )
            } else {
                snap("idle", 1, json!([]), None)
            }
        });
        let mut t = turn("cancel", "sleep");
        t.cancel_after_s = Some(0);
        t.answers = vec![Answer::Allow];
        let out = play(&mut hub, &script(vec![t]), "p", None);
        assert_eq!(out.exit, 0, "the cancelled turn ended");
        let stop_at = hub
            .calls
            .iter()
            .position(|(m, _)| m == "agents/stop")
            .unwrap();
        let (at, params) = hub
            .calls
            .iter()
            .enumerate()
            .find(|(_, (m, _))| m == "agents/permission")
            .map(|(i, (_, p))| (i, p.clone()))
            .expect("the request was answered");
        assert!(at > stop_at, "after the cancel");
        assert_eq!(params["option"], "r");
        assert_eq!(params["request"], 7);
    }

    // Pattern D (a scripted hub): the keys go once, before the session starts, and the sent call holds them.
    #[test]
    fn the_keys_are_sent_once_before_the_session_starts() {
        let mut hub = Fake::new(|_, _, _| snap("idle", 0, json!([]), None));
        let mut keys = BTreeMap::new();
        keys.insert(
            "openrouter".to_owned(),
            Secret::new("canary-key-0001".to_owned()),
        );
        let out = play(&mut hub, &script(vec![]), "p", Some(&keys));
        assert_eq!(out.exit, 0, "a script with no turn plays to its end");
        let first = hub
            .calls
            .iter()
            .position(|(m, _)| m == "gateway/keys")
            .unwrap();
        let start = hub
            .calls
            .iter()
            .position(|(m, _)| m == "agents/start")
            .unwrap();
        assert!(first < start);
        assert_eq!(hub.count("gateway/keys"), 1);
        assert_eq!(hub.calls[first].1["keys"]["openrouter"], "canary-key-0001");
    }
}
