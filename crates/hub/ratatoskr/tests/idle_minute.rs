//! The idle-minute test (`drgnx/AGENTS.md`, "State: one owner, one writer", "Events, not timers"): a hub with no client
//! work lives one virtual minute, and it wakes nothing that the tables below do not name, sends no frame and writes no
//! file that a table does not name (the log excepted).
//!
//! test-pattern: gated (B) for time: `serve --test-clock`, moved by the test (`__test_advance`, which answers once the
//! woken tasks have settled, with the origin of each).
//!
//! Each wake is one of two kinds. [`ALLOWED`] is a timer that no event can replace, with its class (`deadline`,
//! `user-schedule` or `peer-may-vanish`, the classes of a `// timer:` comment) and why. [`DEBT`] is a tick that an event can
//! replace: each entry names the plan file that owns the fix. An entry that no longer wakes fails the test, so the list
//! only shrinks as the plans fix their ticks. A wake that is in neither table fails. [`WRITES`] is the same for a file that
//! changes in the minute: each entry names its owner plan, and one that no longer changes fails.
//!
//! The minute starts after the start's tail: the one-shots that the start's own changes left (a quiet period after a
//! write) wake in its first seconds and then end. The hub's advance answers name what woke; the tail has ended at the first
//! second that woke only what the tables name ([`start_tail_ended`]), and a tail that does not end in [`TAIL_SECONDS`]
//! fails. Then the barrier again, and from there every wake of the minute, its first second included, is in a table.
//!
//! Not seen from here: a process the hub spawns inside the minute. A spawn leaves no mark that a test outside the hub can
//! read, so the spawn side of the rule is the scanner's (`no-poll` and `blocking-without-token`); the gap is accepted.
#![cfg(feature = "test-hooks")]

use crate::support;

use serde_json::json;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use support::{Client, Hub, Root};

/// The classes of a timer's typed reason.
const CLASSES: &[&str] = &["deadline", "user-schedule", "peer-may-vanish"];

/// A woken origin that is a timer no event can replace: (origin, class, why).
const ALLOWED: &[(&str, &str, &str)] = &[
    (
        "lifecycle:bounds",
        "deadline",
        "a task lease or a wait ends by time and raises no event (`stund::Schedule` of the lifecycle bounds)",
    ),
    (
        "browser:nevers",
        "peer-may-vanish",
        "the kernel sends no notice of an address change here, and a podman machine's control ports have no change event",
    ),
    (
        "machines:run",
        "deadline",
        "a machine's report expires by time: the sweep that ends expired reports and local slots",
    ),
];

/// A woken origin that is a tick an event can replace: (origin, the plan file that owns the fix and what replaces it).
const DEBT: &[(&str, &str)] = &[
    (
        "runner:tick",
        "2026-12-15-runners-repair.md: the step of each running job wakes on the job's event",
    ),
    (
        "server:embed-step",
        "2026-12-15-timer-rule.md: the embedder's driver keeps a quiet-minute clock and polls the store; it wakes on the store's change (a Hrafn design batch)",
    ),
];

/// A file that changes in the idle minute: (its path from the root, the plan file that owns the fix and why). None now.
const WRITES: &[(&str, &str)] = &[];

/// The most seconds the start's tail may take: a start that keeps waking an origin outside the tables longer is a tick.
const TAIL_SECONDS: usize = 10;

/// Whether the start's tail has ended at a second that woke WOKE: it woke no origin outside the tables.
fn start_tail_ended(
    woke: &[String],
    allowed: &[(&str, &str, &str)],
    debt: &[(&str, &str)],
) -> bool {
    woke.iter()
        .all(|o| allowed.iter().any(|(n, ..)| n == o) || debt.iter().any(|(n, _)| n == o))
}

/// The origins an `__test_advance` ANSWER names.
fn origins_of(answer: &serde_json::Value) -> Vec<String> {
    answer["result"]["origins"]
        .as_array()
        .unwrap_or_else(|| panic!("the answer names no origins: {answer}"))
        .iter()
        .map(|o| o.as_str().unwrap_or_default().to_string())
        .collect()
}

/// What is wrong with the origins that woke: an origin in no table, a `DEBT` entry that did not wake, or an entry with
/// no owner plan or an unknown class.
fn table_errors(
    origins: &[String],
    allowed: &[(&str, &str, &str)],
    debt: &[(&str, &str)],
) -> Vec<String> {
    let mut errors = Vec::new();
    for o in origins {
        if !allowed.iter().any(|(n, ..)| n == o) && !debt.iter().any(|(n, _)| n == o) {
            errors.push(format!("woken, and in neither table: {o}"));
        }
    }
    for (n, owner) in debt {
        if !origins.iter().any(|o| o == n) {
            errors.push(format!("in DEBT, and no longer woken: drop {n}"));
        }
        if !owner.contains(".md") {
            errors.push(format!("in DEBT, with no owner plan file: {n}"));
        }
    }
    for (n, class, why) in allowed {
        if !CLASSES.contains(class) {
            errors.push(format!("{n}: unknown class {class}"));
        }
        if why.is_empty() {
            errors.push(format!("{n}: no reason"));
        }
    }
    errors
}

/// The files that differ between two snapshots (made, gone or another size), sorted.
fn changed(before: &BTreeMap<String, u64>, after: &BTreeMap<String, u64>) -> Vec<String> {
    let mut all: Vec<&String> = before.keys().chain(after.keys()).collect();
    all.sort();
    all.dedup();
    all.into_iter()
        .filter(|k| before.get(*k) != after.get(*k))
        .cloned()
        .collect()
}

/// The size of each file under DIR (keyed by its path from DIR), the hub's log folder excepted: a store written, a file
/// made or a file changed shows as a difference.
fn files(
    b: &saman::Blocking,
    dir: &Path,
    log: &Path,
    out: &mut BTreeMap<String, u64>,
    from: &Path,
) {
    let mut entries: Vec<_> = eitri::fs::read_dir(b, dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    entries.sort();
    for p in entries {
        if p == log {
            continue;
        }
        if eitri::fs::is_dir(b, &p) {
            files(b, &p, log, out, from);
        } else if let Ok(m) = eitri::fs::metadata(b, &p) {
            out.insert(p.strip_prefix(from).unwrap().display().to_string(), m.len());
        }
    }
}

#[test]
fn an_idle_hub_wakes_only_what_the_tables_name_and_sends_and_writes_nothing() {
    saman::entry(|b| {
        let mut root = Root::new(b);
        // This machine runs a local runner only where the hub finds a built runner bundle: `DRGNX_RUNNER_BUNDLES`, else
        // `bundle/` beside the hub's own build folder, which a build machine may or may not have. With a runner the queue
        // is busy for good (its 2 s tick, and its health check's frames on the link), so the minute's wakes would differ
        // from one machine to the next. The test names no bundle: the hub has no runner, whatever the build folder holds.
        // The idle minute WITH a runner is the runners repair plan's (batches 5 and 6: the queue and the runner on
        // events); its wakes join `DEBT` there, and this test then starts the hub with a built bundle.
        let no_bundles = root.dir.path().join("no-bundles").display().to_string();
        root.extra.push(("DRGNX_RUNNER_BUNDLES".into(), no_bundles));
        let socket = root.socket(b);
        // the sequencer (it means the test clock too): `__test_barrier` is the hub's own word that its start-up work
        // (the history store, the first mirror render) is done and every task is parked, so what the minute writes is
        // idle work and not the start's
        let mut hub = Hub::start_with(b, &root, 1, &["--test-sequencer"]);
        hub.wait_ready(b, &socket);
        let seq = Arc::new(AtomicU64::new(0));
        let mut c = Client::gated(b, &socket, &seq);
        c.hello(b, &socket);
        c.send(json!({"id": 1, "method": "__test_barrier"}));
        let (settled, _) = c.answer(1);
        assert_eq!(settled["result"]["busy"], json!([]), "{settled}");
        // the start's tail, second by second, until a second wakes only what the tables name; its frames are the start's
        let mut tail: Vec<Vec<String>> = Vec::new();
        for id in 10u64.. {
            assert!(
                tail.len() < TAIL_SECONDS,
                "the start's wakes did not end in {TAIL_SECONDS} s (each second's origins): {tail:?}"
            );
            c.send(json!({"id": id, "method": "__test_advance", "params": {"ms": 1_000}}));
            let (answer, _) = c.answer(id);
            let woke = origins_of(&answer);
            let ended = start_tail_ended(&woke, ALLOWED, DEBT);
            tail.push(woke);
            if ended {
                break;
            }
        }
        c.send(json!({"id": 2, "method": "__test_barrier"}));
        let (settled, _) = c.answer(2);
        assert_eq!(settled["result"]["busy"], json!([]), "{settled}");
        let (log, base) = (root.log_dir(), root.dir.path().to_path_buf());
        let mut before = BTreeMap::new();
        files(b, &base, &log, &mut before, &base);

        // the minute in steps of a second: after each one the files are read again, so a file that changed is tied to the
        // step (and the origins woken in it) where it changed first
        let mut origins: Vec<String> = Vec::new();
        let mut first_change: BTreeMap<String, (u64, Vec<String>)> = BTreeMap::new();
        let mut last = before.clone();
        let mut frames_seen = Vec::new();
        // each origin with the seconds at which it woke: a one-shot after the start shows one, a tick shows them all
        let mut woke_at: BTreeMap<String, Vec<u64>> = BTreeMap::new();
        for step in 1..=60u64 {
            let id = 100 + step;
            c.send(json!({"id": id, "method": "__test_advance", "params": {"ms": 1_000}}));
            let (answer, frames) = c.answer(id);
            let r = &answer["result"];
            let woke = origins_of(&answer);
            assert_eq!(r["busy"], json!([]), "{answer}");
            assert_eq!(r["unnamed"], json!(0), "{answer}");
            frames_seen.extend(frames);
            let mut now = BTreeMap::new();
            files(b, &base, &log, &mut now, &base);
            for f in changed(&last, &now) {
                first_change.entry(f).or_insert((step, woke.clone()));
            }
            last = now;
            for o in woke {
                woke_at.entry(o.clone()).or_default().push(step);
                if !origins.contains(&o) {
                    origins.push(o);
                }
            }
        }

        assert!(
            frames_seen.is_empty(),
            "frames sent in an idle minute: {frames_seen:?}"
        );
        // both checks are one answer, so a run that fails shows every cause at once
        let mut problems = table_errors(&origins, ALLOWED, DEBT);
        let wrote = changed(&before, &last);
        let named: Vec<String> = WRITES.iter().map(|(p, _)| (*p).to_string()).collect();
        if wrote != named {
            problems.push(format!(
                "the files that changed in an idle minute: {wrote:?}; the files WRITES names: {named:?}; each file changed first at (second, origins woken then): {first_change:?}"
            ));
        }
        assert!(
            problems.is_empty(),
            "{problems:#?} (all woken: {origins:?}; each woke at the seconds: {woke_at:?}; the start's tail, each second's origins: {tail:?})"
        );
        for (p, owner) in WRITES {
            assert!(owner.contains(".md"), "{p}: no owner plan file");
        }
        hub.end(b);
    })
    .unwrap();
}

/// The tables shrink with the fixes: a `DEBT` entry whose origin no longer wakes, an origin in no table and an entry
/// with no owner plan each fail.
#[test]
fn a_debt_origin_that_no_longer_wakes_or_has_no_owner_is_an_error() {
    let woke = ["a:run".to_string(), "b:run".to_string()];
    let allowed = [("a:run", "deadline", "a lease ends by time")];
    assert!(table_errors(&woke, &allowed, &[("b:run", "2026-12-15-x.md: an event")]).is_empty());
    // b:run no longer wakes: its entry is stale
    let errors = table_errors(
        &woke[..1],
        &allowed,
        &[("b:run", "2026-12-15-x.md: an event")],
    );
    assert_eq!(errors, ["in DEBT, and no longer woken: drop b:run"]);
    // c:run wakes and is named nowhere
    let more = [
        "a:run".to_string(),
        "b:run".to_string(),
        "c:run".to_string(),
    ];
    let errors = table_errors(&more, &allowed, &[("b:run", "2026-12-15-x.md: an event")]);
    assert_eq!(errors, ["woken, and in neither table: c:run"]);
    // an entry with no plan file
    let errors = table_errors(&woke, &allowed, &[("b:run", "someone, later")]);
    assert_eq!(errors, ["in DEBT, with no owner plan file: b:run"]);
    // an unknown class
    let errors = table_errors(&woke[..1], &[("a:run", "whenever", "x")], &[]);
    assert_eq!(errors, ["a:run: unknown class whenever"]);
}

/// The start's tail ends at the first second that wakes only what the tables name: a second with an origin outside them
/// is still the tail, and so is no second that a test could skip by its number.
#[test]
fn the_start_tail_ends_at_a_second_that_wakes_only_what_the_tables_name() {
    let allowed = [("a:run", "deadline", "a lease ends by time")];
    let debt = [("b:run", "2026-12-15-x.md: an event")];
    let names = |l: &[&str]| l.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();
    assert!(start_tail_ended(&names(&[]), &allowed, &debt));
    assert!(start_tail_ended(
        &names(&["a:run", "b:run"]),
        &allowed,
        &debt
    ));
    // a quiet period after the start's change is still running
    assert!(!start_tail_ended(
        &names(&["a:run", "c:run"]),
        &allowed,
        &debt
    ));
    assert!(!start_tail_ended(&names(&["c:run"]), &allowed, &[]));
}
