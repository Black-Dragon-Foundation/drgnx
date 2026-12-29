//! `muninn::search::send`: a request that carries text asks its gate when it is ready to go out, not only when it was
//! asked for. Here the deny-list moves between a vector server's lookup and its texts, and before a rerank.

use hrafn::KeyKind;
use hrafn::rerank::Reranker;
use hrafn_embed::fingerprint::{FingerprintRecord, Identity, Pooling};
use muninn::search::remote::{MemPins, RemoteSpec, RemoteVectors};
use muninn::search::rerank::LlamaRerank;
use muninn::search::send::Gate;
use muninn::search::sources::{Sends, Source};
use norn::deny::{DenyList, SharedDeny};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const DIMS: u32 = 4;

fn record() -> FingerprintRecord {
    FingerprintRecord {
        model_id: "mock/model".into(),
        weights_sha256: "00".repeat(32),
        quant: "Q8_0".into(),
        pooling: Pooling::Last,
        normalized: true,
        dims: DIMS,
        max_tokens: 512,
        doc_prefix: String::new(),
        query_template: "{query}".into(),
        embed_text_version: 3,
    }
}

/// A list that moves when told to, and the gate of a project that holds to the list before.
fn project() -> (SharedDeny, Gate) {
    let deny = SharedDeny::empty();
    let gate = Gate::of_project(Arc::new(Sends::new(deny.clone(), deny.held().now())));
    (deny, gate)
}

/// A list that says something else than the one of [`project`]: that of a user with a `~/org` folder of its own. A list
/// that says the same is no move ([`SharedDeny::set`]).
fn another_list() -> Arc<DenyList> {
    let home = tempfile::tempdir().unwrap();
    saman::entry(|b| Arc::new(DenyList::load(b, home.path(), home.path()))).unwrap()
}

fn moves(deny: &SharedDeny, to: &Arc<DenyList>) {
    deny.set(to.clone());
}

/// A server on a free port that answers as SAY does for a request's path, and keeps each path it got.
async fn serve(say: impl Fn(&str) -> Value + Send + 'static) -> (u16, Arc<Mutex<Vec<String>>>) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let paths = Arc::new(Mutex::new(Vec::new()));
    let got = paths.clone();
    saman::spawn("send-host", async move {
        while let Ok((mut s, _)) = l.accept().await {
            let mut raw = Vec::new();
            let mut buf = [0u8; 4096];
            let path = loop {
                let n = s.read(&mut buf).await.unwrap_or(0);
                raw.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&raw).into_owned();
                if let Some(at) = text.find("\r\n\r\n") {
                    let want: usize = text[..at]
                        .lines()
                        .filter_map(|l| l.split_once(':'))
                        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                        .and_then(|(_, n)| n.trim().parse().ok())
                        .unwrap_or(0);
                    if raw.len() >= at + 4 + want || n == 0 {
                        break text.split(' ').nth(1).map(str::to_owned);
                    }
                } else if n == 0 {
                    break None;
                }
            };
            // a connection that was closed with no request is none
            let Some(path) = path else { continue };
            saman::lock(&got).push(path.clone());
            let out = say(&path).to_string();
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{out}",
                out.len()
            );
            annall::done(s.write_all(reply.as_bytes()).await, "search_send");
            annall::done(s.shutdown().await, "search_send");
        }
    })
    .detach("the host lives as long as the test");
    (port, paths)
}

/// The list moves while the vector server answers the lookup: the texts it lacks do not follow.
#[test]
fn a_list_that_moves_during_a_lookup_stops_the_texts() {
    let other = another_list();
    saman::block_on_current(async {
        let (deny, gate) = project();
        let identity = Identity::new(record(), "mock/model");
        let info = json!({
            "version": muninn::embed_serve::VERSION,
            "fingerprints": [{
                "hex": identity.fp.hex(),
                "record": serde_json::from_str::<Value>(&record().to_json()).unwrap(),
            }],
            "embed": true,
            "max_batch": 8,
            "max_tokens": 512,
        });
        let (port, paths) = serve(move |path| match path {
            "/v1/lookup" => {
                moves(&deny, &other);
                json!({"found": {}})
            }
            "/v1/info" => info.clone(),
            _ => json!({"vectors": {}}),
        })
        .await;
        let remote = RemoteVectors::new(RemoteSpec {
            id: "far".into(),
            url: format!("http://127.0.0.1:{port}"),
            token: None,
            trusted: true,
            pins: Arc::new(MemPins::default()),
            ledger: None,
        });
        remote.probe().await.unwrap();
        let text = "a secret chunk".to_owned();
        let items = [(KeyKind::Chunk, hrafn::chunk_key(&text), text)];
        let got = remote.embed(&items, false, &gate).await;
        assert_eq!(*saman::lock(&paths), ["/v1/info", "/v1/lookup"]);
        assert!(got.is_err(), "{got:?}");
    })
}

/// The list moved since the candidates were read: they are not sent to be ranked.
#[test]
fn a_rerank_asks_before_it_sends_its_candidates() {
    let other = another_list();
    saman::block_on_current(async {
        let (deny, gate) = project();
        let (port, paths) =
            serve(|_| json!({"results": [{"index": 0, "relevance_score": 1.0}]})).await;
        moves(&deny, &other);
        let docs = vec!["a secret chunk".to_string()];
        let got = LlamaRerank::new(port, gate).score("q", &docs).await;
        assert_eq!(*saman::lock(&paths), Vec::<String>::new());
        assert!(got.is_err(), "{got:?}");
    })
}
