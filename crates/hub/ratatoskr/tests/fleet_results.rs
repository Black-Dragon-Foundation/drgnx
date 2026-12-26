//! The results of builds with real jobs (`#[ignore = "fleet"]`, rows of the `fleet` binary, in the `fleet-fixtures` stage):
//! the real hub, `serve` on `r1`, podman's mounts and cargo, on the Rust fixture (`test/fixtures/projects/rust`). Each row is
//! a way in which builds and tests met on a real machine: two checks at the same time, all processes of the runner killed,
//! and a disk that is full of needed results.
//!
//! A stage says a word in its log when its cargo work is done and then sleeps, so that a row finds it in that state. The
//! waits read the CLI, as a person does.

use crate::fleet_fixtures::{Project, edit, project};
use crate::fleet_real_path::{git, hub_log, on_r1, serve_log};
use std::path::{Path, PathBuf};

/// The words that a stage prints when its cargo work is done.
const BUILT: &str = "row: built";
const TESTED: &str = "row: tested";

/// The fixture, whose build sleeps BUILD seconds after its cargo and whose tests sleep TEST seconds after theirs.
fn slow(b: &saman::Blocking, build: u32, test: u32) -> Project {
    let p = project(b, "rust");
    let pack = ".drgnx/jobs.toml";
    let sh = |cargo: &str, word: &str, secs: u32| {
        format!(r#"run = ["bash", "-c", "{cargo} && echo '{word}' && sleep {secs}"]"#)
    };
    edit(
        b,
        &p.wt,
        pack,
        r#"run = ["cargo", "build", "--workspace", "--all-targets"]"#,
        &sh("cargo build --workspace --all-targets", BUILT, build),
    );
    edit(
        b,
        &p.wt,
        pack,
        "run = [\"cargo\", \"nextest\", \"run\", \"--workspace\"]\ninputs = [\"Cargo.toml\", \"Cargo.lock\", \"crates/**\"]\nneeds = [\"build\"]\noutputs-from = \"build\"\nsplit = \"units\"",
        &format!(
            "{}\ninputs = [\"Cargo.toml\", \"Cargo.lock\", \"crates/**\"]\nneeds = [\"build\"]\noutputs-from = \"build\"",
            sh("cargo nextest run --workspace", TESTED, test)
        ),
    );
    p
}

/// Another worktree NAME of P's repository, with one crate changed.
fn beside(b: &saman::Blocking, p: &Project, name: &str) -> PathBuf {
    let wt = p.wt.with_file_name(name);
    git(
        b,
        &p.wt,
        &["worktree", "add", "-q", "-b", name, wt.to_str().unwrap()],
    );
    edit(
        b,
        &wt,
        "crates/a/src/lib.rs",
        "\n",
        &format!("\n// {name}\n"),
    );
    wt
}

/// The jobs of a check of WT that is started and not waited for: its build and its tests.
fn start(b: &saman::Blocking, p: &Project, wt: &Path, tag: &str) -> (String, String) {
    let jobs = p.started_at(b, wt, tag);
    let of = |stage: &str| jobs.iter().find(|(s, _)| s == stage).unwrap().1.clone();
    (of("build"), of("test"))
}

fn why(b: &saman::Blocking, p: &Project, job: &str) -> String {
    p.cli(b, &["jobs", "why", job]).1
}

fn log(b: &saman::Blocking, p: &Project, job: &str) -> String {
    p.cli(b, &["jobs", "log", job]).1
}

/// `skuld::wait_until` for P's hub: LOOK notes the last thing that it saw, and a wait that is not met says it, with the logs of
/// the hub and of `serve`. Each line goes out at once: a row that hangs after it (its end too) has said where.
fn until<T>(
    b: &saman::Blocking,
    p: &Project,
    what: &str,
    secs: u64,
    mut look: impl FnMut(&mut String) -> Option<T>,
) -> T {
    let mut last = String::new();
    let from = stund::real::instant();
    let waited = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        skuld::wait_until(what, secs, || {
            let got = look(&mut last);
            // a look over SSH takes as long as many steps of the window: here the wall clock counts
            assert!(
                got.is_some() || from.elapsed().as_secs() < secs,
                "{what}: {secs} s"
            );
            got
        })
    }));
    match waited {
        Ok(t) => {
            annall::eline!("-- {what}: after {:.1} s", from.elapsed().as_secs_f64());
            t
        }
        Err(_) => {
            let root = &p.on.runner_root;
            annall::eline!(
                "-- {what}: not within {secs} s\nthe last answer: {last}\nthe register: {}\n{}\n{}",
                on_r1(b, &format!("cat {root}/register.json | head -c 20000")),
                hub_log(b, &p.on.root),
                serve_log(b, &p.on.runner_root)
            );
            panic!("{what}: not within {secs} s\nthe last answer: {last}")
        }
    }
}

/// Waits until JOB's log has WORD.
fn says(b: &saman::Blocking, p: &Project, job: &str, word: &str) {
    until(b, p, &format!("{job} says {word}"), 120, |last| {
        *last = format!("{}\n{}", log(b, p, job), why(b, p, job));
        log(b, p, job).contains(word).then_some(())
    });
}

/// Waits until JOB ended with a pass.
fn passes(b: &saman::Blocking, p: &Project, job: &str) {
    let end = until(b, p, &format!("{job} ends"), 90, |last| {
        *last = why(b, p, job);
        last.starts_with("ended").then(|| last.clone())
    });
    assert!(end.starts_with("ended passed"), "{end}\n{}", log(b, p, job));
}

/// The tests JOB ran over the result of BUILD and compiled nothing.
fn tested_the_build(b: &saman::Blocking, p: &Project, job: &str, build: &str) {
    let (from, differ, _) = p.start_of(b, job);
    assert_eq!((from.as_deref(), differ), (Some(build), Some(0)), "{job}");
    let log = log(b, p, job);
    assert!(log.contains(TESTED), "{log}");
    for word in ["Compiling", "Dirty", "drgnx: not fresh"] {
        assert!(!log.contains(word), "{job} compiled: {log}");
    }
}

/// The parts on r1, by name.
fn parts(b: &saman::Blocking, p: &Project) -> String {
    on_r1(b, &format!("ls {}/parts", p.on.runner_root))
}

/// [D] (the desktop, 2026-12-24: the end of one build made the folder that the tests of another check started from) Two
/// checks of two trees at the same time, whose builds end near each other: the tests of each start from their own build,
/// and none compiles.
#[test]
#[ignore = "fleet"]
fn two_checks_whose_builds_end_together_each_test_their_own() {
    saman::entry(|b| {
        let p = slow(b, 5, 1);
        let other = beside(b, &p, "other");
        let (b1, t1) = start(b, &p, &p.wt, "one");
        let (b2, t2) = start(b, &p, &other, "two");
        assert_ne!(b1, b2);
        for job in [&b1, &b2, &t1, &t2] {
            passes(b, &p, job);
        }
        tested_the_build(b, &p, &t1, &b1);
        tested_the_build(b, &p, &t2, &b2);
        p.on.end(b);
    })
    .unwrap();
}

/// [D] (the power failures of the desktop, 19 to 23 December 2026) All processes of the runner are killed at one moment, in
/// the middle of a build and then in the middle of its tests: `serve`, podman, the jobs. Podman's pause process stays: it
/// holds the user namespace, which the fleet's `runner` cannot make again after the kill (a real machine can). The build runs again, its tests
/// start from the result that it left before the second kill, and nothing compiles in a test stage.
#[test]
#[ignore = "fleet"]
fn a_runner_whose_processes_all_die_keeps_the_results() {
    saman::entry(|b| {
        let p = slow(b, 5, 8);
        let kill = "pause=$(cat /run/user/$(id -u)/libpod/tmp/pause.pid); \
                    for i in $(pgrep -u $(id -u)); do [ $i != $$ ] && [ $i != $pause ] || continue; \
                    case $(cat /proc/$i/comm 2>/dev/null) in systemd | '(sd-pam)' | sshd* | dbus*) ;; \
                    *) kill -KILL $i 2>/dev/null ;; esac; done; true";
        let (build, tests) = start(b, &p, &p.wt, "cut");
        says(b, &p, &build, BUILT);
        on_r1(b, kill);
        passes(b, &p, &build);
        says(b, &p, &tests, TESTED);
        on_r1(b, kill);
        passes(b, &p, &tests);
        tested_the_build(b, &p, &tests, &build);
        p.on.end(b);
    })
    .unwrap();
}

/// [D] (the desktop's build disk, 24 and 25 December 2026) A disk that is full of needed results. The build that runs is
/// stopped, the tests over a result go on, and the tests that start then start: their ends free the results. After that the
/// build runs again and passes.
#[test]
#[ignore = "fleet"]
fn a_full_disk_lets_the_tests_end_and_free_their_result() {
    saman::entry(|b| {
        let p = slow(b, 25, 20);
        // one more stage over the same result, which starts when the disk is full
        edit(
            b,
            &p.wt,
            ".drgnx/jobs.toml",
            "[pipelines]\nall = [\"build\", \"test\",",
            "[[stage]]\nname = \"late\"\npreset = \"cargo\"\ntoolchain = \"rust\"\nrun = [\"cargo\", \"build\", \"--workspace\", \"--all-targets\"]\ninputs = [\"Cargo.toml\", \"Cargo.lock\", \"crates/**\"]\nneeds = [\"test\"]\noutputs-from = \"build\"\n\n[pipelines]\nall = [\"build\", \"test\", \"late\",",
        );
        let other = beside(b, &p, "other");
        let disk = |free: u64| {
            let facts = format!(r#"{{"disk_free_gb": {free}, "disk_total_gb": 1000}}"#);
            on_r1(
                b,
                &format!("printf %s '{facts}' > {}/test-machine.json", p.on.runner_root),
            );
        };
        disk(500);
        // the policy is made for the disk of the test's machine: this row says its floor itself
        // and reads the disk each 10 s: its end is space that no event tells
        for (key, value) in [("disk.stop-floor", "20GB"), ("disk.check", "10s")] {
            let (rc, said) = p.cli(b, &["settings", "set", key, value, "--level", "user"]);
            assert_eq!(rc, 0, "{said}");
        }
        let jobs = p.started_at(b, &p.wt, "full");
        let of = |stage: &str| jobs.iter().find(|(s, _)| s == stage).unwrap().1.clone();
        let (build, tests, late) = (of("build"), of("test"), of("late"));
        says(b, &p, &tests, TESTED);
        // read while the tests run: a disk under its floor takes the folders of ended jobs too
        tested_the_build(b, &p, &tests, &build);
        let (again, after) = start(b, &p, &other, "waits");
        says(b, &p, &again, BUILT);
        // under the stop floor (20 GB), over half of it
        disk(15);
        let stopped = until(b, &p, "the build waits", 60, |last| {
            *last = why(b, &p, &again);
            (!last.starts_with("ended") && last.contains("GB free")).then(|| last.clone())
        });
        passes(b, &p, &tests);
        passes(b, &p, &late);
        assert!(!log(b, &p, &late).contains("Compiling"), "{}", log(b, &p, &late));
        // no job needs the result now, and the disk is under its floor: the parts go
        until(b, &p, "the result is freed", 60, |last| {
            *last = parts(b, &p);
            (!last.contains(&build)).then_some(())
        });
        assert!(
            !why(b, &p, &again).starts_with("ended"),
            "the build waited: {stopped}"
        );
        disk(500);
        passes(b, &p, &again);
        passes(b, &p, &after);
        tested_the_build(b, &p, &after, &again);
        p.on.end(b);
    })
    .unwrap();
}
