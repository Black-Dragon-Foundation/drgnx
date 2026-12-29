//! `ratatoskr embed serve` and the vector protocol v1 (Hrafn redesign Tasks 22 and 23): the server in front of a real
//! cache, and the client source `vectors` ([`RemoteVectors`]) against it.
//!
//! The server, the cache and the client are the real ones; what stands in is what is outside drgnx: the machine's
//! embedder is TEI (`ratatoskr-mock embed`, through the gateway). The server listens on 127.0.0.1 (plain HTTP there, as
//! loopback allows; TLS for the pin rows), and the rows speak HTTP/1.1 to it themselves.
//!
//! test-pattern: handshake (C): a request is answered when the call returns; what TEI saw is read from its log after.
#![cfg(feature = "test-hooks")]

use crate::search_prefer::{Server, gate, tei, tei_chain};
use crate::search_sources::sends;
use bifrost::engine::{Ledger, SpendRow};
use holl::embed_serve::{self, CacheServe, Running, ServeSpec, key_hex};
use hrafn::{KeyKind, VectorCache};
use hrafn_embed::fingerprint::{Identity, builtin_record};
use muninn::search::caches::Caches;
use muninn::search::{DocEmbedder, EMBED_TEXT_VERSION, TEST_TINY};
/// A test process's vector caches by state directory: `Caches::shared(state)` is the one [`Caches`] of a state while
/// any test holds it (the hub holds its own, [`Caches::new`]).
mod shared_caches {
    use muninn::search::caches::{CacheSet, Caches};
    use std::path::Path;
    use std::sync::{Arc, LazyLock};

    static SET: LazyLock<CacheSet> = LazyLock::new(CacheSet::default);

    pub trait Shared {
        fn shared(state: &Path) -> Arc<Caches>;
    }

    impl Shared for Caches {
        fn shared(state: &Path) -> Arc<Caches> {
            SET.of(state)
        }
    }
}
use muninn::search::remote::{CHANGED_CERT, MemPins, RemoteSpec, RemoteVectors};
use muninn::search::sources::{FillOutcome, Item, Source, SourceChain, SourceKind};
use serde_json::{Value, json};
use shared_caches::Shared as _;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use stund::Instant;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const DIMS: usize = 8;

/// The chain's "now" (its backoff's clock, nothing here waits on it): the virtual origin, as `search_sources` has it.
fn t0() -> Instant {
    Instant::ORIGIN
}

/// A machine that serves: its state (cache, `embed-serve/`), TEI as its embedder, the server, and the first token.
struct Machine {
    /// The embedder reaches TEI through it.
    _gate: holl::gateway::Gate,
    _dir: TempDir,
    state: TempDir,
    tei: Server,
    id: Identity,
    cache: Arc<VectorCache>,
    running: Option<Running>,
    token: String,
    /// The spend rows of the embeds it served.
    spent: Arc<Spent>,
}

/// A spend ledger that keeps its rows.
#[derive(Default)]
struct Spent(Mutex<Vec<SpendRow>>);

impl Ledger for Spent {
    fn spent(&self, _job: &str) -> bifrost::engine::BoxFuture<'_, Result<f64, String>> {
        Box::pin(async { Ok(0.0) })
    }

    fn record(&self, row: SpendRow) -> bifrost::engine::BoxFuture<'_, ()> {
        saman::lock(&self.0).push(row);
        Box::pin(async {})
    }
}

impl Spent {
    fn rows(&self) -> Vec<SpendRow> {
        saman::lock(&self.0).clone()
    }
}

impl Machine {
    /// Serving on 127.0.0.1: PLAIN or TLS, NO_EMBED or not. The cache holds one chunk vector, under `chunk_key("held")`.
    async fn start(b: &saman::Blocking, plain: bool, no_embed: bool) -> Machine {
        Machine::start_with(b, plain, no_embed, &[]).await
    }

    /// [`start`](Self::start) whose TEI has the mock's flags EXTRA.
    async fn start_with(
        b: &saman::Blocking,
        plain: bool,
        no_embed: bool,
        extra: &[&str],
    ) -> Machine {
        let dir = tempfile::tempdir().unwrap();
        let tei_server = Server::start_with(b, dir.path(), extra);
        let g = gate(
            b,
            dir.path(),
            json!([tei(&format!("http://127.0.0.1:{}", tei_server.port))]),
        )
        .await;
        let e = g.embedders(&tei_chain()).unwrap().remove(0);
        let id = DocEmbedder::probe(&e).await.unwrap();
        let state = tempfile::tempdir().unwrap();
        let caches = Caches::shared(state.path());
        let cache = caches.get(&id).await.unwrap();
        cache
            .put(
                KeyKind::Chunk,
                DIMS as u32,
                &[(hrafn::chunk_key("held"), vec![0.25; DIMS])],
            )
            .await
            .unwrap();
        let spent = Arc::new(Spent::default());
        let serve = Arc::new(CacheServe::new(caches, vec![Arc::new(e)]).with_ledger(spent.clone()));
        let (running, token) = embed_serve::start(
            ServeSpec {
                listen: "127.0.0.1:0".parse().unwrap(),
                plain,
                no_embed,
                dir: state.path().join("embed-serve"),
            },
            serve,
        )
        .await
        .unwrap();
        Machine {
            _gate: g,
            _dir: dir,
            state,
            tei: tei_server,
            id,
            cache,
            running: Some(running),
            token: token.expect("the first start shows a token"),
            spent,
        }
    }

    fn running(&self) -> &Running {
        self.running.as_ref().unwrap()
    }

    fn addr(&self) -> SocketAddr {
        let url = self.running().url();
        url.rsplit("//").next().unwrap().parse().unwrap()
    }

    /// METHOD PATH with TOKEN (none: no header) and BODY, plain HTTP: the status and the body as JSON.
    async fn call(
        &self,
        method: &str,
        path: &str,
        token: Option<&str>,
        body: Option<Value>,
    ) -> (u16, Value) {
        let mut s = tokio::net::TcpStream::connect(self.addr()).await.unwrap();
        let body = body.map(|b| b.to_string()).unwrap_or_default();
        let auth = token.map_or_else(String::new, |t| format!("Authorization: Bearer {t}\r\n"));
        let req = format!(
            "{method} {path} HTTP/1.1\r\nHost: x\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        s.write_all(req.as_bytes()).await.unwrap();
        let mut out = Vec::new();
        s.read_to_end(&mut out).await.unwrap();
        let text = String::from_utf8_lossy(&out).into_owned();
        let status: u16 = text.split(' ').nth(1).unwrap().parse().unwrap();
        let (_, rest) = text.split_once("\r\n\r\n").unwrap();
        // a chunked body: its first chunk is the JSON
        let json_text = rest
            .find('{')
            .map(|i| &rest[i..rest.rfind('}').map_or(rest.len(), |j| j + 1)])
            .unwrap_or("null");
        (
            status,
            serde_json::from_str(json_text).unwrap_or(Value::Null),
        )
    }

    fn texts_tei_saw(&self, b2: &saman::Blocking) -> Vec<String> {
        self.tei
            .embeds(b2)
            .iter()
            .flat_map(|(_, b)| b["inputs"].as_array().cloned().unwrap_or_default())
            .map(|t| t.as_str().unwrap_or_default().to_owned())
            .collect()
    }
}

/// Pattern C. `/v1/info` names the fingerprints the cache and the embedder serve, that it embeds, and its limits.
#[test]
fn info_lists_fingerprints() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let m = Machine::start(b, true, false).await;
            let (status, info) = m.call("GET", "/v1/info", Some(&m.token), None).await;
            assert_eq!(status, 200, "{info}");
            assert_eq!(info["version"], 1);
            assert_eq!(info["embed"], true);
            assert_eq!(info["max_batch"], embed_serve::MAX_BATCH);
            let fps: Vec<&str> = info["fingerprints"]
                .as_array()
                .unwrap()
                .iter()
                .map(|f| f["hex"].as_str().unwrap())
                .collect();
            assert_eq!(fps, [m.id.fp.hex()], "{info}");
            assert_eq!(
                info["fingerprints"][0]["record"],
                serde_json::from_str::<Value>(&m.id.record.to_json()).unwrap()
            );
        })
    })
    .unwrap()
}

/// Pattern C. A lookup carries keys only and answers the stored rows unchanged; a key the cache lacks is not in the
/// answer, and nothing reaches the embedder.
#[test]
fn lookup_never_needs_text() {
    saman::entry(|b| saman::Executor::new(2).unwrap().drive(async move {
    let m = Machine::start(b, true, false).await;
    let (held, lacking) = (hrafn::chunk_key("held"), hrafn::chunk_key("not here"));
    let (status, a) = m
        .call(
            "POST",
            "/v1/lookup",
            Some(&m.token),
            Some(json!({"fingerprint": m.id.fp.hex(), "kind": "chunk", "keys": [key_hex(&held), key_hex(&lacking)]})),
        )
        .await;
    assert_eq!(status, 200, "{a}");
    let found = a["found"].as_object().unwrap();
    assert_eq!(found.len(), 1, "{a}");
    let row = embed_serve::quant_row(
        held,
        &serde_json::from_value(found[&key_hex(&held)].clone()).unwrap(),
    )
    .unwrap();
    assert_eq!(
        row,
        m.cache.get(KeyKind::Chunk, &[held]).await.unwrap()[0],
        "moved unchanged"
    );
    assert!(m.texts_tei_saw(b).is_empty(), "a lookup embedded something");
})).unwrap()
}

/// Pattern C (§12 security). An item whose key is not its text's is refused with 422 and the key, and nothing of the
/// request is embedded or written; a request whose keys are right is embedded and kept.
#[test]
fn embed_key_mismatch_is_refused() {
    saman::entry(|b| saman::Executor::new(2).unwrap().drive(async move {
    let m = Machine::start(b, true, false).await;
    let (a, lie) = (
        hrafn::chunk_key("alpha"),
        hrafn::chunk_key("someone else's"),
    );
    let body = json!({"fingerprint": m.id.fp.hex(), "kind": "chunk",
                      "items": [{"key": key_hex(&a), "text": "alpha"}, {"key": key_hex(&lie), "text": "poison"}]});
    let (status, answer) = m
        .call("POST", "/v1/embed", Some(&m.token), Some(body))
        .await;
    assert_eq!(status, 422, "{answer}");
    assert_eq!(
        answer,
        json!({"error": "key-mismatch", "key": key_hex(&lie)})
    );
    assert!(
        m.texts_tei_saw(b).is_empty(),
        "embedded: {:?}",
        m.texts_tei_saw(b)
    );
    assert_eq!(
        m.cache.has(KeyKind::Chunk, &[a, lie]).await.unwrap(),
        [false, false]
    );
    // a path key is its path text's
    let p = hrafn::path_text("src/a.rs");
    let body = json!({"fingerprint": m.id.fp.hex(), "kind": "path",
                      "items": [{"key": key_hex(&hrafn::path_key("src/a.rs")), "text": p}]});
    let (status, answer) = m
        .call("POST", "/v1/embed", Some(&m.token), Some(body))
        .await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(answer["vectors"].as_object().unwrap().len(), 1);
    assert_eq!(
        m.cache
            .has(KeyKind::Path, &[hrafn::path_key("src/a.rs")])
            .await
            .unwrap(),
        [true],
        "added to the cache"
    );
})).unwrap()
}

/// Pattern C. No token and a wrong token are both 401, on every path.
#[test]
fn no_token_is_401_wrong_token_is_401() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let m = Machine::start(b, true, false).await;
            let lookup = json!({"fingerprint": m.id.fp.hex(), "kind": "chunk", "keys": []});
            for (method, path, body) in [
                ("GET", "/v1/info", None),
                ("POST", "/v1/lookup", Some(lookup.clone())),
            ] {
                assert_eq!(
                    m.call(method, path, None, body.clone()).await.0,
                    401,
                    "{path}: no token"
                );
                let wrong = format!("{}x", &m.token[..m.token.len() - 1]);
                assert_eq!(
                    m.call(method, path, Some(&wrong), body.clone()).await.0,
                    401,
                    "{path}: wrong token"
                );
                assert_eq!(
                    m.call(method, path, Some(&m.token), body).await.0,
                    200,
                    "{path}: the token"
                );
            }
        })
    })
    .unwrap()
}

/// A `tracing` writer into a buffer.
#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        saman::lock(&self.0).extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Pattern C. A server that repeats the token in its `error` does not get it into the error, the source's reason or
/// the log. The server's other words stay.
#[test]
fn a_server_that_repeats_the_token_does_not_put_it_in_the_error_the_reason_or_the_log() {
    saman::block_on_current(async move {
        let logs = Captured::default();
        let sink = logs.clone();
        let subscriber = annall::daily::subscriber_to(move || sink.clone(), false);
        let _guard = tracing::dispatcher::set_default(&subscriber);
        let token = "tok-7f3a9c-repeated";
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", server.local_addr().unwrap());
        let mut record = builtin_record(&TEST_TINY, EMBED_TEXT_VERSION);
        record.model_id = "refused".into();
        let id = Identity::new(record, "refused");
        let info = json!({"version": embed_serve::VERSION, "embed": false, "max_batch": 8, "max_tokens": 512,
            "fingerprints": [{"hex": id.fp.hex(),
                "record": serde_json::from_str::<Value>(&id.record.to_json()).unwrap()}]});
        // every request: 401, the token in the words of the refusal. Only the second `/v1/info` is good: a source
        // without its identity is not asked for keys.
        let answers = async {
            let mut infos = 0;
            loop {
                let (mut s, _) = server.accept().await.unwrap();
                let mut seen = Vec::new();
                // the whole request, body included: a close with bytes unread resets the connection
                let whole = |seen: &[u8]| {
                    let Some(head) = seen.windows(4).position(|w| w == b"\r\n\r\n") else {
                        return false;
                    };
                    let text = String::from_utf8_lossy(&seen[..head]).to_ascii_lowercase();
                    let length: usize = text
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .map_or(0, |n| n.trim().parse().unwrap());
                    seen.len() >= head + 4 + length
                };
                while !whole(&seen) {
                    let mut part = [0u8; 1024];
                    let n = s.read(&mut part).await.unwrap();
                    assert!(n > 0, "the request broke off");
                    seen.extend_from_slice(&part[..n]);
                }
                infos += usize::from(seen.starts_with(b"GET /v1/info"));
                let (status, body) = if infos == 2 && seen.starts_with(b"GET /v1/info") {
                    ("200 OK", info.to_string())
                } else {
                    let body = format!(r#"{{"error":"the key {token} is not known here"}}"#);
                    ("401 Unauthorized", body)
                };
                let answer = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                s.write_all(answer.as_bytes()).await.unwrap();
                s.shutdown().await.unwrap();
            }
        };
        let asked = async {
            let remote = Arc::new(RemoteVectors::new(RemoteSpec {
                id: "desk".into(),
                url,
                token: Some(hulda::Secret::new(token.into())),
                trusted: false,
                pins: Arc::new(MemPins::default()),
                ledger: None,
            }));
            let error = remote.probe().await.unwrap_err().0;
            remote.probe().await.unwrap();
            let state = tempfile::tempdir().unwrap();
            let cache = Caches::shared(state.path()).get(&id).await.unwrap();
            let mut chain = SourceChain::new(id.fp, vec![remote as Arc<dyn Source>], sends());
            chain.fill(&cache, &items(&["a text"]), t0()).await;
            let status = chain.status();
            let desk = status.iter().find(|e| e.id == "desk").unwrap();
            (error, desk.why.clone().expect("a down source says why"))
        };
        let (error, reason) = tokio::select! {
            out = asked => out,
            () = answers => unreachable!("the server answers until the test ends"),
        };
        let log = String::from_utf8_lossy(&saman::lock(&logs.0)).into_owned();
        assert!(log.contains("is down"), "{log}");
        for (what, text) in [("error", &error), ("reason", &reason), ("log", &log)] {
            assert!(!text.contains(token), "the token is in the {what}: {text}");
            assert!(text.contains("is not known here"), "{what}: {text}");
        }
        assert!(error.contains("HTTP 401"), "{error}");
    })
}

/// Pattern C. Every request is logged (at trace and above, all captured), and no line holds the token, a wrong token
/// or a text. One thread: the server's tasks log to this test's subscriber.
#[test]
fn token_never_in_logs() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let logs = Captured::default();
            let sink = logs.clone();
            let subscriber = annall::daily::subscriber_to(move || sink.clone(), false);
            let _guard = tracing::dispatcher::set_default(&subscriber);
            let m = Machine::start(b, true, false).await;
            let wrong = "wrong-token-0123456789";
            let secret = "SECRET-TEXT-7f3a";
            m.call("GET", "/v1/info", Some(wrong), None).await;
            let body = json!({"fingerprint": m.id.fp.hex(), "kind": "chunk",
                      "items": [{"key": key_hex(&hrafn::chunk_key(secret)), "text": secret}]});
            let (status, _) = m
                .call("POST", "/v1/embed", Some(&m.token), Some(body))
                .await;
            assert_eq!(status, 200);
            let text = String::from_utf8_lossy(&saman::lock(&logs.0)).into_owned();
            assert!(
                text.contains("embed serve"),
                "the requests are logged: {text}"
            );
            for (what, s) in [
                ("the token", m.token.as_str()),
                ("a wrong token", wrong),
                ("a text", secret),
            ] {
                assert!(!text.contains(s), "{what} in the log:\n{text}");
            }
        })
    })
    .unwrap()
}

/// Pure (D). Plain HTTP only on loopback (the link is trusted by its pinned certificate or an SSH forward, never by an
/// address range); `start` refuses it elsewhere before binding and names the fix.
#[test]
fn plain_http_refused_on_a_public_address() {
    saman::block_on_current(async move {
        for (ip, ok) in [
            ("127.0.0.1", true),
            ("127.1.2.3", true),
            ("::1", true),
            ("::ffff:127.0.0.1", true),
            ("100.64.0.1", false),
            ("100.127.255.254", false),
            ("fd7a:115c:a1e0::5", false),
            ("100.128.0.1", false),
            ("100.63.255.255", false),
            ("192.168.1.10", false),
            ("10.0.0.5", false),
            ("8.8.8.8", false),
            ("0.0.0.0", false),
            ("fd7a:115c:a1e1::5", false),
        ] {
            assert_eq!(
                embed_serve::plain_allowed(ip.parse::<IpAddr>().unwrap()),
                ok,
                "{ip}"
            );
        }
        let state = tempfile::tempdir().unwrap();
        let serve = Arc::new(CacheServe::new(Caches::shared(state.path()), Vec::new()));
        let refused = embed_serve::start(
            ServeSpec {
                listen: "0.0.0.0:0".parse().unwrap(),
                plain: true,
                no_embed: false,
                dir: state.path().join("embed-serve"),
            },
            serve,
        )
        .await;
        let err = refused.err().expect("plain on 0.0.0.0 is refused");
        let text = err.to_string();
        assert!(text.contains("plain"), "{err}");
        assert!(
            text.contains("HTTPS") && text.contains("SSH forward"),
            "the refusal names the fix: {err}"
        );
        assert!(
            !text.to_lowercase().contains("tailscale"),
            "the refusal names one tool's network: {err}"
        );
        assert!(
            !eitri::fs::present_async(&state.path().join("embed-serve/token.sha256")).await,
            "refused before a token"
        );
    })
}

/// Pattern C. `--new-token`: the new token is shown once, the old one is refused from the next request, and only the
/// sha256 is kept (0600).
#[test]
fn new_token_revokes_old() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let m = Machine::start(b, true, false).await;
            let kept = m.state.path().join("embed-serve/token.sha256");
            let at_rest = eitri::fs::read_to_string_async(&kept).await.unwrap();
            assert!(!at_rest.contains(&m.token), "the token itself is kept");
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                eitri::fs::metadata_async(&kept)
                    .await
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
            let new = m.running().new_token_async().await.unwrap();
            assert_ne!(new, m.token);
            assert_eq!(
                m.call("GET", "/v1/info", Some(&m.token), None).await.0,
                401,
                "the old token"
            );
            assert_eq!(
                m.call("GET", "/v1/info", Some(&new), None).await.0,
                200,
                "the new one"
            );
        })
    })
    .unwrap()
}

/// Pattern C. `--no-embed`: `/v1/info` says so and `/v1/embed` is refused; lookups still answer.
#[test]
fn no_embed_flag_refuses_embed() {
    saman::entry(|b| saman::Executor::new(2).unwrap().drive(async move {
    let m = Machine::start(b, true, true).await;
    let (_, info) = m.call("GET", "/v1/info", Some(&m.token), None).await;
    assert_eq!(info["embed"], false, "{info}");
    let body = json!({"fingerprint": m.id.fp.hex(), "kind": "chunk",
                      "items": [{"key": key_hex(&hrafn::chunk_key("x")), "text": "x"}]});
    let (status, answer) = m
        .call("POST", "/v1/embed", Some(&m.token), Some(body))
        .await;
    assert_eq!(status, 403, "{answer}");
    assert_eq!(answer["error"], "no-embed");
    assert!(m.texts_tei_saw(b).is_empty());
    let lookup = json!({"fingerprint": m.id.fp.hex(), "kind": "chunk", "keys": [key_hex(&hrafn::chunk_key("held"))]});
    assert_eq!(
        m.call("POST", "/v1/lookup", Some(&m.token), Some(lookup))
            .await
            .0,
        200
    );
})).unwrap()
}

// ---- Task 23: the client source `vectors` against the server

fn client(m: &Machine, trusted: bool, pins: Arc<MemPins>) -> Arc<RemoteVectors> {
    client_counted(m, trusted, pins, None)
}

fn client_counted(
    m: &Machine,
    trusted: bool,
    pins: Arc<MemPins>,
    ledger: Option<Arc<Spent>>,
) -> Arc<RemoteVectors> {
    Arc::new(RemoteVectors::new(RemoteSpec {
        id: "desk".into(),
        url: m.running().url().to_owned(),
        token: Some(hulda::Secret::new(m.token.clone())),
        trusted,
        pins,
        ledger: ledger.map(|l| l as Arc<dyn Ledger>),
    }))
}

fn items(texts: &[&str]) -> Vec<Item> {
    texts
        .iter()
        .map(|t| (KeyKind::Chunk, hrafn::chunk_key(t), (*t).to_owned()))
        .collect()
}

/// Pattern C. A remote not marked trusted is a lookup source: the keys it holds are filled from it, the ones it lacks
/// stay missing, and no text reaches it (nor its embedder).
#[test]
fn untrusted_remote_gets_lookups_only() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let m = Machine::start(b, true, false).await;
            let remote = client(&m, false, Arc::default());
            assert_eq!(
                (remote.kind(), remote.may_send_text()),
                (SourceKind::Lookup, false)
            );
            let id = remote.probe().await.unwrap();
            assert_eq!(id.fp, m.id.fp, "its identity is the served fingerprint");
            let here = tempfile::tempdir().unwrap();
            let cache = Caches::shared(here.path()).get(&id).await.unwrap();
            let mut chain =
                SourceChain::new(id.fp, vec![remote.clone() as Arc<dyn Source>], sends());
            let out = chain.fill(&cache, &items(&["held", "missing"]), t0()).await;
            assert_eq!(
                out,
                FillOutcome::Filled {
                    n: 1,
                    from: "desk".into()
                }
            );
            assert_eq!(
                cache
                    .has(
                        KeyKind::Chunk,
                        &[hrafn::chunk_key("held"), hrafn::chunk_key("missing")]
                    )
                    .await
                    .unwrap(),
                [true, false]
            );
            assert!(
                m.texts_tei_saw(b).is_empty(),
                "text reached the remote: {:?}",
                m.texts_tei_saw(b)
            );
        })
    })
    .unwrap()
}

/// Pattern C. A trusted remote is asked for the keys first, then the ones it lacks go to it as texts.
#[test]
fn trusted_remote_gets_text_after_lookup_misses() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let m = Machine::start(b, true, false).await;
            let remote = client(&m, true, Arc::default());
            assert_eq!(
                (remote.kind(), remote.may_send_text()),
                (SourceKind::Embed, true)
            );
            let id = remote.probe().await.unwrap();
            let here = tempfile::tempdir().unwrap();
            let cache = Caches::shared(here.path()).get(&id).await.unwrap();
            let mut chain =
                SourceChain::new(id.fp, vec![remote.clone() as Arc<dyn Source>], sends());
            let out = chain
                .fill(&cache, &items(&["held", "fresh one"]), t0())
                .await;
            assert_eq!(
                out,
                FillOutcome::Filled {
                    n: 2,
                    from: "desk".into()
                }
            );
            assert_eq!(
                m.texts_tei_saw(b),
                ["fresh one"],
                "only the miss went as text"
            );
            assert_eq!(
                cache
                    .has(KeyKind::Chunk, &[hrafn::chunk_key("fresh one")])
                    .await
                    .unwrap(),
                [true]
            );
        })
    })
    .unwrap()
}

/// Pattern C. TLS: the certificate is pinned at the first answer; a server with another certificate under the same
/// provider is refused with the message that names the pin, and nothing is asked of it.
#[test]
fn pin_on_first_use_then_refuse_a_changed_cert() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let pins = Arc::new(MemPins::default());
            let first = Machine::start(b, false, false).await;
            assert!(first.running().url().starts_with("https://"));
            let remote = client(&first, false, pins.clone());
            remote.probe().await.unwrap();
            assert_eq!(
                saman::lock(&pins.0).as_deref(),
                first.running().cert_sha256(),
                "pinned on first use"
            );
            remote.probe().await.expect("the same certificate again");
            // another machine (another certificate) under the same provider
            let second = Machine::start(b, false, false).await;
            assert_ne!(
                first.running().cert_sha256(),
                second.running().cert_sha256()
            );
            let moved = client(&second, false, pins.clone());
            let err = moved
                .probe()
                .await
                .expect_err("a changed certificate is refused");
            assert!(err.0.contains(CHANGED_CERT), "{}", err.0);
            assert_eq!(
                saman::lock(&pins.0).as_deref(),
                first.running().cert_sha256(),
                "the pin stays"
            );
        })
    })
    .unwrap()
}

/// Pattern C (§10). On battery the local sources wait; a remote is not this machine's battery: a trusted one fills,
/// and the built-in model beside it is not asked.
#[test]
fn remote_not_gated_by_battery() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let m = Machine::start(b, true, false).await;
            let remote = client(&m, true, Arc::default());
            let id = remote.probe().await.unwrap();
            let here = tempfile::tempdir().unwrap();
            let cache = Caches::shared(here.path()).get(&id).await.unwrap();
            let mut chain =
                SourceChain::new(id.fp, vec![remote.clone() as Arc<dyn Source>], sends());
            chain.set_gates(true, false);
            assert!(chain.ready(t0()), "the battery holds no remote");
            let out = chain.fill(&cache, &items(&["on battery"]), t0()).await;
            assert_eq!(
                out,
                FillOutcome::Filled {
                    n: 1,
                    from: "desk".into()
                }
            );
            assert_eq!(chain.status()[1].state, "answering");
        })
    })
    .unwrap()
}

/// Pattern C (MP-9: embeds are spend, lookups are free). A trusted remote's fill of one held key and one text is one
/// spend row on each side: the client's under the provider id, the server's as `embed-serve`, both for the one text.
/// An untrusted remote's lookups, and a fill the remote holds whole, count nothing.
#[test]
fn served_and_trusted_remote_embeds_count_as_spend() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let m = Machine::start(b, true, false).await;
            let mine = Arc::new(Spent::default());
            // each fill into a cache of its own, so every key is missing here
            let fill = |remote: Arc<RemoteVectors>, texts: &'static [&'static str]| async move {
                let here = tempfile::tempdir().unwrap();
                let id = remote.probe().await.unwrap();
                let cache = Caches::shared(here.path()).get(&id).await.unwrap();
                let mut chain = SourceChain::new(id.fp, vec![remote as Arc<dyn Source>], sends());
                chain.fill(&cache, &items(texts), t0()).await
            };
            // lookups only: nothing counted
            let looked = fill(
                client_counted(&m, false, Arc::default(), Some(mine.clone())),
                &["held", "never sent"],
            )
            .await;
            assert!(
                matches!(looked, FillOutcome::Filled { n: 1, .. }),
                "{looked:?}"
            );
            let held = fill(
                client_counted(&m, true, Arc::default(), Some(mine.clone())),
                &["held"],
            )
            .await;
            assert!(matches!(held, FillOutcome::Filled { n: 1, .. }), "{held:?}");
            assert!(mine.rows().is_empty(), "{:?}", mine.rows());
            assert!(m.spent.rows().is_empty(), "{:?}", m.spent.rows());
            // a text sent: one row each side, for that text only
            let text = "sixteen bytes!!!";
            let sent = fill(
                client_counted(&m, true, Arc::default(), Some(mine.clone())),
                &["held", "sixteen bytes!!!"],
            )
            .await;
            assert!(matches!(sent, FillOutcome::Filled { n: 2, .. }), "{sent:?}");
            let label = m.id.record.model_id.clone();
            assert_eq!(
                mine.rows(),
                [embed_serve::spend_row("desk", "hrafn", &label, &[text])]
            );
            assert_eq!(
                m.spent.rows(),
                [embed_serve::spend_row(
                    "embed-serve",
                    "embed-serve",
                    &label,
                    &[text]
                )]
            );
            assert_eq!(mine.rows()[0].input, 4, "16 bytes, four to a token");
        })
    })
    .unwrap()
}

/// One text that the server's model refuses is that text's failure: the control text goes under its own key, so this
/// server answers it and is not taken for down.
#[test]
fn one_refused_text_does_not_mark_the_served_remote_down() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let m = Machine::start_with(b, true, false, &["--refuse", "broken"]).await;
            let remote = Arc::new(RemoteVectors::new(RemoteSpec {
                id: "desk".into(),
                url: m.running().url().to_owned(),
                token: Some(hulda::Secret::new(m.token.clone())),
                trusted: true,
                pins: Arc::new(MemPins::default()),
                ledger: None,
            }));
            remote.probe().await.unwrap();
            let state = tempfile::tempdir().unwrap();
            let cache = Caches::shared(state.path()).get(&m.id).await.unwrap();
            let mut chain = SourceChain::new(m.id.fp, vec![remote as Arc<dyn Source>], sends());
            let texts = items(&["a good text", "a broken text", "another good text"]);
            let out = chain.fill(&cache, &texts, t0()).await;
            assert!(
                matches!(out, FillOutcome::Filled { n: 2, .. }),
                "{out:?}: {:?}",
                chain.status()
            );
            assert!(chain.ready(t0()), "{:?}", chain.status());
            let skipped = chain.take_skipped();
            assert_eq!(skipped.len(), 1, "{skipped:?}");
            assert_eq!(skipped[0].1, hrafn::chunk_key("a broken text"));
        })
    })
    .unwrap()
}
