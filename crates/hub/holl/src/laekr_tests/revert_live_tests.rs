//! Revert to here on a live session of the mock agent (`ratatoskr-mock acp --state`, real processes) in a real git
//! tree (pattern C): a test hook parks the revert after a named step and announces it; the test reads what holds
//! there and lets it go on, or ends it there as a crash does, and a second hub on the same stores finishes it.
//!
//! The work: a repository with `a.txt` at its first commit; turn one of the session says something (its first step
//! is the checkpoint the revert goes back to), turn two edits `a.txt` and commits it.

use crate::agents::session::attach_tests::Fx;
use crate::exec::{CheckKind, ExecSpec, Starter, UserJob};
use crate::front::Front;
use laekr::snapshot;
use laekr::undo::revert::*;
use runstav::methods::agents::StartParams;
use runstav::methods::exec::ExecStatus;
use runstav::methods::history as w;
use runstav::wire::Error;
use saman::lock;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::time::Duration;
use stofn::caller::Caller;
use tokio::sync::oneshot;

pub(crate) const FIVE: &str = "l1\nl2\nl3\nl4\nl5\n";

pub(crate) fn git(b: &saman::Blocking, dir: &Path, args: &[&str]) -> String {
    let out = crate::proc::Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output(b)
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// [`git`] from async code: one blocking hop.
pub(crate) async fn git_on(dir: &Path, args: &[&str]) -> String {
    let dir = dir.to_owned();
    let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
    crate::clock::blocking(move |b| {
        git(
            b,
            &dir,
            &args.iter().map(String::as_str).collect::<Vec<_>>(),
        )
    })
    .await
    .unwrap()
}

/// The commit WORKTREE's `HEAD` names (one blocking hop: it reads the ref files).
pub(crate) async fn head(worktree: PathBuf) -> Option<String> {
    crate::clock::blocking(move |b| snapshot::head_of(b, &worktree))
        .await
        .unwrap()
}

pub(crate) fn user() -> Caller {
    crate::runner::user()
}

/// The next step of SID that ends a turn, from STEPS: its `seq`.
pub(crate) async fn turn_end(
    steps: &mut tokio::sync::broadcast::Receiver<crate::agents::StepEvent>,
    sid: &str,
) -> i64 {
    loop {
        // timer: deadline — a turn that never ends fails the wait at 60 s; the step bus sends nothing for a hung turn
        let s = crate::clock::timeout(Duration::from_secs(60), steps.recv())
            .await
            .expect("a step in time")
            .expect("the step bus");
        if s.session == sid && s.step.turn_id.is_some() {
            return s.step.seq as i64;
        }
    }
}

/// One turn of TEXT in SID of FRONT, to its end: the `seq` of its last step.
pub(crate) async fn turn(f: &Front, sid: &str, text: &str) -> i64 {
    let mut steps = f.core.agents.subscribe_steps();
    f.core.agents.send(sid, text.into()).unwrap();
    turn_end(&mut steps, sid).await
}

/// The mock's prompts once one says TEXT.
pub(crate) async fn prompted(fx: &Fx, text: &'static str) -> Vec<serde_json::Value> {
    let path = fx.dir.path().join("a.log");
    crate::clock::blocking(move |b| {
        skuld::wait_until(&format!("the mock is prompted {text:?}"), 60, || {
            let all: Vec<serde_json::Value> = eitri::fs::read_to_string(b, &path)
                .unwrap_or_default()
                .lines()
                .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
                .filter_map(|v| v.get("prompt").cloned())
                .collect();
            all.iter()
                .any(|p| p["text"].as_str().is_some_and(|t| t.contains(text)))
                .then_some(all)
        })
    })
    .await
    .unwrap()
}

pub(crate) async fn row_acp(fx: &Fx, sid: &str) -> Option<String> {
    let s = sid.to_owned();
    fx.runtime
        .read(move |c| {
            Ok(
                c.query_row("select acp from asession where sid = ?1", [&s], |r| {
                    r.get(0)
                })
                .ok(),
            )
        })
        .await
        .unwrap()
}

/// A live session in a repository: its sid and the step turn one ended at.
pub(crate) struct Live {
    pub(crate) fx: Fx,
    pub(crate) sid: String,
    pub(crate) target: i64,
}

/// The streams of the fixture's hub, started as the hub's start does (the sessions write into them, a revert reads them):
/// one blocking hop (the store opens its files).
pub(crate) async fn streams_on(fx: &Fx) {
    let (f, at) = (fx.front.clone(), fx.dir.path().join("hub").join("streams"));
    crate::clock::blocking(move |b| {
        f.streams
            .start(
                b,
                &at,
                f.bus.bus().clone(),
                &urdr::disk::Disks::default(),
                &f.tree,
            )
            .unwrap();
    })
    .await
    .unwrap();
}

/// How many different steps of session `sid` have takes in the streams.
async fn steps_with_takes(fx: &Fx, sid: &str) -> usize {
    let svc = laekr::streams::service_of(&fx.front).unwrap();
    let sid = sid.to_owned();
    svc.call(move |b, st| -> villa::Result<usize> {
        let mut steps = std::collections::BTreeSet::new();
        for s in st.streams()? {
            for t in st.takes(b, s.id)? {
                if t.cause.session.as_deref() == Some(sid.as_str())
                    && let Some(step) = t.cause.step.clone()
                {
                    steps.insert(step);
                }
            }
        }
        Ok(steps.len())
    })
    .await
    .unwrap()
    .unwrap()
}

/// A repository at the fixture's work folder with `a.txt` (FIVE) at its first commit.
pub(crate) async fn base_repo(fx: &Fx) -> PathBuf {
    let wt = fx.work();
    git_on(&wt, &["init", "-q", "-b", "main"]).await;
    eitri::fs::write_async(wt.join("a.txt"), FIVE)
        .await
        .unwrap();
    git_on(&wt, &["add", "-A"]).await;
    git_on(&wt, &["commit", "-q", "-m", "base"]).await;
    wt
}

impl Live {
    pub(crate) async fn new() -> Live {
        let fx = Fx::open_with_graph("").await;
        fx.front
            .in_process_jobs
            .store(true, std::sync::atomic::Ordering::Relaxed);
        base_repo(&fx).await;
        streams_on(&fx).await;
        let sid = start(&fx, None).await;
        // the session's first checkpoint is not always taken (a separate finding): the target is turn two's
        turn(&fx.front, &sid, "zero").await;
        let target = turn(&fx.front, &sid, "one").await;
        turn(&fx.front, &sid, "tool:edit a.txt\ncommit agent").await;
        assert_ne!(fx.read("a.txt").await, FIVE, "the agent's edit");
        Live { fx, sid, target }
    }

    pub(crate) fn wt(&self) -> PathBuf {
        self.fx.work()
    }

    pub(crate) async fn preview(&self) -> w::RevertCard {
        let r = preview(
            &self.fx.front,
            &user(),
            w::RevertPreviewParams {
                session: Some(self.sid.clone()),
                seq: Some(self.target),
                decision: None,
                ..Default::default()
            },
        )
        .await;
        match r {
            Ok(card) => card,
            Err(e) => {
                let key = format!("session:{}", self.sid);
                let steps = self
                    .fx
                    .front
                    .writer
                    .db
                    .read(move |c| norn::read::steps::for_session(c, &key, 0))
                    .await
                    .unwrap();
                let shown: Vec<_> = steps
                    .iter()
                    .map(|s| (s.seq, s.class, s.snapshot.clone(), s.turn_id.clone()))
                    .collect();
                let root = self.fx.dir.path().join("hub").join("checkpoints");
                let refs = snapshot::repo_of(&root, &self.wt());
                let listed = crate::proc::Command::new("git")
                    .args(["for-each-ref"])
                    .current_dir(&refs)
                    .output_async()
                    .await
                    .map(|o| String::from_utf8_lossy(&o.stdout).into_owned());
                panic!(
                    "{e:?}: target {} steps {shown:?} refs {listed:?}",
                    self.target
                )
            }
        }
    }

    /// Apply a fresh preview; the hook parks it after AFTER, where CHECK runs, and GO says whether it goes on.
    async fn apply_parked<C, Fut>(
        &self,
        after: RevertStep,
        go: bool,
        check: C,
    ) -> Result<w::Applied, Error>
    where
        C: FnOnce() -> Fut,
        Fut: std::future::Future<Output = ()>,
    {
        let card = self.preview().await;
        let (reached_tx, reached) = oneshot::channel();
        let (go_tx, go_rx) = oneshot::channel();
        *lock(&self.fx.front.core.reverts.park) = Some(Park {
            after,
            reached: reached_tx,
            go: go_rx,
        });
        let me = user();
        let applying = apply(
            &self.fx.front,
            &me,
            w::RevertApplyParams {
                preview_id: card.preview_id,
                mode: None,
                choices: vec![],
                message: None,
            },
        );
        let parked = async {
            reached.await.expect("the revert parks");
            check().await;
            go_tx.send(go).unwrap();
        };
        let (a, ()) = tokio::join!(applying, parked);
        a
    }

    /// The hub dies at the park: its agent is gone with it (the row stays), its stores end (their leases go, as with a
    /// dead process), and a second hub on the same stores finishes the revert at its start.
    async fn crash_and_restart(&self) -> Front {
        if let Ok(s) = self.fx.front.core.agents.find_process(&self.sid) {
            s.close_now().await;
        }
        self.fx.front.end_now().await;
        self.second().await
    }

    /// A second hub on the fixture's stores, made as the hub's start makes it (one blocking hop: the stores open).
    async fn second(&self) -> Front {
        let (dir, runtime) = (self.fx.dir.path().to_owned(), self.fx.runtime.clone());
        let f = crate::clock::blocking(move |b| {
            let p = |s: &str| dir.join(s);
            let f = Front::new(
                runstav::proof::Cap::generate().unwrap(),
                p("hub-y.sock"),
                crate::store::WorkDb::spawn(p(urdr::graph::WORK_DB)).unwrap(),
                norn::store::CoordDb::spawn(b, p(urdr::graph::WORK_DB)),
            );
            f.settings.open(p("config"), runtime.clone());
            annall::done(
                f.dirs.set(crate::graph::StoreDirs {
                    home: p("home"),
                    config: p("config"),
                    hub: p("hub"),
                    checkpoints: snapshot::Checkpoints::unguarded(p("hub").join("checkpoints")),
                }),
                "live",
            );
            f.streams
                .start(
                    b,
                    &p("hub").join("streams"),
                    f.bus.bus().clone(),
                    &urdr::disk::Disks::default(),
                    &f.tree,
                )
                .unwrap();
            f.in_process_jobs
                .store(true, std::sync::atomic::Ordering::Relaxed);
            f.core.agents.open_store(runtime);
            f
        })
        .await
        .unwrap();
        f.start_owners();
        f.refresh_settings().await;
        f
    }

    /// The reverts of the session in the streams: how many different revert causes its takes carry.
    async fn reverts(&self, f: &Front) -> usize {
        let svc = laekr::streams::service_of(f).unwrap();
        let sid = self.sid.clone();
        svc.call(move |b, st| -> villa::Result<usize> {
            let mut keys = std::collections::BTreeSet::new();
            for s in st.streams()? {
                for t in st.takes(b, s.id)? {
                    if t.cause.session.as_deref() == Some(sid.as_str())
                        && let Some(k) = t.cause.turn.as_deref()
                        && k.starts_with("revert:")
                    {
                        keys.insert(k.to_owned());
                    }
                }
            }
            Ok(keys.len())
        })
        .await
        .unwrap()
        .unwrap()
    }

    async fn forks(&self) -> usize {
        self.fx.logged("a.log", "session/fork").await.len()
    }

    /// Whether a runner's patch JOB for the session is kept by the revert that runs (one blocking hop).
    async fn patch_returned(&self, job: &'static str) -> bool {
        let (f, sid) = (self.fx.front.clone(), self.sid.clone());
        crate::clock::blocking(move |b| patch_returned(b, &f, &sid, job))
            .await
            .unwrap()
    }
}

impl Fx {
    pub(crate) async fn read(&self, rel: &str) -> String {
        eitri::fs::read_to_string_async(self.work().join(rel))
            .await
            .unwrap_or_default()
    }
}

pub(crate) async fn start(fx: &Fx, parent: Option<&str>) -> String {
    let p: StartParams =
        serde_json::from_value(json!({"profile": "mock-claude", "cwd": fx.work()})).unwrap();
    let hub = &fx.front.core.agents;
    match parent {
        None => hub.start(&fx.front, p, &user()).await,
        Some(m) => {
            let sid = crate::agents::session::new_sid().unwrap();
            hub.start_child(&fx.front, p, m, &sid).await
        }
    }
    .expect("a session")
    .id
}

/// The machine's one slot: the jobs of the session run, or queue behind it (one blocking hop: the job store opens).
async fn open_exec(fx: &Fx) {
    let (f, dir) = (fx.front.clone(), fx.dir.path().join("exec"));
    crate::clock::blocking(move |b| {
        f.core.exec.open(
            b,
            dir,
            crate::exec::Hooks {
                admission: crate::runners::local::Admission::Fixed(1),
                doubles: crate::exec::Doubles {
                    plain_sessions: true,
                    ..Default::default()
                },
                systemd: false,
                ..crate::exec::Hooks::new(b)
            },
        )
    })
    .await
    .unwrap();
}

async fn job(fx: &Fx, sid: &str, script: &str) -> String {
    let wt = fx.work();
    fx.front
        .core
        .exec
        .start(ExecSpec {
            starter: Starter::Session(sid.into()),
            cwd: wt.clone(),
            worktree: Some(wt),
            argv: vec!["sh".into(), "-c".into(), script.into()],
            timebox: Duration::from_secs(600),
            kind: CheckKind::Other,
            container: None,
            user: UserJob::default(),
            place: Default::default(),
        })
        .await
        .unwrap()
}

/// A job that says it runs (a file it makes), then sleeps: its id once the file is there.
async fn running_job(fx: &Fx, sid: &str) -> String {
    let started = fx.dir.path().join("first-started");
    let id = job(
        fx,
        sid,
        &format!("touch {}; exec sleep 600", started.display()),
    )
    .await;
    crate::clock::blocking(move |b| {
        skuld::wait_until("the job runs", 60, || {
            eitri::fs::present(b, &started).then_some(())
        })
    })
    .await
    .unwrap();
    id
}

/// The session's running job is stopped before the revert touches a file.
#[test]
fn stops_the_sessions_jobs_first() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let l = Live::new().await;
        open_exec(&l.fx).await;
        let id = running_job(&l.fx, &l.sid).await;
        assert_eq!(
            l.fx.front.core.exec.get(&id).await.unwrap().unwrap().status,
            ExecStatus::Running
        );
        let edited = l.fx.read("a.txt").await;
        let a = l
            .apply_parked(RevertStep::Quiet, true, || async {
                assert_eq!(
                    l.fx.front.core.exec.get(&id).await.unwrap().unwrap().status,
                    ExecStatus::Stopped
                );
                assert_eq!(l.fx.read("a.txt").await, edited, "no file written yet");
            })
            .await
            .unwrap();
        assert_eq!(l.fx.read("a.txt").await, FIVE);
        assert_eq!(a.conversation, w::ConversationRestore::Restored);
        l.fx.front.end_now().await;
    })
}

/// A job of the session waiting in the queue is cancelled: it never starts.
#[test]
fn cancels_queued_jobs() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let l = Live::new().await;
        open_exec(&l.fx).await;
        let first = running_job(&l.fx, &l.sid).await;
        let marker = l.fx.dir.path().join("second-ran");
        let second = job(&l.fx, &l.sid, &format!("touch {}", marker.display())).await;
        assert!(l.fx.front.core.exec.is_queued(&second).await);
        let edited = l.fx.read("a.txt").await;
        l.apply_parked(RevertStep::Quiet, true, || async {
            let exec = &l.fx.front.core.exec;
            assert_eq!(
                exec.get(&first).await.unwrap().unwrap().status,
                ExecStatus::Stopped
            );
            assert_eq!(
                exec.get(&second).await.unwrap().unwrap().status,
                ExecStatus::Stopped
            );
            assert_eq!(l.fx.read("a.txt").await, edited);
        })
        .await
        .unwrap();
        assert!(
            !eitri::fs::present_async(&marker).await,
            "the queued job never started"
        );
        l.fx.front.end_now().await;
    })
}

/// The start itself (`agents::Hub::resume_all`) finishes a revert that a crash cut short.
#[test]
fn the_start_finishes_a_revert_a_crash_cut_short() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let l = Live::new().await;
        let r = l.apply_parked(RevertStep::Files, false, || async {}).await;
        assert!(r.is_err(), "{r:?}");
        let f2 = l.crash_and_restart().await;
        f2.core.agents.resume_all(&f2).await;
        assert_eq!(l.reverts(&f2).await, 1);
        let svc = laekr::streams::service_of(&f2).unwrap();
        assert!(laekr::streams::revert::running(&svc).await.is_empty());
        f2.end_now().await;
        l.fx.front.end_now().await;
    })
}

/// The hub dies after the files are written and before the conversation: the next start finishes the revert from
/// its pending record, one revert record, the conversation rewound once.
#[test]
fn restart_between_code_and_conversation_finishes() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let l = Live::new().await;
        let before = row_acp(&l.fx, &l.sid).await.unwrap();
        let r = l
            .apply_parked(RevertStep::Files, false, || async {
                assert_eq!(l.fx.read("a.txt").await, FIVE);
            })
            .await;
        assert!(r.is_err(), "{r:?}");
        assert_eq!(
            row_acp(&l.fx, &l.sid).await.as_deref(),
            Some(before.as_str())
        );
        assert_eq!(l.forks().await, 0);
        let f2 = l.crash_and_restart().await;
        finish_pending(&f2).await;
        assert_eq!(l.fx.read("a.txt").await, FIVE);
        assert_ne!(row_acp(&l.fx, &l.sid).await.unwrap(), before);
        assert_eq!(l.forks().await, 1);
        assert_eq!(l.reverts(&f2).await, 1);
        let svc = laekr::streams::service_of(&f2).unwrap();
        assert!(laekr::streams::revert::running(&svc).await.is_empty());
        f2.end_now().await;
        l.fx.front.end_now().await;
    })
}

/// The hub dies after the conversation was rewound: the next start does not rewind it again.
#[test]
fn restart_after_the_conversation_does_not_rewind_again() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let l = Live::new().await;
        let r = l
            .apply_parked(RevertStep::Conversation, false, || async {})
            .await;
        assert!(r.is_err(), "{r:?}");
        assert_eq!(l.forks().await, 1);
        let rewound = row_acp(&l.fx, &l.sid).await;
        let f2 = l.crash_and_restart().await;
        finish_pending(&f2).await;
        assert_eq!(l.forks().await, 1, "one session/fork in the mock's log");
        assert_eq!(row_acp(&l.fx, &l.sid).await, rewound);
        assert_eq!(l.reverts(&f2).await, 1);
        f2.end_now().await;
        l.fx.front.end_now().await;
    })
}

/// The hub dies after the forward commit: the next start makes no second one.
#[test]
fn restart_after_the_commit_is_quiet() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let l = Live::new().await;
        let r = l.apply_parked(RevertStep::Commit, false, || async {}).await;
        assert!(r.is_err(), "{r:?}");
        let head_was = head(l.wt()).await;
        let count = git_on(&l.wt(), &["rev-list", "--count", "HEAD"]).await;
        assert_eq!(count, "3", "base, the agent's, the revert's");
        let f2 = l.crash_and_restart().await;
        finish_pending(&f2).await;
        assert_eq!(head(l.wt()).await, head_was);
        assert_eq!(
            git_on(&l.wt(), &["rev-list", "--count", "HEAD"]).await,
            count
        );
        f2.end_now().await;
        l.fx.front.end_now().await;
    })
}

/// Finishing a revert twice (two starts) changes nothing the first did not.
#[test]
fn restart_finishing_twice_changes_nothing() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let l = Live::new().await;
        let r = l.apply_parked(RevertStep::Record, false, || async {}).await;
        assert!(r.is_err(), "{r:?}");
        let f2 = l.crash_and_restart().await;
        finish_pending(&f2).await;
        let (head_was, acp, forks) = (
            head(l.wt()).await,
            row_acp(&l.fx, &l.sid).await,
            l.forks().await,
        );
        assert_eq!(l.fx.read("a.txt").await, FIVE);
        // the second start: the hub before it has ended
        f2.end_now().await;
        let f3 = l.second().await;
        finish_pending(&f3).await;
        assert_eq!(head(l.wt()).await, head_was);
        assert_eq!(row_acp(&l.fx, &l.sid).await, acp);
        assert_eq!(l.forks().await, forks);
        assert_eq!(l.reverts(&f3).await, 1);
        f3.end_now().await;
        l.fx.front.end_now().await;
    })
}

/// A runner's patch for the session that returns once the revert is recorded is kept on its job and listed, never
/// applied; one that returns after the revert finds none running.
#[test]
fn a_runners_patch_after_the_revert_is_kept_not_applied() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let l = Live::new().await;
        let a = l
            .apply_parked(RevertStep::Record, true, || async {
                assert!(l.patch_returned("job-remote-1").await);
            })
            .await
            .unwrap();
        assert_eq!(a.kept_patches, ["job-remote-1"]);
        assert_eq!(l.fx.read("a.txt").await, FIVE);
        assert!(!l.patch_returned("job-remote-2").await);
        l.fx.front.end_now().await;
    })
}

/// A manager's worker reverted: the manager is told, in its own conversation.
/// An edit the agent's own tool wrote out of band (the hub never saw the write) is the agent's step in the history: the
/// step anchors its own record, and a revert to the turn before it brings back the content before it, even when the
/// session wrote the file through the hub after that turn.
#[test]
fn an_out_of_band_edit_is_the_agents_step() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let fx = Fx::open().await;
        fx.front
            .in_process_jobs
            .store(true, std::sync::atomic::Ordering::Relaxed);
        streams_on(&fx).await;
        let wt = base_repo(&fx).await;
        // a worker: a chat's project is read-only, so its `fs/write_text_file` is refused
        let p: StartParams =
            serde_json::from_value(json!({"profile": "mock-claude", "cwd": wt, "role": "worker"}))
                .unwrap();
        let sid = fx
            .front
            .core
            .agents
            .start(&fx.front, p, &user())
            .await
            .expect("a session")
            .id;
        turn(&fx.front, &sid, "zero").await;
        let target = turn(&fx.front, &sid, "fs:write a.txt base\\n").await;
        assert_eq!(fx.read("a.txt").await, "base\n", "the handler wrote it");
        // the session writes the file through the hub, then (its next call) edits it with its own tool
        turn(&fx.front, &sid, "fs:write a.txt mine\\n").await;
        turn(&fx.front, &sid, "tool:edit a.txt").await;
        assert_eq!(fx.read("a.txt").await, "mine\nedited by ratatoskr-mock\n");
        // the edit the hub never saw is a take of the session's own step in the streams, after the write's
        assert!(
            steps_with_takes(&fx, &sid).await >= 2,
            "the write and the edit are each a step with takes"
        );
        let l = Live { fx, sid, target };
        let card = l.preview().await;
        apply(
            &l.fx.front,
            &user(),
            w::RevertApplyParams {
                preview_id: card.preview_id,
                mode: None,
                choices: vec![],
                message: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(l.fx.read("a.txt").await, "base\n");
        l.fx.front.end_now().await;
    })
}

/// A shell step that writes a file and then runs on for seconds (a build) is that step's edit: the watcher's event about
/// the write waits while the call runs, the step claims it when it closes, and a revert to the turn before undoes it.
#[test]
fn a_long_shell_step_is_its_own_edit() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let fx = Fx::open().await;
        fx.front
            .in_process_jobs
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let wt = base_repo(&fx).await;
        streams_on(&fx).await;
        let p: StartParams =
            serde_json::from_value(json!({"profile": "mock-claude", "cwd": wt, "role": "worker"}))
                .unwrap();
        let sid = fx
            .front
            .core
            .agents
            .start(&fx.front, p, &user())
            .await
            .expect("a session")
            .id;
        turn(&fx.front, &sid, "zero").await;
        let target = turn(&fx.front, &sid, "fs:write a.txt base\\n").await;
        turn(&fx.front, &sid, "tool:run echo shell >> a.txt; sleep 3").await;
        assert_eq!(fx.read("a.txt").await, "base\nshell\n");
        // the shell's write is a take of the session's own step in the streams, after the hub write's
        assert!(
            steps_with_takes(&fx, &sid).await >= 2,
            "the write and the shell step are each a step with takes"
        );
        let l = Live { fx, sid, target };
        // the shell call named no file, so the change can be the user's too: the card asks, with both texts
        let card = l.preview().await;
        assert_eq!(card.overlaps.len(), 1, "it asks");
        apply(
            &l.fx.front,
            &user(),
            w::RevertApplyParams {
                preview_id: card.preview_id,
                mode: None,
                choices: vec![w::RevertChoice::TakeReverted],
                message: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(l.fx.read("a.txt").await, "base\n");
        l.fx.front.end_now().await;
    })
}

#[test]
fn manager_is_told() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let fx = Fx::open().await;
        fx.front
            .in_process_jobs
            .store(true, std::sync::atomic::Ordering::Relaxed);
        base_repo(&fx).await;
        streams_on(&fx).await;
        let manager = start(&fx, None).await;
        turn(&fx.front, &manager, "one").await;
        let sid = start(&fx, Some(&manager)).await;
        turn(&fx.front, &sid, "zero").await;
        let target = turn(&fx.front, &sid, "one").await;
        turn(&fx.front, &sid, "tool:edit a.txt").await;
        let l = Live { fx, sid, target };
        let card = l.preview().await;
        apply(
            &l.fx.front,
            &user(),
            w::RevertApplyParams {
                preview_id: card.preview_id,
                mode: None,
                choices: vec![],
                message: None,
            },
        )
        .await
        .unwrap();
        let macp = row_acp(&l.fx, &manager).await.unwrap();
        let prompts = prompted(&l.fx, "reverted").await;
        let told: Vec<&str> = prompts
            .iter()
            .filter(|p| p["sessionId"] == json!(macp))
            .filter_map(|p| p["text"].as_str())
            .filter(|t| t.contains("reverted"))
            .collect();
        assert_eq!(told.len(), 1, "{prompts:?}");
        assert!(told[0].contains(&l.sid), "{}", told[0]);
        l.fx.front.end_now().await;
    })
}

/// A patch that returns after a `git switch` in a terminal is recorded on the branch that `HEAD` names.
#[test]
fn a_returned_patch_goes_to_the_branch_that_head_names() {
    saman::Executor::new(2).unwrap().block_on(async move {
        use leidangr::exec::ReturnedHistory as _;
        let fx = Fx::open().await;
        let wt = base_repo(&fx).await;
        streams_on(&fx).await;
        let svc = laekr::streams::service_of(&fx.front).unwrap();
        svc.open_project(&wt, "main").await.unwrap();
        git_on(&wt, &["switch", "-q", "-c", "other"]).await;
        let history = crate::exec::Histories {
            tools: fx.front.tool_hub.clone(),
        };
        let at = wt.clone();
        let recorded = crate::clock::blocking(move |b| {
            let writes = [("a.txt".to_string(), Some(b"patched\n".to_vec()))];
            history.record(b, &at, &writes, None, "r1", 0.0).is_ok()
        })
        .await
        .unwrap();
        assert!(recorded);
        let at = wt.clone();
        let texts = svc
            .call(move |b, st| -> villa::Result<Vec<Option<Vec<u8>>>> {
                let mut out = Vec::new();
                for name in ["other", "main"] {
                    let branch = laekr::streams::sessions::repo_branch(b, &at, name);
                    let s = st.trunk(&branch)?;
                    out.push(st.text(b, s, Path::new("a.txt"))?);
                }
                Ok(out)
            })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(texts[0].as_deref(), Some(b"patched\n".as_slice()));
        assert_ne!(texts[1].as_deref(), Some(b"patched\n".as_slice()));
        fx.front.end_now().await;
    });
}

/// A revert that a crash cut short writes, at the next start, only over the texts it was made for: a file that another
/// program changed meanwhile is kept, and the other files are finished.
#[test]
fn a_file_changed_after_a_crash_is_kept_when_the_start_finishes_the_revert() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let l = Live::new().await;
        turn(&l.fx.front, &l.sid, "tool:edit b.txt").await;
        let b = l.wt().join("b.txt");
        assert!(
            eitri::fs::present_async(&b).await,
            "the agent's second file"
        );
        let r = l.apply_parked(RevertStep::Record, false, || async {}).await;
        assert!(r.is_err(), "{r:?}");
        eitri::fs::write_async(l.wt().join("a.txt"), "mine\n")
            .await
            .unwrap();
        let f2 = l.crash_and_restart().await;
        finish_pending(&f2).await;
        assert_eq!(l.fx.read("a.txt").await, "mine\n");
        assert!(
            !eitri::fs::present_async(&b).await,
            "the other file is finished"
        );
        let svc = laekr::streams::service_of(&f2).unwrap();
        assert!(laekr::streams::revert::running(&svc).await.is_empty());
        f2.end_now().await;
        l.fx.front.end_now().await;
    })
}
