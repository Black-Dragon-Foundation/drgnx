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
//! The jobs are a service, a process of its own with a clock of its own (`DRGNX_TEST_SERVICE_CLOCK`): it lives the same
//! minute, second by second beside the hub, and has its own tables, [`SERVICE_ALLOWED`] and [`SERVICE_DEBT`]. What it
//! tells the hub in the minute shows as the hub's frame or write.
//!
//! The test runs twice: with no runner, and with this machine's own runner up (its bundle copied beside the binary, its
//! health check passed). The second run has [`DEBT_RUNNER`] and [`WRITES_RUNNER`]: what the runner's own timers wake and
//! write (the plan's batch 8). The service's queue wakes on no tick there: the one deadline it waits for is the day's
//! retention.
//! A third hub has adopted mirrors, and a config folder. The first two start on a new folder with neither, so the pass over
//! the mirrors asks the store no write there, and the loop of a hub that each empty write woke again (its commit, the
//! folder's word, the next pass) cannot start in them. The commits of work.db are counted in every minute, beside the
//! sizes of the files.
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

/// A woken origin of the hub that is a timer no event can replace: (origin, class, why).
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

/// A woken origin of the hub that is a tick an event can replace: (origin, the plan file that owns the fix and what
/// replaces it).
const DEBT: &[(&str, &str)] = &[(
    "runner:tick",
    "2026-12-15-runners-repair.md: the step of each running job wakes on the job's event",
)];

/// [`ALLOWED`] of the jobs service's process.
const SERVICE_ALLOWED: &[(&str, &str, &str)] = &[
    (
        "browser:nevers",
        "peer-may-vanish",
        "the kernel sends no notice of an address change here, and a podman machine's control ports have no change event",
    ),
    (
        "runners:link-write",
        "peer-may-vanish",
        "a runner's machine that is switched off or whose cable is pulled sends no notice: the service's `ping` every 10 s and the missing `pong` are how the link's loss is found",
    ),
];

/// [`DEBT`] of the jobs service's process: none.
const SERVICE_DEBT: &[(&str, &str)] = &[];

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

/// A file that changes in the idle minute of a hub WITH a local runner, beyond [`WRITES`]: none now. The runner's register
/// changes in the start's tail, which the minute does not include, and its lines go to its own log (`serve.err`, as a
/// runner process's stderr goes to its own pipe), never to the hub's stderr; an entry here names the plan file that owns
/// the runner's own writes (the plan's batch 8) if one shows again.
const WRITES_RUNNER: &[(&str, &str)] = &[];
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

/// The size of each file under DIR (keyed by its path from DIR), the logs excepted (the log folders of the hub and of the
/// jobs service, and the in-process runner's `serve.err`): a store written, a file made or a file changed shows as a difference.
fn files(
    b: &saman::Blocking,
    dir: &Path,
    logs: &[&Path],
    out: &mut BTreeMap<String, u64>,
    from: &Path,
) {
    let mut entries: Vec<_> = eitri::fs::read_dir(b, dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    entries.sort();
    for p in entries {
        if logs.contains(&p.as_path()) {
            continue;
        }
        if eitri::fs::is_dir(b, &p) {
            files(b, &p, logs, out, from);
        } else if let Ok(m) = eitri::fs::metadata(b, &p) {
            out.insert(p.strip_prefix(from).unwrap().display().to_string(), m.len());
        }
    }
}

/// The place of the jobs service's log under the root.
const SERVICE_LOG: &str = "s/drgnx/hub/service/runners";

/// One of the two processes of the minute: its tables, and what woke in it.
struct Side {
    /// Its name for `__test_advance`; none is the hub.
    service: Option<&'static str>,
    allowed: &'static [(&'static str, &'static str, &'static str)],
    debt: Vec<(&'static str, &'static str)>,
    /// The origins of each second of its start's tail.
    tail: Vec<Vec<String>>,
    /// Each origin with the seconds at which it woke: a one-shot after the start shows one, a tick shows them all.
    woke_at: BTreeMap<String, Vec<u64>>,
}

impl Side {
    /// The hub, and the jobs service; with a local RUNNER, what its own timers wake is in the table of the service.
    fn both(runner: bool) -> [Side; 2] {
        let of_runner = if runner { DEBT_RUNNER } else { &[] };
        let side = |service, allowed, debt: Vec<_>| Side {
            service,
            allowed,
            debt,
            tail: Vec::new(),
            woke_at: BTreeMap::new(),
        };
        [
            side(
                Some("runners"),
                SERVICE_ALLOWED,
                SERVICE_DEBT.iter().chain(of_runner).copied().collect(),
            ),
            side(None, ALLOWED, DEBT.to_vec()),
        ]
    }

    fn name(&self) -> &'static str {
        self.service.unwrap_or("hub")
    }

    /// A second on this process's clock, as the call ID: the answer, and the frames that came before it.
    fn second(&self, c: &mut Client, id: u64) -> (serde_json::Value, Vec<serde_json::Value>) {
        let mut params = json!({"ms": 1_000});
        if let Some(service) = self.service {
            params["service"] = json!(service);
        }
        c.send(json!({"id": id, "method": "__test_advance", "params": params}));
        c.answer(id)
    }
}

/// A woken origin of a jobs service WITH a local runner that is a tick an event can replace: the runner's own timers (its `ready`
/// every 2 s, its look at its units, its 10 s `ping`, its telemetry), which are the plan's batch 8. Each entry names the
/// plan file that owns the fix; an entry that no longer wakes fails the test.
const DEBT_RUNNER: &[(&str, &str)] = &[];

/// The bundle of the hub BIN: the `sleipnir` built beside it (one workspace build, so one commit), copied as
/// `<root>/bundle/<arch>/sleipnir`, the place the hub's own runner is installed from. The test fails, and does not skip,
/// where the build has no `sleipnir` beside the hub: a skipped idle minute is no proof.
fn own_bundle(b: &saman::Blocking, root: &Root) -> String {
    let bin = Path::new(support::BIN);
    let sleipnir = eitri::fs::canonicalize(b, skuld::workspace_bin("sleipnir", None, None))
        .unwrap_or_else(|e| panic!("no `sleipnir` beside the hub binary {bin:?}: {e}"));
    let dir = root.dir.path().join("bundle");
    let arch = dir.join(std::env::consts::ARCH);
    eitri::fs::create_dir_all(b, &arch).unwrap();
    // a copy, not a link: the hub never follows a link in the bundle's path
    eitri::fs::copy(b, &sleipnir, arch.join("sleipnir")).unwrap();
    // the install refuses a bundle that lacks a listed file (audit A8), and the health canary needs the two helpers
    // beside `sleipnir` (A9); the minute runs no keyed, traced or proxied job, so their bytes are never run
    let px = format!("drgnx-px-{}-linux-musl", std::env::consts::ARCH);
    for helper in ["drgnx-key", "drgnx-njosn", "drgnx-view", px.as_str()] {
        eitri::replace_file(b, &arch.join(helper), b"not run in the idle minute").unwrap();
    }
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

/// Whether each attempt under JOBS, the runner's jobs, is closed in its record: the runner writes that when the hub has
/// its result, which is after the hub's word that the check passed. It is the record's last write, and not the runner's: the
/// attempt's scratch goes after it, and the register reads the folder's size again. Its loop says when that is done
/// (`__test_runner_rest`).
fn attempts_closed(b: &saman::Blocking, jobs: &Path) -> bool {
    eitri::fs::read_dir(b, jobs)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| eitri::fs::read_to_string(b, e.path().join("attempt.json")).ok())
        .all(|t| {
            serde_json::from_str::<serde_json::Value>(&t)
                .is_ok_and(|v| v["record"]["phase"].get("Closed").is_some())
        })
}

/// Waits until this machine's own runner `local` has passed its check (the log of the jobs service says it) and has closed
/// its attempt, so that its start-up frames and writes are not in the minute. The look ends after 3000 looks (30 s) and
/// then says what that log and the hub's stderr held.
fn wait_local_runner(b: &saman::Blocking, dir: &Path) {
    let log = dir.join(SERVICE_LOG);
    let jobs = dir.join("s/drgnx/hub/runner/jobs");
    let mut looks = 0;
    let passed = skuld::wait_until("the local runner's check", 60, || {
        looks += 1;
        let seen = log_text(b, &log).contains("local: the health check passed")
            && attempts_closed(b, &jobs);
        (seen || looks >= 3000).then_some(seen)
    });
    assert!(
        passed,
        "the runner `local` did not pass its check and close its attempt before the minute (the service's log: {}; hub stderr: {})",
        log_text(b, &log),
        eitri::fs::read_to_string(b, dir.join("hub-1.err")).unwrap_or_default()
    );
}

#[test]
fn an_idle_hub_wakes_only_what_the_tables_name_and_sends_and_writes_nothing() {
    idle_minute(false, None, false);
}

/// The same minute of a hub that has adopted the files of an org folder as mirrors, with no change of any of them: the
/// hub commits nothing and wakes nothing for them. A pass over the mirrors asks the store one write for each, and a hub
/// whose empty writes were committed was woken by its own commit (the folder watch) to the next pass, for good. The other
/// minutes have no mirror, so no pass of theirs asks a write: none of them can see it.
#[test]
fn an_idle_hub_with_adopted_mirrors_commits_nothing() {
    idle_minute(false, None, true);
}

/// The same minute with this machine's own runner installed and passed: the queue is idle with a runner (F3 of the runners
/// audit: it ticked every 2 s for good), so `exec:queue-tick` and the queue's clock do not wake in the jobs service, and
/// the hub sends no frame on its own. What the runner itself wakes is named in [`DEBT_RUNNER`].
#[test]
fn an_idle_hub_with_a_local_runner_wakes_only_what_the_tables_name() {
    idle_minute(true, None, false);
}

/// The line that the in-process runner writes in the minute, from a thread that its `serve` started.
const RUNNER_LINE: &str = "idle-minute: a line of the local runner";

/// The same minute, in which a thread that the in-process runner's `serve` started writes a line (`__test_runner_line`,
/// at second 30), as its own threads do at any time: the line goes to the runner's `serve.err`, as a runner process's
/// stderr goes to its own pipe. It never goes to the log of the jobs service, whose process the runner is in, nor to the
/// hub's stderr, which that process has too and which is a file of the hub that changes (the flake of this test, whose
/// thread was not on the test's sequencer).
#[test]
fn an_idle_hub_with_a_local_runner_keeps_the_runners_lines_off_its_stderr() {
    idle_minute(true, Some(30), false);
}

/// Two plans of an org folder in ROOT, adopted as mirrors through C (call 3).
fn adopt_two_plans(b: &saman::Blocking, c: &mut Client, root: &Path) {
    let org = eitri::fs::canonicalize(b, root).unwrap().join("org");
    let plans = org.join("docs/plans/drgnx");
    eitri::fs::create_dir_all(b, &plans).unwrap();
    let paths = ["p.md", "q.md"].map(|name| plans.join(name));
    for p in &paths {
        eitri::fs::write(
            b,
            p,
            "# P\n\n### Task 1: a\n\n**Status:** review — built\n\n- [ ] x\n",
        )
        .unwrap();
    }
    c.send(json!({"id": 3, "method": "records/adopt", "params": {"root": org, "paths": paths}}));
    let (adopted, _) = c.answer(3);
    assert_eq!(
        adopted["result"]["adopted"].as_array().map(Vec::len),
        Some(2),
        "{adopted}"
    );
}

/// The commits of work.db so far, as `status` (call ID) counts them.
fn commits(c: &mut Client, id: u64) -> u64 {
    c.send(json!({"id": id, "method": "status"}));
    let (status, _) = c.answer(id);
    status["result"]["store"]["batches"]
        .as_u64()
        .unwrap_or_else(|| panic!("the status counts no commits: {status}"))
}

/// One idle minute of a hub, with its own runner or with none, and with adopted MIRRORS or with none; with a second
/// LINE_AT, the runner writes [`RUNNER_LINE`] at that second.
fn idle_minute(runner: bool, line_at: Option<u64>, mirrors: bool) {
    saman::entry(move |b| {
        // the service first in each second: what it tells the hub is in the hub's same second or a later one
        let mut sides = Side::both(runner);
        let mut root = Root::new(b);
        root.extra
            .push(("DRGNX_TEST_SERVICE_CLOCK".into(), "runners".into()));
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
        // a home in use has a config folder; the other two minutes are a new home's, which has none
        if mirrors {
            eitri::fs::create_dir_all(b, root.dir.path().join("h/c")).unwrap();
        }
        let socket = root.socket(b);
        // the sequencer (it means the test clock too): `__test_barrier` is the hub's own word that its start-up work
        // (the history store, the first mirror render) is done and every task is parked, so what the minute writes is
        // idle work and not the start's
        let mut hub = Hub::start_with(b, &root, 1, &["--test-sequencer"]);
        hub.wait_ready(b, &socket);
        if runner {
            wait_local_runner(b, root.dir.path());
        }
        let seq = Arc::new(AtomicU64::new(0));
        let mut c = Client::gated(b, &socket, &seq);
        c.hello(b, &socket);
        if mirrors {
            adopt_two_plans(b, &mut c, root.dir.path());
        }
        c.send(json!({"id": 1, "method": "__test_barrier"}));
        let (settled, _) = c.answer(1);
        assert_eq!(settled["result"]["busy"], json!([]), "{settled}");
        // the start's tail, second by second in both processes, until a second wakes only what the tables name in both; its
        // frames are the start's
        for second in 1..=TAIL_SECONDS + 1 {
            assert!(
                second <= TAIL_SECONDS,
                "the start's wakes did not end in {TAIL_SECONDS} s (each second's origins): {:?}",
                sides.each_ref().map(|s| (s.name(), &s.tail))
            );
            let mut ended = true;
            for (n, side) in sides.iter_mut().enumerate() {
                let (answer, _) = side.second(&mut c, (second * 10 + n) as u64);
                let woke = origins_of(&answer);
                ended &= start_tail_ended(&woke, side.allowed, &side.debt);
                side.tail.push(woke);
            }
            if ended {
                break;
            }
        }
        if runner {
            // the attempt is closed, so the loop has its `done`: when it rests, everything that the end set off is written
            c.send(json!({"id": 3, "method": "__test_runner_rest"}));
            let (rests, _) = c.answer(3);
            assert_eq!(rests["result"], json!(true), "no local runner rests: {rests}");
        }
        c.send(json!({"id": 2, "method": "__test_barrier"}));
        let (settled, _) = c.answer(2);
        assert_eq!(settled["result"]["busy"], json!([]), "{settled}");
        let (log, base) = (root.log_dir(), root.dir.path().to_path_buf());
        // the in-process runner's log: its lines, as a runner process's stderr pipe holds them
        let runner_log = base.join("s/drgnx/hub/runner/serve.err");
        let service_log = base.join(SERVICE_LOG);
        let logs = [log.as_path(), service_log.as_path(), runner_log.as_path()];
        // the commits are counted too: a log that a checkpoint emptied is written again from its start, at the same size
        let commits_before = commits(&mut c, 4);
        let mut before = BTreeMap::new();
        files(b, &base, &logs, &mut before, &base);
        // the hub's stderr before the minute: a line the minute adds (a warning of the hub, or of the jobs service and the
        // local runner in it, which have the same stderr) is quoted in the failure, so the writer is named
        let stderr_at_start = eitri::fs::read_to_string(b, base.join("hub-1.err")).unwrap_or_default();
        assert!(
            !mirrors || !stderr_at_start.contains("is not watched"),
            "the hub watches work.db's folder: {stderr_at_start}"
        );

        // work.db's folder says nothing in the minute: the hub looks at the file at each word of it, so a look that raised
        // a word itself would go on for good, and it wakes no timer and changes no size
        assert!(
            eitri::fs::present(b, base.join("d/work.db")),
            "work.db is in the folder that is watched"
        );
        let (words, heard) = eitri::watch::watch(eitri::watch::Spec {
            path: base.join("d"),
            kinds: eitri::watch::Kinds::CHANGES,
            recursive: false,
        })
        .unwrap();

        // the minute in steps of a second: after each one the files are read again, so a file that changed is tied to the
        // step (and the origins woken in it) where it changed first
        let mut first_change: BTreeMap<String, (u64, Vec<String>)> = BTreeMap::new();
        let mut last = before.clone();
        let mut frames_seen = Vec::new();
        for step in 1..=60u64 {
            let mut woke_now = Vec::new();
            for (n, side) in sides.iter_mut().enumerate() {
                let (answer, frames) = side.second(&mut c, 1000 * (n as u64 + 1) + step);
                let r = &answer["result"];
                assert_eq!(r["busy"], json!([]), "{}: {answer}", side.name());
                assert_eq!(r["unnamed"], json!(0), "{}: {answer}", side.name());
                frames_seen.extend(frames);
                for o in origins_of(&answer) {
                    woke_now.push(format!("{}: {o}", side.name()));
                    side.woke_at.entry(o).or_default().push(step);
                }
            }
            if line_at == Some(step) {
                let id = 5000 + step;
                c.send(json!({"id": id, "method": "__test_runner_line", "params": {"text": RUNNER_LINE}}));
                let (said, frames) = c.answer(id);
                assert_eq!(said["result"], json!(true), "the runner wrote no line: {said}");
                frames_seen.extend(frames);
            }
            let mut now = BTreeMap::new();
            files(b, &base, &logs, &mut now, &base);
            for f in changed(&last, &now) {
                first_change.entry(f).or_insert((step, woke_now.clone()));
            }
            last = now;
        }
        // what the service said last and the hub has not taken yet
        c.send(json!({"id": 6, "method": "__test_barrier"}));
        let (settled, frames) = c.answer(6);
        assert_eq!(settled["result"]["busy"], json!([]), "{settled}");
        // the barrier's own mark is no frame of the hub's work
        frames_seen.extend(frames.into_iter().filter(|f| f["event"] != "__test_marker"));

        assert!(
            frames_seen.is_empty(),
            "frames sent in an idle minute: {frames_seen:?}"
        );
        // the OS's word of the adoption's own commits comes in real time, which the hub's clock does not wait for: what it
        // wakes may fall in the minute's first seconds. A loop wakes it in the later ones too
        if mirrors {
            for side in &mut sides {
                side.woke_at
                    .retain(|_, at| at.iter().any(|s| *s > TAIL_SECONDS as u64));
            }
        }
        // the checks are one answer, so a run that fails shows every cause at once
        let mut problems = Vec::new();
        for side in &sides {
            let origins: Vec<String> = side.woke_at.keys().cloned().collect();
            let errors = table_errors(&origins, side.allowed, &side.debt);
            problems.extend(errors.iter().map(|e| format!("{}: {e}", side.name())));
        }
        let committed = commits(&mut c, 5) - commits_before;
        if committed > 0 {
            problems.push(format!(
                "work.db had {committed} commits in an idle minute"
            ));
        }
        // the words come in their order: a folder of the test's own is the last one (one word, where a file's atomic write
        // would say its temporary name first)
        let mine = base.join("d/the-minute-ends-here");
        eitri::fs::create_dir(b, &mine).unwrap();
        let mut said = BTreeMap::new();
        loop {
            let word = saman::recv_timeout(b, &heard, std::time::Duration::from_secs(30))
                .expect("the test's own file is heard");
            if word.path == mine {
                break;
            }
            *said.entry(word.path).or_insert(0u64) += 1;
        }
        drop(words);
        if !said.is_empty() {
            problems.push(format!(
                "work.db's folder said in an idle minute (each file, how often): {said:?}"
            ));
        }
        let wrote = changed(&before, &last);
        let writes: Vec<(&str, &str)> = if runner {
            WRITES.iter().chain(WRITES_RUNNER).copied().collect()
        } else {
            WRITES.to_vec()
        };
        let mut named: Vec<String> = writes.iter().map(|(p, _)| (*p).to_string()).collect();
        named.sort();
        if wrote != named {
            let stderr_now = eitri::fs::read_to_string(b, base.join("hub-1.err")).unwrap_or_default();
            let added = stderr_now
                .strip_prefix(stderr_at_start.as_str())
                .unwrap_or(stderr_now.as_str());
            problems.push(format!(
                "the files that changed in an idle minute: {wrote:?}; the files WRITES names: {named:?}; each file changed first at (second, origins woken then): {first_change:?}; the hub's stderr lines written in the minute: {added:?}"
            ));
        }
        if line_at.is_some() {
            let held = eitri::fs::read_to_string(b, &runner_log).unwrap_or_default();
            if !held.contains(RUNNER_LINE) {
                problems.push(format!(
                    "the runner's line is not in its own log {runner_log:?}, which holds: {held:?}"
                ));
            }
            if log_text(b, &service_log).contains(RUNNER_LINE) {
                problems.push("the runner's line is in the log of the jobs service".into());
            }
        }
        assert!(
            problems.is_empty(),
            "{problems:#?} (of each process, each origin with the seconds at which it woke, and each second's origins of the start's tail: {:?})",
            sides.each_ref().map(|s| (s.name(), &s.woke_at, &s.tail))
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
