//! The test-harness standard (docs/develop/standards/test-harness.md). The sentinel-HOME run (`cargo xtask
//! test-sandbox`) runs these with HOME pointed at an empty directory and fails if anything lands there.

use std::future::Future;
use std::pin::pin;
use std::task::{Context, Poll, Waker};
use std::time::Duration;

#[test]
fn sandbox_home_is_not_real_home() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        // a test writes where the paths say: inside the sandbox (were the sandbox's paths skipped, this would land in the
        // sentinel HOME of `cargo xtask test-sandbox`)
        eitri::fs::create_dir_all(b, stig::state()).unwrap();
        eitri::replace_file(b, &stig::state().join("probe"), b"x").unwrap();
        assert_eq!(
            eitri::fs::read(b, stig::state().join("probe")).unwrap(),
            b"x"
        );
        assert_eq!(stig::profile(), stig::Profile::Test);
        for d in [
            stig::config(),
            stig::state(),
            stig::cache(),
            stig::data(),
            stig::runtime(),
        ] {
            assert!(
                d.starts_with(sb.home()),
                "{d:?} is outside the sandbox {:?}",
                sb.home()
            );
        }
    })
    .unwrap();
}

/// A test never sees the outer repository: a `GIT_*` variable of the process that runs the tests (a job's `GIT_DIR`, a
/// hook's `GIT_INDEX_FILE`) reaches every child a test starts, so the sandbox takes them out for its length and gives them
/// back (the proof run of 2026-12-13: 375 tests' own `git init` wrote into the job's read-only `GIT_DIR`).
#[test]
fn the_sandbox_hides_the_outer_repository_from_children() {
    // SAFETY: the test's first lines, before it starts a thread; nextest runs each test in its own process
    unsafe {
        std::env::set_var("GIT_DIR", "/outer/gitdir");
        std::env::set_var("GIT_WORK_TREE", "/outer/work");
        std::env::set_var("GIT_NO_LAZY_FETCH", "1");
    }
    {
        let _sb = raun::Sandbox::new();
        // the environment a child of the test inherits
        let git: Vec<String> = std::env::vars_os()
            .map(|(k, _)| k.to_string_lossy().into_owned())
            .filter(|k| k.starts_with("GIT_"))
            .collect();
        assert!(git.is_empty(), "children would inherit {git:?}");
    }
    assert_eq!(
        std::env::var_os("GIT_DIR").as_deref(),
        Some(std::ffi::OsStr::new("/outer/gitdir")),
        "given back at the sandbox's end"
    );
    assert_eq!(
        std::env::var_os("GIT_NO_LAZY_FETCH").as_deref(),
        Some(std::ffi::OsStr::new("1"))
    );
}

#[test]
fn virtual_clock_advances_timers() {
    let sb = raun::Sandbox::new();
    let mut timer = pin!(stund::sleep(Duration::from_secs(10)));
    let mut cx = Context::from_waker(Waker::noop());
    assert!(timer.as_mut().poll(&mut cx).is_pending());
    sb.advance(Duration::from_secs(9));
    assert!(
        timer.as_mut().poll(&mut cx).is_pending(),
        "fired a second early"
    );
    sb.advance(Duration::from_secs(1));
    assert_eq!(timer.as_mut().poll(&mut cx), Poll::Ready(()));
    assert_eq!(sb.clock().elapsed(), Duration::from_secs(10));
}

#[test]
fn a_dropped_sandbox_leaves_nothing_installed() {
    saman::entry(|b| {
        let home = {
            let sb = raun::Sandbox::new();
            sb.home().to_path_buf()
        };
        assert!(
            !eitri::fs::present(b, &home),
            "the temp HOME is removed with the sandbox"
        );
        // the clock is tokio's again: no virtual clock answers
        let sb = raun::Sandbox::new();
        assert_eq!(sb.clock().elapsed(), Duration::ZERO);
    })
    .unwrap();
}

#[test]
fn a_test_child_talks_on_stdout_and_goes_with_its_group() {
    use std::ffi::OsStr;
    let mut child = raun::proc::TestChild::start(
        std::path::Path::new("/bin/sh"),
        &[
            OsStr::new("-c"),
            OsStr::new("echo READY; echo $MARK; echo ${HOME-unset}; sleep 60 & wait"),
        ],
        &[("MARK", OsStr::new("given"))],
    )
    .expect("starts");
    assert_eq!(child.read_line().unwrap(), "READY\n");
    // exactly the environment the test gave
    assert_eq!(child.read_line().unwrap(), "given\n");
    assert_eq!(
        child.read_line().unwrap(),
        "unset\n",
        "HOME is not passed on"
    );
    let pid = child.pid();
    assert!(draugr::alive(pid));
    let t = stund::Instant::now();
    drop(child);
    assert!(
        t.elapsed() < Duration::from_secs(20),
        "the group was ended, not waited for"
    );
    assert!(!draugr::alive(pid), "the child and its group were ended");
}

#[test]
fn a_test_child_that_quits_gives_its_status() {
    use std::ffi::OsStr;
    let mut child = raun::proc::TestChild::start(
        std::path::Path::new("/bin/sh"),
        &[OsStr::new("-c"), OsStr::new("echo bye; exit 3")],
        &[],
    )
    .expect("starts");
    assert_eq!(child.read_line().unwrap(), "bye\n");
    assert_eq!(child.wait().unwrap().code(), Some(3));
    assert!(child.wait().is_err(), "the status is given once");
}

#[test]
fn a_test_child_gives_its_stdout_to_a_reader_of_the_tests_own() {
    use std::ffi::OsStr;
    use std::io::BufRead;
    let mut child = raun::proc::TestChild::start(
        std::path::Path::new("/bin/sh"),
        &[OsStr::new("-c"), OsStr::new("echo one; echo two")],
        &[],
    )
    .expect("starts");
    assert_eq!(child.read_line().unwrap(), "one\n");
    let rest = child.take_stdout().expect("taken once");
    assert_eq!(rest.lines().next().unwrap().unwrap(), "two");
    assert!(child.read_line().is_err(), "the stdout is the reader's now");
    assert!(child.take_stdout().is_err(), "taken once");
}
