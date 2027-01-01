//! test-pattern: scenario (a real hub session on the mock agent, `ratatoskr-mock acp`, one case per finding)
//!
//! A session's life through the hub, on the mock agent: a closed session resumed twice at once is one agent (F1); an
//! agent that crashes waits for the user, its life in the row (F3), and a send resumes it; a kill leaves a tombstone
//! and no live entry (F2); the snapshot's `since` is the row's (the norn review's C12); the Always grants read back from
//! their records (F4).

use super::attach_tests::Fx;
use super::*;
use runstav::methods::agents::{Grant, SessionStatus, StartParams};
use runstav::wire::Error;
use serde_json::json;
use std::os::unix::fs::PermissionsExt;

pub(super) async fn start(fx: &Fx) -> String {
    let p: StartParams =
        serde_json::from_value(json!({"profile": "mock-claude", "cwd": fx.work()})).unwrap();
    fx.front
        .core
        .agents
        .start(&fx.front, p, &crate::runner::user())
        .await
        .expect("a session")
        .id
}

/// Until session SID's status is STATUS.
pub(super) async fn until_status(fx: &Fx, sid: &str, status: SessionStatus) {
    let s = fx.front.core.agents.find_process(sid).unwrap();
    crate::clock::blocking(move |_b| {
        skuld::wait_until("the session's status", 60, || {
            (s.status() == status).then_some(())
        })
    })
    .await
    .unwrap();
}

/// Until the stored row of session SID has a life that WANTED accepts: that life. The row lands after the cell's status
/// changed (the exit's clean-up commits it); one that never lands fails the wait.
async fn until_row(fx: &Fx, sid: &str, wanted: impl Fn(&life::Life) -> bool) -> Option<life::Life> {
    let wanted = &wanted;
    let life = skuld::wait_until_async("the session's row", 60, || async move {
        let life = store::read(&fx.runtime, sid).await.unwrap().map(|r| r.life);
        life.filter(wanted)
    })
    .await;
    Some(life)
}

/// Until the mock's LOG has N lines with KEY.
async fn until_logged(fx: &Fx, key: &'static str, n: usize) -> usize {
    let path = fx.dir.path().join("a.log");
    crate::clock::blocking(move |b| {
        skuld::wait_until("the mock's log", 60, || {
            let got = eitri::fs::read_to_string(b, &path)
                .unwrap_or_default()
                .lines()
                .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
                .filter(|v| v.get(key).is_some())
                .count();
            (got >= n).then_some(got)
        })
    })
    .await
    .unwrap()
}

/// F1: two resumes of a closed session at once launch one agent, and both callers get the same session.
#[test]
fn two_resumes_of_a_closed_session_launch_one_agent() {
    saman::block_on_current(async move {
        let fx = Fx::open().await;
        let sid = start(&fx).await;
        let agents = &fx.front.core.agents;
        agents.find_process(&sid).unwrap().close_now().await;
        let (a, b) = tokio::join!(
            resume_closed(agents, &fx.front, &sid),
            resume_closed(agents, &fx.front, &sid)
        );
        let (a, b) = (a.expect("the first resume"), b.expect("the second resume"));
        assert!(std::sync::Arc::ptr_eq(&a, &b), "one session for the sid");
        assert_eq!(resumes(&fx).await, 1, "one agent launched");
        fx.front.end_now().await;
    })
}

/// F3 (`agents.after-exit = wait`, the default): an agent that crashes is Exited in the row with its exit and stderr;
/// the session stays the hub's; a send resumes it on the same transcript. The cell's status changes in the exit's
/// transition, and the row's commit comes after it (the exit's clean-up writes it), so the test waits for the row.
#[test]
fn an_agent_crash_waits_for_the_user_and_a_send_resumes_it() {
    saman::block_on_current(async move {
        let fx = Fx::open().await;
        let sid = start(&fx).await;
        let agents = &fx.front.core.agents;
        agents.send(&sid, "crash boom".into()).unwrap();
        until_status(&fx, &sid, SessionStatus::Exited).await;
        // the status is the cell's; the row lands with the exit's clean-up, after it
        let row = until_row(&fx, &sid, |l| matches!(l, life::Life::Exited { .. })).await;
        let Some(life::Life::Exited { exit, .. }) = row else {
            panic!("the row says Exited: {row:?}")
        };
        assert_eq!(exit.code, Some(3));
        assert!(exit.stderr_tail.contains("mock crashed: boom"), "{exit:?}");
        assert!(
            agents.find_cell(&sid).is_ok(),
            "the session is still the hub's"
        );
        assert!(
            agents.send(&sid, "say back".into()).is_ok(),
            "a send resumes it"
        );
        assert!(until_logged(&fx, "session/resume", 1).await >= 1);
        fx.front.end_now().await;
    })
}

/// The removal of an extension ends the sessions that run its agent program, and no other.
#[test]
fn the_end_of_an_agent_ends_its_sessions_and_no_other() {
    saman::block_on_current(async move {
        let fx = Fx::open().await;
        let sid = start(&fx).await;
        let agents = &fx.front.core.agents;
        assert!(!agents.end_agent("another").await);
        assert!(
            agents.find_process(&sid).is_ok(),
            "an agent of another name"
        );
        assert!(!agents.end_agent("mock-claude").await, "one stays");
        assert!(agents.find_process(&sid).is_err(), "its session ended");
        fx.front.end_now().await;
    })
}

/// F2: a kill leaves the row as a tombstone and no live session for the sid.
#[test]
fn a_kill_leaves_a_tombstone_and_no_live_session() {
    saman::block_on_current(async move {
        let fx = Fx::open().await;
        let sid = start(&fx).await;
        let agents = &fx.front.core.agents;
        agents.kill(&sid).await.unwrap();
        assert!(
            agents.find_process(&sid).is_err(),
            "no live session after the kill"
        );
        let row = store::read(&fx.runtime, &sid)
            .await
            .unwrap()
            .map(|r| r.life);
        assert!(
            matches!(
                row,
                Some(life::Life::Ended {
                    reason: life::EndReason::UserKill,
                    ..
                })
            ),
            "{row:?}"
        );
        fx.front.end_now().await;
    })
}

/// "Go on" and "Start again" of a session that ended: it is the same session, on its own conversation, and it is in the
/// list again when the user had removed it.
#[test]
fn an_ended_session_goes_on_with_its_conversation() {
    saman::block_on_current(async move {
        let fx = Fx::open().await;
        let sid = start(&fx).await;
        let agents = &fx.front.core.agents;
        agents.send(&sid, "say back".into()).unwrap();
        assert!(until_logged(&fx, "prompt", 1).await >= 1);
        until_status(&fx, &sid, SessionStatus::Idle).await;
        agents.kill(&sid).await.unwrap();
        assert!(
            crate::agents::agents_list::forget(&*fx.front, &sid)
                .await
                .unwrap(),
            "removed from the list"
        );
        let by_id: runstav::methods::agents::ById =
            serde_json::from_value(json!({"id": &sid})).unwrap();
        resume(&*fx.front, &crate::runner::user(), by_id)
            .await
            .expect("an ended session goes on");
        assert!(
            agents.find_process(&sid).is_ok(),
            "it runs, with its own id"
        );
        assert_eq!(resumes(&fx).await, 1, "on its own conversation");
        let ask: runstav::methods::agent_rows::RowsParams =
            serde_json::from_value(json!({"ids": [&sid]})).unwrap();
        let rows = crate::agents::agents_list::rows(&*fx.front, ask)
            .await
            .unwrap();
        assert_eq!(rows.rows.len(), 1, "in the list again");
        fx.front.end_now().await;
    })
}

/// Catches: a session that ended and still holds the checkout it worked in, so that the hub follows it for ever. (The list
/// is told of a project here; no search opens one.)
#[test]
fn a_session_that_ends_holds_no_checkout() {
    use crate::projects::{Asker, Event, Holder};
    saman::block_on_current(async move {
        let fx = Fx::open().await;
        let sid = start(&fx).await;
        let (agents, opens) = (&fx.front.core.agents, &fx.front.opens);
        let checkout = std::path::PathBuf::from("/w/p");
        let asked = Event::Asked {
            id: "p".into(),
            root: checkout.clone(),
            by: Asker::Need,
        };
        opens.apply(asked).unwrap();
        let holder = Holder::Session {
            id: sid.clone(),
            checkout,
        };
        assert!(opens.hold("p", holder, || agents.find_cell(&sid).is_ok()));
        let holders = || opens.read(|l| Some(l.get("p")?.holders.len()));
        assert_eq!(holders(), Some(1), "the session holds it");
        agents.kill(&sid).await.unwrap();
        assert_eq!(holders(), Some(0), "the session ended");
        fx.front.end_now().await;
    })
}

/// Catches: a session that is resumed after the hub's restart and whose checkout the new hub does not follow, because only
/// a session's start holds it. The hold is made on a task of its own, so the test waits for the change of the list.
#[test]
fn a_resumed_session_holds_its_checkout_again() {
    use crate::projects::{Holder, State};
    saman::entry(|_b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let fx = Fx::open().await;
            let sid = start(&fx).await;
            let s = fx.front.core.agents.find_process(&sid).unwrap();
            s.close_now().await;
            drop(s);
            let fx = fx.restart().await;
            let kept = crate::front::open_projects_tests::with_search(
                &fx.front,
                fx.dir.path(),
                &fx.runtime,
                &fx.work(),
            )
            .await;
            let held = || {
                fx.front.opens.read(|l| {
                    let ours = |h: &Holder| matches!(h, Holder::Session { id, .. } if *id == sid);
                    l.iter().any(|(_, p)| {
                        matches!(p.state, State::Open { .. }) && p.holders.iter().any(ours)
                    })
                })
            };
            let start = straumr::Cursor::start(straumr::PROJECTS.into());
            let mut news = fx.front.bus.bus().subscribe([start]);
            assert!(!held(), "a closed session holds nothing after a restart");

            resume_closed(&fx.front.core.agents, &fx.front, &sid)
                .await
                .expect("the resume");
            let bound = std::time::Duration::from_secs(20);
            let seen = crate::clock::real_timeout(bound, async {
                while !held() {
                    news.next().await;
                }
            });
            assert!(
                seen.await.is_ok(),
                "the resumed session does not hold the checkout it works in"
            );
            fx.front.close_projects().await;
            fx.front.end_now().await;
            drop(kept);
        })
    })
    .unwrap();
}

/// The norn review's C12: a session's snapshot says when it entered its state as its row keeps it (`since`), so a hub
/// restart that keeps the state shows the same `since` (the pure restart row is `life_tests`'s).
#[test]
fn a_sessions_snapshot_says_since_from_its_row() {
    saman::block_on_current(async move {
        let fx = Fx::open().await;
        let sid = start(&fx).await;
        let s = fx.front.core.agents.find_process(&sid).unwrap();
        s.close_now().await;
        let row = store::read(&fx.runtime, &sid).await.unwrap();
        let Some(row) = row else {
            panic!("the session has a row")
        };
        assert!(matches!(row.life, life::Life::Closed { .. }), "{row:?}");
        assert_eq!(s.snapshot().since, Some(row.since as f64 / 1000.0));
        fx.front.end_now().await;
    })
}

/// Until session SID's row (as its object holds it) is resuming: the launch is under way and has not landed (it waits
/// on the agent's process, which cannot answer before this task yields).
async fn until_resuming(s: &std::sync::Arc<Session>) {
    let mut w = s.watch();
    while !matches!(s.row().life, life::Life::Resuming { .. }) {
        w.changed().await.unwrap();
    }
}

/// The processes of a fixture's mock agent that still run (their command line names the fixture's folder DIR).
pub(super) fn mocks_in(b: &saman::Blocking, dir: &std::path::Path) -> Vec<i32> {
    let mark = dir.to_string_lossy().into_owned();
    eitri::fs::read_dir(b, crate::platform::PROC)
        .unwrap()
        .filter_map(Result::ok)
        .filter_map(|e| Some((e.file_name().to_string_lossy().parse().ok()?, e.path())))
        .filter(|(_, at)| {
            eitri::fs::read(b, at.join("cmdline"))
                .is_ok_and(|c| String::from_utf8_lossy(&c).contains(&mark))
        })
        .map(|(pid, _)| pid)
        .collect()
}

/// Whether a process of a fixture's mock agent still runs.
fn mock_runs_in(b: &saman::Blocking, dir: &std::path::Path) -> bool {
    !mocks_in(b, dir).is_empty()
}

/// A closed session resumed, and EV done to it once its launch is under way (its object as the hub's table has it,
/// the old one): what the resume answered.
async fn during_resume<F, Fut>(fx: &Fx, sid: &str, ev: F) -> Result<std::sync::Arc<Session>, Error>
where
    F: FnOnce(std::sync::Arc<Session>) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let agents = &fx.front.core.agents;
    let old = agents.find_process(sid).unwrap();
    old.close_now().await;
    let (resumed, ()) = tokio::join!(resume_closed(agents, &fx.front, sid), async {
        until_resuming(&old).await;
        ev(old.clone()).await;
    });
    resumed
}

/// The shared row: a send that reaches the session while its resume launches is delivered by the new launch.
#[test]
fn a_send_queued_during_a_resume_is_delivered_by_the_new_launch() {
    saman::block_on_current(async move {
        let fx = Fx::open().await;
        let sid = start(&fx).await;
        let (agents, id) = (&fx.front.core.agents, sid.as_str());
        let resumed = during_resume(&fx, &sid, move |_| async move {
            agents
                .send(id, "late hi".into())
                .expect("the send is taken");
        })
        .await;
        assert!(resumed.is_ok(), "the resume lands");
        let path = fx.dir.path().join("a.log");
        let got = crate::clock::blocking(move |b| {
            skuld::wait_until("the late send prompted", 30, || {
                eitri::fs::read_to_string(b, &path)
                    .unwrap_or_default()
                    .contains("late hi")
                    .then_some(())
            })
        })
        .await;
        assert!(got.is_ok(), "the send reached the new launch's agent");
        fx.front.end_now().await;
    })
}

/// The shared row: a stop while the resume launches ends the session (the stop wins over the launch that lands).
#[test]
fn a_stop_during_a_resume_ends_the_session() {
    saman::block_on_current(async move {
        let fx = Fx::open().await;
        let sid = start(&fx).await;
        let (agents, id) = (&fx.front.core.agents, sid.as_str());
        let resumed = during_resume(&fx, &sid, move |_| async move {
            agents.stop(id).await.unwrap();
        })
        .await;
        assert!(resumed.is_err(), "the launch does not install");
        assert!(
            fx.front.core.agents.find_process(&sid).is_err(),
            "no live session"
        );
        let row = store::read(&fx.runtime, &sid)
            .await
            .unwrap()
            .map(|r| r.life);
        assert!(
            matches!(
                row,
                Some(life::Life::Ended {
                    reason: life::EndReason::UserStop,
                    ..
                })
            ),
            "{row:?}"
        );
        fx.front.end_now().await;
    })
}

/// The shared row: a kill while the resume launches leaves no agent process behind.
#[test]
fn a_kill_during_a_resume_leaves_no_process() {
    saman::block_on_current(async move {
        let fx = Fx::open().await;
        let sid = start(&fx).await;
        let (agents, id) = (&fx.front.core.agents, sid.as_str());
        let resumed = during_resume(&fx, &sid, move |_| async move {
            agents.kill(id).await.unwrap();
        })
        .await;
        assert!(resumed.is_err(), "the launch does not install");
        assert!(
            fx.front.core.agents.find_process(&sid).is_err(),
            "no live session"
        );
        // the group is ended at once; its reaping is the kernel's
        let dir = fx.dir.path().to_path_buf();
        let gone = crate::clock::blocking(move |b| {
            skuld::wait_until("the agent's process gone", 30, || {
                (!mock_runs_in(b, &dir)).then_some(())
            })
        })
        .await;
        assert!(gone.is_ok(), "no agent process is left over");
        fx.front.end_now().await;
    })
}

/// A step that takes a process out of its cell has counted its clean-up before it returns: a hub's end that finds no
/// process in the cell waits for it.
#[test]
fn a_step_that_takes_the_process_has_counted_its_clean_up() {
    saman::block_on_current(async move {
        let fx = Fx::open().await;
        let sid = start(&fx).await;
        let agents = &fx.front.core.agents;
        let cell = agents.find_cell(&sid).unwrap();
        assert_eq!(agents.cleanups_running(), 0);
        cell.end_by_looking(life::Event::Kill, Going::Killed, || {
            assert!(cell.process().is_none(), "the process left");
            assert_eq!(agents.cleanups_running(), 1);
        })
        .await;
        assert_eq!(agents.cleanups_running(), 0);
        fx.front.end_now().await;
    })
}

/// How many agents the mock resumed or loaded (each a launch on a recorded conversation).
async fn resumes(fx: &Fx) -> usize {
    fx.logged("a.log", "session/resume").await.len()
        + fx.logged("a.log", "session/load").await.len()
}

/// Until the mock's log says TEXT (a prompt it was given).
pub(super) async fn until_said(fx: &Fx, text: &'static str) {
    let path = fx.dir.path().join("a.log");
    let got = crate::clock::blocking(move |b| {
        skuld::wait_until(&format!("the mock is prompted {text:?}"), 30, || {
            eitri::fs::read_to_string(b, &path)
                .unwrap_or_default()
                .contains(text)
                .then_some(())
        })
    })
    .await;
    assert!(got.is_ok(), "the agent was prompted {text:?}");
}

/// The cell design (T7, F1 after a restart): a closed session stays down at a restart, its cell in the hub, and two
/// wakes at once after it launch one agent.
#[test]
fn two_wakes_after_a_restart_launch_one_agent() {
    saman::block_on_current(async move {
        let fx = Fx::open().await;
        let sid = start(&fx).await;
        fx.front
            .core
            .agents
            .find_process(&sid)
            .unwrap()
            .close_now()
            .await;
        let fx = fx.restart().await;
        let agents = &fx.front.core.agents;
        let cell = agents
            .find_cell(&sid)
            .expect("a closed session's cell after the restart");
        assert!(
            matches!(cell.life(), life::Life::Closed { .. }),
            "{:?}",
            cell.life()
        );
        assert_eq!(
            resumes(&fx).await,
            0,
            "a restart launches no closed session"
        );
        let (a, b) = tokio::join!(
            agents.wake(
                &fx.front,
                &sid,
                fylgja::queue::Out::relayed("[job a done]".into()),
                "wake:a".into()
            ),
            agents.wake(
                &fx.front,
                &sid,
                fylgja::queue::Out::relayed("[job b done]".into()),
                "wake:b".into()
            )
        );
        assert!(a.is_ok() && b.is_ok(), "both wakes delivered: {a:?} {b:?}");
        until_said(&fx, "job b done").await;
        assert_eq!(resumes(&fx).await, 1, "one agent launched");
        fx.front.end_now().await;
    })
}

/// A job's end that is delivered twice is the agent's once: with a process (which holds it), and after that process
/// has gone (its transcript on disk holds it): the closed session stays closed.
#[test]
fn the_same_wake_twice_reaches_the_agent_once() {
    saman::block_on_current(async move {
        let fx = Fx::open().await;
        let sid = start(&fx).await;
        let agents = &fx.front.core.agents;
        let deliver = || {
            agents.wake(
                &fx.front,
                &sid,
                fylgja::queue::Out::relayed("[job x1 done]".into()),
                "wake:x1".into(),
            )
        };
        deliver().await.expect("the wake is taken");
        let path = fx.dir.path().join("a.log");
        let said = move |b: &saman::Blocking| {
            eitri::fs::read_to_string(b, &path)
                .unwrap_or_default()
                .lines()
                .filter(|l| l.contains("[job x1 done]"))
                .count()
        };
        let first = said.clone();
        crate::clock::blocking(move |b| {
            skuld::wait_until("the agent is prompted", 30, || (first(b) > 0).then_some(()))
        })
        .await
        .unwrap();
        until_status(&fx, &sid, SessionStatus::Idle).await;
        let again = deliver().await.expect("with a process");
        assert_eq!(format!("{again:?}"), "HeldAlready");
        agents.find_process(&sid).unwrap().close_now().await;
        let after = deliver().await.expect("with no process");
        let cell = agents.find_cell(&sid).unwrap();
        assert!(
            format!("{after:?}") == "HeldAlready"
                && matches!(cell.life(), life::Life::Closed { .. }),
            "{after:?}, {:?}",
            cell.life()
        );
        assert_eq!(crate::clock::blocking(move |b| said(b)).await.unwrap(), 1);
        fx.front.end_now().await;
    })
}

/// The cell design (T7): an exited session stays down at a restart; a send to it after the restart is delivered by
/// one relaunch.
#[test]
fn a_send_to_an_exited_session_after_a_restart_is_delivered_by_one_relaunch() {
    saman::block_on_current(async move {
        let fx = Fx::open().await;
        let sid = start(&fx).await;
        fx.front
            .core
            .agents
            .send(&sid, "crash boom".into())
            .unwrap();
        until_status(&fx, &sid, SessionStatus::Exited).await;
        let fx = fx.restart().await;
        let agents = &fx.front.core.agents;
        let cell = agents
            .find_cell(&sid)
            .expect("an exited session's cell after the restart");
        assert!(
            matches!(cell.life(), life::Life::Exited { .. }),
            "{:?}",
            cell.life()
        );
        assert_eq!(
            resumes(&fx).await,
            0,
            "a restart launches no exited session"
        );
        agents
            .send(&sid, "after the restart".into())
            .expect("the send is taken");
        until_said(&fx, "after the restart").await;
        assert_eq!(resumes(&fx).await, 1, "one relaunch");
        fx.front.end_now().await;
    })
}

/// The cell design (T7, F5): a restart's launch that fails arms its retry on the session's cell (never a session left
/// resuming with no one to try again).
#[test]
fn a_restarts_failed_launch_arms_its_retry_on_the_cell() {
    saman::block_on_current(async move {
        let fx = Fx::open().await;
        let sid = start(&fx).await;
        // the next hub's agent cannot start: its command is not there
        let file = fx.dir.path().join("config/settings.toml");
        eitri::fs::write_async(
            &file,
            "agents.profiles.mock-claude = { provider = \"claude\", command = [\"/nonexistent/agent\"] }\n",
        ).await
        .unwrap();
        eitri::fs::set_permissions_async(&file, std::fs::Permissions::from_mode(0o600))
            .await
            .unwrap();
        let fx = fx.restart().await;
        let cell = fx
            .front
            .core
            .agents
            .find_cell(&sid)
            .expect("the cell of the session whose launch failed");
        assert!(
            matches!(
                cell.life(),
                life::Life::Resuming {
                    tries: 1,
                    retry_at: Some(_),
                    ..
                }
            ),
            "{:?}",
            cell.life()
        );
        fx.front.end_now().await;
    })
}

/// The design's session-owned resources: a session's `mcp.sock` closes only when the session ends, never with a process
/// or a launch attempt.  A closed session's resume that the agent cannot do (its conversation is gone) falls back to a
/// new conversation; a client connected to the socket meanwhile keeps its connection through both attempts.
#[test]
fn failed_resume_attempt_keeps_the_socket() {
    saman::block_on_current(async move {
        let fx = Fx::open().await;
        // the hub's MCP sessions need their store (the fixture's front has none): the session's socket is minted at
        // its first launch
        let tmp = fx.dir.path().to_str().unwrap().to_owned();
        fx.front.mcp.open_store(
            runstav::paths::Env::new(&[("TMPDIR", tmp.as_str())], fx.front.uid),
            fx.dir.path().join("hub-x.sock"),
            fx.runtime.clone(),
        );
        let sid = start(&fx).await;
        let agents = &fx.front.core.agents;
        agents.find_process(&sid).unwrap().close_now().await;
        let socket = fx
            .front
            .mcp
            .socket_of(&sid)
            .expect("the socket stays bound while the session lives, process or not");
        let client = tokio::net::UnixStream::connect(&socket).await.unwrap();
        // the agent no longer has the conversation: its resume is refused
        for f in eitri::fs::read_dir_async(fx.dir.path().join("state"))
            .await
            .unwrap()
        {
            eitri::fs::remove_file_async(f.unwrap().path())
                .await
                .unwrap();
        }
        agents
            .send(&sid, "after the refused resume".into())
            .expect("the send is taken");
        until_said(&fx, "after the refused resume").await;
        assert_eq!(resumes(&fx).await, 1, "the resume was tried once");
        assert_eq!(
            fx.front.mcp.socket_of(&sid).as_ref(),
            Some(&socket),
            "the same socket, bound throughout"
        );
        let mut buf = [0u8; 8];
        let still = matches!(
            client.try_read(&mut buf),
            Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock
        );
        assert!(still, "the client's connection was cut by a launch attempt");
        fx.front.end_now().await;
    })
}

/// F4: the Always grants are read back from their records, revoked ones too.
#[test]
fn the_always_grants_read_back_from_their_records() {
    saman::block_on_current(async move {
        let fx = Fx::open().await;
        let g = Grant {
            id: "always:s1:execute-1".into(),
            session: "s1".into(),
            tool: "execute".into(),
            key: "execute-1".into(),
            title: Some("cargo test".into()),
            card: None,
            at: 1.0,
            revoked: true,
        };
        let data = serde_json::to_value(&g).unwrap();
        let meta = urdr::graph::TxMeta::new("hub", urdr::graph::Class::System, "agents/grants");
        fx.front
            .writer
            .db
            .write(meta, move |tx| {
                norn::write::always::put(tx, "s1:execute-1", data).map(|_| ())
            })
            .await
            .unwrap();
        assert_eq!(load_grants(&fx.front.writer.db, "s1").await, [g]);
        assert!(load_grants(&fx.front.writer.db, "s2").await.is_empty());
        fx.front.end_now().await;
    })
}

/// A session of job J1, as the plan runner starts one.
async fn start_in_job(fx: &Fx) -> String {
    let p: StartParams = serde_json::from_value(
        json!({"profile": "mock-claude", "cwd": fx.work(), "job": "J1", "role": "worker"}),
    )
    .unwrap();
    fx.front
        .core
        .agents
        .start(&fx.front, p, &crate::runner::user())
        .await
        .expect("a session")
        .id
}

/// A text of the hub that is held at the send, whatever the deny list says: its facts cannot be read.
fn held_text(text: &str) -> norn::cleared::Out {
    norn::cleared::Out::with_facts(text.into(), serde_json::Value::Null)
}

async fn held_cards(fx: &Fx) -> i64 {
    fx.front
        .writer
        .db
        .read(|c| {
            Ok(c.query_row(
                "select count(*) from card where title like '%was not sent%'",
                [],
                |r| r.get(0),
            )?)
        })
        .await
        .unwrap()
}

/// A text of the hub that names a file of the work folder, let through by the list, that says SAY.
async fn judged_text(fx: &Fx, say: &str) -> norn::cleared::Out {
    let facts = stjorn::cleared::Facts {
        files: vec![fx.work().join("a.txt").to_string_lossy().into_owned()],
        ..Default::default()
    };
    stjorn::cleared::judged(fx.front.as_ref(), facts, say.to_owned())
        .await
        .expect("the list lets it go")
}

/// The looks of FX's deny list give nothing while DOWN, and count.
fn looks_fail(
    fx: &Fx,
    down: impl Fn(usize) -> bool + Send + Sync + 'static,
) -> std::sync::Arc<std::sync::atomic::AtomicUsize> {
    let looks = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = looks.clone();
    let deny = &fx.front.tools.graph().unwrap().deny;
    deny.at_each_step(move |_, step| {
        if step == norn::deny::Step::Stamps {
            let n = count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            assert!(!down(n), "the disk gives nothing");
        }
    });
    looks
}

/// Catches: a prompt that is lost, or a runner's session that ends with a card, because one look at the deny list gave no
/// answer as the turn asked it.
#[test]
fn a_look_that_fails_once_at_the_turn_holds_nothing_back() {
    saman::block_on_current(async move {
        let fx = Fx::open_with_graph("").await;
        let sid = start_in_job(&fx).await;
        let s = fx.front.core.agents.find_process(&sid).unwrap();
        let text = judged_text(&fx, "say ONCE").await;
        let looks = looks_fail(&fx, |n| n == 0);
        s.prompt(text, crate::agents::queue::Origin::Hub).unwrap();
        until_said(&fx, "say ONCE").await;
        assert!(looks.load(std::sync::atomic::Ordering::SeqCst) >= 2);
        assert_eq!(held_cards(&fx).await, 0);
        fx.front.end_now().await;
    })
}

/// Catches: a text that is sent, or a session that is ended, while the deny list gives no answer; and a prompt that stays
/// after the answer is there again.
#[test]
fn a_prompt_waits_while_the_list_cannot_be_asked_and_goes_at_its_word() {
    saman::block_on_current(async move {
        let fx = Fx::open_with_graph("").await;
        let sid = start_in_job(&fx).await;
        let s = fx.front.core.agents.find_process(&sid).unwrap();
        let text = judged_text(&fx, "say LATER").await;
        let down = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let held = down.clone();
        looks_fail(&fx, move |_| held.load(std::sync::atomic::Ordering::SeqCst));
        s.prompt(text, crate::agents::queue::Origin::Hub).unwrap();
        let seen = s.clone();
        crate::clock::blocking(move |_b| {
            skuld::wait_until("the conversation says that the prompt waits", 60, || {
                let entries = seen.transcript().entries;
                entries
                    .iter()
                    .any(|e| {
                        e.rest
                            .get("text")
                            .and_then(serde_json::Value::as_str)
                            .is_some_and(|t| t.contains("The prompt waits"))
                    })
                    .then_some(())
            })
        })
        .await
        .unwrap();
        assert!(fx.logged("a.log", "prompt").await.is_empty());
        assert_eq!(held_cards(&fx).await, 0);
        down.store(false, std::sync::atomic::Ordering::SeqCst);
        // another door's question has its answer: the word that the turn waits for
        fx.front.tools.graph().unwrap().deny.look().await;
        until_said(&fx, "say LATER").await;
        fx.front.end_now().await;
    })
}

/// A runner's session whose first prompt is held would wait for ever: it ends, and the user gets one card.
#[test]
fn a_new_session_of_a_job_whose_first_prompt_is_held_ends() {
    saman::block_on_current(async move {
        let fx = Fx::open().await;
        let sid = start_in_job(&fx).await;
        let s = fx.front.core.agents.find_process(&sid).unwrap();
        s.prompt(held_text("HELDFIRST"), crate::agents::queue::Origin::Hub)
            .unwrap();
        until_row(&fx, &sid, |l| matches!(l, life::Life::Ended { .. })).await;
        assert_eq!(held_cards(&fx).await, 1);
        fx.front.end_now().await;
    })
}

/// A session that has a conversation keeps it when a later text of the hub is held: the text is dropped with a card, and
/// what the user wrote behind it goes.
#[test]
fn a_held_text_does_not_end_a_session_that_has_a_conversation() {
    saman::block_on_current(async move {
        let fx = Fx::open().await;
        let sid = start_in_job(&fx).await;
        let s = fx.front.core.agents.find_process(&sid).unwrap();
        let go = fx.dir.path().join("go");
        fx.front
            .core
            .agents
            .send(&sid, format!("hold {}", go.display()))
            .unwrap();
        until_said(&fx, "hold ").await;
        s.steer_in(held_text("HELDSTEER"));
        fx.front.core.agents.send(&sid, "say AFTER".into()).unwrap();
        eitri::fs::write_async(&go, "").await.unwrap();
        until_said(&fx, "say AFTER").await;
        until_status(&fx, &sid, SessionStatus::Idle).await;
        assert!(
            fx.front.core.agents.find_process(&sid).is_ok(),
            "the session lives"
        );
        assert_eq!(held_cards(&fx).await, 1);
        fx.front.end_now().await;
    })
}
