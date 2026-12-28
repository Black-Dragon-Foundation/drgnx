//! The LSP client of the `lsp-command` start kind: framing with its caps, answers and the messages around them, and every
//! way the server can fail (it goes quiet, it exits, it sends too much or nonsense). Over in-memory pipes; the clock is paused.
use super::client::{
    Client, Failure, Limits, MAX_FRAME, Owner, Registration, Status, read_frame, section,
};
use super::notices::{Heard, Notice, Notices};
use super::ready::{Readiness, Rule};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::io::{AsyncWriteExt, BufReader, DuplexStream, duplex};
use tokio::sync::watch;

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
    (
        Client::new(client_in, client_out, status_rule()),
        server_in,
        server_out,
    )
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
            c.wait_first_ready(Duration::from_secs(120)).await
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
            client.wait_first_ready(Duration::from_secs(120)).await,
            Err(Failure::Deadline {
                what: "the start (ServiceReady)".into(),
                secs: 120
            })
        );
        // the server ends before it is ready
        let (client, _server_in, server_out) = pair();
        let c = client.clone();
        let waiting = crate::clock::spawn("test:lsp-client", async move {
            c.wait_first_ready(Duration::from_secs(120)).await
        });
        drop(server_out);
        assert!(matches!(waiting.await.unwrap(), Err(Failure::Closed(_))));
    })
}

// ---- a client with an owner: the server's requests and notices ----

/// A client with an owner, its notices, the reader of what it sends and the server's output.
type Owned = (
    std::sync::Arc<Client>,
    Notices,
    BufReader<DuplexStream>,
    DuplexStream,
);

fn owner(settings: Value, limits: Limits) -> Owner {
    Owner {
        rule: status_rule(),
        settings: Box::new(move |name, _scope| section(&settings, name)),
        limits,
    }
}

/// An owner's client over pipes; the one that it writes to holds PIPE bytes.
fn owned_by(owner: Owner, pipe: usize) -> Owned {
    let (client_out, server_in) = duplex(pipe);
    let (server_out, client_in) = duplex(64 * 1024);
    let (client, notices) = Client::with(client_in, client_out, owner);
    (client, notices, BufReader::new(server_in), server_out)
}

fn owned(limits: Limits) -> Owned {
    owned_by(owner(json!({}), limits), 64 * 1024)
}

/// The next message the client sent. A client that sends none fails the test as WHAT (the paused clock passes the bound
/// at once).
async fn heard(r: &mut BufReader<DuplexStream>, what: &str) -> Value {
    crate::clock::timeout(Duration::from_secs(5), read_frame(r, MAX_FRAME))
        .await
        .expect(what)
        .expect(what)
        .expect(what)
}

async fn say(server_out: &mut DuplexStream, v: Value) {
    server_out.write_all(&frame(&v)).await.unwrap();
}

fn note(method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "method": method, "params": params})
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
    let answer = heard(sent, "an answer").await;
    assert_eq!(answer["id"], 7);
    answer
}

/// All that waits for the owner.
fn taken(notices: &mut Notices) -> Vec<Heard> {
    std::iter::from_fn(|| notices.take()).collect()
}

fn methods(heard: &[Heard]) -> Vec<&str> {
    heard
        .iter()
        .filter_map(|h| match h {
            Heard::Notice(Notice { method, .. }) => Some(method.as_str()),
            Heard::DiagnosticsLost => None,
        })
        .collect()
}

#[test]
fn a_configuration_request_gets_one_answer_for_each_item() {
    saman::block_on_paused(async move {
        let settings = json!({"python": {"analysis": {"level": "basic"}}, "tool.name": {"a": 1}});
        let all = settings.clone();
        let owner = Owner {
            rule: status_rule(),
            settings: Box::new(move |name, scope| match scope {
                Some(scope) => json!({"of": scope}),
                None => section(&all, name),
            }),
            limits: Limits::default(),
        };
        let (_client, _notices, mut sent, mut server_out) = owned_by(owner, 64 * 1024);
        let items = json!({"items": [
            {"section": "python.analysis"},
            {"section": "tool.name"},
            {"section": "absent"},
            {"scopeUri": "file:///w/a.py"},
            {},
        ]});
        let answer = asked(&mut server_out, &mut sent, "workspace/configuration", items).await;
        assert_eq!(
            answer["result"],
            json!([{"level": "basic"}, {"a": 1}, null, {"of": "file:///w/a.py"}, settings])
        );
    })
}

#[test]
fn an_apply_edit_request_and_an_unknown_one_get_an_error_answer() {
    saman::block_on_paused(async move {
        let (_client, _notices, mut sent, mut server_out) = owned(Limits::default());
        for method in ["workspace/applyEdit", "x/unknown"] {
            let answer = asked(&mut server_out, &mut sent, method, json!({})).await;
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
    })
}

#[test]
fn a_registration_is_kept_and_taken_back() {
    saman::block_on_paused(async move {
        let (client, _notices, mut sent, mut server_out) = owned(Limits::default());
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
        let limits = Limits {
            notices: 4,
            ..Limits::default()
        };
        let (_client, mut notices, mut sent, mut server_out) = owned(limits);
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
        let kept: Vec<Notice> = taken(&mut notices)
            .into_iter()
            .filter_map(|h| match h {
                Heard::Notice(n) => Some(n),
                Heard::DiagnosticsLost => None,
            })
            .collect();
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
        let (client, _notices, mut sent, mut server_out) = owned(Limits::default());
        let call = client.call("textDocument/references", json!({})).unwrap();
        let id = call.id();
        assert_eq!(heard(&mut sent, "the request").await["id"], id);
        client.cancel(id);
        let cancel = heard(&mut sent, "a cancel").await;
        assert_eq!(
            (&cancel["method"], &cancel["params"]["id"]),
            (&json!("$/cancelRequest"), &json!(id))
        );
        assert_eq!(
            call.answer(Duration::from_secs(30)).await,
            Err(Failure::Cancelled)
        );
        // the late answer reaches nobody, and the next call gets its own
        let late = json!({"jsonrpc": "2.0", "id": id, "result": "late"});
        say(&mut server_out, late).await;
        let next = client.call("textDocument/hover", json!({})).unwrap();
        let own = json!({"jsonrpc": "2.0", "id": next.id(), "result": "own"});
        say(&mut server_out, own).await;
        assert_eq!(next.answer(Duration::from_secs(30)).await, Ok(json!("own")));
    })
}

#[test]
fn a_call_over_its_limit_cancels_its_request() {
    saman::block_on_paused(async move {
        let (client, _notices, mut sent, _server_out) = owned(Limits::default());
        let got = client
            .request("textDocument/hover", json!({}), Duration::from_secs(30))
            .await;
        assert!(matches!(got, Err(Failure::Deadline { .. })), "{got:?}");
        let id = heard(&mut sent, "the request").await["id"].clone();
        let cancel = heard(&mut sent, "a cancel").await;
        assert_eq!(
            (&cancel["method"], &cancel["params"]["id"]),
            (&json!("$/cancelRequest"), &id)
        );
    })
}

#[test]
fn a_dropped_call_cancels_its_request_for_an_owner_only() {
    saman::block_on_paused(async move {
        let (client, _notices, mut sent, _server_out) = owned(Limits::default());
        // the caller's own limit drops the future long before the call's
        let call = client.request("textDocument/hover", json!({}), Duration::from_secs(60));
        let got = crate::clock::timeout(Duration::from_secs(1), call).await;
        assert!(got.is_err(), "{got:?}");
        let id = heard(&mut sent, "the request").await["id"].clone();
        let cancel = heard(&mut sent, "a cancel").await;
        assert_eq!(
            (&cancel["method"], &cancel["params"]["id"]),
            (&json!("$/cancelRequest"), &id)
        );
        // the debugger's client says nothing
        let (client, mut server_in, _server_out) = pair();
        let mut sent = BufReader::new(&mut server_in);
        drop(client.call("m", json!({})).unwrap());
        client
            .notify("n", json!({}), Duration::from_secs(5))
            .await
            .unwrap();
        for method in ["m", "n"] {
            let message = read_frame(&mut sent, MAX_FRAME).await.unwrap().unwrap();
            assert_eq!(message["method"], method);
        }
    })
}

#[test]
fn an_error_that_is_null_is_no_error() {
    saman::block_on_paused(async move {
        let (client, _notices, mut sent, mut server_out) = owned(Limits::default());
        let call = client.call("m", json!({})).unwrap();
        let id = heard(&mut sent, "the request").await["id"].clone();
        let answer = json!({"jsonrpc": "2.0", "id": id, "result": 5, "error": null});
        say(&mut server_out, answer).await;
        assert_eq!(call.answer(Duration::from_secs(5)).await, Ok(json!(5)));
    })
}

#[test]
fn a_server_that_reads_nothing_costs_a_call_and_a_notice_their_limit() {
    saman::block_on_paused(async move {
        let (client, mut notices, _unread, mut server_out) =
            owned_by(owner(json!({}), Limits::default()), 16);
        let long = json!({"text": "x".repeat(100)});
        let limit = Duration::from_secs(30);
        let bound = Duration::from_secs(300);
        let call = crate::clock::timeout(bound, client.request("m", long.clone(), limit)).await;
        assert!(
            matches!(call, Ok(Err(Failure::Deadline { .. }))),
            "{call:?}"
        );
        let notice = crate::clock::timeout(bound, client.notify("n", long, limit)).await;
        assert!(
            matches!(notice, Ok(Err(Failure::Deadline { .. }))),
            "{notice:?}"
        );
        // the reader goes on while the writer is stuck
        let request =
            json!({"jsonrpc": "2.0", "id": 1, "method": "workspace/configuration", "params": {}});
        say(&mut server_out, request).await;
        say(&mut server_out, note("x/after", json!({}))).await;
        let next = crate::clock::timeout(Duration::from_secs(5), notices.next()).await;
        assert!(
            matches!(&next, Ok(Some(Heard::Notice(n))) if n.method == "x/after"),
            "{next:?}"
        );
    })
}

#[test]
fn a_server_that_reads_too_little_loses_the_connection() {
    saman::block_on_paused(async move {
        let limits = Limits {
            outgoing_bytes: 300,
            ..Limits::default()
        };
        let (client, mut notices, _unread, _server_out) = owned_by(owner(json!({}), limits), 16);
        let long = json!({"text": "x".repeat(100)});
        let mut last = Ok(());
        for _ in 0..4 {
            last = client
                .notify("n", long.clone(), Duration::from_secs(1))
                .await;
        }
        assert!(matches!(last, Err(Failure::Closed(_))), "{last:?}");
        assert!(matches!(client.ended(), Some(Failure::Closed(_))));
        let end = crate::clock::timeout(Duration::from_secs(5), notices.next()).await;
        assert!(matches!(end, Ok(None)), "{end:?}");
    })
}

#[test]
fn a_configuration_and_a_registration_have_their_limits() {
    saman::block_on_paused(async move {
        let limits = Limits {
            registrations: 2,
            registration_bytes: 200,
            configuration_items: 2,
            configuration_bytes: 100,
            ..Limits::default()
        };
        let settings = json!({"small": 1, "large": "x".repeat(200)});
        let (client, _notices, mut sent, mut server_out) =
            owned_by(owner(settings, limits), 64 * 1024);
        for (items, refused) in [
            (json!([{"section": "small"}, {"section": "small"}]), false),
            (json!([{"section": "small"}, {}, {}]), true),
            (json!([{"section": "large"}]), true),
        ] {
            let params = json!({"items": items});
            let answer = asked(
                &mut server_out,
                &mut sent,
                "workspace/configuration",
                params,
            )
            .await;
            assert_eq!(answer["error"]["code"] == -32602, refused, "{answer}");
        }
        let params = json!({"registrations": [
            {"id": "big", "method": "m", "registerOptions": "x".repeat(300)},
            {"id": "1", "method": "m"},
            {"id": "2", "method": "m"},
            {"id": "3", "method": "m"},
        ]});
        asked(
            &mut server_out,
            &mut sent,
            "client/registerCapability",
            params,
        )
        .await;
        let ids: Vec<String> = client.registrations().into_iter().map(|r| r.id).collect();
        assert_eq!(ids, ["1", "2"]);
    })
}

#[test]
fn a_flood_of_notices_ends_the_connection() {
    saman::block_on_paused(async move {
        let limits = Limits {
            notice_bytes: 1000,
            ..Limits::default()
        };
        let (client, mut notices, _sent, mut server_out) = owned(limits);
        // few in number, many in bytes, and none that may be dropped
        for _ in 0..3 {
            say(
                &mut server_out,
                note("x/status", json!({"text": "x".repeat(400)})),
            )
            .await;
        }
        let mut kept = 0;
        let end = crate::clock::timeout(Duration::from_secs(5), async {
            while notices.next().await.is_some() {
                kept += 1;
            }
        })
        .await;
        assert!(end.is_ok(), "the connection did not end");
        assert!(kept <= 2, "{kept}");
        assert!(matches!(client.ended(), Some(Failure::Closed(_))));
    })
}

#[test]
fn a_flood_of_diagnostics_is_dropped_and_said() {
    saman::block_on_paused(async move {
        let limits = Limits {
            diagnostic_bytes: 400,
            ..Limits::default()
        };
        let (client, mut notices, mut sent, mut server_out) = owned(limits);
        for n in 0..20 {
            let params = json!({"uri": format!("file:///{n}"), "diagnostics": []});
            say(
                &mut server_out,
                note("textDocument/publishDiagnostics", params),
            )
            .await;
        }
        asked(
            &mut server_out,
            &mut sent,
            "window/workDoneProgress/create",
            json!({}),
        )
        .await;
        let kept = taken(&mut notices);
        assert_eq!(kept.first(), Some(&Heard::DiagnosticsLost), "{kept:?}");
        assert!((2..=5).contains(&kept.len()), "{kept:?}");
        assert_eq!(client.ended(), None);
    })
}

#[test]
fn the_owner_hears_a_refresh_and_a_change_of_registrations() {
    saman::block_on_paused(async move {
        let (_client, mut notices, mut sent, mut server_out) = owned(Limits::default());
        for method in [
            "workspace/diagnostic/refresh",
            "workspace/diagnostic/refresh",
            "workspace/semanticTokens/refresh",
            "client/registerCapability",
            "client/unregisterCapability",
        ] {
            let answer = asked(&mut server_out, &mut sent, method, json!({})).await;
            assert_eq!(answer.get("result"), Some(&Value::Null), "{answer}");
        }
        assert_eq!(
            methods(&taken(&mut notices)),
            [
                "workspace/diagnostic/refresh",
                "workspace/semanticTokens/refresh",
                "client/registerCapability",
                "client/unregisterCapability",
            ]
        );
    })
}

/// Waits, at most 5 s, until the status says READINESS.
async fn until(status: &mut watch::Receiver<Status>, readiness: Readiness) {
    let wait = status.wait_for(|s| s.readiness == readiness);
    let got = crate::clock::timeout(Duration::from_secs(5), wait).await;
    assert!(matches!(got, Ok(Ok(_))), "not {readiness:?}");
}

#[test]
fn a_server_that_works_again_is_waited_for_again() {
    saman::block_on_paused(async move {
        let (client, _notices, _sent, mut server_out) = owned(Limits::default());
        let mut status = client.status();
        let word = |word: &str| note("language/status", json!({"type": word}));
        let proved = Readiness::Ready { proved: true };
        say(&mut server_out, word("ServiceReady")).await;
        until(&mut status, proved.clone()).await;
        say(&mut server_out, word("Building")).await;
        until(&mut status, Readiness::Loading).await;
        let again = client.wait_ready(Duration::from_secs(5)).await;
        assert!(matches!(again, Err(Failure::Deadline { .. })), "{again:?}");
        // the debugger's wait needs the start only
        client
            .wait_first_ready(Duration::from_secs(5))
            .await
            .unwrap();
        say(&mut server_out, word("ServiceReady")).await;
        assert_eq!(client.wait_ready(Duration::from_secs(5)).await, Ok(proved));
    })
}
