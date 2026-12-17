//! Starts at the same time never share descriptors. A child that keeps its inherited descriptors (`Opts::inherit_fds`,
//! for a harness that tests a sandbox) must see none that belong to another start running on another thread: the
//! parent holds the copies it makes for a start with close-on-exec, so no other child can inherit one, and a start
//! that waits for the end of a pipe (`read_errno` of a launcher design) is never held up by the other. Each start
//! also ends within a bound.

use draugr::{Opts, PassFd, Redirect, Spec, env, spawn_with};
use std::os::fd::{FromRawFd, OwnedFd};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::watch;

/// Waits for a line on stdin, then prints each descriptor from 3 up that it holds.
fn probe() -> Spec {
    Spec {
        program: "/bin/sh".into(),
        args: vec![
            "-c".into(),
            "read x; i=3; while [ $i -lt 256 ]; do [ -e /dev/fd/$i ] && printf '%s ' $i; i=$((i+1)); done".into(),
        ],
        env: env::build(&["PATH"], &[], &[]),
        cwd: None,
        stdin_null: false,
        pass_fds: vec![],
        new_session: false,
    }
}

fn quick() -> Spec {
    Spec {
        program: "/bin/true".into(),
        args: vec![],
        env: env::build(&["PATH"], &[], &[]),
        cwd: None,
        stdin_null: true,
        pass_fds: vec![],
        new_session: false,
    }
}

fn pipe() -> (OwnedFd, OwnedFd) {
    let mut fds = [0; 2];
    // SAFETY: pipe2 fills two descriptors.
    assert_eq!(unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) }, 0);
    // SAFETY: pipe2 just made these two descriptors; nothing else owns them.
    unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) }
}

/// One probe child, started with `inherit_fds`, told to print when the caller sends the line.
async fn print_what_it_holds(mut go: watch::Receiver<bool>) -> String {
    let opts = Opts {
        inherit_fds: true,
        ..Opts::default()
    };
    let mut child = stund::real::timeout(Duration::from_secs(20), spawn_with(probe(), &opts))
        .await
        .expect("a start ended within 20 s")
        .unwrap();
    let mut stdin = child.take_stdin().unwrap();
    let mut stdout = child.take_stdout().unwrap();
    go.wait_for(|go| *go).await.unwrap();
    stdin.write_all(b"\n").await.unwrap();
    drop(stdin);
    let mut out = String::new();
    stdout.read_to_string(&mut out).await.unwrap();
    assert!(child.wait().await.unwrap().unwrap().success());
    out
}

#[test]
fn a_child_never_sees_the_descriptors_of_another_start() {
    let rt = saman::Executor::tuned(4, |_| {}).unwrap();
    rt.block_on(async {
        // what a probe holds with no other start running: the test process's own inheritable descriptors
        let baseline = print_what_it_holds(watch::channel(true).1).await;

        let (release, go) = watch::channel(false);
        // many probes first, each alive and waiting
        let probes: Vec<_> = (0..6)
            .map(|_| {
                let go = go.clone();
                saman::spawn("probe", async move { print_what_it_holds(go).await })
            })
            .collect();
        // while other starts pass descriptors and end, on other threads
        let others = saman::spawn("others", async {
            for round in 0..40 {
                let (read, write) = pipe();
                let mut spec = quick();
                spec.pass_fds.push(PassFd {
                    fd: Arc::new(write),
                    target: 9,
                });
                let opts = Opts {
                    stdout: Redirect::Null,
                    stderr: Redirect::Null,
                    ..Opts::default()
                };
                let mut child =
                    stund::real::timeout(Duration::from_secs(20), spawn_with(spec, &opts))
                        .await
                        .unwrap_or_else(|_| {
                            panic!("round {round}: the start did not end within 20 s")
                        })
                        .unwrap();
                assert!(child.wait().await.unwrap().unwrap().success());
                // the write end is the child's only: the pipe ends when the child does
                let mut text = String::new();
                tokio::fs::File::from_std(std::fs::File::from(read))
                    .read_to_string(&mut text)
                    .await
                    .unwrap();
                assert_eq!(text, "", "round {round}");
            }
        });
        others.await.unwrap();
        // the probes are told to print only now: any descriptor of another start would still be theirs
        release.send(true).unwrap();
        for p in probes {
            let held = p.await.unwrap();
            assert_eq!(
                held, baseline,
                "a child holds descriptors of another start (alone it holds {baseline:?})"
            );
        }
    });
}
