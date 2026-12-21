//! The forwarding engine and its listeners (Task 20), end to end: a client over TCP or a session socket, the gateway
//! on its listener, and `ratatoskr-mock llm` as the provider (an outside service, so a mock: it is the one domr
//! builds, `runtime/conformance/src/bin/ratatoskr-mock.rs`). The ledger and the registry are in memory.
//!
//! The mock is found at `RATATOSKR_MOCK`, else in the test build's profile folder (`target/debug/ratatoskr-mock`,
//! `skuld::profile_dir`): build it
//! first (`cargo build -p domr --bin ratatoskr-mock`; a workspace `cargo test` builds it anyway).

use std::collections::BTreeMap;
use std::io::BufRead;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use bifrost::admit::{Registry, token_hash};
use bifrost::budget::Price;
use bifrost::engine::{
    BoxFuture, End, Exchange, Gateway, GatewayEvent, Ledger, Sent, SpendRow, Tap,
};
use bifrost::keys::Keys;
use bifrost::listen;
use bifrost::upstream::{Upstream, UpstreamOpts};
use bifrost::{
    Auth, Caps, Class, Kind, ListenerId, Provider, Registration, Restrictions, Step, Wires,
};
use bytes::Bytes;
use http::header::{AUTHORIZATION, CONTENT_TYPE, HOST, RETRY_AFTER};
use http::{HeaderMap, Request};
use http_body_util::{BodyExt, Full};
use hyper::client::conn::http1 as client;
use hyper_util::client::proxy::matcher::Matcher;
use hyper_util::rt::TokioIo;
use secrecy::SecretString;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UnixListener, UnixStream};
use tokio::sync::mpsc;

const AGENT: &str = "agent-token-0123456789abcdef0123456789abcdef0123456789abcdef0123";
const OTHER: &str = "other-token-0123456789abcdef0123456789abcdef0123456789abcdef0123";
const SESSION: &str = "session-token-0123456789abcdef0123456789abcdef0123456789abcdef01";
const EDITOR: &str = "editor-token-0123456789abcdef0123456789abcdef0123456789abcdef012";

// ------------------------------------------------------------------------------------------ the provider

fn mock_bin(b: &saman::Blocking) -> PathBuf {
    let bin = skuld::workspace_bin("ratatoskr-mock", None, Some("RATATOSKR_MOCK"));
    assert!(
        eitri::fs::present(b, &bin),
        "{} is missing: build it first (cargo build -p domr --bin ratatoskr-mock) or name it in RATATOSKR_MOCK",
        bin.display()
    );
    bin
}

/// `ratatoskr-mock llm` with `script`, on 127.0.0.1; asked to end when dropped (its keeper thread ends the child and its
/// group; the child also ends with its parent process, which is this test's).
struct Mock {
    keeper: Option<saman::owner::ThreadEnd>,
    port: u16,
    log: PathBuf,
    /// The mock's stdout lines after the port line (`--print-closed`: `MOCK-LLM-CLOSED` per hang-up).
    said: mpsc::UnboundedReceiver<String>,
    _dir: tempfile::TempDir,
}

impl Mock {
    fn start(b2: &saman::Blocking, script: Value) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let script_path = dir.path().join("script.json");
        eitri::replace_file(b2, &script_path, script.to_string().as_bytes()).unwrap();
        let log = dir.path().join("log.jsonl");
        let pid = std::process::id().to_string();
        let (script_arg, log_arg) = (script_path.clone(), log.clone());
        let (ready, started) = std::sync::mpsc::channel();
        let (stop, stopped) = std::sync::mpsc::channel::<()>();
        // the ask: the sender goes, and the child's thread sees its end
        let stop = std::sync::Mutex::new(Some(stop));
        // the child lives on a thread of its own: `TestChild` runs a reactor, which a test's runtime cannot host
        let keeper = saman::owner::ThreadEnd::start(
            "mock-child",
            move || drop(saman::lock(&stop).take()),
            move |b| {
                let mut child = raun::proc::TestChild::start(
                    &mock_bin(b),
                    &[
                        "llm".as_ref(),
                        "--script".as_ref(),
                        script_arg.as_os_str(),
                        "--log".as_ref(),
                        log_arg.as_os_str(),
                        "--parent".as_ref(),
                        pid.as_ref(),
                        "--print-closed".as_ref(),
                    ],
                    &[],
                )
                .unwrap();
                let line = child.read_line().unwrap();
                let out = child.take_stdout().unwrap();
                saman::delivered(ready.send((line, out)), "mock start");
                // until the `Mock` drops its end: then the child and its group end
                let gone = saman::recv(b, &stopped).is_err();
                tracing::debug!(gone, "mock stopped");
                drop(child);
            },
        )
        .unwrap();
        let (line, out) = saman::recv(b2, &started).unwrap();
        let port = line
            .trim()
            .strip_prefix("MOCK-LLM-PORT ")
            .and_then(|p| p.parse().ok())
            .unwrap_or_else(|| panic!("ratatoskr-mock said {line:?}"));
        // the rest of its stdout, line by line, until it ends with the process
        let (tx, said) = mpsc::unbounded_channel();
        saman::spawn_thread("mock-stdout", move |_b| {
            for line in out.lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        })
        .unwrap();
        Self {
            keeper: Some(keeper),
            port,
            log,
            said,
            _dir: dir,
        }
    }

    /// Returns when the mock says a client hung up before it was answered to the end. The deadline only bounds a
    /// failure: a stream that ran to its end (nobody hung up in time) never says it.
    async fn hang_up(&mut self) {
        let line = stund::real::timeout(Duration::from_secs(30), self.said.recv())
            .await
            .expect("the mock saw a hang-up within 30 s")
            .expect("the mock is running");
        assert_eq!(line, "MOCK-LLM-CLOSED");
    }

    /// The mock's URL with path `prefix` (each provider of a test gets its own).
    fn url(&self, prefix: &str) -> String {
        format!("http://127.0.0.1:{}{prefix}", self.port)
    }

    fn log(&self, b: &saman::Blocking) -> Vec<Value> {
        eitri::read_string(b, &self.log, 64 << 20)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect()
    }

    /// The requests it was sent, in order: `{method, path, headers, body}`.
    fn requests(&self, b: &saman::Blocking) -> Vec<Value> {
        self.log(b)
            .into_iter()
            .filter_map(|v| v.get("request").cloned())
            .collect()
    }

    fn paths(&self, b: &saman::Blocking) -> Vec<String> {
        self.requests(b)
            .iter()
            .map(|r| r["path"].as_str().unwrap().to_owned())
            .collect()
    }
}

impl Mock {
    /// The mock ended now: its keeper ends the child's group and is waited for, so the port is closed when this returns.
    fn end(mut self) {
        if let Some(mut keeper) = self.keeper.take() {
            let end = keeper.end(Duration::from_secs(10));
            assert!(end.is_clean(), "the mock's keeper ended {end:?}");
        }
    }
}

impl Drop for Mock {
    /// The keeper's thread is asked to end and not waited for: the child ends with it, or with this test's process.
    fn drop(&mut self) {
        if let Some(keeper) = self.keeper.take() {
            keeper.detach();
        }
    }
}

/// The ports `dead_url` named: held (bound, never listening) for the life of the test's process, so no other socket
/// can be given one (a port freed by dropping a listener was taken by another test's socket under load: ipf11-a).
static HELD: std::sync::Mutex<Vec<eitri::socket::RefusedPort>> = std::sync::Mutex::new(Vec::new());

/// A url whose port nothing listens on, and nothing else can take.
fn dead_url() -> String {
    let port = eitri::socket::refused_port().unwrap();
    let url = format!("http://127.0.0.1:{}", port.port());
    saman::lock(&HELD).push(port);
    url
}

/// The cause of the flake of `a_dead_or_failing_provider_moves_on_too` (ipf11-a, under load): a port the helper freed
/// can be taken at once by another program (another test's mock, any process that binds port 0), and the "dead"
/// provider then answers. A dead url must stay dead whoever takes what port next, so its port is held (bound, never
/// listening: `eitri::socket::refused_port`); this test is that order, forced: another program tries to bind the very port
/// the url names, and a connect to the url must fail whether it got it or not.
#[test]
fn a_dead_url_stays_dead_when_another_program_takes_its_port() {
    saman::entry(|b| {
        let url = dead_url();
        let port: u16 = url.rsplit(':').next().unwrap().parse().unwrap();
        // the other program: with the port held, its bind fails; with a freed port it would get it and listen
        let taken = std::net::TcpListener::bind(("127.0.0.1", port));
        let reached = eitri::socket::connect_tcp(b, ("127.0.0.1", port)).is_ok();
        assert!(
            !reached,
            "{url} reached {:?}",
            taken.map(|l| l.local_addr())
        );
    })
    .unwrap();
}

// ------------------------------------------------------------------------------------------ the gateway

struct Mem(BTreeMap<String, Registration>);

impl Registry for Mem {
    fn find(&self, hash: &str) -> Option<Registration> {
        self.0.get(hash).cloned()
    }
}

/// The spend table: `before` USD spent by every job before the test, plus the rows recorded.
#[derive(Default)]
struct Book {
    before: f64,
    rows: Mutex<Vec<SpendRow>>,
    /// While set, a row's recording waits for `gate` (the commit that has not landed yet).
    hold: std::sync::atomic::AtomicBool,
    gate: tokio::sync::Notify,
}

impl Book {
    fn rows(&self) -> Vec<SpendRow> {
        saman::lock(&self.rows).clone()
    }
}

impl Ledger for Book {
    fn spent(&self, job: &str) -> BoxFuture<'_, Result<f64, String>> {
        let total = self.before
            + self
                .rows()
                .iter()
                .filter(|r| r.job.as_deref() == Some(job))
                .map(|r| r.cost)
                .sum::<f64>();
        Box::pin(async move { Ok(total) })
    }

    fn record(&self, row: SpendRow) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            if self.hold.load(Ordering::SeqCst) {
                self.gate.notified().await;
            }
            saman::lock(&self.rows).push(row);
        })
    }
}

fn provider(id: &str, kind: Kind, base: &str, auth: Auth) -> Provider {
    Provider {
        id: id.to_owned(),
        kind,
        base: base.parse().unwrap(),
        auth,
        wires: Wires {
            messages: true,
            responses: false,
        },
        caps: Caps::default(),
        price: None,
    }
}

/// An agent of job `j1`, task `t1`, named `a1`, on the loopback listener; each step's model is `P-model`.
fn agent(chain: &[&str], budget: Option<f64>) -> Registration {
    Registration {
        class: Class::Agent,
        job: Some("j1".into()),
        task: Some("t1".into()),
        agent: Some("a1".into()),
        chain: chain
            .iter()
            .map(|p| Step {
                provider: (*p).to_owned(),
                model: Some(format!("{p}-model")),
            })
            .collect(),
        budget,
        openrouter: None,
        listener: ListenerId::Loopback,
    }
}

struct Gw {
    gw: Arc<Gateway>,
    keys: Arc<RwLock<Keys>>,
    port: u16,
    book: Arc<Book>,
    events: mpsc::UnboundedReceiver<GatewayEvent>,
    listener: saman::Task<()>,
}

impl Gw {
    async fn start(
        providers: Vec<Provider>,
        registrations: Vec<(&str, Registration)>,
        keys: &[(&str, &str)],
        before: f64,
    ) -> Self {
        let registry = Arc::new(Mem(registrations
            .into_iter()
            .map(|(token, r)| (token_hash(token.as_bytes()), r))
            .collect()));
        let providers = Arc::new(RwLock::new(
            providers.into_iter().map(|p| (p.id.clone(), p)).collect(),
        ));
        let mut held = Keys::new();
        for (id, key) in keys {
            held.set(*id, SecretString::from(key.to_string()));
        }
        let book = Arc::new(Book {
            before,
            ..Book::default()
        });
        let (tx, events) = mpsc::unbounded_channel();
        // an empty matcher: the environment's proxy settings must not matter here
        let upstream =
            Upstream::with_proxy(UpstreamOpts::default(), Matcher::builder().build()).unwrap();
        let keys = Arc::new(RwLock::new(held));
        let gw = Gateway::new(
            registry,
            providers,
            keys.clone(),
            book.clone(),
            tx,
            upstream,
            Arc::default(),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let listener = saman::spawn("test-server", listen::serve_tcp(gw.clone(), listener, port));
        Self {
            gw,
            keys,
            port,
            book,
            events,
            listener,
        }
    }

    /// The events that came after the last `pending`, once the gateway has nothing more to do: the listener is
    /// stopped, so every sender of the event channel (the gateway, its connections, the tasks recording spend rows)
    /// is gone exactly when all work for the requests so far ended, and the channel then reports the end. The
    /// connections of the test's clients must be closed by then (a kept one holds the channel open). The deadline
    /// only bounds a failure.
    async fn settled(self) -> Vec<GatewayEvent> {
        let Self {
            gw,
            mut events,
            listener,
            ..
        } = self;
        drop(listener);
        drop(gw);
        stund::real::timeout(Duration::from_secs(30), async {
            let mut rest = Vec::new();
            while let Some(e) = events.recv().await {
                rest.push(e);
            }
            rest
        })
        .await
        .expect("the gateway settled within 30 s (a connection is still open)")
    }

    /// The first event `what` takes (the ones before it are dropped); the deadline only bounds a failure.
    async fn until(&mut self, what: impl Fn(&GatewayEvent) -> bool) -> GatewayEvent {
        let events = &mut self.events;
        stund::real::timeout(Duration::from_secs(30), async {
            loop {
                let e = events.recv().await.expect("the event channel is open");
                if what(&e) {
                    return e;
                }
            }
        })
        .await
        .expect("the event within 30 s")
    }

    /// The events sent so far.
    fn pending(&mut self) -> Vec<GatewayEvent> {
        std::iter::from_fn(|| self.events.try_recv().ok()).collect()
    }

    async fn row(&mut self) -> SpendRow {
        match self.until(|e| matches!(e, GatewayEvent::Request(_))).await {
            GatewayEvent::Request(row) => row,
            _ => unreachable!(),
        }
    }

    fn request(&self, token: &str, path: &str, body: &str) -> Request<Full<Bytes>> {
        Request::post(path)
            .header(HOST, format!("127.0.0.1:{}", self.port))
            .header(AUTHORIZATION, format!("Bearer {token}"))
            .header(CONTENT_TYPE, "application/json")
            .body(Full::new(Bytes::from(body.to_owned())))
            .unwrap()
    }

    /// One request on a new connection, read to its end.
    async fn call(&self, token: &str, path: &str, body: &str) -> Reply {
        let (mut sender, _conn) =
            open(TcpStream::connect(("127.0.0.1", self.port)).await.unwrap()).await;
        read(
            sender
                .send_request(self.request(token, path, body))
                .await
                .unwrap(),
        )
        .await
    }
}

struct Reply {
    status: u16,
    headers: HeaderMap,
    body: String,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or_else(|_| panic!("not JSON: {}", self.body))
    }
}

async fn open<S>(io: S) -> (client::SendRequest<Full<Bytes>>, saman::Task<()>)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let (sender, conn) = client::handshake(TokioIo::new(io)).await.unwrap();
    let task = saman::spawn("test-server", async move {
        drop(conn.await);
    });
    (sender, task)
}

async fn read(response: http::Response<hyper::body::Incoming>) -> Reply {
    let (head, body) = response.into_parts();
    let bytes = body.collect().await.unwrap().to_bytes();
    Reply {
        status: head.status.as_u16(),
        headers: head.headers,
        body: String::from_utf8_lossy(&bytes).into_owned(),
    }
}

fn text(b: &Bytes) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn fallbacks(events: &[GatewayEvent]) -> Vec<(String, String, String)> {
    events
        .iter()
        .filter_map(|e| match e {
            GatewayEvent::Fallback { from, to, why, .. } => {
                Some((from.clone(), to.clone(), why.clone()))
            }
            _ => None,
        })
        .collect()
}

const MESSAGE_START: &str = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":10,\"output_tokens\":1}}}\n\n";
const MESSAGE_DELTA: &str =
    "event: message_delta\ndata: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":5}}\n\n";
const MESSAGE_STOP: &str = "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";

// ------------------------------------------------------------------------------------------ the agent's chain

#[test]
fn a_stream_passes_through_and_the_first_chunk_goes_first() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async {
        let mock = Mock::start(b, json!([
            {"path": "/a/v1/messages", "chunks": [[0, MESSAGE_START], [1500, MESSAGE_DELTA]]}
        ]));
        let mut gw = Gw::start(
            vec![provider(
                "a",
                Kind::Anthropic,
                &mock.url("/a"),
                Auth::XApiKey,
            )],
            vec![(AGENT, agent(&["a"], None))],
            &[("a", "sk-a")],
            0.0,
        )
        .await;
        let (mut sender, _conn) =
            open(TcpStream::connect(("127.0.0.1", gw.port)).await.unwrap()).await;
        let response = sender
            .send_request(gw.request(AGENT, "/v1/messages", "{\"stream\":true}"))
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(response.headers()[CONTENT_TYPE], "text/event-stream");
        let mut body = response.into_body();
        // streamed, not buffered: the first frame holds the first chunk alone (the mock sends the second 1.5 s later), so
        // this does not depend on how fast the machine is
        let first = body.frame().await.unwrap().unwrap().into_data().unwrap();
        assert!(
            text(&first).starts_with("event: message_start"),
            "{first:?}"
        );
        assert!(!text(&first).contains("message_delta"));
        let rest = body.collect().await.unwrap().to_bytes();
        assert_eq!(
            text(&first) + &text(&rest),
            format!("{MESSAGE_START}{MESSAGE_DELTA}")
        );
        let row = gw.row().await;
        assert_eq!((row.input, row.output, row.status), (10, 5, 200));
    });
    })
    .unwrap();
}

#[test]
fn a_rate_limit_moves_to_the_next_provider() {
    saman::entry(|b| {
    saman::Executor::new(2)
        .unwrap()
        .block_on(async {
    let mock = Mock::start(b, json!([
        {"path": "/a/", "status": 429, "body": "{\"error\":\"slow down\"}", "headers": {"Retry-After": "3"}},
        {"path": "/b/", "body": "{\"id\":\"from-b\"}"}
    ]));
    let mut gw = Gw::start(
        vec![
            provider("a", Kind::Anthropic, &mock.url("/a"), Auth::XApiKey),
            provider("b", Kind::Anthropic, &mock.url("/b"), Auth::XApiKey),
        ],
        vec![(AGENT, agent(&["a", "b"], None))],
        &[("a", "sk-a"), ("b", "sk-b")],
        0.0,
    )
    .await;
    let reply = gw.call(AGENT, "/v1/messages", "{\"model\":\"x\"}").await;
    assert_eq!(reply.status, 200);
    assert_eq!(reply.body, "{\"id\":\"from-b\"}");
    assert!(reply.headers.get(RETRY_AFTER).is_none());
    assert_eq!(
        fallbacks(&gw.pending()),
        vec![("a".to_string(), "b".to_string(), "HTTP 429".to_string())]
    );
    assert_eq!(mock.paths(b), vec!["/a/v1/messages", "/b/v1/messages"]);
    // each step's own model
    let bodies: Vec<Value> = mock
        .requests(b)
        .iter()
        .map(|r| serde_json::from_str(r["body"].as_str().unwrap()).unwrap())
        .collect();
    assert_eq!(bodies[0]["model"], "a-model");
    assert_eq!(bodies[1]["model"], "b-model");
        });
}).unwrap();
}

#[test]
fn the_last_provider_429_is_passed_through_with_retry_after() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async {
        let refusal =
            "{\"type\":\"error\",\"error\":{\"type\":\"rate_limit_error\",\"message\":\"later\"}}";
        let mock = Mock::start(b, json!([
            {"path": "/a/", "status": 500, "body": "{}"},
            {"path": "/b/", "status": 429, "body": refusal, "headers": {"Retry-After": "7"}}
        ]));
        let mut gw = Gw::start(
            vec![
                provider("a", Kind::Anthropic, &mock.url("/a"), Auth::XApiKey),
                provider("b", Kind::Anthropic, &mock.url("/b"), Auth::XApiKey),
            ],
            vec![(AGENT, agent(&["a", "b"], None))],
            &[("a", "sk-a"), ("b", "sk-b")],
            0.0,
        )
        .await;
        let reply = gw.call(AGENT, "/v1/messages", "{}").await;
        assert_eq!(reply.status, 429);
        assert_eq!(reply.headers[RETRY_AFTER], "7");
        assert_eq!(reply.headers[CONTENT_TYPE], "application/json");
        assert_eq!(reply.body, refusal);
        // the passed-through refusal is a completed request: one row, with its status. The row may already be sent when
        // the reply is read, so the events are taken in order up to it (the fallback comes first).
        let mut before = Vec::new();
        let row = loop {
            match gw.until(|_| true).await {
                GatewayEvent::Request(row) => break row,
                e => before.push(e),
            }
        };
        assert_eq!(
            fallbacks(&before),
            vec![("a".to_string(), "b".to_string(), "HTTP 500".to_string())]
        );
        assert_eq!((row.provider.as_str(), row.status), ("b", 429));
    });
    })
    .unwrap();
}

#[test]
fn a_dead_or_failing_provider_moves_on_too() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async {
            let mock = Mock::start(
                b,
                json!([
                    {"path": "/f/", "status": 503, "body": "{}"},
                    {"path": "/g/", "body": "{\"ok\":true}"}
                ]),
            );
            let mut gw = Gw::start(
                vec![
                    provider("dead", Kind::Anthropic, &dead_url(), Auth::None),
                    provider("failing", Kind::Anthropic, &mock.url("/f"), Auth::None),
                    provider("good", Kind::Anthropic, &mock.url("/g"), Auth::None),
                ],
                vec![(AGENT, agent(&["dead", "failing", "good"], None))],
                &[],
                0.0,
            )
            .await;
            let reply = gw.call(AGENT, "/v1/messages", "{}").await;
            assert_eq!(reply.status, 200);
            assert_eq!(reply.body, "{\"ok\":true}");
            let moves = fallbacks(&gw.pending());
            assert_eq!(moves.len(), 2, "{moves:?}");
            assert_eq!(
                (moves[0].0.as_str(), moves[0].1.as_str()),
                ("dead", "failing")
            );
            assert!(moves[0].2.starts_with("no answer ("), "{moves:?}");
            assert_eq!(
                moves[1],
                (
                    "failing".to_string(),
                    "good".to_string(),
                    "HTTP 503".to_string()
                )
            );
        });
    })
    .unwrap();
}

#[test]
fn when_every_provider_fails_the_agent_hears_why() {
    saman::Executor::new(2)
        .unwrap()
        .block_on(async {
    let mut nomsg = provider("nomsg", Kind::Openai, &dead_url(), Auth::None);
    nomsg.wires.messages = false;
    let mut gw = Gw::start(
        vec![
            nomsg,
            provider("nokey", Kind::Anthropic, &dead_url(), Auth::XApiKey),
            provider("dead", Kind::Anthropic, &dead_url(), Auth::None),
        ],
        vec![(AGENT, agent(&["ghost", "nomsg", "nokey", "dead"], None))],
        &[],
        0.0,
    )
    .await;
    let reply = gw.call(AGENT, "/v1/messages", "{}").await;
    assert_eq!(reply.status, 502);
    let error = reply.json();
    assert_eq!(error["type"], "error");
    assert_eq!(error["error"]["type"], "api_error");
    let message = error["error"]["message"].as_str().unwrap();
    assert!(
        message.starts_with(
            "no provider answered: ghost: not configured; nomsg: the gateway cannot carry it; nokey: no key; dead: no answer ("
        ),
        "{message}"
    );
    let events = gw.pending();
    assert_eq!(
        fallbacks(&events)
            .iter()
            .map(|(from, to, _)| (from.as_str(), to.as_str()))
            .collect::<Vec<_>>(),
        vec![("ghost", "nomsg"), ("nomsg", "nokey"), ("nokey", "dead")]
    );
    let book = gw.book.clone();
    let late = gw.settled().await;
    assert!(book.rows().is_empty(), "no provider answered: no spend row");
    assert!(!late.iter().any(|e| matches!(e, GatewayEvent::Request(_))));
        });
}

#[test]
fn no_fallback_once_the_answer_started() {
    saman::entry(|b| {
        saman::Executor::new(2)
        .unwrap()
        .block_on(async {
    let overloaded =
        "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\"}}\n\n";
    let mock = Mock::start(b, json!([
        {"path": "/a/", "chunks": [[0, MESSAGE_START], [100, overloaded]], "no_end": true},
        {"path": "/b/", "body": "{\"from\":\"b\"}"}
    ]));
    let mut gw = Gw::start(
        vec![
            provider("a", Kind::Anthropic, &mock.url("/a"), Auth::None),
            provider("b", Kind::Anthropic, &mock.url("/b"), Auth::None),
        ],
        vec![(AGENT, agent(&["a", "b"], None))],
        &[],
        0.0,
    )
    .await;
    let (mut sender, _conn) = open(TcpStream::connect(("127.0.0.1", gw.port)).await.unwrap()).await;
    let response = sender
        .send_request(gw.request(AGENT, "/v1/messages", "{}"))
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    // the answer is a's, however it ends
    let mut seen = Vec::new();
    let mut body = response.into_body();
    while let Some(Ok(frame)) = body.frame().await {
        if let Ok(data) = frame.into_data() {
            seen.extend_from_slice(&data);
        }
    }
    let seen = String::from_utf8_lossy(&seen);
    assert!(seen.starts_with(MESSAGE_START), "{seen}");
    assert!(!seen.contains("from"), "{seen}");
    let row = gw.row().await;
    assert_eq!(row.provider, "a");
    assert!(fallbacks(&gw.pending()).is_empty());
    assert_eq!(mock.paths(b), vec!["/a/v1/messages"], "b was never asked");
        });
    })
    .unwrap();
}

#[test]
fn spend_is_recorded_once_per_request() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async {
        let mock = Mock::start(b, json!([
            {"path": "/a/", "chunks": [[0, MESSAGE_START], [20, MESSAGE_DELTA], [20, MESSAGE_STOP]]}
        ]));
        let mut priced = provider("a", Kind::Anthropic, &mock.url("/a"), Auth::None);
        priced.price = Some(Price {
            input_per_m: 3.0,
            output_per_m: 15.0,
        });
        let mut gw = Gw::start(vec![priced], vec![(AGENT, agent(&["a"], None))], &[], 0.0).await;
        let reply = gw.call(AGENT, "/v1/messages", "{}").await;
        assert_eq!(reply.status, 200);
        assert_eq!(
            reply.body,
            format!("{MESSAGE_START}{MESSAGE_DELTA}{MESSAGE_STOP}")
        );
        let row = gw.row().await;
        let book = gw.book.clone();
        let late = gw.settled().await;
        assert_eq!(book.rows(), vec![row.clone()], "one row for three chunks");
        assert!(!late.iter().any(|e| matches!(e, GatewayEvent::Request(_))));
        assert_eq!(row.job.as_deref(), Some("j1"));
        assert_eq!(row.task.as_deref(), Some("t1"));
        assert_eq!(row.agent.as_deref(), Some("a1"));
        assert_eq!(row.provider, "a");
        assert_eq!(row.model.as_deref(), Some("a-model"));
        assert_eq!((row.input, row.output, row.status), (10, 5, 200));
        assert!(
            (row.cost - (10.0 * 3.0 + 5.0 * 15.0) / 1e6).abs() < 1e-12,
            "{}",
            row.cost
        );
    });
    })
    .unwrap();
}

#[test]
fn a_skipped_step_records_nothing() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async {
            let mock = Mock::start(
                b,
                json!([
                    {"path": "/a/", "body": "{\"usage\":{\"input_tokens\":4,\"output_tokens\":2}}"}
                ]),
            );
            let mut gw = Gw::start(
                vec![
                    provider("nokey", Kind::Anthropic, &mock.url("/n"), Auth::XApiKey),
                    provider("a", Kind::Anthropic, &mock.url("/a"), Auth::None),
                ],
                vec![(AGENT, agent(&["nokey", "a"], None))],
                &[],
                0.0,
            )
            .await;
            assert_eq!(gw.call(AGENT, "/v1/messages", "{}").await.status, 200);
            let row = gw.row().await;
            let book = gw.book.clone();
            gw.settled().await;
            assert_eq!(book.rows(), vec![row.clone()]);
            assert_eq!((row.provider.as_str(), row.input, row.output), ("a", 4, 2));
            assert_eq!(mock.paths(b), vec!["/a/v1/messages"]);
        });
    })
    .unwrap();
}

/// A provider that speaks the Responses wire as well (OpenRouter's shape: `…/api/v1`).
fn responses(id: &str, base: &str) -> Provider {
    let mut p = provider(id, Kind::Openai, base, Auth::None);
    p.wires.responses = true;
    p
}

// Doc B §1.2 step 3: a Responses request goes only to the steps whose provider speaks it; a Messages-only step is
// passed over, never sent the request, and the answer and its spend row are the first Responses step's.
#[test]
fn a_responses_request_skips_steps_without_the_wire() {
    saman::entry(|b| {
    saman::Executor::new(2).unwrap().block_on(async {
        let mock = Mock::start(b, json!([
            {"path": "/m/", "body": "{\"wrong\":\"a Messages-only provider\"}"},
            {"path": "/r/", "body": "{\"id\":\"resp-1\",\"usage\":{\"input_tokens\":9,\"input_tokens_details\":{\"cached_tokens\":0},\"output_tokens\":3}}"}
        ]));
        let mut gw = Gw::start(
            vec![
                provider("m", Kind::Anthropic, &mock.url("/m"), Auth::None),
                responses("r", &mock.url("/r/api/v1")),
            ],
            vec![(AGENT, agent(&["m", "r"], None))],
            &[],
            0.0,
        )
        .await;
        let reply = gw
            .call(AGENT, "/v1/responses", "{\"model\":\"x\",\"input\":\"hi\"}")
            .await;
        assert_eq!(reply.status, 200, "{}", reply.body);
        assert_eq!(reply.json()["id"], "resp-1");
        assert_eq!(mock.paths(b), vec!["/r/api/v1/responses"]);
        let row = gw.row().await;
        assert_eq!(
            (row.provider.as_str(), row.input, row.output, row.status),
            ("r", 9, 3, 200)
        );
        // the Messages request on the same chain still goes to the Messages step first
        let reply = gw.call(AGENT, "/v1/messages", "{}").await;
        assert_eq!(reply.json()["wrong"], "a Messages-only provider");
    });
}).unwrap();
}

// Doc B §1.2 step 3: a chain with no step that speaks the Responses wire is refused before any provider is asked,
// with the reason, in the shape of `gateway/no-usable-step-is-refused`.
#[test]
fn no_responses_step_is_refused_with_the_reason() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async {
            let mock = Mock::start(b, json!([{"path": "/m/", "body": "{}"}]));
            let gw = Gw::start(
                vec![provider("m", Kind::Anthropic, &mock.url("/m"), Auth::None)],
                vec![(AGENT, agent(&["m"], None))],
                &[],
                0.0,
            )
            .await;
            let reply = gw.call(AGENT, "/v1/responses", "{\"input\":\"hi\"}").await;
            assert_eq!(reply.status, 400, "{}", reply.body);
            let error = reply.json();
            assert_eq!(error["error"]["type"], "invalid_request_error");
            assert_eq!(
                error["error"]["message"],
                "no provider of this agent's chain speaks the Responses API"
            );
            assert!(mock.paths(b).is_empty(), "{:?}", mock.paths(b));
            let book = gw.book.clone();
            gw.settled().await;
            assert!(book.rows().is_empty());
        });
    })
    .unwrap();
}

#[test]
fn the_budget_stops_new_requests_at_equal() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async {
            let mock = Mock::start(b, json!([{"path": "/a/", "body": "{}"}]));
            let mut gw = Gw::start(
                vec![provider("a", Kind::Anthropic, &mock.url("/a"), Auth::None)],
                vec![(AGENT, agent(&["a"], Some(1.0)))],
                &[],
                1.0,
            )
            .await;
            let reply = gw.call(AGENT, "/v1/messages", "{}").await;
            assert_eq!(reply.status, 429);
            let error = reply.json();
            assert_eq!(error["error"]["type"], "budget_exceeded");
            assert_eq!(
                error["error"]["message"],
                "the job's budget (1 USD) is spent"
            );
            assert_eq!(
                gw.pending(),
                vec![GatewayEvent::Budget {
                    job: "j1".into(),
                    spent: 1.0,
                    budget: 1.0
                }]
            );
            assert!(mock.requests(b).is_empty());
        });
    })
    .unwrap();
}

#[test]
fn budget_event_after_the_crossing_request() {
    saman::entry(|b| {
        saman::Executor::new(2)
        .unwrap()
        .block_on(async {
    let mock = Mock::start(b, json!([
        {"path": "/a/", "body": "{\"usage\":{\"input_tokens\":1,\"output_tokens\":1,\"cost\":0.6}}"}
    ]));
    let mut gw = Gw::start(
        vec![provider("a", Kind::Anthropic, &mock.url("/a"), Auth::None)],
        vec![(AGENT, agent(&["a"], Some(1.0)))],
        &[],
        0.5,
    )
    .await;
    assert_eq!(gw.call(AGENT, "/v1/messages", "{}").await.status, 200);
    let row = gw.row().await;
    assert!((row.cost - 0.6).abs() < 1e-12);
    match gw.until(|e| matches!(e, GatewayEvent::Budget { .. })).await {
        GatewayEvent::Budget { job, spent, budget } => {
            assert_eq!(job, "j1");
            assert!((spent - 1.1).abs() < 1e-9, "{spent}");
            assert_eq!(budget, 1.0);
        }
        _ => unreachable!(),
    }
    assert_eq!(gw.call(AGENT, "/v1/messages", "{}").await.status, 429);
    assert_eq!(mock.requests(b).len(), 1);
        });
    })
    .unwrap();
}

/// A recording's budget is the run's: two registrations that spend 0.6 each pass a 1.0 cap one request each, and the
/// third request, whoever sends it, is refused with the cap named.
#[test]
fn a_run_budget_refuses_past_its_sum_over_two_registrations() {
    saman::entry(|b| {
    saman::Executor::new(2).unwrap().block_on(async {
        let mock = Mock::start(b, json!([
            {"path": "/a/", "body": "{\"usage\":{\"input_tokens\":1,\"output_tokens\":1,\"cost\":0.6}}"}
        ]));
        let mut gw = Gw::start(
            vec![provider("a", Kind::Anthropic, &mock.url("/a"), Auth::None)],
            vec![
                (AGENT, agent(&["a"], None)),
                (OTHER, agent(&["a"], None)),
            ],
            &[],
            0.0,
        )
        .await;
        gw.gw.set_run_budget(1.0);
        assert_eq!(gw.call(AGENT, "/v1/messages", "{}").await.status, 200);
        gw.row().await;
        assert_eq!(
            gw.call(OTHER, "/v1/messages", "{}").await.status,
            200,
            "0.6 is under the cap"
        );
        gw.row().await;
        let third = gw.call(AGENT, "/v1/messages", "{}").await;
        assert_eq!(third.status, 429, "{}", third.body);
        let error = third.json();
        assert_eq!(error["error"]["type"], "budget_exceeded");
        assert!(
            error["error"]["message"]
                .as_str()
                .is_some_and(|m| m.contains("recording cap")),
            "{error}"
        );
        assert_eq!(mock.requests(b).len(), 2, "the third never reached the provider");
    });
}).unwrap();
}

/// The spend row is committed after the answer: a request that comes before that commit lands is judged against the
/// budget with it (the check waits for the job's pending rows), so the budget is not exceeded by a request that raced the
/// commit.
#[test]
fn a_request_racing_the_spend_commit_sees_the_spend() {
    saman::entry(|b| {
        saman::Executor::new(2)
        .unwrap()
        .block_on(async {
    let mock = Mock::start(b, json!([
        {"path": "/a/", "body": "{\"usage\":{\"input_tokens\":1,\"output_tokens\":1,\"cost\":0.6}}"}
    ]));
    let gw = Gw::start(
        vec![provider("a", Kind::Anthropic, &mock.url("/a"), Auth::None)],
        vec![(AGENT, agent(&["a"], Some(1.0)))],
        &[],
        0.5,
    )
    .await;
    gw.book.hold.store(true, Ordering::SeqCst);
    assert_eq!(gw.call(AGENT, "/v1/messages", "{}").await.status, 200);
    // the row of that request is not committed: a second request is asked now
    let (port, token) = (gw.port, AGENT);
    let second = saman::spawn("test-server", async move {
        let (mut sender, _conn) =
            open(TcpStream::connect(("127.0.0.1", port)).await.unwrap()).await;
        let request = Request::post("/v1/messages")
            .header(HOST, format!("127.0.0.1:{port}"))
            .header(AUTHORIZATION, format!("Bearer {token}"))
            .header(CONTENT_TYPE, "application/json")
            .body(Full::new(Bytes::from_static(b"{}")))
            .unwrap();
        let reply = read(sender.send_request(request).await.unwrap()).await;
        (reply.status, reply.body)
    });
    // until it is answered, or it waits for the commit (which this test then lets land)
    while !second.is_finished() && gw.gw.spend_waiting() == 0 {
        tokio::task::yield_now().await;
    }
    gw.book.hold.store(false, Ordering::SeqCst);
    gw.book.gate.notify_one();
    let (status, body) = second.await.unwrap();
    assert_eq!(
        status, 429,
        "the second request passed the budget before the first's row landed: {body}"
    );
    assert_eq!(mock.requests(b).len(), 1);
        });
    })
    .unwrap();
}

// The mock's child ends with the `Mock`: its port answers no more.
#[test]
fn the_mock_child_ends_when_the_mock_drops() {
    saman::entry(|b| {
        let mock = Mock::start(b, json!([{"path": "/a/", "chunks": []}]));
        let port = mock.port;
        assert!(eitri::socket::connect_tcp(b, ("127.0.0.1", port)).is_ok());
        mock.end();
        assert!(eitri::socket::connect_tcp(b, ("127.0.0.1", port)).is_err());
    })
    .unwrap();
}

#[test]
fn a_hang_up_stops_the_upstream() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async {
            let mut chunks = vec![json!([0, MESSAGE_START])];
            chunks.extend((0..40).map(|_| json!([100, ": tick\n\n"])));
            let mut mock = Mock::start(b, json!([{"path": "/a/", "chunks": chunks}]));
            let mut gw = Gw::start(
                vec![provider("a", Kind::Anthropic, &mock.url("/a"), Auth::None)],
                vec![(AGENT, agent(&["a"], None))],
                &[],
                0.0,
            )
            .await;
            let (mut sender, conn) =
                open(TcpStream::connect(("127.0.0.1", gw.port)).await.unwrap()).await;
            let response = sender
                .send_request(gw.request(AGENT, "/v1/messages", "{}"))
                .await
                .unwrap();
            let mut body = response.into_body();
            let first = body.frame().await.unwrap().unwrap().into_data().unwrap();
            assert!(text(&first).starts_with("event: message_start"));
            // the agent hangs up
            drop(body);
            drop(sender);
            drop(conn);
            // the provider's side of the stream is hung up on, while it still has about 4 s of ticks to send
            mock.hang_up().await;
            let row = gw.row().await;
            assert_eq!(
                (row.provider.as_str(), row.status, row.input),
                ("a", 200, 10)
            );
            let book = gw.book.clone();
            gw.settled().await;
            assert_eq!(book.rows().len(), 1);
        });
    })
    .unwrap();
}

#[test]
fn no_key_sends_need_keys_once_a_minute() {
    saman::Executor::new(2).unwrap().block_on(async {
        let mut gw = Gw::start(
            vec![provider(
                "nokey",
                Kind::Anthropic,
                &dead_url(),
                Auth::Bearer,
            )],
            vec![(AGENT, agent(&["nokey"], None))],
            &[],
            0.0,
        )
        .await;
        assert_eq!(gw.call(AGENT, "/v1/messages", "{}").await.status, 502);
        assert_eq!(gw.call(AGENT, "/v1/messages", "{}").await.status, 502);
        let asked: Vec<_> = gw
            .pending()
            .into_iter()
            .filter(|e| matches!(e, GatewayEvent::NeedKeys { .. }))
            .collect();
        assert_eq!(
            asked,
            vec![GatewayEvent::NeedKeys {
                providers: vec!["nokey".into()]
            }]
        );
    });
}

#[test]
fn the_key_never_reaches_the_agent() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async {
            // a string no other run or test holds: this process, and this test
            let canary = format!(
                "sk-canary-{}-the-key-never-reaches-the-agent",
                std::process::id()
            );
            let mock = Mock::start(b, json!([{"path": "/a/", "body": "{\"ok\":true}"}]));
            let gw = Gw::start(
                vec![
                    provider("a", Kind::Anthropic, &mock.url("/a"), Auth::Bearer),
                    provider("d", Kind::Anthropic, &dead_url(), Auth::XApiKey),
                ],
                vec![(AGENT, agent(&["a"], None)), (OTHER, agent(&["d"], None))],
                &[("a", canary.as_str()), ("d", canary.as_str())],
                0.0,
            )
            .await;
            let answered = gw.call(AGENT, "/v1/messages", "{}").await;
            assert_eq!(answered.status, 200);
            let failed = gw.call(OTHER, "/v1/messages", "{}").await;
            assert_eq!(failed.status, 502);
            for reply in [&answered, &failed] {
                let seen = format!("{:?}{}", reply.headers, reply.body);
                assert!(!seen.contains(&canary), "the key reached the agent: {seen}");
            }
            // the provider got it, as the provider's auth header
            assert_eq!(
                mock.requests(b)[0]["headers"]["authorization"],
                format!("Bearer {canary}")
            );
        });
    })
    .unwrap();
}

// ------------------------------------------------------------------------------------------ connections

#[test]
fn keep_alive_checks_the_token_on_each_request() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async {
            let mock = Mock::start(b, json!([{"path": "/a/", "body": "{\"ok\":true}"}]));
            let gw = Gw::start(
                vec![provider("a", Kind::Anthropic, &mock.url("/a"), Auth::None)],
                vec![(AGENT, agent(&["a"], None))],
                &[],
                0.0,
            )
            .await;
            let (mut sender, _conn) =
                open(TcpStream::connect(("127.0.0.1", gw.port)).await.unwrap()).await;
            let first = read(
                sender
                    .send_request(gw.request(AGENT, "/v1/messages", "{}"))
                    .await
                    .unwrap(),
            )
            .await;
            assert_eq!(first.status, 200);
            sender.ready().await.expect("the connection is kept alive");
            let second = read(
                sender
                    .send_request(gw.request("not-a-token", "/v1/messages", "{}"))
                    .await
                    .unwrap(),
            )
            .await;
            assert_eq!(second.status, 401);
            assert_eq!(
                second.json()["error"]["message"],
                "not a drgnx gateway token"
            );
            assert_eq!(mock.requests(b).len(), 1);
        });
    })
    .unwrap();
}

#[test]
fn a_refused_body_is_drained() {
    saman::Executor::new(2)
        .unwrap()
        .block_on(async {
    let gw = Gw::start(vec![], vec![], &[], 0.0).await;
    let mut s = TcpStream::connect(("127.0.0.1", gw.port)).await.unwrap();
    let n = 60_000;
    let head = format!(
        "POST /v1/messages HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer not-a-token\r\n\
         Content-Type: application/json\r\nContent-Length: {n}\r\n\r\n",
        gw.port
    );
    s.write_all(head.as_bytes()).await.unwrap();
    s.write_all(&vec![b'x'; n]).await.unwrap();
    let mut answer = Vec::new();
    let read = stund::real::timeout(Duration::from_secs(30), s.read_to_end(&mut answer))
        .await
        .expect("the gateway closes within 30 s");
    // a close with the body unread would reset the connection under the client
    assert!(read.is_ok(), "{read:?}");
    let answer = String::from_utf8_lossy(&answer);
    assert!(answer.starts_with("HTTP/1.1 401"), "{answer}");
    assert!(answer.contains("not a drgnx gateway token"), "{answer}");
        });
}

/// A chunked body over the limit is answered 413 and the unread rest (up to the drain's 64 KiB) is read before the
/// connection closes, so the client that is still sending is not reset under its answer.
#[test]
fn a_chunked_body_over_the_limit_is_413_and_drained() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async {
        let mock = Mock::start(b, json!([{"path": "/a/", "body": "{\"ok\":true}"}]));
        let gw = Gw::start(
            vec![provider("a", Kind::Anthropic, &mock.url("/a"), Auth::None)],
            vec![(AGENT, agent(&["a"], None))],
            &[],
            0.0,
        )
        .await;
        let s = TcpStream::connect(("127.0.0.1", gw.port)).await.unwrap();
        let (mut rd, mut wr) = s.into_split();
        let head = format!(
            "POST /v1/messages HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {AGENT}\r\n\
         Content-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n",
            gw.port
        );
        wr.write_all(head.as_bytes()).await.unwrap();
        // 32 MiB and 40 KiB over, in 8 KiB chunks: less than the drain's limit is left unread when the gateway answers
        let writer = saman::spawn("test-server", async move {
            let chunk = [b"2000\r\n".as_slice(), &[b'x'; 8192], b"\r\n"].concat();
            for _ in 0..(32 * 1024 / 8 + 5) {
                if wr.write_all(&chunk).await.is_err() {
                    return;
                }
            }
            drop(wr.write_all(b"0\r\n\r\n").await);
        });
        let mut answer = Vec::new();
        let read = stund::real::timeout(Duration::from_secs(60), rd.read_to_end(&mut answer))
            .await
            .expect("the gateway closes within 60 s");
        // a close with the body unread would reset the connection under the client
        assert!(read.is_ok(), "{read:?}");
        let answer = String::from_utf8_lossy(&answer);
        assert!(answer.starts_with("HTTP/1.1 413"), "{answer}");
        assert!(answer.contains("over 32 MiB"), "{answer}");
        drop(writer.await);
        assert_eq!(mock.requests(b).len(), 0);
    });
    })
    .unwrap();
}

#[test]
fn a_session_token_is_401_on_tcp() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async {
            let mock = Mock::start(b, json!([{"path": "/a/", "body": "{\"ok\":true}"}]));
            let mut session = agent(&["a"], None);
            session.listener = ListenerId::Session("s1".into());
            let gw = Gw::start(
                vec![provider("a", Kind::Anthropic, &mock.url("/a"), Auth::None)],
                vec![(SESSION, session), (AGENT, agent(&["a"], None))],
                &[],
                0.0,
            )
            .await;
            let on_tcp = gw.call(SESSION, "/v1/messages", "{}").await;
            assert_eq!(on_tcp.status, 401);

            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("gateway.sock");
            saman::spawn(
                "test-server",
                listen::serve_unix(
                    gw.gw.clone(),
                    UnixListener::bind(&path).unwrap(),
                    ListenerId::Session("s1".into()),
                ),
            )
            .detach("a test server ends with the test");
            let on_socket = |token: &'static str| {
                Request::post("/v1/messages")
                    .header(HOST, "localhost")
                    .header(AUTHORIZATION, format!("Bearer {token}"))
                    .body(Full::new(Bytes::from_static(b"{}")))
                    .unwrap()
            };
            let (mut sender, _conn) = open(UnixStream::connect(&path).await.unwrap()).await;
            let reply = read(sender.send_request(on_socket(SESSION)).await.unwrap()).await;
            assert_eq!(reply.status, 200, "{}", reply.body);
            // and the loopback listener's token is no token on the session's socket
            let (mut sender, _conn) = open(UnixStream::connect(&path).await.unwrap()).await;
            let reply = read(sender.send_request(on_socket(AGENT)).await.unwrap()).await;
            assert_eq!(reply.status, 401);
            assert_eq!(mock.requests(b).len(), 1);
        });
    })
    .unwrap();
}

#[test]
fn the_sixty_fifth_connection_is_closed() {
    saman::Executor::new(2)
        .unwrap()
        .block_on(async {
    let gw = Gw::start(vec![], vec![], &[], 0.0).await;
    let mut held = Vec::new();
    for _ in 0..listen::TCP_CONNECTIONS {
        held.push(TcpStream::connect(("127.0.0.1", gw.port)).await.unwrap());
    }
    let mut extra = TcpStream::connect(("127.0.0.1", gw.port)).await.unwrap();
    let mut buf = [0u8; 64];
    // the deadline only bounds a failure: the server closes the connection at once
    let ended = stund::real::timeout(Duration::from_secs(30), extra.read(&mut buf)).await;
    assert!(
        matches!(ended, Ok(Ok(0) | Err(_))),
        "the 65th connection was not closed: {ended:?}"
    );
    // the 64 are still served
    let head = format!(
        "GET /v1/models HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer not-a-token\r\n\r\n",
        gw.port
    );
    held[0].write_all(head.as_bytes()).await.unwrap();
    // read until the status line is in (not until the connection ends, which may be never)
    let mut answer = Vec::new();
    stund::real::timeout(Duration::from_secs(30), async {
        while !answer.windows(2).any(|w| w == b"\r\n") {
            let n = held[0].read(&mut buf).await.unwrap();
            assert!(n > 0, "the connection ended before a status line");
            answer.extend_from_slice(&buf[..n]);
        }
    })
    .await
    .expect("the status line within 30 s");
    assert!(
        String::from_utf8_lossy(&answer).starts_with("HTTP/1.1 401"),
        "{}",
        String::from_utf8_lossy(&answer)
    );
        });
}

// ------------------------------------------------------------------------------------------ the editor's route

/// The editor's provider `or`: OpenAI-shaped at `base`, keyed (Bearer).
fn editor_gw_providers(base: &str) -> Vec<Provider> {
    vec![provider("or", Kind::Openai, base, Auth::Bearer)]
}

#[test]
fn the_editor_route_passes_the_body_unchanged() {
    saman::entry(|b| {
    saman::Executor::new(2)
        .unwrap()
        .block_on(async {
    let mock = Mock::start(b, json!([
        {"path": "/api/v1/chat/completions", "body": "{\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":1}}"}
    ]));
    let mut providers = editor_gw_providers(&mock.url("/api/v1"));
    providers.push(provider(
        "openrouter",
        Kind::Openai,
        &mock.url("/api/v1"),
        Auth::Bearer,
    ));
    // the agent's restrictions are the agent's: none reach the editor's request
    let mut restricted = agent(&["openrouter"], None);
    restricted.openrouter =
        Some(Restrictions::new(vec!["anthropic".into()], vec![], true, true).unwrap());
    let gw = Gw::start(
        providers,
        vec![(EDITOR, Registration::editor()), (AGENT, restricted)],
        &[("openrouter", "sk-or"), ("or", "sk-or")],
        0.0,
    )
    .await;
    let sent = "{\"model\":\"m\",  \"provider\" : {\"only\":[\"x\"]},\"stream\":false}";
    for id in ["or", "openrouter"] {
        let reply = gw
            .call(EDITOR, &format!("/p/{id}/chat/completions"), sent)
            .await;
        assert_eq!(reply.status, 200, "{}", reply.body);
    }
    for request in mock.requests(b) {
        assert_eq!(request["path"], "/api/v1/chat/completions");
        assert_eq!(
            request["body"], sent,
            "the bytes exactly as the editor sent them"
        );
        assert_eq!(request["headers"]["authorization"], "Bearer sk-or");
    }
    assert_eq!(mock.requests(b).len(), 2);
        });
}).unwrap();
}

#[test]
fn the_editor_route_never_falls_back() {
    saman::entry(|b| {
    saman::Executor::new(2)
        .unwrap()
        .block_on(async {
    let mock = Mock::start(b, json!([
        {"path": "/o/", "status": 429, "body": "{\"error\":\"later\"}", "headers": {"Retry-After": "9"}},
        {"path": "/p2/", "body": "{}"}
    ]));
    let mut gw = Gw::start(
        vec![
            provider("o", Kind::Openai, &mock.url("/o"), Auth::None),
            provider("p2", Kind::Openai, &mock.url("/p2"), Auth::None),
        ],
        vec![(EDITOR, Registration::editor())],
        &[],
        0.0,
    )
    .await;
    let reply = gw.call(EDITOR, "/p/o/chat/completions", "{}").await;
    assert_eq!(reply.status, 429);
    assert_eq!(reply.headers[RETRY_AFTER], "9");
    assert_eq!(reply.body, "{\"error\":\"later\"}");
    assert_eq!(mock.paths(b), vec!["/o/chat/completions"]);
    assert!(fallbacks(&gw.pending()).is_empty());
        });
}).unwrap();
}

#[test]
fn the_editor_route_streams_sse() {
    saman::entry(|b| {
    saman::Executor::new(2)
        .unwrap()
        .block_on(async {
    let keep_alive = ": OPENROUTER PROCESSING\n\n";
    let last = "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":4}}\n\ndata: [DONE]\n\n";
    let mock = Mock::start(b, json!([
        {"path": "/api/v1/chat/completions", "chunks": [[0, keep_alive], [1500, last]]}
    ]));
    let mut gw = Gw::start(
        editor_gw_providers(&mock.url("/api/v1")),
        vec![(EDITOR, Registration::editor())],
        &[("or", "sk-or")],
        0.0,
    )
    .await;
    let (mut sender, _conn) = open(TcpStream::connect(("127.0.0.1", gw.port)).await.unwrap()).await;
    let response = sender
        .send_request(gw.request(EDITOR, "/p/or/chat/completions", "{\"stream\":true}"))
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()[CONTENT_TYPE], "text/event-stream");
    let mut body = response.into_body();
    // streamed, not buffered: the first frame is the first chunk alone (the mock sends the second 1.5 s later)
    let first = body.frame().await.unwrap().unwrap().into_data().unwrap();
    assert_eq!(
        text(&first),
        keep_alive,
        "the keep-alive comment is passed on, first"
    );
    let rest = body.collect().await.unwrap().to_bytes();
    assert_eq!(text(&rest), last);
    let row = gw.row().await;
    assert_eq!((row.input, row.output), (3, 4));
        });
}).unwrap();
}

#[test]
fn the_editor_route_records_a_spend_row_with_no_job() {
    saman::entry(|b| {
        saman::Executor::new(2)
        .unwrap()
        .block_on(async {
    let mock = Mock::start(b, json!([
        {"path": "/ol/api/chat", "body": "{\"done\":true,\"prompt_eval_count\":7,\"eval_count\":3}"}
    ]));
    let mut gw = Gw::start(
        vec![provider("ol", Kind::Ollama, &mock.url("/ol"), Auth::None)],
        vec![(EDITOR, Registration::editor())],
        &[],
        0.0,
    )
    .await;
    assert_eq!(gw.call(EDITOR, "/p/ol/api/chat", "{}").await.status, 200);
    let row = gw.row().await;
    assert_eq!(
        row,
        SpendRow {
            job: None,
            task: None,
            agent: Some("editor".into()),
            provider: "ol".into(),
            model: None,
            input: 7,
            output: 3,
            cost: 0.0,
            status: 200,
        }
    );
    let book = gw.book.clone();
    gw.settled().await;
    assert_eq!(book.rows(), vec![row]);
        });
    })
    .unwrap();
}

/// A key the hub forgot (`Keys::remove`, `gateway/revoke-key`) is no key for the next request, whoever sends it; another
/// provider's key keeps working.
#[test]
fn a_request_after_a_revoke_is_refused_and_another_providers_key_works() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async {
            let mock = Mock::start(b, json!([{"path": "/", "body": "{}"}]));
            let mut providers = editor_gw_providers(&mock.url("/api/v1"));
            providers.push(provider(
                "other",
                Kind::Openai,
                &mock.url("/api/v1"),
                Auth::Bearer,
            ));
            let gw = Gw::start(
                providers,
                vec![(EDITOR, Registration::editor())],
                &[("or", "sk-or"), ("other", "sk-other")],
                0.0,
            )
            .await;
            assert_eq!(
                gw.call(EDITOR, "/p/or/chat/completions", "{}").await.status,
                200
            );
            assert!(gw.keys.write().unwrap().remove("or"));
            let reply = gw.call(EDITOR, "/p/or/chat/completions", "{}").await;
            assert_eq!(reply.status, 503);
            assert_eq!(
                reply.json()["error"]["message"],
                "no key for or in the drgnx hub"
            );
            assert_eq!(
                gw.call(EDITOR, "/p/other/chat/completions", "{}")
                    .await
                    .status,
                200
            );
        });
    })
    .unwrap();
}

#[test]
fn the_editor_route_without_a_key_is_503_and_need_keys() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async {
            let mock = Mock::start(b, json!([{"path": "/", "body": "{}"}]));
            let mut gw = Gw::start(
                editor_gw_providers(&mock.url("/api/v1")),
                vec![(EDITOR, Registration::editor())],
                &[],
                0.0,
            )
            .await;
            let reply = gw.call(EDITOR, "/p/or/chat/completions", "{}").await;
            assert_eq!(reply.status, 503);
            let error = reply.json();
            assert_eq!(error["error"]["type"], "api_error");
            assert_eq!(error["error"]["message"], "no key for or in the drgnx hub");
            assert_eq!(
                gw.pending(),
                vec![GatewayEvent::NeedKeys {
                    providers: vec!["or".into()]
                }]
            );
            assert!(mock.requests(b).is_empty());
        });
    })
    .unwrap();
}

// ------------------------------------------------------------------------------------------ the tap

/// What a tap saw of one attempt.
#[derive(Debug, Default, Clone)]
struct Seen {
    provider: String,
    path: String,
    attempt: usize,
    of: usize,
    headers: Vec<(String, String)>,
    body: String,
    client: Option<String>,
    status: Option<u16>,
    /// The instant of the begin, the head and each chunk, in that order.
    at: Vec<stund::Instant>,
    chunks: Vec<String>,
    end: Option<End>,
}

/// A tap that keeps every attempt in memory.
#[derive(Default)]
struct Taps(Arc<Mutex<Vec<Seen>>>);

struct One(Arc<Mutex<Vec<Seen>>>, usize);

impl Tap for Taps {
    fn begin(&self, sent: Sent<'_>) -> Box<dyn Exchange> {
        let mut all = saman::lock(&self.0);
        all.push(Seen {
            provider: sent.provider.to_owned(),
            path: sent.path.to_owned(),
            attempt: sent.attempt,
            of: sent.of,
            headers: sent.headers.clone(),
            body: String::from_utf8_lossy(sent.body).into_owned(),
            client: sent.client.map(|c| String::from_utf8_lossy(c).into_owned()),
            at: vec![sent.at],
            ..Seen::default()
        });
        Box::new(One(self.0.clone(), all.len() - 1))
    }
}

impl Exchange for One {
    fn head(&mut self, at: stund::Instant, status: u16, _headers: &HeaderMap) {
        let mut all = saman::lock(&self.0);
        all[self.1].status = Some(status);
        all[self.1].at.push(at);
    }

    fn chunk(&mut self, at: stund::Instant, data: &[u8]) {
        let mut all = saman::lock(&self.0);
        all[self.1]
            .chunks
            .push(String::from_utf8_lossy(data).into_owned());
        all[self.1].at.push(at);
    }

    fn end(self: Box<Self>, _at: stund::Instant, end: End) {
        saman::lock(&self.0)[self.1].end = Some(end);
    }
}

#[test]
fn a_tap_sees_every_attempt_with_its_chunks() {
    saman::entry(|b| {
    saman::Executor::new(2)
        .unwrap()
        .block_on(async {
    // Pattern C: the reply is read to its end, and the tap's line ends before the upstream body does, so both lines
    // are complete when the reply is.
    let mock = Mock::start(b, json!([
        {"path": "/a/", "status": 429, "body": "{\"error\":\"slow down\"}", "headers": {"Retry-After": "3"}},
        {"path": "/b/", "chunks": [[0, MESSAGE_START], [20, MESSAGE_DELTA], [20, MESSAGE_STOP]]}
    ]));
    let gw = Gw::start(
        vec![
            provider("a", Kind::Anthropic, &mock.url("/a"), Auth::XApiKey),
            provider("b", Kind::Anthropic, &mock.url("/b"), Auth::Bearer),
        ],
        vec![(AGENT, agent(&["a", "b"], None))],
        &[
            ("a", "sk-tap-key-of-a-0123456789"),
            ("b", "sk-tap-key-of-b-0123456789"),
        ],
        0.0,
    )
    .await;
    let taps = Taps::default();
    let seen = taps.0.clone();
    gw.gw.set_tap(Arc::new(taps));
    // the client's body carries b's key: the tap must never see it
    let sent = "{\"model\":\"x\",\"stream\":true,\"note\":\"sk-tap-key-of-b-0123456789\"}";
    let reply = gw.call(AGENT, "/v1/messages", sent).await;
    assert_eq!(reply.status, 200);
    assert_eq!(
        reply.body,
        format!("{MESSAGE_START}{MESSAGE_DELTA}{MESSAGE_STOP}")
    );
    let seen = saman::lock(&seen).clone();
    assert_eq!(seen.len(), 2, "{seen:?}");
    let (first, second) = (&seen[0], &seen[1]);
    assert_eq!(
        (
            first.provider.as_str(),
            first.attempt,
            first.of,
            first.status
        ),
        ("a", 1, 2, Some(429))
    );
    assert_eq!(first.end, Some(End::Complete));
    assert!(
        first.chunks.is_empty(),
        "a head moved on from has no chunks"
    );
    assert_eq!(
        (
            second.provider.as_str(),
            second.attempt,
            second.of,
            second.status
        ),
        ("b", 2, 2, Some(200))
    );
    assert_eq!(second.path, "/v1/messages");
    assert_eq!(second.end, Some(End::Complete));
    assert_eq!(
        second.chunks.concat(),
        format!("{MESSAGE_START}{MESSAGE_DELTA}{MESSAGE_STOP}")
    );
    for s in &seen {
        let names: Vec<&str> = s.headers.iter().map(|(n, _)| n.as_str()).collect();
        assert!(
            !names.contains(&"authorization") && !names.contains(&"x-api-key"),
            "{names:?}"
        );
        assert!(names.contains(&"content-type"), "{names:?}");
        let all = format!("{:?}{}{:?}{:?}", s.headers, s.body, s.client, s.chunks);
        assert!(!all.contains("sk-tap-key"), "a key reached the tap: {all}");
        assert!(s.body.contains("$SECRET"), "{}", s.body);
        // the begin, the head and the chunks in order
        assert!(s.at.windows(2).all(|w| w[0] <= w[1]), "{:?}", s.at);
    }
    assert!(
        second.body.contains("\"model\":\"b-model\""),
        "{}",
        second.body
    );
    let client = second
        .client
        .as_deref()
        .expect("the client's own body, as it was rewritten");
    assert!(client.contains("\"model\":\"x\""), "{client}");
        });
}).unwrap();
}

#[test]
fn a_hang_up_is_recorded_as_client_left() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async {
            // Pattern C: the mock says the upstream was hung up on; the gateway ends the tap's line before it drops the
            // upstream body, so the line is ended by then.
            let mut chunks = vec![json!([0, MESSAGE_START])];
            chunks.extend((0..40).map(|_| json!([100, ": tick\n\n"])));
            let mut mock = Mock::start(b, json!([{"path": "/p/or/", "chunks": chunks}]));
            let gw = Gw::start(
                editor_gw_providers(&mock.url("/p/or")),
                vec![(EDITOR, Registration::editor())],
                &[("or", "sk-or-editor")],
                0.0,
            )
            .await;
            let taps = Taps::default();
            let seen = taps.0.clone();
            gw.gw.set_tap(Arc::new(taps));
            let (mut sender, conn) =
                open(TcpStream::connect(("127.0.0.1", gw.port)).await.unwrap()).await;
            let response = sender
                .send_request(gw.request(EDITOR, "/p/or/chat/completions", "{\"stream\":true}"))
                .await
                .unwrap();
            let mut body = response.into_body();
            let first = body.frame().await.unwrap().unwrap().into_data().unwrap();
            assert!(text(&first).starts_with("event: message_start"));
            drop(body);
            drop(sender);
            drop(conn);
            mock.hang_up().await;
            let seen = saman::lock(&seen).clone();
            assert_eq!(seen.len(), 1, "{seen:?}");
            let s = &seen[0];
            assert_eq!(
                (
                    s.provider.as_str(),
                    s.path.as_str(),
                    s.attempt,
                    s.of,
                    s.status
                ),
                ("or", "/chat/completions", 1, 1, Some(200))
            );
            assert!(s.client.is_none(), "the editor's body is sent as it came");
            match s.end {
                Some(End::ClientLeft { chunk }) => {
                    assert!(
                        chunk >= 1 && chunk == s.chunks.len(),
                        "{chunk} of {:?}",
                        s.chunks
                    );
                }
                ref other => panic!("{other:?}"),
            }
        });
    })
    .unwrap();
}

// ------------------------------------------------------------------------------------------ in flight (test-hooks)

/// A spend table whose `record` waits until the test lets it go.
#[cfg(feature = "test-hooks")]
struct Held(tokio::sync::Semaphore);

#[cfg(feature = "test-hooks")]
impl Ledger for Held {
    fn spent(&self, _job: &str) -> BoxFuture<'_, Result<f64, String>> {
        Box::pin(async { Ok(0.0) })
    }

    fn record(&self, _row: SpendRow) -> BoxFuture<'_, ()> {
        Box::pin(async {
            drop(self.0.acquire().await);
        })
    }
}

#[cfg(feature = "test-hooks")]
#[test]
fn a_request_is_in_flight_until_its_event_is_sent() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async {
            // Pattern C: the client has read its whole answer, and the spend row is held: the request still counts in flight
            // (its event is not in the channel yet); once the row is let go and the event is sent, nothing does.
            let mock = Mock::start(
                b,
                json!([
                    {"path": "/a/", "chunks": [[0, MESSAGE_START], [0, MESSAGE_STOP]]}
                ]),
            );
            let registry = Arc::new(Mem(
                [(token_hash(AGENT.as_bytes()), agent(&["a"], None))].into()
            ));
            let providers = Arc::new(RwLock::new(
                [(
                    "a".to_owned(),
                    provider("a", Kind::Anthropic, &mock.url("/a"), Auth::None),
                )]
                .into(),
            ));
            let ledger = Arc::new(Held(tokio::sync::Semaphore::new(0)));
            let (tx, mut events) = mpsc::unbounded_channel();
            let upstream =
                Upstream::with_proxy(UpstreamOpts::default(), Matcher::builder().build()).unwrap();
            let gw = Gateway::new(
                registry,
                providers,
                Arc::new(RwLock::new(Keys::new())),
                ledger.clone(),
                tx,
                upstream,
                Arc::default(),
            );
            let in_flight = gw.in_flight();
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let serving =
                saman::spawn("test-server", listen::serve_tcp(gw.clone(), listener, port));
            let (mut sender, _conn) =
                open(TcpStream::connect(("127.0.0.1", port)).await.unwrap()).await;
            let request = Request::post("/v1/messages")
                .header(HOST, format!("127.0.0.1:{port}"))
                .header(AUTHORIZATION, format!("Bearer {AGENT}"))
                .header(CONTENT_TYPE, "application/json")
                .body(Full::new(Bytes::from_static(b"{}")))
                .unwrap();
            let reply = read(sender.send_request(request).await.unwrap()).await;
            assert_eq!(reply.status, 200);
            assert_eq!(in_flight.get(), 1, "answered, its event not sent");
            assert!(events.try_recv().is_err());
            ledger.0.add_permits(1);
            let event = stund::real::timeout(Duration::from_secs(30), events.recv())
                .await
                .expect("the event within 30 s")
                .expect("the channel is open");
            assert!(matches!(event, GatewayEvent::Request(_)), "{event:?}");
            // the count goes once the task that sent the event ends; nothing else holds one
            drop(serving);
            drop((sender, gw));
            stund::real::timeout(Duration::from_secs(30), async {
                while events.recv().await.is_some() {}
            })
            .await
            .expect("the gateway settled within 30 s");
            assert_eq!(in_flight.get(), 0);
        });
    })
    .unwrap();
}

/// The same missing key is named again once a minute has passed on the clock, not before and not never.
#[test]
fn a_missing_key_is_named_again_after_a_minute() {
    let clock = stund::Manual::default();
    stund::install(Arc::new(clock.clone()));
    saman::Executor::new(2).unwrap().block_on(async {
        let mut gw = Gw::start(
            vec![provider(
                "nokey",
                Kind::Anthropic,
                &dead_url(),
                Auth::Bearer,
            )],
            vec![(AGENT, agent(&["nokey"], None))],
            &[],
            0.0,
        )
        .await;
        let named = |events: Vec<GatewayEvent>| {
            events
                .into_iter()
                .filter(|e| matches!(e, GatewayEvent::NeedKeys { .. }))
                .count()
        };
        assert_eq!(gw.call(AGENT, "/v1/messages", "{}").await.status, 502);
        assert_eq!(named(gw.pending()), 1);
        clock.advance(bifrost::engine::NEED_KEYS_EVERY - Duration::from_secs(1));
        assert_eq!(gw.call(AGENT, "/v1/messages", "{}").await.status, 502);
        assert_eq!(named(gw.pending()), 0, "named again within the minute");
        clock.advance(Duration::from_secs(2));
        assert_eq!(gw.call(AGENT, "/v1/messages", "{}").await.status, 502);
        assert_eq!(named(gw.pending()), 1, "not named again after the minute");
    });
}

/// A refused request whose body stalls is answered, then the connection is held open for the drain's time and no
/// longer: the clock decides when it ends.
#[test]
fn a_refused_body_that_stalls_is_drained_for_two_seconds_only() {
    let clock = stund::Manual::default();
    stund::install(Arc::new(clock.clone()));
    saman::Executor::new(2).unwrap().block_on(async {
        let gw = Gw::start(vec![], vec![], &[], 0.0).await;
        let mut s = TcpStream::connect(("127.0.0.1", gw.port)).await.unwrap();
        let head = format!(
            "POST /v1/messages HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer not-a-token\r\n\
             Content-Type: application/json\r\nContent-Length: 60000\r\n\r\nxxxx",
            gw.port
        );
        s.write_all(head.as_bytes()).await.unwrap();
        let reader = saman::spawn("test-client", async move {
            let mut answer = Vec::new();
            let read = s.read_to_end(&mut answer).await;
            (read.is_ok(), String::from_utf8_lossy(&answer).into_owned())
        });
        skuld::wait_until("the drain's timer waits", 30, || {
            (clock.sleepers() > 0).then_some(())
        });
        assert!(!reader.is_finished(), "the drain ended before its time");
        clock.advance(bifrost::engine::DRAIN_FOR);
        let (ok, answer) = stund::real::timeout(Duration::from_secs(30), reader)
            .await
            .expect("the gateway closes within 30 s of the drain's end")
            .unwrap();
        assert!(ok);
        assert!(answer.starts_with("HTTP/1.1 401"), "{answer}");
    });
}
