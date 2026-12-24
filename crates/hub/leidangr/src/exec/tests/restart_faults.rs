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
                    // the launch never gets to the job store: it is held until its hub ends
                    launched_hold: Some(Arc::new(move |id: &str| {
                        saman::delivered(tx.send(id.to_string()), "test: a launch is held");
                        Box::pin(std::future::pending())
                    })),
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
            unit::go(&mut c).await.unwrap();
            end(c).await;
            assert_eq!(unit::read_exit(b, &told), Some(3));
            assert_eq!(
                eitri::fs::read_to_string(b, told.join("log")).unwrap(),
                "empty\n"
            );
        })
    })
    .unwrap();
}
