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

use std::ffi::{OsStr, OsString};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use hermod::{ClientCaps, Conn, ConnOpts};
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
    let routes = eitri::fs::read_to_string(b, "/proc/net/route").expect("the routes");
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
    s.write_all(b"HTTP/1.1 401 Unauthorized\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")?;
    Ok(String::from_utf8_lossy(&got).into_owned())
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
