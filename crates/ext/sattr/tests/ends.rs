//! The end of an extension, the queues and the memory: a stop acts at once, also inside a long call; a slow extension
//! holds nothing that the UI reads; a full queue says so; the memory limit counts all memories.
//! test-pattern: the real hosts and the real editor over a world of documents whose journal can be held.

use std::sync::Arc;

use bod::Origin;
use mal::rights::Right;
use sattr::editor::Editor;
use sattr::fleet::{BUDGET_BYTES, MAX_QUEUED, Outcome, Source};
use sattr::generated::drgnx_api_v0_2_0::types::ErrorKind;
use sattr::luau::LuauHost;
use sattr::{Asked, Limits, Place, wasm};

use crate::common::LIMITS;
use crate::guest;
use crate::threads::{end, fleet_over, next};
use crate::world::{all, asked, at, place, rig};

/// The place of a call in document 9, whose journal the tests hold.
fn at_nine() -> Asked {
    asked(
        Origin::User,
        Place {
            document: 9,
            project: None,
            ..place()
        },
    )
}

const RUN_AT_NINE: &str =
    "return { run = function() drgnx.buffers.text(9, 0, 1, 0) return true end }";

#[test]
fn a_slow_extension_never_holds_what_the_ui_reads() {
    let rig = rig(vec![all(Right::ReadStarted)]);
    let h = LuauHost::new(&rig.api, "x", LIMITS).expect("starts");
    h.exec(
        at(Origin::User),
        "register",
        "assert(drgnx.commands.register({ id = 'go', title = 'T', doc = 'D', args = {}, exposure = 'palette' }))",
    )
    .expect("registers");
    drop(h);
    let ui = saman::lock(&rig.api).ui_reads();
    let (waits, go) = rig.world.hold(9);
    let api = Arc::clone(&rig.api);
    let slow = saman::spawn_thread("slow-extension", move |_b| {
        let h = LuauHost::new(&api, "x", LIMITS).expect("starts");
        h.exec(at_nine(), "read", "drgnx.buffers.text(9, 0, 1, 0)")
            .is_ok()
    })
    .expect("a thread");
    let inside =
        saman::entry(|b| saman::recv_timeout(b, &waits, std::time::Duration::from_secs(5)))
            .expect("a thread");
    // the extension is in its call now: what the UI reads is there, with no wait for it
    let seen = ui.commands().get("ext/x/go").is_some();
    go.send(()).expect("the call waits");
    let ran = saman::entry(|b| saman::join(b, slow))
        .expect("a thread")
        .expect("ends");
    assert!(inside.is_ok(), "the call reached the held journal");
    assert!(ran, "the call ended");
    assert!(
        seen,
        "the UI reads the commands while the extension is slow"
    );
}

#[test]
fn a_stop_ends_a_call_that_loops() {
    let rig = rig(vec![all(Right::ReadStarted)]);
    let h = LuauHost::new(&rig.api, "x", LIMITS).expect("starts");
    rig.world.stop_at_language(h.stop_flag());
    let e = h
        .exec(
            at(Origin::User),
            "loop",
            "drgnx.buffers.language(1) while true do end",
        )
        .expect_err("it does not end by itself");
    let detail = e.detail().unwrap_or_default();
    assert!(detail.contains("stopped"), "ended by the stop: {detail}");
}

#[test]
fn a_stopped_extension_is_off_and_keeps_nothing() {
    let rig = rig(vec![all(Right::ReadStarted), all(Right::Ask)]);
    let h = LuauHost::new(&rig.api, "x", LIMITS).expect("starts");
    h.exec(
        at(Origin::User),
        "take",
        "assert(drgnx.commands.register({ id = 'go', title = 'T', doc = 'D', args = {}, exposure = 'palette' }))
         assert(drgnx.keys.bind('C-c C-k', 'ext/x/go', ''))
         assert(drgnx.ask.choose('t', 'b', {'a'}, 'a', 1000))",
    )
    .expect("takes");
    saman::lock(&rig.api).stop_extension("x");
    h.exec(
        at(Origin::User),
        "after",
        "local v, e = drgnx.buffers.text(1, 0, 9, 0)
         assert(v == nil and e.kind == 'refused', 'a call after the stop: ' .. tostring(v))",
    )
    .unwrap_or_else(|e| panic!("{:?}", e.detail()));
    let mut ed = saman::lock(&rig.api);
    assert!(ed.registry().get("ext/x/go").is_none(), "its command went");
    assert!(ed.keys().bindings().is_empty(), "its key went");
    assert!(ed.poll_answers().is_empty(), "its question went");
}

#[test]
fn calls_that_fail_one_after_another_turn_an_extension_off() {
    let rig = rig(Vec::new());
    let h = LuauHost::new(&rig.api, "x", LIMITS).expect("starts");
    let ext = h
        .load(
            Origin::User,
            "ext",
            "return { run = function(name) assert(name ~= 'bad', 'bad') return true end }",
        )
        .expect("loads");
    for _ in 0..LIMITS.failures {
        assert!(h.run(at(Origin::User), &ext, "bad", "").is_err());
    }
    let after = h.run(at(Origin::User), &ext, "good", "");
    let detail = after
        .err()
        .and_then(|e| e.detail().map(ToString::to_string))
        .unwrap_or_default();
    assert!(detail.contains("off"), "off after the failures: {detail}");
}

#[test]
fn the_memory_limit_counts_all_memories_of_a_component() {
    let rig = rig(Vec::new());
    let engine = wasm::engine().expect("engine");
    let linker = wasm::linker::<Editor>(&engine).expect("links");
    let clock = wasm::ticker(&rig.ex, engine.clone());
    // 150 pages are under 10 MiB: the first memory may have them, the second then may not (16 MiB in all)
    let body = "(if (i32.eq (memory.grow 0 (i32.const 150)) (i32.const -1)) (then unreachable))
                (if (i32.ne (memory.grow 1 (i32.const 150)) (i32.const -1)) (then unreachable))";
    let component = guest::component(&engine, &guest::module("", "(memory 1)", "", body));
    let limits = Limits {
        memory_bytes: 16 << 20,
        ..LIMITS
    };
    let mut g =
        wasm::Guest::instantiate(&engine, &linker, &component, &rig.api, "x", limits, &clock)
            .expect("instantiates");
    let ran = g.run(at(Origin::User), "go", "");
    assert!(matches!(ran, Ok(Ok(()))), "{ran:?}");
}

#[test]
fn a_full_queue_says_busy_and_the_caller_does_not_wait() {
    let rig = rig(vec![all(Right::ReadStarted)]);
    let (fleet, _done) = fleet_over(&rig);
    fleet
        .add("x", Source::Luau(RUN_AT_NINE.to_string()))
        .expect("loads");
    let (_waits, go) = rig.world.hold(9);
    let posted: Vec<_> = (0..MAX_QUEUED + 2)
        .map(|_| fleet.post("x", at_nine(), "go"))
        .collect();
    drop(go);
    assert!(
        posted.contains(&Err(ErrorKind::Busy)),
        "a queue of {MAX_QUEUED} takes no more: {posted:?}"
    );
    assert_eq!(end(&fleet), Vec::<String>::new());
}

/// The process's resident memory in KiB; 0 where the system does not say.
fn resident_kib() -> u64 {
    saman::entry(|b| eitri::fs::read_to_string(b, "/proc/self/status"))
        .expect("a thread")
        .ok()
        .and_then(|s| {
            s.lines()
                .find_map(|l| l.strip_prefix("VmRSS:"))
                .and_then(|v| v.split_whitespace().next()?.parse().ok())
        })
        .unwrap_or(0)
}

#[test]
fn thirty_idle_extensions_of_each_kind_cost_no_thread_until_called() {
    let rig = rig(Vec::new());
    let (fleet, done) = fleet_over(&rig);
    let component = guest::component(fleet.engine(), &guest::core_module("", "", ""));
    let before = resident_kib();
    for n in 0..30 {
        fleet
            .add(&format!("l{n}"), Source::Luau("return {}".to_string()))
            .expect("loads");
        fleet
            .add(&format!("w{n}"), Source::Wasm(component.clone()))
            .expect("loads");
    }
    let idle = resident_kib();
    annall::cli_out(&format!(
        "60 idle extensions: {} KiB (from {before} to {idle})",
        idle.saturating_sub(before)
    ))
    .expect("prints");
    assert_eq!(fleet.started(), 0, "no thread before a call");
    for n in 0..30 {
        for name in [format!("l{n}"), format!("w{n}")] {
            fleet.post(&name, at(Origin::User), "go").expect("taken");
        }
    }
    // a script with no `run` fails its call, and each component runs it
    for _ in 0..60 {
        let d = next(&done);
        let ran = d.outcome == Outcome::Ran;
        assert_eq!(ran, d.extension.starts_with('w'), "{d:?}");
    }
    assert_eq!(fleet.started(), 60, "one thread each");
    let called = resident_kib();
    annall::cli_out(&format!(
        "60 called extensions: {} KiB (from {before} to {called})",
        called.saturating_sub(before)
    ))
    .expect("prints");
    assert_eq!(end(&fleet), Vec::<String>::new());
}

#[test]
fn the_default_limits_share_one_budget() {
    // `black_box`: the values are constants, and the lint of constant asserts is not the point
    let each = std::hint::black_box(Limits::DEFAULT.memory_bytes);
    let all = std::hint::black_box(BUDGET_BYTES);
    assert!(each <= 8 << 20, "each: {each}");
    assert!(all <= 128 << 20, "all: {all}");
}
