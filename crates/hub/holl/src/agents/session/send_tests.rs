//! test-pattern: scenario (a real hub session on the mock agent, `ratatoskr-mock acp`, one case per finding)
//!
//! What ends a turn whose prompt has not reached the agent: before the send the hub takes the tree's snapshot, writes the
//! transcript and commits the session's row. Each case holds one of these steps, which then gives no answer, and the
//! turn still ends or goes on: by the user's Stop, by the agent's exit, or by the step's limit on the virtual clock. The
//! prompt is never lost.

use super::attach_tests::Fx;
use super::life_tests::{mocks_in, start, until_said, until_status};
use super::*;
use runstav::methods::agents::SessionStatus;
use std::path::PathBuf;

/// The snapshots before a turn in the project of FX are held (their git runs a filter that waits) until this is dropped.
struct HeldSnapshot {
    /// The pipe that the filter waits on.
    pipe: PathBuf,
    /// The filter makes it when it waits.
    waits: PathBuf,
}

impl HeldSnapshot {
    async fn of(fx: &Fx) -> HeldSnapshot {
        let (dir, work) = (fx.dir.path().to_path_buf(), fx.work());
        crate::clock::blocking(move |b| {
            let (pipe, waits) = (dir.join("hold"), dir.join("waits"));
            let made = crate::proc::Command::new("mkfifo")
                .arg(&pipe)
                .status(b)
                .unwrap();
            assert!(made.success(), "mkfifo");
            eitri::fs::write(b, work.join("a.txt"), "a\n").unwrap();
            let root = dir.join("hub/checkpoints");
            let repo = eykt::snapshot::ensure_repo(b, &root, &work).unwrap();
            let filter = format!(
                "case \"$GIT_INDEX_FILE\" in *index-turn-*) if [ -p '{p}' ]; then : > '{w}'; cat '{p}' > /dev/null; fi;; \
                 esac; cat",
                p = pipe.display(),
                w = waits.display(),
            );
            let set = ["config", "filter.hold.clean", &filter];
            eykt::snapshot::run_git(b, &repo, None, None, &set).unwrap();
            eitri::fs::create_dir_all(b, repo.join("info")).unwrap();
            eitri::fs::write(b, repo.join("info/attributes"), "* filter=hold\n").unwrap();
            HeldSnapshot { pipe, waits }
        })
        .await
        .unwrap()
    }

    /// Until a snapshot waits.
    async fn waits(&self) {
        let waits = self.waits.clone();
        crate::clock::blocking(move |b| {
            skuld::wait_until("a snapshot before the turn", 60, || {
                eitri::fs::present(b, &waits).then_some(())
            })
        })
        .await
        .unwrap();
    }
}

impl Drop for HeldSnapshot {
    fn drop(&mut self) {
        use rustix::fs::{Mode, OFlags};
        // a pipe opened for both ends waits for nobody; its close is the end of the file for the filter
        let both = rustix::fs::open(&self.pipe, OFlags::RDWR | OFlags::CLOEXEC, Mode::empty());
        annall::done(
            rustix::fs::unlink(&self.pipe),
            "the pipe of a held snapshot",
        );
        drop(both);
    }
}

/// The writer of the store DB does nothing until the sender given back is dropped.
async fn held_writer(db: &urdr::Handle) -> std::sync::mpsc::Sender<()> {
    let (go, wait) = std::sync::mpsc::channel::<()>();
    let (tell, told) = tokio::sync::oneshot::channel();
    let db = db.clone();
    saman::spawn("test:held-writer", async move {
        let held = db.write(move |_| {
            saman::delivered(tell.send(()), "the test that holds the writer");
            // the store's own thread: no runtime owns it. The end of the sender is what lets it go
            let end = saman::entry(|b| saman::recv(b, &wait)).expect("the store's thread");
            assert!(end.is_err(), "nothing is sent, the sender is dropped");
            Ok(())
        });
        annall::done(held.await, "the held write");
    })
    .detach("it ends when the test lets the writer go");
    told.await.expect("the writer is held");
    go
}

/// The process of session SID.
fn process(fx: &Fx, sid: &str) -> std::sync::Arc<Session> {
    fx.front.core.agents.find_process(sid).unwrap()
}

fn queued(s: &Session) -> Vec<String> {
    s.cell().row().queue.texts()
}

/// Until the core let the turn's prompt go: from then on the shell writes it down and sends it.
async fn until_sending(s: &std::sync::Arc<Session>) {
    let s = s.clone();
    crate::clock::blocking(move |_b| {
        skuld::wait_until("the turn's send", 60, || {
            (s.cell().row().turn == life::TurnMark::Sent).then_some(())
        })
    })
    .await
    .unwrap();
}

/// Catches: a turn that nobody can stop, because the snapshot before it gives no answer: the Stop waited for the prompt's
/// line, and the session said busy for as long as git ran.
#[test]
fn a_stop_ends_a_turn_whose_snapshot_gives_no_answer() {
    saman::block_on_current(async move {
        let fx = Fx::open().await;
        let sid = start(&fx).await;
        let held = HeldSnapshot::of(&fx).await;
        fx.front
            .core
            .agents
            .send(&sid, "kept prompt".into())
            .unwrap();
        held.waits().await;
        let s = process(&fx, &sid);
        assert!(s.stop_turn());
        assert_eq!(s.status(), SessionStatus::Idle);
        assert_eq!(queued(&s), ["kept prompt"]);
        drop(held);
        fx.front.end_now().await;
        assert!(fx.logged("a.log", "prompt").await.is_empty());
    })
}

/// Catches: a turn that never reaches its agent, because the snapshot before it gives no answer: at the limit the prompt
/// goes, and the turn has no checkpoint.
#[cfg(feature = "test-hooks")]
#[test]
fn a_turn_whose_snapshot_gives_no_answer_goes_on_at_the_limit() {
    crate::clock::on_virtual(async {
        let fx = Fx::open().await;
        let sid = start(&fx).await;
        let held = HeldSnapshot::of(&fx).await;
        fx.front
            .core
            .agents
            .send(&sid, "kept prompt".into())
            .unwrap();
        held.waits().await;
        // One advance, the snapshot's whole limit: its timeout was made before git ran. No second one: the turn's task is
        // outside the clock's tracking (`stall::spawn`), so the advance may return before the turn has run, and a further
        // advance could reach its next limit (the row's, `DISK_WITHIN`), which puts the prompt back in the queue.  The
        // prompt at the agent says that the turn went on: its `Sent` mark can be over before a look sees it
        crate::clock::advance(SNAPSHOT_WITHIN).await;
        until_said(&fx, "kept prompt").await;
        drop(held);
        fx.front.end_now().await;
    });
}

/// Catches: a turn in "sending" with no end and no sign: the store does not commit the session's row, so the prompt never
/// goes. At the limit the turn ends with an error that the user reads, the queue is held with the prompt at its front, and
/// a delivery runs it once.
#[cfg(feature = "test-hooks")]
#[test]
fn a_prompt_whose_row_is_not_committed_ends_its_turn_with_an_error() {
    crate::clock::on_virtual(async {
        let fx = Fx::open().await;
        let sid = start(&fx).await;
        let s = process(&fx, &sid);
        let go = held_writer(&fx.runtime).await;
        fx.front
            .core
            .agents
            .send(&sid, "kept prompt".into())
            .unwrap();
        until_sending(&s).await;
        skuld::wait_until_async("the end of a turn that is not sent", 30, || async {
            crate::clock::advance(DISK_WITHIN).await;
            (s.status() == SessionStatus::Idle).then_some(())
        })
        .await;
        let row = s.cell().row();
        assert_eq!(row.queue.texts(), ["kept prompt"]);
        let kind = life::ErrorKind::NotSent;
        assert!(
            row.holds.contains(&life::Hold::Error { kind }),
            "{:?}",
            row.holds
        );
        assert!(fx.logged("a.log", "prompt").await.is_empty());
        let transcript = fx.dir.path().join(format!("hub/transcripts/{sid}.jsonl"));
        until_reads(transcript, "was not sent").await;

        drop(go);
        let deliver = serde_json::json!({"id": sid, "op": "deliver-queue"});
        let deliver = serde_json::from_value(deliver).unwrap();
        assert_eq!(s.do_op(deliver), Ok(true));
        until_said(&fx, "kept prompt").await;
        until_status(&fx, &sid, SessionStatus::Idle).await;
        assert_eq!(fx.logged("a.log", "prompt").await.len(), 1);
        fx.front.end_now().await;
    });
}

/// Catches: a prompt that goes while the row on the disk still has it, because the store refused the row: a hub killed in
/// that turn runs the prompt again. The turn ends before the send, with the reason, and a delivery runs the prompt once.
#[test]
fn a_prompt_whose_row_the_store_refuses_does_not_go() {
    saman::block_on_current(async move {
        let fx = Fx::open().await;
        let sid = start(&fx).await;
        let s = process(&fx, &sid);
        let sql = |sql: &'static str| fx.runtime.write(move |c| Ok(c.execute_batch(sql)?));
        sql(
            "create trigger refuses before update on asession when new.turn = '\"sent\"' \
             begin select raise(abort, 'no room for the row'); end",
        )
        .await
        .unwrap();
        fx.front
            .core
            .agents
            .send(&sid, "kept prompt".into())
            .unwrap();
        let transcript = fx.dir.path().join(format!("hub/transcripts/{sid}.jsonl"));
        until_reads(transcript, "no room for the row").await;
        let row = s.cell().row();
        assert_eq!(row.queue.texts(), ["kept prompt"]);
        let kind = life::ErrorKind::NotSent;
        assert!(
            row.holds.contains(&life::Hold::Error { kind }),
            "{:?}",
            row.holds
        );
        assert!(fx.logged("a.log", "prompt").await.is_empty());

        sql("drop trigger refuses").await.unwrap();
        let deliver = serde_json::json!({"id": sid, "op": "deliver-queue"});
        let deliver = serde_json::from_value(deliver).unwrap();
        assert_eq!(s.do_op(deliver), Ok(true));
        until_said(&fx, "kept prompt").await;
        until_status(&fx, &sid, SessionStatus::Idle).await;
        assert_eq!(fx.logged("a.log", "prompt").await.len(), 1);
        fx.front.end_now().await;
    });
}

/// Until the file AT has TEXT.
async fn until_reads(at: PathBuf, text: &'static str) {
    crate::clock::blocking(move |b| {
        skuld::wait_until(text, 30, || {
            eitri::fs::read_to_string(b, &at)
                .unwrap_or_default()
                .contains(text)
                .then_some(())
        })
    })
    .await
    .unwrap();
}

/// Catches: a prompt that is lost, because the agent exits after the prompt left the queue and before it was sent. It is
/// at the front of the queue for the next start.
#[test]
fn an_exit_before_the_send_keeps_the_prompt_that_left_the_queue() {
    saman::block_on_current(async move {
        let fx = Fx::open().await;
        let sid = start(&fx).await;
        let s = process(&fx, &sid);
        let go = held_writer(&fx.runtime).await;
        fx.front
            .core
            .agents
            .send(&sid, "kept prompt".into())
            .unwrap();
        until_sending(&s).await;
        let dir = fx.dir.path().to_path_buf();
        let mocks = crate::clock::blocking(move |b| mocks_in(b, &dir))
            .await
            .unwrap();
        assert!(!mocks.is_empty(), "the agent runs");
        for pid in mocks {
            let pid = rustix::process::Pid::from_raw(pid).unwrap();
            // one of them can end with another
            annall::done(
                rustix::process::kill_process(pid, rustix::process::Signal::KILL),
                "the kill of the mock agent",
            );
        }
        until_status(&fx, &sid, SessionStatus::Exited).await;
        assert_eq!(queued(&s), ["kept prompt"]);
        drop(go);
        fx.front.end_now().await;
        assert!(fx.logged("a.log", "prompt").await.is_empty());
    })
}
