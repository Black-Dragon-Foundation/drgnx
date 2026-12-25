//! A job here runs once, whatever moment its hub ends at: its wrapper waits for one line ([`unit::go`]), which the hub
//! sends when the job's process is in the job store. No line (the hub ended, the start failed): no command.

use super::*;

/// How long a wait of these rows may take before it is called failed; each waits for an event.
const HANG: Duration = Duration::from_secs(20);

/// The hub ends between a launch and its record: the command has not run, and the restarted hub, which finds no process
/// in the store and no unit (no systemd here, as on every Mac), queues the job again. The command counts its runs itself.
#[test]
fn a_hub_that_ends_before_the_record_leaves_a_job_that_runs_once() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let counted = d.path().join("counted");
        let runs = |b: &saman::Blocking| {
            eitri::fs::read_to_string(b, &counted)
                .unwrap_or_default()
                .lines()
                .count()
        };
        let first = tokio::runtime::Runtime::new().unwrap();
        let (last, started, id, left) = first.block_on(async {
            let (tx, mut held) = tokio::sync::mpsc::unbounded_channel::<String>();
            let r = open_with(
                b,
                d.path(),
                Hooks {
                    doubles: Doubles {
                        // the launch never gets to the job store: it is held until its hub ends
                        launched_hold: Some(Arc::new(move |id: &str| {
                            saman::delivered(tx.send(id.to_string()), "test: a launch is held");
                            Box::pin(std::future::pending())
                        })),
                        ..Doubles::default()
                    },
                    ..hooks()
                },
            );
            let r = Arc::new(r);
            // the start is a task of this hub: it goes with the hub's runtime, after the queue, so nothing tells the store
            // of the launch's end (as when a hub is killed)
            let (hub, job) = (
                r.clone(),
                spec(
                    Starter::User,
                    d.path(),
                    "echo ran >> counted",
                    Duration::from_secs(60),
                ),
            );
            let started = crate::clock::spawn("test:start", async move {
                annall::done(hub.start(job).await, "test: the start's answer");
            });
            let id = stund::real::timeout(HANG, held.recv())
                .await
                .unwrap_or_else(|_| panic!("the launch was not held within {HANG:?}"))
                .unwrap();
            let mut left = draugr::groups::live_of(b, draugr::groups::Owner::JobStore);
            assert_eq!(left.len(), 1, "the held job's process: {left:?}");
            (r, started, id, left.remove(0))
        });
        // the hub goes away with its launch: its queue ends, its tasks end, and with them its end of the job's pipe
        last.shutdown_queue(b);
        drop((last, started));
        first.shutdown_background();
        let second = tokio::runtime::Runtime::new().unwrap();
        second.block_on(async {
            stund::real::timeout(HANG, wait_gone(left.pid.unwrap(), left.start_time.unwrap()))
                .await
                .unwrap_or_else(|_| panic!("the job's process still waits after {HANG:?}"));
            assert_eq!(runs(b), 0, "the command ran before its record was kept");
            let r = open(b, d.path());
            r.restored().await;
            assert_eq!(ended(&r, &id).await.status, ExecStatus::Done);
            assert_eq!(runs(b), 1);
        });
    })
    .unwrap();
}

/// A fifo at PATH: a script that opens it waits for the other end, so no order of these rows hangs on a clock.
fn fifo(b: &saman::Blocking, path: &Path) {
    let made = crate::proc::Command::new("mkfifo")
        .arg(path)
        .spawn(
            b,
            crate::proc::Io::Inherit,
            crate::proc::Io::Inherit,
            crate::proc::Io::Inherit,
        )
        .unwrap()
        .wait()
        .unwrap();
    assert!(made.success(), "mkfifo: {made:?}");
}

/// A job ends by itself while no hub runs: the next hub takes its result from the exit that its wrapper left, a red one
/// here (its code is its own, never a guess). A child of its group that lives on changes nothing, as under a hub that
/// never went away: the job's own process decides, also while nobody has read its end (here it stays a zombie).
#[test]
fn a_job_that_ends_while_no_hub_runs_keeps_its_result() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        fifo(b, &d.path().join("go"));
        let first = tokio::runtime::Runtime::new().unwrap();
        let (last, id, left) = first.block_on(async {
            let r = open(b, d.path());
            let id = r
                .start(spec(
                    Starter::User,
                    d.path(),
                    "sleep 60 >/dev/null 2>&1 & read x < go; echo said; exit 3",
                    Duration::from_secs(60),
                ))
                .await
                .unwrap();
            let mut left = draugr::groups::live_of(b, draugr::groups::Owner::JobStore);
            assert_eq!(left.len(), 1, "the job's process: {left:?}");
            (r, id, left.remove(0))
        });
        last.shutdown_queue(b);
        drop(last);
        first.shutdown_background();
        // no hub runs: the job goes on now, and ends
        let went = crate::proc::Command::new("sh")
            .args(["-c", "echo > \"$1\"", "sh"])
            .arg(d.path().join("go"))
            .spawn(
                b,
                crate::proc::Io::Inherit,
                crate::proc::Io::Inherit,
                crate::proc::Io::Inherit,
            )
            .unwrap()
            .wait()
            .unwrap();
        assert!(went.success());
        let second = tokio::runtime::Runtime::new().unwrap();
        second.block_on(async {
            stund::real::timeout(HANG, wait_gone(left.pid.unwrap(), left.start_time.unwrap()))
                .await
                .unwrap_or_else(|_| panic!("the job did not end within {HANG:?}"));
            let back = now();
            let r = open(b, d.path());
            r.restored().await;
            let row = ended(&r, &id).await;
            // the hub's absence is no part of the time that it ran
            assert!(row.ended.is_some_and(|at| at <= back), "{row:?}");
            assert_eq!(
                (row.status, row.summary.and_then(|s| s.exit)),
                (ExecStatus::Done, Some(3))
            );
            assert_eq!(r.log_slice(b, &id, 0, 10), ["said"]);
            let group = left.pid.unwrap();
            draugr::kill_group(group, Duration::from_secs(1), &draugr::RealSignaller).await;
        });
    })
    .unwrap();
}

/// What the next hub makes of a job whose process is gone, by the exit file in its folder: its own whole file is its
/// result; with no file, with a file that is cut off or with another process's file it is `infra`, never a pass.
#[test]
fn a_job_whose_process_is_gone_passes_only_by_its_own_exit() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            // this process with another start time: a pid that was used again, so the job's own process is gone
            let pid = std::process::id() as i32;
            let start = draugr::start_time(b, pid).unwrap() + 1;
            let own = unit::token(pid, start);
            let other = unit::token(pid, start + 1);
            let rows = [
                (
                    "xpass",
                    Some(format!("0 {own}\n")),
                    (ExecStatus::Done, Some(0)),
                ),
                (
                    "xred",
                    Some(format!("3 {own}\n")),
                    (ExecStatus::Done, Some(3)),
                ),
                ("xnone", None, (ExecStatus::Infra, None)),
                ("xempty", Some(String::new()), (ExecStatus::Infra, None)),
                ("xcut", Some("0".into()), (ExecStatus::Infra, None)),
                (
                    "xother",
                    Some(format!("0 {other}\n")),
                    (ExecStatus::Infra, None),
                ),
            ];
            for (id, exit, _) in &rows {
                left_running(b, d.path(), id, None, false, pid, start);
                if let Some(text) = exit {
                    let at = d.path().join("exec").join(id).join("exit");
                    eitri::fs::write(b, at, text).unwrap();
                }
            }
            let r = open(b, d.path());
            r.restored().await;
            for (id, _, want) in rows {
                let row = ended(&r, id).await;
                assert_eq!((row.status, row.summary.and_then(|s| s.exit)), want, "{id}");
            }
        });
    })
    .unwrap();
}

/// The machine started again while the job ran: its own whole exit file gives `infra`, never a pass. A power cut can
/// keep that file and lose files that the job wrote before it; a pass whose files can be lost is a wrong pass, and a
/// second run costs less.
#[test]
fn a_whole_exit_from_before_a_reboot_is_no_pass() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let (pid, start) = (i32::MAX, 1);
            let q = left_starting(b, d.path(), "xreboot", &[]);
            q.launched_on_owner(
                "xreboot",
                crate::runners::job::Proc {
                    pid,
                    start_time: start,
                    pgid: pid,
                    boot_id: "another-boot".into(),
                    unit: None,
                    relay: None,
                    keyed: false,
                    entity: None,
                    at: now(),
                },
            )
            .unwrap();
            drop(q.end(b));
            let exit = d.path().join("exec").join("xreboot").join("exit");
            eitri::fs::write(b, exit, format!("0 {}\n", unit::token(pid, start))).unwrap();
            let r = open(b, d.path());
            r.restored().await;
            let row = ended(&r, "xreboot").await;
            assert_eq!(
                (row.status, row.summary.and_then(|s| s.exit)),
                (ExecStatus::Infra, None)
            );
        });
    })
    .unwrap();
}

/// The sweep of a hub's start lists the containers while a job of this hub starts its own: that one stays, and a
/// container of no live job goes. The stand-in's `ps` answers only when the job's container runs, and that container
/// ends only when the sweep has removed the other one.
#[test]
fn the_sweep_at_a_start_leaves_the_container_of_a_job_that_starts_meanwhile() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let d = tempfile::tempdir().unwrap();
            for f in ["runs", "swept"] {
                fifo(b, &d.path().join(f));
            }
            let fake = d.path().join("podman");
            // `ps -a --filter label=drgnx.owner=TAG …`: the job's container as its `run` line named it, and the sidecar of
            // a job that no store holds, which the sweep takes last
            let body = r#"case "$1" in
image) exit 0 ;;
run)
  for a in "$@"; do
    case "$a" in
      drgnx.job=*) j=${a#*=} ;;
      drgnx.attempt=*) n=${a#*=} ;;
    esac
  done
  echo "$n" > "$D/attempt"
  echo "$j $n" > "$D/runs"
  read x < "$D/swept" ;;
ps)
  read j n < "$D/runs"
  o=${4##*=}
  a=${n:+,\"drgnx.attempt\":\"$n\"}
  echo "[{\"Id\":\"c1\",\"Names\":[\"drgnx-job-$j\"],\"Labels\":{\"drgnx.owner\":\"$o\",\"drgnx.job\":\"$j\"$a}},"
  echo "{\"Id\":\"c2\",\"Names\":[\"drgnx-px-$o-dead\"],\"Labels\":{\"drgnx.owner\":\"$o\",\"drgnx.job\":\"dead\"}}]" ;;
rm)
  echo "$3" >> "$D/removed"
  case "$3" in c2|*-dead) echo > "$D/swept" ;; esac ;;
esac
"#;
            let head = format!("#!/bin/sh\n{INFO_ENFORCES}D='{}'\n", d.path().display());
            script(b, &fake, head + body);
            let r = open_with(
                b,
                d.path(),
                Hooks {
                    podman: Some(fake),
                    ..hooks()
                },
            );
            let id = r.start(container_spec(d.path())).await.unwrap();
            assert_eq!(ended(&r, &id).await.status, ExecStatus::Done);
            let removed = eitri::fs::read_to_string(b, d.path().join("removed")).unwrap();
            assert_eq!(removed, "c2\n");
            let named = eitri::fs::read_to_string(b, d.path().join("attempt")).unwrap();
            assert!(
                named.trim().parse::<u32>().is_ok(),
                "a container names its attempt: {named:?}"
            );
        })
    })
    .unwrap();
}

/// A wrapper that is never told to go ends without its command, its log and its exit file; one that is told runs the
/// command, whose input is empty as before (the hub's line and its pipe are the wrapper's alone).
#[test]
fn a_wrapper_starts_its_command_only_when_it_is_told() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let wrapped = |dir: &Path, script: &str| {
                eitri::fs::create_dir_all(b, dir).unwrap();
                unit::wrap(
                    draugr::Spec {
                        program: "sh".into(),
                        args: vec!["-c".into(), script.into()],
                        env: vec![("PATH".into(), stig::var_os("PATH").unwrap())],
                        cwd: Some(dir.to_path_buf()),
                        stdin_null: true,
                        pass_fds: vec![],
                        new_session: false,
                    },
                    dir,
                    None,
                    None,
                    &crate::shell_env::ShellEnv::default(),
                )
            };
            let end = async |mut c: draugr::Child| {
                stund::real::timeout(HANG, c.wait())
                    .await
                    .unwrap_or_else(|_| panic!("the wrapper did not end within {HANG:?}"))
                    .unwrap();
            };
            let d = tempfile::tempdir().unwrap();

            let untold = d.path().join("untold");
            let mut c = draugr::spawn_pinned(wrapped(&untold, "echo ran > ran"))
                .await
                .unwrap();
            drop(c.take_stdin());
            end(c).await;
            for f in ["ran", "log", "exit"] {
                assert!(
                    !eitri::fs::present(b, untold.join(f)),
                    "a wrapper that was never told to go left `{f}`"
                );
            }

            let told = d.path().join("told");
            let mut c = draugr::spawn_pinned(wrapped(&told, "read x || echo empty; exit 3"))
                .await
                .unwrap();
            unit::go(&mut c, &unit::token(42, 7)).await.unwrap();
            end(c).await;
            assert_eq!(unit::read_exit(b, &told), Some(3));
            // the exit names the process that the hub told, so a hub that was not there knows whose it is
            assert_eq!(unit::left_exit(b, &told, 42, 7), Some(3));
            assert_eq!(
                eitri::fs::read_to_string(b, told.join("log")).unwrap(),
                "empty\n"
            );
        })
    })
    .unwrap();
}
