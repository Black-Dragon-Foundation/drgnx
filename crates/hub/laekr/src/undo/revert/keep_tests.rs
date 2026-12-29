//! What a revert's plan asks the user about, against a real store and real checkpoints.

use super::*;
use crate::streams::edit::{By, whole_text_events};
use crate::streams::{Service, Sessions};
use einherjar::history::{EditHistory, Landing};
use norn::write::steps::StepClass;
use spor::{Cause, TakeFrom};
use std::sync::Arc;

fn run<F: std::future::Future>(f: F) -> F::Output {
    saman::Executor::new(2).unwrap().block_on(f)
}

/// A checkout on branch `main`, the session's folder `cwd` in it, and the service of its streams.
struct Fx {
    d: tempfile::TempDir,
    top: PathBuf,
    cwd: PathBuf,
    checkpoints: snapshot::Checkpoints,
    svc: Arc<Service>,
}

async fn fx(below: &str) -> Fx {
    let d = tempfile::tempdir().unwrap();
    let top = d.path().join("work");
    let cwd = top.join(below);
    let checkpoints = snapshot::Checkpoints::unguarded(d.path().join("checkpoints"));
    eitri::fs::create_dir_all_async(&cwd).await.unwrap();
    eitri::fs::create_dir_all_async(top.join(".git"))
        .await
        .unwrap();
    eitri::fs::write_async(top.join(".git/HEAD"), "ref: refs/heads/main\n")
        .await
        .unwrap();
    let at = d.path().join("streams");
    let svc = Arc::new(
        crate::clock::blocking(move |b| {
            Service::open(b, &at, straumr::Bus::new(straumr::Limits::default()))
        })
        .await
        .unwrap()
        .unwrap(),
    );
    svc.open_project(&top, "main").await.unwrap();
    Fx {
        d,
        top,
        cwd,
        checkpoints,
        svc,
    }
}

impl Fx {
    /// The session's step `step` writes `text` to `a.txt`; the checkpoint after it.
    fn step(&self, b: &saman::Blocking, step: u64, text: &str) -> String {
        let tree = Sessions::new(self.svc.clone(), Arc::new(|_| false))
            .of_tree(b, &self.cwd)
            .expect("a checkout the editor opened");
        let (file, bytes) = (self.cwd.join("a.txt"), text.as_bytes().to_vec());
        let landing = Landing::new(move |b| {
            eitri::fs::write(b, file, &bytes).map_err(|e| villa::Error::io(e.to_string()))
        });
        let cause = Cause {
            session: Some("s1".into()),
            step: Some(step.to_string()),
            ..Cause::default()
        };
        tree.on_agent_write(b, "a.txt", text.as_bytes(), "s1", cause, &landing)
            .unwrap();
        snapshot::take(b, &self.checkpoints, &self.cwd, "s1", step, &[]).unwrap()
    }

    /// The user's typing that is in no file: the stream's `a.txt` is `text`.
    fn typed(&self, b: &saman::Blocking, text: &str) {
        let (top, text) = (self.top.clone(), text.to_owned());
        let rel = self.cwd.strip_prefix(&self.top).unwrap().join("a.txt");
        self.svc
            .call_sync(b, move |b, st| {
                let branch = crate::streams::sessions::repo_branch(b, &top, "main");
                let s = st.trunk(&branch).unwrap();
                let w = crate::streams::revert::user_writer(st).unwrap();
                let by = By(w, None);
                let evs = whole_text_events(b, st, s, by, &rel, Some(&text), None).unwrap();
                st.take(b, s, &evs, &Cause::default(), TakeFrom::Tool)
                    .unwrap();
            })
            .unwrap();
    }

    /// The plan of a revert to the step whose checkpoint is `to`, with keep mine.
    fn plan(&self, b: &saman::Blocking, to: String) -> Plan {
        let step = norn::read::steps::Step {
            id: 1,
            session: "s1".into(),
            task: None,
            plan: None,
            project: None,
            agent: None,
            provider: None,
            seq: 1,
            class: StepClass::Tool,
            start: 0.0,
            end: Some(0.0),
            tool: None,
            tool_kind: None,
            message_id: None,
            turn_id: None,
            snapshot: Some(to),
            log_version: None,
            tokens_in: 0,
            tokens_out: 0,
            cache_read: 0,
            cache_write: 0,
            cost: None,
            cost_unit: None,
            acp: None,
            head: None,
            history_op: None,
            undone_by: None,
            machine: None,
            slots_used: None,
            slots_total: None,
        };
        let history = FromStreams {
            svc: self.svc.clone(),
            after_step: 1,
        };
        classify(
            b,
            self.checkpoints.clone(),
            self.cwd.clone(),
            "s1".into(),
            1,
            (false, false),
            RestoreLevel::Turn,
            step,
            3,
            (None, Some(history), Vec::new()),
        )
        .unwrap()
        .0
    }
}

fn asked(plan: &Plan) -> bool {
    plan.restore.is_empty() && plan.merges.is_empty() && plan.overlaps.len() == 1
}

/// The user's change outside is in the agent's later file, and the user has typed since: putting the checkpoint back
/// would take that change away with no word.
#[test]
fn keep_mine_asks_when_the_streams_text_is_not_the_disks() {
    run(async {
        let f = fx("").await;
        crate::clock::blocking(move |b| {
            let first = f.step(b, 1, "v1\n");
            eitri::fs::write(b, f.cwd.join("a.txt"), "v2\n").unwrap();
            f.step(b, 3, "v3\n");
            f.typed(b, "v3\ntyped\n");
            let plan = f.plan(b, first);
            assert!(asked(&plan), "{plan:?}");
        })
        .await
        .unwrap();
    });
}

/// The user's change on disk after the agent's last step, with no typing that the streams hold beyond that step: the
/// revert merges it, and asks nothing.
#[test]
fn keep_mine_merges_a_change_on_disk_after_the_last_step() {
    run(async {
        let f = fx("").await;
        crate::clock::blocking(move |b| {
            let first = f.step(b, 1, "a\nb\nc\nd\ne\n");
            f.step(b, 3, "A\nb\nc\nd\ne\n");
            eitri::fs::write(b, f.cwd.join("a.txt"), "A\nb\nc\nd\nE\n").unwrap();
            let plan = f.plan(b, first);
            assert!(plan.overlaps.is_empty(), "{plan:?}");
            let merged: Vec<&str> = plan.merges.iter().map(|m| m.text.as_str()).collect();
            assert_eq!(merged, ["a\nb\nc\nd\nE\n"]);
        })
        .await
        .unwrap();
    });
}

#[test]
fn keep_mine_that_fails_asks_for_each_file() {
    run(async {
        let f = fx("").await;
        crate::clock::blocking(move |b| {
            let first = f.step(b, 1, "v1\n");
            f.step(b, 3, "v3\n");
            urdr::open_fixture(&f.d.path().join("streams/streams.db"))
                .unwrap()
                .execute("drop table causes", [])
                .unwrap();
            let plan = f.plan(b, first);
            assert!(asked(&plan), "{plan:?}");
        })
        .await
        .unwrap();
    });
}

/// The session's folder is below the top: the streams' paths carry it, the checkpoint's do not.
#[test]
fn keep_mine_in_a_subfolder_keeps_the_users_line() {
    run(async {
        let f = fx("sub").await;
        crate::clock::blocking(move |b| {
            let first = f.step(b, 1, "a\nb\nc\nd\ne\n");
            f.step(b, 3, "A\nb\nc\nd\ne\n");
            let mine = "A\nb\nc\nd\nE\n";
            eitri::fs::write(b, f.cwd.join("a.txt"), mine).unwrap();
            f.typed(b, mine);
            let plan = f.plan(b, first);
            assert!(plan.overlaps.is_empty(), "{plan:?}");
            let merged: Vec<(&Path, &str)> = plan
                .merges
                .iter()
                .map(|m| (m.path.as_path(), m.text.as_str()))
                .collect();
            assert_eq!(merged, [(Path::new("a.txt"), "a\nb\nc\nd\nE\n")]);
        })
        .await
        .unwrap();
    });
}

/// A side file that an earlier write of PATH left with TEXT, in the checkout at TOP.
fn left_beside(b: &saman::Blocking, top: &Path, path: &Path, text: &str) {
    let real = eitri::fs::canonicalize(b, path).unwrap();
    let id = eitri::safe::id(real.as_os_str().as_encoded_bytes());
    let name: String = id[..16].iter().map(|x| format!("{x:02x}")).collect();
    eitri::fs::create_dir_all(b, top.join(".git/drgnx")).unwrap();
    eitri::fs::write(b, top.join(format!(".git/drgnx/{name}.side")), text).unwrap();
}

#[test]
fn a_revert_tells_of_a_text_that_its_write_set_aside() {
    run(async {
        let f = fx("").await;
        crate::clock::blocking(move |b| {
            let first = f.step(b, 1, "v1\n");
            f.step(b, 3, "v2\n");
            let plan = f.plan(b, first);
            left_beside(b, &f.top, &f.cwd.join("a.txt"), "a text that nobody saw\n");
            let saved = Saved {
                id: 1,
                plan,
                mode: RevertMode::RollBackMine,
                choices: Vec::new(),
                message: None,
                acp_before: None,
            };
            let (written, _, aside) = write_files(b, &f.checkpoints, &saved).unwrap();
            assert_eq!(written, [PathBuf::from("a.txt")]);
            let (path, note) = aside.first().expect("the text set aside is told");
            assert_eq!(path, Path::new("a.txt"));
            assert!(note.starts_with("written, and "), "{note}");
        })
        .await
        .unwrap();
    });
}

/// A link that became the user's file after the preview is left: the write of links compares first.
#[test]
fn a_link_that_changed_after_the_preview_is_not_restored() {
    run(async {
        let f = fx("").await;
        crate::clock::blocking(move |b| {
            let link = f.cwd.join("l");
            eitri::fs::symlink(b, "a", &link).unwrap();
            let to = snapshot::take(b, &f.checkpoints, &f.cwd, "s1", 1, &[]).unwrap();
            eitri::fs::remove_file(b, &link).unwrap();
            eitri::fs::symlink(b, "c", &link).unwrap();
            let preview = snapshot::tree_now(b, &f.checkpoints, &f.cwd, &f.cwd, &[]).unwrap();
            eitri::fs::remove_file(b, &link).unwrap();
            eitri::fs::write(b, &link, "mine\n").unwrap();
            let links = [PathBuf::from("l")];
            let done =
                snapshot::restore_links(b, &f.checkpoints, &f.cwd, &preview, &to, &links).unwrap();
            assert_eq!(done.skipped.len(), 1, "{:?}", done.skipped);
            assert_eq!(eitri::fs::read_to_string(b, &link).unwrap(), "mine\n");
        })
        .await
        .unwrap();
    });
}
