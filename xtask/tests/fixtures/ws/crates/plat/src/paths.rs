pub fn status() -> &'static str {
    "/proc/self/status"
}

pub fn cgroup(pid: u32) -> String {
    format!("/sys/fs/cgroup/{pid}")
}

use zbus::Connection;

pub fn watch() {
    libc::inotify_init1(0);
    let _family = libc::AF_NETLINK;
}

/// /proc in a doc line is none.
pub fn quiet() -> [&'static str; 2] {
    ["/system/of/procfs", "a /proc in a sentence"]
}
