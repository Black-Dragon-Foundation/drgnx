//! `ratatoskr mcp-bridge` (docs/develop/hub.md, "The MCP bridge"): an agent's stdio MCP server, copied to the hub by
//! [`mimir::bridge::run`], which redials after a hub restart, replays the handshake and never resends a call.
//!
//! - **Inside** (`--socket PATH`): a session's `mcp.sock`, minted by `mcp/session` for one agent; whoever connects is
//!   that agent. No challenge: the first byte is MCP. It reads no environment variable (agents run it with an empty
//!   one), so `DRGNX_AGENT` and the like name nobody.
//! - **Outside** (`--outside --kind KIND [--cwd DIR]`): the hub's main socket, found from the environment the agent
//!   gave it (`runstav::paths::socket_path`, the Lisp client's rule). On each connect the socket's directory must be
//!   trusted (`paths::trusted_dir`: a refusal ends the bridge with status 1 and the Lisp client's text; a missing
//!   directory is no hub yet), the hub's challenge is read, `hello {proto: 1, nonce, client: "mcp-bridge", cwd}` goes
//!   **without a proof** (the bridge never reads the cap, so the connection stays `service`), then `mcp/attach
//!   {kind}`. The hub answers the identity, `ext:KIND:PID-HASH` of the bridge's parent (the agent), and the
//!   connection carries MCP from its next byte. `cwd` is `--cwd` or the bridge's own folder (left out when it is not
//!   an absolute local path).
//!
//! The questions about the project's code go through the `code` tool of the same bridge: there is no second server.
//!
//! Exit status: 0 when the agent closes stdin, 1 when the hub refuses the bridge or none answers for 10 minutes, 2 for
//! a command line that does not parse.

use crate::agents_kit::log::{self, Call};
use crate::cli::{BridgeArgs, BridgeTarget};
use mimir::BoxFuture;
use mimir::bridge::{BridgeEnd, BridgeOpts, Connector, Dial, Greeting};
use mimir::server::ServerInfo;
use runstav::paths::{self, Env};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};

/// How long an outside bridge's prelude (the challenge, `hello`, `mcp/attach`) may take on one connect.
pub const PRELUDE: Duration = Duration::from_secs(5);

/// A session's `mcp.sock`.
pub struct Inside {
    pub socket: PathBuf,
}

impl Connector for Inside {
    type R = OwnedReadHalf;
    type W = OwnedWriteHalf;

    fn connect(&self) -> BoxFuture<'static, Result<(OwnedReadHalf, OwnedWriteHalf), Dial>> {
        let socket = self.socket.clone();
        Box::pin(async move { Ok(UnixStream::connect(&socket).await?.into_split()) })
    }
}

/// The hub's main socket, as an outside agent's bridge.
pub struct Outside {
    pub socket: PathBuf,
    pub kind: String,
    pub cwd: Option<String>,
    /// How many tools the hub serves this bridge (`--tier`; left out: the hub's default, `process`).
    pub tier: Option<runstav::methods::mcp::ToolTier>,
    /// Where each answered tool call goes, to be written for `agents hook stats` (`None`: not counted).
    pub calls: Option<Sender<Option<Call>>>,
}

type Prelude = Result<(BufReader<OwnedReadHalf>, OwnedWriteHalf), Dial>;

impl Connector for Outside {
    type R = OwnedReadHalf;
    type W = OwnedWriteHalf;

    fn connect(&self) -> BoxFuture<'static, Result<(OwnedReadHalf, OwnedWriteHalf), Dial>> {
        dial(self.socket.clone())
    }

    fn prelude(
        &self,
        r: BufReader<OwnedReadHalf>,
        w: OwnedWriteHalf,
    ) -> BoxFuture<'static, Prelude> {
        let (kind, cwd, tier) = (self.kind.clone(), self.cwd.clone(), self.tier);
        Box::pin(async move {
            match eykt::clock::timeout(PRELUDE, attach(r, w, (kind, tier), cwd)).await {
                Ok(done) => done,
                Err(_) => Err(Dial::Again(
                    "the hub did not answer the bridge's hello in time".into(),
                )),
            }
        })
    }

    /// `mcp/attach` serves the connection `mimir::serve_dynamic` with `ServerInfo::default()` (ratatoskr
    /// `sessions.rs`, the outside bridge's accept): what `initialize` is answered with, so the bridge answers it at once.
    fn greeting(&self) -> Option<Greeting> {
        Some(Greeting {
            info: ServerInfo::default(),
            live: true,
        })
    }

    fn counted(&self, tool: &str, op: Option<&str>, failed: bool) {
        if let Some(calls) = &self.calls {
            let call = Call {
                ts_ms: crate::agents_cli::now_ms(),
                tool: tool.to_owned(),
                op: op.map(str::to_owned),
                failed,
            };
            saman::delivered(calls.send(Some(call)), "a call's line of the bridge's log");
        }
    }
}

/// A connection to the hub's main socket SOCKET, once its directory and the socket are trusted.
fn dial(socket: PathBuf) -> BoxFuture<'static, Result<(OwnedReadHalf, OwnedWriteHalf), Dial>> {
    Box::pin(async move {
        let at = socket.clone();
        saman::blocking::FS
            .run("kvedja-trusted", move |b| trusted(b, &at))
            .await
            .map_err(|e| Dial::Fatal(e.to_string()))??;
        Ok(UnixStream::connect(&socket).await?.into_split())
    })
}

/// SOCKET's directory trusted and the socket this user's, before anything connects (`client::trusted`, as every
/// client path): not there is no hub yet (dial again); anything else is a refusal that ends the bridge.
fn trusted(b: &saman::Blocking, socket: &Path) -> Result<(), Dial> {
    let refuse = |e: std::io::Error| {
        if e.kind() == std::io::ErrorKind::NotFound {
            Dial::Again(e.to_string())
        } else {
            Dial::Fatal(e.to_string())
        }
    };
    let dir = crate::client::trusted(b, socket).map_err(refuse)?;
    paths::owned_in_trusted(b, &dir, Path::new(socket.file_name().unwrap_or_default()))
        .map_err(refuse)
}

/// The challenge read, `hello` without a proof, `mcp/attach {kind}`: what the reader holds after the answer is MCP.
async fn attach(
    mut r: BufReader<OwnedReadHalf>,
    mut w: OwnedWriteHalf,
    (kind, tier): (String, Option<runstav::methods::mcp::ToolTier>),
    cwd: Option<String>,
) -> Prelude {
    // the challenge is the first line; its nonce goes into no proof
    while line(&mut r).await?["event"] != "challenge" {}
    let mut hello = json!({"proto": 1, "nonce": runstav::proof::nonce()?, "client": "mcp-bridge"});
    if let Some(cwd) = cwd {
        hello["cwd"] = json!(cwd);
    }
    call(&mut r, &mut w, 1, "hello", hello).await?;
    let mut params = json!({"kind": kind});
    if let Some(tier) = tier {
        params["tier"] = json!(tier);
    }
    call(&mut r, &mut w, 2, "mcp/attach", params).await?;
    Ok((r, w))
}

async fn line(r: &mut BufReader<OwnedReadHalf>) -> Result<Value, Dial> {
    let mut text = String::new();
    // one more byte than the hub's limit: a line of the limit and its newline is read whole
    let read = (&mut *r)
        .take(runstav::line::MAX_HUB_LINE as u64 + 1)
        .read_line(&mut text)
        .await?;
    if read == 0 {
        return Err(Dial::Again("the hub closed the connection".into()));
    }
    if !text.ends_with('\n') && text.len() > runstav::line::MAX_HUB_LINE {
        return Err(Dial::Again(format!(
            "the hub sent a line over {} bytes",
            runstav::line::MAX_HUB_LINE
        )));
    }
    serde_json::from_str(&text)
        .map_err(|e| Dial::Again(format!("the hub sent a line that is not JSON: {e}")))
}

/// METHOD with PARAMS as ID; the hub's refusal ends the bridge (it would refuse the next dial too).
async fn call(
    r: &mut BufReader<OwnedReadHalf>,
    w: &mut OwnedWriteHalf,
    id: u64,
    method: &str,
    params: Value,
) -> Result<Value, Dial> {
    let mut text = json!({"id": id, "method": method, "params": params}).to_string();
    text.push('\n');
    w.write_all(text.as_bytes()).await?;
    loop {
        let v = line(r).await?;
        if v["id"] != id {
            continue;
        }
        if let Some(e) = v.get("error") {
            return Err(Dial::Fatal(format!(
                "the drgnx hub refused {method}: {}: {}",
                e["code"].as_str().unwrap_or("error"),
                e["message"].as_str().unwrap_or("")
            )));
        }
        return Ok(v["result"].clone());
    }
}

/// Is PATH a socket? Else why not.
fn is_socket(b: &saman::Blocking, path: &Path) -> Result<(), String> {
    use std::os::unix::fs::FileTypeExt;
    match eitri::fs::metadata(b, path) {
        Ok(m) if m.file_type().is_socket() => Ok(()),
        Ok(_) => Err(format!("{} is not a socket", path.display())),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// `ratatoskr mcp-bridge`: the exit status.
pub fn main(b: &saman::Blocking, args: BridgeArgs) -> u8 {
    let defaults = BridgeOpts::default();
    let opts = BridgeOpts {
        backoff: args
            .backoff_ms
            .map_or(defaults.backoff, Duration::from_millis),
        give_up: args
            .give_up_ms
            .map_or(defaults.give_up, Duration::from_millis),
        ..defaults
    };
    // warnings (the hub went away, came back) on stderr, which MCP stdio leaves to the server's log
    annall::init_cli_warnings();
    let runtime = match saman::Executor::new(1) {
        Ok(r) => r,
        Err(e) => {
            annall::err_line(&format!("drgnx mcp-bridge: no async runtime: {e}"));
            return 1;
        }
    };
    let (stdin, stdout) = (tokio::io::stdin(), tokio::io::stdout());
    let end = match args.target {
        BridgeTarget::Socket(socket) => {
            if let Err(why) = is_socket(b, &socket) {
                annall::err_line(&format!("drgnx mcp-bridge: {why}"));
                return 1;
            }
            runtime.drive(mimir::bridge::run(Inside { socket }, stdin, stdout, opts))
        }
        BridgeTarget::Outside { kind, cwd, tier } => {
            let socket = paths::socket_path(b, &Env::process());
            let cwd = cwd
                .or_else(|| std::env::current_dir().ok())
                .filter(|c| crate::cli::abs_path(c))
                .and_then(|c| c.to_str().map(str::to_owned));
            // `hub_status` and `hub_stacks` are the bridge's own, from the hub's control socket: they answer while the
            // hub is stalled or restarting
            let local: std::sync::Arc<dyn mimir::bridge::Local> =
                std::sync::Arc::new(crate::control::mcp::HubTools::new(&socket));
            // the calls are counted on a thread of their own, which `agents hook stats` reads
            let counter =
                Counter::start(log::calls_path(&runstav::paths::state_dir(&Env::process())));
            let conn = Outside {
                socket,
                kind,
                cwd,
                tier,
                calls: counter.as_ref().map(|c| c.calls.clone()),
            };
            let end = runtime.drive(mimir::bridge::run_with(
                conn,
                stdin,
                stdout,
                opts,
                Some(local),
            ));
            if let Some(counter) = counter {
                counter.end(b);
            }
            end
        }
    };
    // stdin's read runs on a blocking thread that cannot be cancelled: never wait for it
    runtime.shutdown_background();
    if let BridgeEnd::GaveUp(why) | BridgeEnd::Fatal(why) = &end {
        annall::err_line(&format!("drgnx mcp-bridge: {why}"));
    }
    end.code()
}

/// The thread that writes the bridge's log: a call is counted without a write on the bridge's runtime.
struct Counter {
    /// A call to write; `None` ends the thread.
    calls: Sender<Option<Call>>,
    thread: std::thread::JoinHandle<()>,
}

impl Counter {
    /// `None`: no thread could be started (the calls are then not counted, and the bridge says so).
    fn start(path: PathBuf) -> Option<Counter> {
        let (calls, rx) = std::sync::mpsc::channel::<Option<Call>>();
        let thread = saman::spawn_thread("kvedja:calls", move |b| {
            while let Ok(Some(call)) = saman::recv(b, &rx) {
                annall::done(log::append_call(b, &path, &call), "the bridge's log line");
            }
        });
        match thread {
            Ok(thread) => Some(Counter { calls, thread }),
            Err(e) => {
                annall::err_line(&format!("drgnx mcp-bridge: the calls are not counted: {e}"));
                None
            }
        }
    }

    /// Every call sent before this is written when it returns.
    fn end(self, b: &saman::Blocking) {
        saman::delivered(self.calls.send(None), "the end of the bridge's log");
        if saman::join(b, self.thread).is_err() {
            annall::err_line("drgnx mcp-bridge: the thread that counts the calls panicked");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, Write};
    use std::os::unix::fs::PermissionsExt;

    /// A stub hub on DIR/hub-x.sock for one connection: its challenge, then each line it reads is kept and answered
    /// (`hello` with the service class, `mcp/attach` with ANSWER), then `mcp` after the attach answer.
    fn stub(
        b2: &saman::Blocking,
        dir: &Path,
        answer: Value,
    ) -> (PathBuf, std::thread::JoinHandle<Vec<Value>>) {
        let socket = dir.join("hub-x.sock");
        let listener = eitri::socket::listen_unix(b2, &socket).unwrap();
        let hub = saman::spawn_thread("ratatoskr:bridge", move |_b| {
            let (s, _) = listener.accept().unwrap();
            let mut w = s.try_clone().unwrap();
            writeln!(
                w,
                "{}",
                json!({"event": "challenge", "data": {"nonce": "c".repeat(32)}})
            )
            .unwrap();
            let mut seen = Vec::new();
            for line in std::io::BufReader::new(s).lines().map_while(Result::ok) {
                let v: Value = serde_json::from_str(&line).unwrap();
                let reply = match v["method"].as_str() {
                    Some("hello") => json!({"id": v["id"], "result": {"class": "service"}}),
                    Some("mcp/attach") => {
                        let mut a = answer.clone();
                        a["id"] = v["id"].clone();
                        a
                    }
                    _ => json!({"jsonrpc": "2.0", "id": v["id"], "result": "mcp"}),
                };
                writeln!(w, "{reply}").unwrap();
                seen.push(v);
            }
            seen
        })
        .unwrap();
        (socket, hub)
    }

    fn private_dir(b: &saman::Blocking) -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        eitri::fs::set_permissions(b, root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        root
    }

    fn outside(socket: PathBuf) -> Outside {
        Outside {
            socket,
            kind: "codex".into(),
            cwd: Some("/w/proj".into()),
            tier: None,
            calls: None,
        }
    }

    /// The bridge tells the hub the tier it was given, and only that one (`process` is the hub's default: left out).
    #[test]
    fn the_bridge_serves_the_tier_it_was_given() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                use runstav::methods::mcp::ToolTier;
                for (tier, params) in [
                    (
                        Some(ToolTier::Core),
                        json!({"kind": "codex", "tier": "core"}),
                    ),
                    (
                        Some(ToolTier::Full),
                        json!({"kind": "codex", "tier": "full"}),
                    ),
                    (None, json!({"kind": "codex"})),
                ] {
                    let root = private_dir(b);
                    let (socket, hub) = stub(
                        b,
                        root.path(),
                        json!({"result": {"identity": "ext:codex:7-abcdef"}}),
                    );
                    let conn = Outside {
                        tier,
                        ..outside(socket)
                    };
                    let (r, w) = dial(&conn).await.expect("attached");
                    drop((r, w));
                    let seen = saman::join(b, hub).unwrap();
                    assert_eq!(seen[1]["method"], "mcp/attach");
                    assert_eq!(seen[1]["params"], params);
                }
            })
        })
        .unwrap();
    }

    /// An outside bridge knows what the hub answers `initialize` with (`mcp/attach` serves it `serve_dynamic`, the
    /// hub's `ServerInfo::default()`), so it answers its agent's `initialize` itself.
    #[test]
    fn an_outside_bridge_greets_as_the_hub_serves_it() {
        let conn = outside(PathBuf::from("/x/hub.sock"));
        assert_eq!(
            conn.greeting(),
            Some(mimir::bridge::Greeting {
                info: mimir::server::ServerInfo::default(),
                live: true,
            })
        );
    }

    async fn dial(c: &Outside) -> Prelude {
        let (r, w) = c.connect().await?;
        c.prelude(BufReader::new(r), w).await
    }

    #[test]
    fn outside_says_hello_without_a_proof_then_attaches() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let root = private_dir(b);
                let (socket, hub) = stub(
                    b,
                    root.path(),
                    json!({"result": {"identity": "ext:codex:7-abcdef"}}),
                );
                let (mut r, mut w) = dial(&outside(socket)).await.expect("attached");
                // the connection is MCP's now
                w.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":5,\"method\":\"ping\"}\n")
                    .await
                    .unwrap();
                let mut text = String::new();
                r.read_line(&mut text).await.unwrap();
                assert_eq!(
                    serde_json::from_str::<Value>(&text).unwrap()["result"],
                    "mcp"
                );
                drop((r, w));
                let seen = saman::join(b, hub).unwrap();
                assert_eq!(seen[0]["method"], "hello");
                let hello = &seen[0]["params"];
                assert_eq!(hello["proto"], 1);
                assert_eq!(hello["client"], "mcp-bridge");
                assert_eq!(hello["cwd"], "/w/proj");
                assert!(
                    hello["nonce"].as_str().is_some_and(|n| n.len() == 32),
                    "{hello}"
                );
                assert!(
                    hello.get("proof").is_none(),
                    "no proof: the bridge never reads the cap"
                );
                assert_eq!(seen[1]["method"], "mcp/attach");
                assert_eq!(seen[1]["params"], json!({"kind": "codex"}));
                assert_eq!(seen[2]["method"], "ping");
            })
        })
        .unwrap();
    }

    #[test]
    fn a_refused_attach_ends_it_and_no_hub_dials_again() {
        saman::entry(|b| {
        saman::block_on_current(async move {
            let root = private_dir(b);
            let (socket, _hub) = stub(b,
                root.path(),
                json!({"error": {"code": "not-allowed", "message": "an outside agent needs a parent process"}}),
            );
            let e = dial(&outside(socket)).await.expect_err("refused");
            assert_eq!(
            e,
            Dial::Fatal(
                "the drgnx hub refused mcp/attach: not-allowed: an outside agent needs a parent process".into()
            )
        );
            // no directory yet, or no socket in it: no hub, try again later
            let gone = root.path().join("gone").join("hub-x.sock");
            assert!(matches!(dial(&outside(gone)).await, Err(Dial::Again(_))));
            let none = root.path().join("hub-y.sock");
            assert!(matches!(dial(&outside(none)).await, Err(Dial::Again(_))));
        })
    }).unwrap();
    }

    #[test]
    fn an_untrusted_directory_ends_it_before_connecting() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let root = private_dir(b);
                let dir = root.path().join("run");
                eitri::fs::create_dir_async(&dir).await.unwrap();
                let socket = dir.join("hub-x.sock");
                let listener = eitri::socket::listen_unix_async(&socket).await.unwrap();
                listener.set_nonblocking(true).unwrap();
                eitri::fs::set_permissions_async(&dir, std::fs::Permissions::from_mode(0o755))
                    .await
                    .unwrap();
                let e = dial(&outside(socket)).await.expect_err("refused");
                let Dial::Fatal(why) = e else {
                    panic!("{e:?}");
                };
                assert!(why.contains("is open to other users (mode 755"), "{why}");
                assert!(listener.accept().is_err(), "nothing connected");
            })
        })
        .unwrap();
    }

    #[test]
    fn the_socket_must_be_a_socket() {
        saman::entry(|b| {
            let root = private_dir(b);
            let file = root.path().join("mcp.sock");
            eitri::fs::write(b, &file, "").unwrap();
            assert!(
                is_socket(b, &file)
                    .unwrap_err()
                    .ends_with("is not a socket")
            );
            assert!(is_socket(b, &root.path().join("none")).is_err());
            let socket = root.path().join("real.sock");
            let _l = eitri::socket::listen_unix(b, &socket).unwrap();
            assert_eq!(is_socket(b, &socket), Ok(()));
        })
        .unwrap();
    }
}
