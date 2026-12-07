//! test-pattern: real socket (a stub hub on a private temp folder; the clock is virtual, so no test waits for a timer).
//!
//! The stub is the hub's side of the wire as `ratatoskr::client`'s tests have it: a challenge line, a checked `hello`, and
//! answers by method name. What it receives (apart from `hello`) goes to `seen`, in order.

use erindi::{CloseReason, Delivery, DialFailure, Hub, Opts, State};
use runstav::methods::bus::Heads;
use runstav::proof;
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use stund::Manual;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;
use tokio::sync::mpsc;

/// What a test tells the stub's current connection.
enum Ctl {
    /// One whole line, sent as it is.
    Push(String),
    /// Close the connection.
    Drop,
    /// These bytes, then close (no newline of its own).
    Raw(Vec<u8>),
}

struct Stub {
    _dir: tempfile::TempDir,
    socket: PathBuf,
    seen: mpsc::UnboundedReceiver<Value>,
    ctl: mpsc::UnboundedSender<Ctl>,
    conns: Arc<AtomicUsize>,
    _task: saman::Task<()>,
}

impl Stub {
    /// A stub hub; with BAD_PROOF its `hello` answer carries a proof of another cap.
    fn start(bad_proof: bool) -> Stub {
        let dir = tempfile::tempdir().unwrap();
        let hub_dir = dir.path().join("drgnx");
        std::fs::create_dir(&hub_dir).unwrap();
        std::fs::set_permissions(&hub_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let socket = hub_dir.join("hub-x.sock");
        let cap = "ab".repeat(32);
        eitri::fs::write(hub_dir.join("hub-x.cap"), &cap).unwrap();
        let listener = UnixListener::bind(&socket).unwrap();
        let (seen_tx, seen) = mpsc::unbounded_channel();
        let (ctl, ctl_rx) = mpsc::unbounded_channel();
        let conns = Arc::new(AtomicUsize::new(0));
        let task = saman::spawn(
            "stub:hub",
            serve(listener, cap, bad_proof, seen_tx, ctl_rx, conns.clone()),
        );
        Stub {
            _dir: dir,
            socket,
            seen,
            ctl,
            conns,
            _task: task,
        }
    }

    /// The next request the stub received (waiting for it).
    async fn next(&mut self) -> Value {
        self.seen.recv().await.expect("the stub ended")
    }

    fn push(&self, v: Value) {
        self.ctl.send(Ctl::Push(v.to_string())).unwrap();
    }
}

async fn serve(
    listener: UnixListener,
    cap: String,
    bad_proof: bool,
    seen: mpsc::UnboundedSender<Value>,
    mut ctl: mpsc::UnboundedReceiver<Ctl>,
    conns: Arc<AtomicUsize>,
) {
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        conns.fetch_add(1, Ordering::SeqCst);
        let (r, mut w) = stream.into_split();
        let (ltx, mut lrx) = mpsc::unbounded_channel::<String>();
        let _reader = saman::spawn("stub:read", async move {
            let mut lines = BufReader::new(r).lines();
            while let Ok(Some(l)) = lines.next_line().await {
                if ltx.send(l).is_err() {
                    break;
                }
            }
        });
        let hub_nonce = "c".repeat(32);
        let challenge = json!({"event": "challenge", "data": {"nonce": hub_nonce}});
        w.write_all(format!("{challenge}\n").as_bytes())
            .await
            .unwrap();
        loop {
            tokio::select! {
                line = lrx.recv() => {
                    let Some(line) = line else { break };
                    let v: Value = serde_json::from_str(&line).unwrap();
                    let id = v["id"].clone();
                    let method = v["method"].as_str().unwrap_or_default().to_owned();
                    let out = if method == "hello" {
                        let theirs = v["params"]["nonce"].as_str().unwrap().to_owned();
                        let client_ok = v["params"]["proof"].as_str()
                            == Some(&proof::hmac_hex(
                                cap.as_bytes(),
                                &format!("drgnx-hub client {hub_nonce} {theirs}"),
                            ));
                        let key = if bad_proof { "00".repeat(32) } else { cap.clone() };
                        let p = proof::hmac_hex(
                            key.as_bytes(),
                            &format!("drgnx-hub hub {theirs} {hub_nonce}"),
                        );
                        if client_ok {
                            json!({"id": id, "result": {"proto": 1, "proto_min": 1, "class": "user", "methods": [], "proof": p}})
                        } else {
                            json!({"id": id, "error": {"code": "refused", "message": "bad proof"}})
                        }
                    } else {
                        seen.send(v.clone()).unwrap();
                        match method.as_str() {
                            "hang" => continue,
                            "fail" => json!({"id": id, "error": {"code": "not-found", "message": "no such thing"}}),
                            "bus/heads" => json!({"id": id, "result": {"heads": []}}),
                            "extra" => json!({"id": id, "result": {"heads": [], "extra": 1}}),
                            "noisy" => {
                                w.write_all(b"this is not json\n").await.unwrap();
                                json!({"id": id, "result": {"echo": "noisy"}})
                            }
                            _ => json!({"id": id, "result": {"echo": method}}),
                        }
                    };
                    w.write_all(format!("{out}\n").as_bytes()).await.unwrap();
                }
                c = ctl.recv() => match c {
                    Some(Ctl::Push(l)) => w.write_all(format!("{l}\n").as_bytes()).await.unwrap(),
                    Some(Ctl::Raw(b)) => {
                        w.write_all(&b).await.unwrap();
                        break;
                    }
                    Some(Ctl::Drop) => break,
                    None => return,
                },
            }
        }
    }
}

fn opts() -> Opts {
    Opts {
        stuck: Duration::from_secs(5),
        ..Opts::default()
    }
}

fn open(stub: &Stub, opts: Opts) -> Hub {
    Hub::open_at(
        stub.socket.clone(),
        opts,
        &saman::Handle::current().unwrap(),
    )
}

async fn until(hub: &Hub, what: &str, f: impl Fn(&State) -> bool) {
    skuld::wait_until_async(what, 30, || async { f(&hub.state()).then_some(()) }).await;
}

async fn ready(hub: &Hub) {
    until(hub, "the link ready", State::is_ready).await;
}

fn method(v: &Value) -> &str {
    v["method"].as_str().unwrap()
}

type Echo = serde_json::Map<String, Value>;

const LONG: Duration = Duration::from_secs(30);

/// Each test is an async body run to its end on a current-thread runtime (`saman::block_on_current`), the clock of its
/// thread virtual.
macro_rules! tests {
    ($(async fn $name:ident() $body:block)*) => {
        $(
            #[test]
            fn $name() {
                saman::block_on_current(async $body)
            }
        )*
    };
}

tests! {
async fn queued_calls_go_in_order_after_hello_keys_only_when_proven() {
    let clock = Manual::default();
    let _on = clock.on_this_thread();
    let mut stub = Stub::start(false);
    let hub = open(&stub, opts());
    // queued at once, before the hello can have been answered
    let a = hub.call::<_, Echo>("one", &json!({}), LONG);
    let b = hub.call::<_, Echo>("two", &json!({}), LONG);
    let c = hub.call::<_, Echo>("three", &json!({}), LONG);
    assert_eq!(a.await.unwrap()["echo"], "one");
    assert_eq!(b.await.unwrap()["echo"], "two");
    assert_eq!(c.await.unwrap()["echo"], "three");
    assert!(hub.state().is_ready());
    let order: Vec<String> = vec![
        method(&stub.next().await).to_owned(),
        method(&stub.next().await).to_owned(),
        method(&stub.next().await).to_owned(),
    ];
    assert_eq!(order, ["one", "two", "three"]);
}

async fn a_wrong_hub_proof_gets_no_keys() {
    let clock = Manual::default();
    let _on = clock.on_this_thread();
    let mut stub = Stub::start(true);
    let hub = open(&stub, opts());
    let queued = hub.call::<_, Echo>("secret", &json!({"key": "k"}), LONG);
    until(&hub, "the proof refused", |s| {
        s.failure() == Some(DialFailure::ProofMismatch)
    })
    .await;
    assert!(
        stub.seen.try_recv().is_err(),
        "nothing but the hello went to a hub that did not prove the cap"
    );
    hub.stop();
    let e = queued.await.unwrap_err();
    assert_eq!(e.kind(), villa::Kind::Unavailable, "{e}");
    assert!(matches!(
        hub.state(),
        State::Closed {
            why: CloseReason::ByUser
        }
    ));
}

async fn a_call_ends_once_by_its_deadline_and_a_disconnect_ends_the_rest() {
    let clock = Manual::default();
    let _on = clock.on_this_thread();
    let mut stub = Stub::start(false);
    let hub = open(&stub, opts());
    ready(&hub).await;
    let slow = hub.call::<_, Echo>("hang", &json!({}), Duration::from_secs(5));
    let lost = hub.call::<_, Echo>("hang", &json!({}), LONG);
    stub.next().await;
    stub.next().await;
    skuld::wait_until_async("the deadline timer", 30, || async {
        (clock.sleepers() >= 1).then_some(())
    })
    .await;
    clock.advance(Duration::from_secs(5));
    let e = slow.await.unwrap_err();
    assert_eq!(e.kind(), villa::Kind::Timeout, "{e}");
    // the link is still up: a timed-out call does not end the connection
    assert!(hub.state().is_ready());
    stub.ctl.send(Ctl::Drop).unwrap();
    let e = lost.await.unwrap_err();
    assert_eq!(e.kind(), villa::Kind::Unavailable, "{e}");
    until(&hub, "the loss seen", |s| {
        s.failure() == Some(DialFailure::Eof)
    })
    .await;
}

async fn one_bad_message_keeps_the_rest() {
    let clock = Manual::default();
    let _on = clock.on_this_thread();
    let stub = Stub::start(false);
    let hub = open(&stub, opts());
    let r = hub
        .call::<_, Echo>("noisy", &json!({}), LONG)
        .await
        .unwrap();
    assert_eq!(r["echo"], "noisy");
    let again = hub
        .call::<_, Echo>("after", &json!({}), LONG)
        .await
        .unwrap();
    assert_eq!(again["echo"], "after");
}

async fn eof_without_newline() {
    let clock = Manual::default();
    let _on = clock.on_this_thread();
    let mut stub = Stub::start(false);
    let hub = open(&stub, opts());
    ready(&hub).await;
    let call = hub.call::<_, Echo>("hang", &json!({}), LONG);
    let sent = stub.next().await;
    let last = json!({"id": sent["id"], "result": {"echo": "last"}}).to_string();
    stub.ctl.send(Ctl::Raw(last.into_bytes())).unwrap();
    assert_eq!(call.await.unwrap()["echo"], "last");
    until(&hub, "the end seen", |s| {
        s.failure() == Some(DialFailure::Eof)
    })
    .await;
}

async fn an_answer_decodes_into_runstav_types_and_an_unknown_key_is_a_typed_error() {
    let clock = Manual::default();
    let _on = clock.on_this_thread();
    let stub = Stub::start(false);
    let hub = open(&stub, opts());
    let heads: Heads = hub.call("bus/heads", &json!({}), LONG).await.unwrap();
    assert!(heads.heads.is_empty());
    let e = hub
        .call::<_, Heads>("extra", &json!({}), LONG)
        .await
        .unwrap_err();
    assert_eq!(e.kind(), villa::Kind::Internal, "{e}");
    let e = hub
        .call::<_, Heads>("fail", &json!({}), LONG)
        .await
        .unwrap_err();
    assert_eq!(e.kind(), villa::Kind::NotFound, "{e}");
    assert_eq!(e.message(), "no such thing");
}

async fn a_full_queue_refuses_at_the_caller_and_never_blocks() {
    let clock = Manual::default();
    let _on = clock.on_this_thread();
    // no hub at all: nothing is sent, so the queue only fills
    let dir = tempfile::tempdir().unwrap();
    let hub = Hub::open_at(
        dir.path().join("none.sock"),
        Opts {
            queue_cap: 1_000,
            ..opts()
        },
        &saman::Handle::current().unwrap(),
    );
    let big = json!({"blob": "x".repeat(600)});
    let _first = hub.call::<_, Echo>("big", &big, LONG);
    // this call is made on the test's own thread and returns a future; the refusal is already decided
    let second = hub.call::<_, Echo>("big", &big, LONG);
    let e = second.await.unwrap_err();
    assert_eq!(e.kind(), villa::Kind::Refused, "{e}");
}

async fn a_redial_resubscribes_from_the_kept_cursors_before_any_call() {
    let clock = Manual::default();
    let _on = clock.on_this_thread();
    let mut stub = Stub::start(false);
    let hub = open(&stub, opts());
    let mut rx = hub.follow(&["settings"]);
    let sub = stub.next().await;
    assert_eq!(method(&sub), "bus/subscribe");
    assert_eq!(sub["params"]["cursors"][0]["store"], "settings");
    assert_eq!(sub["params"]["cursors"][0]["instance_id"], "");
    stub.push(json!({"event": "bus/resync", "data": {
        "store": "settings", "reason": "instance_changed",
        "head": {"store": "settings", "instance_id": "i1", "version": 5}}}));
    stub.push(json!({"event": "bus/change", "data": {
        "store": "settings", "instance_id": "i1", "version": 6,
        "delta": {"kind": "settings", "keys": ["zoom"]}}}));
    assert!(matches!(rx.recv().await, Some(Delivery::Resync(_))));
    let Some(Delivery::Change(c)) = rx.recv().await else {
        panic!("a change was expected");
    };
    assert_eq!(c.version, 6);
    // the connection drops; a call is queued while the link is down
    stub.ctl.send(Ctl::Drop).unwrap();
    until(&hub, "the loss seen", |s| {
        matches!(s, State::Backoff { .. })
    })
    .await;
    let after = hub.call::<_, Echo>("after", &json!({}), LONG);
    skuld::wait_until_async("the backoff timer", 30, || async {
        (clock.sleepers() >= 1).then_some(())
    })
    .await;
    clock.advance(Duration::from_secs(1));
    let sub = stub.next().await;
    assert_eq!(method(&sub), "bus/subscribe", "the subscription goes first");
    let cursor = &sub["params"]["cursors"][0];
    assert_eq!(cursor["instance_id"], "i1");
    assert_eq!(cursor["version"], 6);
    assert_eq!(method(&stub.next().await), "after");
    assert_eq!(after.await.unwrap()["echo"], "after");
    assert_eq!(stub.conns.load(Ordering::SeqCst), 2);
}

async fn an_idle_connection_wakes_zero_times() {
    let clock = Manual::default();
    let _on = clock.on_this_thread();
    let mut stub = Stub::start(false);
    let hub = open(&stub, opts());
    let one = hub.call::<_, Echo>("one", &json!({}), LONG);
    one.await.unwrap();
    stub.next().await;
    // the call ended: nothing is in the table, so no timer waits on this clock
    skuld::window(
        Duration::from_millis(100),
        "a quiet link makes no timer of its own",
    );
    assert_eq!(clock.sleepers(), 0, "an idle connection waits on no timer");
    assert!(hub.state().is_ready());
}

async fn no_hub_runs_ensure_once_and_never_delays_the_first_frame() {
    let clock = Manual::default();
    let _on = clock.on_this_thread();
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("ensure.log");
    let bin = dir.path().join("ratatoskr");
    eitri::fs::write(
        &bin,
        format!("#!/bin/sh\necho \"$1\" >> '{}'\n", log.display()),
    )
    .unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    let hub = Hub::open_at(
        dir.path().join("none.sock"),
        Opts {
            ensure: Some(bin),
            ..opts()
        },
        &saman::Handle::current().unwrap(),
    );
    // `open` returned with the link dialling: it waited for nothing
    assert!(matches!(
        hub.state(),
        State::Connecting { .. } | State::Backoff { .. }
    ));
    let first = skuld::wait_until_async("the first failed dial", 30, || async {
        match hub.state() {
            State::Backoff { retry_at, .. } => Some(retry_at),
            _ => None,
        }
    })
    .await;
    let text = skuld::wait_until_async("ensure ran", 30, || async {
        eitri::fs::read_to_string(&log)
            .ok()
            .filter(|t| !t.is_empty())
    })
    .await;
    assert_eq!(text, "ensure\n");
    // a second failed dial runs nothing more
    skuld::wait_until_async("the backoff timer", 30, || async {
        (clock.sleepers() >= 1).then_some(())
    })
    .await;
    clock.advance(Duration::from_secs(1));
    skuld::wait_until_async("the second failed dial", 30, || async {
        match hub.state() {
            State::Backoff { retry_at, .. } if retry_at != first => Some(()),
            _ => None,
        }
    })
    .await;
    assert_eq!(eitri::fs::read_to_string(&log).unwrap(), "ensure\n");
}
}
