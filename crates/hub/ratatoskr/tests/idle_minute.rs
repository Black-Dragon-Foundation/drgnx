//! The idle-minute test (`drgnx/AGENTS.md`, "State: one owner, one writer", "Events, not timers"): a hub with no client
//! work lives one virtual minute, and it wakes nothing that the tables below do not name, sends no frame and writes no
//! file (the log excepted).
//!
//! test-pattern: gated (B) for time: `serve --test-clock`, moved by the test (`__test_advance`, which answers once the
//! woken tasks have settled, with the origin of each).
//!
//! Each wake is one of two kinds. [`ALLOWED`] is a timer that no event can replace, with its class (`deadline`,
//! `user-schedule` or `peer-may-vanish`, the classes of a `// timer:` comment) and why. [`DEBT`] is a tick that an event can
//! replace and that a plan still owns: it is counted, never added to, and an entry that no longer wakes fails the test, so
//! the list only shrinks. A new wake that is in neither table fails.
//!
//! Not seen from here: a process the hub spawns inside the minute. A spawn leaves no mark that a test outside the hub can
//! read, so the spawn side of the rule is the scanner's (`no-poll` and `blocking-without-token`).
#![cfg(feature = "test-hooks")]

use crate::support;

use serde_json::json;
use std::collections::BTreeMap;
use std::path::Path;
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

/// A woken origin that is a tick an event can replace: (origin, the plan that owns it). No plan owns most of them yet;
/// each is named by the crate that holds it.
const DEBT: &[(&str, &str)] = &[
    (
        "budget:events",
        "stjorn budget feed (no plan yet): the writer's signal can send the event",
    ),
    (
        "coord:broadcast-events",
        "ratatoskr coord (no plan yet): the pace wakes with no event waiting",
    ),
    (
        "deliver:run",
        "einherjar delivery (no plan yet): the writer's signal wakes a pass",
    ),
    ("gateway:watch", "ratatoskr gateway (no plan yet)"),
    (
        "idle:run",
        "ratatoskr idle watch (no plan yet): inotify on the executable",
    ),
    (
        "manager:run",
        "stjorn manager (no plan yet): the session's turn end is an event",
    ),
    (
        "retention:run",
        "ratatoskr retention (no plan yet): a daily schedule needs one wake a day, not one a minute",
    ),
    (
        "runner:tick",
        "runners repair (2026-12-15-runners-repair.md): the step of each running job",
    ),
    (
        "server:watch-schema",
        "ratatoskr server (no plan yet): the store's version change is an event",
    ),
    ("sessions:watch", "ratatoskr sessions (no plan yet)"),
    ("supervisor:run", "stjorn supervisor (no plan yet)"),
    (
        "term:sessions",
        "ratatoskr term (no plan yet): a worker's end is an event",
    ),
];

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
        let root = Root::new(b);
        let socket = root.socket(b);
        let mut hub = Hub::start_with(b, &root, 1, &["--test-clock"]);
        hub.wait_ready(b, &socket);
        let mut c = Client::open(b, &socket);
        c.hello(b, &socket);
        let (log, base) = (root.log_dir(), root.dir.path().to_path_buf());
        let mut before = BTreeMap::new();
        files(b, &base, &log, &mut before, &base);

        c.send(json!({"id": 1, "method": "__test_advance", "params": {"ms": 60_000}}));
        let (answer, frames) = c.answer(1);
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
        let named =
            |o: &String| ALLOWED.iter().any(|(n, ..)| n == o) || DEBT.iter().any(|(n, _)| n == o);
        let unknown: Vec<&String> = origins.iter().filter(|o| !named(o)).collect();
        assert!(
            unknown.is_empty(),
            "woken in an idle minute, and in neither table: {unknown:?} (all: {origins:?})"
        );
        let stale: Vec<&str> = DEBT
            .iter()
            .map(|(n, _)| *n)
            .filter(|n| !origins.iter().any(|o| o == n))
            .collect();
        assert!(
            stale.is_empty(),
            "in DEBT, and no longer woken: drop them {stale:?}"
        );
        for (origin, class, why) in ALLOWED {
            assert!(CLASSES.contains(class), "{origin}: unknown class {class}");
            assert!(!why.is_empty(), "{origin}: no reason");
        }

        let mut after = BTreeMap::new();
        files(b, &base, &log, &mut after, &base);
        assert_eq!(before, after, "a file changed in an idle minute");
        hub.end(b);
    })
    .unwrap();
}
