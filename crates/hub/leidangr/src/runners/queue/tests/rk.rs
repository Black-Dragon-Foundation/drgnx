//! Recorded keys, phase 2: the key facts of a runner, as its probe tells them and as the hub keeps them.
//!
//! test-pattern: [D] pure: a queue fed by hand (`test_queue`), frames as a runner would send them.

use super::*;
use sleipnir::proto::Facts;

fn facts(pairs: &[(&str, &str)]) -> Facts {
    Facts {
        key_facts: pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
        ..Facts::default()
    }
}

fn map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    facts(pairs).key_facts
}

fn probe(facts: Option<Facts>) -> Frame {
    Frame::ProbeResult {
        facts,
        missing: vec![],
        limits: None,
        features: vec![],
        mem_available_mib: 8192,
    }
}

/// What the hub holds of runner RUNNER's key facts.
fn held(q: &Queue, runner: &str) -> Option<BTreeMap<String, String>> {
    let name = runner.to_string();
    q.core(move |st| st.runners.get(&name).and_then(|r| r.key_facts.clone()))
}

/// Runner NAME of trust TRUST and architecture ARCH, linked, with the key facts PAIRS from its probe.
fn runner(q: &Arc<Queue>, name: &str, trust: RunnerTrust, arch: &str, pairs: &[(&str, &str)]) {
    prove(q, name);
    q.add_runner_on_owner(
        RemoteRunner {
            trust,
            arch: arch.into(),
            ..remote(name, 600)
        },
        Session::start(name, Default::default(), idle(), q.route(), q.link_events()),
    );
    hello(q, name, true, 100);
    frame(q, name, probe(Some(facts(pairs))), 101);
}

/// BODY over a queue that is fed by hand, inside a runtime (the queue's owner asks for one).
fn on_queue(body: impl FnOnce(&Arc<Queue>)) {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            body(&q);
        })
    })
    .unwrap();
}

// [D] pure: each probe-result replaces the key facts whole: a fact that the second probe lacks is gone
#[test]
fn a_probe_result_replaces_the_key_facts_whole() {
    on_queue(|q| {
        add(q, "r1", 600);
        hello(q, "r1", true, 100);
        assert_eq!(held(q, "r1"), None, "before its first probe");
        frame(
            q,
            "r1",
            probe(Some(facts(&[("kernel", "7.3"), ("gpu", "a")]))),
            101,
        );
        assert_eq!(held(q, "r1"), Some(map(&[("kernel", "7.3"), ("gpu", "a")])));
        frame(q, "r1", probe(Some(facts(&[("kernel", "7.4")]))), 102);
        assert_eq!(held(q, "r1"), Some(map(&[("kernel", "7.4")])));
    });
}

// [D] pure: a probe that has no facts, or that read none, makes the key facts unknown: no lookup is made on a guess
#[test]
fn a_probe_without_facts_makes_the_key_facts_unknown() {
    on_queue(|q| {
        add(q, "r1", 600);
        hello(q, "r1", true, 100);
        frame(q, "r1", probe(Some(facts(&[("kernel", "7.3")]))), 101);
        assert!(held(q, "r1").is_some());
        frame(q, "r1", probe(None), 102);
        assert_eq!(held(q, "r1"), None, "no facts at all");
        frame(q, "r1", probe(Some(facts(&[("kernel", "7.3")]))), 103);
        frame(q, "r1", probe(Some(facts(&[]))), 104);
        assert_eq!(held(q, "r1"), None, "facts with none read");
    });
}

// [D] pure: the user's own runners of the architecture give each distinct value once; a runner of another
// architecture and a shared runner never count
#[test]
fn key_facts_of_gives_each_value_once_and_only_own_runners_of_the_arch() {
    on_queue(|q| {
        let a = [("kernel", "7.3"), ("gpu", "a")];
        runner(q, "r1", RunnerTrust::Mine, "x86_64", &a);
        runner(q, "r2", RunnerTrust::Mine, "x86_64", &a);
        runner(q, "r3", RunnerTrust::Mine, "aarch64", &[("kernel", "7.3")]);
        runner(q, "r4", RunnerTrust::Shared, "x86_64", &[("kernel", "9.9")]);
        assert_eq!(
            q.core(|st| Queue::key_facts_of(st, "x86_64")),
            vec![map(&a)]
        );
        assert_eq!(
            q.core(|st| Queue::key_facts_of(st, "aarch64")),
            vec![map(&[("kernel", "7.3")])]
        );
        runner(q, "r5", RunnerTrust::Mine, "x86_64", &[("kernel", "7.4")]);
        assert_eq!(
            q.core(|st| Queue::key_facts_of(st, "x86_64")),
            vec![map(&a), map(&[("kernel", "7.4")])],
            "sorted"
        );
    });
}

// ---- the lookup and the record of a traced stage -------------------------------------------------------------------

use forseti::passkey::TreeFile;
use forseti::recorded::{Fact, Outcome, Read, ReadKind, Recorded, UnitReads};
use forseti::stage::StageId;

/// The identity of the traced stage of the unit jobs (it names the kernel fact).
fn traced_id() -> StageId {
    StageId {
        recorded: Some(vec![Fact::Kernel]),
        ..unit_stage(forseti::Role::Author)
    }
}

/// The fixed part of the traced stage at the kernel KERNEL.
fn fixed_at(kernel: &str) -> String {
    traced_id().fixed_part(&map(&[("kernel", kernel)])).unwrap()
}

/// A job of the traced stage on the tree TREE with the files FILES.
fn traced_job(id: &str, tree: &str, files: Vec<TreeFile>) -> Submit {
    let mut s = unit_job_as(id, forseti::Role::Author);
    let pack = s.place.pack.as_mut().unwrap();
    pack.stage_id = traced_id();
    pack.tree_key = tree.into();
    let uc = pack.units.as_mut().unwrap();
    uc.tree_key = tree.into();
    uc.files = Some(Arc::new(files));
    s
}

/// What the recorder of a job that read the file of each unit says, at the kernel KERNEL.
fn recording(kernel: &str) -> serde_json::Value {
    let reads = |p: &str| UnitReads {
        reads: vec![Read {
            path: p.into(),
            kind: ReadKind::Content,
        }],
        ..UnitReads::default()
    };
    serde_json::to_value(Recorded {
        outcome: Outcome::Complete,
        stage_wide: vec![],
        units: BTreeMap::from([("u1".into(), reads("u1/f")), ("u2".into(), reads("u2/f"))]),
        compile: BTreeMap::new(),
        facts: map(&[("kernel", kernel)]),
        counts: BTreeMap::new(),
        aborted: 0,
        answer_ns: vec![],
    })
    .unwrap()
}

/// Attempt R of runner r1 ends passed, with the recording REC in its result.
fn finished_recorded(q: &Queue, r: &JobRef, rec: serde_json::Value) {
    let rows: Vec<serde_json::Value> = ["u1::t", "u2::t"]
        .iter()
        .map(|n| json!({"name": n, "verdict": "pass"}))
        .collect();
    let result = json!({"verdict": "Pass", "wall_s": 1.0, "rows": rows, "recorded": rec});
    frame(
        q,
        "r1",
        Frame::Finished {
            r: r.clone(),
            result,
        },
        110,
    );
}

/// Whether the store holds a manifest of UNIT of the traced stage at the kernel KERNEL that holds in FILES.
fn manifest_of(q: &Queue, unit: &str, kernel: &str, files: Vec<TreeFile>) -> bool {
    let (unit, fixed) = (unit.to_string(), fixed_at(kernel));
    q.core(move |st| {
        st.store
            .manifest_hit(&traced_id().digest(), &unit, &fixed, &files, 4)
            .is_some()
    })
}

/// The `probe` frames runner RUNNER was sent up to now (read up to a `ping` sent after them).
async fn probes_heard(
    b: &saman::Blocking,
    q: &Queue,
    runner: &str,
    lines: &mut tokio::io::Lines<tokio::io::BufReader<tokio::io::DuplexStream>>,
    mark: u64,
) -> usize {
    q.settle(b);
    let name = runner.to_string();
    assert!(q.core(move |st| {
        st.runners[&name]
            .session
            .send(Frame::Ping { at: mark, ms: 0 })
    }));
    let mut n = 0;
    while let Some(line) = lines.next_line().await.unwrap() {
        let Ok(f) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        if f["t"] == "ping" && f["at"] == mark {
            return n;
        }
        if f["t"] == "probe" {
            n += 1;
        }
    }
    panic!("the link to {runner} ended");
}

// [D] pure: a runner whose key facts are not known gets no lookup, so every unit runs; the end records at the facts that
// the job measured
#[test]
fn a_runner_without_key_facts_runs_every_unit_and_the_end_records() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let (mut heard, _answer) = add_heard(&q, "r1");
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            let s = traced_job("x1", "t1", unit_files());
            let (r, plan) = listed_plan_on(
                b,
                &q,
                &mut heard,
                "r1",
                s,
                Listing {
                    text: "u1 u1\nu2 u2\n",
                    err: None,
                },
                1,
            )
            .await;
            assert_eq!(
                plan["argv"],
                json!(["run", "--package=u1", "--package=u2"]),
                "{plan:?}"
            );
            finished_recorded(&q, &r, recording("7.3"));
            assert!(manifest_of(&q, "u1", "7.3", unit_files()));
            assert!(manifest_of(&q, "u2", "7.3", unit_files()));
        })
    })
    .unwrap();
}

// [D] pure: the end of a traced job does no tree-sized work on the queue's owner thread (the control plane answers in 100
// ms): its evidence holds the recording whole and nothing made from it, and the job store's thread makes the manifests in
// the transaction of the end
#[test]
fn the_end_of_a_traced_job_computes_no_evidence_on_the_owner_thread() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let (mut heard, _answer) = add_heard(&q, "r1");
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            let s = traced_job("x1", "t1", unit_files());
            let (r, _plan) = listed_plan_on(
                b,
                &q,
                &mut heard,
                "r1",
                s,
                Listing {
                    text: "u1 u1\nu2 u2\n",
                    err: None,
                },
                1,
            )
            .await;
            let rows: Vec<serde_json::Value> = ["u1::t", "u2::t"]
                .iter()
                .map(|n| json!({"name": n, "verdict": "pass"}))
                .collect();
            let mut result = json!({
                "verdict": "Pass", "wall_s": 1.0, "rows": rows, "recorded": recording("7.3"),
            });
            let ev = q.core(move |st| Queue::evidence_of(st, "x1", &mut result, Some("r1")));
            let pending = ev
                .pending
                .as_ref()
                .expect("the recording waits for the store");
            assert_eq!(pending.passed.len(), 2);
            assert_eq!(
                ev.recorded,
                crate::runners::job::recorded::RecordedEvidence::default(),
                "nothing was made on the owner thread"
            );
            // the end still records, on the store's thread
            finished_recorded(&q, &r, recording("7.3"));
            assert!(manifest_of(&q, "u1", "7.3", unit_files()));
            assert!(manifest_of(&q, "u2", "7.3", unit_files()));
        })
    })
    .unwrap();
}

// [D] pure: a traced unit that passed with only foreign-view losses is green by the whole-tree pass: the queue's answer to
// `jobs green` (`green_by_tree`) names it, and its reads row says so; the unit with a clean recording is not named
#[test]
fn a_foreign_view_unit_is_green_by_the_tree_pass_and_the_queue_says_so() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let (mut heard, _answer) = add_heard(&q, "r1");
            hello(&q, "r1", true, 100);
            frame(&q, "r1", probe(Some(facts(&[("kernel", "7.3")]))), 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            let s = traced_job("x1", "t1", unit_files());
            let (r, _plan) = listed_plan_on(
                b,
                &q,
                &mut heard,
                "r1",
                s,
                Listing {
                    text: "u1 u1\nu2 u2\n",
                    err: None,
                },
                1,
            )
            .await;
            let mut rec: forseti::recorded::Recorded =
                serde_json::from_value(recording("7.3")).unwrap();
            rec.units.get_mut("u1").unwrap().losses = vec![forseti::recorded::Loss {
                reason: forseti::recorded::LossReason::ForeignView,
                path: None,
            }];
            finished_recorded(&q, &r, serde_json::to_value(rec).unwrap());
            let by_tree = q
                .green_by_tree(&traced_id(), "t1", &unit_files())
                .await
                .unwrap();
            assert_eq!(by_tree, ["u1"]);
            let rows = q.reads_rows("x1").await.unwrap().unwrap();
            let u1: forseti::recorded::UnitReport =
                serde_json::from_str(&rows.iter().find(|(u, _)| u == "u1").unwrap().1).unwrap();
            assert!(u1.tree_pass && !u1.recorded);
        })
    })
    .unwrap();
}

// [D] pure: a traced unit with a manifest that holds in the tree is left out of the command; the unit whose file changed
// runs. The manifest is the pass: no declared pass is read
#[test]
fn a_traced_unit_with_a_manifest_that_holds_is_left_out_of_the_argv() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let (mut heard, _answer) = add_heard(&q, "r1");
            hello(&q, "r1", true, 100);
            frame(&q, "r1", probe(Some(facts(&[("kernel", "7.3")]))), 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            let text = "u1 u1\nu2 u2\n";
            let first = Listing { text, err: None };
            let s = traced_job("x1", "t1", unit_files());
            let (r, plan) = listed_plan_on(b, &q, &mut heard, "r1", s, first, 1).await;
            assert_eq!(
                plan["argv"],
                json!(["run", "--package=u1", "--package=u2"]),
                "the first run"
            );
            finished_recorded(&q, &r, recording("7.3"));
            // the second tree: u2's file changed
            let files = vec![
                TreeFile::new("u1/f", 0o100644, "b1"),
                TreeFile::new("u2/f", 0o100644, "b9"),
            ];
            let s = traced_job("x2", "t2", files);
            let (_, plan) = listed_plan_on(b, &q, &mut heard, "r1", s, first, 2).await;
            assert_eq!(plan["argv"], json!(["run", "--package=u2"]), "{plan:?}");
        })
    })
    .unwrap();
}

// [D] pure: a job that ends at other key facts than its lookup records nothing, and the hub sends that runner one
// `probe`: the mismatch is the event
#[test]
fn facts_changed_sends_one_probe_to_that_runner() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let (mut heard, _answer) = add_heard(&q, "r1");
            hello(&q, "r1", true, 100);
            frame(&q, "r1", probe(Some(facts(&[("kernel", "7.3")]))), 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            let s = traced_job("x1", "t1", unit_files());
            let listing = Listing {
                text: "u1 u1\nu2 u2\n",
                err: None,
            };
            let (r, _) = listed_plan_on(b, &q, &mut heard, "r1", s, listing, 1).await;
            // what the hub sent before the job ended is not counted
            probes_heard(b, &q, "r1", &mut heard, 2).await;
            finished_recorded(&q, &r, recording("7.4"));
            assert_eq!(probes_heard(b, &q, "r1", &mut heard, 3).await, 1);
            assert!(!manifest_of(&q, "u1", "7.4", unit_files()));
            assert!(!manifest_of(&q, "u1", "7.3", unit_files()));
        })
    })
    .unwrap();
}

/// The two result rows of the traced job, from machine MACHINE (none: the row names none).
fn rows_from(machine: Option<&str>) -> Vec<serde_json::Value> {
    ["u1::t", "u2::t"]
        .iter()
        .map(|n| match machine {
            Some(m) => json!({"name": n, "verdict": "pass", "machine": m}),
            None => json!({"name": n, "verdict": "pass"}),
        })
        .collect()
}

/// The stored stage row of job ID (none: the job has no stage row).
async fn stage_row(q: &Queue, id: &str) -> Option<crate::runners::job::recorded::StageStats> {
    let rows = q.reads_rows(id).await.unwrap().unwrap_or_default();
    let (_, body) = rows.into_iter().find(|(u, _)| u.is_empty())?;
    Some(serde_json::from_str(&body).unwrap())
}

/// A traced job `x1` on runner r1 whose listing came when LISTED, ended with RESULT: how its stage row says its recording
/// ended.
async fn outcome_of_end(
    b: &saman::Blocking,
    listed: bool,
    result: serde_json::Value,
) -> Option<String> {
    let dir = tempfile::tempdir().unwrap();
    let (q, _rx) = test_queue(b, dir.path(), None, true);
    let (mut heard, _answer) = add_heard(&q, "r1");
    hello(&q, "r1", true, 100);
    ready(&q, "r1", 8000, &[], &[], 100);
    let s = traced_job("x1", "t1", unit_files());
    let r = if listed {
        let listing = Listing {
            text: "u1 u1\nu2 u2\n",
            err: None,
        };
        listed_plan_on(b, &q, &mut heard, "r1", s, listing, 1)
            .await
            .0
    } else {
        q.submit_on_owner(s, 100);
        q.tick(100);
        let r = current(&q, "x1");
        admitted(&q, "r1", &r, 64, 100);
        started(&q, "r1", &r, 100);
        r
    };
    frame(&q, "r1", Frame::Finished { r, result }, 110);
    stage_row(&q, "x1").await.map(|s| s.outcome)
}

// [D] pure: a traced stage's end that the hub cannot make evidence of says why in its stage row, one typed reason for
// each way. Before, each way ended with nothing: `jobs reads` said "no recording" and no warning came (x1a288c6ba1b2)
#[test]
fn a_traced_end_that_makes_no_evidence_stores_its_reason() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let ok = |rows| json!({"verdict": "Pass", "wall_s": 1.0, "rows": rows, "recorded": recording("7.3")});
            // the rows come from a machine that is not one of the user's runners: the host name of a runner whose
            // record has another name
            let r = ok(rows_from(Some("fedora")));
            assert_eq!(
                outcome_of_end(b, true, r).await.as_deref(),
                Some("not recorded (ForeignMachine)")
            );
            // the result has no recording at all
            let r = json!({"verdict": "Pass", "wall_s": 1.0, "rows": rows_from(None)});
            assert_eq!(
                outcome_of_end(b, true, r).await.as_deref(),
                Some("not recorded (NoRecording)")
            );
            // a recording that does not read
            let r = json!({
                "verdict": "Pass", "wall_s": 1.0, "rows": rows_from(None), "recorded": {"outcome": "nonsense"},
            });
            assert_eq!(
                outcome_of_end(b, true, r).await.as_deref(),
                Some("not recorded (BadRecording)")
            );
            // the job ended before its plan was made: no listing came
            assert_eq!(
                outcome_of_end(b, false, ok(rows_from(None))).await.as_deref(),
                Some("not recorded (NoPlan)")
            );
            // a job that did not end with a pass or a red has no recording to read
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            q.submit_on_owner(traced_job("x1", "t1", unit_files()), 100);
            let mut result = json!({"verdict": "Timeout", "wall_s": 1.0, "rows": rows_from(None)});
            let ev = q.core(move |st| Queue::evidence_of(st, "x1", &mut result, Some("r1")));
            assert_eq!(
                ev.recorded.stage.map(|s| s.outcome).as_deref(),
                Some("not recorded (DidNotEnd)")
            );
        })
    })
    .unwrap();
}

// [D] pure: the queue's owner thread does not read a traced job's recording (a recording is tree-sized: its read held the
// owner 1.4 s at each clippy or build end, 76 stalls of `runners-queue` in one hub log, 2026-12-20). The owner takes
// only the facts; the job store's thread reads the rest, so a recording whose units do not read still ends as
// `BadRecording` in the stage row
#[test]
fn the_owner_thread_leaves_a_traced_recording_unread() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let mut rec = recording("7.3");
            rec["units"] = json!("not a map");
            let result =
                json!({"verdict": "Pass", "wall_s": 1.0, "rows": rows_from(None), "recorded": rec});
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let (mut heard, _answer) = add_heard(&q, "r1");
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            let s = traced_job("x1", "t1", unit_files());
            let listing = Listing {
                text: "u1 u1\nu2 u2\n",
                err: None,
            };
            let (r, _) = listed_plan_on(b, &q, &mut heard, "r1", s, listing, 1).await;
            let mut on_owner = result.clone();
            let ev = q.core(move |st| Queue::evidence_of(st, "x1", &mut on_owner, Some("r1")));
            assert!(
                ev.pending.is_some() && ev.recorded.stage.is_none(),
                "the owner read the recording: {:?}",
                ev.recorded.stage
            );
            frame(&q, "r1", Frame::Finished { r, result }, 110);
            assert_eq!(
                stage_row(&q, "x1").await.map(|s| s.outcome).as_deref(),
                Some("not recorded (BadRecording)")
            );
        })
    })
    .unwrap();
}

// [D] pure: a stage that its runner could not trace (`Untraced`, with the runner's reason) reaches the stage row with
// that reason, and the warning of `jobs check` names it
#[test]
fn an_untraced_outcome_reaches_the_stage_row_with_its_reason() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let (mut heard, _answer) = add_heard(&q, "r1");
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            let s = traced_job("x1", "t1", unit_files());
            let listing = Listing {
                text: "u1 u1\nu2 u2\n",
                err: None,
            };
            let (r, _) = listed_plan_on(b, &q, &mut heard, "r1", s, listing, 1).await;
            let mut rec: forseti::recorded::Recorded =
                serde_json::from_value(recording("7.3")).unwrap();
            rec.outcome =
                forseti::recorded::Outcome::Untraced(forseti::recorded::NoTraceReason::NoHandoff);
            finished_recorded(&q, &r, serde_json::to_value(rec).unwrap());
            let stats = stage_row(&q, "x1").await.expect("a stage row");
            assert_eq!(stats.outcome, "untraced (NoHandoff)");
            let line = crate::runners::job::recorded::no_record_line("t", "x1", &stats, &[]);
            assert!(line.is_some_and(|l| l.contains("no-handoff")));
        })
    })
    .unwrap();
}

// [D] pure: the warning for a stage whose end the hub could not make evidence of names the reason, with the units' count
// unknown (the stage row of such an end has no passed units)
#[test]
fn the_warning_names_why_the_hub_made_no_evidence() {
    let stats = crate::runners::job::recorded::NotRecorded::ForeignMachine.stats("t");
    let line = crate::runners::job::recorded::no_record_line("t", "x1", &stats, &[]);
    assert!(
        line.as_deref()
            .is_some_and(|l| l.contains("not recorded") && l.contains("foreign-machine")),
        "{line:?}"
    );
}
