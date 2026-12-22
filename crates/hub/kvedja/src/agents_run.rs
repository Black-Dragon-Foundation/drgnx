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
use serde_json::{Value, json};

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
    /// The turns that ran, in order (the last one is the one that failed, when the exit is 1).
    pub turns: Vec<TurnReport>,
}

/// What one turn came to.
#[derive(Debug, PartialEq)]
pub struct TurnReport {
    pub name: String,
    pub ok: bool,
    /// `cancelled` when the script stopped the turn, else `end_turn`.
    pub stop: &'static str,
    /// The permission requests the turn raised.
    pub permissions: u32,
    /// The answers sent, as the script's words.
    pub answers: Vec<&'static str>,
    pub why: Option<String>,
}

impl TurnReport {
    fn json(&self) -> Value {
        let mut v = json!({"name": self.name, "ok": self.ok, "stop": self.stop,
            "permissions": self.permissions, "answers": self.answers});
        if let Some(w) = &self.why {
            v["why"] = json!(w);
        }
        v
    }
}

/// The longest wait for one call of the hub.
const CALL: Duration = Duration::from_secs(30);
/// How long the player waits for an event before it reads the session again.
const WAKE: Duration = Duration::from_millis(250);
/// The most a keys pipe is read (a few keys are a few hundred bytes).
const MAX_KEYS_BYTES: u64 = 64 * 1024;

/// Why a descriptor may not hand over keys: a terminal (a person typing is not a pipe) or a regular file (a key on a
/// disk).
pub fn fd_refusal(tty: bool, file_type: FileType) -> Option<&'static str> {
    if tty {
        Some("a terminal")
    } else if file_type == FileType::RegularFile {
        Some("a regular file")
    } else {
        None
    }
}

/// The `PROVIDER=KEY` lines of READER.  An error names the line's number, never its text.
pub fn read_keys(reader: impl std::io::Read) -> villa::Result<BTreeMap<String, Secret<String>>> {
    use std::io::Read;
    let mut text = String::new();
    reader
        .take(MAX_KEYS_BYTES)
        .read_to_string(&mut text)
        .map_err(|e| villa::Error::invalid(format!("reading the keys: {e}")))?;
    let mut keys = BTreeMap::new();
    for (i, line) in text.lines().enumerate() {
        let line = line.trim_end_matches('\r');
        if line.trim().is_empty() {
            continue;
        }
        match line.split_once('=') {
            Some((provider, key)) if !provider.trim().is_empty() && !key.is_empty() => {
                keys.insert(provider.trim().to_owned(), Secret::new(key.to_owned()));
            }
            _ => {
                return Err(villa::Error::invalid(format!(
                    "line {} of the keys is not PROVIDER=KEY",
                    i + 1
                )));
            }
        }
    }
    Ok(keys)
}

/// The id of the option of OPTIONS (ACP's `{optionId, name, kind}`) that ANSWER means; once the turn is cancelled
/// every request is rejected.
pub fn answer_option(options: &[Value], answer: Answer, cancelled: bool) -> Option<String> {
    let kinds: [&str; 2] = match (cancelled, answer) {
        (true, _) | (_, Answer::Reject) => ["reject_once", "reject_always"],
        (_, Answer::RejectAlways) => ["reject_always", "reject_once"],
        (_, Answer::Allow) => ["allow_once", "allow_always"],
        (_, Answer::AllowAlways) => ["allow_always", "allow_once"],
    };
    kinds.iter().find_map(|want| {
        options
            .iter()
            .find(|o| o["kind"].as_str() == Some(want))
            .and_then(|o| o["optionId"].as_str())
            .map(str::to_owned)
    })
}

fn word(a: Answer) -> &'static str {
    match a {
        Answer::Allow => "allow",
        Answer::AllowAlways => "allow-always",
        Answer::Reject => "reject",
        Answer::RejectAlways => "reject-always",
    }
}

/// One line of RUN's `runs.jsonl`: the script, its exit and the session.
pub fn append_run_line(
    b: &saman::Blocking,
    run: &Path,
    script: &str,
    exit: i32,
    session: Option<&str>,
) -> villa::Result<()> {
    let file = run.join("runs.jsonl");
    let mut text = if eitri::fs::present(b, &file) {
        eitri::fs::read_to_string(b, &file)?
    } else {
        String::new()
    };
    text.push_str(&json!({"script": script, "exit": exit, "session": session}).to_string());
    text.push('\n');
    eitri::fs::write(b, &file, text)?;
    Ok(())
}

/// One line on stderr.
fn say(msg: &str) {
    annall::err_line(&format!("ratatoskr agents run: {msg}"));
}

/// SCRIPT played on WIRE with PROFILE (the keys, when there are some, sent first).
pub fn play(
    wire: &mut dyn Wire,
    script: &Script,
    profile: &str,
    keys: Option<&BTreeMap<String, Secret<String>>>,
) -> Outcome {
    let mut out = Outcome {
        exit: 0,
        session: None,
        turns: Vec::new(),
    };
    if let Some(keys) = keys.filter(|k| !k.is_empty()) {
        let sent: serde_json::Map<String, Value> = keys
            .iter()
            .map(|(p, k)| (p.clone(), json!(k.expose())))
            .collect();
        if let Err(e) = wire.call("gateway/keys", json!({ "keys": sent }), CALL) {
            say(&format!("the hub refused the keys: {e}"));
            out.exit = 2;
            return out;
        }
    }
    let started = wire
        .call(
            "agents/probe",
            json!({"profile": profile, "wait_s": 60}),
            Duration::from_secs(70),
        )
        .and_then(|_| wire.call("subscribe", json!({}), CALL))
        .and_then(|_| {
            let mut p = json!({"profile": profile, "cwd": script.cwd});
            if let Some(role) = &script.role {
                p["role"] = json!(role);
            }
            wire.call("agents/start", p, Duration::from_secs(90))
        });
    let id = match started.as_ref().map(|r| r["id"].as_str()) {
        Ok(Some(id)) => id.to_owned(),
        Ok(None) => {
            say("the hub started no session");
            out.exit = 2;
            return out;
        }
        Err(e) => {
            say(&format!("the session did not start: {e}"));
            out.exit = 2;
            return out;
        }
    };
    out.session = Some(id.clone());
    let ready = wire
        .call("agents/entries/subscribe", json!({"session": id}), CALL)
        .and_then(|_| {
            script
                .session
                .config
                .iter()
                .try_for_each(|(option, value)| {
                    wire.call(
                        "agents/config",
                        json!({"id": id, "option": option, "value": value}),
                        CALL,
                    )
                    .map(|_| ())
                })
        });
    if let Err(e) = ready {
        say(&format!("the session's setup failed: {e}"));
        out.exit = 2;
    } else {
        for turn in &script.turns {
            let report = play_turn(wire, &id, turn, &script.limits);
            let ok = report.ok;
            if let Some(w) = &report.why {
                say(&format!("turn {}: {w}", turn.name));
            }
            out.turns.push(report);
            if !ok {
                out.exit = 1;
                break;
            }
        }
    }
    if script.end.close {
        annall::done(
            wire.call("agents/kill", json!({"id": id}), CALL),
            "ending the session",
        );
    }
    out
}

/// The session as `agents/get` shows it now.
struct Look {
    status: String,
    turns: u64,
    permissions: Vec<Value>,
    exited: bool,
    seq: u64,
    entries: Vec<Value>,
    commands: Vec<Value>,
}

fn look(wire: &mut dyn Wire, id: &str) -> villa::Result<Look> {
    let mut v = wire.call("agents/get", json!({ "id": id }), CALL)?;
    // the transcript comes a page at a time: every page, in order
    let mut entries = v["entries"].as_array().cloned().unwrap_or_default();
    while let Some(next) = v["next"].as_str().map(str::to_owned) {
        v = wire.call("agents/get", json!({ "id": id, "cursor": next }), CALL)?;
        entries.extend(v["entries"].as_array().cloned().unwrap_or_default());
    }
    let s = &v["session"];
    Ok(Look {
        status: s["status"].as_str().unwrap_or_default().to_owned(),
        turns: s["turns"].as_u64().unwrap_or(0),
        permissions: s["permissions"].as_array().cloned().unwrap_or_default(),
        exited: !s["exit"].is_null() || !s["ended"].is_null() || s["status"] == "exited",
        seq: v["seq"].as_u64().unwrap_or(0),
        entries,
        commands: s["commands"].as_array().cloned().unwrap_or_default(),
    })
}

/// The text that makes the agent compact: its own command that names it, else `/compact`.
fn compaction(commands: &[Value]) -> String {
    commands
        .iter()
        .filter_map(|c| c["name"].as_str().or_else(|| c.as_str()))
        .find(|n| n.contains("compact"))
        .map_or_else(
            || "/compact".to_owned(),
            |n| format!("/{}", n.trim_start_matches('/')),
        )
}

fn failed(mut r: TurnReport, why: impl Into<String>) -> TurnReport {
    r.ok = false;
    r.why = Some(why.into());
    r
}

/// One turn: sent, its permission requests answered in order, stopped when the script says, and read to its end.
fn play_turn(
    wire: &mut dyn Wire,
    id: &str,
    turn: &turns::Turn,
    limits: &turns::Limits,
) -> TurnReport {
    let mut r = TurnReport {
        name: turn.name.clone(),
        ok: true,
        stop: "end_turn",
        permissions: 0,
        answers: Vec::new(),
        why: None,
    };
    let before = match look(wire, id) {
        Ok(l) => l,
        Err(e) => return failed(r, format!("the session cannot be read: {e}")),
    };
    let text = match &turn.send {
        Some(t) => t.clone(),
        None => compaction(&before.commands),
    };
    if let Err(e) = wire.call("agents/send", json!({"id": id, "text": text}), CALL) {
        return failed(r, format!("the hub refused the message: {e}"));
    }
    let begun = eykt::clock::real_now();
    let deadline = begun + Duration::from_secs(limits.turn_s);
    let cancel_at = turn.cancel_after_s.map(|s| begun + Duration::from_secs(s));
    let mut answered: Vec<String> = Vec::new();
    let mut cancelled = false;
    let mut quiet = false;
    let seen = loop {
        let now = match look(wire, id) {
            Ok(l) => l,
            Err(e) => return failed(r, format!("the session cannot be read: {e}")),
        };
        if now.exited {
            return failed(r, "the agent exited in the middle of the turn");
        }
        for p in &now.permissions {
            let key = p["id"].to_string();
            if answered.contains(&key) {
                continue;
            }
            answered.push(key);
            r.permissions += 1;
            let scripted = turn.answers.get(r.answers.len()).copied();
            let answer = if cancelled {
                Answer::Reject
            } else {
                scripted.unwrap_or(Answer::Reject)
            };
            let options = p["options"].as_array().cloned().unwrap_or_default();
            let Some(option) = answer_option(&options, answer, cancelled) else {
                return failed(r, "a permission request offers no option to answer with");
            };
            if let Err(e) = wire.call(
                "agents/permission",
                json!({"id": id, "request": p["id"], "option": option}),
                CALL,
            ) {
                return failed(r, format!("the answer to a permission was refused: {e}"));
            }
            r.answers.push(word(answer));
            if scripted.is_none() && !cancelled {
                r = failed(r, "a permission request nobody scripted (it was rejected)");
            }
        }
        if let Some(at) = cancel_at
            && !cancelled
            && eykt::clock::real_now() >= at
        {
            if let Err(e) = wire.call("agents/stop", json!({ "id": id }), CALL) {
                return failed(r, format!("the stop was refused: {e}"));
            }
            cancelled = true;
            r.stop = "cancelled";
        }
        let idle = !["busy", "starting", "waiting"].contains(&now.status.as_str());
        // a snapshot may lag the session (its updates are throttled): the turn is over only when two looks, a wake
        // apart, both show it started, idle, and with no request open
        let over = now.turns > before.turns && idle && now.permissions.is_empty();
        if over && quiet {
            break now;
        }
        quiet = over;
        if over {
            // the full wake, whatever events come in it
            let until = eykt::clock::real_now() + WAKE;
            while eykt::clock::real_now() < until {
                if let Err(e) = wire.event(WAKE) {
                    return failed(r, format!("the hub's events stopped: {e}"));
                }
            }
            continue;
        }
        if eykt::clock::real_now() >= deadline {
            return failed(r, format!("the turn did not end in {} s", limits.turn_s));
        }
        if let Err(e) = wire.event(WAKE) {
            return failed(r, format!("the hub's events stopped: {e}"));
        }
    };
    if let Some(cap) = limits.usd {
        match wire.call("spend", json!({ "agent": id }), CALL) {
            Ok(s) if s["cost"].as_f64().unwrap_or(0.0) >= cap => {
                return failed(r, format!("the session spent {cap} USD, the cap"));
            }
            Ok(_) => {}
            Err(e) => return failed(r, format!("the spend cannot be read: {e}")),
        }
    }
    if let Some(s) = turn.wait_after_s {
        let until = eykt::clock::real_now() + Duration::from_secs(s);
        while eykt::clock::real_now() < until {
            if wire.event(WAKE).is_err() {
                break;
            }
        }
    }
    if let Some(want) = &turn.expect {
        if let Some(n) = want.permissions
            && n != r.permissions
        {
            let why = format!("{} permission requests, wanted {n}", r.permissions);
            r = failed(r, why);
        }
        if let Some(stop) = &want.stop
            && stop != r.stop
        {
            let why = format!("the turn ended {:?}, wanted {stop:?}", r.stop);
            r = failed(r, why);
        }
        if let Some(tool) = &want.tool {
            let shown = seen
                .entries
                .iter()
                .filter(|e| entry_seq(e) > before.seq)
                .any(|e| e.to_string().contains(tool.as_str()));
            if !shown {
                r = failed(r, format!("no call of the tool {tool:?} in the turn"));
            }
        }
    }
    r
}

/// The sequence number of an entry (`[seq, {…}]` or `{"seq": …}`).
fn entry_seq(e: &Value) -> u64 {
    e.get(0)
        .and_then(Value::as_u64)
        .or_else(|| e["seq"].as_u64())
        .unwrap_or(0)
}

/// The file of descriptor N opened as its pipe, after the checks: `/dev/fd/N` names the same file the descriptor does.
pub fn keys_from_fd(
    b: &saman::Blocking,
    n: i32,
) -> villa::Result<BTreeMap<String, Secret<String>>> {
    use std::io::IsTerminal;
    let file = eitri::fs::open(b, format!("/dev/fd/{n}"))
        .map_err(|e| villa::Error::invalid(format!("--keys-fd {n} cannot be read: {e}")))?;
    let st = rustix::fs::fstat(&file)
        .map_err(|e| villa::Error::invalid(format!("--keys-fd {n}: {e}")))?;
    if let Some(why) = fd_refusal(file.is_terminal(), FileType::from_raw_mode(st.st_mode)) {
        return Err(villa::Error::invalid(format!(
            "--keys-fd {n} is {why}: a key comes only through a pipe"
        )));
    }
    read_keys(file)
}

/// `agents run`: the exit code.
pub fn run(b: &saman::Blocking, env: &Env, args: RunArgs) -> i32 {
    match run_inner(b, env, &args) {
        Ok(code) => code,
        Err(e) => {
            say(&e.to_string());
            2
        }
    }
}

fn run_inner(b: &saman::Blocking, env: &Env, args: &RunArgs) -> villa::Result<i32> {
    let script_path = crate::agents_cli::absolute(b, &args.script);
    let text = eitri::fs::read_to_string(b, &script_path)?;
    let base = script_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let script = turns::parse(&text, &base)?;
    let profile = args
        .profile
        .clone()
        .or_else(|| script.profile.clone())
        .ok_or_else(|| {
            villa::Error::invalid("no profile: pass --profile or set it in the script")
        })?;
    let keys = args.keys_fd.map(|fd| keys_from_fd(b, fd)).transpose()?;
    let hub_env = match &args.root {
        Some(root) => runstav::paths::rooted(b, &crate::agents_cli::absolute(b, root), env)
            .map_err(|e| villa::Error::invalid(e.to_string()))?,
        None => env.clone(),
    };
    let mut client = Client::user(b, &hub_env, Duration::from_secs(5))?;
    let out = play(&mut client, &script, &profile, keys.as_ref());
    if let Some(root) = &args.root
        && let Some(run) =
            crate::recording_cli::run_of_root(b, &crate::agents_cli::absolute(b, root), env)
    {
        let name = script_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        annall::done(
            append_run_line(b, &run, &name, out.exit, out.session.as_deref()),
            "the run's line in runs.jsonl",
        );
    }
    let report = json!({"exit": out.exit, "session": out.session, "turn_count": out.turns.len(),
        "turns": out.turns.iter().map(TurnReport::json).collect::<Vec<_>>()});
    if args.json {
        annall::out_line(&report.to_string());
    } else {
        for t in &out.turns {
            annall::out_line(&format!(
                "turn {}: {}{}",
                t.name,
                if t.ok { "ok" } else { "FAILED" },
                t.why
                    .as_ref()
                    .map(|w| format!(" ({w})"))
                    .unwrap_or_default()
            ));
        }
        annall::out_line(&format!("exit {}", out.exit));
    }
    Ok(out.exit)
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
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            append_run_line(b, dir.path(), "standard.toml", 0, Some("s1")).unwrap();
            append_run_line(b, dir.path(), "again.toml", 1, None).unwrap();
            let text = eitri::fs::read_to_string(b, dir.path().join("runs.jsonl")).unwrap();
            let lines: Vec<Value> = text
                .lines()
                .map(|l| serde_json::from_str(l).unwrap())
                .collect();
            assert_eq!(lines.len(), 2, "{text}");
            assert_eq!(lines[0]["script"], "standard.toml");
            assert_eq!(lines[0]["exit"], 0);
            assert_eq!(lines[0]["session"], "s1");
            assert_eq!(lines[1]["exit"], 1);
        })
        .unwrap();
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
