//! Revert to here on a store, a repository and the checkpoints, with no agent process (pattern D: each step's I/O is
//! awaited in turn; nothing races).  The source is a finished worker (an entity, no row), so the conversation is not
//! restored and no session runs.
//!
//! The work: a repository with `a.txt` (five lines) at commit H0; step 2's checkpoint is H0's files; the agent then
//! changes `a.txt`'s first line and adds `b.txt` in step 3 (checkpointed), and commits it (H1) unless told not to.

use crate::dispatch::Caller;
use crate::front::Front;
use laekr::snapshot;
use laekr::undo::revert::*;
use runstav::methods::history::{self as w, RevertChoice, RevertMode};
use runstav::registry::Class;
use runstav::wire::Error;
use serde_json::json;
use std::path::Path;
use std::path::PathBuf;
use urdr::graph::entity::Home;

const FIVE: &str = "l1\nl2\nl3\nl4\nl5\n";
const AGENT: &str = "A1\nl2\nl3\nl4\nl5\n";

fn sh(b: &saman::Blocking, dir: &Path, args: &[&str]) -> String {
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

/// [`sh`] from async code: one blocking hop.
async fn sh_on(dir: &Path, args: &[&str]) -> String {
    let dir = dir.to_owned();
    let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
    crate::clock::blocking(move |b| {
        sh(
            b,
            &dir,
            &args.iter().map(String::as_str).collect::<Vec<_>>(),
        )
    })
    .await
    .unwrap()
}

/// The commit WORKTREE's `HEAD` names (one blocking hop: it reads the ref files).
async fn head_at(worktree: &Path) -> Option<String> {
    let worktree = worktree.to_owned();
    crate::clock::blocking(move |b| snapshot::head_of(b, &worktree))
        .await
        .unwrap()
}

/// The work on disk (see the module's doc), before the store knows of it: the hub's front, the checkpoints' root, the
/// worktree, H0, step 2's and step 3's checkpoints and H3.
struct Disk {
    d: tempfile::TempDir,
    f: Front,
    root: PathBuf,
    wt: PathBuf,
    h0: String,
    cp2: String,
    cp3: String,
    h3: String,
}

fn disk(b: &saman::Blocking, commit: bool) -> Disk {
    let d = tempfile::tempdir().unwrap();
    let f = crate::runner::graph_plan_tests::front_in(b, d.path());
    f.in_process_jobs
        .store(true, std::sync::atomic::Ordering::Relaxed);
    for s in ["home", "config", "hub"] {
        eitri::fs::create_dir_all(b, d.path().join(s)).unwrap();
    }
    annall::done(
        f.dirs.set(crate::graph::StoreDirs {
            home: d.path().join("home"),
            config: d.path().join("config"),
            hub: d.path().join("hub"),
            checkpoints: snapshot::Checkpoints::unguarded(d.path().join("hub").join("checkpoints")),
        }),
        "tests",
    );
    f.streams
        .start(
            b,
            &d.path().join("hub").join("streams"),
            f.bus.bus().clone(),
            &urdr::disk::Disks::default(),
            &f.tree,
        )
        .unwrap();
    let root = d.path().join("hub").join("checkpoints");
    let wt = d.path().join("wt");
    eitri::fs::create_dir_all(b, &wt).unwrap();
    sh(b, &wt, &["init", "-q", "-b", "main"]);
    eitri::fs::write(b, wt.join("a.txt"), FIVE).unwrap();
    sh(b, &wt, &["add", "-A"]);
    sh(b, &wt, &["commit", "-q", "-m", "base"]);
    let h0 = sh(b, &wt, &["rev-parse", "HEAD"]);
    let cp2 = snapshot::take(
        b,
        &snapshot::Checkpoints::unguarded(root.clone()),
        &wt,
        "s1",
        2,
        &[],
    )
    .unwrap();
    eitri::fs::write(b, wt.join("a.txt"), AGENT).unwrap();
    eitri::fs::write(b, wt.join("b.txt"), "agent's\n").unwrap();
    if commit {
        sh(b, &wt, &["add", "-A"]);
        sh(b, &wt, &["commit", "-q", "-m", "agent"]);
    }
    let cp3 = snapshot::take(
        b,
        &snapshot::Checkpoints::unguarded(root.clone()),
        &wt,
        "s1",
        3,
        &[],
    )
    .unwrap();
    let h3 = sh(b, &wt, &["rev-parse", "HEAD"]);
    Disk {
        d,
        f,
        root,
        wt,
        h0,
        cp2,
        cp3,
        h3,
    }
}

fn user() -> Caller {
    Caller {
        class: Class::User,
        sid: None,
        job: None,
        conn_id: 1,
    }
}

struct Fx {
    _d: tempfile::TempDir,
    f: std::sync::Arc<Front>,
    root: PathBuf,
    wt: PathBuf,
}

impl Fx {
    /// The work above; COMMIT: the agent commits step 3 (the head moves).  SNAPSHOT: step 2 has its checkpoint.
    async fn new(commit: bool, snapshot: bool) -> Fx {
        let Disk {
            d,
            f,
            root,
            wt,
            h0,
            cp2,
            cp3,
            h3,
        } = crate::clock::blocking(move |b| disk(b, commit))
            .await
            .unwrap();
        f.start_owners();
        let cwd = wt.to_string_lossy().into_owned();
        let cp2 = snapshot.then_some(cp2);
        f.writer
            .db
            .write(
                urdr::graph::TxMeta::new("hub", urdr::graph::Class::System, "test"),
                move |tx| {
                    let project = tx.meta().project;
                    let e = |id: &str, kind: &str, data| urdr::graph::entity::EntityNew {
                        id: id.into(),
                        kind: kind.into(),
                        home: Home::found(project, "a fixture"),
                        title: None,
                        status: None,
                        body: None,
                        priority: None,
                        assignee: None,
                        data,
                        origin: urdr::graph::entity::Origin::Recorded,
                        source: None,
                    };
                    urdr::graph::entity::create(
                        tx,
                        e(
                            "session:s1",
                            "session",
                            json!({"profile": "mock", "cwd": cwd, "role": "worker"}),
                        ),
                    )?;
                    tx.sql().execute(
                        "insert into step (session, seq, class, start, snapshot, head) values \
                         ('session:s1', 1, 'tool', 1.0, null, ?1), ('session:s1', 2, 'tool', 2.0, ?2, ?1), \
                         ('session:s1', 3, 'tool', 3.0, ?3, ?4)",
                        (&h0, &cp2, &cp3, &h3),
                    )?;
                    let step = |seq: i64| -> i64 {
                        tx.sql()
                            .query_row(
                                "select id from step where session = 'session:s1' and seq = ?1",
                                [seq],
                                |r| r.get(0),
                            )
                            .unwrap()
                    };
                    let (s2, s3) = (step(2), step(3));
                    urdr::graph::entity::create(
                        tx,
                        e(
                            "decision:1",
                            "decision",
                            json!({"session": "s1", "step": s2, "text": "kept"}),
                        ),
                    )?;
                    urdr::graph::entity::create(
                        tx,
                        e(
                            "decision:2",
                            "decision",
                            json!({"session": "s1", "step": s3, "text": "goes"}),
                        ),
                    )?;
                    Ok(())
                },
            )
            .await
            .unwrap();
        Fx {
            _d: d,
            f: std::sync::Arc::new(f),
            root,
            wt,
        }
    }

    async fn preview(&self) -> Result<w::RevertCard, Error> {
        preview(
            &self.f,
            &user(),
            w::RevertPreviewParams {
                session: Some("s1".into()),
                seq: Some(2),
                decision: None,
                ..Default::default()
            },
        )
        .await
    }

    async fn apply(
        &self,
        id: i64,
        mode: Option<RevertMode>,
        choices: Vec<RevertChoice>,
    ) -> Result<w::Applied, Error> {
        apply(
            &self.f,
            &user(),
            w::RevertApplyParams {
                preview_id: id,
                mode,
                choices,
                message: None,
            },
        )
        .await
    }

    async fn read(&self, rel: &str) -> Option<String> {
        eitri::fs::read_to_string_async(self.wt.join(rel))
            .await
            .ok()
    }

    async fn status_of(&self, n: i64) -> Option<String> {
        let id = format!("decision:{n}");
        self.f
            .writer
            .db
            .read(move |c| Ok(urdr::graph::entity::by_id(c, &id)?.and_then(|e| e.status)))
            .await
            .unwrap()
    }

    async fn undone(&self) -> Vec<i64> {
        self.f
            .writer
            .db
            .read(|c| {
                let mut q = c.prepare(
                    "select seq from step where session = 'session:s1' and undone_by is not null order by seq",
                )?;
                let v = q
                    .query_map([], |r| r.get(0))?
                    .collect::<Result<Vec<i64>, _>>()?;
                Ok(v)
            })
            .await
            .unwrap()
    }

    /// The reverts the streams' store holds as running: their id and what the user chose.
    async fn running(&self) -> Vec<(i64, String)> {
        let svc = laekr::streams::service_of(&self.f).unwrap();
        svc.call(|_b, st| st.reverts_running())
            .await
            .unwrap()
            .unwrap()
            .into_iter()
            .map(|r| (r.id, r.plan))
            .collect()
    }

    /// The row of revert ID: its state and the patches it holds.
    async fn row(&self, id: i64) -> spor::RevertRow {
        let svc = laekr::streams::service_of(&self.f).unwrap();
        svc.call(move |_b, st| st.revert_row(id))
            .await
            .unwrap()
            .unwrap()
            .unwrap()
    }

    /// `a.txt` as the record's UNDONE ref keeps it (one blocking hop: git reads the shadow repository).
    async fn kept(&self, undone: &str) -> Vec<u8> {
        let (root, wt, undone) = (self.root.clone(), self.wt.clone(), undone.to_owned());
        crate::clock::blocking(move |b| snapshot::blob(b, &root, &wt, &undone, "a.txt"))
            .await
            .unwrap()
            .unwrap()
    }

    /// Whether a runner's patch JOB for session `s1` is kept by the revert that runs (one blocking hop).
    async fn patch_returned(&self, job: &'static str) -> bool {
        let f = self.f.clone();
        crate::clock::blocking(move |b| patch_returned(b, &f, "s1", job))
            .await
            .unwrap()
    }
}

/// A card is kept as a row of the streams' store, and applied once: a second apply is stale.  The row ends done.
#[test]
fn a_card_is_a_row_and_is_applied_once() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let fx = Fx::new(false, true).await;
        let card = fx.preview().await.unwrap();
        assert_eq!(
            fx.row(card.preview_id).await.state,
            spor::RevertState::Planned
        );
        fx.apply(card.preview_id, None, vec![]).await.unwrap();
        assert_eq!(fx.read("a.txt").await.as_deref(), Some(FIVE));
        assert_eq!(fx.row(card.preview_id).await.state, spor::RevertState::Done);
        let e = fx.apply(card.preview_id, None, vec![]).await.unwrap_err();
        assert!(e.message.starts_with("stale:"), "{e:?}");
        fx.f.end_now().await;
    })
}

/// A revert's files go into the streams as takes with the revert's cause (`revert:<row id>`): the revert's record.
#[test]
fn a_revert_puts_its_files_into_the_streams() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let fx = Fx::new(false, true).await;
        let card = fx.preview().await.unwrap();
        fx.apply(card.preview_id, None, vec![]).await.unwrap();
        let svc = laekr::streams::service_of(&fx.f).unwrap();
        let key = format!("revert:{}", card.preview_id);
        let n = svc
            .call(move |b, st| -> villa::Result<usize> {
                let mut n = 0;
                for s in st.streams()? {
                    n += st
                        .takes(b, s.id)?
                        .iter()
                        .filter(|t| t.cause.turn.as_deref() == Some(key.as_str()))
                        .count();
                }
                Ok(n)
            })
            .await
            .unwrap()
            .unwrap();
        assert!(n > 0, "the revert made no take");
        fx.f.end_now().await;
    })
}

/// A runner's patch that comes back while a revert of its session runs is kept on the revert's row, in the store: a
/// second row of the same session reads it, and nothing is applied.
#[test]
fn a_runners_patch_is_held_on_the_running_row() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let fx = Fx::new(false, true).await;
        assert!(!fx.patch_returned("job-0").await, "no revert runs");
        let card = fx.preview().await.unwrap();
        let plan = take(&fx.f, card.preview_id).await.unwrap();
        let saved = Saved {
            id: card.preview_id,
            plan,
            mode: RevertMode::KeepMine,
            choices: vec![],
            message: None,
            acp_before: None,
        };
        let svc = laekr::streams::service_of(&fx.f).unwrap();
        let json = serde_json::to_string(&saved).unwrap();
        laekr::streams::revert::event(
            &svc,
            saved.id,
            spor::RevertEvent::Begin {
                step: "Begin".into(),
                saved: json,
            },
        )
        .await
        .unwrap();
        assert!(fx.patch_returned("job-1").await);
        assert_eq!(fx.row(saved.id).await.held, ["job-1"]);
        fx.f.end_now().await;
    })
}

/// A finished worker's revert: the files back at the step, the decision after it withdrawn and the one at it kept,
/// the later step marked undone, one forward commit, the conversation not restored with the label, a fork offered.
#[test]
fn a_finished_worker_reverts_code_decisions_and_commit() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let fx = Fx::new(true, true).await;
        let card = fx.preview().await.unwrap();
        assert_eq!(
            card.conversation,
            w::ConversationRestore::NotRestored {
                label: FINISHED.into()
            }
        );
        assert!(card.fork && card.blocked.is_empty() && card.overlaps.is_empty());
        assert_eq!(card.files, ["a.txt", "b.txt"]);
        let head = head_at(&fx.wt).await;
        let a = fx.apply(card.preview_id, None, vec![]).await.unwrap();
        assert_eq!(fx.read("a.txt").await.as_deref(), Some(FIVE));
        assert_eq!(fx.read("b.txt").await, None);
        assert_eq!(fx.status_of(2).await.as_deref(), Some("withdrawn"));
        assert_eq!(fx.status_of(1).await, None);
        assert_eq!(fx.undone().await, [3]);
        assert!(a.commit.is_some() && a.commit != head, "{a:?}");
        assert_eq!(sh_on(&fx.wt, &["rev-list", "--count", "HEAD"]).await, "3");
        assert_eq!(sh_on(&fx.wt, &["status", "--porcelain"]).await, "");
        assert_eq!(a.conversation, card.conversation);
        assert!(fx.running().await.is_empty());
        assert_eq!(fx.row(card.preview_id).await.state, spor::RevertState::Done);
        fx.f.end_now().await;
    })
}

/// The head did not move after the step (the agent committed nothing): the files go back and nothing is committed.
#[test]
fn no_commit_when_head_is_unchanged() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let fx = Fx::new(false, true).await;
        let head = head_at(&fx.wt).await;
        let card = fx.preview().await.unwrap();
        let a = fx.apply(card.preview_id, None, vec![]).await.unwrap();
        assert_eq!(a.commit, None);
        assert_eq!(head_at(&fx.wt).await, head);
        assert_eq!(fx.read("a.txt").await.as_deref(), Some(FIVE));
        fx.f.end_now().await;
    })
}

/// The commits after the step become one forward commit: the agent's commit stays in the log, and the new one undoes
/// it.
#[test]
fn commits_after_the_step_get_one_forward_commit() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let fx = Fx::new(true, true).await;
        let card = fx.preview().await.unwrap();
        let a = fx.apply(card.preview_id, None, vec![]).await.unwrap();
        let log = sh_on(&fx.wt, &["log", "--format=%s"]).await;
        assert_eq!(log, "revert to step 2 of session s1\nagent\nbase");
        assert_eq!(a.commit, head_at(&fx.wt).await);
        fx.f.end_now().await;
    })
}

/// The user edited a line the agent did not touch after the agent's last step: the revert merges, so the agent's line
/// goes back and the user's edit stays.  The file is listed as edited later without overlapping.
#[test]
fn users_later_edit_is_merged_not_overwritten() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let fx = Fx::new(false, true).await;
        eitri::fs::write_async(fx.wt.join("a.txt"), "A1\nl2\nl3\nl4\nU5\n")
            .await
            .unwrap();
        let card = fx.preview().await.unwrap();
        assert_eq!(card.non_overlapping_files, ["a.txt"]);
        assert!(card.overlaps.is_empty());
        let a = fx.apply(card.preview_id, None, vec![]).await.unwrap();
        assert_eq!(
            fx.read("a.txt").await.as_deref(),
            Some("l1\nl2\nl3\nl4\nU5\n")
        );
        assert!(a.skipped.is_empty(), "{:?}", a.skipped);
        fx.f.end_now().await;
    })
}

/// The user edited the agent's own line after it: an overlap.  With no answer the user's file stays as it is (never
/// overwritten) and is listed; taking the reverted file writes the step's, and the user's version is kept under the
/// record's `undone` ref.
#[test]
fn users_conflicting_edit_is_kept_unless_chosen() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let fx = Fx::new(false, true).await;
        let mine = "U1\nl2\nl3\nl4\nl5\n";
        eitri::fs::write_async(fx.wt.join("a.txt"), mine)
            .await
            .unwrap();
        let card = fx.preview().await.unwrap();
        assert_eq!(card.overlaps.len(), 1);
        assert_eq!(card.overlaps[0].path, "a.txt");
        assert_eq!(card.overlaps[0].users.as_deref(), Some(mine));
        assert_eq!(card.overlaps[0].reverted.as_deref(), Some(FIVE));
        let a = fx.apply(card.preview_id, None, vec![]).await.unwrap();
        assert_eq!(fx.read("a.txt").await.as_deref(), Some(mine));
        assert!(
            a.skipped
                .iter()
                .any(|s| s.path == "a.txt" && s.reason == "edited-later"),
            "{:?}",
            a.skipped
        );
        // the agent's b.txt went all the same
        assert_eq!(fx.read("b.txt").await, None);
        fx.f.end_now().await;

        // again, taking the reverted file: the user's version is kept under undone
        let fx = Fx::new(false, true).await;
        eitri::fs::write_async(fx.wt.join("a.txt"), mine)
            .await
            .unwrap();
        let card = fx.preview().await.unwrap();
        let a = fx
            .apply(card.preview_id, None, vec![RevertChoice::TakeReverted])
            .await
            .unwrap();
        assert_eq!(fx.read("a.txt").await.as_deref(), Some(FIVE));
        let kept = fx.kept(&a.undone).await;
        assert_eq!(String::from_utf8(kept).unwrap(), mine);
        fx.f.end_now().await;
    })
}

/// An edited answer writes the user's text in the overlap's place.
#[test]
fn an_edited_answer_writes_its_text() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let fx = Fx::new(false, true).await;
        eitri::fs::write_async(fx.wt.join("a.txt"), "U1\nl2\nl3\nl4\nl5\n")
            .await
            .unwrap();
        let card = fx.preview().await.unwrap();
        fx.apply(
            card.preview_id,
            None,
            vec![RevertChoice::Edited {
                text: "E1\n".into(),
            }],
        )
        .await
        .unwrap();
        assert_eq!(fx.read("a.txt").await.as_deref(), Some("E1\n"));
        fx.f.end_now().await;
    })
}

/// Roll back mine too: every file goes back to the step, and what the user had is kept under `undone`.
#[test]
fn roll_back_mine_keeps_the_users_version_under_undone() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let fx = Fx::new(false, true).await;
        let mine = "A1\nl2\nl3\nl4\nU5\n";
        eitri::fs::write_async(fx.wt.join("a.txt"), mine)
            .await
            .unwrap();
        let card = fx.preview().await.unwrap();
        let a = fx
            .apply(card.preview_id, Some(RevertMode::RollBackMine), vec![])
            .await
            .unwrap();
        assert_eq!(fx.read("a.txt").await.as_deref(), Some(FIVE));
        let kept = fx.kept(&a.undone).await;
        assert_eq!(String::from_utf8(kept).unwrap(), mine);
        fx.f.end_now().await;
    })
}

/// The files moved after the preview (the user typed): `stale`, and nothing was written or recorded.
#[test]
fn stale_preview_is_refused() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let fx = Fx::new(false, true).await;
        let card = fx.preview().await.unwrap();
        eitri::fs::write_async(fx.wt.join("c.txt"), "typed\n")
            .await
            .unwrap();
        let e = fx.apply(card.preview_id, None, vec![]).await.unwrap_err();
        assert!(e.message.starts_with("stale:"), "{e:?}");
        assert_eq!(fx.read("a.txt").await.as_deref(), Some(AGENT));
        assert_eq!(fx.status_of(2).await, None);
        assert!(fx.undone().await.is_empty());
        // a preview is used once
        let e = fx.apply(card.preview_id, None, vec![]).await.unwrap_err();
        assert!(e.message.starts_with("stale:"), "{e:?}");
        fx.f.end_now().await;
    })
}

impl Fx {
    /// A page of card ID: its lists from the card the row holds.
    async fn page(
        &self,
        id: i64,
        limit: u32,
        cursor: Option<runstav::types::Cursor>,
    ) -> Result<w::RevertCard, Error> {
        preview(
            &self.f,
            &user(),
            w::RevertPreviewParams {
                preview_id: Some(id),
                limit: Some(limit),
                cursor,
                ..Default::default()
            },
        )
        .await
    }
}

/// The card is kept whole under its `preview_id`: a page of it is read from the row, the pages follow `next` to the end,
/// and the card is not worked out again (a file the user typed after the preview changes no page).
#[test]
fn a_card_is_paged_from_the_row_that_holds_it() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let fx = Fx::new(false, true).await;
        let whole = fx.preview().await.unwrap();
        assert_eq!(whole.files, ["a.txt", "b.txt"]);
        assert!(whole.next.is_none() && whole.remaining.is_none());
        let id = whole.preview_id;
        eitri::fs::write_async(fx.wt.join("c.txt"), "typed\n")
            .await
            .unwrap();
        let first = fx.page(id, 1, None).await.unwrap();
        assert_eq!(
            (first.files.clone(), first.preview_id),
            (vec!["a.txt".to_owned()], id)
        );
        assert_eq!(first.remaining, Some(1));
        let second = fx.page(id, 1, first.next.clone()).await.unwrap();
        assert_eq!(second.files, ["b.txt"]);
        assert!(second.next.is_none() && second.remaining.is_none());
        assert_eq!(second.effects, whole.effects);
        // the row still holds the card: a page changes nothing
        assert_eq!(fx.row(id).await.state, spor::RevertState::Planned);
        fx.f.end_now().await;
    })
}

/// A cursor of another card, a cursor with no card, a card with a step, and a card that is not there are refused.
#[test]
fn a_page_of_a_card_that_is_not_there_or_not_its_own_is_refused() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let fx = Fx::new(false, true).await;
        let a = fx.preview().await.unwrap();
        let first = fx.page(a.preview_id, 1, None).await.unwrap();
        let b = fx.preview().await.unwrap();
        let e = fx
            .page(b.preview_id, 1, first.next.clone())
            .await
            .unwrap_err();
        assert_eq!(e.path.as_deref(), Some("cursor"), "{e:?}");
        let e = fx.page(9999, 1, None).await.unwrap_err();
        assert!(e.message.starts_with("stale:"), "{e:?}");
        let both = w::RevertPreviewParams {
            preview_id: Some(b.preview_id),
            seq: Some(2),
            session: Some("s1".into()),
            ..Default::default()
        };
        let e = preview(&fx.f, &user(), both).await.unwrap_err();
        assert_eq!(e.path.as_deref(), Some("preview_id"), "{e:?}");
        let lone = w::RevertPreviewParams {
            session: Some("s1".into()),
            seq: Some(2),
            cursor: first.next,
            ..Default::default()
        };
        let e = preview(&fx.f, &user(), lone).await.unwrap_err();
        assert_eq!(e.path.as_deref(), Some("cursor"), "{e:?}");
        fx.f.end_now().await;
    })
}

/// A card ends with the revert that uses it, with a newer preview of its session, or with the session's end: after that
/// its `preview_id` is stale, to a page and to an apply.  There is no timer.
#[test]
fn a_card_ends_with_its_revert_a_newer_preview_or_the_session() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let fx = Fx::new(false, true).await;
        let old = fx.preview().await.unwrap();
        let newer = fx.preview().await.unwrap();
        assert!(matches!(
            fx.row(old.preview_id).await.state,
            spor::RevertState::Failed { .. }
        ));
        assert_eq!(
            fx.row(newer.preview_id).await.state,
            spor::RevertState::Planned
        );
        let e = fx.page(old.preview_id, 1, None).await.unwrap_err();
        assert!(e.message.starts_with("stale:"), "{e:?}");
        let e = fx.apply(old.preview_id, None, vec![]).await.unwrap_err();
        assert!(e.message.starts_with("stale:"), "{e:?}");
        // the session ends
        let svc = laekr::streams::service_of(&fx.f).unwrap();
        let ended = laekr::streams::revert::end_cards(&svc, "s1", SESSION_ENDED).await;
        assert_eq!(ended, [newer.preview_id]);
        let e = fx.page(newer.preview_id, 1, None).await.unwrap_err();
        assert!(e.message.starts_with("stale:"), "{e:?}");
        // a revert that used its card ends it
        let last = fx.preview().await.unwrap();
        fx.apply(last.preview_id, None, vec![]).await.unwrap();
        let e = fx.page(last.preview_id, 1, None).await.unwrap_err();
        assert!(e.message.starts_with("stale:"), "{e:?}");
        fx.f.end_now().await;
    })
}

/// The session ends: the host's hook (`Timeline::session_finished`) ends its cards, and its `preview_id` is stale to a
/// page and an apply.  The hook lets the ending thread go; the test joins it, and then reads the card's pages.
#[test]
fn a_session_that_finishes_ends_its_card() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let fx = Fx::new(false, true).await;
        let card = fx.preview().await.unwrap();
        let first = fx.page(card.preview_id, 1, None).await.unwrap();
        assert!(first.next.is_some());
        // the hook's own function, joined so that the test needs no wait
        let ending = session_ended(&fx.f, "s1").expect("a thread");
        crate::clock::blocking(move |b| saman::join(b, ending))
            .await
            .unwrap()
            .expect("the thread ends");
        let e = fx.page(card.preview_id, 1, first.next).await.unwrap_err();
        assert_eq!(e.path.as_deref(), Some("preview_id"), "{e:?}");
        let e = fx.apply(card.preview_id, None, vec![]).await.unwrap_err();
        assert!(e.message.starts_with("stale:"), "{e:?}");
        // another session's card is not touched
        let other = fx.preview().await.unwrap();
        let ending = session_ended(&fx.f, "s2").expect("a thread");
        crate::clock::blocking(move |b| saman::join(b, ending))
            .await
            .unwrap()
            .expect("the thread ends");
        assert_eq!(
            fx.row(other.preview_id).await.state,
            spor::RevertState::Planned
        );
        fx.f.end_now().await;
    })
}

/// An agent's own connection cannot preview or apply a revert.
#[test]
fn agent_class_is_refused() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let fx = Fx::new(false, true).await;
        let agent = Caller {
            class: Class::Agent,
            sid: Some("s1".into()),
            job: None,
            conn_id: 2,
        };
        let p = w::RevertPreviewParams {
            session: Some("s1".into()),
            seq: Some(2),
            decision: None,
            ..Default::default()
        };
        let e = preview(&fx.f, &agent, p).await.unwrap_err();
        assert!(e.message.starts_with("not-revertible:"), "{e:?}");
        fx.f.end_now().await;
    })
}

/// A step with no checkpoint is older than the history: refused before anything is kept.
#[test]
fn older_than_the_history_is_refused() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let fx = Fx::new(false, false).await;
        // the snapshots' refs of step 2 go too: nothing holds that step
        sh_on(
            &snapshot::repo_of(&fx.root, &fx.wt),
            &["update-ref", "-d", "refs/drgnx/s/s1/2"],
        )
        .await;
        let e = fx.preview().await.unwrap_err();
        assert!(e.message.starts_with("not-revertible:"), "{e:?}");
        fx.f.end_now().await;
    })
}

/// A decision names the step it was recorded in: the preview by decision is the step's.
#[test]
fn preview_by_decision_is_its_step() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let fx = Fx::new(false, true).await;
        let card = preview(
            &fx.f,
            &user(),
            w::RevertPreviewParams {
                session: None,
                seq: None,
                decision: Some(1),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!((card.session.as_str(), card.seq), ("s1", 2));
        fx.f.end_now().await;
    })
}

/// A crash after the record (pending kept, nothing else done): the next start finishes it once, and finishing again
/// changes nothing.
#[test]
fn a_pending_revert_is_finished_at_start_once() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let fx = Fx::new(true, true).await;
        let card = fx.preview().await.unwrap();
        let plan = take(&fx.f, card.preview_id).await.unwrap();
        let saved = Saved {
            id: card.preview_id,
            plan,
            mode: RevertMode::KeepMine,
            choices: vec![],
            message: None,
            acp_before: None,
        };
        // the row began and nothing else was done, as a crash leaves it
        let svc = laekr::streams::service_of(&fx.f).unwrap();
        laekr::streams::revert::event(
            &svc,
            saved.id,
            spor::RevertEvent::Begin {
                step: "Begin".into(),
                saved: serde_json::to_string(&saved).unwrap(),
            },
        )
        .await
        .unwrap();
        assert_eq!(fx.running().await.first().map(|(i, _)| *i), Some(saved.id));
        assert_eq!(fx.read("a.txt").await.as_deref(), Some(AGENT));
        finish_pending(&fx.f).await;
        assert!(fx.running().await.is_empty());
        assert_eq!(fx.read("a.txt").await.as_deref(), Some(FIVE));
        assert_eq!(fx.undone().await, [3]);
        let head = head_at(&fx.wt).await;
        assert_eq!(sh_on(&fx.wt, &["rev-list", "--count", "HEAD"]).await, "3");
        finish_pending(&fx.f).await;
        assert_eq!(head_at(&fx.wt).await, head);
        assert_eq!(fx.status_of(2).await.as_deref(), Some("withdrawn"));
        fx.f.end_now().await;
    })
}

/// Step 0 of the edit system: no old undo method is served, as each could write a wrong text over a file.
#[test]
fn the_hub_refuses_each_old_undo_method_with_a_reason() {
    use runstav::methods::Params;
    saman::Executor::new(2).unwrap().block_on(async move {
        let fx = Fx::new(false, true).await;
        let worktree = fx.wt.to_string_lossy().into_owned();
        for params in [
            Params::HistoryRevertPreview(w::RevertPreviewParams {
                session: Some("s1".into()),
                seq: Some(2),
                ..Default::default()
            }),
            Params::HistoryRevertApply(w::RevertApplyParams {
                preview_id: 1,
                mode: None,
                choices: Vec::new(),
                message: None,
            }),
            Params::HistoryRevertHunk(w::RevertHunkParams {
                worktree: worktree.clone(),
                op: 1,
                path: "a.txt".into(),
                hunk: 0,
            }),
            Params::HistoryTake(w::TakeParams {
                from: "s1".into(),
                worktree: worktree.clone(),
                hunks: Vec::new(),
            }),
            Params::HistoryRedo(w::RedoParams {
                session: "s1".into(),
                op: 1,
            }),
        ] {
            let name = params.variant();
            let answer = crate::agent_core::serve(&fx.f, &user(), params)
                .await
                .ok()
                .expect("a method of the agent core");
            let refusal = format!("{:?}", answer.expect_err(name));
            assert!(
                refusal.contains("undo is switched off"),
                "{name}: {refusal}"
            );
        }
        assert_eq!(
            eitri::fs::read_to_string_async(fx.wt.join("a.txt"))
                .await
                .unwrap(),
            AGENT,
            "no file is written"
        );
        fx.f.end_now().await;
    })
}
