//! The bisect's states as trees: commits, and the edit history's records written over a base commit, in a shadow
//! repository that borrows the project's objects; and a slot's folder moved between them by delta.

use super::bisect::{Candidate, Stage};
use super::bisect_wire::{Make, Pending, commits, materialise, stage_repo};
use rodd::faces::FaceId;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

fn git(b: &saman::Blocking, dir: &Path, args: &[&str]) -> String {
    let out = crate::proc::Command::new("git")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env_remove("GIT_DIR")
        .env_remove("GIT_INDEX_FILE")
        .args(["-c", "user.name=Tess", "-c", "user.email=t@example.invalid"])
        .args(args)
        .current_dir(dir)
        .output(b)
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn commit(b: &saman::Blocking, dir: &Path, files: &[(&str, &str)], msg: &str, at: u64) -> String {
    for (p, t) in files {
        eitri::fs::write(b, dir.join(p), t).unwrap();
    }
    git(b, dir, &["add", "-A"]);
    let date = format!("@{at} +0000");
    let out = crate::proc::Command::new("git")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_DATE", &date)
        .env("GIT_COMMITTER_DATE", &date)
        .args([
            "-c",
            "user.name=Tess",
            "-c",
            "user.email=t@example.invalid",
            "commit",
            "-q",
            "-m",
            msg,
        ])
        .current_dir(dir)
        .output(b)
        .unwrap();
    assert!(out.status.success());
    git(b, dir, &["rev-parse", "HEAD"])
}

fn cand(id: &str) -> Candidate {
    Candidate {
        id: id.into(),
        kind: "save".into(),
        at: 0.0,
        label: id.into(),
        author: None,
        session: None,
        step: None,
        decision: None,
        record: None,
        tree: String::new(),
    }
}

#[test]
fn commits_and_records_become_trees_a_slot_runs() {
    saman::entry(|b| {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("proj");
        eitri::fs::create_dir_all(b, &proj).unwrap();
        git(b, &proj, &["init", "-q", "-b", "main"]);
        eitri::fs::write(b, proj.join("run.sh"), "exit 0\n").unwrap();
        eitri::fs::set_permissions(
            b,
            proj.join("run.sh"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        let c1 = commit(b, &proj, &[("a.py", "x = 1\n")], "first", 1_000);
        let c2 = commit(b, &proj, &[("a.py", "x = 2\n")], "second", 2_000);
        let _c3 = commit(b, &proj, &[("b.py", "y = 1\n")], "add b", 3_000);
        let gd = proj.join(".git");

        // the commits after the good one, oldest first, with their subjects and authors
        let after = commits(b, &gd, Some(&c1), 0.0).unwrap();
        let labels: Vec<&str> = after.iter().map(|p| p.cand.label.as_str()).collect();
        assert_eq!(labels, vec!["second", "add b"]);
        assert_eq!(after[0].cand.id, format!("commit-{}", &c2[..12]));
        assert_eq!(after[0].cand.at, 2_000.0);
        assert_eq!(after[0].cand.author.as_ref().unwrap()["name"], "Tess");
        // with no good commit: those after a time
        assert_eq!(commits(b, &gd, None, 1_500.0).unwrap().len(), 2);

        // a save written over the first commit; a state equal to the one before it is dropped
        let work = tmp.path().join("work");
        let source = work.join("stage");
        let repo = stage_repo(b, &work, &source, &[gd.join("objects")]).unwrap();
        let c1_tree = git(b, &proj, &["rev-parse", &format!("{c1}^{{tree}}")]);
        let mut pending = vec![
            Pending {
                cand: cand("good"),
                make: Make::Tree(c1_tree.clone()),
            },
            Pending {
                cand: cand("save"),
                make: Make::Texts {
                    base: Some(c1.clone()),
                    texts: vec![
                        ("a.py".into(), "x = 9\n".into()),
                        ("lib/new.py".into(), "n = 1\n".into()),
                    ],
                },
            },
        ];
        pending.extend(after);
        pending.push(Pending {
            cand: cand("same"),
            make: Make::Tree(
                pending
                    .last()
                    .map(|p| match &p.make {
                        Make::Tree(t) => t.clone(),
                        Make::Texts { .. } => unreachable!(),
                    })
                    .unwrap(),
            ),
        });
        let states = materialise(b, &repo, pending).unwrap();
        let ids: Vec<&str> = states.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids.len(), 4, "{ids:?}");
        assert_eq!(ids[1], "save");
        assert!(!ids.contains(&"same"));

        // one slot, moved from state to state
        let trees = eykt::snapshot::Checkpoints::unguarded(work.clone());
        let stage = Stage::new(trees, source, work.clone());
        let slot = stage.restore(b, 0, &states[1].tree).unwrap();
        assert_eq!(
            eitri::fs::read_to_string(b, slot.join("a.py")).unwrap(),
            "x = 9\n"
        );
        assert_eq!(
            eitri::fs::read_to_string(b, slot.join("lib/new.py")).unwrap(),
            "n = 1\n"
        );
        assert!(!eitri::fs::present(b, slot.join("b.py")));
        let mode = eitri::fs::metadata(b, slot.join("run.sh"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o111, 0o111, "the base's modes are kept");
        let slot = stage.restore(b, 0, &states[3].tree).unwrap();
        assert_eq!(
            eitri::fs::read_to_string(b, slot.join("a.py")).unwrap(),
            "x = 2\n"
        );
        assert_eq!(
            eitri::fs::read_to_string(b, slot.join("b.py")).unwrap(),
            "y = 1\n"
        );
        assert!(
            !eitri::fs::present(b, slot.join("lib/new.py")),
            "nothing stale stays"
        );

        // the hunks between two states, and a tree with some of them
        let hunks = stage.hunks(b, &states[0].tree, &states[3].tree).unwrap();
        let paths: Vec<&str> = hunks.iter().map(|h| h.path.as_str()).collect();
        assert_eq!(paths, vec!["a.py", "b.py"]);
        let only_b = stage.with_hunks(b, &states[0].tree, &[&hunks[1]]).unwrap();
        let slot = stage.restore(b, 1, &only_b).unwrap();
        assert_eq!(
            eitri::fs::read_to_string(b, slot.join("a.py")).unwrap(),
            "x = 1\n"
        );
        assert_eq!(
            eitri::fs::read_to_string(b, slot.join("b.py")).unwrap(),
            "y = 1\n"
        );
        stage.drop_slots(b);
        assert!(
            !eitri::fs::present(b, work.join("slot-0"))
                && !eitri::fs::present(b, work.join("slot-1"))
        );
    })
    .unwrap();
}

/// The card from the events as they come: the estimate and dots while it runs, then the result with who made the first
/// bad state, its step and decision, and the actions it offers.
#[test]
fn the_card_follows_the_events() {
    use super::bisect_card::{merge, rows};
    use serde_json::json;
    let text = |s: &serde_json::Value| {
        rows(s)
            .iter()
            .map(|r| r.text.clone())
            .collect::<Vec<_>>()
            .join("\n")
    };
    let mut s = serde_json::Value::Null;
    merge(
        &mut s,
        &json!({"bisect": "b1", "state": "checking-good", "dots": [],
                          "estimate": {"runs": 6, "slots": 3, "states": 9}}),
    );
    let t = text(&s);
    assert!(
        t.starts_with("Bisect · 9 states · about 6 runs in 3 slots · checking the good state"),
        "{t}"
    );
    assert!(t.contains("Cancel"));
    merge(
        &mut s,
        &json!({"state": "running", "dots": [
        {"i": 0, "id": "good", "outcome": "good"}, {"i": 1, "id": "s1", "outcome": "skip"},
        {"i": 2, "id": "s2", "outcome": ""}, {"i": 3, "id": "now", "outcome": "bad"}]}),
    );
    assert!(text(&s).contains("● ◌ · ✕"), "{}", text(&s));
    merge(
        &mut s,
        &json!({"state": "found", "dots": [
        {"i": 0, "id": "good", "outcome": "good"}, {"i": 1, "id": "s1", "outcome": "skip"},
        {"i": 2, "id": "s2", "outcome": "bad"}, {"i": 3, "id": "now", "outcome": "bad"}],
        "result": {"first_bad": {"id": "s2", "kind": "agent_step", "label": "Tighten the stock check",
                                 "author": {"agent": "claude"}, "step": "7", "decision": "dec-3", "session": "S1"},
                   "skipped": ["s1"], "flaky": [], "runs": 5}}),
    );
    let t = text(&s);
    assert!(
        t.contains("First bad: Tighten the stock check · claude"),
        "{t}"
    );
    assert!(t.contains("step 7 · decision dec-3 · agent step"), "{t}");
    assert!(t.contains("Or one of the 1 state before it"), "{t}");
    assert!(!t.contains("Cancel"));
    let acts = rows(&s).into_iter().find(|r| r.key == "actions").unwrap();
    let names: Vec<String> = acts
        .props
        .iter()
        .filter(|p| p.2 == "drgnx-debug-bisect-action")
        .map(|p| p.3.as_str().unwrap().to_owned())
        .collect();
    assert_eq!(names, vec!["show", "revert", "ask", "narrow"]);
    // the first bad dot is ringed
    let dots = rows(&s).into_iter().find(|r| r.key == "dots").unwrap();
    assert!(
        dots.runs
            .iter()
            .any(|r| r.2 == FaceId::DebugTimelineCurrent.name())
    );
    // a user's save: no revert or ask; narrowing's result
    let mut u = s.clone();
    u["result"]["first_bad"] =
        json!({"id": "r9", "kind": "save", "label": "a save", "author": {"user": 1}});
    merge(
        &mut u,
        &json!({"state": "narrowed", "hunks": [{"path": "a.py", "hunk": "@@ -1 +1 @@\n-x = 1\n+x = 2\n"}], "of": 4}),
    );
    let t = text(&u);
    assert!(t.contains("First bad: a save · you"), "{t}");
    assert!(
        t.contains("It fails with 1 hunk of the 4:\n  a.py  -x = 1"),
        "{t}"
    );
    assert!(!t.contains("Revert Step") && !t.contains("Narrow"), "{t}");
    // the good state fails too
    let mut g = serde_json::Value::Null;
    merge(
        &mut g,
        &json!({"state": "needs-good", "why": "the good state fails too", "estimate": {"runs": 4, "slots": 1, "states": 3}}),
    );
    assert!(text(&g).contains("the good state fails too: pick an earlier good state"));
}

#[test]
fn a_replayed_predicate_watches_its_place_and_judges_the_run() {
    use super::bisect::Outcome;
    use super::bisect_wire::{outcome_of, watch_of};
    use super::fork::{RunEnd, Watch};
    use runstav::methods::debug_bisect::DebugPredicate;
    let p = |kind: &str, at: &str, condition: Option<&str>| DebugPredicate {
        kind: kind.into(),
        argv: vec![],
        code: None,
        build: vec![],
        timebox_s: None,
        run: Some("r1".into()),
        at: Some(at.into()),
        condition: condition.map(str::to_owned),
    };
    assert_eq!(
        watch_of(&p("exception", "app/stock.py:15", None)).unwrap(),
        Watch::Exception {
            path: "app/stock.py".into(),
            line: 15
        }
    );
    assert_eq!(
        watch_of(&p("probe", "stock.py:3", Some("x < 0"))).unwrap(),
        Watch::Probe {
            path: "stock.py".into(),
            line: 3,
            expr: "x < 0".into()
        }
    );
    assert!(watch_of(&p("probe", "stock.py:x", Some("c"))).is_err());
    let end = |exception: bool, values: &[&str], timed_out: bool| RunEnd {
        exception_at: exception.then(|| ("stock.py".into(), 15)),
        probe_values: values.iter().map(|v| (*v).to_owned()).collect(),
        exit: (!timed_out).then_some(0),
        timed_out,
    };
    // an exception at the place: bad; the run ended without it: good; the time box: skip
    assert_eq!(
        outcome_of("exception", &end(true, &[], false)),
        Outcome::Bad
    );
    assert_eq!(
        outcome_of("exception", &end(false, &[], false)),
        Outcome::Good
    );
    assert!(matches!(
        outcome_of("exception", &end(false, &[], true)),
        Outcome::Skip(_)
    ));
    // a probe's condition true once (Python's True, JS's true): bad; never: good
    assert_eq!(
        outcome_of("probe", &end(false, &["False", "True"], false)),
        Outcome::Bad
    );
    assert_eq!(
        outcome_of("probe", &end(false, &["false", "true"], true)),
        Outcome::Bad
    );
    assert_eq!(
        outcome_of("probe", &end(false, &["False", "False"], false)),
        Outcome::Good
    );
    // the line never ran (the state moved it), or the run was cut before it was true: no answer
    assert!(matches!(
        outcome_of("probe", &end(false, &[], false)),
        Outcome::Skip(_)
    ));
    assert!(matches!(
        outcome_of("probe", &end(false, &["False"], true)),
        Outcome::Skip(_)
    ));
}
