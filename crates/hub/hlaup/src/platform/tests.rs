//! hlaup: a file that is written or copied here starts while other threads fork (Linux).

use super::*;

/// The private table starts with none of the process's descriptors above 2 (a pipe another thread closes while F
/// runs ends at once); the process keeps its own.
#[test]
fn the_private_table_holds_none_of_the_process_descriptors() {
    if mode() != Mode::PrivateTable {
        return; // unshare refused here (Docker's default profile): the lock tests cover it
    }
    use std::os::fd::AsRawFd;
    let file = std::fs::File::open("/dev/null").unwrap();
    let fd = file.as_raw_fd();
    // SAFETY: F_GETFD only reads the descriptor's flags
    let open = move || unsafe { libc::fcntl(fd, libc::F_GETFD) } != -1;
    let in_private = saman::entry(|b| {
        Hlaup::new(Mode::PrivateTable)
            .private_fds(b, |_b| open())
            .unwrap()
    })
    .unwrap();
    assert!(!in_private, "descriptor {fd} is open in the private table");
    assert!(open(), "descriptor {fd} is still open here");
}

/// Each of 300 files, made and run at once while 4 threads spawn all along (through the owner's `spawn`, as the
/// hub's spawns do), starts: none is busy.
fn starts_while_other_threads_fork(
    b: &saman::Blocking,
    mode: Mode,
    make: impl Fn(&saman::Blocking, &Hlaup, &Path, &Path),
) {
    starts_while_threads_fork(b, mode, make, true)
}

/// [`starts_while_other_threads_fork`] with the forking threads WRAPPED (through the owner's `spawn`) or RAW (a plain
/// `Command`, as the rest of a crate's code and tests spawn).
fn starts_while_threads_fork(
    b: &saman::Blocking,
    mode: Mode,
    make: impl Fn(&saman::Blocking, &Hlaup, &Path, &Path),
    wrapped: bool,
) {
    let owner = Hlaup::new(mode);
    // one at a time: the other test's raw spawns are outside the lock, as any raw spawn is
    static ONE_AT_A_TIME: saman::Serial = saman::Serial::new();
    let _turn = ONE_AT_A_TIME.enter(b);
    use std::sync::atomic::{AtomicBool, Ordering};
    let d = tempfile::tempdir().unwrap();
    let src = d.path().join("src");
    eitri::replace_file(b, &src, b"#!/bin/sh\nexit 0\n").unwrap();
    let stop = AtomicBool::new(false);
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| {
                while !stop.load(Ordering::Relaxed) {
                    let child = owner.spawn(|| std::process::Command::new("/bin/true").spawn());
                    child.and_then(|mut c| c.wait()).expect("/bin/true runs");
                }
            });
        }
        let mut busy = 0;
        for i in 0..300 {
            let p = d.path().join(format!("x{i}"));
            make(b, &owner, &src, &p);
            let started = if wrapped {
                owner.spawn(|| std::process::Command::new(&p).spawn())
            } else {
                std::process::Command::new(&p).spawn()
            };
            match started {
                Ok(mut c) => assert!(c.wait().unwrap().success()),
                Err(e) if e.raw_os_error() == Some(libc::ETXTBSY) => busy += 1,
                Err(e) => panic!("{}: {e}", p.display()),
            }
        }
        stop.store(true, Ordering::Relaxed);
        assert_eq!(busy, 0, "{busy} of 300 failed to start: ETXTBSY");
    });
}

fn write_then_copy(b: &saman::Blocking, owner: &Hlaup, src: &Path, p: &Path) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(src, std::fs::Permissions::from_mode(0o755)).unwrap();
    if p.file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .ends_with(['0', '2', '4', '6', '8'])
    {
        owner.write(b, p, b"#!/bin/sh\nexit 0\n").unwrap();
    } else {
        owner.copy(b, src, p).unwrap();
    }
}

#[test]
fn a_file_written_or_copied_here_starts_while_other_threads_fork() {
    saman::entry(|b| {
        if mode() != Mode::PrivateTable {
            return;
        }
        starts_while_other_threads_fork(b, Mode::PrivateTable, write_then_copy);
    })
    .unwrap();
}

/// `unshare` refused (Docker's default seccomp profile): the lock keeps the same guarantee.
#[test]
fn the_lock_keeps_a_file_written_or_copied_here_from_being_busy() {
    saman::entry(|b| {
        starts_while_other_threads_fork(b, Mode::Lock, write_then_copy);
    })
    .unwrap();
}

/// In lock mode a fork that does NOT go through `spawn` (the rest of the code, a test's own threads) is outside the
/// lock, so `write` and `copy` also wait until no process holds the file open for writing (a fork's copy of the
/// descriptor, until its exec): a file made here is never busy.
#[test]
fn the_lock_mode_keeps_a_file_from_being_busy_against_raw_forks_too() {
    saman::entry(|b| {
        starts_while_threads_fork(b, Mode::Lock, write_then_copy, false);
    })
    .unwrap();
}

/// A fork's copy of the write descriptor, held by a child that has not exec'd yet (here: a shell that opened the file
/// for writing and waits for a line): `held_for_writing` sees it while it is there and not once it is gone, and the
/// file then starts; `wait_unshared` returns at once with nothing holding it.
#[test]
fn a_copy_of_the_write_descriptor_in_a_child_is_seen_until_it_is_gone() {
    saman::entry(|b| {
        use std::io::{BufRead, Write};
        use std::os::unix::fs::MetadataExt;
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("x");
        Hlaup::new(Mode::Direct)
            .write(b, &p, b"#!/bin/sh\nexit 0\n")
            .unwrap();
        let m = std::fs::metadata(&p).unwrap();
        let id = (m.dev(), m.ino());
        let mut holder = std::process::Command::new("sh")
            .arg("-c")
            .arg("exec 3>>\"$0\"; echo held; read go")
            .arg(&p)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        std::io::BufReader::new(holder.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        assert_eq!(line, "held\n");
        assert!(
            held_for_writing(b, id),
            "the child's write descriptor is not seen"
        );
        writeln!(holder.stdin.take().unwrap(), "go").unwrap();
        holder.wait().unwrap();
        assert!(!held_for_writing(b, id), "seen after the child is gone");
        wait_unshared(b, &p).unwrap();
        assert!(
            std::process::Command::new(&p).status().unwrap().success(),
            "busy after the wait"
        );
    })
    .unwrap();
}

/// A descriptor that stays open past the wait is an error naming the file, never a silent pass.
#[test]
fn a_file_still_held_after_the_wait_is_an_error_naming_it() {
    saman::entry(|b| {
        use std::io::{BufRead, Write};
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("held.sh");
        Hlaup::new(Mode::Direct)
            .write(b, &p, b"#!/bin/sh\nexit 0\n")
            .unwrap();
        let mut holder = std::process::Command::new("sh")
            .arg("-c")
            .arg("exec 3>>\"$0\"; echo held; read go")
            .arg(&p)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        std::io::BufReader::new(holder.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let e = wait_unshared_within(b, &p, std::time::Duration::from_millis(30)).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::TimedOut);
        assert!(e.to_string().contains("held.sh"), "{e}");
        writeln!(holder.stdin.take().unwrap(), "go").unwrap();
        holder.wait().unwrap();
    })
    .unwrap();
}

/// The probe agrees with what `unshare` does on this machine, and only a refusal ever gives the lock.
#[test]
fn the_mode_follows_whether_unshare_is_allowed() {
    if stig::var_os("DRGNX_EXE_MODE").is_some() {
        return; // the override decides
    }
    let allowed = std::thread::scope(|s| {
        // SAFETY: CLONE_FILES alone gives the calling thread a copy of the file table
        s.spawn(|| unsafe { libc::unshare(libc::CLONE_FILES) } == 0)
            .join()
            .unwrap()
    });
    assert_eq!(
        mode(),
        if allowed {
            Mode::PrivateTable
        } else {
            Mode::Lock
        }
    );
}
