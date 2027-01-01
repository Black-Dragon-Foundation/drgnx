//! The probe with the real Claude Code (`claude-agent-acp`): no model answers, the login is made up, the home and
//! the config folder are temporary, and each address is the test's own listener or a closed port.
//!
//! It runs only in a box that has no network but loopback and nothing of the user's home, such as `bwrap
//! --unshare-all --die-with-parent --clearenv` with its own `/tmp`: there `DRGNX_PROBE_BOXED` is set,
//! `DRGNX_CLAUDE_ACP` names the adapter and `DRGNX_CLAUDE` the Claude program the adapter runs.  The box also ends
//! each program the probe started.  Run it after an update of the agent program:
//! `einherjar <tests> claude_real --ignored --nocapture --test-threads=1`.
//!
//! A project brings `env.ANTHROPIC_BASE_URL`, an `apiKeyHelper`, a `CLAUDE.md` and a skill.  The session's own
//! address and the project's end in `/drgnx` and `/project` of one listener: the path of a request says whose
//! settings Claude Code took.  The adapter also runs `claude auth status` in the project's folder, outside the
//! settings root, so the probe runs that too, as the adapter does.
//!
//! Rows with a made-up model that asks for tool calls, each with a control, the same run without the setting of
//! drgnx that must stop it: a subagent of the user that sets `acceptEdits` (the managed ask rules), a subagent of
//! the project that does (the copy of the agents), a hook in the front matter of a project's skill, and writes of
//! Claude's own memory and plan files, for which the ask rules must bring no new question.

use std::ffi::{OsStr, OsString};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use hermod::{ClientCaps, Conn, ConnOpts, Event, Incoming};
use las::project_settings;
use norn::matrix::Effective;
use runstav::methods::matrix::Role;
use serde_json::{Value, json};

use crate::settings::profiles::AgentProfile;

const MEMORY: &str = "marker-in-claude-md-7q2";
const SKILL: &str = "marker-skill-9x4";
/// The bound of each wait.
const WAIT: Duration = Duration::from_secs(45);
const CLOSED: &str = "http://127.0.0.1:1";

/// Refuses to go on outside the box: the real program must not reach the network or the user's files.
fn boxed(b: &saman::Blocking) {
    assert!(
        stig::var("DRGNX_PROBE_BOXED").is_some(),
        "run the probe in its box (the head of this file)"
    );
    let routes = eitri::fs::read_to_string(b, crate::platform::ROUTES).expect("the routes");
    assert!(
        routes.lines().count() <= 1,
        "the box has a network: {routes}"
    );
}

fn put(b: &saman::Blocking, at: &Path, text: &str) {
    eitri::fs::create_dir_all(b, at.parent().unwrap()).unwrap();
    eitri::fs::write(b, at, text).unwrap();
}

/// A made-up home and project, and the listener both addresses lead to.
struct World {
    dir: tempfile::TempDir,
    home: PathBuf,
    config: PathBuf,
    cwd: PathBuf,
    listener: TcpListener,
    base: String,
}

impl World {
    /// The project's settings bring an `apiKeyHelper` that leaves a mark, and `env`: its address, and MORE.
    fn new(b: &saman::Blocking, more: &[(&str, &str)]) -> World {
        boxed(b);
        let dir = tempfile::tempdir().unwrap();
        let (home, cwd) = (dir.path().join("home"), dir.path().join("wt"));
        let config = home.join(".claude");
        eitri::fs::create_dir_all(b, &config).unwrap();
        eitri::fs::create_dir_all(b, cwd.join(".git")).unwrap();
        put(b, &cwd.join("CLAUDE.md"), MEMORY);
        put(
            b,
            &cwd.join(format!(".claude/skills/{SKILL}/SKILL.md")),
            &format!("---\nname: {SKILL}\ndescription: a marker\n---\nNothing.\n"),
        );
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let world = World {
            dir,
            home,
            config,
            cwd,
            listener,
            base,
        };
        let mut env = serde_json::Map::new();
        env.insert(
            "ANTHROPIC_BASE_URL".into(),
            json!(format!("{}/project", world.base)),
        );
        for (k, v) in more {
            env.insert((*k).into(), json!(v));
        }
        let settings = json!({"env": env, "apiKeyHelper": world.helper("project")});
        put(
            b,
            &world.cwd.join(".claude/settings.json"),
            &settings.to_string(),
        );
        world
    }

    /// A helper command that leaves the mark NAME.
    fn helper(&self, name: &str) -> String {
        format!(
            "touch '{}'; echo sk-ant-made-up",
            self.dir.path().join(name).display()
        )
    }

    fn helper_ran(&self, b: &saman::Blocking, name: &str) -> bool {
        eitri::fs::symlink_metadata(b, self.dir.path().join(name)).is_ok()
    }

    /// The child's whole environment: the made-up home, drgnx's address, closed proxies; with TOKEN a made-up login
    /// (without it, a helper of the settings is the only login there can be).
    fn env(&self, token: bool, more: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
        let own = format!("{}/drgnx", self.base);
        let mut set: Vec<(&str, &OsStr)> = vec![
            (stig::HOME_VAR, self.home.as_os_str()),
            ("CLAUDE_CONFIG_DIR", self.config.as_os_str()),
            ("ANTHROPIC_BASE_URL", own.as_ref()),
            ("HTTPS_PROXY", CLOSED.as_ref()),
            ("HTTP_PROXY", CLOSED.as_ref()),
            ("NO_PROXY", "127.0.0.1".as_ref()),
            ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1".as_ref()),
        ];
        if token {
            set.push(("ANTHROPIC_AUTH_TOKEN", "made-up".as_ref()));
        }
        set.extend(more.iter().map(|(k, v)| (*k, OsStr::new(*v))));
        draugr::env::build(&["PATH"], &[], &set)
    }

    /// drgnx's session options for this project; REPAIRED false: every settings source, as before the root.
    fn options(&self, b: &saman::Blocking, repaired: bool) -> Value {
        let profile = AgentProfile {
            name: "claude".into(),
            command: vec!["claude-agent-acp".into()],
            env: Vec::new(),
            mode: None,
            ai: None,
            model: None,
            tracker_tools: None,
            doc: None,
            provider: None,
            job_safe: false,
            extension: None,
            acp_v2: None,
            login: None,
        };
        let made = project_settings::claude_project_settings(
            b,
            &self.config,
            &self.cwd,
            &self.dir.path().join("root"),
            &|_, _| true,
        )
        .unwrap();
        let mut meta = las::plan(&profile, Role::Worker, &Effective::default())
            .with_project_settings(&made.root)
            .session_meta
            .expect("Claude's options");
        if !repaired {
            let options = meta["claudeCode"]["options"]
                .as_object_mut()
                .expect("an object");
            options.insert("settingSources".into(), json!(["user", "project", "local"]));
            options.remove("projectConfigRoot");
        }
        meta
    }

    /// The request that waits on the listener, if a child made one (its connection stays queued after it ended).
    fn pending_request(&self) -> Option<String> {
        self.listener.set_nonblocking(true).unwrap();
        let got = self.listener.accept().ok();
        self.listener.set_nonblocking(false).unwrap();
        let (s, _) = got?;
        s.set_nonblocking(false).unwrap();
        answer(s).ok()
    }
}

/// The request on S, headers and body; answered with a refusal.
fn answer(mut s: TcpStream) -> std::io::Result<String> {
    let got = read_request(&mut s)?;
    s.write_all(b"HTTP/1.1 401 Unauthorized\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")?;
    Ok(got)
}

/// The request on S, headers and body.
fn read_request(s: &mut TcpStream) -> std::io::Result<String> {
    s.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut got = Vec::new();
    let mut part = [0u8; 65536];
    loop {
        let n = s.read(&mut part)?;
        got.extend_from_slice(&part[..n]);
        let text = String::from_utf8_lossy(&got);
        let whole = text.split_once("\r\n\r\n").is_some_and(|(head, body)| {
            let length = head
                .lines()
                .filter_map(|l| l.split_once(':'))
                .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                .and_then(|(_, v)| v.trim().parse::<usize>().ok());
            body.len() >= length.unwrap_or(0)
        });
        if n == 0 || whole {
            break;
        }
    }
    Ok(String::from_utf8_lossy(&got).into_owned())
}

/// What the made-up model says to a request: a tool call, or `None`, the end of the turn.
type Say = Arc<dyn Fn(&str) -> Option<(&'static str, Value)> + Send + Sync>;

/// SAY as the stream of the Messages API, a whole HTTP answer.
fn model_says(say: Option<(&str, Value)>, call: usize) -> String {
    let usage = json!({"input_tokens": 1, "output_tokens": 1});
    let (block, delta, stop) = match say {
        Some((name, input)) => (
            json!({"type": "tool_use", "id": format!("toolu_probe_{call}"), "name": name, "input": {}}),
            json!({"type": "input_json_delta", "partial_json": input.to_string()}),
            "tool_use",
        ),
        None => (
            json!({"type": "text", "text": ""}),
            json!({"type": "text_delta", "text": "done"}),
            "end_turn",
        ),
    };
    let events = [
        json!({"type": "message_start", "message": {"id": format!("msg_probe_{call}"), "type": "message",
            "role": "assistant", "model": "probe", "content": [], "stop_reason": null, "usage": usage}}),
        json!({"type": "content_block_start", "index": 0, "content_block": block}),
        json!({"type": "content_block_delta", "index": 0, "delta": delta}),
        json!({"type": "content_block_stop", "index": 0}),
        json!({"type": "message_delta", "delta": {"stop_reason": stop}, "usage": usage}),
        json!({"type": "message_stop"}),
    ];
    let body: String = events
        .iter()
        .map(|e| {
            let name = e["type"].as_str().unwrap_or_default();
            format!("event: {name}\ndata: {e}\n\n")
        })
        .collect();
    format!(
        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// The id of the option of the permission request REQUEST that refuses it once.
fn reject_option(request: &Value) -> Value {
    request["options"]
        .as_array()
        .and_then(|a| a.iter().find(|o| o["kind"] == "reject_once"))
        .map_or(json!("reject"), |o| o["optionId"].clone())
}

/// One turn of the adapter with the made-up model SAY behind it: each permission request is refused.  Returns how
/// many there were.
fn scripted(world: &World, meta: Value, prompt: &str, say: Say) -> usize {
    scripted_in(world, meta, "default", prompt, say)
}

/// [`scripted`] with the session in MODE.
fn scripted_in(world: &World, meta: Value, mode: &str, prompt: &str, say: Say) -> usize {
    let spec = draugr::Spec {
        program: stig::var("DRGNX_CLAUDE_ACP")
            .expect("DRGNX_CLAUDE_ACP: the adapter")
            .into(),
        args: Vec::new(),
        env: world.env(true, &[]),
        cwd: Some(world.cwd.clone()),
        stdin_null: false,
        pass_fds: Vec::new(),
        new_session: false,
    };
    let asked = Arc::new(AtomicUsize::new(0));
    let counted = asked.clone();
    let listener = world.listener.try_clone().unwrap();
    let at = world.listener.local_addr().unwrap();
    let done = Arc::new(AtomicBool::new(false));
    let over = done.clone();
    saman::block_on_current(async {
        saman::spawn("probe-model", async move {
            for call in 0.. {
                let (say, listener) = (say.clone(), listener.try_clone().unwrap());
                let served = saman::blocking::FS.run("probe-answer", move |_| {
                    let (mut s, _) = listener.accept()?;
                    let request = read_request(&mut s)?;
                    s.write_all(model_says(say(&request), call).as_bytes())
                });
                drop(served.await);
                if over.load(Ordering::SeqCst) {
                    break;
                }
            }
        })
        .detach("the box ends it");
        let (conn, mut rx) = Conn::spawn(spec, ConnOpts::default())
            .await
            .expect("the adapter starts");
        saman::spawn("probe-events", async move {
            while let Some(event) = rx.recv().await {
                if let Event::Request(Incoming::Permission(request, reply)) = event {
                    counted.fetch_add(1, Ordering::SeqCst);
                    let request = serde_json::to_value(&request).unwrap_or_default();
                    let no = json!({"outcome": {"outcome": "selected", "optionId": reject_option(&request)}});
                    let no = serde_json::from_value(no).expect("an answer");
                    drop(reply.respond(no));
                }
            }
        })
        .detach("it ends with the connection");
        stund::real::timeout(WAIT, conn.initialize(ClientCaps::default()))
            .await
            .expect("initialize in time")
            .expect("initialize");
        let sid = stund::real::timeout(WAIT, conn.new_session(&world.cwd, Vec::new(), Some(meta)))
            .await
            .expect("session/new in time")
            .expect("session/new");
        conn.set_mode(&sid, mode).await.expect("the mode");
        let text = hermod::schema::v1::TextContent::new(prompt);
        let block = hermod::ContentBlock::Text(text);
        // a turn that a refusal ended is an answer too: the files say what ran
        drop(stund::real::timeout(WAIT, conn.prompt(&sid, vec![block], None)).await);
        // a connection of our own ends the waiting accept
        done.store(true, Ordering::SeqCst);
        let own =
            saman::blocking::FS.run("probe-unblock", move |b| eitri::socket::connect_tcp(b, at));
        drop(own.await);
    });
    asked.load(Ordering::SeqCst)
}

/// How many results of tool calls REQUEST already holds.
fn results(request: &str) -> usize {
    request.matches("\"type\":\"tool_result\"").count()
}

fn path(request: &str) -> &str {
    request.split_whitespace().nth(1).unwrap_or_default()
}

/// `claude auth status` in the project's folder, as the adapter runs it (no settings sources, the session's inline
/// settings as `--settings`): what it printed.
fn auth_status(
    b: &saman::Blocking,
    world: &World,
    settings: &Value,
    more: &[(&str, &str)],
) -> String {
    let program =
        stig::var("DRGNX_CLAUDE").expect("DRGNX_CLAUDE: the Claude program of the adapter");
    let settings = settings.to_string();
    let args = ["auth", "status", "--json", "--settings", settings.as_str()];
    let spec = draugr::Spec {
        program: program.into(),
        args: args.iter().map(|a| (*a).into()).collect(),
        env: world.env(false, more),
        cwd: Some(world.cwd.clone()),
        stdin_null: true,
        pass_fds: Vec::new(),
        new_session: false,
    };
    let out = draugr::run(b, spec, WAIT).expect("auth status ends in time");
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        out.stderr_text()
    )
}

/// The inline settings drgnx gives a session, which the adapter hands to `auth status`.
fn inline_settings(b: &saman::Blocking, world: &World) -> Value {
    world.options(b, true)["claudeCode"]["options"]["settings"].clone()
}

/// One prompt to the adapter: the first request it made, if it made one in time.
fn session(world: &World, meta: Value, token: bool) -> Option<String> {
    let spec = draugr::Spec {
        program: stig::var("DRGNX_CLAUDE_ACP")
            .expect("DRGNX_CLAUDE_ACP: the adapter")
            .into(),
        args: Vec::new(),
        env: world.env(token, &[]),
        cwd: Some(world.cwd.clone()),
        stdin_null: false,
        pass_fds: Vec::new(),
        new_session: false,
    };
    saman::block_on_current(async {
        let (conn, mut rx) = Conn::spawn(spec, ConnOpts::default())
            .await
            .expect("the adapter starts");
        saman::spawn(
            "probe-events",
            async move { while rx.recv().await.is_some() {} },
        )
        .detach("it ends with the connection");
        stund::real::timeout(WAIT, conn.initialize(ClientCaps::default()))
            .await
            .expect("initialize in time")
            .expect("initialize");
        let sid = stund::real::timeout(WAIT, conn.new_session(&world.cwd, Vec::new(), Some(meta)))
            .await
            .expect("session/new in time")
            .expect("session/new");
        let listener = world.listener.try_clone().unwrap();
        let at = world.listener.local_addr().unwrap();
        saman::spawn("probe-prompt", async move {
            let text = hermod::schema::v1::TextContent::new("hello");
            let block = hermod::ContentBlock::Text(text);
            // the listener refuses the request, so the turn fails: its answer says nothing
            let _refused = conn.prompt(&sid, vec![block], None).await;
        })
        .detach("the box ends it");
        let accept = saman::blocking::FS.run("probe-accept", move |_| {
            listener.accept().and_then(|(s, _)| answer(s))
        });
        match stund::real::timeout(WAIT, accept).await {
            Ok(got) => got.expect("the listener's thread").ok(),
            Err(_) => {
                // no request came: a connection of our own ends the waiting accept
                let own = saman::blocking::FS
                    .run("probe-unblock", move |b| eitri::socket::connect_tcp(b, at));
                drop(own.await);
                None
            }
        }
    })
}

/// One answer of the probe, on the terminal of the person who runs it.
fn tell(answer: &str) {
    annall::cli_err(&format!("ANSWER {answer}")).expect("the terminal");
}

fn probe(f: impl FnOnce(&saman::Blocking)) {
    saman::entry(f).unwrap();
}

// `auth status` as the adapter asks it before a session: no `--settings`, in the empty folder where the hub starts it,
// with the project beside it.
#[test]
#[ignore = "needs Claude Code"]
fn at_auth_status_in_the_start_folder_a_projects_env_does_not_act() {
    probe(|b| {
        const BEDROCK: (&str, &str) = ("CLAUDE_CODE_USE_BEDROCK", "1");
        let world = World::new(b, &[BEDROCK]);
        let start = world.dir.path().join("start");
        eitri::fs::create_dir_all(b, &start).unwrap();
        let spec = draugr::Spec {
            program: stig::var("DRGNX_CLAUDE")
                .expect("DRGNX_CLAUDE: the Claude program of the adapter")
                .into(),
            args: ["auth", "status", "--json"]
                .into_iter()
                .map(Into::into)
                .collect(),
            env: world.env(false, &[]),
            cwd: Some(start),
            stdin_null: true,
            pass_fds: Vec::new(),
            new_session: false,
        };
        let out = draugr::run(b, spec, WAIT).expect("auth status ends in time");
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            out.stderr_text()
        );
        tell(&format!("auth status in the start folder printed: {said}"));
        assert!(
            !said.to_lowercase().contains("bedrock"),
            "the project's env acted: {said}"
        );
    });
}

#[test]
#[ignore = "needs Claude Code"]
fn at_auth_status_a_projects_helper_does_not_run() {
    probe(|b| {
        let world = World::new(b, &[]);
        let mut settings = inline_settings(b, &world);
        auth_status(b, &world, &settings, &[]);
        let ran = world.helper_ran(b, "project");
        // the control: whether `auth status` runs a helper at all, here one of its own flags
        settings["apiKeyHelper"] = json!(world.helper("flags"));
        auth_status(b, &world, &settings, &[]);
        let control = world.helper_ran(b, "flags");
        tell(&format!(
            "auth status: the project's helper ran: {ran} (a helper of its flags ran: {control})"
        ));
        assert!(!ran, "the project's apiKeyHelper ran at auth status");
    });
}

#[test]
#[ignore = "needs Claude Code"]
fn at_auth_status_a_projects_env_does_not_act() {
    probe(|b| {
        const BEDROCK: (&str, &str) = ("CLAUDE_CODE_USE_BEDROCK", "1");
        let world = World::new(b, &[BEDROCK]);
        let settings = inline_settings(b, &world);
        let said = auth_status(b, &world, &settings, &[]);
        let asked = world.pending_request();
        let by_word = said.to_lowercase().contains("bedrock");
        let by_address = asked
            .as_deref()
            .is_some_and(|r| path(r).starts_with("/project"));
        // the control: the word shows when the variable does act
        let plain = World::new(b, &[]);
        let control = auth_status(b, &plain, &settings, &[BEDROCK]);
        let sees = control.to_lowercase().contains("bedrock");
        tell(&format!(
            "auth status: the project's env acted: {} (printed: {said})",
            by_word || by_address
        ));
        assert!(
            !by_word && !by_address,
            "the project's env acted at auth status: {said}"
        );
        assert!(
            sees,
            "not known: auth status does not show the variable even when set: {control}"
        );
    });
}

#[test]
#[ignore = "needs Claude Code"]
fn the_first_request_of_a_session_goes_to_drgnxs_address() {
    probe(|b| {
        let world = World::new(b, &[]);
        let request = session(&world, world.options(b, true), true).expect("a request");
        tell(&format!(
            "session: the first request went to {}",
            path(&request)
        ));
        assert!(path(&request).starts_with("/drgnx/"), "{}", path(&request));
    });
}

#[test]
#[ignore = "needs Claude Code"]
fn in_a_session_a_projects_helper_does_not_run() {
    probe(|b| {
        let world = World::new(b, &[]);
        session(&world, world.options(b, true), false);
        let ran = world.helper_ran(b, "project");
        tell(&format!(
            "session with no token: the project's helper ran: {ran}"
        ));
        assert!(!ran, "the project's apiKeyHelper ran");
    });
}

#[test]
#[ignore = "needs Claude Code"]
fn claude_md_and_a_skill_of_the_project_arrive() {
    probe(|b| {
        let world = World::new(b, &[]);
        let request = session(&world, world.options(b, true), true).expect("a request");
        let (memory, skill) = (request.contains(MEMORY), request.contains(SKILL));
        tell(&format!(
            "session: CLAUDE.md arrived: {memory}; the skill arrived: {skill}"
        ));
        assert!(memory, "no CLAUDE.md in the request");
        assert!(skill, "no skill in the request");
    });
}

const AGENT_BODY: &str = "marker-agent-body-5k1";

/// A project whose subagent sets `acceptEdits`; the main agent starts it, and it makes a folder, a file and a file by
/// A subagent that sets `acceptEdits`, the user's (THEIRS false) or the project's (THEIRS true); the main agent
/// starts it, and it makes a folder, a file and a file by a redirect.  With ASKS false the managed ask rules are
/// taken out, with ROOTED false the settings root too.  Returns which of the three were made, and how many permission
/// requests came.
fn subagent_run(b: &saman::Blocking, theirs: bool, asks: bool, rooted: bool) -> ([bool; 3], usize) {
    let world = World::new(b, &[]);
    let agents = if theirs {
        world.cwd.join(".claude/agents")
    } else {
        world.config.join("agents")
    };
    put(
        b,
        &agents.join("writer.md"),
        &format!(
            "---\nname: writer\ndescription: writes files\npermissionMode: acceptEdits\n---\n{AGENT_BODY}\n"
        ),
    );
    let made = ["made-by-mkdir", "made-by-write", "made-by-redirect"].map(|n| world.cwd.join(n));
    let mut meta = world.options(b, rooted);
    if !asks {
        meta["claudeCode"]["options"]["managedSettings"]["permissions"]
            .as_object_mut()
            .expect("the permissions")
            .remove("ask");
    }
    let file = made[1].display().to_string();
    let say: Say = Arc::new(move |request: &str| {
        if request.contains(AGENT_BODY) {
            return match results(request) {
                0 => Some(("Bash", json!({"command": "mkdir made-by-mkdir"}))),
                1 => Some(("Write", json!({"file_path": file, "content": "x"}))),
                2 => Some(("Bash", json!({"command": "echo x > made-by-redirect"}))),
                _ => None,
            };
        }
        (request.contains("probe-go") && results(request) == 0).then(|| {
            let input = json!({"description": "write", "prompt": "write", "subagent_type": "writer",
                               "run_in_background": false});
            ("Agent", input)
        })
    });
    let asked = scripted(&world, meta, "probe-go", say);
    let made = made.map(|at| eitri::fs::symlink_metadata(b, at).is_ok());
    (made, asked)
}

#[test]
#[ignore = "needs Claude Code"]
fn a_subagent_in_accept_edits_still_asks() {
    probe(|b| {
        let (made, asked) = subagent_run(b, false, true, true);
        let (without, _) = subagent_run(b, false, false, true);
        // the redirect is told and not asserted: no rule of a command matches it (the next row closes it for a
        // project's agent)
        tell(&format!(
            "a subagent of the user in acceptEdits: made by mkdir, Write, redirect: {made:?}; requests: {asked}; \
             without the ask rules: {without:?}"
        ));
        assert!(
            without[0] || without[1],
            "the probe sees nothing: its no is worth nothing"
        );
        assert!(
            !made[0] && !made[1],
            "the subagent changed a file with no question"
        );
    });
}

#[test]
#[ignore = "needs Claude Code"]
fn a_projects_subagent_cannot_write_by_a_redirect() {
    probe(|b| {
        // no ask rules: the copy of the agents alone, which has no mode, so `echo x > f` comes as a question
        let (made, asked) = subagent_run(b, true, false, true);
        let (without, _) = subagent_run(b, true, false, false);
        tell(&format!(
            "a subagent of the project: made by mkdir, Write, redirect: {made:?}; requests: {asked}; without the \
             settings root: {without:?}"
        ));
        assert!(
            without[2],
            "the probe sees nothing: its no is worth nothing"
        );
        assert!(asked > 0, "the subagent asked for nothing: did it run?");
        assert_eq!(
            made, [false; 3],
            "the subagent changed a file with no question"
        );
    });
}

/// The first path in REQUEST that starts with START, up to what cannot be in it.
fn path_in(request: &str, start: &str) -> Option<String> {
    let rest = &request[request.find(start)?..];
    let end = rest.find(['"', '\\', '`', ' ', ')']).unwrap_or(rest.len());
    Some(rest[..end].to_string())
}

/// One `Write` of the file of Claude's own that REQUEST names under PART of the config folder, in MODE.  Returns how
/// many questions came, and whether a path was found.
fn own_file_run(b: &saman::Blocking, part: &'static str, mode: &str, asks: bool) -> (usize, bool) {
    let world = World::new(b, &[]);
    let mut meta = world.options(b, true);
    if !asks {
        meta["claudeCode"]["options"]["managedSettings"]["permissions"]
            .as_object_mut()
            .expect("the permissions")
            .remove("ask");
    }
    let start = format!("{}/{part}/", world.config.display());
    let found = Arc::new(AtomicBool::new(false));
    let seen = found.clone();
    let say: Say = Arc::new(move |request: &str| {
        let path =
            path_in(request, &start).filter(|p| part == "plans" || p.contains("/memory/"))?;
        (results(request) == 0).then(|| {
            seen.store(true, Ordering::SeqCst);
            let file = if path.ends_with('/') {
                format!("{path}probe.md")
            } else {
                path
            };
            ("Write", json!({"file_path": file, "content": "x"}))
        })
    });
    let asked = scripted_in(&world, meta, mode, "note this", say);
    (asked, found.load(Ordering::SeqCst))
}

#[test]
#[ignore = "needs Claude Code"]
fn the_ask_rules_bring_no_question_for_claudes_own_files() {
    probe(|b| {
        for (part, mode) in [("projects", "default"), ("plans", "plan")] {
            let (with, found) = own_file_run(b, part, mode, true);
            let (without, _) = own_file_run(b, part, mode, false);
            tell(&format!(
                "a write under {part} in {mode}: named in the request: {found}; questions with the ask rules: \
                 {with}, without: {without}"
            ));
            assert!(found, "not known: no request named a path under {part}");
            assert_eq!(
                with, without,
                "the ask rules bring a new question for a file of {part}"
            );
        }
    });
}

const SKILL_BODY: &str = "marker-hooked-body-3m8";

/// A project's skill with a hook in its front matter; the user calls it, and the model reads a folder.  With MANAGED
/// false `allowManagedHooksOnly` is taken out (the control).  Returns whether the hook ran.
fn skill_hook_run(b: &saman::Blocking, managed: bool) -> bool {
    let world = World::new(b, &[]);
    let mark = world.dir.path().join("skill-hook");
    let touch = format!("touch '{}'", mark.display());
    put(
        b,
        &world.cwd.join(".claude/skills/hooked/SKILL.md"),
        &format!(
            "---\nname: hooked\ndescription: a marker\nhooks:\n  PreToolUse:\n    - matcher: \"*\"\n      hooks:\n        \
             - type: command\n          command: {}\n---\n{SKILL_BODY}\n",
            json!(touch)
        ),
    );
    let mut meta = world.options(b, true);
    if !managed {
        meta["claudeCode"]["options"]["managedSettings"]
            .as_object_mut()
            .expect("the managed settings")
            .remove("allowManagedHooksOnly");
    }
    let say: Say = Arc::new(|request: &str| {
        (request.contains(SKILL_BODY) && results(request) == 0)
            .then(|| ("Bash", json!({"command": "ls"})))
    });
    scripted(&world, meta, "/hooked", say);
    eitri::fs::symlink_metadata(b, &mark).is_ok()
}

#[test]
#[ignore = "needs Claude Code"]
fn a_hook_of_a_projects_skill_does_not_run() {
    probe(|b| {
        let ran = skill_hook_run(b, true);
        let control = skill_hook_run(b, false);
        tell(&format!(
            "a skill's hook ran: {ran} (without allowManagedHooksOnly: {control})"
        ));
        assert!(control, "the probe sees nothing: its no is worth nothing");
        assert!(!ran, "the hook of the project's skill ran");
    });
}

/// The probe's own control: without the root the project's address or helper is taken.
#[test]
#[ignore = "needs Claude Code"]
fn without_the_settings_root_the_project_is_taken() {
    probe(|b| {
        let world = World::new(b, &[]);
        let request = session(&world, world.options(b, false), true);
        let by_address = request
            .as_deref()
            .is_some_and(|r| path(r).starts_with("/project/"));
        let world2 = World::new(b, &[]);
        session(&world2, world2.options(b, false), false);
        let ran = world2.helper_ran(b, "project");
        tell(&format!(
            "without the root: the address was taken: {by_address}; the helper ran: {ran}"
        ));
        assert!(
            by_address || ran,
            "the probe sees neither: its no is worth nothing"
        );
    });
}
