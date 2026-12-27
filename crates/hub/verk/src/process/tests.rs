//! The process tools: a dispatch names its tier and round, only a done report with a green run goes to review, the fix
//! rounds go up a tier and to a fresh session, a sixth round asks for a ruling, two tasks of a wave own no path in
//! common, and `work_next` answers the same after a compaction.
//! test-pattern: D (a temp work.db behind the tools, called as a session).

use std::path::PathBuf;
use std::sync::Arc;
use urdr::graph::entity::Home;

use mimir::ToolResult;
use serde_json::{Value, json};
use urdr::graph::entity::{self, EntityNew, Origin};
use urdr::graph::{Class, TxMeta};

use super::*;
use crate::{Coord, Hub, Identity, SessionRow};
use norn::lifecycle::stage::{self, Event, GateName, Stage, WorkKind};

struct NoHub;

impl Hub for NoHub {
    fn sessions(&self) -> BoxFuture<'_, Option<Vec<SessionRow>>> {
        Box::pin(async { None::<Vec<SessionRow>> })
    }
    fn notify(&self) {}
}

fn session(sid: &str) -> Identity {
    Identity::Session {
        agent: format!("a-{sid}"),
        sid: sid.into(),
        profile: None,
        job: None,
        task: None,
        home: PathBuf::from("/w"),
    }
}

async fn call(ctx: &super::super::Ctx, name: &str, args: Value) -> Result<Value, String> {
    let all = tools();
    let tool = all
        .iter()
        .find(|t| t.name() == name)
        .unwrap_or_else(|| panic!("no tool {name}"));
    if let Err(e) = tool.check(&args) {
        return Err(e.to_string());
    }
    match tool.call(ctx, args).await {
        ToolResult::Ok { text, .. } | ToolResult::Rich { text, .. } => {
            Ok(serde_json::from_str(&text).unwrap_or(Value::String(text)))
        }
        ToolResult::Err(fail) => Err(fail.to_string()),
    }
}

async fn world() -> (tempfile::TempDir, Arc<Coord>) {
    let dir = tempfile::tempdir().unwrap();
    let coord = Coord::new(
        norn::scope::testkit::coord_at(dir.path().join("work.db")).await,
        Arc::new(NoHub),
    );
    (dir, Arc::new(coord))
}

fn hub_meta() -> TxMeta {
    TxMeta::new("hub", Class::System, "test")
}

/// A task of KIND with its stage started, in wave WAVE, owning PATHS.
async fn new_task(coord: &Coord, id: &str, kind: WorkKind, wave: u32, paths: &[&str]) {
    let id = id.to_owned();
    let paths: Vec<String> = paths.iter().map(|p| (*p).to_owned()).collect();
    coord
        .db()
        .write(hub_meta(), move |tx| {
            entity::create(
                tx,
                EntityNew {
                    id: id.clone(),
                    kind: "task".into(),
                    home: Home::found(None, "a fixture"),
                    title: Some(id.clone()),
                    status: Some("open".into()),
                    body: None,
                    priority: None,
                    assignee: None,
                    data: json!({"wave": wave, "owned": paths, "model_tier": "standard"}),
                    origin: Origin::Recorded,
                    source: None,
                },
            )?;
            let hub = norn::lifecycle::caller_of(tx);
            stage::start(tx, &id, kind, &hub)?;
            Ok(())
        })
        .await
        .unwrap();
}

/// The hub records GATES as met for TASK.
async fn gates(coord: &Coord, task: &str, gates: &[GateName]) {
    let task = task.to_owned();
    let gates = gates.to_vec();
    coord
        .db()
        .write(hub_meta(), move |tx| {
            let hub = norn::lifecycle::caller_of(tx);
            for g in gates {
                stage::transition(tx, &task, Event::GateMet(g, "run:rec-1".into()), &hub, 1.0)?;
            }
            Ok(())
        })
        .await
        .unwrap();
}

async fn stage_of(coord: &Coord, task: &str) -> Stage {
    let task = task.to_owned();
    coord
        .db()
        .read(move |c| Ok(stage::read(c, &task).unwrap()))
        .await
        .unwrap()
}

/// A feature task at its build stage with the plan approved.
async fn feature_in_build(coord: &Coord, id: &str, wave: u32, paths: &[&str]) {
    new_task(coord, id, WorkKind::Feature, wave, paths).await;
    gates(coord, id, &[GateName::PlanApproved]).await;
    let id = id.to_owned();
    coord
        .db()
        .write(hub_meta(), move |tx| {
            let hub = norn::lifecycle::caller_of(tx);
            stage::transition(tx, &id, Event::Advance, &hub, 2.0)?;
            Ok(())
        })
        .await
        .unwrap();
}

const BUILD_GATES: [GateName; 3] = [GateName::Red, GateName::Green, GateName::Mutations];

fn dispatch_args(task: &str, sid: &str, tier: Option<&str>, round: u8) -> Value {
    let mut v = json!({"task": task, "implementer": sid, "round": round});
    if let Some(t) = tier {
        v["tier"] = json!(t);
    }
    v
}

fn report(task: &str, status: &str) -> Value {
    json!({"task": task, "status": status, "commits": ["abc1234"], "runs": ["run:rec-1"]})
}

fn finding(task: &str, at: &str) -> Value {
    json!({"task": task, "severity": "important", "at": at, "verdict": "confirmed",
           "evidence": "run:rec-1", "text": format!("wrong at {at}")})
}

#[test]
fn a_dispatch_without_a_model_tier_is_refused() {
    saman::block_on_current(async {
        let (_d, coord) = world().await;
        feature_in_build(&coord, "task:t1", 1, &["src/a.rs"]).await;
        let ctx = (coord.clone(), session("ctl"));
        let e = call(&ctx, "dispatch", dispatch_args("task:t1", "impl1", None, 0))
            .await
            .unwrap_err();
        assert!(e.contains("model tier"), "{e}");
        let ok = call(
            &ctx,
            "dispatch",
            dispatch_args("task:t1", "impl1", Some("standard"), 0),
        )
        .await
        .unwrap();
        assert!(ok["id"].as_str().is_some(), "{ok}");
    })
}

#[test]
fn only_done_with_a_green_run_at_head_goes_to_review() {
    saman::block_on_current(async {
        let (_d, coord) = world().await;
        feature_in_build(&coord, "task:t1", 1, &["src/a.rs"]).await;
        let ctx = (coord.clone(), session("impl1"));
        // blocked and needs_context never advance
        for status in ["blocked", "needs_context", "done_with_concerns"] {
            call(&ctx, "impl_report", report("task:t1", status))
                .await
                .unwrap();
            assert_eq!(stage_of(&coord, "task:t1").await, Stage::Build, "{status}");
        }
        // done with no green run: the stage stays, the answer names the gate
        let e = call(&ctx, "impl_report", report("task:t1", "done"))
            .await
            .unwrap_err();
        assert!(e.contains("green"), "{e}");
        assert_eq!(stage_of(&coord, "task:t1").await, Stage::Build);
        // the hub's runs met the gates: done goes to review
        gates(&coord, "task:t1", &BUILD_GATES).await;
        let ok = call(&ctx, "impl_report", report("task:t1", "done"))
            .await
            .unwrap();
        assert_eq!(ok["stage"], "review", "{ok}");
        assert_eq!(
            stage_of(&coord, "task:t1").await,
            Stage::Review { round: 1 }
        );
    })
}

/// Drives TASK from build to the fix round ROUND, the way the loop does: a finding, a dispatch, a green report.
async fn to_round(coord: &Arc<Coord>, task: &str, round: u8) {
    let ctl = (coord.clone(), session("ctl"));
    let imp = (coord.clone(), session("impl1"));
    gates(coord, task, &BUILD_GATES).await;
    call(&imp, "impl_report", report(task, "done"))
        .await
        .unwrap();
    for r in 1..round {
        call(
            &ctl,
            "review_finding_add",
            finding(task, &format!("src/a.rs:{r}")),
        )
        .await
        .unwrap();
        let tier = if r < 4 { "standard" } else { "capable" };
        let sid = if r < 4 { "impl1" } else { "fresh" };
        call(&ctl, "dispatch", dispatch_args(task, sid, Some(tier), r))
            .await
            .unwrap();
        gates(coord, task, &[GateName::Green]).await;
        let who = (coord.clone(), session(sid));
        call(&who, "impl_report", report(task, "done"))
            .await
            .unwrap();
    }
}

#[test]
fn rounds_four_and_five_go_one_tier_up_to_a_fresh_implementer() {
    saman::block_on_current(async {
        let (_d, coord) = world().await;
        feature_in_build(&coord, "task:t1", 1, &["src/a.rs"]).await;
        let ctl = (coord.clone(), session("ctl"));
        // the first dispatch makes impl1 the implementer
        call(
            &ctl,
            "dispatch",
            dispatch_args("task:t1", "impl1", Some("standard"), 0),
        )
        .await
        .unwrap();
        to_round(&coord, "task:t1", 3).await;
        // round three still goes to the same implementer at its own tier
        call(
            &ctl,
            "review_finding_add",
            finding("task:t1", "src/a.rs:30"),
        )
        .await
        .unwrap();
        call(
            &ctl,
            "dispatch",
            dispatch_args("task:t1", "impl1", Some("standard"), 3),
        )
        .await
        .unwrap();
        gates(&coord, "task:t1", &[GateName::Green]).await;
        let imp = (coord.clone(), session("impl1"));
        call(&imp, "impl_report", report("task:t1", "done"))
            .await
            .unwrap();
        // round four: a finding opens it; the same session and the same tier are both refused
        call(
            &ctl,
            "review_finding_add",
            finding("task:t1", "src/a.rs:40"),
        )
        .await
        .unwrap();
        assert!(matches!(
            stage_of(&coord, "task:t1").await,
            Stage::Fix {
                round: 4,
                fresh: true,
                ..
            }
        ));
        let e = call(
            &ctl,
            "dispatch",
            dispatch_args("task:t1", "impl1", Some("capable"), 4),
        )
        .await
        .unwrap_err();
        assert!(e.contains("fresh implementer"), "{e}");
        let e = call(
            &ctl,
            "dispatch",
            dispatch_args("task:t1", "fresh", Some("standard"), 4),
        )
        .await
        .unwrap_err();
        assert!(e.contains("capable"), "{e}");
        call(
            &ctl,
            "dispatch",
            dispatch_args("task:t1", "fresh", Some("capable"), 4),
        )
        .await
        .unwrap();
    })
}

#[test]
fn round_six_is_refused_and_a_ruling_is_asked() {
    saman::block_on_current(async {
        let (_d, coord) = world().await;
        feature_in_build(&coord, "task:t1", 1, &["src/a.rs"]).await;
        let ctl = (coord.clone(), session("ctl"));
        call(
            &ctl,
            "dispatch",
            dispatch_args("task:t1", "impl1", Some("standard"), 0),
        )
        .await
        .unwrap();
        to_round(&coord, "task:t1", 6).await;
        // a sixth finding: the task waits for the controller's ruling, and no round-six dispatch is taken
        assert_eq!(
            stage_of(&coord, "task:t1").await,
            Stage::Review { round: 6 }
        );
        call(
            &ctl,
            "review_finding_add",
            finding("task:t1", "src/a.rs:60"),
        )
        .await
        .unwrap();
        assert!(matches!(
            stage_of(&coord, "task:t1").await,
            Stage::Waiting {
                on: stage::StageWait::Ruling(6),
                ..
            }
        ));
        let e = call(
            &ctl,
            "dispatch",
            dispatch_args("task:t1", "fresh2", Some("capable"), 6),
        )
        .await
        .unwrap_err();
        assert!(e.contains("ruling"), "{e}");
        // the ruling lets round six go on
        call(
            &ctl,
            "ruling_add",
            json!({"task": "task:t1", "what": "split the task", "why": "five rounds did not close it",
                   "cost_if_wrong": "one more round"}),
        )
        .await
        .unwrap();
        assert!(matches!(
            stage_of(&coord, "task:t1").await,
            Stage::Fix { round: 6, .. }
        ));
    })
}

#[test]
fn a_second_claim_with_overlapping_owned_paths_in_one_wave_is_refused() {
    saman::block_on_current(async {
        let (_d, coord) = world().await;
        feature_in_build(
            &coord,
            "task:t1",
            2,
            &["crates/hub/norn/src/a.rs", "docs/x.md"],
        )
        .await;
        feature_in_build(&coord, "task:t2", 2, &["crates/hub/norn/src/a.rs"]).await;
        let ctl = (coord.clone(), session("ctl"));
        call(
            &ctl,
            "dispatch",
            dispatch_args("task:t1", "impl1", Some("standard"), 0),
        )
        .await
        .unwrap();
        let e = call(
            &ctl,
            "dispatch",
            dispatch_args("task:t2", "impl2", Some("standard"), 0),
        )
        .await
        .unwrap_err();
        assert!(e.contains("task:t1") && e.contains("a.rs"), "{e}");
    })
}

#[test]
fn claims_in_different_waves_or_without_overlap_pass() {
    saman::block_on_current(async {
        let (_d, coord) = world().await;
        feature_in_build(&coord, "task:t1", 2, &["src/a.rs"]).await;
        feature_in_build(&coord, "task:t2", 3, &["src/a.rs"]).await;
        feature_in_build(&coord, "task:t3", 2, &["src/b.rs"]).await;
        let ctl = (coord.clone(), session("ctl"));
        for (t, s) in [("task:t1", "i1"), ("task:t2", "i2"), ("task:t3", "i3")] {
            call(&ctl, "dispatch", dispatch_args(t, s, Some("standard"), 0))
                .await
                .unwrap_or_else(|e| panic!("{t}: {e}"));
        }
    })
}

#[test]
fn work_next_after_compaction_returns_the_same_task_and_stage() {
    saman::block_on_current(async {
        let (_d, coord) = world().await;
        feature_in_build(&coord, "task:t1", 1, &["src/a.rs"]).await;
        let imp = (coord.clone(), session("impl1"));
        let before = call(&imp, "work_next", json!({"task": "task:t1"}))
            .await
            .unwrap();
        assert_eq!(before["task"], "task:t1", "{before}");
        assert_eq!(before["stage"], "build", "{before}");
        assert_eq!(before["skill"], "drgnx-build", "{before}");
        assert_eq!(before["gate_waiting"], "red", "{before}");
        // a compaction forgets the session's context, never the store: a new call reads the same row
        let after = call(&imp, "work_next", json!({"task": "task:t1"}))
            .await
            .unwrap();
        assert_eq!(before, after);
        // and without a task named, the one task of the store that is under way
        let bare = call(&imp, "work_next", json!({})).await.unwrap();
        assert_eq!(bare["task"], "task:t1", "{bare}");
    })
}

#[test]
fn finish_needs_every_finding_closed_or_ruled_and_a_green_head() {
    saman::block_on_current(async {
        let (_d, coord) = world().await;
        feature_in_build(&coord, "task:t1", 1, &["src/a.rs"]).await;
        let ctl = (coord.clone(), session("ctl"));
        let imp = (coord.clone(), session("impl1"));
        gates(&coord, "task:t1", &BUILD_GATES).await;
        call(&imp, "impl_report", report("task:t1", "done"))
            .await
            .unwrap();
        call(&ctl, "review_finding_add", finding("task:t1", "src/a.rs:1"))
            .await
            .unwrap();
        // a finding is open: the review is not done
        let e = call(&ctl, "review_done", json!({"task": "task:t1"}))
            .await
            .unwrap_err();
        assert!(e.contains("finding"), "{e}");
        call(
            &ctl,
            "dispatch",
            dispatch_args("task:t1", "impl1", Some("standard"), 1),
        )
        .await
        .unwrap();
        gates(&coord, "task:t1", &[GateName::Green]).await;
        call(&imp, "impl_report", report("task:t1", "done"))
            .await
            .unwrap();
        assert_eq!(
            stage_of(&coord, "task:t1").await,
            Stage::Review { round: 2 }
        );
        // the fix closed the finding; the review of round two finds nothing; the final review needs a green branch
        let done = call(&ctl, "review_done", json!({"task": "task:t1"}))
            .await
            .unwrap();
        assert_eq!(done["stage"], "final_review", "{done}");
        gates(&coord, "task:t1", &[GateName::FindingsClosed]).await;
        let met = coord
            .db()
            .read(|c| Ok(stage::gates_met(c, "task:t1").unwrap()))
            .await
            .unwrap();
        assert!(met.iter().any(|(g, _)| *g == GateName::FindingsClosed));
        assert_eq!(stage_of(&coord, "task:t1").await, Stage::FinalReview);
    })
}

#[test]
fn finish_queues_a_merge() {
    saman::block_on_current(async {
        let (_d, coord) = world().await;
        feature_in_build(&coord, "task:t1", 1, &["src/a.rs"]).await;
        // the task names its branch: the repo, the branch, the head and the target
        coord
            .db()
            .write(hub_meta(), |tx| {
                let e = entity::by_id(tx.sql(), "task:t1")?.unwrap();
                entity::update(
                    tx,
                    e.n,
                    None,
                    entity::Changes {
                        data_patch: Some(json!({"git": {"repo": "drgnx", "branch": "task/t1",
                                                  "head": "abc1234", "target": "rel/0.1.0"}})),
                        ..entity::Changes::default()
                    },
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let ctl = (coord.clone(), session("ctl"));
        let imp = (coord.clone(), session("impl1"));
        gates(&coord, "task:t1", &BUILD_GATES).await;
        call(&imp, "impl_report", report("task:t1", "done"))
            .await
            .unwrap();
        call(&ctl, "review_done", json!({"task": "task:t1"}))
            .await
            .unwrap();
        gates(
            &coord,
            "task:t1",
            &[GateName::FindingsClosed, GateName::BranchGreen],
        )
        .await;
        let done = coord
            .db()
            .write(hub_meta(), |tx| {
                let hub = norn::lifecycle::caller_of(tx);
                Ok(stage::transition(tx, "task:t1", Event::Advance, &hub, 9.0)?)
            })
            .await
            .unwrap();
        assert_eq!(done, Stage::Finish);
        let merges: i64 = coord
            .db()
            .read(|c| {
                Ok(c.query_row(
                    "select count(*) from entity where kind = 'merge' and retired_tx is null \
                     and json_extract(data, '$.branch') = 'task/t1'",
                    [],
                    |r| r.get(0),
                )
                .unwrap())
            })
            .await
            .unwrap();
        assert_eq!(merges, 1);
    })
}

/// A claim asks the overlap check a dispatch asks: a task whose owned paths a claimed task of its wave holds is not
/// claimed; a task of another wave, or with no clash, is.
#[test]
fn a_claim_is_refused_when_a_claimed_task_of_the_wave_owns_a_path() {
    saman::block_on_current(async move {
        let (_dir, coord) = world().await;
        new_task(&coord, "task:a", WorkKind::Feature, 1, &["src/a"]).await;
        new_task(&coord, "task:b", WorkKind::Feature, 1, &["src/a/deep.rs"]).await;
        new_task(&coord, "task:c", WorkKind::Feature, 1, &["src/c"]).await;
        new_task(&coord, "task:d", WorkKind::Feature, 2, &["src/a"]).await;
        let free = |id: &'static str| {
            let coord = coord.clone();
            async move {
                coord
                    .db()
                    .read(move |c| Ok(norn::write::process::claim_overlap(c, id).unwrap()))
                    .await
                    .unwrap()
            }
        };
        // nothing is claimed yet
        assert_eq!(free("task:b").await, None);
        coord
            .db()
            .write(hub_meta(), |tx| {
                let n = entity::by_id(tx.sql(), "task:a")?.unwrap().n;
                entity::update(
                    tx,
                    n,
                    None,
                    entity::Changes {
                        status: Some(Some("claimed".into())),
                        ..entity::Changes::default()
                    },
                )?;
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(
            free("task:b").await,
            Some(("task:a".to_owned(), "src/a/deep.rs".to_owned()))
        );
        assert_eq!(free("task:c").await, None);
        assert_eq!(free("task:d").await, None);
    })
}

/// [gap 2] Each stage names one of the eight process skills that `skills/` holds (a waiting task names none), and
/// `work_next` answers that name.
#[test]
fn work_next_names_only_skills_that_exist() {
    saman::entry(|b| {
        use norn::lifecycle::stage::StageWait;
        let skills = [
            "drgnx-next",
            "drgnx-brainstorm",
            "drgnx-plan",
            "drgnx-build",
            "drgnx-debug",
            "drgnx-review",
            "drgnx-finish",
            "drgnx-remember",
        ];
        let cases = [
            (Stage::Brainstorm, Some("drgnx-brainstorm")),
            (Stage::Spec, Some("drgnx-brainstorm")),
            (Stage::Plan, Some("drgnx-plan")),
            (Stage::Debug, Some("drgnx-debug")),
            (Stage::Build, Some("drgnx-build")),
            (
                Stage::Fix {
                    round: 1,
                    tier: Tier::Standard,
                    fresh: false,
                },
                Some("drgnx-build"),
            ),
            (Stage::Review { round: 1 }, Some("drgnx-review")),
            (Stage::FinalReview, Some("drgnx-review")),
            (Stage::Finish, Some("drgnx-finish")),
            (
                Stage::Waiting {
                    on: StageWait::Ruling(6),
                    back_to: Box::new(Stage::Review { round: 6 }),
                },
                None,
            ),
        ];
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../skills");
        for s in skills {
            assert!(
                eitri::fs::is_file(b, root.join(s).join("SKILL.md")),
                "skills/{s}"
            );
        }
        for (stage, want) in cases {
            assert_eq!(skill_of(&stage), want, "{stage:?}");
        }
        saman::block_on_current(async {
            let (_d, coord) = world().await;
            feature_in_build(&coord, "task:t1", 1, &["src/a.rs"]).await;
            gates(&coord, "task:t1", &BUILD_GATES).await;
            let imp = (coord.clone(), session("impl1"));
            call(&imp, "impl_report", report("task:t1", "done"))
                .await
                .unwrap();
            let next = call(&imp, "work_next", json!({"task": "task:t1"}))
                .await
                .unwrap();
            assert_eq!(next["skill"], "drgnx-review", "{next}");
        })
    })
    .unwrap();
}

/// A hub that builds a review package when asked, and keeps whom it was asked for.
#[derive(Default)]
struct PackHub(std::sync::Mutex<Vec<String>>);

impl Hub for PackHub {
    fn sessions(&self) -> BoxFuture<'_, Option<Vec<SessionRow>>> {
        Box::pin(async { None::<Vec<SessionRow>> })
    }
    fn notify(&self) {}
    fn review_package(&self, task: String) -> BoxFuture<'_, Result<Option<String>, mimir::Fail>> {
        saman::lock(&self.0).push(task);
        Box::pin(async { Ok(Some("review_package:built".to_owned())) })
    }
}

/// [gap 3] A done report that takes the task into its review asks the hub for the review package, and the reviewer's
/// `work_next` carries the package: the hub's runs and the test edits made after the red run.
#[test]
fn a_done_report_into_review_asks_for_the_review_package() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let hub = Arc::new(PackHub::default());
        let coord = Arc::new(Coord::new(
            norn::scope::testkit::coord_at(dir.path().join("work.db")).await,
            hub.clone(),
        ));
        feature_in_build(&coord, "task:t1", 1, &["src/a.rs"]).await;
        let imp = (coord.clone(), session("impl1"));
        // a report that does not reach review asks for nothing
        call(&imp, "impl_report", report("task:t1", "blocked"))
            .await
            .unwrap();
        assert!(saman::lock(&hub.0).is_empty());
        gates(&coord, "task:t1", &BUILD_GATES).await;
        call(&imp, "impl_report", report("task:t1", "done"))
            .await
            .unwrap();
        assert_eq!(*saman::lock(&hub.0), ["task:t1"]);
        // the package the hub builds, as the reviewer reads it
        coord
            .db()
            .write(hub_meta(), |tx| {
                let hub = norn::lifecycle::caller_of(tx);
                let edit = vordr::package::TestEdit {
                    path: "test/a.rs".into(),
                    deleted: false,
                    removed: vec!["    assert_eq!(f(), 3);".into()],
                    added: Vec::new(),
                };
                norn::write::package::build(tx, "task:t1", "abc1234", &[edit], &hub)?;
                Ok(())
            })
            .await
            .unwrap();
        let ctl = (coord.clone(), session("ctl"));
        let next = call(&ctl, "work_next", json!({"task": "task:t1"}))
            .await
            .unwrap();
        assert_eq!(next["package"]["head"], "abc1234", "{next}");
        assert_eq!(
            next["package"]["test_edits"][0]["path"], "test/a.rs",
            "{next}"
        );
    })
}

/// [gap 4] The brief lists the task's open findings (severity, place, verdict, evidence, text); a fixed one is gone.
#[test]
fn the_brief_lists_the_open_findings() {
    saman::block_on_current(async {
        let (_d, coord) = world().await;
        feature_in_build(&coord, "task:t1", 1, &["src/a.rs"]).await;
        let ctl = (coord.clone(), session("ctl"));
        let imp = (coord.clone(), session("impl1"));
        gates(&coord, "task:t1", &BUILD_GATES).await;
        call(&imp, "impl_report", report("task:t1", "done"))
            .await
            .unwrap();
        call(&ctl, "review_finding_add", finding("task:t1", "src/a.rs:7"))
            .await
            .unwrap();
        let next = call(&imp, "work_next", json!({"task": "task:t1"}))
            .await
            .unwrap();
        let open = &next["brief"]["findings"];
        assert_eq!(open.as_array().map(Vec::len), Some(1), "{next}");
        assert_eq!(open[0]["severity"], "important", "{next}");
        assert_eq!(open[0]["at"], "src/a.rs:7", "{next}");
        assert_eq!(open[0]["verdict"], "confirmed", "{next}");
        assert_eq!(open[0]["evidence"], "run:rec-1", "{next}");
        assert_eq!(open[0]["text"], "wrong at src/a.rs:7", "{next}");
        // the fix round closes it: the brief lists none
        call(
            &ctl,
            "dispatch",
            dispatch_args("task:t1", "impl1", Some("standard"), 1),
        )
        .await
        .unwrap();
        gates(&coord, "task:t1", &[GateName::Green]).await;
        call(&imp, "impl_report", report("task:t1", "done"))
            .await
            .unwrap();
        let next = call(&imp, "work_next", json!({"task": "task:t1"}))
            .await
            .unwrap();
        assert_eq!(next["brief"]["findings"], json!([]), "{next}");
    })
}

/// [gap 6] A minor finding stays a note: it starts no fix round, the review can end with it open, the final review and
/// the brief still show it; an important one starts the fix round.
#[test]
fn a_minor_finding_stays_a_note_and_starts_no_fix_round() {
    saman::block_on_current(async {
        let (_d, coord) = world().await;
        feature_in_build(&coord, "task:t1", 1, &["src/a.rs"]).await;
        let ctl = (coord.clone(), session("ctl"));
        let imp = (coord.clone(), session("impl1"));
        gates(&coord, "task:t1", &BUILD_GATES).await;
        call(&imp, "impl_report", report("task:t1", "done"))
            .await
            .unwrap();
        let mut minor = finding("task:t1", "src/a.rs:3");
        minor["severity"] = json!("minor");
        let got = call(&ctl, "review_finding_add", minor).await.unwrap();
        assert_eq!(got["stage"], "review", "{got}");
        assert_eq!(
            stage_of(&coord, "task:t1").await,
            Stage::Review { round: 1 }
        );
        let done = call(&ctl, "review_done", json!({"task": "task:t1"}))
            .await
            .unwrap();
        assert_eq!(done["stage"], "final_review", "{done}");
        let next = call(&ctl, "work_next", json!({"task": "task:t1"}))
            .await
            .unwrap();
        assert_eq!(next["brief"]["findings"][0]["severity"], "minor", "{next}");
        // an important finding in another task's review starts its fix round
        feature_in_build(&coord, "task:t2", 2, &["src/b.rs"]).await;
        gates(&coord, "task:t2", &BUILD_GATES).await;
        call(&imp, "impl_report", report("task:t2", "done"))
            .await
            .unwrap();
        let got = call(&ctl, "review_finding_add", finding("task:t2", "src/b.rs:1"))
            .await
            .unwrap();
        assert_eq!(got["stage"], "fix", "{got}");
    })
}

/// A task as `task_add` makes it: no stage and no kind. BODY is its text.
async fn task_by_hand(coord: &Coord, id: &str, body: Option<&str>) {
    let (id, body) = (id.to_owned(), body.map(str::to_owned));
    coord
        .db()
        .write(hub_meta(), move |tx| {
            entity::create(
                tx,
                EntityNew {
                    id,
                    kind: "task".into(),
                    home: Home::found(None, "a fixture"),
                    title: Some("made by hand".into()),
                    status: Some("open".into()),
                    body,
                    priority: None,
                    assignee: None,
                    data: json!({}),
                    origin: Origin::Recorded,
                    source: None,
                },
            )?;
            Ok(())
        })
        .await
        .unwrap();
}

async fn has_no_stage(coord: &Coord, task: &str) -> bool {
    let task = task.to_owned();
    coord
        .db()
        .read(move |c| Ok(entity::by_id(c, &task)?.expect("the task").data["stage"].is_null()))
        .await
        .unwrap()
}

#[test]
fn a_task_with_no_stage_is_answered_at_its_first_stage() {
    saman::block_on_current(async {
        let (_d, coord) = world().await;
        task_by_hand(&coord, "task:hand", None).await;
        task_by_hand(&coord, "task:bug", Some("**Kind:** bugfix")).await;
        let imp = (coord.clone(), session("impl1"));
        // a feature when nothing says another kind, else the kind that its text says
        for (task, stage, skill) in [
            ("task:hand", "plan", "drgnx-plan"),
            ("task:bug", "debug", "drgnx-debug"),
        ] {
            let next = call(&imp, "work_next", json!({"task": task}))
                .await
                .unwrap();
            assert_eq!(next["stage"], stage, "{next}");
            assert_eq!(next["skill"], skill, "{next}");
            assert_eq!(next["brief"]["title"], "made by hand", "{next}");
            // a read starts nothing
            assert!(has_no_stage(&coord, task).await, "{task}");
        }
    })
}

#[test]
fn a_ruling_is_recorded_on_a_task_with_no_stage() {
    saman::block_on_current(async {
        let (_d, coord) = world().await;
        task_by_hand(&coord, "task:hand", None).await;
        let ctl = (coord.clone(), session("ctl"));
        let ruled = call(
            &ctl,
            "ruling_add",
            json!({"task": "task:hand", "what": "keep the old name", "why": "two callers use it",
                   "cost_if_wrong": "one rename"}),
        )
        .await
        .unwrap();
        assert!(ruled["id"].is_string(), "{ruled}");
        assert!(ruled["stage"].is_null(), "{ruled}");
        assert!(has_no_stage(&coord, "task:hand").await);
    })
}
