pub fn make() -> (u64, u64, u64, u64, u64, u32) {
    (
        libc::SECCOMP_FILTER_FLAG_NEW_LISTENER,
        libc::SECCOMP_RET_USER_NOTIF as u64,
        libc::SECCOMP_IOCTL_NOTIF_RECV as u64,
        libc::SECCOMP_USER_NOTIF_FLAG_CONTINUE,
        libc::SECCOMP_ADDFD_FLAG_SEND,
        0x7fc0_0000,
    )
}

pub fn steal(pidfd: i32) {
    rustix::process::pidfd_getfd(pidfd, 3).ok();
}
