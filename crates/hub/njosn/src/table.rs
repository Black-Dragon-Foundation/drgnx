//! The call table: every call that the filter can send to the listener, with its number on each architecture, its group,
//! the condition under which the filter notifies it, and where its arguments are. The one source for the filter
//! (`program.rs`) and the reader (`listen.rs`). docs/develop/njosn.md ("Coverage") prints the same groups.

use crate::event::CallKind;

/// The number of a call that the architecture does not have (aarch64 has the `*at` forms only).
pub(crate) const NONE: i32 = -1;

/// When the filter notifies a call. The classic filter sees only the six argument registers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Cond {
    Always,
    /// `clone` without `CLONE_THREAD` (a new thread is not a new process).
    CloneNotThread,
    /// `newfstatat` and `statx`: not when the path is NULL and `AT_EMPTY_PATH` is set (an `fstat`); the argument is the
    /// register of the flags.
    EmptyPathIsFstat(u8),
    /// `sendto`: only with an address.
    SendtoAddr,
    /// `prctl(PR_SET_CHILD_SUBREAPER, ...)`.
    PrctlSubreaper,
    /// `seccomp(SECCOMP_SET_MODE_FILTER, flags with NEW_LISTENER, ...)`.
    SeccompListener,
}

/// A path argument: the register of the path and, for an `*at` form, the register of the directory fd.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PathArg {
    pub dirfd: Option<u8>,
    pub path: u8,
}

const fn p(path: u8) -> PathArg {
    PathArg { dirfd: None, path }
}

const fn at(dirfd: u8, path: u8) -> PathArg {
    PathArg {
        dirfd: Some(dirfd),
        path,
    }
}

/// How an open names its flags.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OpenForm {
    /// `open(path, flags)`.
    Open,
    /// `creat(path)`: `O_CREAT | O_WRONLY | O_TRUNC`.
    Creat,
    /// `openat(dirfd, path, flags)`.
    Openat,
    /// `openat2(dirfd, path, how)`: the flags are the first word of `struct open_how`.
    Openat2,
}

/// How a socket call names its address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SockForm {
    /// `connect`, `bind`: address and length in registers 1 and 2.
    Addr,
    /// `sendto`: registers 4 and 5.
    SendTo,
    /// `sendmsg`: the `msghdr` in register 1 holds the address.
    Msg,
}

/// Where a call's arguments are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Op {
    Nothing,
    Open(OpenForm, PathArg),
    One(PathArg),
    Two(PathArg, PathArg),
    /// `getdents`: the directory is the fd in register 0.
    Fd0,
    Exec {
        dirfd: Option<u8>,
        path: u8,
        argv: Option<u8>,
        flags: Option<u8>,
    },
    Sock(SockForm),
    /// `clone`, `unshare`: the flags are register 0.
    Flags0,
    /// `mount`: the target is register 1.
    Mount,
    /// `open_by_handle_at`: there is no path to read.
    Unreadable,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Row {
    pub name: &'static str,
    pub kind: CallKind,
    pub x86_64: i32,
    pub aarch64: i32,
    pub cond: Cond,
    /// How the listener reads the call: only Linux has one.
    #[cfg(target_os = "linux")]
    pub op: Op,
}

const fn r(
    name: &'static str,
    kind: CallKind,
    x86_64: i32,
    aarch64: i32,
    cond: Cond,
    op: Op,
) -> Row {
    #[cfg(not(target_os = "linux"))]
    let _unused = op;
    Row {
        name,
        kind,
        x86_64,
        aarch64,
        cond,
        #[cfg(target_os = "linux")]
        op,
    }
}

use CallKind::{Change, Exec as KExec, List, Nesting, Open, Process, Socket, Stat, View};
use Cond::Always;

/// `io_uring_setup`: refused with `ENOSYS` by the recorder's filter.
pub(crate) const IO_URING_SETUP: u32 = 425;

/// `PR_SET_CHILD_SUBREAPER`.
pub(crate) const PR_SET_CHILD_SUBREAPER: u32 = 36;

pub(crate) static ROWS: &[Row] = &[
    // Open
    r(
        "open",
        Open,
        2,
        NONE,
        Always,
        Op::Open(OpenForm::Open, p(0)),
    ),
    r(
        "creat",
        Open,
        85,
        NONE,
        Always,
        Op::Open(OpenForm::Creat, p(0)),
    ),
    r(
        "openat",
        Open,
        257,
        56,
        Always,
        Op::Open(OpenForm::Openat, at(0, 1)),
    ),
    r(
        "openat2",
        Open,
        437,
        437,
        Always,
        Op::Open(OpenForm::Openat2, at(0, 1)),
    ),
    r("open_by_handle_at", Open, 304, 265, Always, Op::Unreadable),
    r(
        "name_to_handle_at",
        Open,
        303,
        264,
        Always,
        Op::One(at(0, 1)),
    ),
    // Stat
    r("stat", Stat, 4, NONE, Always, Op::One(p(0))),
    r("lstat", Stat, 6, NONE, Always, Op::One(p(0))),
    r(
        "newfstatat",
        Stat,
        262,
        79,
        Cond::EmptyPathIsFstat(3),
        Op::One(at(0, 1)),
    ),
    r(
        "statx",
        Stat,
        332,
        291,
        Cond::EmptyPathIsFstat(2),
        Op::One(at(0, 1)),
    ),
    r("statfs", Stat, 137, 43, Always, Op::One(p(0))),
    r("access", Stat, 21, NONE, Always, Op::One(p(0))),
    r("faccessat", Stat, 269, 48, Always, Op::One(at(0, 1))),
    r("faccessat2", Stat, 439, 439, Always, Op::One(at(0, 1))),
    r("readlink", Stat, 89, NONE, Always, Op::One(p(0))),
    r("readlinkat", Stat, 267, 78, Always, Op::One(at(0, 1))),
    // `chdir` into a folder that may be absent is an existence read; the newer path calls (kernel 6.13 and later) have the
    // same numbers on every architecture
    r("chdir", Stat, 80, 49, Always, Op::One(p(0))),
    r("getxattrat", Stat, 464, 464, Always, Op::One(at(0, 1))),
    r("listxattrat", Stat, 465, 465, Always, Op::One(at(0, 1))),
    r("file_getattr", Stat, 468, 468, Always, Op::One(at(0, 1))),
    r("setxattrat", Change, 463, 463, Always, Op::One(at(0, 1))),
    r("removexattrat", Change, 466, 466, Always, Op::One(at(0, 1))),
    r("file_setattr", Change, 469, 469, Always, Op::One(at(0, 1))),
    r("open_tree_attr", View, 467, 467, Always, Op::One(at(0, 1))),
    r("getxattr", Stat, 191, 8, Always, Op::One(p(0))),
    r("lgetxattr", Stat, 192, 9, Always, Op::One(p(0))),
    r("listxattr", Stat, 194, 11, Always, Op::One(p(0))),
    r("llistxattr", Stat, 195, 12, Always, Op::One(p(0))),
    r("inotify_add_watch", Stat, 254, 27, Always, Op::One(p(1))),
    // List
    r("getdents64", List, 217, 61, Always, Op::Fd0),
    r("getdents", List, 78, NONE, Always, Op::Fd0),
    // Exec
    r(
        "execve",
        KExec,
        59,
        221,
        Always,
        Op::Exec {
            dirfd: None,
            path: 0,
            argv: Some(1),
            flags: None,
        },
    ),
    r(
        "execveat",
        KExec,
        322,
        281,
        Always,
        Op::Exec {
            dirfd: Some(0),
            path: 1,
            argv: Some(2),
            flags: Some(4),
        },
    ),
    r(
        "uselib",
        KExec,
        134,
        NONE,
        Always,
        Op::Exec {
            dirfd: None,
            path: 0,
            argv: None,
            flags: None,
        },
    ),
    // Change
    r("mkdir", Change, 83, NONE, Always, Op::One(p(0))),
    r("mkdirat", Change, 258, 34, Always, Op::One(at(0, 1))),
    r("rmdir", Change, 84, NONE, Always, Op::One(p(0))),
    r("unlink", Change, 87, NONE, Always, Op::One(p(0))),
    r("unlinkat", Change, 263, 35, Always, Op::One(at(0, 1))),
    r("rename", Change, 82, NONE, Always, Op::Two(p(0), p(1))),
    r(
        "renameat",
        Change,
        264,
        38,
        Always,
        Op::Two(at(0, 1), at(2, 3)),
    ),
    r(
        "renameat2",
        Change,
        316,
        276,
        Always,
        Op::Two(at(0, 1), at(2, 3)),
    ),
    r("link", Change, 86, NONE, Always, Op::Two(p(0), p(1))),
    r(
        "linkat",
        Change,
        265,
        37,
        Always,
        Op::Two(at(0, 1), at(2, 3)),
    ),
    r("symlink", Change, 88, NONE, Always, Op::One(p(1))),
    r("symlinkat", Change, 266, 36, Always, Op::One(at(1, 2))),
    r("truncate", Change, 76, 45, Always, Op::One(p(0))),
    r("chmod", Change, 90, NONE, Always, Op::One(p(0))),
    r("fchmodat", Change, 268, 53, Always, Op::One(at(0, 1))),
    r("fchmodat2", Change, 452, 452, Always, Op::One(at(0, 1))),
    r("chown", Change, 92, NONE, Always, Op::One(p(0))),
    r("lchown", Change, 94, NONE, Always, Op::One(p(0))),
    r("fchownat", Change, 260, 54, Always, Op::One(at(0, 1))),
    r("utime", Change, 132, NONE, Always, Op::One(p(0))),
    r("utimes", Change, 235, NONE, Always, Op::One(p(0))),
    r("futimesat", Change, 261, NONE, Always, Op::One(at(0, 1))),
    r("utimensat", Change, 280, 88, Always, Op::One(at(0, 1))),
    r("mknod", Change, 133, NONE, Always, Op::One(p(0))),
    r("mknodat", Change, 259, 33, Always, Op::One(at(0, 1))),
    r("setxattr", Change, 188, 5, Always, Op::One(p(0))),
    r("lsetxattr", Change, 189, 6, Always, Op::One(p(0))),
    r("removexattr", Change, 197, 14, Always, Op::One(p(0))),
    r("lremovexattr", Change, 198, 15, Always, Op::One(p(0))),
    // Socket
    r("connect", Socket, 42, 203, Always, Op::Sock(SockForm::Addr)),
    r("bind", Socket, 49, 200, Always, Op::Sock(SockForm::Addr)),
    r(
        "sendto",
        Socket,
        44,
        206,
        Cond::SendtoAddr,
        Op::Sock(SockForm::SendTo),
    ),
    r("sendmsg", Socket, 46, 211, Always, Op::Sock(SockForm::Msg)),
    // View
    r("chroot", View, 161, 51, Always, Op::One(p(0))),
    r("pivot_root", View, 155, 41, Always, Op::One(p(0))),
    r("unshare", View, 272, 97, Always, Op::Flags0),
    r("setns", View, 308, 268, Always, Op::Nothing),
    r("mount", View, 165, 40, Always, Op::Mount),
    r("umount2", View, 166, 39, Always, Op::One(p(0))),
    r("open_tree", View, 428, 428, Always, Op::One(at(0, 1))),
    r("move_mount", View, 429, 429, Always, Op::Nothing),
    r("fsopen", View, 430, 430, Always, Op::Nothing),
    r("fspick", View, 433, 433, Always, Op::Nothing),
    r("mount_setattr", View, 442, 442, Always, Op::Nothing),
    // Process
    r("clone", Process, 56, 220, Cond::CloneNotThread, Op::Flags0),
    r("clone3", Process, 435, 435, Always, Op::Nothing),
    r("fork", Process, 57, NONE, Always, Op::Nothing),
    r("vfork", Process, 58, NONE, Always, Op::Nothing),
    r("exit", Process, 60, 93, Always, Op::Nothing),
    r("exit_group", Process, 231, 94, Always, Op::Nothing),
    r(
        "prctl",
        Process,
        157,
        167,
        Cond::PrctlSubreaper,
        Op::Nothing,
    ),
    // Nesting
    r(
        "seccomp",
        Nesting,
        317,
        277,
        Cond::SeccompListener,
        Op::Nothing,
    ),
];

impl Row {
    /// The call's number on `arch`, if it has one.
    pub(crate) fn nr(&self, arch: crate::Arch) -> Option<u32> {
        let n = match arch {
            crate::Arch::X86_64 => self.x86_64,
            crate::Arch::Aarch64 => self.aarch64,
        };
        u32::try_from(n).ok()
    }
}

/// The row of call number `nr` on `arch`.
pub(crate) fn row_of(arch: crate::Arch, nr: u32) -> Option<&'static Row> {
    ROWS.iter().find(|r| r.nr(arch) == Some(nr))
}

/// The row named `name` (tests name calls).
#[cfg(test)]
pub(crate) fn row_named(name: &str) -> Option<&'static Row> {
    ROWS.iter().find(|r| r.name == name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Arch;
    use std::collections::BTreeSet;

    /// F8: the path calls of the newer kernels, and `chdir`, are rows (numbers from the kernel's own table, the same on
    /// both architectures for the 4xx calls). The runners have kernel 7.3, which has every one of them.
    #[test]
    fn the_newer_path_calls_and_chdir_are_rows() {
        for (name, x86, arm, kind, arg) in [
            ("chdir", 80, 49, CallKind::Stat, Op::One(p(0))),
            ("setxattrat", 463, 463, Change, Op::One(at(0, 1))),
            ("getxattrat", 464, 464, Stat, Op::One(at(0, 1))),
            ("listxattrat", 465, 465, Stat, Op::One(at(0, 1))),
            ("removexattrat", 466, 466, Change, Op::One(at(0, 1))),
            ("open_tree_attr", 467, 467, View, Op::One(at(0, 1))),
            ("file_getattr", 468, 468, Stat, Op::One(at(0, 1))),
            ("file_setattr", 469, 469, Change, Op::One(at(0, 1))),
        ] {
            let r = row_named(name).unwrap_or_else(|| panic!("no row for {name}"));
            assert_eq!((r.x86_64, r.aarch64, r.kind), (x86, arm, kind), "{name}");
            assert_eq!(format!("{:?}", r.op), format!("{arg:?}"), "{name}");
        }
    }

    /// A number or a name twice would make the filter and the reader disagree.
    #[test]
    fn no_number_and_no_name_is_listed_twice() {
        for arch in [Arch::X86_64, Arch::Aarch64] {
            let mut seen = BTreeSet::new();
            for r in ROWS {
                if let Some(n) = r.nr(arch) {
                    assert!(seen.insert(n), "{} twice on {arch:?}", r.name);
                    assert_ne!(n, IO_URING_SETUP, "{}", r.name);
                }
            }
        }
        let names: BTreeSet<_> = ROWS.iter().map(|r| r.name).collect();
        assert_eq!(names.len(), ROWS.len());
    }

    /// The native numbers are libc's.
    #[cfg(target_arch = "x86_64")]
    #[test]
    fn native_numbers_are_libcs() {
        let want: &[(&str, libc::c_long)] = &[
            ("open", libc::SYS_open),
            ("openat", libc::SYS_openat),
            ("openat2", libc::SYS_openat2),
            ("newfstatat", libc::SYS_newfstatat),
            ("statx", libc::SYS_statx),
            ("getdents64", libc::SYS_getdents64),
            ("execve", libc::SYS_execve),
            ("execveat", libc::SYS_execveat),
            ("rename", libc::SYS_rename),
            ("renameat2", libc::SYS_renameat2),
            ("symlinkat", libc::SYS_symlinkat),
            ("connect", libc::SYS_connect),
            ("bind", libc::SYS_bind),
            ("sendto", libc::SYS_sendto),
            ("sendmsg", libc::SYS_sendmsg),
            ("unshare", libc::SYS_unshare),
            ("setns", libc::SYS_setns),
            ("mount", libc::SYS_mount),
            ("clone", libc::SYS_clone),
            ("clone3", libc::SYS_clone3),
            ("exit", libc::SYS_exit),
            ("exit_group", libc::SYS_exit_group),
            ("prctl", libc::SYS_prctl),
            ("seccomp", libc::SYS_seccomp),
            ("fchmodat2", libc::SYS_fchmodat2),
            ("faccessat2", libc::SYS_faccessat2),
            ("utimensat", libc::SYS_utimensat),
            ("inotify_add_watch", libc::SYS_inotify_add_watch),
            ("lgetxattr", libc::SYS_lgetxattr),
            ("name_to_handle_at", libc::SYS_name_to_handle_at),
            ("open_by_handle_at", libc::SYS_open_by_handle_at),
        ];
        for (name, nr) in want {
            let r = row_named(name).unwrap();
            assert_eq!(r.x86_64 as libc::c_long, *nr, "{name}");
        }
        assert_eq!(IO_URING_SETUP as libc::c_long, libc::SYS_io_uring_setup);
    }

    /// The native numbers are libc's.
    #[cfg(target_arch = "aarch64")]
    #[test]
    fn native_numbers_are_libcs() {
        let want: &[(&str, libc::c_long)] = &[
            ("openat", libc::SYS_openat),
            ("openat2", libc::SYS_openat2),
            ("newfstatat", libc::SYS_newfstatat),
            ("statx", libc::SYS_statx),
            ("getdents64", libc::SYS_getdents64),
            ("execve", libc::SYS_execve),
            ("execveat", libc::SYS_execveat),
            ("renameat", libc::SYS_renameat),
            ("renameat2", libc::SYS_renameat2),
            ("symlinkat", libc::SYS_symlinkat),
            ("connect", libc::SYS_connect),
            ("bind", libc::SYS_bind),
            ("sendto", libc::SYS_sendto),
            ("sendmsg", libc::SYS_sendmsg),
            ("unshare", libc::SYS_unshare),
            ("setns", libc::SYS_setns),
            ("mount", libc::SYS_mount),
            ("clone", libc::SYS_clone),
            ("clone3", libc::SYS_clone3),
            ("exit", libc::SYS_exit),
            ("exit_group", libc::SYS_exit_group),
            ("prctl", libc::SYS_prctl),
            ("seccomp", libc::SYS_seccomp),
            // libc 0.2.191 has no `SYS_fchmodat2` for aarch64 (audit R5): the kernel's number, the same on every
            // architecture (452)
            ("fchmodat2", 452),
            ("faccessat2", libc::SYS_faccessat2),
            ("utimensat", libc::SYS_utimensat),
            ("inotify_add_watch", libc::SYS_inotify_add_watch),
            ("lgetxattr", libc::SYS_lgetxattr),
            ("name_to_handle_at", libc::SYS_name_to_handle_at),
            ("open_by_handle_at", libc::SYS_open_by_handle_at),
        ];
        for (name, nr) in want {
            let r = row_named(name).unwrap();
            assert_eq!(r.aarch64 as libc::c_long, *nr, "{name}");
        }
        assert_eq!(IO_URING_SETUP as libc::c_long, libc::SYS_io_uring_setup);
    }
}
