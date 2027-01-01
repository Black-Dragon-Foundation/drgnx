//! The inotify instances this process holds, as the Linux kernel lists its open files.

use std::fs;
use std::path::PathBuf;

/// How many inotify instances this process holds: the links of `/proc/self/fd` that name one.
pub fn held_instances() -> usize {
    fs::read_dir("/proc/self/fd")
        .unwrap()
        .filter_map(|e| fs::read_link(e.unwrap().path()).ok())
        .filter(|l| l == &PathBuf::from("anon_inode:inotify"))
        .count()
}
