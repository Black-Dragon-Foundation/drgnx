//! test-pattern: real socket (a stub hub on a private temp folder; the clock is virtual, so no test waits for a timer).
//!
//! The stub is the hub's side of the wire (`erindi::stub`): a challenge line, a checked `hello`, and answers by method
//! name. What it receives (apart from `hello`) it hands to the test, in order.

use erindi::stub::Stub;
use erindi::{Arrived, CloseReason, Delivery, DialFailure, Directed, Hub, Opts, State, StoreId};
use runstav::methods::bus::Heads;
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;
use stund::Manual;

fn opts() -> Opts {
    Opts {
        stuck: Duration::from_secs(5),
        ..Opts::default()
    }
}

fn open(stub: &Stub, opts: Opts) -> Hub {
    Hub::open_at(stub.socket(), opts, &saman::Handle::current().unwrap())
}

async fn until(hub: &Hub, what: &str, f: impl Fn(&State) -> bool) {
    skuld::wait_until_async(what, 30, || async { f(&hub.state()).then_some(()) }).await;
}

async fn ready(hub: &Hub) {
    until(hub, "the link ready", State::is_ready).await;
}

/// Drives the link to its give-up on the virtual clock: each backoff's timer is advanced to its end.
async fn give_up(hub: &Hub, clock: &Manual) {
    let mut seen: Option<State> = None;
    loop {
        until(hub, "a new backoff or the end", |s| {
            matches!(s, State::Backoff { .. } | State::GaveUp { .. }) && Some(s) != seen.as_ref()
        })
        .await;
        let now = hub.state();
        match &now {
            State::Backoff { retry_at, .. } => {
                skuld::wait_until_async("the backoff timer", 30, || async {
                    (clock.sleepers() >= 1).then_some(())
                })
                .await;
                clock.advance(*retry_at - stund::Instant::now());
            }
            State::GaveUp { .. } => return,
            other => panic!("{other:?}"),
        }
        seen = Some(now);
    }
}

/// The socket of a hub that is not there yet: its own folder is not made either.
fn later_socket(dir: &std::path::Path) -> std::path::PathBuf {
    dir.join("drgnx").join("hub-x.sock")
}

/// TEXT as the file at PATH, written on the `FS` class.
async fn write_file(path: std::path::PathBuf, text: String) {
    saman::blocking::FS
        .run("test:write", move |b| eitri::fs::write(b, path, text))
        .await
        .unwrap()
        .unwrap();
}

/// The text of the file at PATH, read on the `FS` class.
async fn read_file(path: std::path::PathBuf) -> std::io::Result<String> {
    saman::blocking::FS
        .run("test:read", move |b| eitri::fs::read_to_string(b, path))
        .await
        .unwrap()
}

fn method(v: &Value) -> &str {
    v["method"].as_str().unwrap()
}

/// The next request of the editor channel, within 5 s (a request that never comes fails the row).
async fn next_directed(rx: &mut tokio::sync::mpsc::Receiver<Arrived>) -> Arrived {
    let rx = std::cell::RefCell::new(rx);
    skuld::wait_until_async("a request of the editor channel", 5, || async {
        rx.borrow_mut().try_recv().ok()
    })
    .await
}

/// Waits (within 5 s) until the stub has the editor's `subscribe`; the stub writes its answer before it takes anything
/// else, so a request that the stub pushes after this one comes after the answer on the wire.
async fn subscribed(stub: &mut Stub) {
    let stub = std::cell::RefCell::new(stub);
    skuld::wait_until_async("the editor's subscribe", 5, || async {
        while let Some(v) = stub.borrow_mut().try_next_any() {
            if v["method"] == "subscribe" {
                return Some(());
            }
        }
        None
    })
    .await;
}

/// The stub's next request of any kind, which must be METHOD.
async fn expect(stub: &mut Stub, want: &str) {
    // bounded: a link that never gets this far fails the test on an assertion in seconds, not on a hang
    let stub = std::cell::RefCell::new(stub);
    let got = skuld::wait_until_async(want, 5, || async { stub.borrow_mut().try_next_any() }).await;
    assert_eq!(method(&got), want, "{got}");
}

/// A bus change of `settings` at VERSION of instance INSTANCE, as the hub pushes it.
fn settings_change(instance: &str, version: u64) -> Value {
    json!({"event": "bus/change", "data": {
        "store": "settings", "instance_id": instance, "version": version,
        "delta": {"kind": "settings", "keys": ["zoom"]}}})
}

/// A bus resync of `settings` to the head (INSTANCE, VERSION).
fn settings_resync(instance: &str, version: u64) -> Value {
    json!({"event": "bus/resync", "data": {
        "store": "settings", "reason": "instance_changed",
        "head": {"store": "settings", "instance_id": instance, "version": version}}})
}

/// A request of the editor feed that the link does not know by name.
fn marker(n: u64) -> Value {
    json!({"event": "agents-attention", "data": {"n": n}})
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
    let mut stub = Stub::start(false).await;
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

async fn a_call_too_large_for_the_wire_is_refused_and_the_link_stays() {
    // Catches: one long paste closes the connection, and each call of the editor that waits is lost with it
    let stub = Stub::start(false).await;
    let hub = open(&stub, opts());
    ready(&hub).await;
    let big = json!({ "text": "x".repeat(runstav::line::MAX_CLIENT_LINE) });
    let refused = hub.call::<_, Echo>("term/paste", &big, LONG).await;
    assert_eq!(refused.map_err(|e| e.kind()), Err(villa::Kind::Refused));
    let next = hub.call::<_, Echo>("next", &json!({}), LONG).await.unwrap();
    assert_eq!(next["echo"], "next");
    assert_eq!(stub.connections(), 1);
}

async fn with_no_hub_the_link_wakes_on_a_capped_timer_and_then_on_nothing() {
    // the idle editor on a machine whose hub is stopped: every wake is a redial's timer, the delays double to the cap of
    // 30 s, and when 600 s were waited the link gives up and waits on no timer at all (virtual time, no real wait)
    let clock = Manual::default();
    let _on = clock.on_this_thread();
    let dir = tempfile::tempdir().unwrap();
    let hub = Hub::open_at(dir.path().join("hub.sock"), opts(), &saman::Handle::current().unwrap());
    let mut waits = Vec::new();
    let mut seen: Option<State> = None;
    loop {
        until(&hub, "a new backoff or the end", |s| {
            matches!(s, State::Backoff { .. } | State::GaveUp { .. }) && Some(s) != seen.as_ref()
        })
        .await;
        let now = hub.state();
        match &now {
            State::Backoff { retry_at, .. } => {
                waits.push(*retry_at - stund::Instant::now());
                skuld::wait_until_async("the backoff timer", 30, || async {
                    (clock.sleepers() >= 1).then_some(())
                })
                .await;
                clock.advance(*retry_at - stund::Instant::now());
            }
            // with no hub the dial fails (no cap to read, no socket): the typed reason is whatever the first check found
            State::GaveUp { .. } => break,
            other => panic!("{other:?}"),
        }
        seen = Some(now);
    }
    let secs: Vec<u64> = waits.iter().map(Duration::as_secs).collect();
    assert_eq!(&secs[..6], [1, 2, 4, 8, 16, 30], "{secs:?}");
    assert!(secs.iter().all(|s| *s <= 30), "no wait over the cap: {secs:?}");
    assert!(secs.len() <= 25, "{} wakes for 600 s of waiting", secs.len());
    skuld::wait_until_async("no timer once the link gave up", 30, || async {
        (clock.sleepers() == 0).then_some(())
    })
    .await;
}

async fn the_editor_reconnects_at_once_when_the_socket_appears_after_the_give_up() {
    // the hub starts after the editor gave up (600 s of virtual time): the OS's word that the socket came is the only
    // thing that can end the wait, and no timer is armed to do it
    let clock = Manual::default();
    let _on = clock.on_this_thread();
    let dir = tempfile::tempdir().unwrap();
    let socket = later_socket(dir.path());
    let hub = Hub::open_at(socket.clone(), opts(), &saman::Handle::current().unwrap());
    give_up(&hub, &clock).await;
    skuld::wait_until_async("no timer once the link gave up", 30, || async {
        (clock.sleepers() == 0).then_some(())
    })
    .await;
    let stub = Stub::start_at(&socket, false).await;
    ready(&hub).await;
    assert_eq!(stub.connections(), 1, "one connection, with no timer advanced");
}

async fn the_editor_reconnects_at_once_when_the_socket_appears_before_the_give_up() {
    // the hub starts while the link waits in a backoff whose timer has not ended: the link dials at once
    let clock = Manual::default();
    let _on = clock.on_this_thread();
    let dir = tempfile::tempdir().unwrap();
    let socket = later_socket(dir.path());
    let hub = Hub::open_at(socket.clone(), opts(), &saman::Handle::current().unwrap());
    until(&hub, "the first backoff", |s| matches!(s, State::Backoff { .. })).await;
    skuld::wait_until_async("the backoff timer", 30, || async {
        (clock.sleepers() >= 1).then_some(())
    })
    .await;
    let stub = Stub::start_at(&socket, false).await;
    ready(&hub).await;
    assert_eq!(stub.connections(), 1);
}

async fn an_idle_editor_with_no_hub_wakes_zero_times_after_the_give_up() {
    // after the give-up, files that are not the hub's socket come and go in its folder and a day of virtual time passes:
    // the link does not dial. The hub comes: the link dials once, and only for it.
    let clock = Manual::default();
    let _on = clock.on_this_thread();
    let dir = tempfile::tempdir().unwrap();
    let socket = later_socket(dir.path());
    let hub = Hub::open_at(socket.clone(), opts(), &saman::Handle::current().unwrap());
    give_up(&hub, &clock).await;
    skuld::wait_until_async("no timer once the link gave up", 30, || async {
        (clock.sleepers() == 0).then_some(())
    })
    .await;
    let dialled = hub.dials();
    let folder = socket.parent().unwrap().to_path_buf();
    eitri::fs::create_dir_all_async(&folder).await.unwrap();
    for i in 0..5 {
        write_file(folder.join(format!("other-{i}.txt")), "x".into()).await;
    }
    clock.advance(Duration::from_secs(86_400));
    assert!(matches!(hub.state(), State::GaveUp { .. }), "{:?}", hub.state());
    assert_eq!(hub.dials(), dialled, "a change that is not the socket woke the link");
    let stub = Stub::start_at(&socket, false).await;
    ready(&hub).await;
    assert_eq!(stub.connections(), 1);
    assert_eq!(hub.dials(), dialled + 1, "one dial, for the socket only");
}

async fn a_wrong_hub_proof_gets_no_keys() {
    let clock = Manual::default();
    let _on = clock.on_this_thread();
    let mut stub = Stub::start(true).await;
    let hub = open(&stub, opts());
    let queued = hub.call::<_, Echo>("secret", &json!({"key": "k"}), LONG);
    until(&hub, "the proof refused", |s| {
        s.failure() == Some(DialFailure::ProofMismatch)
    })
    .await;
    assert!(
        stub.try_next().is_none(),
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
    let mut stub = Stub::start(false).await;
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
    stub.drop_connection();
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
    let stub = Stub::start(false).await;
    let hub = open(&stub, opts());
    let r = hub
        .call::<_, Echo>("noisy", &json!({}), LONG)
        .await
        .unwrap();
    assert_eq!(r["echo"], "noisy");
    let again = hub.call::<_, Echo>("after", &json!({}), LONG).await.unwrap();
    assert_eq!(again["echo"], "after");
}

async fn eof_without_newline() {
    let clock = Manual::default();
    let _on = clock.on_this_thread();
    let mut stub = Stub::start(false).await;
    let hub = open(&stub, opts());
    ready(&hub).await;
    let call = hub.call::<_, Echo>("hang", &json!({}), LONG);
    let sent = stub.next().await;
    let last = json!({"id": sent["id"], "result": {"echo": "last"}}).to_string();
    stub.send_and_close(last.into_bytes());
    assert_eq!(call.await.unwrap()["echo"], "last");
    until(&hub, "the end seen", |s| {
        s.failure() == Some(DialFailure::Eof)
    })
    .await;
}

// The error of a call keeps the hub's `data`, so that the caller knows whether a write may have run. An error with no
// `data`, or with a shape this build does not know, is still the hub's error.
async fn an_unavailable_answer_says_whether_the_call_was_sent() {
    let clock = Manual::default();
    let _on = clock.on_this_thread();
    let stub = Stub::start(false).await;
    let hub = open(&stub, opts());
    for (params, sent) in [
        (
            json!({"data": {"kind": "service", "service": "index", "state": "backoff", "sent": true}}),
            Some(true),
        ),
        (
            json!({"data": {"kind": "service", "service": "index", "state": "down", "sent": false}}),
            Some(false),
        ),
        (json!({}), None),
        (json!({"data": ["of another build"]}), None),
    ] {
        let e = hub
            .call::<_, Value>("away", &params, LONG)
            .await
            .unwrap_err();
        assert_eq!(e.kind(), villa::Kind::Unavailable, "{e}");
        assert_eq!(e.message(), "the service is away");
        assert_eq!(erindi::sent(&e), sent, "{params}");
    }
}

async fn an_answer_decodes_into_runstav_types_and_an_unknown_key_is_a_typed_error() {
    let clock = Manual::default();
    let _on = clock.on_this_thread();
    let stub = Stub::start(false).await;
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
    let mut stub = Stub::start(false).await;
    let hub = open(&stub, opts());
    let mut rx = hub.follow(&["settings"]);
    let sub = stub.next().await;
    assert_eq!(method(&sub), "bus/subscribe");
    assert_eq!(sub["params"]["cursors"][0]["store"], "settings");
    assert_eq!(sub["params"]["cursors"][0]["instance_id"], "");
    stub.push(&json!({"event": "bus/resync", "data": {
        "store": "settings", "reason": "instance_changed",
        "head": {"store": "settings", "instance_id": "i1", "version": 5}}}));
    stub.push(&json!({"event": "bus/change", "data": {
        "store": "settings", "instance_id": "i1", "version": 6,
        "delta": {"kind": "settings", "keys": ["zoom"]}}}));
    assert!(matches!(rx.recv().await, Some(Delivery::Resync(_))));
    let Some(Delivery::Change(c)) = rx.recv().await else {
        panic!("a change was expected");
    };
    assert_eq!(c.version, 6);
    // the connection drops; a call is queued while the link is down
    stub.drop_connection();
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
    assert_eq!(stub.connections(), 2);
}

async fn an_idle_connection_wakes_zero_times() {
    let clock = Manual::default();
    let _on = clock.on_this_thread();
    let mut stub = Stub::start(false).await;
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
    // the socket's folder is private to this user (the link refuses another); the fake `drgnx` is run from the build's
    // own folder, where programs may run (a temp folder may be `noexec`)
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("drgnx");
    eitri::fs::create_dir_async(&dir).await.unwrap();
    eitri::fs::set_permissions_async(&dir, std::fs::Permissions::from_mode(0o700))
        .await
        .unwrap();
    let log = dir.join("ensure.log");
    let bins = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let bin = bins.path().join("drgnx");
    write_file(
        bin.clone(),
        format!("#!/bin/sh\necho \"$1\" >> '{}'\n", log.display()),
    )
    .await;
    eitri::fs::set_permissions_async(&bin, std::fs::Permissions::from_mode(0o755))
        .await
        .unwrap();
    let hub = Hub::open_at(
        dir.join("none.sock"),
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
            State::Backoff { retry_at, why } => Some((retry_at, why)),
            _ => None,
        }
    })
    .await;
    // no socket is what asks for `ensure`: another failure would never run it
    assert_eq!(first.1, DialFailure::NoSocket, "{:?}", first.1);
    let first = first.0;
    let text = skuld::wait_until_async("ensure ran", 30, || async {
        read_file(log.clone()).await.ok().filter(|t| !t.is_empty())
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
    assert_eq!(read_file(log.clone()).await.unwrap(), "ensure\n");
}

async fn the_editor_channel_delivers_a_pair_apply_as_a_typed_request() {
    let clock = Manual::default();
    let _on = clock.on_this_thread();
    let mut stub = Stub::start(false).await;
    let hub = open(&stub, opts());
    let mut rx = hub.take_directed().unwrap();
    subscribed(&mut stub).await;
    stub.push(&json!({"event": "pair-apply", "data": {
        "write": 7, "session": "s1", "step": 0, "ordinal": 1, "file": "/work/a.rs",
        "edits": [{"kind": "replace", "old": "a", "new": "b"}], "ttl_ms": 1000}}));
    let got = next_directed(&mut rx).await;
    assert_eq!(got.link, 1, "the first connection is link 1");
    match got.what {
        Directed::PairApply(p) => assert_eq!(p.write, 7),
        other => panic!("a pair-apply was expected, got {other:?}"),
    }
}

async fn an_unknown_editor_event_reaches_the_receiver_as_other() {
    let clock = Manual::default();
    let _on = clock.on_this_thread();
    let mut stub = Stub::start(false).await;
    let hub = open(&stub, opts());
    let mut rx = hub.take_directed().unwrap();
    subscribed(&mut stub).await;
    stub.push(&marker(3));
    let got = next_directed(&mut rx).await;
    assert_eq!(
        got.what,
        Directed::Other { event: "agents-attention".to_owned(), data: json!({"n": 3}) }
    );
    assert!(hub.take_directed().is_err(), "the receiver is handed out once");
}

async fn subscribe_follows_bus_subscribe_on_every_ready() {
    let clock = Manual::default();
    let _on = clock.on_this_thread();
    let mut stub = Stub::start(false).await;
    let hub = open(&stub, opts());
    let _rx = hub.follow(&["settings"]);
    // queued at once, before the connection is proven
    let one = hub.call::<_, Echo>("one", &json!({}), LONG);
    expect(&mut stub, "bus/subscribe").await;
    expect(&mut stub, "subscribe").await;
    expect(&mut stub, "one").await;
    one.await.unwrap();
    stub.drop_connection();
    until(&hub, "the loss seen", |s| matches!(s, State::Backoff { .. })).await;
    let two = hub.call::<_, Echo>("two", &json!({}), LONG);
    skuld::wait_until_async("the backoff timer", 30, || async {
        (clock.sleepers() >= 1).then_some(())
    })
    .await;
    clock.advance(Duration::from_secs(1));
    expect(&mut stub, "bus/subscribe").await;
    expect(&mut stub, "subscribe").await;
    expect(&mut stub, "two").await;
    two.await.unwrap();
}

async fn hello_carries_the_editor_session() {
    let clock = Manual::default();
    let _on = clock.on_this_thread();
    let stub = Stub::start(false).await;
    let hub = open(
        &stub,
        Opts { session: Some("session-1".to_owned()), ..opts() },
    );
    ready(&hub).await;
    assert_eq!(stub.hello_params().unwrap()["session"], "session-1");
}

async fn a_hub_of_another_commit_is_mismatch_and_refuses_calls() {
    let clock = Manual::default();
    let _on = clock.on_this_thread();
    let mut stub = Stub::start(false).await;
    stub.set_commit("bbb");
    let hub = open(&stub, Opts { commit: Some("aaa".to_owned()), ..opts() });
    // queued before the connection is proven: refused when the hub turns out to be another build
    let early = hub.call::<_, Echo>("search/status", &json!({}), LONG);
    let (ours, theirs) = skuld::wait_until_async("the mismatch", 5, || async {
        match hub.state() {
            State::Mismatch { ours, theirs, .. } => Some((ours, theirs)),
            _ => None,
        }
    })
    .await;
    assert_eq!((ours.as_str(), theirs.as_str()), ("aaa", "bbb"));
    assert_eq!(early.await.unwrap_err().kind(), villa::Kind::Refused);
    let late = hub.call::<_, Echo>("search/status", &json!({}), LONG).await;
    assert_eq!(late.unwrap_err().kind(), villa::Kind::Refused);
    // status goes, and it is the first thing the hub hears: no subscription was sent
    let status = hub.call::<_, Echo>("status", &json!({}), LONG);
    expect(&mut stub, "status").await;
    assert_eq!(status.await.unwrap()["echo"], "status");
    assert!(!hub.state().is_ready());
}

async fn no_own_commit_skips_the_commit_check() {
    let clock = Manual::default();
    let _on = clock.on_this_thread();
    let stub = Stub::start(false).await;
    stub.set_commit("bbb");
    let hub = open(&stub, opts());
    ready(&hub).await;
    let echo = hub.call::<_, Echo>("search/status", &json!({}), LONG).await.unwrap();
    assert_eq!(echo["echo"], "search/status");
}

async fn heads_coalesce_a_burst_into_the_latest_version() {
    let clock = Manual::default();
    let _on = clock.on_this_thread();
    let mut stub = Stub::start(false).await;
    let hub = open(&stub, opts());
    let mut rx = hub.take_directed().unwrap();
    let mut heads = hub.heads(&["settings"]);
    subscribed(&mut stub).await;
    stub.push(&settings_resync("i1", 0));
    for v in 1..=100 {
        stub.push(&settings_change("i1", v));
    }
    // the marker comes after every change on the wire: when it is here, all 100 were applied
    stub.push(&marker(1));
    next_directed(&mut rx).await;
    let map = heads.latest().expect("the burst is one change of the heads");
    let head = &map[&StoreId::from("settings")];
    assert_eq!(head.cursor.version, 100, "one read gives the newest version");
    assert!(heads.latest().is_none(), "the burst woke the reader once");
}

async fn a_resync_is_never_lost_in_the_coalesce() {
    let clock = Manual::default();
    let _on = clock.on_this_thread();
    let mut stub = Stub::start(false).await;
    let hub = open(&stub, opts());
    let mut rx = hub.take_directed().unwrap();
    let mut heads = hub.heads(&["settings"]);
    subscribed(&mut stub).await;
    stub.push(&settings_change("A", 5));
    stub.push(&settings_resync("B", 9));
    stub.push(&settings_change("B", 10));
    stub.push(&marker(1));
    next_directed(&mut rx).await;
    let map = heads.changed().await.unwrap();
    let head = &map[&StoreId::from("settings")];
    assert_eq!(head.resyncs, 1, "the resync is counted though the reader never saw (B, 9)");
    assert_eq!((head.cursor.instance_id.as_str(), head.cursor.version), ("B", 10));
}

async fn a_full_editor_channel_drops_the_request_and_counts_it() {
    let clock = Manual::default();
    let _on = clock.on_this_thread();
    let mut stub = Stub::start(false).await;
    let hub = open(&stub, Opts { directed_cap: 2, ..opts() });
    let mut rx = hub.take_directed().unwrap();
    subscribed(&mut stub).await;
    for n in 1..=3 {
        stub.push(&marker(n));
    }
    skuld::wait_until_async("the third request dropped", 5, || async {
        (hub.directed_dropped() == 1).then_some(())
    })
    .await;
    assert_eq!(next_directed(&mut rx).await.what, Directed::Other { event: "agents-attention".to_owned(), data: json!({"n": 1}) });
    assert_eq!(next_directed(&mut rx).await.what, Directed::Other { event: "agents-attention".to_owned(), data: json!({"n": 2}) });
    assert!(rx.try_recv().is_err(), "the third was dropped, not queued");
    assert_eq!(hub.directed_dropped(), 1);
}
}
