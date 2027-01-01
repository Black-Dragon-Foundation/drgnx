//! The thread that reads the Linux kernel's address announcements: what it waits in, and its end.

use super::*;

/// The number of `poll` where the platform has one (aarch64 has `ppoll` only).
#[cfg(target_arch = "x86_64")]
fn poll_number() -> Option<i64> {
    Some(libc::SYS_poll)
}

#[cfg(not(target_arch = "x86_64"))]
fn poll_number() -> Option<i64> {
    None
}

/// The syscall the thread `host-addrs` is blocked in, as the kernel says (`/proc/self/task/TID/syscall`): its number and
/// the six arguments; none while the thread runs, is in no syscall, or is not there yet.
fn host_addrs_syscall(b: &saman::Blocking) -> Option<(i64, Vec<u64>)> {
    let tasks = eitri::fs::read_dir(b, "/proc/self/task").ok()?;
    for task in tasks.flatten() {
        let dir = task.path();
        let name = eitri::fs::read_to_string(b, dir.join("comm")).ok()?;
        if name.trim() != "host-addrs" {
            continue;
        }
        let text = eitri::fs::read_to_string(b, dir.join("syscall")).ok()?;
        let mut words = text.split_whitespace();
        let number: i64 = words.next()?.parse().ok()?;
        if number < 0 {
            return None;
        }
        let args = words
            .take(6)
            .map(|w| u64::from_str_radix(w.trim_start_matches("0x"), 16))
            .collect::<Result<Vec<u64>, _>>()
            .ok()?;
        return (args.len() == 6).then_some((number, args));
    }
    None
}

/// The thread that reads the kernel's address announcements ends when the tree's stop asks, at once: a hub restart
/// waits for the old hub's end, so a stop that waited a poll period (up to 200 ms) made the next hub meet "another
/// hub serves here". No clock: the kernel says what the blocked thread waits in (`/proc/self/task/TID/syscall`), and it
/// is a `poll` (or `ppoll`) with an infinite timeout, so no period exists; then five stops end clean. (A wall-time
/// bound on the stop failed at 100.08 ms under load.)
#[test]
fn the_address_thread_ends_at_the_stop_not_at_a_poll_period() {
    saman::entry(|b| {
        use saman::tree::{Mode, Tree};
        saman::block_on_current(async {
            for round in 0..5 {
                let tree = Tree::new("test-nevers", Mode::InOrder);
                let changes = address_changes(b, &tree);
                assert!(changes.is_some(), "no route socket in this environment");
                if round == 0 {
                    // the thread is in its wait once it shows a syscall: read again each time this thread yields
                    // the processor (no sleep), bounded by a count
                    let mut blocked = None;
                    for _ in 0..1_000_000 {
                        blocked = host_addrs_syscall(b);
                        if blocked.is_some() {
                            break;
                        }
                        std::thread::yield_now();
                    }
                    let (number, args) = blocked.expect("the thread blocks in a syscall");
                    // `poll(fds, n, -1)`: the timeout is the third argument, an `int` (-1: its low 32 bits all set);
                    // `ppoll(fds, n, NULL, ..)` (the only one on aarch64): the third is the timespec pointer, null
                    let is_poll = poll_number() == Some(number);
                    let is_ppoll = number == libc::SYS_ppoll;
                    assert!(
                        is_poll || is_ppoll,
                        "blocked in syscall {number}, not a poll"
                    );
                    if is_poll {
                        assert_eq!(args[2] as u32, u32::MAX, "poll has a timeout: {args:x?}");
                    } else {
                        assert_eq!(args[2], 0, "ppoll has a timeout: {args:x?}");
                    }
                }
                // the stop wakes it by its descriptor and joins it: every owner ends clean, whatever the load
                let ends = tree.stop(&saman::Cancel::new()).await;
                assert!(
                    ends.iter().all(|(_, e)| e.is_clean()),
                    "round {round}: {ends:?}"
                );
            }
        });
    })
    .unwrap();
}
