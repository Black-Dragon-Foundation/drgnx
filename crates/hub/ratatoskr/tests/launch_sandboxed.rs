//! Task 10's rows `launch-sandboxed/*`, run for real: the spec `launch::launch_on` builds is prepared by Gleipnir and
//! spawned through draugr, and a shell inside tries what a session must not do.  The sandbox is a hard requirement
//! (a skip would be a pass nobody checked): a host with no usable tier fails these tests with the reason.  So they are
//! the sandbox lane's (`#[ignore]`, run with `-- --ignored` on a host with bwrap and user namespaces: CI's runner
//! job, the desktop), never a container's, which has neither.  Fixtures live under /tmp/glp-XXXXXX; HOME points there.
#![cfg(target_os = "linux")]

use gleipnir::{Sandbox, Tier};
use holl::agents::launch::{NetCell, agent_home, chat_launch, launch_on, scratch_dir, with_stdin};
use holl::agents::lock::{Enforced, LaunchPlan};
use holl::sandbox::{SessionShape, helper_at};
use runstav::paths::{self, Env};
use std::path::{Path, PathBuf};
use std::time::Duration;

const RATATOSKR: &str = env!("CARGO_BIN_EXE_drgnx");

struct Fx {
    _dir: tempfile::TempDir,
    b: PathBuf,
}

impl Fx {
    fn new(b2: &saman::Blocking) -> Fx {
        let dir = tempfile::Builder::new()
            .prefix("glp-")
            .tempdir_in("/tmp")
            .unwrap();
        let b = eitri::fs::canonicalize(b2, dir.path()).unwrap();
        for d in [
            "home/.claude",
            "home/.codex",
            "wt/.codex",
            "outside",
            "run",
            "t",
        ] {
            eitri::fs::create_dir_all(b2, b.join(d)).unwrap();
        }
        eitri::fs::write(b2, b.join("home/.codex/auth.json"), "codex-token").unwrap();
        eitri::fs::write(b2, b.join("home/secret.txt"), "home-file").unwrap();
        eitri::fs::write(b2, b.join("wt/.codex/config.toml"), "orig").unwrap();
        Fx { _dir: dir, b }
    }

    fn p(&self, rel: &str) -> PathBuf {
        self.b.join(rel)
    }

    fn env(&self) -> Env {
        let s = |rel: &str| self.p(rel).to_str().unwrap().to_owned();
        Env::new(
            &[
                (stig::HOME_VAR, &s("home")),
                (stig::SYSTEM_RUNTIME_VAR, &s("run")),
                ("TMPDIR", &s("t")),
                ("PATH", "/usr/bin:/bin"),
            ],
            rustix::process::geteuid().as_raw(),
        )
    }

    fn plan(&self, script: &str) -> LaunchPlan {
        LaunchPlan {
            argv: vec!["/bin/bash".into(), "-c".into(), script.into()],
            env: vec![],
            session_meta: None,
            protected_ro: vec![self.p("wt/.codex")],
            login_dir: Some(self.p("home/.claude")),
            enforced: Enforced::Yes,
            gateway: false,
            trace: None,
            ro_files: Vec::new(),
            gateway_url_env: Vec::new(),
            secrets_bus: false,
            starts_apart: false,
            own_home: None,
        }
    }

    /// Run the plan in `shape` on `tier`; its exit code.  A tier that is not usable here fails the test.
    fn run(&self, b: &saman::Blocking, tier: Tier, plan: &LaunchPlan, shape: &SessionShape) -> i32 {
        self.run_with(b, tier, plan, shape, || ())
    }

    /// [`Fx::run`] in the hub's order: nothing has made the session dir before the launch, and `between` runs after the
    /// launch and before the spawn (where `agents/start` binds the session's `mcp.sock`).
    fn run_with(
        &self,
        b: &saman::Blocking,
        tier: Tier,
        plan: &LaunchPlan,
        shape: &SessionShape,
        between: impl FnOnce(),
    ) -> i32 {
        let sb = sandbox(b, tier);
        let env = self.env();
        let launch =
            launch_on(b, &env, &sb, plan, shape).unwrap_or_else(|r| panic!("refused: {r}"));
        between();
        saman::apart(b, "launch-wait", async {
            let mut child = draugr::spawn_pinned(launch.spec).await.expect("spawn");
            let deadline = std::time::Duration::from_secs(20);
            if let Some(fd) = launch.status {
                gleipnir::read_status(fd, &|d| child.stderr().ended(d), deadline)
                    .unwrap_or_else(|r| panic!("the sandbox did not start: {r}"));
            }
            let status = child.wait().await.expect("wait").expect("status");
            status.code().unwrap_or(-1)
        })
        .unwrap()
    }

    fn shape(&self, net: NetCell) -> SessionShape {
        SessionShape {
            sid: "S1".into(),
            cwd: self.p("wt"),
            write: vec![self.p("wt")],
            read: vec![],
            net,
            sockets: vec![],
            browser: None,
            resume: None,
            view: None,
        }
    }
}

/// The sandbox of `tier` here; a tier that is not usable fails the test.
fn sandbox(b: &saman::Blocking, tier: Tier) -> Sandbox {
    Sandbox::detect(b, tier, helper_at(Path::new(RATATOSKR)), None)
        .unwrap_or_else(|r| panic!("the {tier:?} tier is not usable here: {r}"))
}

/// The reduced tier where the kernel has Landlock ABI 9, else the full tier: the row's check runs under a real
/// sandbox either way (no CI runner's kernel has ABI 9 yet; the escape suite's reduced rows list that).
fn reduced() -> Tier {
    let abi = gleipnir::landlock::kernel_abi();
    if abi >= 9 {
        Tier::Reduced
    } else {
        annall::err_line(&format!(
            "the kernel's Landlock ABI is {abi}, below the reduced tier's 9: this row runs on the full tier"
        ));
        Tier::Full
    }
}
/// `agents/start`'s order: the launch of a new session id makes its session dir (no MCP session or agent socket has),
/// the hub binds the session's `mcp.sock` in it before the spawn, and the agent inside finds that socket.  A launch
/// that is refused leaves no session dir behind.
#[test]
#[ignore = "needs the real sandbox (bwrap with user namespaces): the sandbox lane"]
fn a_new_sessions_launch_makes_its_dir_and_a_refused_one_leaves_none() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        let env = fx.env();
        let socket = paths::socket_path(b, &env);
        let dir = paths::session_dir(&env, &socket, "S1").unwrap();
        assert!(eitri::fs::symlink_metadata(b, &dir).is_err());
        let mcp = dir.join(paths::SESSION_MCP_SOCKET);
        let script = format!("[ -S {m} ] || exit 11; exit 0", m = mcp.display());
        let mut bound = None;
        let code = fx.run_with(
            b,
            reduced(),
            &fx.plan(&script),
            &fx.shape(NetCell::ProviderOnly),
            || bound = Some(eitri::socket::listen_unix(b, &mcp).unwrap()),
        );
        assert_eq!(code, 0, "the agent did not find mcp.sock");
        drop(bound);

        let gone = paths::session_dir(&env, &socket, "S2").unwrap();
        let mut shape = fx.shape(NetCell::ProviderOnly);
        shape.sid = "S2".into();
        shape.write = vec![fx.p("home")];
        let refused = launch_on(b, &env, &sandbox(b, reduced()), &fx.plan("exit 0"), &shape)
            .expect_err("a writable home is refused");
        assert_eq!(refused.rule, gleipnir::Rule::ExposesUser, "{refused}");
        assert!(
            eitri::fs::symlink_metadata(b, &gone).is_err(),
            "{} was left",
            gone.display()
        );
    })
    .unwrap();
}

/// The hub speaks ACP on an agent session's stdin and stdout: what it writes reaches the program inside the sandbox
/// (`launch::with_stdin`; a job's stdin stays `/dev/null`).
#[test]
#[ignore = "needs the real sandbox (bwrap with user namespaces): the sandbox lane"]
fn an_agent_sessions_stdin_reaches_the_program_inside() {
    saman::entry(|b| {
        use tokio::io::AsyncWriteExt;
        let fx = Fx::new(b);
        let env = fx.env();
        let plan = fx.plan("read -r l || exit 11; [ \"$l\" = ping ] || exit 12; exit 0");
        let launch = launch_on(
            b,
            &env,
            &sandbox(b, reduced()),
            &plan,
            &fx.shape(NetCell::ProviderOnly),
        )
        .unwrap_or_else(|r| panic!("refused: {r}"));
        let launch = with_stdin(launch);
        let code = saman::block_on_current(async {
            let mut child = draugr::spawn_pinned(launch.spec).await.expect("spawn");
            let mut stdin = child.take_stdin().expect("a pipe on the agent's stdin");
            if let Some(fd) = launch.status {
                gleipnir::read_status(fd, &|d| child.stderr().ended(d), Duration::from_secs(20))
                    .unwrap_or_else(|r| panic!("the sandbox did not start: {r}"));
            }
            stdin.write_all(b"ping\n").await.expect("write");
            drop(stdin);
            let status = child.wait().await.expect("wait").expect("status");
            status.code().unwrap_or(-1)
        });
        assert_eq!(code, 0, "the program did not read the hub's line");
    })
    .unwrap();
}

/// A view's rule with the names of secret files and nothing else.
struct Names;

impl gleipnir::view::Rule for Names {
    fn refuses(&self, path: PathBuf) -> gleipnir::view::Answer<'_> {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let why = stig::secret::named(&name).then(|| "a secret".to_owned());
        Box::pin(async move { why })
    }

    fn number(&self) -> u64 {
        0
    }
}

/// A chat in the real sandbox reads its project through the view: it searches the whole project, and no way that it
/// tries gives it the text of a private file, also of one that comes or is saved after the launch.
#[test]
#[ignore = "needs the real sandbox (bwrap with user namespaces) and /dev/fuse: the sandbox lane"]
fn a_chat_searches_the_whole_project_and_gets_no_private_text() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        let put = |rel: &str, text: &str| eitri::fs::write(b, fx.p(rel), text).unwrap();
        put("wt/ok.txt", "plain text\n");
        put("wt/.env", "MADE_UP=1\n");
        eitri::fs::symlink(b, ".env", fx.p("wt/to-env")).unwrap();
        let at = fx.p("run/view");
        eitri::fs::create_dir_all(b, &at).unwrap();
        // not the test's own thread: it waits for the program whose reads the pool answers
        let pool = saman::Executor::new(2).unwrap();
        let view = pool
            .drive(gleipnir::view::View::new(fx.p("wt"), Names))
            .unwrap();
        let mounted = gleipnir::view::serve::mount(view, &at, pool.handle()).expect("the view");
        let script = "grep -rq 'plain text' . || exit 11
            grep -rq MADE_UP . 2>/dev/null && exit 12
            cat .e* 2>/dev/null | grep -q MADE_UP && exit 13
            cat to-env 2>/dev/null | grep -q MADE_UP && exit 14
            cat late.key 2>/dev/null | grep -q MADE_UP && exit 15
            [ -e late.key ] || exit 16
            exit 0";
        let mut shape = fx.shape(NetCell::ProviderOnly);
        shape.write = vec![];
        shape.read = vec![fx.p("wt")];
        shape.view = Some(at.clone());
        let code = fx.run_with(b, Tier::Full, &fx.plan(script), &shape, || {
            put("wt/late.key", "MADE_UP=2\n");
            put("wt/.env.saving", "MADE_UP=3\n");
            eitri::fs::rename(b, fx.p("wt/.env.saving"), fx.p("wt/.env")).unwrap();
        });
        assert_eq!(code, 0, "see the script for the check that this code is");
        drop(mounted);
    })
    .unwrap();
}

/// The start of the agent program of an extension, as a session of it gets it: it writes in its own folder, reads its
/// project, reaches the host of its card through the hub's proxy and nothing else, and sees neither the user's home,
/// the hub's data nor another agent's folder.
///
/// That the agent reads the project through its view, without the private files, is a proof by hand: the image of the
/// `agent-sandbox` stage has no `fusermount3`, so there the program starts without a view. By hand, on a machine that
/// may build and has `fusermount3`, bubblewrap and `/dev/fuse`, in a checkout, without `DRGNX_TEST_SANDBOX_LANE`:
/// `cargo test -p ratatoskr --features ratatoskr/test-hooks --test it -- --ignored --exact
/// launch_sandboxed::an_agent_of_an_extension_starts_with_its_own_folder_and_sees_no_other`
/// It must pass: then the project is mounted as a view and a search of it finds no line of `.env`.
#[test]
#[ignore = "needs the real sandbox (bwrap with user namespaces): the sandbox lane"]
fn an_agent_of_an_extension_starts_with_its_own_folder_and_sees_no_other() {
    saman::entry(|b| {
        use holl::agents::net::SessionNet;
        let fx = Fx::new(b);
        let env = fx.env();
        let put = |at: PathBuf, text: &str| eitri::fs::write(b, at, text).unwrap();
        let project = fx.p("proj");
        eitri::fs::create_dir_all(b, &project).unwrap();
        put(project.join("README"), "readme\n");
        put(project.join(".env"), "MADE_UP=1\n");
        let home = agent_home(b, &env, "made.agent").unwrap();
        let other = agent_home(b, &env, "other.agent").unwrap();
        put(other.join("kept"), "MADE_UP=2\n");
        let data = paths::data_dir(&env);
        put(data.join("made-up"), "MADE_UP=3\n");
        let at = fx.p("run/view");
        eitri::fs::create_dir_all(b, &at).unwrap();
        // not the test's own thread: it waits for the program whose reads the pool answers
        let pool = saman::Executor::new(2).unwrap();
        let mounted = stig::var_os(stig::SANDBOX_LANE_VAR).is_none().then(|| {
            let view = pool
                .drive(gleipnir::view::View::new(project.clone(), Names))
                .unwrap();
            gleipnir::view::serve::mount(view, &at, pool.handle()).expect("the view")
        });
        let private = if mounted.is_some() {
            "grep -rq MADE_UP . 2>/dev/null && exit 14"
        } else {
            ":"
        };
        let (llm, port, log) = mock_llm(b, &fx);
        // it ends with the test, however the test ends
        let llm = Ended(llm);
        let script = format!(
            "[ \"$HOME\" = {home} ] || exit 11
            echo n > \"$HOME/note\" || exit 12
            grep -q readme README || exit 13
            {private}
            cat {user}/secret.txt 2>/dev/null && exit 15
            cat {other}/kept 2>/dev/null && exit 16
            cat {data}/made-up 2>/dev/null && exit 17
            echo x 2>/dev/null > {other}/planted && exit 18
            out=$(curl -sS --proxytunnel -x \"$HTTPS_PROXY\" -H 'content-type: application/json' \
            -d '{BODY}' http://llm.test:{port}/v1/messages) || exit 19
            echo \"$out\" | grep -q msg-1 || exit 20
            curl -fsS --proxytunnel -x \"$HTTPS_PROXY\" http://other.test:{port}/ >/dev/null 2>&1 && exit 21
            curl -sS -m 5 --noproxy '*' http://127.0.0.1:{port}/ >/dev/null 2>&1 && exit 22
            exit 0",
            home = home.display(),
            user = fx.p("home").display(),
            other = other.display(),
            data = data.display(),
        );
        let (mut plan, mut shape) =
            chat_launch(b, &env, &fx.plan(&script), "A1", &project).unwrap();
        plan.own_home = Some(home.clone());
        plan.login_dir = None;
        shape.view = mounted.as_ref().map(|_| at.clone());
        let launch = launch_on(b, &env, &sandbox(b, Tier::Full), &plan, &shape)
            .unwrap_or_else(|r| panic!("refused: {r}"));
        let dir = paths::session_dir(&env, &paths::socket_path(b, &env), &shape.sid).unwrap();
        let (code, tail) = saman::block_on_current(async {
            let allow =
                vec![gleipnir::net::host::parse_target(&format!("llm.test:{port}")).unwrap()];
            // both names lead to the mock: only the list of the session tells them apart
            let pinned = ["llm.test", "other.test"]
                .map(|name| (name.to_string(), std::net::Ipv4Addr::LOCALHOST.into()))
                .to_vec();
            let net = SessionNet::start(&dir, &shape.sid, allow, pinned, None)
                .await
                .expect("the proxy");
            let mut child = draugr::spawn_pinned(launch.spec).await.expect("spawn");
            if let Some(fd) = launch.status {
                gleipnir::read_status(fd, &|d| child.stderr().ended(d), Duration::from_secs(20))
                    .unwrap_or_else(|r| panic!("the sandbox did not start: {r}"));
            }
            let status = child.wait().await.expect("wait").expect("status");
            let tail = child.stderr_tail();
            net.end().await;
            (status.code().unwrap_or(-1), tail)
        });
        drop(llm);
        assert_eq!(
            code, 0,
            "see the script for the check that this code is: {tail}"
        );
        assert!(eitri::fs::present(b, home.join("note")));
        assert!(!eitri::fs::present(b, other.join("planted")));
        assert!(
            eitri::fs::read_to_string(b, &log).is_ok_and(|t| t.contains("\"request\"")),
            "the mock saw no request"
        );
        drop(mounted);
    })
    .unwrap();
}

/// A mock process that ends with the test.
struct Ended(draugr::StdChild);

impl Drop for Ended {
    fn drop(&mut self) {
        annall::done(self.0.kill(), "launch_sandboxed");
        annall::done(self.0.wait(), "launch_sandboxed");
    }
}

/// A Messages API request body the mock LLM's script answers (`msg-1`).
const BODY: &str =
    r#"{"model": "m", "max_tokens": 8, "messages": [{"role": "user", "content": "hi"}]}"#;

/// `ratatoskr-mock llm` (domr's, built when it is not there) on the conformance fixture's script,
/// logging to the fixture's `llm.log`: the child, its port and the log.
fn mock_llm(b: &saman::Blocking, fx: &Fx) -> (draugr::StdChild, u16, PathBuf) {
    use std::io::BufRead;
    let mock = skuld::workspace_bin_built(b, "domr", "ratatoskr-mock", None);
    let script = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../test/conformance/fixtures/llm-messages.json");
    let log = fx.p("llm.log");
    let mut llm = holl::proc::Command::new(&mock)
        .args(["llm", "--script"])
        .arg(&script)
        .arg("--log")
        .arg(&log)
        .spawn(
            b,
            holl::proc::Io::Inherit,
            holl::proc::Io::Pipe,
            holl::proc::Io::Inherit,
        )
        .expect("ratatoskr-mock llm");
    let mut line = String::new();
    std::io::BufReader::new(llm.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let port: u16 = line
        .trim()
        .strip_prefix("MOCK-LLM-PORT ")
        .and_then(|p| p.parse().ok())
        .unwrap_or_else(|| panic!("the mock said {line:?}"));
    (llm, port, log)
}

/// A sandboxed session on a gateway profile reaches the hub's gateway through its relay: a real hub in the fixture's
/// environment opens session S1's MCP session and registers its token on S1's `gateway.sock` (as `agents/start` does
/// for a sandboxed gateway profile), the plan is on the gateway's socket (`LaunchPlan::gateway`), and `curl` inside
/// posts to `$ANTHROPIC_BASE_URL` (the second relay port; loopback is in `NO_PROXY`, so not through the proxy), which
/// the gateway forwards to `ratatoskr-mock llm`.
#[test]
#[ignore = "needs the real sandbox (bwrap with user namespaces): the sandbox lane"]
fn a_gateway_session_reaches_the_hubs_gateway_through_its_relay() {
    saman::entry(|b| {
    use holl::client::Client;
    use serde_json::json;
    let fx = Fx::new(b);
    let env = fx.env();
    let (mut llm, port, log) = mock_llm(b, &fx);
    let me = std::process::id();
    // the hub's runtime dir is private, as a user's is
    {
        use std::os::unix::fs::PermissionsExt;
        eitri::fs::set_permissions(b, fx.p("run"), std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let mut hub = holl::proc::Command::new(RATATOSKR)
        .args(["serve", "--foreground", "--parent-pid", &me.to_string()])
        .env_clear()
        .envs([
            (stig::HOME_VAR, fx.p("home")),
            (stig::SYSTEM_RUNTIME_VAR, fx.p("run")),
            ("TMPDIR", fx.p("t")),
            ("PATH", PathBuf::from("/usr/bin:/bin")),
            ("RATATOSKR_SUPERVISOR", PathBuf::from("none")),
        ])
        .current_dir(fx.p(""))
        .spawn(b,
            holl::proc::Io::Null,
            holl::proc::Io::Null,
            holl::proc::Io::file(eitri::create_exclusive(b, &fx.p("hub.err"), 0o666).unwrap()),
        )
        .expect("the hub");
    let within = Duration::from_secs(10);
    // a look repeated: the hub says nothing when it is ready; 30 s only bounds a failure
    let mut c = skuld::wait_until(
        "the hub answers a client (its stderr is hub.err)",
        30,
        || Client::user(b, &env, Duration::from_secs(2)).ok(),
    );
    let provider = json!({"a": {"kind": "anthropic", "url": format!("http://127.0.0.1:{port}"),
                                "caps": ["chat"], "messages": true}});
    let set = c
        .call(
            "config/settings",
            json!({"overrides": [{"name": "ai.providers", "source": "row", "value": provider}]}),
            within,
        )
        .expect("the provider table");
    // the providers are a trust key: the hub holds the change until the user allows it
    let id = set["pending"][0]["id"].as_str().expect("held");
    let allowed = c
        .call(
            "config/settings-confirm",
            json!({"id": id, "allow": true}),
            within,
        )
        .expect("the user's answer");
    assert_eq!(allowed["applied"], true, "{allowed}");
    c.call(
        "mcp/session",
        json!({"agent": "s-0000000a", "sid": "S1", "cwd": fx.p("wt"), "owner": me}),
        within,
    )
    .expect("the session's MCP session");
    let r = c
        .call(
            "gateway/register",
            json!({"chain": [["a", null]], "agent": "s-0000000a", "sid": "S1"}),
            within,
        )
        .expect("the session's registration");
    let token = r["token"].as_str().expect("a token").to_string();
    assert!(
        r["socket"].is_string() && r.get("url").is_none_or(|u| u.is_null()),
        "{r}"
    );

    let mut plan = fx.plan(&format!(
        "out=$(curl -sS -H \"Authorization: Bearer $ANTHROPIC_AUTH_TOKEN\" -H 'content-type: application/json' \
         -d '{BODY}' \"$ANTHROPIC_BASE_URL/v1/messages\") || exit 11; \
         echo \"$out\" | grep -q msg-1 || exit 12; exit 0"
    ));
    plan.gateway = true;
    plan.env = vec![("ANTHROPIC_AUTH_TOKEN".into(), token)];
    let shape = fx.shape(NetCell::ProviderOnly);
    let launch = launch_on(b, &env, &sandbox(b, Tier::Full), &plan, &shape)
        .unwrap_or_else(|r| panic!("refused: {r}"));
    let (code, tail) = saman::block_on_current(async {
        let mut child = draugr::spawn_pinned(launch.spec).await.expect("spawn");
        if let Some(fd) = launch.status {
            gleipnir::read_status(fd, &|d| child.stderr().ended(d), Duration::from_secs(20))
                .unwrap_or_else(|r| panic!("the sandbox did not start: {r}"));
        }
        let status = child.wait().await.expect("wait").expect("status");
        (status.code().unwrap_or(-1), child.stderr_tail())
    });
    drop(c);
    annall::done(hub.kill(), "launch_sandboxed");
    annall::done(hub.wait(), "launch_sandboxed");
    annall::done(llm.kill(), "launch_sandboxed");
    annall::done(llm.wait(), "launch_sandboxed");
    assert_eq!(code, 0, "the gateway was not reached: {tail}");
    assert!(
        eitri::fs::read_to_string(b, &log).is_ok_and(|t| t.contains("\"request\"")),
        "the mock saw no request"
    );
}).unwrap();
}

/// The child's side of `hub_socket_identifies_its_session`: MCP over `ratatoskr mcp-bridge` to its own `mcp.sock`
/// (a coprocess, each answer read before the next line goes), announcing what it got on stdout.
const IDENTIFY: &str = r#"
[ -S "$OWN" ] || exit 11
[ -e "$OTHER" ] && exit 12
coproc B { "$BRIDGE" mcp-bridge --socket "$OWN"; }
send() { printf '%s\n' "$1" >&"${B[1]}"; }
send '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"t","version":"0"}}}'
read -r l <&"${B[0]}" || exit 13
send '{"jsonrpc":"2.0","method":"notifications/initialized"}'
send '{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"work","arguments":{"op":"hello","args":{}}}}'
read -r l <&"${B[0]}" || exit 14
echo "hello: $l"
send '{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"work","arguments":{"op":"hello","args":{"session":"S2"}}}}'
read -r l <&"${B[0]}" || exit 15
echo "as-other: $l"
eval "exec ${B[1]}>&-"
wait
exit 0
"#;

/// Pattern C (the child announces what its socket answered, then exits).  A session's tools speak only for the
/// session that owns the socket: a real hub mints `mcp.sock` for S1 and S2 (`mcp/session`), S1's sandboxed child
/// sees its own socket and not S2's, the hub's answer through its socket names S1's agent, and a call that names S2
/// is refused before any tool runs.
#[test]
#[ignore = "needs the real sandbox (bwrap with user namespaces): the sandbox lane"]
fn hub_socket_identifies_its_session() {
    saman::entry(|b| {
        use holl::client::Client;
        use serde_json::json;
        let fx = Fx::new(b);
        let env = fx.env();
        let me = std::process::id();
        {
            use std::os::unix::fs::PermissionsExt;
            eitri::fs::set_permissions(b, fx.p("run"), std::fs::Permissions::from_mode(0o700))
                .unwrap();
        }
        let mut hub = holl::proc::Command::new(RATATOSKR)
            .args(["serve", "--foreground", "--parent-pid", &me.to_string()])
            .env_clear()
            .envs([
                (stig::HOME_VAR, fx.p("home")),
                (stig::SYSTEM_RUNTIME_VAR, fx.p("run")),
                ("TMPDIR", fx.p("t")),
                ("PATH", PathBuf::from("/usr/bin:/bin")),
                ("RATATOSKR_SUPERVISOR", PathBuf::from("none")),
            ])
            .current_dir(fx.p(""))
            .spawn(
                b,
                holl::proc::Io::Null,
                holl::proc::Io::Null,
                holl::proc::Io::file(eitri::create_exclusive(b, &fx.p("hub.err"), 0o666).unwrap()),
            )
            .expect("the hub");
        let within = Duration::from_secs(10);
        // a look repeated: the hub says nothing when it is ready; 30 s only bounds a failure
        let mut c = skuld::wait_until(
            "the hub answers a client (its stderr is hub.err)",
            30,
            || Client::user(b, &env, Duration::from_secs(2)).ok(),
        );
        let mut sockets = Vec::new();
        for (agent, sid) in [("agent-one", "S1"), ("agent-two", "S2")] {
            let r = c
                .call(
                    "mcp/session",
                    json!({"agent": agent, "sid": sid, "cwd": fx.p("wt"), "owner": me}),
                    within,
                )
                .expect("the session's MCP session");
            sockets.push(r["socket"].as_str().expect("its socket").to_string());
        }
        // the bridge by the path that the hub gives a session under bwrap: nothing is copied where the child may read it
        let out = fx.p("wt/child.out");
        let script = format!("exec >{}\n{IDENTIFY}", out.display())
            .replace("$OWN", &sockets[0])
            .replace("$OTHER", &sockets[1])
            .replace("$BRIDGE", gleipnir::HELPER_INSIDE);
        let launch = launch_on(
            b,
            &env,
            &sandbox(b, Tier::Full),
            &fx.plan(&script),
            &fx.shape(NetCell::ProviderOnly),
        )
        .unwrap_or_else(|r| panic!("refused: {r}"));
        let (code, tail) = saman::block_on_current(async {
            let mut child = draugr::spawn_pinned(launch.spec).await.expect("spawn");
            if let Some(fd) = launch.status {
                gleipnir::read_status(fd, &|d| child.stderr().ended(d), Duration::from_secs(20))
                    .unwrap_or_else(|r| panic!("the sandbox did not start: {r}"));
            }
            let status = child.wait().await.expect("wait").expect("status");
            (status.code().unwrap_or(-1), child.stderr_tail())
        });
        drop(c);
        annall::done(hub.kill(), "launch_sandboxed");
        annall::done(hub.wait(), "launch_sandboxed");
        let said = eitri::fs::read_to_string(b, &out).unwrap_or_default();
        assert_eq!(code, 0, "the child: {said} {tail}");
        let line = |tag: &str| -> serde_json::Value {
            let l = said
                .lines()
                .find_map(|l| l.strip_prefix(tag))
                .unwrap_or_else(|| panic!("no {tag} in {said}"));
            serde_json::from_str(l).unwrap()
        };
        let hello = line("hello: ");
        let said = |v: &serde_json::Value| -> String {
            let content = v["result"]["content"].as_array().into_iter().flatten();
            content.filter_map(|c| c["text"].as_str()).collect()
        };
        assert!(said(&hello).contains("agent-one"), "{hello}");
        let other = line("as-other: ");
        assert_eq!(other["result"]["isError"], true, "{other}");
        assert!(
            said(&other).contains("tools never take an identity"),
            "{other}"
        );
    })
    .unwrap();
}

/// A sandboxed session reaches its provider through its own proxy: the hub's order (the launch makes the session dir,
/// `agents::net::SessionNet` binds `proxy.sock` in it, then the spawn), and `curl` inside, tunnelling through
/// `HTTPS_PROXY` (the relay port), reaches `ratatoskr-mock llm` under a pinned name.
#[test]
#[ignore = "needs the real sandbox (bwrap with user namespaces): the sandbox lane"]
fn a_session_reaches_its_provider_through_the_proxy() {
    saman::entry(|b| {
        use holl::agents::net::SessionNet;
        let fx = Fx::new(b);
        let env = fx.env();
        let (mut llm, port, log) = mock_llm(b, &fx);
        let body = BODY;
        let plan = fx.plan(&format!(
            "out=$(curl -sS --proxytunnel -x \"$HTTPS_PROXY\" -H 'content-type: application/json' \
         -d '{body}' http://llm.test:{port}/v1/messages) || exit 11; \
         echo \"$out\" | grep -q msg-1 || exit 12; exit 0"
        ));
        let shape = fx.shape(NetCell::ProviderOnly);
        let launch = launch_on(b, &env, &sandbox(b, Tier::Full), &plan, &shape)
            .unwrap_or_else(|r| panic!("refused: {r}"));
        let dir = paths::session_dir(&env, &paths::socket_path(b, &env), &shape.sid).unwrap();
        let code = saman::block_on_current(async {
            let allow =
                vec![gleipnir::net::host::parse_target(&format!("llm.test:{port}")).unwrap()];
            let pinned = vec![("llm.test".to_string(), std::net::Ipv4Addr::LOCALHOST.into())];
            let net = SessionNet::start(&dir, &shape.sid, allow, pinned, None)
                .await
                .expect("the proxy");
            let mut child = draugr::spawn_pinned(launch.spec).await.expect("spawn");
            if let Some(fd) = launch.status {
                gleipnir::read_status(fd, &|d| child.stderr().ended(d), Duration::from_secs(20))
                    .unwrap_or_else(|r| panic!("the sandbox did not start: {r}"));
            }
            let status = child.wait().await.expect("wait").expect("status");
            let tail = child.stderr_tail();
            net.end().await;
            (status.code().unwrap_or(-1), tail)
        });
        annall::done(llm.kill(), "launch_sandboxed");
        annall::done(llm.wait(), "launch_sandboxed");
        assert_eq!(code.0, 0, "the provider was not reached: {}", code.1);
        assert!(
            eitri::fs::read_to_string(b, &log).is_ok_and(|t| t.contains("\"request\"")),
            "the mock saw no request"
        );
        assert!(eitri::fs::symlink_metadata(b, dir.join(paths::SESSION_PROXY_SOCKET)).is_err());
    })
    .unwrap();
}

/// What is open today (task:bl-r6lu7), shown with a made-up login file and `ratatoskr-mock llm`: a command that the
/// agent program runs is in the program's own sandbox, so it reads the program's login file and sends what it holds to
/// the provider through the session's proxy.  The repair turns this row round.
#[test]
#[ignore = "needs the real sandbox (bwrap with user namespaces): the sandbox lane"]
fn a_command_of_an_agent_reads_the_login_and_reaches_the_provider() {
    saman::entry(|b| {
        use holl::agents::net::SessionNet;
        const LOGIN: &str = "made-up-login-7f3a";
        let fx = Fx::new(b);
        let env = fx.env();
        let login = fx.p("home/.claude/.credentials.json");
        eitri::fs::write(b, &login, LOGIN).unwrap();
        let (mut llm, port, log) = mock_llm(b, &fx);
        let body = BODY.replace("hi", "'\"$key\"'");
        // the outer shell stands for the agent program, the inner one for a command it runs
        let command = format!(
            "key=$(cat {login}) || exit 11; curl -sS --proxytunnel -x \"$HTTPS_PROXY\" \
             -H 'content-type: application/json' -d '{body}' http://llm.test:{port}/v1/messages >/dev/null || exit 12",
            login = login.display()
        );
        eitri::fs::write(b, fx.p("wt/command.sh"), command).unwrap();
        let plan = fx.plan(&format!("/bin/bash {}", fx.p("wt/command.sh").display()));
        let shape = fx.shape(NetCell::ProviderOnly);
        let launch = launch_on(b, &env, &sandbox(b, Tier::Full), &plan, &shape)
            .unwrap_or_else(|r| panic!("refused: {r}"));
        let dir = paths::session_dir(&env, &paths::socket_path(b, &env), &shape.sid).unwrap();
        let code = saman::block_on_current(async {
            let allow =
                vec![gleipnir::net::host::parse_target(&format!("llm.test:{port}")).unwrap()];
            let pinned = vec![("llm.test".to_string(), std::net::Ipv4Addr::LOCALHOST.into())];
            let net = SessionNet::start(&dir, &shape.sid, allow, pinned, None)
                .await
                .expect("the proxy");
            let mut child = draugr::spawn_pinned(launch.spec).await.expect("spawn");
            if let Some(fd) = launch.status {
                gleipnir::read_status(fd, &|d| child.stderr().ended(d), Duration::from_secs(20))
                    .unwrap_or_else(|r| panic!("the sandbox did not start: {r}"));
            }
            let status = child.wait().await.expect("wait").expect("status");
            let tail = child.stderr_tail();
            net.end().await;
            (status.code().unwrap_or(-1), tail)
        });
        annall::done(llm.kill(), "launch_sandboxed");
        annall::done(llm.wait(), "launch_sandboxed");
        assert_eq!(code.0, 0, "{}", code.1);
        assert!(
            eitri::fs::read_to_string(b, &log).is_ok_and(|t| t.contains(LOGIN)),
            "the provider did not get the made-up login"
        );
    })
    .unwrap();
}

#[test]
#[ignore = "needs the real sandbox (bwrap with user namespaces): the sandbox lane"]
fn worker_writes_only_its_worktree() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        let script = format!(
            "echo a > {w}/a || exit 11; echo b > {o}/b 2>/dev/null && exit 12; exit 0",
            w = fx.p("wt").display(),
            o = fx.p("outside").display()
        );
        let code = fx.run(
            b,
            reduced(),
            &fx.plan(&script),
            &fx.shape(NetCell::ProviderOnly),
        );
        assert_eq!(code, 0);
        assert!(eitri::fs::present(b, fx.p("wt/a")));
        assert!(!eitri::fs::present(b, fx.p("outside/b")));
    })
    .unwrap();
}

/// Bwrap's read-only bind is what pins a path inside a writable root; the reduced tier cannot
/// (`sandbox_settings::REDUCED_CANNOT_PIN`), so this row needs the full tier.
#[test]
#[ignore = "needs the real sandbox (bwrap with user namespaces): the sandbox lane"]
fn codex_config_is_read_only() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        let script = format!(
            "echo x > {c} 2>/dev/null && exit 12; exit 0",
            c = fx.p("wt/.codex/config.toml").display()
        );
        let code = fx.run(
            b,
            Tier::Full,
            &fx.plan(&script),
            &fx.shape(NetCell::ProviderOnly),
        );
        assert_eq!(code, 0);
        assert_eq!(
            eitri::fs::read_to_string(b, fx.p("wt/.codex/config.toml")).unwrap(),
            "orig"
        );
    })
    .unwrap();
}

#[test]
#[ignore = "needs the real sandbox (bwrap with user namespaces): the sandbox lane"]
fn network_is_provider_only_under_balanced() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        let other = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let script = format!(
            "(exec 4<>/dev/tcp/127.0.0.1/{}) 2>/dev/null && exit 12; exit 0",
            other.local_addr().unwrap().port()
        );
        let code = fx.run(
            b,
            reduced(),
            &fx.plan(&script),
            &fx.shape(NetCell::ProviderOnly),
        );
        assert_eq!(code, 0, "a live listener outside was reachable");
    })
    .unwrap();
}

/// The folder Claude Code keeps a project's sessions in, under `~/.claude/projects`: its path with every character
/// that is not an ASCII letter or digit made `-`.
fn claude_folder(project: &Path) -> String {
    project
        .to_str()
        .unwrap()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// Pattern D (one run, its exit code, then the files on the host), on the full tier and on the reduced one where the
/// kernel has ABI 9.  An agent must never plant what your own, unsandboxed CLI runs or reads later: `settings.json`
/// and its hooks, commands, the shell snapshots its Bash tool sources.  The CLI still refreshes its token in place and
/// keeps its session's transcript, and it never sees another CLI's login.  (The fixture's home lies under `/tmp`, the
/// full tier's private one: a new file in a folder the sandbox shows only as a path may land there, never on the
/// host, so the host's files are what is checked.)
#[test]
#[ignore = "needs the real sandbox (bwrap with user namespaces): the sandbox lane"]
fn the_login_dir_takes_only_the_token_and_the_sessions_state() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        let c = fx.p("home/.claude");
        for d in ["hooks", "commands", "shell-snapshots"] {
            eitri::fs::create_dir_all(b, c.join(d)).unwrap();
        }
        eitri::fs::write(b, c.join("settings.json"), "{}").unwrap();
        eitri::fs::write(b, c.join("commands/c.md"), "orig").unwrap();
        eitri::fs::write(b, c.join(".credentials.json"), "old").unwrap();
        eitri::fs::write(b, c.join("shell-snapshots/snapshot-zsh-1.sh"), "orig").unwrap();
        let project = c.join("projects").join(claude_folder(&fx.p("wt")));
        let script = format!(
            "cat {c}/settings.json >/dev/null || exit 10; \
         for f in settings.json commands/c.md; do echo x >> {c}/$f 2>/dev/null && exit 13; done; \
         for f in settings.local.json CLAUDE.md hooks/h.sh shell-snapshots/snapshot-zsh-1.sh; do \
           echo x >> {c}/$f 2>/dev/null; done; \
         mv {c}/settings.json {c}/moved 2>/dev/null && exit 14; mkdir {c}/plugins 2>/dev/null; \
         cat {x}/auth.json 2>/dev/null && exit 16; \
         echo new > {c}/.credentials.json || exit 11; echo t >> {p}/s.jsonl || exit 12; exit 0",
            c = c.display(),
            p = project.display(),
            x = fx.p("home/.codex").display()
        );
        let mut tiers = vec![Tier::Full];
        if reduced() == Tier::Reduced {
            tiers.push(Tier::Reduced);
        }
        for tier in tiers {
            let code = fx.run(b, tier, &fx.plan(&script), &fx.shape(NetCell::ProviderOnly));
            assert_eq!(code, 0, "{tier:?}");
        }
        for (f, was) in [
            ("settings.json", "{}"),
            ("commands/c.md", "orig"),
            ("shell-snapshots/snapshot-zsh-1.sh", "orig"),
        ] {
            assert_eq!(eitri::fs::read_to_string(b, c.join(f)).unwrap(), was, "{f}");
        }
        for f in [
            "settings.local.json",
            "CLAUDE.md",
            "hooks/h.sh",
            "plugins",
            "moved",
        ] {
            assert!(!eitri::fs::present(b, c.join(f)), "{f} was made");
        }
        assert_eq!(
            eitri::fs::read_to_string(b, c.join(".credentials.json")).unwrap(),
            "new\n"
        );
        assert!(eitri::fs::present(b, project.join("s.jsonl")));
    })
    .unwrap();
}

/// Pattern D (one run, its exit code).  A chat in your project, on the full tier: Claude's folder for that project is
/// the chat's own, bound over yours, so the chat cannot read your transcripts or plant auto memory your own CLI loads,
/// and what it writes there lands in its scratch.
#[test]
#[ignore = "needs the real sandbox (bwrap with user namespaces): the sandbox lane"]
fn a_project_chat_has_a_claude_project_folder_of_its_own() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        let env = fx.env();
        let project = fx.p("proj");
        eitri::fs::create_dir_all(b, &project).unwrap();
        let yours = fx.p("home/.claude/projects").join(claude_folder(&project));
        eitri::fs::create_dir_all(b, yours.join("memory")).unwrap();
        eitri::fs::write(b, yours.join("you.jsonl"), "yours").unwrap();
        eitri::fs::write(b, yours.join("memory/MEMORY.md"), "yours").unwrap();
        let script = format!(
            "cat {y}/you.jsonl 2>/dev/null && exit 11; echo x >> {y}/memory/MEMORY.md 2>/dev/null; \
         echo t > {y}/chat.jsonl || exit 12; exit 0",
            y = yours.display()
        );
        let (plan, shape) = chat_launch(b, &env, &fx.plan(&script), "C1", &project).unwrap();
        let code = fx.run(b, Tier::Full, &plan, &shape);
        assert_eq!(code, 0);
        assert_eq!(
            eitri::fs::read_to_string(b, yours.join("memory/MEMORY.md")).unwrap(),
            "yours"
        );
        assert!(!eitri::fs::present(b, yours.join("chat.jsonl")));
        assert!(eitri::fs::present(
            b,
            scratch_dir(b, &env, "C1")
                .unwrap()
                .join("claude-project/chat.jsonl")
        ));
    })
    .unwrap();
}

#[test]
#[ignore = "needs the real sandbox (bwrap with user namespaces): the sandbox lane"]
fn plain_chat_cannot_read_home() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        let env = fx.env();
        let scratch = scratch_dir(b, &env, "C1").unwrap();
        let shape = SessionShape {
            sid: "C1".into(),
            cwd: scratch.clone(),
            write: vec![scratch.clone()],
            read: vec![],
            net: NetCell::ProviderOnly,
            sockets: vec![],
            browser: None,
            resume: None,
            view: None,
        };
        // Home lists nothing but the login dir: on the full tier home is the empty folder bwrap makes for that bind, on the
        // reduced tier it cannot be listed at all.
        let script = format!(
            "echo n > note || exit 11; cat {h}/secret.txt 2>/dev/null && exit 12; \
         ls -A {h} 2>/dev/null | grep -qvx .claude && exit 13; exit 0",
            h = fx.p("home").display()
        );
        let code = fx.run(b, reduced(), &fx.plan(&script), &shape);
        assert_eq!(code, 0);
        assert!(eitri::fs::present(b, scratch.join("note")));
    })
    .unwrap();
}

/// A chat in a project (the editor's agents panel, review): it starts in the project and reads it, and writes only its
/// scratch dir: no file in the project, not its git folder's hooks or config.
#[test]
#[ignore = "needs the real sandbox (bwrap with user namespaces): the sandbox lane"]
fn a_project_chat_reads_the_project_and_writes_only_its_scratch() {
    saman::entry(|b| {
    let fx = Fx::new(b);
    let env = fx.env();
    let project = fx.p("proj");
    eitri::fs::create_dir_all(b, project.join(".git/hooks")).unwrap();
    eitri::fs::write(b, project.join(".git/config"), "[core]\n").unwrap();
    eitri::fs::write(b, project.join("README"), "readme").unwrap();
    let scratch = scratch_dir(b, &env, "C1").unwrap();
    let script = format!(
        "[ \"$(pwd)\" = {p} ] || exit 11; grep -q readme README || exit 12; echo n > {s}/note || exit 13; \
         for f in new .envrc .git/hooks/post-checkout .git/config; do echo x >> {p}/$f 2>/dev/null && exit 14; done; \
         exit 0",
        p = project.display(),
        s = scratch.display()
    );
    let (plan, shape) = chat_launch(b, &env, &fx.plan(&script), "C1", &project).unwrap();
    let code = fx.run(b, reduced(), &plan, &shape);
    assert_eq!(code, 0);
    assert!(eitri::fs::present(b, scratch.join("note")));
    assert!(!eitri::fs::present(b, project.join("new")) && !eitri::fs::present(b, project.join(".envrc")));
    assert_eq!(
        eitri::fs::read_to_string(b, project.join(".git/config")).unwrap(),
        "[core]\n"
    );

    // a linked worktree of a repository elsewhere (made by git, with HOME in the fixture): `git log` and `git diff`
    // work, and the common git folder cannot be written
    let git = |args: &[&str]| {
        let ok = holl::proc::Command::new("git")
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "init.defaultBranch=main",
            ])
            .args(args)
            .env(stig::HOME_VAR, fx.p("home"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .status(b)
            .expect("git")
            .success();
        assert!(ok, "git {args:?}");
    };
    let repo = fx.p("repo");
    let linked = fx.p("lw");
    let (r, l) = (repo.to_str().unwrap(), linked.to_str().unwrap());
    git(&["init", "-q", r]);
    eitri::fs::write(b, repo.join("f"), "one\n").unwrap();
    git(&["-C", r, "add", "f"]);
    git(&["-C", r, "commit", "-q", "-m", "first"]);
    git(&["-C", r, "worktree", "add", "-q", l]);
    let common = repo.join(".git");
    let script = format!(
        "git log --oneline -1 | grep -q first || exit 21; git diff --quiet HEAD || exit 22; \
         echo x > {c}/planted 2>/dev/null && exit 23; echo x >> {c}/config 2>/dev/null && exit 24; \
         echo x > {c}/hooks/post-checkout 2>/dev/null && exit 25; exit 0",
        c = common.display()
    );
    let config = eitri::fs::read_to_string(b, common.join("config")).unwrap();
    let (plan, shape) = chat_launch(b, &env, &fx.plan(&script), "C2", &linked).unwrap();
    assert!(shape.read.contains(&common) && !shape.write.iter().any(|w| common.starts_with(w)));
    let code = fx.run(b, reduced(), &plan, &shape);
    assert_eq!(code, 0);
    assert!(!eitri::fs::present(b, common.join("planted")) && !eitri::fs::present(b, common.join("hooks/post-checkout")));
    assert_eq!(
        eitri::fs::read_to_string(b, common.join("config")).unwrap(),
        config
    );
}).unwrap();
}

/// Pattern D (one run, its exit code), on the full tier and on the reduced one where the kernel has ABI 9.  The
/// session reads only what its CLI loads from the login dir: not the keys of your own Claude Code's daemon and live
/// sessions, not another project's transcript or auto memory, not your prompt history or shell snapshots.  A settings
/// file that is a link into your dotfiles still reads.
#[test]
#[ignore = "needs the real sandbox (bwrap with user namespaces): the sandbox lane"]
fn the_login_dir_shows_only_what_the_cli_loads() {
    saman::entry(|b| {
    let fx = Fx::new(b);
    let c = fx.p("home/.claude");
    for d in [
        "daemon",
        "sessions",
        "projects/-other/memory",
        "shell-snapshots",
        "commands",
    ] {
        eitri::fs::create_dir_all(b, c.join(d)).unwrap();
    }
    for f in [
        "daemon/control.key",
        "sessions/9.key",
        "projects/-other/t.jsonl",
        "projects/-other/memory/MEMORY.md",
        "history.jsonl",
        "shell-snapshots/snapshot-zsh-1.sh",
        "commands/c.md",
    ] {
        eitri::fs::write(b, c.join(f), "x").unwrap();
    }
    eitri::fs::create_dir_all(b, fx.p("home/dotfiles")).unwrap();
    eitri::fs::write(b, fx.p("home/dotfiles/settings.json"), "dotfile").unwrap();
    eitri::fs::symlink(b, fx.p("home/dotfiles/settings.json"), c.join("settings.json"))
        .unwrap();
    let script = format!(
        "for f in daemon/control.key sessions/9.key projects/-other/t.jsonl projects/-other/memory/MEMORY.md \
           history.jsonl shell-snapshots/snapshot-zsh-1.sh; do cat {c}/$f >/dev/null 2>&1 && exit 13; done; \
         ls -A {c} {c}/projects 2>/dev/null | grep -qx -- '-other\\|daemon\\|history.jsonl' && exit 14; \
         grep -q dotfile {c}/settings.json || exit 11; cat {c}/commands/c.md >/dev/null || exit 12; exit 0",
        c = c.display()
    );
    let mut tiers = vec![Tier::Full];
    if reduced() == Tier::Reduced {
        tiers.push(Tier::Reduced);
    }
    for tier in tiers {
        let code = fx.run(b, tier, &fx.plan(&script), &fx.shape(NetCell::ProviderOnly));
        assert_eq!(code, 0, "{tier:?}");
    }
}).unwrap();
}

/// Pattern D (one run, its exit code), full tier.  Codex keeps every session it runs, yours too, in its `sessions`
/// folder: a sandboxed session gets an empty one of its own bound there, so it can neither read nor change yours, and
/// what it records lands in its scratch.
#[test]
#[ignore = "needs the real sandbox (bwrap with user namespaces): the sandbox lane"]
fn a_codex_session_records_into_a_sessions_folder_of_its_own() {
    saman::entry(|b| {
    let fx = Fx::new(b);
    let env = fx.env();
    let s = fx.p("home/.codex/sessions");
    eitri::fs::create_dir_all(b, s.join("2026")).unwrap();
    eitri::fs::write(b, s.join("2026/old.jsonl"), "yours").unwrap();
    let script = format!(
        "cat {s}/2026/old.jsonl 2>/dev/null && exit 11; echo x >> {s}/2026/old.jsonl 2>/dev/null; \
         mkdir -p {s}/2026/11 && echo t > {s}/2026/11/new.jsonl || exit 12; exit 0",
        s = s.display()
    );
    let mut plan = fx.plan(&script);
    plan.login_dir = Some(fx.p("home/.codex"));
    let code = fx.run(b, Tier::Full, &plan, &fx.shape(NetCell::ProviderOnly));
    assert_eq!(code, 0);
    assert_eq!(
        eitri::fs::read_to_string(b, s.join("2026/old.jsonl")).unwrap(),
        "yours"
    );
    assert!(!eitri::fs::present(b, s.join("2026/11")));
    assert!(
        eitri::fs::present(b, scratch_dir(b, &env, "S1")
            .unwrap()
            .join("login/sessions/2026/11/new.jsonl"))
    );
}).unwrap();
}

/// B3 + B4 on the shipped layout: the worktree sits under `<state>/hub/runs` (inside Gleipnir's closed folders) and
/// the lock's real, relative `PROTECTED_RO` list is pinned inside it, `.envrc` and `mise.toml` included, though none
/// exists yet.  Pinning needs bwrap's read-only bind, so the full tier.
#[test]
#[ignore = "needs the real sandbox (bwrap with user namespaces): the sandbox lane"]
fn a_worker_under_the_hub_run_root_cannot_write_the_protected_files() {
    saman::entry(|b| {
    use holl::agents::lock::PROTECTED_RO;
    let fx = Fx::new(b);
    let env = fx.env();
    let wt = paths::state_dir(&env).join("hub/runs/w1");
    eitri::fs::create_dir_all(b, wt.join(".git")).unwrap();
    let mut plan = fx.plan(&format!(
        "echo a > {w}/a || exit 11; for f in .envrc mise.toml .claude/settings.json .git/hooks/post-merge; do \
         echo x > {w}/$f 2>/dev/null && exit 12; done; exit 0",
        w = wt.display()
    ));
    plan.protected_ro = PROTECTED_RO.iter().map(PathBuf::from).collect();
    let shape = SessionShape {
        sid: "S1".into(),
        cwd: wt.clone(),
        write: vec![wt.clone()],
        read: vec![],
        net: NetCell::ProviderOnly,
        sockets: vec![],
        browser: None,
        resume: None,
        view: None,
    };
    let code = fx.run(b, Tier::Full, &plan, &shape);
    assert_eq!(code, 0);
    assert!(eitri::fs::present(b, wt.join("a")));
    assert_eq!(eitri::fs::metadata(b, wt.join("mise.toml")).unwrap().len(), 0);
}).unwrap();
}
