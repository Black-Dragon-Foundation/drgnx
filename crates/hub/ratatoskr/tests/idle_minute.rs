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
//! The test runs twice: with no runner, and with the hub's own runner up (its bundle copied beside the binary, its health
//! check passed). The second run has [`DEBT_RUNNER`] and [`WRITES_RUNNER`]: what the runner's own timers wake and write
//! (the plan's batch 8). The hub's queue wakes on no tick there: the one deadline it waits for is the day's retention.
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
        "runners:link-write",
        "peer-may-vanish",
        "a runner's machine that is switched off or whose cable is pulled sends no notice: the hub's `ping` every 10 s and the missing `pong` are how the link's loss is found",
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

/// A file that changes in the idle minute of a hub WITH a local runner: what the runner writes by itself (its register of
/// the disk, a line of its guard on the hub's stderr). The runner's own ticks and writes are the plan's batch 8.
const WRITES_RUNNER: &[(&str, &str)] = &[
    (
        "s/drgnx/hub/runner/register.json",
        "2026-12-15-runners-repair.md batch 8: the runner writes its register on its own 2 s and 10 s timers; it writes it when a number changes (an event)",
    ),
    (
        "hub-1.err",
        "2026-12-15-runners-repair.md batch 8: the runner's guard says on stderr that it keeps the hub's pins until it hears again, at its own timer; it says it once, when the state changes",
    ),
];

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

/// A woken origin of a hub WITH a local runner that is a tick an event can replace: the runner's own timers (its `ready`
/// every 2 s, its look at its units, its 10 s `ping`, its telemetry), which are the plan's batch 8. Each entry names the
/// plan file that owns the fix; an entry that no longer wakes fails the test.
const DEBT_RUNNER: &[(&str, &str)] = &[];

/// The bundle of the hub BIN: the `sleipnir` built beside it (one workspace build, so one commit), copied as
/// `<root>/bundle/<arch>/sleipnir`, the place the hub's own runner is installed from. The test fails, and does not skip,
/// where the build has no `sleipnir` beside the hub: a skipped idle minute is no proof.
fn own_bundle(b: &saman::Blocking, root: &Root) -> String {
    let bin = Path::new(support::BIN);
    let sleipnir = eitri::fs::canonicalize(b, bin.parent().unwrap().join("sleipnir"))
        .unwrap_or_else(|e| panic!("no `sleipnir` beside the hub binary {bin:?}: {e}"));
    let dir = root.dir.path().join("bundle");
    let arch = dir.join(std::env::consts::ARCH);
    eitri::fs::create_dir_all(b, &arch).unwrap();
    // a copy, not a link: the hub never follows a link in the bundle's path
    eitri::fs::copy(b, &sleipnir, arch.join("sleipnir")).unwrap();
    dir.display().to_string()
}

/// The hub's log text: every file of its log folder.
fn log_text(b: &saman::Blocking, log: &Path) -> String {
    let Ok(entries) = eitri::fs::read_dir(b, log) else {
        return String::new();
    };
    entries
        .filter_map(|e| e.ok())
        .filter_map(|e| eitri::fs::read_to_string(b, e.path()).ok())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Waits until the hub's own runner `local` has passed its check (the hub's log says it), so that its start-up frames are
/// not in the minute. The look ends after 3000 looks (30 s) and then says what the log and the hub's stderr held.
fn wait_local_runner(b: &saman::Blocking, log: &Path, dir: &Path) {
    let mut looks = 0;
    let passed = skuld::wait_until("the local runner's check", 60, || {
        looks += 1;
        let seen = log_text(b, log).contains("local: the health check passed");
        (seen || looks >= 3000).then_some(seen)
    });
    assert!(
        passed,
        "the hub's own runner `local` did not pass its check before the minute (hub stderr: {})",
        eitri::fs::read_to_string(b, dir.join("hub-1.err")).unwrap_or_default()
    );
}

#[test]
fn an_idle_hub_wakes_only_what_the_tables_name_and_sends_and_writes_nothing() {
    idle_minute(false);
}

/// The same minute with the hub's own runner installed and passed: the queue is idle with a runner (F3 of the runners
/// audit: it ticked every 2 s for good), so `exec:queue-tick` and the queue's clock do not wake, and the hub sends no frame
/// on its own. What the runner itself wakes is named in [`DEBT_RUNNER`].
#[test]
fn an_idle_hub_with_a_local_runner_wakes_only_what_the_tables_name() {
    idle_minute(true);
}

/// One idle minute of a hub, with its own runner or with none.
fn idle_minute(runner: bool) {
    saman::entry(move |b| {
        let mut root = Root::new(b);
        // This machine runs a local runner only where the hub finds a built runner bundle: `DRGNX_RUNNER_BUNDLES`, else
        // `bundle/` beside the hub's own build folder, which a build machine may or may not have. A hub with no runner
        // names a bundle folder that does not exist, whatever the build folder holds; one with a runner names the bundle
        // made from the `sleipnir` beside the hub binary.
        let bundles = if runner {
            own_bundle(b, &root)
        } else {
            root.dir.path().join("no-bundles").display().to_string()
        };
        root.extra.push(("DRGNX_RUNNER_BUNDLES".into(), bundles));
        let socket = root.socket(b);
        // the sequencer (it means the test clock too): `__test_barrier` is the hub's own word that its start-up work
        // (the history store, the first mirror render) is done and every task is parked, so what the minute writes is
        // idle work and not the start's
        let mut hub = Hub::start_with(b, &root, 1, &["--test-sequencer"]);
        hub.wait_ready(b, &socket);
        if runner {
            wait_local_runner(b, &root.log_dir(), root.dir.path());
        }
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
        let debt: Vec<(&str, &str)> = if runner {
            DEBT.iter().chain(DEBT_RUNNER).copied().collect()
        } else {
            DEBT.to_vec()
        };
        let errors = table_errors(&origins, ALLOWED, &debt);
        assert!(errors.is_empty(), "{errors:?} (all woken: {origins:?})");

        let mut after = BTreeMap::new();
        files(b, &base, &log, &mut after, &base);
        let wrote = changed(&before, &after);
        let writes: Vec<(&str, &str)> = if runner {
            WRITES.iter().chain(WRITES_RUNNER).copied().collect()
        } else {
            WRITES.to_vec()
        };
        let mut named: Vec<String> = writes.iter().map(|(p, _)| (*p).to_string()).collect();
        named.sort();
        assert_eq!(
            wrote, named,
            "the files that changed in an idle minute, and the files WRITES names"
        );
        for (p, owner) in &writes {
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
