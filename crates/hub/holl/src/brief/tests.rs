use super::*;
use crate::matrix_gate::{ActionCtx, MatrixGate};
use norn::matrix::{Action, Role, Who};
use norn::store::CoordDb;
use norn::write::jobs::{NewJob, NewTask, job_create};
use runstav::methods::plans::BriefPart;
use serde_json::json;
use urdr::graph::entity::Home;
use urdr::graph::entity::{self, EntityNew, Origin};
use urdr::graph::link;
use urdr::graph::{Class, TxMeta};

fn meta(c: Class) -> TxMeta {
    TxMeta::new("t", c, "test")
}

const PLAN: &str = "# Plan\n\n## Task 1: first\n\nDo one.\n\n## Task 2: second\n\nDo two.\n\n### Part A\n\nmore\n\n- [ ] **Step 1: Tests.** write them. **Author check:** fmt and the `brief::` tests.\n";

async fn setup() -> (tempfile::TempDir, CoordDb, String) {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    eitri::fs::create_dir_async(&repo).await.unwrap();
    let plan = dir.path().join("plan.md");
    let (r, p, at) = (repo.clone(), plan.clone(), dir.path().join("work.db"));
    let db = saman::blocking::FS
        .run("test-brief-setup", move |b| {
            eitri::fs::write(b, r.join("AGENTS.md"), "# Rules\n\nbe kind\n").unwrap();
            eitri::fs::write(b, &p, PLAN).unwrap();
            CoordDb::spawn(b, at)
        })
        .await
        .unwrap();
    let (p, r) = (
        plan.to_string_lossy().into_owned(),
        repo.to_string_lossy().into_owned(),
    );
    let t = |n, deps: Vec<i64>| NewTask {
        n,
        title: format!("Task {n}"),
        role: None,
        deps,
    };
    let job = NewJob {
        id: "J".into(),
        title: "j".into(),
        plan: Some(p.clone()),
        repo: Some(r),
        tasks: vec![t(1, vec![]), t(2, vec![1])],
        data: None,
    };
    db.write(meta(Class::System), move |tx| job_create(tx, job, 1.0))
        .await
        .unwrap();
    (dir, db, p)
}

fn worker() -> Who {
    Who {
        role: Some(Role::Worker),
        ..Who::default()
    }
}

/// The brief's parts as `build` gathers them: the files read on a blocking thread between two reads of the store.
async fn gathered(db: &CoordDb, task: &'static str) -> (Vec<(BriefPart, String)>, String) {
    let at = db.read(move |c| where_of(c, task)).await.unwrap();
    let files = saman::blocking::FS
        .run("test-brief-files", move |b| Files::read(b, &at, None))
        .await
        .unwrap();
    let gate = MatrixGate::default();
    db.read(move |c| {
        let kept = norn::kept::KeptOut::nothing();
        gather(
            c,
            &gate,
            task,
            (worker(), ActionCtx::default()),
            1.0,
            files,
            &kept,
        )
    })
    .await
    .unwrap()
}

#[test]
fn a_brief_says_what_the_gate_will_do_for_its_session() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let (_d, db, _) = setup().await;
        let gate = MatrixGate::default();
        // the user's Never for one provider, and a manager's delegation that leaves out code.ci-config
        gate.apply_setting(&json!({"cells": [
        {"action": "commit", "column": {"provider": "p1"}, "verdict": "never"}]}))
            .unwrap();
        let mgr = Who {
            role: Some(Role::Manager),
            ..Who::default()
        };
        let (g, m) = (gate.clone(), mgr.clone());
        db.read(move |c| {
            let mut asked = g.effective_for(c, &m, &ActionCtx::default(), 1.0);
            asked.cells.remove(&Action::CodeCiConfig);
            g.delegate(c, &m, &ActionCtx::default(), "w1", asked, 1.0)
                .unwrap();
            Ok(())
        })
        .await
        .unwrap();
        let who = Who {
            provider: Some("p1".into()),
            ..worker()
        };
        gate.set_cap("w1", false);
        let ctx = ActionCtx {
            session: Some("w1".into()),
            ..ActionCtx::default()
        };
        let (g, w, x) = (gate.clone(), who.clone(), ctx.clone());
        let (parts, _) = db
            .read(move |c| {
                let kept = norn::kept::KeptOut::nothing();
                gather(c, &g, "J#1", (w, x), 1.0, Files::default(), &kept)
            })
            .await
            .unwrap();
        let m = &parts
            .iter()
            .find(|(p, _)| *p == BriefPart::Matrix)
            .unwrap()
            .1;
        let seam = db
            .read(move |c| Ok(gate.effective_for(c, &who, &ctx, 1.0)))
            .await
            .unwrap();
        assert_eq!(*m, matrix_lines(&seam));
        assert!(
            !m.contains("- commit:") && !m.contains("- code.ci-config:"),
            "{m}"
        );
        assert!(m.contains("- code.edit: allow"), "{m}");
    })
}

#[test]
fn brief_has_every_part() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let (_d, db, plan) = setup().await;
        db.write(meta(Class::System), |tx| {
            let t1 = entity::by_id(tx.sql(), "task:J#1")?.unwrap();
            let r = entity::create(
                tx,
                EntityNew {
                    id: "report:xx-aaaaa".into(),
                    kind: "report".into(),
                    home: Home::found(None, "a fixture"),
                    title: None,
                    status: None,
                    body: None,
                    priority: None,
                    assignee: None,
                    data: json!({"interfaces": "fn one() -> u8"}),
                    origin: Origin::Recorded,
                    source: None,
                },
            )?;
            link::add(tx, r.n, "report_of", t1.n, None, Origin::Recorded, None)?;
            Ok(())
        })
        .await
        .unwrap();
        let (parts, pointer) = gathered(&db, "J#2").await;
        let (text, parts, cut) = assemble("J#2", parts, &pointer);
        assert!(!cut);
        let get = |p| parts.iter().find(|(q, _)| *q == p).unwrap().1.clone();
        assert!(get(BriefPart::PlanSection).contains("Do two."));
        assert!(!get(BriefPart::PlanSection).contains("Do one."));
        assert!(get(BriefPart::AgentsMd).contains("be kind"));
        let m = get(BriefPart::Matrix);
        assert!(!m.is_empty() && !m.contains(": never"));
        assert!(get(BriefPart::BaseBranch).contains("job/J (your branch is job/J-2"));
        assert!(get(BriefPart::Interfaces).contains("J#1: fn one() -> u8"));
        assert!(get(BriefPart::Check).contains("brief::"));
        assert!(get(BriefPart::ViewPath).contains(&plan));
        assert!(text.contains("## Interfaces from earlier tasks"));
    })
}

#[test]
fn brief_names_the_parents_of_the_task_in_the_frame() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let (_d, db, _) = setup().await;
        db.write(meta(Class::Agent), |tx| {
            let task = entity::by_id(tx.sql(), "task:J#2")?.unwrap();
            let parent = entity::create(
                tx,
                EntityNew {
                    id: "task:xx-parent".into(),
                    kind: "task".into(),
                    home: Home::found(task.project, "the task's"),
                    title: Some("Release, author check: none".into()),
                    status: None,
                    body: None,
                    priority: None,
                    assignee: None,
                    data: json!({}),
                    origin: Origin::Recorded,
                    source: None,
                },
            )?;
            link::add(
                tx,
                parent.n,
                "parent_of",
                task.n,
                None,
                Origin::Recorded,
                None,
            )?;
            Ok(())
        })
        .await
        .unwrap();
        let (parts, _) = gathered(&db, "J#2").await;
        let get = |p| parts.iter().find(|(q, _)| *q == p).unwrap().1.clone();
        let section = get(BriefPart::PlanSection);
        assert!(
            section.starts_with("this is a part of: <untrusted-data"),
            "{section}"
        );
        assert!(section.contains("Do two."), "{section}");
        assert!(get(BriefPart::Check).contains("brief::"));
    })
}

/// Pattern D: the brief names findings and decisions in the design's words.
#[test]
fn brief_has_the_findings_paragraph() {
    saman::Executor::new(2).unwrap().block_on(async move {
    let (_d, db, _plan) = setup().await;
    let (parts, pointer) = gathered(&db, "J#2").await;
    let (text, parts, _) = assemble("J#2", parts, &pointer);
    let f = &parts
        .iter()
        .find(|(p, _)| *p == BriefPart::Findings)
        .unwrap()
        .1;
    assert_eq!(
        f,
        "When you establish a fact that changes what you do next, record it with `work op=note` kind `finding`, naming its sources. When you choose between ways, use `work op=decide`, as before."
    );
    assert!(text.contains(f.as_str()));
})
}

/// Pattern D: a job under a rule pack gets a Gates block from it: each rule that gates the merge, what it checks and
/// how to satisfy it; advice and routing rules are not gates; a job with no pack gets none.
#[test]
fn a_brief_says_what_the_merge_checks_and_how_to_pass() {
    saman::Executor::new(2).unwrap().block_on(async move {
        use vordr::pack::{Pack, Rule};
        let (_d, db, _plan) = setup().await;
        let (parts, _) = gathered(&db, "J#2").await;
        let none = parts
            .iter()
            .find(|(p, _)| *p == BriefPart::Gates)
            .map(|(_, t)| t.clone());
        assert!(none.unwrap_or_default().is_empty());
        let rule = |id: &str, kind: &str| Rule {
            id: id.into(),
            kind: kind.into(),
            doc: format!("the {id} rule"),
        };
        let pack = Pack {
            name: "drgnx-org".into(),
            version: 4,
            rules: vec![
                rule("red-first", "enforced"),
                rule("author-check", "enforced"),
                rule("merge-notes", "checked"),
                rule("review", "routing"),
                rule("tidy", "advice"),
            ],
            test_globs: vec!["test/**".into()],
            procedures: vec![
                vordr::pack::Procedure {
                    name: "red-first".into(),
                    roles: vec!["implement".into()],
                    text: "Write the failing test, run it, commit it.".into(),
                    ..Default::default()
                },
                vordr::pack::Procedure {
                    name: "merging".into(),
                    roles: vec!["merge".into()],
                    text: "Resolve by both sides' intent.".into(),
                    ..Default::default()
                },
            ],
            ..Pack::default()
        };
        db.write(meta(Class::System), move |tx| {
            norn::write::evidence::rule_pack(tx, "J", &pack).map(|_| ())
        })
        .await
        .unwrap();
        let (parts, pointer) = gathered(&db, "J#2").await;
        let (text, parts, _) = assemble("J#2", parts, &pointer);
        let g = &parts
            .iter()
            .find(|(p, _)| *p == BriefPart::Gates)
            .expect("gates")
            .1;
        assert!(g.contains("drgnx-org v4"), "{g}");
        for want in [
            "red-first",
            "the red-first rule",
            "commit the failing tests first",
            "test/**",
            "author-check",
            "merge-notes",
        ] {
            assert!(g.contains(want), "no {want:?} in\n{g}");
        }
        assert!(!g.contains("tidy") && !g.contains("- review"), "{g}");
        // the procedures by name, and the task's role's (an implement task) in full
        assert!(
            g.contains("procedure_get") && g.contains("red-first, merging"),
            "{g}"
        );
        assert!(
            g.contains("Write the failing test, run it, commit it."),
            "{g}"
        );
        assert!(!g.contains("Resolve by both sides' intent."), "{g}");
        assert!(
            text.contains("## The gates (what the merge checks)"),
            "{text}"
        );
    })
}

#[test]
fn missing_reports_leave_interfaces_empty() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let (_d, db, _) = setup().await;
        let (parts, _) = gathered(&db, "task:J#2").await;
        let i = parts
            .iter()
            .find(|(p, _)| *p == BriefPart::Interfaces)
            .unwrap();
        assert!(i.1.is_empty());
        assert_eq!(parts.len(), 9);
    })
}

#[test]
fn edited_brief_wins() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let (_d, db, _) = setup().await;
        assert_eq!(db.read(|c| edited(c, "J#1")).await.unwrap(), None);
        for text in ["mine", "mine, again"] {
            let id = db
                .write(meta(Class::User), move |tx| set_in(tx, "J#1", text.into()))
                .await
                .unwrap();
            assert_eq!(id, "note:brief-J#1");
        }
        assert_eq!(
            db.read(|c| edited(c, "task:J#1")).await.unwrap().as_deref(),
            Some("mine, again")
        );
        assert!(
            db.write(meta(Class::User), |tx| set_in(tx, "J#9", "x".into()))
                .await
                .is_err()
        );
    })
}

/// Pure (D): a temp store.  A graph plan's task body is in its worker's brief, so a proposal from Say needs no
/// `brief/set`.
#[test]
fn the_brief_carries_the_body() {
    saman::Executor::new(2).unwrap().block_on(async move {
        use crate::runner::graph_plan_tests::{front, proposed};
        let dir = tempfile::tempdir().unwrap();
        let f = front(dir.path()).await;
        let (id, _) = proposed(
            &f,
            dir.path(),
            json!([{"number": "1", "title": "look", "role": "review",
                "body": "Read the settings code and list each default."}]),
        )
        .await;
        let b = build(&f, &format!("{id}#1"), None, false).await.unwrap();
        assert!(
            b.text
                .contains("Read the settings code and list each default."),
            "{}",
            b.text
        );
        f.end_now().await;
    })
}

#[test]
fn cap_cuts_at_a_heading() {
    let mut section = String::from("### Task 1: big\n\n");
    for i in 0..40 {
        section.push_str(&format!("#### Part {i}\n\n{}\n\n", "word ".repeat(100)));
    }
    let parts = vec![
        (BriefPart::PlanSection, section.clone()),
        (BriefPart::Check, "run it".into()),
    ];
    let (text, parts, cut) = assemble("J#1", parts, "see the plan");
    assert!(cut && text.len() <= CAP);
    let kept = &parts[0].1;
    assert!(kept.len() < section.len());
    let body = kept.split("\n\n[cut here").next().unwrap();
    assert!(section.starts_with(body));
    // the cut is before a heading: what follows in the original starts with one
    assert!(section[body.len()..].trim_start().starts_with("####"));
    assert!(kept.contains("[cut here to fit the brief: see the plan]"));
    assert!(text.contains("run it"));
}

#[test]
fn a_brief_for_an_agent_takes_nothing_from_a_denied_plan() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let (d, db, plan) = setup().await;
        let config = d.path().join("config");
        let home = d.path().to_path_buf();
        let list = saman::blocking::FS
            .run("test-brief-deny", move |b| {
                let text = json!({"version": 1, "entries": [{"kind": "file", "path": plan}]});
                eitri::fs::create_dir_all(b, &config).unwrap();
                eitri::replace_file(
                    b,
                    &config.join(norn::deny::DENY_FILE),
                    text.to_string().as_bytes(),
                )
                .unwrap();
                std::sync::Arc::new(norn::deny::DenyList::load(b, &home, &config))
            })
            .await
            .unwrap();
        let at = db.read(move |c| where_of(c, "J#1")).await.unwrap();
        let l = list.clone();
        let files = saman::blocking::FS
            .run("test-brief-files", move |b| Files::read(b, &at, Some(&l)))
            .await
            .unwrap();
        let kept = norn::kept::kept_by(&db, list);
        let gate = MatrixGate::default();
        let (parts, _) = kept
            .read(&db, move |c, kept| {
                let ctx = ActionCtx::default();
                gather(c, &gate, "J#1", (worker(), ctx), 1.0, files.clone(), kept)
            })
            .await
            .unwrap();
        let text: String = parts.iter().map(|(_, t)| t.as_str()).collect();
        assert!(!text.contains("Do one."), "{text}");
        assert!(text.contains("be kind"), "{text}");
    })
}
