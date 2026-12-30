//! test-pattern: the limits with a clock moved by hand and scripted words; one real repository with the real watch and
//! git, where each wait has a bound of seconds.

use super::*;
use runstav::methods::explorer::Mark;
use std::collections::VecDeque;
use std::sync::mpsc::channel;

const fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// What [`run`] did with a script.
#[derive(Debug, Default)]
struct Ran {
    /// When each read started.
    reads: Vec<Duration>,
    /// The wait it asked for after the last word, when no more came.
    last_wait: Option<Option<Duration>>,
}

/// [`run`] over SCRIPT (each word at its time from the start, in order) on a clock moved by hand; each read takes TOOK.
/// It ends when the script is over and the loop asks to wait with no limit.
fn ran(script: Vec<(Duration, Heard)>, took: Duration) -> Ran {
    let clock = stund::Manual::default();
    let start = crate::clock::real_now();
    let mut script = VecDeque::from(script);
    let mut out = Ran::default();
    let mut reads = Vec::new();
    run(
        || start + clock.elapsed(),
        |within| {
            let next = script.front().map(|(at, _)| *at);
            let now = clock.elapsed();
            match (next, within) {
                (Some(at), within) if within.is_none_or(|w| at <= now + w) => {
                    clock.advance(at.saturating_sub(now));
                    script
                        .pop_front()
                        .map(|(_, heard)| heard)
                        .ok_or(RecvTimeoutError::Disconnected)
                }
                (_, Some(w)) => {
                    clock.advance(w);
                    Err(RecvTimeoutError::Timeout)
                }
                (_, None) => {
                    out.last_wait = Some(within);
                    Ok(Heard::Stop)
                }
            }
        },
        |_| {
            reads.push(clock.elapsed());
            clock.advance(took);
            true
        },
    );
    out.reads = reads;
    out
}

/// An idle repository does not wake: with nothing heard, and again after the read of a burst, the loop waits with no
/// time limit, so no timer runs.
#[test]
fn an_idle_repository_has_no_timer() {
    let idle = ran(vec![], ms(10));
    assert!(idle.reads.is_empty(), "{:?}", idle.reads);
    assert_eq!(idle.last_wait, Some(None));
    let after = ran(vec![(ms(100), Heard::Changed)], ms(10));
    assert_eq!(after.reads, [ms(100) + SETTLE]);
    assert_eq!(after.last_wait, Some(None), "nothing waits after the read");
}

/// Writes that go on with no quiet time are read once for each WRITES_MAX, not once for each SETTLE_MAX.
#[test]
fn writes_without_a_stop_are_read_once_in_each_limit() {
    let script = (0..500).map(|i| (ms(i * 20), Heard::Written)).collect();
    let out = ran(script, ms(10));
    assert_eq!(out.reads[0], WRITES_MAX, "{:?}", out.reads);
    // the last read is the one of the quiet time after the last write
    let going = &out.reads[..out.reads.len() - 1];
    assert!(
        going.windows(2).all(|w| w[1] - w[0] >= WRITES_MAX),
        "{:?}",
        out.reads
    );
    assert!(going.len() >= 4, "they go on: {:?}", out.reads);
}

/// After a slow read, the next read for writes waits ten times its length; a git event does not wait.
#[test]
fn a_slow_read_spaces_the_reads_for_writes_and_not_those_for_git() {
    let took = ms(500);
    let first = ms(0) + SETTLE;
    let free = first + took + took * PAUSE;
    let out = ran(
        vec![(ms(0), Heard::Written), (ms(1000), Heard::Written)],
        took,
    );
    assert_eq!(out.reads, [first, free]);
    let out = ran(
        vec![(ms(0), Heard::Written), (ms(1000), Heard::Changed)],
        took,
    );
    assert_eq!(out.reads, [first, ms(1000) + SETTLE]);
}

/// While git holds a lock, the burst waits: the event of the lock's end starts the read. A lock that never goes is
/// waited for HELD_MAX and no longer.
#[test]
fn a_held_lock_is_waited_for_until_it_goes_or_its_limit() {
    let lock = || PathBuf::from("/r/.git/index.lock");
    let out = ran(
        vec![
            (ms(0), Heard::Lock(lock(), true)),
            (ms(1), Heard::Changed),
            (ms(700), Heard::Lock(lock(), false)),
        ],
        ms(10),
    );
    assert_eq!(out.reads, [ms(700) + SETTLE]);
    let out = ran(
        vec![(ms(0), Heard::Lock(lock(), true)), (ms(1), Heard::Changed)],
        ms(10),
    );
    assert_eq!(out.reads, [ms(1) + HELD_MAX]);
}

fn git(b: &saman::Blocking, dir: &Path, args: &[&str]) {
    let out = crate::proc::Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .output(b)
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

/// A repository with one committed file, `a`.
fn repository(b: &saman::Blocking) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    git(b, &root, &["init", "-q"]);
    eitri::fs::write(b, root.join("a"), "1").unwrap();
    git(b, &root, &["add", "a"]);
    git(b, &root, &["commit", "-qm", "one"]);
    (dir, root)
}

/// The status read leaves git's files as they are, so it can not wake its own watch: also with a file whose stat data
/// changed, which a plain `git status` would write into the index.
#[test]
fn a_status_read_does_not_write_the_index() {
    saman::entry(|b| {
        let (_dir, root) = repository(b);
        // the same bytes in another file: the index's stat data of `a` is out of date
        eitri::fs::write(b, root.join("new"), "1").unwrap();
        eitri::fs::rename(b, root.join("new"), root.join("a")).unwrap();
        let index = root.join(".git/index");
        let before = eitri::fs::read(b, &index).unwrap();
        crate::explorer::read_status(b, &root).unwrap();
        assert_eq!(eitri::fs::read(b, &index).unwrap(), before);
    })
    .unwrap();
}

/// The real watch and the real git: a `git add` and a commit in a terminal each start a read.
#[test]
fn git_in_a_terminal_starts_a_read() {
    saman::entry(|b| {
        let (_dir, root) = repository(b);
        let (tx, rx) = channel();
        let (read_tx, reads) = channel();
        let (owner, watched) = (tx.clone(), root.clone());
        let thread = saman::spawn_thread("test-repo-watch", move |b| {
            watch_repo(b, &watched, &tx, &rx, || {
                let status = crate::explorer::read_status(b, &watched).ok();
                read_tx.send(status).is_ok()
            });
        })
        .unwrap();
        owner.send(Heard::Asked).unwrap();
        // a read is told apart by what it found, so a late read of one step is not taken for the next one's
        let next = |what: &str, found: Option<Mark>| loop {
            let status = saman::recv_timeout(b, &reads, Duration::from_secs(10));
            let status = status.unwrap_or_else(|e| panic!("no read after {what}: {e}"));
            if status.expect("git status").marks.get("b").copied() == found {
                break;
            }
        };
        next("the first ask", None);
        eitri::fs::write(b, root.join("b"), "2").unwrap();
        git(b, &root, &["add", "b"]);
        next("git add", Some(Mark::Added));
        git(b, &root, &["commit", "-qm", "two"]);
        next("git commit", None);
        owner.send(Heard::Stop).unwrap();
        saman::join(b, thread).unwrap();
    })
    .unwrap();
}

/// A status read wakes no watch of its own repository, with a plain index and with a split one (git sets the time of
/// the shared index each time it reads it). The flush hands over each event of the read before the queue is looked at.
#[test]
fn a_status_read_wakes_no_watch() {
    saman::entry(|b| {
        for split in [false, true] {
            let (_dir, root) = repository(b);
            if split {
                git(b, &root, &["config", "core.splitIndex", "true"]);
                git(b, &root, &["update-index", "--split-index"]);
            }
            let (tx, rx) = channel();
            let held = watches(b, &root, &tx);
            crate::explorer::read_status(b, &root).unwrap();
            held.first().expect("the git dir is watched").flush();
            assert_eq!(rx.try_recv().ok(), None, "split index: {split}");
        }
    })
    .unwrap();
}

/// The git dirs of a linked worktree and of a submodule are the ones their `.git` files name, and a linked worktree's
/// common dir is the repository's.
#[test]
fn a_git_file_names_the_git_dirs() {
    saman::entry(|b| {
        let (_dir, root) = repository(b);
        let root = eitri::fs::canonicalize(b, root).unwrap();
        let (_other, sub) = repository(b);
        let tree = root.join("tree");
        git(b, &root, &["worktree", "add", "-q", "tree"]);
        let sub = sub.to_str().expect("a temporary path").to_owned();
        let allow = "protocol.file.allow=always";
        git(
            b,
            &root,
            &["-c", allow, "submodule", "add", "-q", &sub, "module"],
        );
        let dirs = |top: &Path| {
            let (gitdir, common) = git_dirs(b, top).expect("a repository");
            let real = |p: PathBuf| eitri::fs::canonicalize(b, p).unwrap();
            (real(gitdir), real(common))
        };
        let own = root.join(".git");
        assert_eq!(dirs(&tree), (own.join("worktrees/tree"), own.clone()));
        let module = own.join("modules/module");
        assert_eq!(dirs(&root.join("module")), (module.clone(), module));
    })
    .unwrap();
}

/// After [`Heard::Lost`] the watches are set again: here another `.git` stands in the old one's place, whose events the
/// old watches do not see.
#[test]
fn a_lost_watch_is_set_again() {
    saman::entry(|b| {
        let (_dir, root) = repository(b);
        let (tx, rx) = channel();
        let (read_tx, reads) = channel();
        let (owner, watched) = (tx.clone(), root.clone());
        let thread = saman::spawn_thread("test-repo-lost", move |b| {
            watch_repo(b, &watched, &tx, &rx, || {
                let status = crate::explorer::read_status(b, &watched).ok();
                read_tx.send(status).is_ok()
            });
        })
        .unwrap();
        let next = |what: &str| {
            let status = saman::recv_timeout(b, &reads, Duration::from_secs(10));
            status
                .unwrap_or_else(|e| panic!("no read after {what}: {e}"))
                .expect("git status")
        };
        owner.send(Heard::Asked).unwrap();
        next("the first ask");
        eitri::fs::rename(b, root.join(".git"), root.join("old")).unwrap();
        git(b, &root, &["init", "-q"]);
        owner.send(Heard::Lost).unwrap();
        owner.send(Heard::Asked).unwrap();
        next("the loss");
        git(b, &root, &["add", "a"]);
        while next("git add in the new repository").marks.get("a") != Some(&Mark::Added) {}
        owner.send(Heard::Stop).unwrap();
        saman::join(b, thread).unwrap();
    })
    .unwrap();
}
