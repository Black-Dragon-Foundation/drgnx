//! The orphan reaper against real children of this test, each in its own process group. Only those groups are ever
//! signalled for real; the guard tests use a spy that sends nothing but `0` probes.

use draugr::reap::GRACE;
use draugr::{
    Child, RealSignaller, ReapOutcome, Record, Signaller, Skip, Spec, boot_id, env, kill_group,
    reap, spawn, start_time,
};
use std::sync::Mutex;
use std::time::Duration;
use stund::real::timeout;
use tokio::io::{AsyncBufReadExt, BufReader};

/// No reap in these tests may take longer (SIGKILL after 2 s, a 5 s wait after that).
const LIMIT: Duration = Duration::from_secs(20);

/// Records every call. Probes (signal 0, which sends nothing) go to the real `kill`; other signals only when `real`.
struct Spy {
    real: bool,
    calls: Mutex<Vec<(i32, i32)>>,
}

impl Spy {
    fn probes_only() -> Self {
        Spy {
            real: false,
            calls: Mutex::new(vec![]),
        }
    }
    fn real() -> Self {
        Spy {
            real: true,
            calls: Mutex::new(vec![]),
        }
    }
    fn calls(&self) -> Vec<(i32, i32)> {
        saman::lock(&self.calls).clone()
    }
    /// The calls that were not probes.
    fn sent(&self) -> Vec<(i32, i32)> {
        self.calls().into_iter().filter(|&(_, s)| s != 0).collect()
    }
}

impl Signaller for Spy {
    fn kill(&self, target: i32, sig: i32) -> std::io::Result<()> {
        saman::lock(&self.calls).push((target, sig));
        if sig == 0 || self.real {
            RealSignaller.kill(target, sig)
        } else {
            Ok(())
        }
    }
}

/// `sh -c SCRIPT`, a child of this test leading its own group. Dropping it SIGKILLs that group while it exists
/// (POSIX does not reuse a group id while the group exists, so a live group with this id is still ours).
struct Group {
    child: Child,
    pgid: i32,
}

impl Group {
    async fn start(script: &str) -> Group {
        let child = spawn(Spec {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), script.into()],
            env: env::build(&["PATH"], &[], &[]),
            cwd: None,
            stdin_null: false,
            pass_fds: vec![],
            new_session: false,
        })
        .await
        .unwrap();
        let pgid = child.id();
        assert!(pgid > 1);
        Group { child, pgid }
    }

    /// Wait for the script's `echo ready`.
    async fn ready(&mut self) {
        let mut lines = BufReader::new(self.child.take_stdout().unwrap()).lines();
        assert_eq!(lines.next_line().await.unwrap().as_deref(), Some("ready"));
    }

    /// The row the hub would have written for this child (its `/proc` reads on a blocking thread).
    async fn record(&self) -> Record {
        let pgid = self.pgid;
        saman::blocking::FS
            .run("reap-test-record", move |b| Record {
                pid: Some(pgid),
                start_time: Some(start_time(b, pgid).unwrap()),
                pgid: Some(pgid),
                boot_id: Some(boot_id(b).unwrap()),
            })
            .await
            .unwrap()
    }

    fn exists(&self) -> bool {
        unsafe { libc::kill(-self.pgid, 0) == 0 }
    }

    fn leader_alive(&self) -> bool {
        unsafe { libc::kill(self.pgid, 0) == 0 }
    }

    /// Whether nothing of the group can run any more: no member but zombies (an unreaped zombie still answers
    /// `kill(-pgid, 0)`, and who reaps a killed member, the leader or init, is not ours to time: `reap`'s contract
    /// is that no member can run, `GL-T12-5`).
    async fn all_dead(&self) -> bool {
        let pgid = self.pgid;
        saman::blocking::FS
            .run("reap-test-members", move |b| {
                let dir = eitri::fs::read_dir(b, "/proc").unwrap();
                for entry in dir.flatten() {
                    if !entry
                        .file_name()
                        .to_string_lossy()
                        .bytes()
                        .all(|c| c.is_ascii_digit())
                    {
                        continue;
                    }
                    // gone since the listing: not a member
                    let Ok(stat) = eitri::read_string(b, &entry.path().join("stat"), 1 << 16)
                    else {
                        continue;
                    };
                    // "PID (comm) STATE PPID PGRP ...": comm may hold spaces and parentheses
                    let rest = stat.rsplit_once(')').unwrap().1;
                    let mut f = rest.split_whitespace();
                    let (state, _ppid, group) = (f.next(), f.next(), f.next());
                    if group.and_then(|g| g.parse::<i32>().ok()) == Some(pgid)
                        && !matches!(state, Some("Z" | "X"))
                    {
                        return false;
                    }
                }
                true
            })
            .await
            .unwrap()
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        if self.exists() {
            unsafe { libc::kill(-self.pgid, libc::SIGKILL) };
        }
    }
}

/// A `sleep 60` in this test's own process group (not its own), killed by pid when dropped.
struct Sentinel(std::process::Child);

impl Drop for Sentinel {
    fn drop(&mut self) {
        if let Err(e) = self.0.kill() {
            tracing::debug!(error = %e, "the sentinel was already gone");
        }
        if let Err(e) = self.0.wait() {
            tracing::debug!(error = %e, "the sentinel was not waited for");
        }
    }
}

#[test]
fn recorded_live_group_is_killed() {
    saman::block_on_current(async {
        let mut g = Group::start("sleep 60 & sleep 60 & echo ready; wait").await;
        g.ready().await;
        let recs = [g.record().await];
        let spy = Spy::real();
        let (out, status) = tokio::join!(timeout(LIMIT, reap(&recs, &spy)), g.child.wait());
        assert_eq!(out.unwrap(), vec![ReapOutcome::Killed]);
        assert!(!status.unwrap().unwrap().success());
        assert!(g.all_dead().await, "both sleeps are gone");
        assert_eq!(spy.sent(), vec![(-g.pgid, libc::SIGTERM)]);
    })
}

#[test]
fn a_reused_pid_is_left_alone() {
    saman::block_on_current(async {
        let g = Group::start("exec sleep 60").await;
        let mut rec = g.record().await;
        rec.start_time = rec.start_time.map(|t| t - 1);
        let spy = Spy::probes_only();
        assert_eq!(
            timeout(LIMIT, reap(&[rec], &spy)).await.unwrap(),
            vec![ReapOutcome::Reused]
        );
        assert_eq!(spy.sent(), vec![]);
        assert!(g.leader_alive());
    })
}

#[test]
fn a_term_ignoring_group_gets_kill_after_2s() {
    saman::block_on_current(async {
        let mut g = Group::start("trap '' TERM; sleep 60 & echo ready; wait").await;
        g.ready().await;
        let recs = [g.record().await];
        let spy = Spy::real();
        let (out, _) = tokio::join!(timeout(LIMIT, reap(&recs, &spy)), g.child.wait());
        assert_eq!(out.unwrap(), vec![ReapOutcome::Killed]);
        assert!(g.all_dead().await);
        assert_eq!(
            spy.sent(),
            vec![(-g.pgid, libc::SIGTERM), (-g.pgid, libc::SIGKILL)]
        );
    })
}

/// `Killed` means that nothing in the group can run, not that init has reaped its zombies: here the test holds the
/// killed leader unreaped (nobody waits for it until the check is done), so the group answers `kill(-pgid, 0)` for
/// sure, and `all_dead` must still say it is dead.
#[test]
fn killed_means_no_member_can_run_with_the_zombies_still_there() {
    saman::block_on_current(async {
        let mut g = Group::start("trap '' TERM; sleep 60 & echo ready; wait").await;
        g.ready().await;
        let recs = [g.record().await];
        let spy = Spy::real();
        assert_eq!(
            timeout(LIMIT, reap(&recs, &spy)).await.unwrap(),
            vec![ReapOutcome::Killed]
        );
        assert!(g.exists(), "the unreaped leader still answers the probe");
        assert!(g.all_dead().await, "but nothing of it can run");
        assert!(g.child.wait().await.unwrap().is_some());
    })
}

/// The kill comes after the grace, not before: on a virtual clock the test moves time one probe at a time and checks, at
/// each, that no SIGKILL has gone out before the grace is spent; the reaper's probes are the only thing it waits for.
#[test]
fn a_term_ignoring_group_is_killed_only_after_the_grace() {
    saman::block_on_current(async {
        let mut g = Group::start("trap '' TERM; sleep 60 & echo ready; wait").await;
        g.ready().await;
        let pgid = g.pgid;
        let recs = vec![g.record().await];
        let spy = std::sync::Arc::new(Spy::real());
        let clock = stund::Manual::default();
        let reaping = saman::spawn(
            "reaping",
            clock.scope({
                let spy = spy.clone();
                async move { reap(&recs, &*spy).await }
            }),
        );
        let step = Duration::from_millis(20);
        let mut advanced = Duration::ZERO;
        let (_, out) = tokio::join!(g.child.wait(), async {
            while !reaping.is_finished() {
                skuld::wait_until_async(
                    "the reaper waits for its next probe, or ends",
                    20,
                    || async { (clock.sleepers() == 1 || reaping.is_finished()).then_some(()) },
                )
                .await;
                if reaping.is_finished() {
                    break;
                }
                if advanced < GRACE {
                    assert!(
                        !spy.sent().contains(&(-pgid, libc::SIGKILL)),
                        "SIGKILL after {advanced:?} of a {GRACE:?} grace"
                    );
                }
                clock.advance(step);
                advanced += step;
            }
            reaping.await.unwrap()
        });
        assert_eq!(out, vec![ReapOutcome::Killed]);
        assert!(advanced >= GRACE, "{advanced:?}");
        assert_eq!(
            spy.sent(),
            vec![(-pgid, libc::SIGTERM), (-pgid, libc::SIGKILL)]
        );
    })
}

#[test]
fn a_row_without_a_pid_kills_nothing() {
    saman::block_on_current(async {
        let g = Group::start("exec sleep 60").await;
        let full = g.record().await;
        let mut sentinel = Sentinel(
            std::process::Command::new("sleep")
                .arg("60")
                .spawn()
                .unwrap(),
        );
        let rows = [
            Record {
                pid: None,
                ..full.clone()
            },
            Record {
                pgid: None,
                ..full.clone()
            },
            Record {
                pgid: Some(0),
                ..full.clone()
            },
            Record {
                start_time: None,
                ..full.clone()
            },
            Record {
                boot_id: None,
                ..full.clone()
            },
            Record::default(),
        ];
        let spy = Spy::probes_only();
        let out = timeout(LIMIT, reap(&rows, &spy)).await.unwrap();
        use ReapOutcome::Skipped;
        assert_eq!(
            out,
            vec![
                Skipped(Skip::NoPid),
                Skipped(Skip::NoPid),
                Skipped(Skip::Refused),
                Skipped(Skip::NoPid),
                Skipped(Skip::NoPid),
                Skipped(Skip::NoPid)
            ]
        );
        assert_eq!(spy.calls(), vec![]);
        assert!(
            sentinel.0.try_wait().unwrap().is_none(),
            "the sentinel in our own group is alive"
        );
        assert!(g.leader_alive());
    })
}

#[test]
fn pgid_one_and_own_group_are_refused() {
    saman::block_on_current(async {
        let g = Group::start("exec sleep 60").await;
        let full = g.record().await;
        let me = std::process::id() as i32;
        let rows = [
            Record {
                pgid: Some(1),
                ..full.clone()
            },
            Record {
                pgid: Some(unsafe { libc::getpgrp() }),
                ..full.clone()
            },
            Record {
                pgid: Some(unsafe { libc::getsid(0) }),
                ..full.clone()
            },
            Record {
                pid: Some(me),
                start_time: Some(
                    saman::blocking::FS
                        .run("reap-test-own-start", move |b| start_time(b, me))
                        .await
                        .unwrap()
                        .unwrap(),
                ),
                ..full.clone()
            },
        ];
        let spy = Spy::probes_only();
        let out = timeout(LIMIT, reap(&rows, &spy)).await.unwrap();
        assert_eq!(out, vec![ReapOutcome::Skipped(Skip::Refused); 4]);
        assert_eq!(spy.calls(), vec![]);
        assert!(g.leader_alive());
    })
}

/// GL-T12-5: a group whose only member left is its leader, unreaped (a zombie), is gone: `kill(-pgid, 0)` still
/// succeeds for it, and waiting for the group to vanish would wait out the grace and the kill period for nothing.
#[cfg(target_os = "linux")]
#[test]
fn a_group_with_only_an_unreaped_zombie_leader_is_gone() {
    saman::block_on_current(async {
        let mut g = Group::start("exit 0").await;
        let stat = std::path::PathBuf::from(format!("/proc/{}/stat", g.pgid));
        let stat = &stat;
        skuld::wait_until_async("the leader is a zombie", 10, move || async move {
            eitri::read_string_async(stat, 1 << 16)
                .await
                .ok()
                .filter(|s| {
                    s.rsplit(')')
                        .next()
                        .is_some_and(|r| r.trim_start().starts_with('Z'))
                })
        })
        .await;
        assert!(g.exists(), "the zombie still answers kill(-pgid, 0)");
        let out = timeout(
            LIMIT,
            kill_group(g.pgid, Duration::from_millis(100), &Spy::real()),
        )
        .await
        .unwrap();
        assert_eq!(out, ReapOutcome::Killed);
        assert!(g.child.wait().await.unwrap().is_some());
    })
}

#[test]
fn a_dead_leaders_live_group_is_killed() {
    saman::block_on_current(async {
        let mut g = Group::start("sleep 60 & read x; exit").await;
        let rec = g.record().await;
        drop(g.child.take_stdin());
        assert!(
            g.child.wait().await.unwrap().is_some(),
            "the leader is reaped"
        );
        assert!(!g.leader_alive());
        assert!(g.exists(), "its sleep still holds the group");
        let spy = Spy::real();
        assert_eq!(
            timeout(LIMIT, reap(&[rec], &spy)).await.unwrap(),
            vec![ReapOutcome::Killed]
        );
        assert!(g.all_dead().await);
    })
}

#[test]
fn another_boots_row_is_left_alone() {
    saman::block_on_current(async {
        let g = Group::start("exec sleep 60").await;
        let rec = Record {
            boot_id: Some("other".into()),
            ..g.record().await
        };
        let spy = Spy::probes_only();
        assert_eq!(
            timeout(LIMIT, reap(&[rec], &spy)).await.unwrap(),
            vec![ReapOutcome::Skipped(Skip::OtherBoot)]
        );
        assert_eq!(spy.calls(), vec![]);
        assert!(g.exists() && g.leader_alive());
    })
}

#[test]
fn kill_group_refuses_like_reap_and_kills_our_group() {
    saman::block_on_current(async {
        let mut g = Group::start("exec sleep 60").await;
        let spy = Spy::probes_only();
        for pgid in [0, 1, -5, unsafe { libc::getpgrp() }, unsafe {
            libc::getsid(0)
        }] {
            assert_eq!(
                timeout(LIMIT, kill_group(pgid, GRACE, &spy)).await.unwrap(),
                ReapOutcome::Skipped(Skip::Refused),
                "pgid {pgid}"
            );
        }
        assert_eq!(spy.calls(), vec![]);
        let spy = Spy::real();
        let (out, _) = tokio::join!(
            timeout(LIMIT, kill_group(g.pgid, GRACE, &spy)),
            g.child.wait()
        );
        assert_eq!(out.unwrap(), ReapOutcome::Killed);
        assert!(g.all_dead().await);
    })
}

#[test]
fn alive_says_whether_one_process_exists() {
    let me = std::process::id() as i32;
    assert!(draugr::alive(me));
    // pid 1 exists; for a user it is someone else's (EPERM counts as alive)
    assert!(draugr::alive(1));
    // a group (negative), every process (-1) or our own group (0) is never one process
    for not_a_pid in [0, -1, -me, i32::MIN] {
        assert!(!draugr::alive(not_a_pid), "{not_a_pid}");
    }
    assert!(!draugr::alive(i32::MAX), "above any pid_max");
}
