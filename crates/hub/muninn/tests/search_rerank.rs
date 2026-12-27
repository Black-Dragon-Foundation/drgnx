//! The reranking client (`muninn::search::rerank::LlamaRerank`) against a stand-in for `llama-server --reranking`:
//! its `POST /v1/rerank` answers each document's `relevance_score` by `index`, best first. The model and the engine are
//! the user's to start; this holds the request and the reading of the answer.

use hrafn::rerank::{Reranker, check_installable};
use muninn::search::rerank::LlamaRerank;
use muninn::search::send::{Gate, NotOfFiles};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// The texts of these tests are no project's files.
fn gate() -> Gate {
    Gate::not_of_files(NotOfFiles::Eval)
}

/// A server on a free port that answers every request with STATUS and BODY, and sends the request bodies it got to the
/// channel.
async fn serve(status: u16, body: Value) -> (u16, tokio::sync::mpsc::UnboundedReceiver<Value>) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    saman::spawn("rerank-host", async move {
        while let Ok((mut s, _)) = l.accept().await {
            let mut raw = Vec::new();
            let mut buf = [0u8; 4096];
            loop {
                let n = s.read(&mut buf).await.unwrap_or(0);
                raw.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&raw).into_owned();
                if let Some(at) = text.find("\r\n\r\n") {
                    let want: usize = text[..at]
                        .lines()
                        .find_map(|l| l.strip_prefix("Content-Length: "))
                        .and_then(|n| n.trim().parse().ok())
                        .unwrap_or(0);
                    if raw.len() >= at + 4 + want || n == 0 {
                        let sent: Value =
                            serde_json::from_str(&text[at + 4..]).unwrap_or(Value::Null);
                        annall::done(tx.send(sent), "search_rerank");
                        break;
                    }
                } else if n == 0 {
                    break;
                }
            }
            let out = body.to_string();
            let reply = format!(
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{out}",
                out.len()
            );
            annall::done(s.write_all(reply.as_bytes()).await, "search_rerank");
            annall::done(s.shutdown().await, "search_rerank");
        }
    })
    .detach("the host lives as long as the test");
    (port, rx)
}

fn docs() -> Vec<String> {
    ["first", "second", "third"].map(String::from).to_vec()
}

/// The request names the question and every document; the scores come back by `index`, whatever order the engine lists
/// them in.
#[test]
fn the_scores_come_back_in_the_documents_order() {
    saman::block_on_current(async {
        let (port, mut seen) = serve(
            200,
            json!({"results": [
                {"index": 2, "relevance_score": 0.9},
                {"index": 0, "relevance_score": 0.5},
                {"index": 1, "relevance_score": -1.5},
            ]}),
        )
        .await;
        let scores = LlamaRerank::new(port, gate())
            .score("how do I sort", &docs())
            .await
            .unwrap();
        assert_eq!(scores, [0.5, -1.5, 0.9]);
        let sent = seen.recv().await.unwrap();
        assert_eq!(sent["query"], "how do I sort");
        assert_eq!(sent["documents"], json!(["first", "second", "third"]));
    })
}

/// An engine that errors, answers other than scores, or leaves a document out is a failure the caller sees, not a
/// guess; and one that scores every pair alike is refused by the install's check.
#[test]
fn an_answer_that_is_not_one_score_a_document_is_an_error() {
    saman::block_on_current(async {
        let (port, _seen) = serve(500, json!({"error": "no rerank template"})).await;
        let e = LlamaRerank::new(port, gate())
            .score("q", &docs())
            .await
            .unwrap_err();
        assert!(e.to_string().contains("answered 500"), "{e}");
        let (port, _seen) = serve(
            200,
            json!({"results": [{"index": 0, "relevance_score": 1.0}]}),
        )
        .await;
        let e = LlamaRerank::new(port, gate())
            .score("q", &docs())
            .await
            .unwrap_err();
        assert!(e.to_string().contains("no score for document 1"), "{e}");
        let (port, _seen) = serve(200, json!({"results": "none"})).await;
        assert!(
            LlamaRerank::new(port, gate())
                .score("q", &docs())
                .await
                .is_err()
        );
        // a model whose file lacks its template scores every pair near zero
        let flat: Vec<Value> = (0..3)
            .map(|i| json!({"index": i, "relevance_score": 0.0001}))
            .collect();
        let (port, _seen) = serve(200, json!({"results": flat})).await;
        let refused = check_installable(&LlamaRerank::new(port, gate()))
            .await
            .unwrap_err();
        assert!(refused.to_string().contains("rerank template"), "{refused}");
    })
}

/// The eval takes the two policies it measures as switches: `--no-centre` (sign bits around zero) and `--rerank-port`
/// (a reranking server whose scores reorder the top 30); without them it runs the defaults, centred and not reranked.
#[test]
fn the_eval_run_takes_the_centring_and_reranker_switches() {
    use muninn::eval_cli::{EvalCommand, parse};
    let args = |a: &[&str]| a.iter().map(std::ffi::OsString::from).collect::<Vec<_>>();
    let both = parse(args(&["run", "/p", "--no-centre", "--rerank-port", "8081"]));
    assert!(both.is_ok(), "{both:?}");
    match both.unwrap() {
        EvalCommand::Run {
            no_centre,
            rerank_port,
            ..
        } => assert_eq!((no_centre, rerank_port), (true, Some(8081))),
        other => panic!("{other:?}"),
    }
    match parse(args(&["run", "/p"])).unwrap() {
        EvalCommand::Run {
            no_centre,
            rerank_port,
            ..
        } => assert_eq!((no_centre, rerank_port), (false, None)),
        other => panic!("{other:?}"),
    }
    assert!(parse(args(&["run", "/p", "--rerank-port", "nope"])).is_err());
}
