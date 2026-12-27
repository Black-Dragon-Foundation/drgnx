//! The LSP client of the `lsp-command` start kind: framing with its caps, answers and the messages around them, and every
//! way the server can fail (it goes quiet, it exits, it sends too much or nonsense). Over in-memory pipes; the clock is paused.
use super::client::{Client, Failure, MAX_FRAME, Owner, Registration, read_frame};
use super::notices::{Notice, Notices};
use super::ready::Rule;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::io::{AsyncWriteExt, BufReader, DuplexStream, duplex};

fn frame(v: &Value) -> Vec<u8> {
    let body = serde_json::to_vec(v).unwrap();
    let mut out = vor::frame::head(body.len(), &[]);
    out.extend(body);
    out
}

/// A client whose server end is `(read what the client sent, write what the server says)`.
fn pair() -> (std::sync::Arc<Client>, DuplexStream, DuplexStream) {
    let (client_out, server_in) = duplex(64 * 1024);
    let (server_out, client_in) = duplex(64 * 1024);
    (Client::new(client_in, client_out), server_in, server_out)
}

/// The next message the client sent.
async fn sent(server_in: &mut DuplexStream) -> Value {
    let mut r = BufReader::new(server_in);
    read_frame(&mut r, MAX_FRAME)
        .await
        .unwrap()
        .expect("a message")
}

#[test]
fn frames_read_whole_split_and_with_other_headers_and_a_clean_end_is_none() {
    saman::block_on_current(async move {
        let msg = json!({"jsonrpc": "2.0", "id": 1, "result": {"a": [1, 2, 3]}});
        let mut bytes = b"Content-Type: application/vscode-jsonrpc; charset=utf-8\r\n".to_vec();
        bytes.extend(frame(&msg));
        // a pipe of 7 bytes: the frame arrives in pieces
        let (mut w, r) = duplex(7);
        let feed = crate::clock::spawn("test:lsp-client", async move {
            w.write_all(&bytes).await.unwrap();
        });
        let mut r = BufReader::new(r);
        assert_eq!(read_frame(&mut r, MAX_FRAME).await.unwrap(), Some(msg));
        feed.await.unwrap();
        assert_eq!(read_frame(&mut r, MAX_FRAME).await.unwrap(), None);
    })
}

#[test]
fn an_oversized_a_malformed_or_a_cut_frame_is_a_named_failure_and_no_body_is_read_for_the_first() {
    saman::block_on_current(async move {
        let read = |bytes: Vec<u8>, max: usize| async move {
            let mut r = BufReader::new(std::io::Cursor::new(bytes));
            read_frame(&mut r, max).await
        };
        // the length alone is over the cap: refused before the body (there is none)
        let huge = vor::frame::head(MAX_FRAME + 1, &[]);
        assert_eq!(
            read(huge, MAX_FRAME).await,
            Err(Failure::TooLarge(MAX_FRAME + 1))
        );
        // a header block without end, over its cap
        let mut endless = b"X-Fill: ".to_vec();
        endless.extend(std::iter::repeat_n(b'a', 20_000));
        assert!(matches!(
            read(endless, MAX_FRAME).await,
            Err(Failure::TooLarge(_))
        ));
        // no Content-Length, a length that is no number, a body that is no JSON, input that ends inside the body
        assert!(matches!(
            read(b"X: 1\r\n\r\n{}".to_vec(), MAX_FRAME).await,
            Err(Failure::BadFrame(_))
        ));
        assert!(matches!(
            read(b"Content-Length: x\r\n\r\n".to_vec(), MAX_FRAME).await,
            Err(Failure::BadFrame(_))
        ));
        assert!(matches!(
            read(b"Content-Length: 4\r\n\r\nnope".to_vec(), MAX_FRAME).await,
            Err(Failure::BadFrame(_))
        ));
        assert!(matches!(
            read(b"Content-Length: 40\r\n\r\n{}".to_vec(), MAX_FRAME).await,
            Err(Failure::Closed(_))
        ));
        assert!(matches!(
            read(b"Content-Len".to_vec(), MAX_FRAME).await,
            Err(Failure::Closed(_))
        ));
    })
}

#[test]
fn a_request_is_answered_with_notifications_and_server_requests_around_it() {
    saman::block_on_paused(async move {
        let (client, mut server_in, mut server_out) = pair();
        let ask = crate::clock::spawn("test:lsp-client", {
            let c = client.clone();
            async move {
                c.request(
                    "workspace/executeCommand",
                    json!({"command": "x"}),
                    Duration::from_secs(5),
                )
                .await
            }
        });
        let req = sent(&mut server_in).await;
        assert_eq!(req["method"], "workspace/executeCommand");
        let id = req["id"].clone();
        // a notification, a request of the server's (answered null by the client), then the answer
        server_out.write_all(&frame(&json!({"jsonrpc": "2.0", "method": "window/logMessage", "params": {"message": "importing"}}))).await.unwrap();
        server_out
        .write_all(&frame(
            &json!({"jsonrpc": "2.0", "id": 77, "method": "workspace/configuration", "params": {}}),
        ))
        .await
        .unwrap();
        let reply = sent(&mut server_in).await;
        assert_eq!((&reply["id"], &reply["result"]), (&json!(77), &Value::Null));
        server_out
            .write_all(&frame(
                &json!({"jsonrpc": "2.0", "id": id, "result": 54321}),
            ))
            .await
            .unwrap();
        assert_eq!(ask.await.unwrap().unwrap(), json!(54321));
        assert_eq!(client.log_tail(), ["importing"]);
    })
}

#[test]
fn an_error_answer_a_silent_server_and_a_server_that_exits_each_end_the_request_with_a_name() {
    saman::block_on_paused(async move {
        // the server refuses
        let (client, mut server_in, mut server_out) = pair();
        let c = client.clone();
        let ask = crate::clock::spawn("test:lsp-client", async move {
            c.request("m", json!({}), Duration::from_secs(5)).await
        });
        let id = sent(&mut server_in).await["id"].clone();
        server_out
        .write_all(&frame(&json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "no such command"}})))
        .await
        .unwrap();
        assert_eq!(
            ask.await.unwrap(),
            Err(Failure::Server {
                code: -32601,
                message: "no such command".into()
            })
        );
        // the server never answers: the deadline, with the method's name
        let r = client
            .request(
                "vscode.java.startDebugSession",
                json!({}),
                Duration::from_secs(30),
            )
            .await;
        assert_eq!(
            r,
            Err(Failure::Deadline {
                what: "vscode.java.startDebugSession".into(),
                secs: 30
            })
        );
        // the server exits while a request waits: every waiting request fails at once, later ones at once too
        let c = client.clone();
        let waiting = crate::clock::spawn("test:lsp-client", async move {
            c.request("initialize", json!({}), Duration::from_secs(60))
                .await
        });
        sent(&mut server_in).await; // the abandoned request above, then this one
        drop(server_out);
        let got = waiting.await.unwrap();
        assert!(matches!(got, Err(Failure::Closed(_))), "{got:?}");
        assert!(matches!(
            client
                .request("again", json!({}), Duration::from_secs(1))
                .await,
            Err(Failure::Closed(_))
        ));
    })
}

#[test]
fn an_oversized_frame_in_the_middle_fails_the_waiting_request_without_reading_it() {
    saman::block_on_paused(async move {
        let (client, mut server_in, mut server_out) = pair();
        let c = client.clone();
        let ask = crate::clock::spawn("test:lsp-client", async move {
            c.request("m", json!({}), Duration::from_secs(60)).await
        });
        sent(&mut server_in).await;
        server_out
            .write_all(&vor::frame::head(MAX_FRAME + 5, &[]))
            .await
            .unwrap();
        assert_eq!(ask.await.unwrap(), Err(Failure::TooLarge(MAX_FRAME + 5)));
    })
}

/// Ready by `language/status`, as the debugger's server says it.
fn status_rule() -> Rule {
    Rule::Notification {
        method: "language/status".into(),
        field: "type".into(),
        ready: vec![json!("ServiceReady"), json!("Started")],
        failed: None,
    }
}

#[test]
fn ready_comes_from_language_status_and_fails_when_the_server_ends_or_never_says_it() {
    saman::block_on_paused(async move {
        let (client, _server_in, mut server_out) = pair();
        let c = client.clone();
        let waiting = crate::clock::spawn("test:lsp-client", async move {
            c.wait_ready(&status_rule(), Duration::from_secs(120)).await
        });
        server_out
        .write_all(&frame(&json!({"jsonrpc": "2.0", "method": "language/status", "params": {"type": "Starting", "message": "x"}})))
        .await
        .unwrap();
        server_out
        .write_all(&frame(&json!({"jsonrpc": "2.0", "method": "language/status", "params": {"type": "ServiceReady", "message": "ServiceReady"}})))
        .await
        .unwrap();
        waiting.await.unwrap().unwrap();
        // never ready: the deadline names the start
        let (client, _server_in, _keep) = pair();
        assert_eq!(
            client
                .wait_ready(&status_rule(), Duration::from_secs(120))
                .await,
            Err(Failure::Deadline {
                what: "the start (ServiceReady)".into(),
                secs: 120
            })
        );
        // the server ends before it is ready
        let (client, _server_in, server_out) = pair();
        let c = client.clone();
        let waiting = crate::clock::spawn("test:lsp-client", async move {
            c.wait_ready(&status_rule(), Duration::from_secs(120)).await
        });
        drop(server_out);
        assert!(matches!(waiting.await.unwrap(), Err(Failure::Closed(_))));
    })
}

// ---- a client with an owner: the server's requests and notices ----

/// A client with an owner, the reader of what it sends and the server's output.
fn owned(
    settings: Value,
    size: usize,
) -> (
    std::sync::Arc<Client>,
    std::sync::Arc<Notices>,
    BufReader<DuplexStream>,
    DuplexStream,
) {
    let (client_out, server_in) = duplex(64 * 1024);
    let (server_out, client_in) = duplex(64 * 1024);
    let notices = Notices::new(size);
    let owner = Owner {
        settings,
        notices: notices.clone(),
    };
    let client = Client::with(client_in, client_out, owner);
    (client, notices, BufReader::new(server_in), server_out)
}

/// The next message the client sent, or `None` when it sends none (the paused clock passes the bound at once).
async fn heard(r: &mut BufReader<DuplexStream>) -> Option<Value> {
    crate::clock::timeout(Duration::from_secs(5), read_frame(r, MAX_FRAME))
        .await
        .ok()?
        .ok()?
}

async fn say(server_out: &mut DuplexStream, v: Value) {
    server_out.write_all(&frame(&v)).await.unwrap();
}

/// The server asks METHOD with PARAMS: the client's answer.
async fn asked(
    server_out: &mut DuplexStream,
    sent: &mut BufReader<DuplexStream>,
    method: &str,
    params: Value,
) -> Value {
    say(
        server_out,
        json!({"jsonrpc": "2.0", "id": 7, "method": method, "params": params}),
    )
    .await;
    let answer = heard(sent).await.expect("an answer");
    assert_eq!(answer["id"], 7);
    answer
}

#[test]
fn a_configuration_request_gets_one_answer_for_each_item() {
    saman::block_on_paused(async move {
        let settings = json!({"python": {"analysis": {"level": "basic"}}, "tool.name": {"a": 1}});
        let (_client, _notices, mut sent, mut server_out) = owned(settings.clone(), 8);
        let items = json!({"items": [
            {"section": "python.analysis"},
            {"section": "tool.name"},
            {"section": "absent"},
            {"scopeUri": "file:///w/a.py"},
        ]});
        let answer = asked(&mut server_out, &mut sent, "workspace/configuration", items).await;
        assert_eq!(
            answer["result"],
            json!([{"level": "basic"}, {"a": 1}, null, settings])
        );
    })
}

#[test]
fn an_apply_edit_request_is_refused_and_no_file_changes() {
    let file = tempfile::NamedTempFile::new().unwrap();
    std::io::Write::write_all(&mut file.as_file(), b"before").unwrap();
    let uri = format!("file://{}", file.path().display());
    saman::block_on_paused(async move {
        let (_client, _notices, mut sent, mut server_out) = owned(json!({}), 8);
        let edit = json!({"edit": {"changes": {uri: [{
            "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 6}},
            "newText": "after",
        }]}}});
        for method in ["workspace/applyEdit", "x/unknown"] {
            let answer = asked(&mut server_out, &mut sent, method, edit.clone()).await;
            assert_eq!(answer["error"]["code"], -32601, "{method}: {answer}");
            assert!(answer.get("result").is_none(), "{method}: {answer}");
        }
        // a request that asks for nothing but a yes
        let token = json!({"token": 1});
        let answer = asked(
            &mut server_out,
            &mut sent,
            "window/workDoneProgress/create",
            token,
        )
        .await;
        assert_eq!(answer.get("result"), Some(&Value::Null), "{answer}");
    });
    let mut text = String::new();
    std::io::Read::read_to_string(&mut file.reopen().unwrap(), &mut text).unwrap();
    assert_eq!(text, "before");
}

#[test]
fn a_registration_is_kept_and_taken_back() {
    saman::block_on_paused(async move {
        let (client, _notices, mut sent, mut server_out) = owned(json!({}), 8);
        let diagnostics = Registration {
            id: "1".into(),
            method: "textDocument/diagnostic".into(),
            options: json!({"interFileDependencies": true}),
        };
        let folders = Registration {
            id: "2".into(),
            method: "workspace/didChangeWorkspaceFolders".into(),
            options: Value::Null,
        };
        let params = json!({"registrations": [
            {"id": "1", "method": "textDocument/diagnostic", "registerOptions": {"interFileDependencies": true}},
            {"id": "2", "method": "workspace/didChangeWorkspaceFolders"},
        ]});
        asked(
            &mut server_out,
            &mut sent,
            "client/registerCapability",
            params,
        )
        .await;
        assert_eq!(client.registrations(), [diagnostics, folders.clone()]);
        // the protocol spells the key this way
        let params =
            json!({"unregisterations": [{"id": "1", "method": "textDocument/diagnostic"}]});
        asked(
            &mut server_out,
            &mut sent,
            "client/unregisterCapability",
            params,
        )
        .await;
        assert_eq!(client.registrations(), [folders]);
    })
}

#[test]
fn a_status_is_not_lost_when_the_queue_is_full_of_progress() {
    saman::block_on_paused(async move {
        let (_client, notices, mut sent, mut server_out) = owned(json!({}), 4);
        let note = |method: &str, params: Value| json!({"jsonrpc": "2.0", "method": method, "params": params});
        let progress =
            |kind: &str| note("$/progress", json!({"token": 1, "value": {"kind": kind}}));
        let log = note("window/logMessage", json!({"message": "working"}));
        let diagnostics = |uri: &str, version: u32| {
            note(
                "textDocument/publishDiagnostics",
                json!({"uri": uri, "version": version, "diagnostics": []}),
            )
        };
        say(&mut server_out, progress("begin")).await;
        for _ in 0..20 {
            say(&mut server_out, progress("report")).await;
            say(&mut server_out, log.clone()).await;
        }
        let status = note("x/status", json!({"quiescent": false}));
        say(&mut server_out, status).await;
        say(&mut server_out, progress("end")).await;
        say(&mut server_out, diagnostics("file:///a", 1)).await;
        say(&mut server_out, diagnostics("file:///b", 1)).await;
        say(&mut server_out, diagnostics("file:///a", 2)).await;
        for _ in 0..20 {
            say(&mut server_out, log.clone()).await;
        }
        // the answer says that the reader read all of the above without a wait for the owner
        asked(
            &mut server_out,
            &mut sent,
            "window/workDoneProgress/create",
            json!({}),
        )
        .await;
        let kept: Vec<Notice> = std::iter::from_fn(|| notices.take()).collect();
        let named = |method: &str| kept.iter().filter(|n| n.method == method).count();
        assert_eq!(named("x/status"), 1, "{kept:?}");
        let kinds: Vec<&str> = kept
            .iter()
            .filter_map(|n| n.params.pointer("/value/kind")?.as_str())
            .collect();
        assert_eq!(kinds, ["begin", "end"]);
        let files: Vec<(&str, u64)> = kept
            .iter()
            .filter_map(|n| {
                let uri = n.params.get("uri")?.as_str()?;
                Some((uri, n.params.get("version")?.as_u64()?))
            })
            .collect();
        assert_eq!(files, [("file:///b", 1), ("file:///a", 2)]);
        assert!(named("window/logMessage") <= 1, "{kept:?}");
        // the end of the server ends the queue
        drop(server_out);
        let last = crate::clock::timeout(Duration::from_secs(5), notices.next()).await;
        assert!(matches!(last, Ok(None)), "{last:?}");
    })
}

#[test]
fn a_cancelled_call_ends_and_its_late_answer_is_dropped() {
    saman::block_on_paused(async move {
        let (client, _notices, mut sent, mut server_out) = owned(json!({}), 8);
        let call = client
            .call("textDocument/references", json!({}))
            .await
            .unwrap();
        let id = call.id();
        assert_eq!(heard(&mut sent).await.expect("the request")["id"], id);
        client.cancel(id);
        let cancel = heard(&mut sent).await.expect("a cancel");
        assert_eq!(
            (&cancel["method"], &cancel["params"]["id"]),
            (&json!("$/cancelRequest"), &json!(id))
        );
        assert_eq!(
            client.answer(call, Duration::from_secs(30)).await,
            Err(Failure::Cancelled)
        );
        // the late answer reaches nobody, and the next call gets its own
        let late = json!({"jsonrpc": "2.0", "id": id, "result": "late"});
        say(&mut server_out, late).await;
        let next = client.call("textDocument/hover", json!({})).await.unwrap();
        let own = json!({"jsonrpc": "2.0", "id": next.id(), "result": "own"});
        say(&mut server_out, own).await;
        assert_eq!(
            client.answer(next, Duration::from_secs(30)).await,
            Ok(json!("own"))
        );
    })
}

#[test]
fn a_call_over_its_limit_cancels_its_request() {
    saman::block_on_paused(async move {
        let (client, _notices, mut sent, _server_out) = owned(json!({}), 8);
        let got = client
            .request("textDocument/hover", json!({}), Duration::from_secs(30))
            .await;
        assert!(matches!(got, Err(Failure::Deadline { .. })), "{got:?}");
        let id = heard(&mut sent).await.expect("the request")["id"].clone();
        let cancel = heard(&mut sent).await.expect("a cancel");
        assert_eq!(
            (&cancel["method"], &cancel["params"]["id"]),
            (&json!("$/cancelRequest"), &id)
        );
    })
}
