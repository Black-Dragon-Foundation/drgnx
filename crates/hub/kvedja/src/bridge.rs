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
//! - **Search** ([`Search`], `ratatoskr search mcp [ROOT]`): the same relay to the hub's main socket as a *user*
//!   connection (the cap's proof both ways), then `mcp/search-attach {root}`. The hub runs the search tools pinned to
//!   ROOT; this process decodes none of its answers, so a hub of another build changes nothing for it.
//!
//! Exit status: 0 when the agent closes stdin, 1 when the hub refuses the bridge or none answers for 10 minutes, 2 for
//! a command line that does not parse.

use crate::cli::{BridgeArgs, BridgeTarget};
use mimir::BoxFuture;
use mimir::bridge::{BridgeEnd, BridgeOpts, Connector, Dial};
use runstav::paths::{self, Env};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};

/// How long an outside bridge's prelude (the challenge, `hello`, `mcp/attach`) may take on one connect.
pub const PRELUDE: Duration = Duration::from_secs(5);

/// The longest hub line the prelude reads.
const MAX_PRELUDE_LINE: u64 = 1 << 20;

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

/// The user's `ratatoskr search mcp ROOT`, as a bridge to the hub's main socket: a user connection (the cap's proof both
/// ways), then `mcp/search-attach {root}`. The hub runs the search tools, so this process decodes no answer of the hub's
/// and an update of the hub changes nothing for it: it redials, replays the handshake and goes on.
pub struct Search {
    pub socket: PathBuf,
    /// The project root the tools are pinned to (absolute).
    pub root: String,
}

impl Connector for Search {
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
        let (socket, root) = (self.socket.clone(), self.root.clone());
        Box::pin(async move {
            let cap = saman::blocking::FS
                .run("kvedja-cap", move |b| read_cap(b, &socket))
                .await
                .map_err(|e| Dial::Fatal(e.to_string()))??;
            match eykt::clock::timeout(PRELUDE, search_attach(r, w, &cap, root)).await {
                Ok(done) => done,
                Err(_) => Err(Dial::Again(
                    "the hub did not answer the bridge's hello in time".into(),
                )),
            }
        })
    }
}

/// The cap beside SOCKET, read through its trusted directory: not there is no hub yet (dial again).
fn read_cap(b: &saman::Blocking, socket: &Path) -> Result<runstav::proof::Cap, Dial> {
    let file = paths::cap_path(socket);
    let refuse = |e: std::io::Error| {
        if e.kind() == std::io::ErrorKind::NotFound {
            Dial::Again(e.to_string())
        } else {
            Dial::Fatal(format!("cap {}: {e}", file.display()))
        }
    };
    let dir = crate::client::trusted(b, socket).map_err(refuse)?;
    paths::open_in_trusted(b, &dir, Path::new(file.file_name().unwrap_or_default()))
        .and_then(|f| runstav::proof::Cap::read_from(f, &file))
        .map_err(refuse)
}

/// The challenge read, `hello` with the cap's proof (the hub's proof checked back, and the class `user`), then
/// `mcp/search-attach {root}`: what the reader holds after the answer is MCP.
async fn search_attach(
    mut r: BufReader<OwnedReadHalf>,
    mut w: OwnedWriteHalf,
    cap: &runstav::proof::Cap,
    root: String,
) -> Prelude {
    use runstav::proof;
    let hub_nonce = loop {
        let v = line(&mut r).await?;
        if v["event"] == "challenge" {
            break v["data"]["nonce"]
                .as_str()
                .ok_or_else(|| Dial::Again("the challenge has no nonce".into()))?
                .to_owned();
        }
    };
    let mine = proof::nonce()?;
    let hello = json!({
        "proto": 1,
        "nonce": mine,
        "client": "search-mcp",
        "proof": proof::client_proof(cap, &hub_nonce, &mine),
    });
    let reply = call(&mut r, &mut w, 1, "hello", hello).await?;
    let theirs = reply["proof"].as_str().unwrap_or_default();
    if !proof::verify(&proof::hub_proof(cap, &mine, &hub_nonce), theirs) {
        return Err(Dial::Fatal(
            "the hub did not prove it holds the cap: not sending it anything".into(),
        ));
    }
    if reply["class"] != "user" {
        return Err(Dial::Fatal(format!(
            "the hub made this connection {}, not user",
            reply["class"]
        )));
    }
    call(
        &mut r,
        &mut w,
        2,
        "mcp/search-attach",
        json!({"root": root}),
    )
    .await?;
    Ok((r, w))
}

/// `ratatoskr search mcp`: the exit status. The hub is up (the caller ensured it); it may go away and come back.
pub fn search_main(b: &saman::Blocking, root: PathBuf) -> u8 {
    let Some(root) = root.to_str().map(str::to_owned) else {
        annall::err_line("ratatoskr search mcp: the root is not text");
        return 1;
    };
    annall::init_cli_warnings();
    let runtime = match saman::Executor::new(1) {
        Ok(r) => r,
        Err(e) => {
            annall::err_line(&format!("ratatoskr search mcp: no async runtime: {e}"));
            return 1;
        }
    };
    let conn = Search {
        socket: paths::socket_path(b, &Env::process()),
        root,
    };
    let end = runtime.drive(mimir::bridge::run(
        conn,
        tokio::io::stdin(),
        tokio::io::stdout(),
        BridgeOpts::default(),
    ));
    // stdin's read runs on a blocking thread that cannot be cancelled: never wait for it
    runtime.shutdown_background();
    if let BridgeEnd::GaveUp(why) | BridgeEnd::Fatal(why) = &end {
        annall::err_line(&format!("ratatoskr search mcp: {why}"));
    }
    end.code()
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
    if (&mut *r)
        .take(MAX_PRELUDE_LINE)
        .read_line(&mut text)
        .await?
        == 0
    {
        return Err(Dial::Again("the hub closed the connection".into()));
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
            annall::err_line(&format!("ratatoskr mcp-bridge: no async runtime: {e}"));
            return 1;
        }
    };
    let (stdin, stdout) = (tokio::io::stdin(), tokio::io::stdout());
    let end = match args.target {
        BridgeTarget::Socket(socket) => {
            if let Err(why) = is_socket(b, &socket) {
                annall::err_line(&format!("ratatoskr mcp-bridge: {why}"));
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
            let local: std::sync::Arc<dyn mimir::bridge::Local> = std::sync::Arc::new(
                crate::control::mcp::HubTools::new(crate::control::client::ctl_of(&socket)),
            );
            let conn = Outside {
                socket,
                kind,
                cwd,
                tier,
            };
            runtime.drive(mimir::bridge::run_with(
                conn,
                stdin,
                stdout,
                opts,
                Some(local),
            ))
        }
    };
    // stdin's read runs on a blocking thread that cannot be cancelled: never wait for it
    runtime.shutdown_background();
    if let BridgeEnd::GaveUp(why) | BridgeEnd::Fatal(why) = &end {
        annall::err_line(&format!("ratatoskr mcp-bridge: {why}"));
    }
    end.code()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, Write};
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;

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

    /// A stub hub on DIR/hub-x.sock (its cap beside it) for one connection: the challenge, then `hello` answered as a
    /// user connection with the hub's proof (a wrong one when RIGHT is false), `mcp/search-attach` with the root, and
    /// `mcp` after it. The lines it read, at the end.
    fn search_stub(
        b: &saman::Blocking,
        dir: &Path,
        right: bool,
    ) -> (PathBuf, std::thread::JoinHandle<Vec<Value>>) {
        let socket = dir.join("hub-x.sock");
        let cap = "ab".repeat(32);
        eitri::fs::write(b, dir.join("hub-x.cap"), &cap).unwrap();
        let listener = eitri::socket::listen_unix(b, &socket).unwrap();
        let hub = saman::spawn_thread("ratatoskr:bridge", move |_b| {
            let (s, _) = listener.accept().unwrap();
            let mut w = s.try_clone().unwrap();
            let hub_nonce = "c".repeat(32);
            writeln!(
                w,
                "{}",
                json!({"event": "challenge", "data": {"nonce": hub_nonce}})
            )
            .unwrap();
            let mut seen = Vec::new();
            for line in std::io::BufReader::new(s).lines().map_while(Result::ok) {
                let v: Value = serde_json::from_str(&line).unwrap();
                let reply = match v["method"].as_str() {
                    Some("hello") => {
                        let theirs = v["params"]["nonce"].as_str().unwrap();
                        let proof = if right {
                            runstav::proof::hmac_hex(
                                cap.as_bytes(),
                                &format!("drgnx-hub hub {theirs} {hub_nonce}"),
                            )
                        } else {
                            "0".repeat(64)
                        };
                        json!({"id": v["id"], "result": {"class": "user", "proof": proof}})
                    }
                    Some("mcp/search-attach") => {
                        json!({"id": v["id"], "result": {"root": v["params"]["root"]}})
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

    async fn dial_search(c: &Search) -> Prelude {
        let (r, w) = c.connect().await?;
        c.prelude(BufReader::new(r), w).await
    }

    /// `search mcp` is a user connection (the cap's proof, checked both ways), then pins the hub's tools to its root: it
    /// asks the hub for no `search/*` method itself, so it decodes no answer of the hub's.
    #[test]
    fn a_search_bridge_proves_itself_then_pins_the_root() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let root = private_dir(b);
                let (socket, hub) = search_stub(b, root.path(), true);
                let conn = Search {
                    socket,
                    root: "/w/proj".into(),
                };
                let (mut r, mut w) = dial_search(&conn).await.expect("attached");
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
                let methods: Vec<&str> = seen.iter().filter_map(|v| v["method"].as_str()).collect();
                assert_eq!(methods, ["hello", "mcp/search-attach", "ping"]);
                let hello = &seen[0]["params"];
                assert!(
                    hello["proof"].as_str().is_some_and(|p| p.len() == 64),
                    "the proof of the cap: {hello}"
                );
                assert_eq!(seen[1]["params"], json!({"root": "/w/proj"}));
            })
        })
        .unwrap();
    }

    /// A hub that does not prove it holds the cap is sent nothing: the bridge ends, it does not dial again.
    #[test]
    fn a_search_bridge_sends_a_hub_without_the_cap_nothing() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let root = private_dir(b);
                let (socket, hub) = search_stub(b, root.path(), false);
                let conn = Search {
                    socket,
                    root: "/w/proj".into(),
                };
                let e = dial_search(&conn).await.expect_err("refused");
                assert!(
                    matches!(&e, Dial::Fatal(why) if why.contains("did not prove it holds the cap")),
                    "{e:?}"
                );
                let seen = saman::join(b, hub).unwrap();
                let methods: Vec<&str> = seen.iter().filter_map(|v| v["method"].as_str()).collect();
                assert_eq!(methods, ["hello"], "no mcp/search-attach after a bad proof");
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
