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
        "budget:events",
        "2026-12-15-timer-rule.md, batch 2: the budget writer's signal sends the event",
    ),
    (
        "coord:broadcast-events",
        "2026-12-15-timer-rule.md, batch 2: the pace wakes with no event waiting",
    ),
    (
        "deliver:run",
        "2026-12-15-timer-rule.md, batch 2: the writer's signal wakes a pass",
    ),
    (
        "gateway:watch",
        "2026-12-15-timer-rule.md, batch 2: the session change is an event",
    ),
    (
        "idle:run",
        "2026-12-15-timer-rule.md, batch 2: inotify on the executable",
    ),
    (
        "manager:run",
        "2026-12-15-timer-rule.md, batch 2: a session's turn end is an event",
    ),
    (
        "retention:run",
        "2026-12-15-timer-rule.md, batch 2: a daily schedule needs one wake a day, not one a minute",
    ),
    (
        "runner:tick",
        "2026-12-15-runners-repair.md: the step of each running job wakes on the job's event",
    ),
    (
        "server:watch-schema",
        "2026-12-15-timer-rule.md, batch 2: the store's version change is an event",
    ),
    (
        "sessions:watch",
        "2026-12-15-timer-rule.md, batch 2: the session change is an event",
    ),
    (
        "supervisor:run",
        "2026-12-15-timer-rule.md, batch 2: a session's change is an event",
    ),
    (
        "term:sessions",
        "2026-12-15-timer-rule.md, batch 2: a worker's end is an event",
    ),
];

/// A file that changes in the idle minute: (its path from the root, the plan file that owns the fix and why).
const WRITES: &[(&str, &str)] = &[(
    "d/work.db-wal",
    "2026-12-15-timer-rule.md, batch 2: a store thread's checkpoint ends its write-ahead log in the minute; which wake writes is not named yet",
)];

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
        let (log, base) = (root.log_dir(), root.dir.path().to_path_buf());
        let mut before = BTreeMap::new();
        files(b, &base, &log, &mut before, &base);

        c.send(json!({"id": 2, "method": "__test_advance", "params": {"ms": 60_000}}));
        let (answer, frames) = c.answer(2);
        let r = &answer["result"];
        let origins: Vec<String> = r["origins"]
            .as_array()
            .unwrap_or_else(|| panic!("the answer names no origins: {answer}"))
            .iter()
            .map(|o| o.as_str().unwrap_or_default().to_string())
            .collect();

        assert!(
            frames.is_empty(),
            "frames sent in an idle minute: {frames:?}"
        );
        assert_eq!(r["busy"], json!([]), "{answer}");
        assert_eq!(r["unnamed"], json!(0), "{answer}");
        let errors = table_errors(&origins, ALLOWED, DEBT);
        assert!(errors.is_empty(), "{errors:?} (all woken: {origins:?})");

        let mut after = BTreeMap::new();
        files(b, &base, &log, &mut after, &base);
        let wrote = changed(&before, &after);
        let named: Vec<String> = WRITES.iter().map(|(p, _)| (*p).to_string()).collect();
        assert_eq!(
            wrote, named,
            "the files that changed in an idle minute, and the files WRITES names"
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
