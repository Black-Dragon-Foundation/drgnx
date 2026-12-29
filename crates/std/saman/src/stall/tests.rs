//! What the kernel's files say of a thread, and the rules that read it: texts in, values out.
//! test-pattern: pure (D)

use super::*;

fn thread(tid: i64, run_wait_ms: u64) -> ThreadNow {
    ThreadNow {
        thread: format!("saman-worker-{tid}"),
        tid,
        state: "S (sleeping)".into(),
        wchan: "ep_poll".into(),
        run_wait: Duration::from_millis(run_wait_ms),
    }
}

/// The stall line names every thread with its kernel state and its wait to run.
#[test]
fn the_threads_line_names_each_threads_state_and_wait_to_run() {
    let line = threads_line(&[thread(7, 1300), thread(8, 70)]);
    assert_eq!(
        line,
        "saman-worker-7 (state S (sleeping), wchan ep_poll, waited 1300 ms to run); \
         saman-worker-8 (state S (sleeping), wchan ep_poll, waited 70 ms to run)"
    );
}

const D: &str = "D (disk sleep)";

#[test]
fn a_thread_in_uninterruptible_sleep_in_a_disk_wait_waits_for_the_disk() {
    // the waits named by the stall reports of the gates, and the page and block waits beside them
    for wchan in [
        "wait_current_trans",
        "handle_reserve_ticket",
        "read_extent_buffer_pages",
        "folio_wait_bit_common",
        "wait_on_page_bit_common",
        "io_schedule",
        "btrfs_start_ordered_extent",
        "jbd2_log_wait_commit",
    ] {
        assert!(is_disk_wait(D, wchan), "{wchan}");
    }
    // not uninterruptible, or a wait that is not the disk's: the hub's own wait, or none known
    assert!(!is_disk_wait("S (sleeping)", "wait_current_trans"));
    assert!(!is_disk_wait("R (running)", ""));
    assert!(!is_disk_wait(D, "futex_wait_queue"));
    assert!(!is_disk_wait(D, "0"));
    assert!(!is_disk_wait(D, ""));
}

/// The kernel's word of where a thread is: blocked in no call (`-1 SP PC`: a page fault), running, or in a call.
#[test]
fn the_syscall_file_says_in_a_call_or_in_none() {
    // the stall of `debug/bisect-runs-sealed`: asleep, in no call
    assert_eq!(
        parse_syscall("-1 0x7f8db28aa948 0x561536338350\n"),
        Some(Syscall::Outside)
    );
    assert_eq!(parse_syscall("running\n"), Some(Syscall::Outside));
    assert_eq!(
        parse_syscall("257 0xffffff9c 0x7ffd 0x0 0x0 0x0 0x0 0x7ffc 0x7f00\n"),
        Some(Syscall::In(257))
    );
    assert_eq!(parse_syscall(""), None);
    assert_eq!(parse_syscall("unreadable"), None);
}

/// The program counter of a thread blocked in no call is the third word; a thread in a call has none.
#[test]
fn the_pc_is_read_from_a_thread_blocked_in_no_call() {
    assert_eq!(
        parse_pc("-1 0x7f8db28aa948 0x561536338350\n"),
        Some(0x5615_3633_8350)
    );
    assert_eq!(parse_pc("running\n"), None);
    assert_eq!(
        parse_pc("257 0xffffff9c 0x7ffd 0x1 0x2 0x3 0x4 0x7ffc 0x7f00\n"),
        None
    );
    assert_eq!(parse_pc("-1 0x1\n"), None);
}

/// A pagemap entry says the page is present by bit 63 alone: the swap bit and the frame number (zero without the
/// privilege) say nothing of it, and a page of the running code reads present.
#[test]
fn a_pagemap_entry_is_present_by_bit_63_alone() {
    assert!(entry_present(1 << 63));
    assert!(entry_present((1 << 63) | 0x1234));
    assert!(!entry_present(0));
    assert!(!entry_present(1 << 62));
    assert!(!entry_present(0x7fff_ffff_ffff_ffff));
}

/// The page of a function that runs is present (Linux reads its own `pagemap`); off Linux nothing is known.
#[test]
fn the_page_of_code_that_runs_is_present() {
    let here = the_page_of_code_that_runs_is_present as *const () as usize as u64;
    let present = pc_present(here);
    if cfg!(target_os = "linux") {
        assert_eq!(present, Some(true));
    } else {
        assert_eq!(present, None);
    }
}

/// The mappings of a process: the binary and the libraries are code; a store the hub maps is a data file, and devices,
/// memory files and anonymous ranges are none.
#[test]
fn the_maps_name_the_data_files_the_process_maps_and_the_code_its_pc_may_be_in() {
    let maps = parse_maps(
        "561500000000-561501000000 r-xp 00000000 00:2a 11 /opt/hub/drgnx\n\
         561501000000-561502000000 rw-p 01000000 00:2a 11 /opt/hub/drgnx\n\
         7f8db0000000-7f8db0200000 r-xp 00000000 00:2a 12 /usr/lib64/libc.so.6\n\
         7f8dc0000000-7f8dc0400000 rw-p 00000000 00:00 0 [heap]\n\
         7f8dc0400000-7f8dc0500000 rw-p 00000000 00:00 0\n\
         7f8dd0000000-7f8dd0800000 rw-s 00000000 00:2a 99 /data/my hub/runtime.db\n\
         7f8dd0800000-7f8dd0900000 rw-s 00000000 00:05 5 /dev/dri/renderD128\n\
         7f8dd0900000-7f8dd0a00000 rw-s 00000000 00:01 6 /memfd:wayland (deleted)\n\
         not a line\n",
    );
    assert_eq!(maps.len(), 8);
    assert_eq!(
        data_files(&maps),
        vec!["/data/my hub/runtime.db".to_owned()]
    );
    assert!(pc_in_image(0x5615_0033_8350, &maps), "the binary's code");
    assert!(pc_in_image(0x7f8d_b000_1000, &maps), "a library's code");
    assert!(!pc_in_image(0x5615_0100_0000, &maps), "the binary's data");
    assert!(!pc_in_image(0x7f8d_c000_1000, &maps), "the heap");
    assert!(!pc_in_image(0x7f8d_d000_1000, &maps), "a mapped store");
}

/// A file call is named, on the architecture the test runs on; a call that is no file's is not.
#[test]
fn a_file_call_is_named_and_another_is_not() {
    #[cfg(target_arch = "x86_64")]
    let (openat, futex, epoll_wait) = (257, 202, 232);
    #[cfg(target_arch = "aarch64")]
    let (openat, futex, epoll_wait) = (56, 98, 22);
    assert_eq!(file_call(openat), Some("openat"));
    assert_eq!(file_call(futex), None);
    assert_eq!(file_call(epoll_wait), None);
}
