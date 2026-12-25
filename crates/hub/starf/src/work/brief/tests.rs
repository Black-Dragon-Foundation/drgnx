//! A lane's resume brief, read from its records.
//! test-pattern: D (a temp org folder and work.db).

use super::*;
use norn::write::lanes::LanePut;
use serde_json::json;
use stjorn::records::fixture::fixed;
use urdr::graph::entity::Home;
use urdr::graph::entity::{EntityNew, Origin};
use urdr::graph::{Class, TxMeta};

const PLAN: &str = "# W\n\n| Lane | Owns |\n|---|---|\n| B | `crates/hub/starf/`, `docs/b.md` |\n\n\
                    ## Wave 2 — lanes\n\n### Task 1: the brief\n\n- [ ] x\n";

/// Pattern D. Every fact the brief promises is in it: plan and wave, branch, worktree, head and uncommitted count,
/// the last run and its verdict, the task and the next step, the waits, the lane's note and its owned paths.
#[test]
fn a_lane_brief_names_branch_worktree_last_run_and_next_step() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = f.root.join("docs/plans/drgnx/w.md");
        eitri::fs::create_dir_all_async(p.parent().unwrap())
            .await
            .unwrap();
        eitri::fs::write_async(&p, PLAN).await.unwrap();
        let r = stjorn::records::adopt::adopt(
            f.mirrors.lane(),
            &f.db,
            &f.root,
            std::slice::from_ref(&p),
            false,
            false,
        )
        .await
        .unwrap();
        assert!(r.problems.is_empty(), "{r:?}");
        let file = p.to_string_lossy().into_owned();
        let (plan, task) = f
            .db
            .read(move |c| {
                let id = |kind: &str| -> Result<String, CoordError> {
                    Ok(c.query_row(
                        "select id from entity where kind = ?1 and json_extract(data, '$.records.file') = ?2",
                        [kind, file.as_str()],
                        |r| r.get(0),
                    )?)
                };
                Ok((id("plan")?, id("task")?))
            })
            .await
            .unwrap();
        let hub = TxMeta::new("hub", Class::System, "test");
        f.db.write(hub.clone(), |tx| {
            entity::create(
                tx,
                EntityNew {
                    id: "run:rec-1".into(),
                    kind: "run".into(),
                    home: Home::found(None, "a fixture"),
                    title: Some("check w2-red: fail".into()),
                    status: Some("done".into()),
                    body: None,
                    priority: None,
                    assignee: None,
                    data: json!({"verdict": "fail"}),
                    origin: Origin::Recorded,
                    source: None,
                },
            )?;
            Ok(())
        })
        .await
        .unwrap();
        let put = LanePut {
            plan,
            name: "B".into(),
            branch: Some("task/work-w2".into()),
            worktree: Some("/w/wt".into()),
            base: Some("rel/0.1.0".into()),
            current: Some(task),
            next_step: Some("write the red".into()),
            last_run: Some("run:rec-1".into()),
            waits_for: Some(vec!["task:x".into()]),
            ..LanePut::default()
        };
        let lane =
            f.db.write(hub.clone(), move |tx| Ok(lanes::put(tx, put)?))
                .await
                .unwrap();
        let l = lane.clone();
        f.db.write(hub, move |tx| {
            lanes::refresh(tx, &l, Some("abc1234"), Some(4))?;
            let e = entity::by_id(tx.sql(), &l)?.unwrap();
            norn::tracker::ops::add_note(tx, &e, "handoff", "the overlap row is half done")?;
            Ok(())
        })
        .await
        .unwrap();
        let brief = lane_brief(&f.db, &lane).await.unwrap();
        for want in [
            "lane B",
            "Wave 2",
            "task/work-w2",
            "/w/wt",
            "abc1234",
            "4 uncommitted",
            "run:rec-1",
            "fail",
            "1 the brief",
            "write the red",
            "task:x",
            "the overlap row is half done",
            "crates/hub/starf/",
            "docs/b.md",
        ] {
            assert!(brief.contains(want), "{want:?} not in:\n{brief}");
        }
    })
}
