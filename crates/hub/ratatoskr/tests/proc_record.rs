//! The hub's record of its children's process groups (docs/develop/hub.md, "The orphan reaper") against real children and
//! a real `runtime.db`: the rows follow the groups, a held writer never holds a spawn, and a hub killed with SIGKILL leaves
//! a group that the next start reaps.  Each test is pattern C (handshake): the writer's own sync count is the wait, and
//! every wait has a bound that fails it in seconds.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use draugr::groups::Owner;
use draugr::{Child, Opts, Record, Spec, boot_id, env, spawn, spawn_with, start_time};
use ratatoskr::proc_record::{Delta, diff, end_unadopted_jobs, reap_recorded, run, start};
use saman::beat::State;
use stund::real::timeout;
use tokio::sync::{Notify, oneshot, watch};
use vitni::runtime_db;

/// No wait of these tests is longer: each ends on its event (a sync, a file, an exit), and this only fails a wait whose
/// event never comes.
const LIMIT: Duration = Duration::from_secs(10);

fn sleeper() -> Spec {
    Spec {
        program: "/bin/sh".into(),
        args: vec!["-c".into(), "exec sleep 300".into()],
        env: env::build(&["PATH"], &[], &[]),
        cwd: None,
        stdin_null: true,
        pass_fds: vec![],
        new_session: false,
    }
}

fn group_exists(pgid: i32) -> bool {
    // SAFETY: kill(2) with signal 0 only probes.
    unsafe { libc::kill(-pgid, 0) == 0 }
}

/// The group is killed when the test ends, whatever happened.
struct Group(i32);

impl Drop for Group {
    fn drop(&mut self) {
        if group_exists(self.0) {
            // SAFETY: SIGKILL to a group this test started.
            unsafe { libc::kill(-self.0, libc::SIGKILL) };
        }
    }
}

fn rec(pid: i32, start: u64) -> Record {
    Record {
        pid: Some(pid),
        start_time: Some(start),
        pgid: Some(pid),
        boot_id: None,
    }
}

async fn rows(db: &urdr::Handle) -> Vec<i32> {
    let mut pids: Vec<i32> = db
        .read(|c| {
            let mut st = c.prepare("select pid from proc")?;
            let rows = st
                .query_map([], |r| r.get::<_, i32>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await
        .unwrap();
    pids.sort_unstable();
    pids
}

/// Wait, a sync at a time, until the rows are PRED.
async fn until_rows(
    db: &urdr::Handle,
    synced: &mut watch::Receiver<u64>,
    pred: impl Fn(&[i32]) -> bool,
) {
    timeout(LIMIT, async {
        loop {
            if pred(&rows(db).await) {
                return;
            }
            synced.changed().await.expect("the writer ended");
        }
    })
    .await
    .expect("the rows did not reach the expected set in time");
}

/// The rows are the hub's own live children minus the rows written: a job's group has none (store batch 6d: a job's
/// process is jobs.db's alone).
#[test]
fn the_rows_are_the_hubs_live_children_minus_the_rows_already_written() {
    let hub = |pid, start| (Owner::Hub, rec(pid, start));
    let written: BTreeSet<(i32, u64)> = [(10, 1), (11, 2)].into();
    let live = [hub(11, 2), (Owner::JobStore, rec(12, 3)), hub(13, 4)];
    let d = diff(&written, &live);
    assert_eq!(
        d,
        Delta {
            add: vec![hub(13, 4)],
            remove: vec![(10, 1)],
        }
    );
    // a pid reused (another start time) is a new group: its old row goes, a new one comes
    let d = diff(&written, &[hub(10, 9), hub(11, 2)]);
    assert_eq!((d.add, d.remove), (vec![hub(10, 9)], vec![(10, 1)]));
}

#[test]
fn a_childs_row_is_there_while_it_runs_and_goes_when_it_ends() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let dir = tempfile::tempdir().unwrap();
            let (_store, db) = runtime_db::open(b, dir.path()).unwrap();
            let mut rec = start(db.clone());
            let mut child = spawn(sleeper()).await.unwrap();
            let pid = child.id();
            let _g = Group(pid);
            until_rows(&db, &mut rec.synced, |r| r == [pid]).await;
            let written = db
                .read(move |c| {
                    Ok(c.query_row(
                        "select start_time, pgid, boot_id from proc where pid = ?1",
                        [pid],
                        |r| {
                            Ok((
                                r.get::<_, i64>(0)?,
                                r.get::<_, i32>(1)?,
                                r.get::<_, String>(2)?,
                            ))
                        },
                    )?)
                })
                .await
                .unwrap();
            assert_eq!(
                written,
                (
                    i64::try_from(start_time(b, pid).unwrap()).unwrap(),
                    pid,
                    boot_id(b).unwrap()
                ),
                "the row names the process by pid, start time, group and boot"
            );
            // SAFETY: SIGKILL to the group this test started.
            unsafe { libc::kill(-pid, libc::SIGKILL) };
            child.wait().await.unwrap();
            until_rows(&db, &mut rec.synced, <[i32]>::is_empty).await;
        })
    })
    .unwrap()
}

#[test]
fn a_clean_stop_leaves_no_row_for_a_child_that_ended() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let dir = tempfile::tempdir().unwrap();
            let (_store, db) = runtime_db::open(b, dir.path()).unwrap();
            let mut rec = start(db.clone());
            let mut child = spawn(sleeper()).await.unwrap();
            let pid = child.id();
            let _g = Group(pid);
            until_rows(&db, &mut rec.synced, |r| r == [pid]).await;
            // SAFETY: SIGKILL to the group this test started.
            unsafe { libc::kill(-pid, libc::SIGKILL) };
            child.wait().await.unwrap();
            // no wait for the writer's own sync: the stop makes the last one, and returns once it is written
            timeout(LIMIT, rec.stop())
                .await
                .expect("the writer did not stop");
            assert!(
                rows(&db).await.is_empty(),
                "a clean stop leaves no row of an ended child"
            );
        })
    })
    .unwrap()
}

/// A child that ignores SIGTERM: the stop escalates (TERM, then KILL at a bound) and ends well inside a second's few.
#[test]
fn a_stop_ends_a_child_that_ignores_term_within_its_bounds() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let dir = tempfile::tempdir().unwrap();
            let (_store, db) = runtime_db::open(b, dir.path()).unwrap();
            let mut rec = start(db.clone());
            let mut spec = sleeper();
            spec.args = vec!["-c".into(), "trap '' TERM; exec sleep 300".into()];
            let mut child = spawn(spec).await.unwrap();
            let pid = child.id();
            let _g = Group(pid);
            until_rows(&db, &mut rec.synced, |r| r == [pid]).await;
            // the row's bound is 5000 ms for the whole stop: the drain keeps well inside it
            timeout(Duration::from_millis(3500), rec.stop())
                .await
                .expect("the stop waited for a child that ignores TERM");
            let status = timeout(LIMIT, child.wait())
                .await
                .expect("the child was not ended")
                .unwrap();
            assert!(
                !status.is_some_and(|s| s.success()),
                "the child ended by a signal: {status:?}"
            );
        })
    })
    .unwrap()
}

#[test]
fn a_child_spawned_before_the_writer_starts_has_its_row() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let dir = tempfile::tempdir().unwrap();
            let (_store, db) = runtime_db::open(b, dir.path()).unwrap();
            // the start path: the old rows are reaped, the writer starts, and a child spawned between the two is not lost
            reap_recorded(&db).await.unwrap();
            let child = spawn(sleeper()).await.unwrap();
            let pid = child.id();
            let _g = Group(pid);
            let mut rec = start(db.clone());
            until_rows(&db, &mut rec.synced, |r| r == [pid]).await;
        })
    })
    .unwrap()
}

/// The spawn options of a job's process: its group is the job store's, not the hub's.
fn job() -> Opts {
    Opts {
        owner: Owner::JobStore,
        ..Opts::default()
    }
}

async fn purpose_of(db: &urdr::Handle, pid: i32) -> String {
    db.read(move |c| {
        Ok(
            c.query_row("select purpose from proc where pid = ?1", [pid], |r| {
                r.get::<_, String>(0)
            })?,
        )
    })
    .await
    .unwrap()
}

/// A job's process outlives the hub (the job store adopts it by pid and start time), so its row is a `job` row and the
/// next start does not reap it; a hub child's row is a `child` row and is reaped, as before.
#[test]
fn a_jobs_group_is_a_job_row_and_a_restart_reaps_only_the_hubs_children() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let dir = tempfile::tempdir().unwrap();
            let (_store, db) = runtime_db::open(b, dir.path()).unwrap();
            let mut rec = start(db.clone());
            let jobs_child = spawn_with(sleeper(), &job()).await.unwrap();
            let mut hubs_child = spawn(sleeper()).await.unwrap();
            let (jp, hp) = (jobs_child.id(), hubs_child.id());
            let (_gj, _gh) = (Group(jp), Group(hp));
            let both = {
                let mut v = [jp, hp];
                v.sort_unstable();
                v
            };
            until_rows(&db, &mut rec.synced, |r| r == both).await;
            assert_eq!(purpose_of(&db, jp).await, "job");
            assert_eq!(purpose_of(&db, hp).await, "child");
            // the next hub starts: the hub's child is reaped, the job is left running with its row
            let killed = reap_recorded(&db).await.unwrap();
            assert_eq!(killed, 1, "only the hub's child is killed");
            hubs_child.wait().await.unwrap();
            assert!(!group_exists(hp), "the hub's child is gone");
            assert!(group_exists(jp), "the job's process still runs");
            assert_eq!(
                rows(&db).await,
                [jp],
                "the job's row stays for the job store"
            );
        })
    })
    .unwrap()
}

/// The job store at start ends every job row it did not adopt (its group killed, its row deleted) and leaves the adopted
/// one running with its row.
#[test]
fn the_job_store_ends_the_job_rows_it_does_not_adopt() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let dir = tempfile::tempdir().unwrap();
            let (_store, db) = runtime_db::open(b, dir.path()).unwrap();
            let mut rec = start(db.clone());
            let mut adopted = spawn_with(sleeper(), &job()).await.unwrap();
            let mut left = spawn_with(sleeper(), &job()).await.unwrap();
            let (ap, lp) = (adopted.id(), left.id());
            let (_ga, _gl) = (Group(ap), Group(lp));
            let both = {
                let mut v = [ap, lp];
                v.sort_unstable();
                v
            };
            until_rows(&db, &mut rec.synced, |r| r == both).await;
            reap_recorded(&db).await.unwrap();
            assert_eq!(rows(&db).await, both, "a restart leaves both job rows");
            let a_start = start_time(b, ap).unwrap();
            let ended = end_unadopted_jobs(
                &db,
                std::sync::Arc::new(move |_b, pid, start| pid == ap && start == a_start),
            )
            .await
            .unwrap();
            assert_eq!(ended, 1, "one group was killed");
            left.wait().await.unwrap();
            assert!(!group_exists(lp), "the job nobody adopted is gone");
            assert!(group_exists(ap), "the adopted job still runs");
            assert_eq!(rows(&db).await, [ap], "its row stays, the other's goes");
            // the adopted job ends: its row goes with it
            // SAFETY: SIGKILL to the group this test started.
            unsafe { libc::kill(-ap, libc::SIGKILL) };
            adopted.wait().await.unwrap();
            until_rows(&db, &mut rec.synced, <[i32]>::is_empty).await;
        })
    })
    .unwrap()
}

#[test]
fn a_held_writer_never_holds_a_spawn_and_its_beat_says_so() {
    saman::entry(|b2| {
        saman::block_on_current(async {
            // a group of the test's parent stands for a child
            // SAFETY: getppid(2) has no memory effects.
            let group = unsafe { libc::getppid() };
            let changes = draugr::groups::subscribe();
            let beat = saman::beat::Beat::new(
                "proc-record-test",
                &["write"],
                LIMIT,
                saman::beat::Health::Shown,
            );
            let (tx, mut synced) = watch::channel(0);
            let (entered, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
            let hold = Arc::new(AtomicBool::new(true));
            let seen: Arc<std::sync::Mutex<Vec<Delta>>> = Arc::default();
            let write = {
                let (entered, release, hold, seen) =
                    (entered.clone(), release.clone(), hold.clone(), seen.clone());
                move |d: Delta| {
                    let (entered, release, hold, seen) =
                        (entered.clone(), release.clone(), hold.clone(), seen.clone());
                    async move {
                        saman::lock(&seen).push(d);
                        if hold.swap(false, Ordering::SeqCst) {
                            entered.notify_one();
                            release.notified().await;
                        }
                        Ok(())
                    }
                }
            };
            let (_stop, stop_rx) = oneshot::channel();
            let writer = run(changes, beat.clone(), tx, stop_rx, write);
            let body = async {
                draugr::groups::register(b2, group, Owner::Hub);
                timeout(LIMIT, entered.notified())
                    .await
                    .expect("the writer never took the first change");
                let (b, state) = (beat.now(), beat.now().state);
                assert_eq!(
                    (state, b.label),
                    (State::Busy, "write"),
                    "a held write is a beat the control thread reads"
                );
                // the spawn path: many registers and forgets while the writer is held; none may wait for it
                let (done_tx, done_rx) = std::sync::mpsc::channel();
                let t = saman::spawn_thread("proc-record-test-spawns", move |b| {
                    for _ in 0..5000 {
                        draugr::groups::register(b, group, Owner::Hub);
                        draugr::groups::forget(group);
                    }
                    done_tx.send(()).unwrap();
                })
                .unwrap();
                saman::recv_timeout(b2, &done_rx, Duration::from_secs(5))
                    .expect("a spawn waited for the held writer");
                saman::join(b2, t).unwrap();
                release.notify_one();
                // the writer catches up: the last delta takes the group's row away again
                timeout(LIMIT, async {
                    loop {
                        let last = saman::lock(&seen).last().cloned();
                        if last.is_some_and(|d| d.add.is_empty() && !d.remove.is_empty()) {
                            return;
                        }
                        synced.changed().await.expect("the writer ended");
                    }
                })
                .await
                .expect("the writer did not catch up");
                assert_eq!(beat.now().state, State::Idle);
            };
            tokio::select! {
                () = writer => panic!("the writer ended"),
                () = body => {}
            }
        })
    })
    .unwrap();
}

/// The drill's hub: only when the parent test says so (`DRILL_DIR`). It records one child, tells its pid and waits to be
/// killed.
#[test]
fn drill_hub() {
    let Some(dir) = stig::var_os("DRILL_DIR") else {
        return;
    };
    let dir = Path::new(&dir);
    saman::entry(|b| {
        saman::block_on_current(async {
            let (_store, db) = runtime_db::open(b, dir).unwrap();
            reap_recorded(&db).await.unwrap();
            let mut rec = start(db.clone());
            let child = spawn(sleeper()).await.unwrap();
            let pid = child.id();
            until_rows(&db, &mut rec.synced, |r| r == [pid]).await;
            hlaup::write(b, &dir.join("child.pid"), pid.to_string()).unwrap();
            // killed by the parent test; a parent that died closes this stdin, which ends the drill too
            let mut stdin = tokio::io::stdin();
            let mut one = [0u8; 1];
            drop(tokio::io::AsyncReadExt::read(&mut stdin, &mut one).await);
        })
    })
    .unwrap()
}

/// The pid file the drill's hub writes once its child has a row. The wait ends on that file or on the hub's own end (a
/// hub that failed says so at once, with its stderr), and never lasts past [`LIMIT`].
async fn child_pid_file(hub: &mut Child, p: &Path) -> String {
    let stderr = hub.stderr();
    let file = skuld::wait_until_async("the drill's pid file", LIMIT.as_secs(), || async {
        eitri::fs::read_to_string_async(p).await.ok()
    });
    let ended = async {
        let status = hub.wait().await;
        // the file may be written and the hub ended between two looks of the wait above: one look at the end
        if let Ok(pid) = eitri::fs::read_to_string_async(p).await {
            return pid;
        }
        panic!(
            "the drill's hub ended before it wrote its child's pid: {status:?}\n{}",
            stderr.get()
        );
    };
    timeout(LIMIT, async {
        tokio::select! {
            s = file => s,
            s = ended => s,
        }
    })
    .await
    .expect("the drill's hub did not write its child's pid in time")
}

#[test]
fn a_hub_killed_with_sigkill_leaves_a_group_that_the_next_start_reaps_once() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let dir = tempfile::tempdir().unwrap();
            let exe = std::env::current_exe().unwrap();
            let mut hub: Child = spawn(Spec {
                program: exe,
                args: vec![
                    "proc_record::drill_hub".into(),
                    "--exact".into(),
                    "--nocapture".into(),
                ],
                env: env::build(&["PATH"], &[], &[("DRILL_DIR", OsStr::new(dir.path()))]),
                cwd: None,
                // a pipe: the drill's hub waits on it, and a parent that died closes it
                stdin_null: false,
                pass_fds: vec![],
                new_session: false,
            })
            .await
            .unwrap();
            // the drill's stdin is held until the kill: `Child::wait` closes the stdin it still holds, and the drill ends at
            // once on a closed stdin (the wait below starts before the drill wrote its pid file)
            let _drill_stdin = hub.take_stdin();
            let hub_group = Group(hub.id());
            let pid: i32 = child_pid_file(&mut hub, &dir.path().join("child.pid"))
                .await
                .parse()
                .unwrap();
            let _child = Group(pid);
            assert!(group_exists(pid), "the hub's child runs");
            // the hub dies hard: nothing of its end runs
            // SAFETY: SIGKILL to the drill's hub, a process this test started.
            unsafe { libc::kill(hub.id(), libc::SIGKILL) };
            hub.wait().await.unwrap();
            drop(hub_group);
            assert!(group_exists(pid), "the child outlives its hub");

            // the next start
            let (_store, db) = runtime_db::open(b, dir.path()).unwrap();
            assert_eq!(rows(&db).await, vec![pid], "the dead hub's row is there");
            let killed = timeout(LIMIT, reap_recorded(&db)).await.unwrap().unwrap();
            assert_eq!(killed, 1, "one group reaped, logged once");
            assert!(!group_exists(pid), "the group is gone");
            assert!(rows(&db).await.is_empty(), "the rows are cleared");
        })
    })
    .unwrap()
}

/// The pids in the `proc` table of the `runtime.db` in DIR, read on a read-only connection of its own.
#[cfg(feature = "test-hooks")]
fn proc_pids(b: &saman::Blocking, dir: &Path) -> Vec<i32> {
    let file = urdr::open_store(
        b,
        &urdr::StoreSpec {
            path: dir.join("runtime.db"),
            mode: urdr::Mode::ReadOnly {
                readers: urdr::READERS,
            },
            schema: Some(&runtime_db::SCHEMA),
        },
    )
    .unwrap();
    let mut st = file.prepare("select pid from proc order by pid").unwrap();
    st.query_map([], |r| r.get::<_, i32>(0))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
}

/// The parent of process PID, from `/proc` (none when it is gone).
#[cfg(feature = "test-hooks")]
fn parent_of(b: &saman::Blocking, pid: i32) -> Option<i32> {
    let stat = eitri::fs::read_to_string(b, format!("/proc/{pid}/stat")).ok()?;
    // after the last `)`: the state, then the parent
    stat.rsplit_once(')')?
        .1
        .split_whitespace()
        .nth(1)?
        .parse()
        .ok()
}

/// The wiring: a hub that never calls `proc_record::start` writes no row, and this fails. The hub spawns one child of its
/// own (`--test-owned-child`); the rows counted are the ones of the hub's own children, so what else a hub runs does not
/// make the count.
#[cfg(feature = "test-hooks")]
#[test]
fn a_running_hub_has_a_row_for_a_child_it_owns_and_none_after_its_end() {
    saman::entry(|b| {
        use crate::support::{FAILED_AFTER, Hub, Root};
        let root = Root::new(b);
        let mut hub = Hub::start_with(b, &root, 1, &["--test-owned-child"]);
        let socket = root.socket(b);
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| hub.wait_ready(b, &socket)))
            .is_err()
        {
            let mut said = hub.stderr_text(b);
            for f in eitri::fs::read_dir(b, root.log_dir()).unwrap().flatten() {
                said.push_str(&eitri::fs::read_to_string(b, f.path()).unwrap_or_default());
            }
            let stalls = eitri::fs::read_to_string(b, root.stall_file()).unwrap_or_default();
            panic!("the hub did not answer: {said}\nstalls: {stalls}");
        }
        let dir = root.dir.path().join("s/drgnx/hub");
        let hub_pid = i32::try_from(hub.pid()).unwrap();
        let owned = skuld::wait_until(
            "a row for a child the hub owns",
            FAILED_AFTER.as_secs(),
            || {
                let mine: Vec<i32> = proc_pids(b, &dir)
                    .into_iter()
                    .filter(|p| parent_of(b, *p) == Some(hub_pid))
                    .collect();
                (!mine.is_empty()).then_some(mine)
            },
        );
        assert!(!owned.is_empty());
        hub.term();
        assert!(hub.wait_exit(b).success(), "{}", hub.stderr_text(b));
        assert_eq!(
            proc_pids(b, &dir),
            Vec::<i32>::new(),
            "a clean end leaves no row"
        );
        hub.end(b);
    })
    .unwrap();
}

#[test]
fn a_row_of_a_reused_pid_is_never_killed() {
    saman::entry(|b| saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let (_store, db) = runtime_db::open(b, dir.path()).unwrap();
        let child = spawn(sleeper()).await.unwrap();
        let pid = child.id();
        let _g = Group(pid);
        // the row says another start time: the pid now names another process than the one recorded
        let (st, boot) = (
            i64::try_from(start_time(b, pid).unwrap() + 1).unwrap(),
            boot_id(b).unwrap(),
        );
        db.write(move |c| {
            Ok(c.execute(
                "insert into proc (purpose, pid, start_time, pgid, boot_id, at) values ('child', ?1, ?2, ?1, ?3, 1.5)",
                rusqlite::params![pid, st, boot],
            )?)
        })
        .await
        .unwrap();
        let killed = timeout(LIMIT, reap_recorded(&db)).await.unwrap().unwrap();
        assert_eq!(killed, 0);
        assert!(group_exists(pid), "a reused pid is left alone");
        assert!(rows(&db).await.is_empty());
    })).unwrap()
}
