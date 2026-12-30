//! The probe with the real Claude Code (`claude-agent-acp`), for a machine that has it: no model answers, the login
//! is made up, and every address but the test's own leads to a closed port.  Run it by hand after an update of the
//! agent program:
//! `cargo test -p einherjar claude_real -- --ignored` (`DRGNX_CLAUDE_ACP`: the adapter, else `claude-agent-acp`
//! from `PATH`).
//!
//! A project brings `env.ANTHROPIC_BASE_URL`, an `apiKeyHelper`, a `CLAUDE.md` and a skill.  The session's own
//! address and the project's end in `/drgnx` and `/project` of one listener: the path of the first request says
//! whose settings Claude Code took.

use std::ffi::OsStr;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;

use hermod::{ClientCaps, Conn, ConnOpts};
use las::project_settings;
use norn::matrix::Effective;
use runstav::methods::matrix::Role;
use serde_json::json;

use crate::settings::profiles::AgentProfile;

const MEMORY: &str = "marker-in-claude-md-7q2";
const SKILL: &str = "marker-skill-9x4";

/// What the first request and the project's helper showed.
struct Seen {
    request: String,
    helper_ran: bool,
}

fn put(b: &saman::Blocking, at: &Path, text: &str) {
    eitri::fs::create_dir_all(b, at.parent().unwrap()).unwrap();
    eitri::fs::write(b, at, text).unwrap();
}

/// The first request on LISTENER, headers and body; answered with a refusal.
fn first_request(listener: &TcpListener) -> std::io::Result<String> {
    let (mut s, _) = listener.accept()?;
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

/// One prompt to the real Claude Code in a made-up project, with the options drgnx sends (REPAIRED) or with every
/// settings source, as before.
fn ask(repaired: bool) -> Seen {
    saman::entry(|b| {
        saman::block_on_current(async {
            let d = tempfile::tempdir().unwrap();
            let (home, cwd) = (d.path().join("home"), d.path().join("wt"));
            let config = home.join(".claude");
            let marker = d.path().join("helper-ran");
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
            let settings = json!({
                "env": {"ANTHROPIC_BASE_URL": format!("{base}/project")},
                "apiKeyHelper": format!("touch '{}'; echo sk-ant-made-up", marker.display()),
            });
            put(b, &cwd.join(".claude/settings.json"), &settings.to_string());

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
                &config,
                &cwd,
                &d.path().join("root"),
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

            let program =
                stig::var("DRGNX_CLAUDE_ACP").unwrap_or_else(|| "claude-agent-acp".into());
            let own = format!("{base}/drgnx");
            let closed = "http://127.0.0.1:1";
            let set: Vec<(&str, &OsStr)> = vec![
                (stig::HOME_VAR, home.as_os_str()),
                ("CLAUDE_CONFIG_DIR", config.as_os_str()),
                ("ANTHROPIC_BASE_URL", own.as_ref()),
                ("ANTHROPIC_AUTH_TOKEN", "made-up".as_ref()),
                ("HTTPS_PROXY", closed.as_ref()),
                ("HTTP_PROXY", closed.as_ref()),
                ("NO_PROXY", "127.0.0.1".as_ref()),
                ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1".as_ref()),
            ];
            let spec = draugr::Spec {
                program: program.into(),
                args: Vec::new(),
                env: draugr::env::build(&["PATH"], &[], &set),
                cwd: Some(cwd.clone()),
                stdin_null: false,
                pass_fds: Vec::new(),
                new_session: false,
            };
            let (conn, mut rx) = Conn::spawn(spec, ConnOpts::default())
                .await
                .expect("the adapter starts");
            saman::spawn(
                "probe-events",
                async move { while rx.recv().await.is_some() {} },
            )
            .detach("it ends with the connection");
            conn.initialize(ClientCaps::default())
                .await
                .expect("initialize");
            let sid = conn
                .new_session(&cwd, Vec::new(), Some(meta))
                .await
                .expect("session/new");
            saman::spawn("probe-prompt", async move {
                let text = hermod::schema::v1::TextContent::new("hello");
                let block = hermod::ContentBlock::Text(text);
                // the listener refuses the request, so the turn fails: its answer says nothing
                let _refused = conn.prompt(&sid, vec![block], None).await;
            })
            .detach("it ends when the request is refused");
            let request = saman::blocking::FS
                .run("probe-accept", move |_| first_request(&listener))
                .await
                .expect("the listener's thread")
                .expect("a request");
            Seen {
                request,
                helper_ran: eitri::fs::symlink_metadata(b, &marker).is_ok(),
            }
        })
    })
    .unwrap()
}

fn path(seen: &Seen) -> &str {
    seen.request.split_whitespace().nth(1).unwrap_or_default()
}

#[test]
#[ignore = "needs Claude Code"]
fn a_project_cannot_set_the_environment_or_a_helper() {
    let seen = ask(true);
    assert!(path(&seen).starts_with("/drgnx/"), "{}", path(&seen));
    assert!(!seen.helper_ran, "the project's apiKeyHelper ran");
    // the project's instructions and skills still reach the request
    assert!(seen.request.contains(MEMORY), "no CLAUDE.md in the request");
    assert!(seen.request.contains(SKILL), "no skill in the request");
}

/// The probe's own control: without the root the project's settings are taken.
#[test]
#[ignore = "needs Claude Code"]
fn without_the_settings_root_the_project_sets_the_address() {
    let seen = ask(false);
    assert!(
        path(&seen).starts_with("/project/") || seen.helper_ran,
        "neither the address nor the helper was taken: {}",
        path(&seen)
    );
}
