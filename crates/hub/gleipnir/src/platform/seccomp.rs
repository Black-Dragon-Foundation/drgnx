//! The seccomp deny-list, compiled to BPF per architecture, and its install (Task 4).
//!
//! The compiling and installing code is gated `#[cfg(target_os = "linux")]` here, with an `Unsupported` stub
//! elsewhere (Android: no backend; apps get no user namespaces; fails closed). `seccompiler` is a Linux-only
//! dependency. The policy itself ([`rules`], [`DenyRule`], [`Arch`]) is plain data and builds everywhere.
//!
//! The filter allows by default and denies a fixed list (docs/develop/gleipnir.md, "seccomp"). No spec can turn it
//! off or change it.

use crate::landlock::Tier;
use std::fmt;

// The architecture, the instruction and the native architecture are njosn's: the one seccomp reader owns them, and the
// listener's filter and this deny-list are built from the same types.
pub use njosn::{Arch, SockFilter, native};

/// The number of the call `name` on `arch`, for the calls the policy names (and `getpid`).
pub fn syscall_nr(arch: Arch, name: &str) -> Option<u32> {
    // the two calls that only x86_64 has
    match (arch, name) {
        (Arch::X86_64, "fork") => return Some(57),
        (Arch::X86_64, "vfork") => return Some(58),
        _ => {}
    }
    let (_, x86_64, aarch64) = SYSCALLS.iter().find(|(n, _, _)| *n == name)?;
    Some(match arch {
        Arch::X86_64 => *x86_64,
        Arch::Aarch64 => *aarch64,
    })
}

/// `(name, x86_64, aarch64)`. Checked against seccompiler 0.5.0's generated tables (kernel 6.12), and the native
/// column against `libc::SYS_*` by a test. The table is per architecture, not taken from the host's libc, so both
/// filters compile (and their goldens run) on any Linux host. `open_tree_attr` (Linux 6.15) is newer than both
/// tables: 467 in the kernel's common table (`syscall_64.tbl`) and in `asm-generic/unistd.h`.
const SYSCALLS: &[(&str, u32, u32)] = &[
    ("add_key", 248, 217),
    ("bpf", 321, 280),
    ("clone", 56, 220),
    ("clone3", 435, 435),
    ("execve", 59, 221),
    ("execveat", 322, 281),
    ("fcntl", 72, 25),
    ("fsconfig", 431, 431),
    ("fsmount", 432, 432),
    ("fsopen", 430, 430),
    ("fspick", 433, 433),
    ("getpid", 39, 172),
    ("io_uring_enter", 426, 426),
    ("io_uring_register", 427, 427),
    ("io_uring_setup", 425, 425),
    ("ioctl", 16, 29),
    ("keyctl", 250, 219),
    ("kill", 62, 129),
    ("mount", 165, 40),
    ("mount_setattr", 442, 442),
    ("move_mount", 429, 429),
    ("mq_notify", 244, 184),
    ("open_tree", 428, 428),
    ("open_tree_attr", 467, 467),
    ("perf_event_open", 298, 241),
    ("pidfd_getfd", 438, 438),
    ("pidfd_send_signal", 424, 424),
    ("pivot_root", 155, 41),
    ("prctl", 157, 167),
    ("process_vm_readv", 310, 270),
    ("process_vm_writev", 311, 271),
    ("ptrace", 101, 117),
    ("request_key", 249, 218),
    ("rt_sigqueueinfo", 129, 138),
    ("rt_tgsigqueueinfo", 297, 240),
    ("sendmmsg", 307, 269),
    ("sendmsg", 46, 211),
    ("sendto", 44, 206),
    ("setns", 308, 268),
    ("setpgid", 109, 154),
    ("setsid", 112, 157),
    ("setsockopt", 54, 208),
    ("socket", 41, 198),
    ("tgkill", 234, 131),
    ("timer_create", 222, 107),
    ("tkill", 200, 130),
    ("umount2", 166, 39),
    ("unshare", 272, 97),
    ("userfaultfd", 323, 282),
];

/// Linux's errno values: the filter returns Linux's numbers, whatever host compiles it.
const EPERM: i32 = 1;
const ENOSYS: i32 = 38;

// `SECCOMP_RET_*`, for the hand-written prologue (Linux only, like `compile`; Android: no backend; fails closed).
#[cfg(target_os = "linux")]
const RET_ERRNO: u32 = 0x0005_0000;
#[cfg(target_os = "linux")]
const RET_KILL_PROCESS: u32 = 0x8000_0000;

/// A condition on one argument. Each compares the argument's **low 32 bits** only (a seccomp "Dword"): the kernel
/// reads `ioctl`'s request and `socket`'s domain, type and protocol as 32-bit ints, so `TIOCSTI | 1 << 32` is TIOCSTI
/// to the kernel and must be TIOCSTI to the filter too; `clone`'s `CLONE_NEW*` bits all sit in the low half, and
/// legacy `clone` ignores the high half.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ArgMatch {
    /// `args[index] as u32 == value`.
    Eq { index: u8, value: u32 },
    /// `args[index] as u32 != value`.
    Ne { index: u8, value: u32 },
    /// `args[index] as u32 & mask == mask`.
    MaskedEq { index: u8, mask: u32 },
    /// `args[index] as u32 & mask == value`.
    MaskedValue { index: u8, mask: u32, value: u32 },
}

/// One entry of the deny-list: `syscall` fails with `errno` (Linux's number) when every one of `args` holds; with no
/// `args`, always.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DenyRule {
    pub syscall: &'static str,
    pub errno: i32,
    pub args: Vec<ArgMatch>,
}

/// Why a filter could not be compiled or installed. Each one means the sandbox does not start (fail closed).
#[derive(Debug)]
pub enum SeccompError {
    /// Not Linux: there is no seccomp here.
    Unsupported,
    /// A rule names a call the table has no number for.
    UnknownSyscall { syscall: &'static str, arch: Arch },
    /// A rule this compiler cannot express: an errno other than EPERM with an argument condition, or an errno out of
    /// range.
    Unexpressible(DenyRule),
    /// seccompiler refused the filter.
    Compile(String),
    /// The program is longer than the kernel takes (`BPF_MAXINSNS`).
    TooLong(usize),
    /// The kernel refused the filter (`prctl` or `seccomp`).
    Install(String),
}

impl fmt::Display for SeccompError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported => write!(f, "seccomp is Linux only"),
            Self::UnknownSyscall { syscall, arch } => {
                write!(f, "no {arch:?} number for the call {syscall}")
            }
            Self::Unexpressible(rule) => write!(f, "the seccomp rule {rule:?} cannot be compiled"),
            Self::Compile(why) => write!(f, "the seccomp filter does not compile: {why}"),
            Self::TooLong(n) => write!(
                f,
                "the seccomp filter has {n} instructions, more than the kernel takes"
            ),
            Self::Install(why) => write!(f, "the seccomp filter cannot be installed: {why}"),
        }
    }
}

impl std::error::Error for SeccompError {}

/// Calls denied whatever their arguments, with EPERM.
const DENIED_ALWAYS: &[&str] = &[
    // process and keys
    "ptrace",
    "keyctl",
    "add_key",
    "request_key",
    "perf_event_open",
    "bpf",
    "userfaultfd",
    // another process's fds and memory (ptrace-mode checks only; refused like ptrace itself)
    "pidfd_getfd",
    "process_vm_readv",
    "process_vm_writev",
    // io_uring
    "io_uring_setup",
    "io_uring_enter",
    "io_uring_register",
    // namespaces and mounts, the old API and the new
    "unshare",
    "setns",
    "mount",
    "umount2",
    "pivot_root",
    "open_tree",
    "open_tree_attr",
    "move_mount",
    "fsopen",
    "fsconfig",
    "fsmount",
    "fspick",
    "mount_setattr",
];

/// `CLONE_NEWNS`, `NEWCGROUP`, `NEWUTS`, `NEWIPC`, `NEWUSER`, `NEWPID`, `NEWNET` (together `0x7E020000`): one
/// `MaskedEq` rule each, because seccompiler has no masked-not-equal comparison.
const CLONE_NEW: [u32; 7] = [
    0x0002_0000,
    0x0200_0000,
    0x0400_0000,
    0x0800_0000,
    0x1000_0000,
    0x2000_0000,
    0x4000_0000,
];

const TIOCSTI: u32 = 0x5412;
const TIOCLINUX: u32 = 0x541C;

/// The `ioctl` requests a program may make (GL-T5-1); any other fails with `EPERM`. The numbers are asm-generic, the
/// same on x86_64 and aarch64; the filter compares a request's low 32 bits, as the kernel reads it. `TIOCSTI` and
/// `TIOCLINUX` stay refused by their own rules above it.
///
/// "measured": seen from a program of the 2026-11-14 measurement (a ptrace tracer on x86_64 over shells, a pty session,
/// python's termios and pty, git, cargo/rustc, curl, coreutils, node's copyFile, spawn and setRawMode, the stock Claude
/// Code binary against ratatoskr-mock, the hub and the mock agent). Anything else carries the caller that needs it; a
/// request nobody here can name is not on the list, and is added when a real program shows it.
const IOCTL_ALLOWED: &[u32] = &[
    // terminal, measured: TCGETS2 (this glibc's isatty and tcgetattr), TCSETS2/TCSETSW2/TCSETSF2 (tcsetattr with
    // TCSANOW, TCSADRAIN, TCSAFLUSH: raw mode in python's tty, stty, node, Claude Code), window size, foreground
    // group, controlling tty, pty open (TIOCGPTN, TIOCSPTLCK, TIOCGPTPEER), TCSBRK, TCXONC, TCFLSH (tcdrain,
    // tcflow, tcflush), TIOCOUTQ
    0x802C_542A,
    0x402C_542B,
    0x402C_542C,
    0x402C_542D,
    0x5413,
    0x5414,
    0x540F,
    0x5410,
    0x540E,
    0x8004_5430,
    0x4004_5431,
    0x5441,
    0x5409,
    0x540A,
    0x540B,
    0x5411,
    // terminal, the older termios requests: musl's tcgetattr/tcsetattr, Go's x/sys/unix IoctlGetTermios and x/term,
    // busybox stty
    0x5401,
    0x5402,
    0x5403,
    0x5404,
    // any fd, measured: FIONREAD, FIONBIO (libuv, Bun, rustc), FIOCLEX (libuv, python)
    0x541B,
    0x5421,
    0x5451,
    // any fd: FIONCLEX, libuv's uv__cloexec_ioctl
    0x5450,
    // files, measured: FICLONE (node's copyFile with COPYFILE_FICLONE, Bun's copy)
    0x4004_9409,
    // files: FS_IOC_FIEMAP (coreutils cp's sparse-file extent scan), FS_IOC_GETFLAGS (e2fsprogs lsattr)
    0xC020_660B,
    0x8008_6601,
    // network, read-only: SIOCGIFINDEX and SIOCGIFNAME (glibc if_nametoindex and if_indextoname, which getaddrinfo
    // and curl's --interface use)
    0x8933,
    0x8910,
];
const AF_VSOCK: u32 = 40;

// The reduced tier's socket rules (Linux's numbers, whatever the host).
const AF_UNIX: u32 = 1;
const AF_INET: u32 = 2;
const AF_INET6: u32 = 10;
const AF_NETLINK: u32 = 16;
const SOCK_STREAM: u32 = 1;
/// `SOCK_TYPE_MASK`: the type's own bits, below `SOCK_NONBLOCK` and `SOCK_CLOEXEC`.
const SOCK_TYPE_MASK: u32 = 0xf;
const IPPROTO_TCP: u32 = 6;
/// `MSG_FASTOPEN`: the send carries the SYN, so the connect happens without `connect(2)`.
const MSG_FASTOPEN: u32 = 0x2000_0000;
/// The calls that take `MSG_FASTOPEN`, and the index of their flags argument.
const FASTOPEN_SENDS: [(&str, u8); 3] = [("sendto", 3), ("sendmsg", 2), ("sendmmsg", 3)];
/// `TCP_FASTOPEN_CONNECT`: the next `connect(2)` returns at once and the first write sends the SYN with its data.
const TCP_FASTOPEN_CONNECT: u32 = 30;

fn deny(syscall: &'static str, errno: i32, args: Vec<ArgMatch>) -> DenyRule {
    DenyRule {
        syscall,
        errno,
        args,
    }
}

/// The deny-list both Linux tiers install (design §5.11, library evaluation §7, plus the new mount API);
/// docs/develop/gleipnir.md says why each entry is on it. The reduced tier adds [`reduced_rules`].
pub fn rules() -> Vec<DenyRule> {
    let mut rules: Vec<DenyRule> = DENIED_ALWAYS
        .iter()
        .map(|&s| deny(s, EPERM, vec![]))
        .collect();
    for mask in CLONE_NEW {
        rules.push(deny(
            "clone",
            EPERM,
            vec![ArgMatch::MaskedEq { index: 0, mask }],
        ));
    }
    for value in [TIOCSTI, TIOCLINUX] {
        rules.push(deny("ioctl", EPERM, vec![ArgMatch::Eq { index: 1, value }]));
    }
    // everything but the allowlist: the request is none of its values
    rules.push(deny(
        "ioctl",
        EPERM,
        IOCTL_ALLOWED
            .iter()
            .map(|&value| ArgMatch::Ne { index: 1, value })
            .collect(),
    ));
    rules.push(deny(
        "socket",
        EPERM,
        vec![ArgMatch::Eq {
            index: 0,
            value: AF_VSOCK,
        }],
    ));
    // Its flags sit in a struct seccomp cannot read; on ENOSYS libc falls back to clone, which the rules above see.
    rules.push(deny("clone3", ENOSYS, vec![]));
    rules
}

/// What the reduced tier adds: it has no network namespace, and Landlock's network rules cover TCP only (the
/// manager's call on Task 8), so the only sockets that reach past the host are TCP ones, which Landlock holds to the
/// relay's ports:
/// - `socket(domain)` for any domain but `AF_UNIX`, `AF_INET`, `AF_INET6` and `AF_NETLINK` (no SMC, RDS, TIPC,
///   packet or other family whose connects Landlock does not see);
/// - `socket(AF_INET | AF_INET6, type)` unless `type & SOCK_TYPE_MASK == SOCK_STREAM` (no UDP, so no DNS around the
///   proxy, and no raw sockets); seccompiler has no masked not-equal, so one rule per other type value;
/// - `socket(AF_INET | AF_INET6, SOCK_STREAM, protocol)` unless the protocol is 0 or `IPPROTO_TCP` (SCTP and
///   MPTCP stream sockets are not TCP to Landlock, which then leaves their connects alone);
/// - `sendto`, `sendmsg` and `sendmmsg` with `MSG_FASTOPEN` in their flags (review S2): a TCP Fast Open send connects
///   without `connect(2)`, and a kernel without the fix "landlock: fix TCP Fast Open connection bypass" (7.2-rc4,
///   with no ABI bump, so ABI 9 does not tell) never asks Landlock about it. `TCP_FASTOPEN_CONNECT` goes through
///   `connect(2)`, which Landlock sees;
///
/// and, with no pid namespace or cgroup to end them, the program may not leave the process group the helper leads
/// (review S1): `setsid` and `setpgid` are refused, so every process it starts stays in the group that is killed
/// when the run ends. The helper's own `setsid` runs before the filter is installed.
pub fn reduced_rules() -> Vec<DenyRule> {
    let mut rules = vec![deny(
        "socket",
        EPERM,
        [AF_UNIX, AF_INET, AF_INET6, AF_NETLINK]
            .map(|value| ArgMatch::Ne { index: 0, value })
            .to_vec(),
    )];
    for domain in [AF_INET, AF_INET6] {
        let family = ArgMatch::Eq {
            index: 0,
            value: domain,
        };
        for value in (0..=SOCK_TYPE_MASK).filter(|&t| t != SOCK_STREAM) {
            let kind = ArgMatch::MaskedValue {
                index: 1,
                mask: SOCK_TYPE_MASK,
                value,
            };
            rules.push(deny("socket", EPERM, vec![family, kind]));
        }
        let not_tcp = [0, IPPROTO_TCP].map(|value| ArgMatch::Ne { index: 2, value });
        rules.push(deny("socket", EPERM, [&[family][..], &not_tcp].concat()));
    }
    rules.extend(fastopen_send_rules());
    for call in ["setsid", "setpgid"] {
        rules.push(deny(call, EPERM, vec![]));
    }
    rules
}

/// `sendto`, `sendmsg` and `sendmmsg` with `MSG_FASTOPEN` in their flags: EPERM.
fn fastopen_send_rules() -> Vec<DenyRule> {
    FASTOPEN_SENDS
        .iter()
        .map(|&(call, index)| {
            let fastopen = ArgMatch::MaskedEq {
                index,
                mask: MSG_FASTOPEN,
            };
            deny(call, EPERM, vec![fastopen])
        })
        .collect()
}

/// The flag of `clone` that makes a thread, not a process.
const CLONE_THREAD: u32 = 0x0001_0000;

/// What a process that loads a stranger's library puts on itself before the load: it starts no program and no process,
/// only threads. Then one process holds the library, and a stop of that process holds all of it. It is stacked on the
/// sandbox's own filter.
pub fn no_new_process_rules(arch: Arch) -> Vec<DenyRule> {
    let mut rules: Vec<DenyRule> = ["execve", "execveat"]
        .into_iter()
        .map(|s| deny(s, EPERM, vec![]))
        .collect();
    if arch == Arch::X86_64 {
        rules.extend(["fork", "vfork"].map(|s| deny(s, EPERM, vec![])));
    }
    rules.push(deny(
        "clone",
        EPERM,
        vec![ArgMatch::MaskedValue {
            index: 0,
            mask: CLONE_THREAD,
            value: 0,
        }],
    ));
    // its flags sit in a struct seccomp cannot read; on ENOSYS libc falls back to clone
    rules.push(deny("clone3", ENOSYS, vec![]));
    rules
}

/// `SIGCONT`, the same number on x86_64 and aarch64.
const SIGCONT: u32 = 18;
/// The `fcntl` command that names the signal of a descriptor's events.
const F_SETSIG: u32 = 10;
/// The `prctl` option that names the signal a process gets when its parent ends.
const PR_SET_PDEATHSIG: u32 = 1;
/// The `ioctl` requests that make a pseudo-terminal pair or take a controlling terminal.
const TIOCSPTLCK: u32 = 0x4004_5431;
const TIOCGPTPEER: u32 = 0x5441;
const TIOCSCTTY: u32 = 0x540E;
/// The calls that send a signal their arguments name, and the index of that argument.
const SIGNAL_SENDS: [(&str, u8); 6] = [
    ("kill", 1),
    ("tkill", 1),
    ("tgkill", 2),
    ("rt_sigqueueinfo", 1),
    ("rt_tgsigqueueinfo", 2),
    ("pidfd_send_signal", 1),
];

/// What keeps a process that was stopped from outside (`SIGSTOP`) from going on by itself: each way in which its own
/// code could have `SIGCONT` come to it, at once or later. Every other signal is sent as before (`abort` works).
///
/// - `kill`, `tkill`, `tgkill`, `rt_sigqueueinfo`, `rt_tgsigqueueinfo`, `pidfd_send_signal` with `SIGCONT`: a thread can send it while the stop is on its way, and the stop is gone;
/// - `timer_create` and `mq_notify`: the signal is in memory, which no filter reads, so no timer and no notice at all;
/// - `fcntl(F_SETSIG)`: a descriptor's events then send the signal it names (by the command: none is needed);
/// - `prctl(PR_SET_PDEATHSIG)`: a signal at the parent's end, and it would take away the end with the hub;
/// - `ioctl` with `TIOCSPTLCK`, `TIOCGPTPEER` or `TIOCSCTTY`: the hangup of a controlling terminal sends
///   `SIGCONT`, so no terminal is made and none is taken.
pub fn stays_stopped_rules() -> Vec<DenyRule> {
    let eq = |index, value| vec![ArgMatch::Eq { index, value }];
    let mut rules: Vec<DenyRule> = SIGNAL_SENDS
        .iter()
        .map(|&(call, index)| deny(call, EPERM, eq(index, SIGCONT)))
        .collect();
    rules.extend(["timer_create", "mq_notify"].map(|call| deny(call, EPERM, vec![])));
    rules.push(deny("fcntl", EPERM, eq(1, F_SETSIG)));
    rules.push(deny("prctl", EPERM, eq(0, PR_SET_PDEATHSIG)));
    rules.extend([TIOCSPTLCK, TIOCGPTPEER, TIOCSCTTY].map(|r| deny("ioctl", EPERM, eq(1, r))));
    rules
}

/// Puts [`no_new_process_rules`] and [`stays_stopped_rules`] on every thread of this process. Irreversible.
#[cfg(target_os = "linux")]
pub fn refuse_new_processes() -> Result<(), SeccompError> {
    let arch = native().ok_or(SeccompError::Unsupported)?;
    let rules = [no_new_process_rules(arch), stays_stopped_rules()].concat();
    install(&compile_rules(arch, rules)?)
}

/// The deny-list of `tier`: [`rules`], and for the reduced tier [`reduced_rules`] too.
pub fn rules_for(tier: Tier) -> Vec<DenyRule> {
    let mut all = rules();
    if tier == Tier::Reduced {
        all.extend(reduced_rules());
    }
    all
}

/// The browser host's own filter, stacked on the agent's on both tiers: [`rules`], plus TCP Fast Open both ways:
/// - the sends with `MSG_FASTOPEN` ([`reduced_rules`] has them too), which unfixed kernels never show Landlock's
///   `connect_tcp`;
/// - `setsockopt(fd, IPPROTO_TCP, TCP_FASTOPEN_CONNECT, …)`. Landlock sees that connect, so the reduced tier allows
///   it; refusing it here costs Chromium nothing and leaves no Fast Open path at all below the browser.
///
/// The full tier's agent filter has neither: its network namespace holds TCP to the relay ports, and the browser
/// layer narrows those further, so a Fast Open bypass there would reach the provider or the CDP relay.
pub fn browser_rules() -> Vec<DenyRule> {
    let mut all = rules();
    all.extend(fastopen_send_rules());
    all.push(deny(
        "setsockopt",
        EPERM,
        vec![
            ArgMatch::Eq {
                index: 1,
                value: IPPROTO_TCP,
            },
            ArgMatch::Eq {
                index: 2,
                value: TCP_FASTOPEN_CONNECT,
            },
        ],
    ));
    all
}

/// [`compile_for`] the full tier: the base deny-list alone.
#[cfg(target_os = "linux")]
pub fn compile(arch: Arch) -> Result<Vec<SockFilter>, SeccompError> {
    compile_for(arch, Tier::Full)
}

/// Compiles [`browser_rules`] for `arch`, as [`compile_for`] does a tier's list.
#[cfg(target_os = "linux")]
pub fn compile_browser(arch: Arch) -> Result<Vec<SockFilter>, SeccompError> {
    compile_rules(arch, browser_rules())
}

/// Compiles [`browser_rules`]: Unsupported off Linux (Android: no backend; apps get no user namespaces; fails
/// closed).
#[cfg(not(target_os = "linux"))]
pub fn compile_browser(_arch: Arch) -> Result<Vec<SockFilter>, SeccompError> {
    Err(SeccompError::Unsupported)
}

/// Compiles [`rules_for`] `tier` for `arch`: allow by default, the EPERM rules through seccompiler `=0.5.0` (whose own
/// architecture check kills a non-native audit arch), and in front of that a short hand-written prologue:
///
/// - x86_64: `ld arch; jeq AUDIT_ARCH_X86_64 ? next : skip two; ld nr; jset 0x40000000 ? next : skip one;
///   ret KILL_PROCESS`. A foreign arch and an x32 call (`AUDIT_ARCH_X86_64` with bit 30 set in the number, which a
///   deny-list keyed on x86_64 numbers would otherwise let through) both land on the kill.
/// - aarch64: `ld arch; jeq AUDIT_ARCH_AARCH64 ? skip one : next; ret KILL_PROCESS; ld nr`.
/// - then, for each rule with another errno (clone3's ENOSYS): `jeq nr ? next : skip one; ret ERRNO(errno)`.
///
/// No jump crosses from one part into the other: the prologue's jumps stay inside it, and seccompiler's program
/// follows it unchanged.
#[cfg(target_os = "linux")]
pub fn compile_for(arch: Arch, tier: Tier) -> Result<Vec<SockFilter>, SeccompError> {
    compile_rules(arch, rules_for(tier))
}

/// The compiler behind [`compile_for`] and [`compile_browser`], for any deny-list.
#[cfg(target_os = "linux")]
fn compile_rules(arch: Arch, rules: Vec<DenyRule>) -> Result<Vec<SockFilter>, SeccompError> {
    use seccompiler::{
        BpfProgram, SeccompAction, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition, SeccompFilter,
        SeccompRule, TargetArch,
    };
    use std::collections::BTreeMap;

    const LD_W_ABS: u16 = 0x20;
    const JEQ_K: u16 = 0x15;
    const JSET_K: u16 = 0x45;
    const RET_K: u16 = 0x06;
    const DATA_NR: u32 = 0;
    const DATA_ARCH: u32 = 4;
    const X32_SYSCALL_BIT: u32 = 0x4000_0000;
    const BPF_MAXINSNS: usize = 4096;
    let op = |code, k, jt, jf| SockFilter { code, jt, jf, k };

    let mut prog = match arch {
        Arch::X86_64 => vec![
            op(LD_W_ABS, DATA_ARCH, 0, 0),
            op(JEQ_K, arch.audit(), 0, 2),
            op(LD_W_ABS, DATA_NR, 0, 0),
            op(JSET_K, X32_SYSCALL_BIT, 0, 1),
            op(RET_K, RET_KILL_PROCESS, 0, 0),
        ],
        Arch::Aarch64 => vec![
            op(LD_W_ABS, DATA_ARCH, 0, 0),
            op(JEQ_K, arch.audit(), 1, 0),
            op(RET_K, RET_KILL_PROCESS, 0, 0),
            op(LD_W_ABS, DATA_NR, 0, 0),
        ],
    };

    // Per call: None = denied whatever the arguments; Some(rules) = denied when every condition of any one rule
    // holds. An unconditional entry wins over conditional ones for the same call (never narrows a denial).
    let mut eperm: BTreeMap<i64, Option<Vec<Vec<ArgMatch>>>> = BTreeMap::new();
    for rule in rules {
        let nr = syscall_nr(arch, rule.syscall).ok_or(SeccompError::UnknownSyscall {
            syscall: rule.syscall,
            arch,
        })?;
        match (rule.errno, rule.args.is_empty()) {
            (EPERM, true) => {
                eperm.insert(i64::from(nr), None);
            }
            (EPERM, false) => {
                if let Some(conjunctions) = eperm
                    .entry(i64::from(nr))
                    .or_insert_with(|| Some(Vec::new()))
                {
                    conjunctions.push(rule.args);
                }
            }
            (errno @ 1..=4095, true) => {
                prog.push(op(JEQ_K, nr, 0, 1));
                prog.push(op(RET_K, RET_ERRNO | errno as u32, 0, 0));
            }
            _ => return Err(SeccompError::Unexpressible(rule)),
        }
    }

    let compile_err = |e: seccompiler::BackendError| SeccompError::Compile(e.to_string());
    let condition = |arg: ArgMatch| {
        let (index, cmp, value) = match arg {
            ArgMatch::Eq { index, value } => (index, SeccompCmpOp::Eq, value),
            ArgMatch::Ne { index, value } => (index, SeccompCmpOp::Ne, value),
            ArgMatch::MaskedEq { index, mask } => {
                (index, SeccompCmpOp::MaskedEq(u64::from(mask)), mask)
            }
            ArgMatch::MaskedValue { index, mask, value } => {
                (index, SeccompCmpOp::MaskedEq(u64::from(mask)), value)
            }
        };
        SeccompCondition::new(index, SeccompCmpArgLen::Dword, cmp, u64::from(value))
            .map_err(compile_err)
    };
    let mut chains = BTreeMap::new();
    for (nr, conjunctions) in eperm {
        let chain = conjunctions
            .unwrap_or_default()
            .into_iter()
            .map(|args| {
                let conds = args
                    .into_iter()
                    .map(condition)
                    .collect::<Result<Vec<_>, _>>()?;
                SeccompRule::new(conds).map_err(compile_err)
            })
            .collect::<Result<Vec<_>, _>>()?;
        chains.insert(nr, chain);
    }
    let target = match arch {
        Arch::X86_64 => TargetArch::x86_64,
        Arch::Aarch64 => TargetArch::aarch64,
    };
    let filter = SeccompFilter::new(
        chains,
        SeccompAction::Allow,
        SeccompAction::Errno(EPERM as u32),
        target,
    )
    .map_err(compile_err)?;
    let body: BpfProgram = filter.try_into().map_err(compile_err)?;
    prog.extend(body.into_iter().map(|i| SockFilter {
        code: i.code,
        jt: i.jt,
        jf: i.jf,
        k: i.k,
    }));
    if prog.len() > BPF_MAXINSNS {
        return Err(SeccompError::TooLong(prog.len()));
    }
    Ok(prog)
}

/// Compiles [`rules`] for `arch`: Unsupported off Linux (Android: no backend; apps get no user namespaces; fails
/// closed).
#[cfg(not(target_os = "linux"))]
pub fn compile(arch: Arch) -> Result<Vec<SockFilter>, SeccompError> {
    compile_for(arch, Tier::Full)
}

/// Compiles [`rules_for`] `tier` for `arch`: Unsupported off Linux (Android: no backend; apps get no user
/// namespaces; fails closed).
#[cfg(not(target_os = "linux"))]
pub fn compile_for(_arch: Arch, _tier: Tier) -> Result<Vec<SockFilter>, SeccompError> {
    Err(SeccompError::Unsupported)
}

/// Installs `prog` on every thread of this process (`SECCOMP_FILTER_FLAG_TSYNC`). It sets `PR_SET_NO_NEW_PRIVS`
/// itself first (seccompiler does, before the `seccomp` call), as the inner helper also does, so no caller can
/// install without it. Irreversible: the filter stays on this process and every child it starts.
#[cfg(target_os = "linux")]
pub fn install(prog: &[SockFilter]) -> Result<(), SeccompError> {
    let bpf: seccompiler::BpfProgram = prog
        .iter()
        .map(|i| seccompiler::sock_filter {
            code: i.code,
            jt: i.jt,
            jf: i.jf,
            k: i.k,
        })
        .collect();
    seccompiler::apply_filter_all_threads(&bpf).map_err(|e| SeccompError::Install(e.to_string()))
}

/// Installs `prog`: Unsupported off Linux (Android: no backend; apps get no user namespaces; fails closed).
#[cfg(not(target_os = "linux"))]
pub fn install(_prog: &[SockFilter]) -> Result<(), SeccompError> {
    Err(SeccompError::Unsupported)
}

// The tests compile and install filters, which exist only on Linux (Android: no backend; fails closed).
#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    // Written out here, not taken from the module, so a slip in either is caught.
    const EPERM_: i32 = 1;
    const ENOSYS_: i32 = 38;
    const DENIED_ALWAYS: &[&str] = &[
        "ptrace",
        "keyctl",
        "add_key",
        "request_key",
        "perf_event_open",
        "bpf",
        "userfaultfd",
        "pidfd_getfd",
        "process_vm_readv",
        "process_vm_writev",
        "io_uring_setup",
        "io_uring_enter",
        "io_uring_register",
        "unshare",
        "setns",
        "mount",
        "umount2",
        "pivot_root",
        "open_tree",
        "open_tree_attr",
        "move_mount",
        "fsopen",
        "fsconfig",
        "fsmount",
        "fspick",
        "mount_setattr",
    ];
    // CLONE_NEWNS, NEWCGROUP, NEWUTS, NEWIPC, NEWUSER, NEWPID, NEWNET: together 0x7E020000.
    const CLONE_NEW: [u32; 7] = [
        0x0002_0000,
        0x0200_0000,
        0x0400_0000,
        0x0800_0000,
        0x1000_0000,
        0x2000_0000,
        0x4000_0000,
    ];
    const TIOCSTI: u64 = 0x5412;
    const TIOCLINUX: u64 = 0x541C;
    const AF_VSOCK: u64 = 40;
    const AUDIT_X86_64: u32 = 0xC000_003E;
    const AUDIT_AARCH64: u32 = 0xC000_00B7;
    const AUDIT_I386: u32 = 0x4000_0003;
    const AUDIT_ARM: u32 = 0x4000_0028;
    const X32_BIT: u32 = 0x4000_0000;
    const ARCHES: [Arch; 2] = [Arch::X86_64, Arch::Aarch64];

    fn nr(arch: Arch, name: &str) -> u32 {
        syscall_nr(arch, name).unwrap_or_else(|| panic!("no {arch:?} number for {name}"))
    }

    #[test]
    fn rules_are_the_design_set() {
        let mut want: Vec<DenyRule> = DENIED_ALWAYS
            .iter()
            .map(|&syscall| DenyRule {
                syscall,
                errno: EPERM_,
                args: vec![],
            })
            .collect();
        for mask in CLONE_NEW {
            let args = vec![ArgMatch::MaskedEq { index: 0, mask }];
            want.push(DenyRule {
                syscall: "clone",
                errno: EPERM_,
                args,
            });
        }
        for value in [0x5412, 0x541C] {
            let args = vec![ArgMatch::Eq { index: 1, value }];
            want.push(DenyRule {
                syscall: "ioctl",
                errno: EPERM_,
                args,
            });
        }
        // GL-T5-1: any other request fails with EPERM (written out here, not taken from IOCTL_ALLOWED)
        let allowed: [u32; 29] = [
            0x802C_542A,
            0x402C_542B,
            0x402C_542C,
            0x402C_542D,
            0x5413,
            0x5414,
            0x540F,
            0x5410,
            0x540E,
            0x8004_5430,
            0x4004_5431,
            0x5441,
            0x5409,
            0x540A,
            0x540B,
            0x5411, // terminal, measured
            0x5401,
            0x5402,
            0x5403,
            0x5404, // the older termios requests
            0x541B,
            0x5421,
            0x5451,
            0x5450, // any fd
            0x4004_9409,
            0xC020_660B,
            0x8008_6601, // files
            0x8933,
            0x8910, // network, read-only
        ];
        want.push(DenyRule {
            syscall: "ioctl",
            errno: EPERM_,
            args: allowed
                .iter()
                .map(|&value| ArgMatch::Ne { index: 1, value })
                .collect(),
        });
        let args = vec![ArgMatch::Eq {
            index: 0,
            value: 40,
        }];
        want.push(DenyRule {
            syscall: "socket",
            errno: EPERM_,
            args,
        });
        want.push(DenyRule {
            syscall: "clone3",
            errno: ENOSYS_,
            args: vec![],
        });
        assert_eq!(CLONE_NEW.iter().fold(0, |a, b| a | b), 0x7E02_0000);
        let mut got = rules();
        want.sort();
        got.sort();
        assert_eq!(got, want);
        assert_eq!(rules_for(Tier::Full), rules(), "the full tier adds nothing");
    }

    /// The reduced tier's rules, written out: the socket set (AF_UNIX 1, AF_INET 2, AF_INET6 10, AF_NETLINK 16; the
    /// type's own bits are `& 0xf`, SOCK_STREAM 1; IPPROTO_TCP 6), MSG_FASTOPEN (0x20000000) in the flags of sendto
    /// (arg 3), sendmsg (arg 2) and sendmmsg (arg 3), and setsid and setpgid always.
    #[test]
    fn reduced_rules_are_the_socket_fastopen_and_group_set() {
        let socket = |args: Vec<ArgMatch>| DenyRule {
            syscall: "socket",
            errno: EPERM_,
            args,
        };
        let ne = |index, value| ArgMatch::Ne { index, value };
        let mut want = vec![socket(vec![ne(0, 1), ne(0, 2), ne(0, 10), ne(0, 16)])];
        for domain in [2, 10] {
            let family = ArgMatch::Eq {
                index: 0,
                value: domain,
            };
            for value in [0, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15] {
                let kind = ArgMatch::MaskedValue {
                    index: 1,
                    mask: 0xf,
                    value,
                };
                want.push(socket(vec![family, kind]));
            }
            want.push(socket(vec![family, ne(2, 0), ne(2, 6)]));
        }
        for (syscall, index) in [("sendto", 3), ("sendmsg", 2), ("sendmmsg", 3)] {
            let args = vec![ArgMatch::MaskedEq {
                index,
                mask: 0x2000_0000,
            }];
            want.push(DenyRule {
                syscall,
                errno: EPERM_,
                args,
            });
        }
        for syscall in ["setsid", "setpgid"] {
            want.push(DenyRule {
                syscall,
                errno: EPERM_,
                args: vec![],
            });
        }
        let mut got = reduced_rules();
        want.sort();
        got.sort();
        assert_eq!(got, want);
        let mut all = rules();
        all.extend(want);
        all.sort();
        let mut reduced = rules_for(Tier::Reduced);
        reduced.sort();
        assert_eq!(reduced, all);
        assert_eq!(
            [
                libc::AF_UNIX,
                libc::AF_INET,
                libc::AF_INET6,
                libc::AF_NETLINK
            ],
            [1, 2, 10, 16]
        );
        assert_eq!((libc::SOCK_STREAM, libc::IPPROTO_TCP), (1, 6));
        assert_eq!(libc::MSG_FASTOPEN, 0x2000_0000);
    }

    #[test]
    fn constants_match_libc() {
        assert_eq!(EPERM, libc::EPERM);
        assert_eq!(ENOSYS, libc::ENOSYS);
        let clone_new = [
            libc::CLONE_NEWNS,
            libc::CLONE_NEWCGROUP,
            libc::CLONE_NEWUTS,
            libc::CLONE_NEWIPC,
            libc::CLONE_NEWUSER,
            libc::CLONE_NEWPID,
            libc::CLONE_NEWNET,
        ];
        assert_eq!(clone_new.map(|b| b as u32), CLONE_NEW);
        assert_eq!(libc::TIOCSTI, TIOCSTI);
        assert_eq!(libc::TIOCLINUX, TIOCLINUX);
        assert_eq!(libc::AF_VSOCK as u64, AF_VSOCK);
        assert_eq!(libc::TIOCSTI, u64::from(super::TIOCSTI));
        assert_eq!(libc::TIOCLINUX, u64::from(super::TIOCLINUX));
        assert_eq!(libc::AF_VSOCK as u32, super::AF_VSOCK);
        assert_eq!(0x7FFF_0000, libc::SECCOMP_RET_ALLOW); // the interpreter's Allow
        assert_eq!(RET_ERRNO, libc::SECCOMP_RET_ERRNO);
        assert_eq!(RET_KILL_PROCESS, libc::SECCOMP_RET_KILL_PROCESS);
    }

    /// The native table rows against libc's `SYS_*`; the other arch's were checked against seccompiler 0.5.0's
    /// generated tables (kernel 6.12) when written.
    #[test]
    fn syscall_numbers_match_libc() {
        let native = native().expect("tests run on x86_64 or aarch64 Linux");
        let libc_nrs = [
            ("add_key", libc::SYS_add_key),
            ("bpf", libc::SYS_bpf),
            ("clone", libc::SYS_clone),
            ("clone3", libc::SYS_clone3),
            ("execve", libc::SYS_execve),
            ("execveat", libc::SYS_execveat),
            ("fcntl", libc::SYS_fcntl),
            ("kill", libc::SYS_kill),
            ("mq_notify", libc::SYS_mq_notify),
            ("pidfd_send_signal", libc::SYS_pidfd_send_signal),
            ("prctl", libc::SYS_prctl),
            ("rt_sigqueueinfo", libc::SYS_rt_sigqueueinfo),
            ("rt_tgsigqueueinfo", libc::SYS_rt_tgsigqueueinfo),
            ("tgkill", libc::SYS_tgkill),
            ("timer_create", libc::SYS_timer_create),
            ("tkill", libc::SYS_tkill),
            ("fsconfig", libc::SYS_fsconfig),
            ("fsmount", libc::SYS_fsmount),
            ("fsopen", libc::SYS_fsopen),
            ("fspick", libc::SYS_fspick),
            ("io_uring_enter", libc::SYS_io_uring_enter),
            ("io_uring_register", libc::SYS_io_uring_register),
            ("io_uring_setup", libc::SYS_io_uring_setup),
            ("ioctl", libc::SYS_ioctl),
            ("keyctl", libc::SYS_keyctl),
            ("mount", libc::SYS_mount),
            ("mount_setattr", libc::SYS_mount_setattr),
            ("move_mount", libc::SYS_move_mount),
            ("open_tree", libc::SYS_open_tree),
            ("perf_event_open", libc::SYS_perf_event_open),
            ("pidfd_getfd", libc::SYS_pidfd_getfd),
            ("pivot_root", libc::SYS_pivot_root),
            ("process_vm_readv", libc::SYS_process_vm_readv),
            ("process_vm_writev", libc::SYS_process_vm_writev),
            ("ptrace", libc::SYS_ptrace),
            ("request_key", libc::SYS_request_key),
            ("sendmmsg", libc::SYS_sendmmsg),
            ("sendmsg", libc::SYS_sendmsg),
            ("sendto", libc::SYS_sendto),
            ("setns", libc::SYS_setns),
            ("setpgid", libc::SYS_setpgid),
            ("setsid", libc::SYS_setsid),
            ("setsockopt", libc::SYS_setsockopt),
            ("socket", libc::SYS_socket),
            ("umount2", libc::SYS_umount2),
            ("unshare", libc::SYS_unshare),
            ("userfaultfd", libc::SYS_userfaultfd),
            ("getpid", libc::SYS_getpid),
        ];
        for (name, want) in libc_nrs {
            assert_eq!(
                syscall_nr(native, name).map(i64::from),
                Some(want),
                "{name}"
            );
        }
        // libc 0.2.191 has no SYS_open_tree_attr for x86_64 or aarch64: the kernel's own tables say 467 for both.
        assert_eq!(syscall_nr(native, "open_tree_attr"), Some(467));
        assert_eq!(
            SYSCALLS.len(),
            libc_nrs.len() + 1,
            "every row is checked against libc or above"
        );
        for rule in rules_for(Tier::Reduced).into_iter().chain(browser_rules()) {
            assert!(
                syscall_nr(Arch::Aarch64, rule.syscall).is_some(),
                "{}",
                rule.syscall
            );
        }
    }

    // ---- the golden ----

    fn listing(prog: &[SockFilter]) -> Vec<String> {
        prog.iter()
            .map(|i| {
                let op = match i.code {
                    0x20 => "ld [k]",
                    0x54 => "and #k",
                    0x05 => "ja +k",
                    0x15 => "jeq #k",
                    0x25 => "jgt #k",
                    0x35 => "jge #k",
                    0x45 => "jset #k",
                    0x06 => "ret #k",
                    _ => "?",
                };
                format!("{:#06x} {:3} {:3} {:#010x}  {op}", i.code, i.jt, i.jf, i.k)
            })
            .collect()
    }

    #[test]
    fn bpf_golden_x86_64() {
        insta::assert_json_snapshot!(listing(&compile(Arch::X86_64).unwrap()));
    }

    #[test]
    fn bpf_golden_aarch64() {
        insta::assert_json_snapshot!(listing(&compile(Arch::Aarch64).unwrap()));
    }

    #[test]
    fn bpf_golden_x86_64_reduced() {
        insta::assert_json_snapshot!(listing(&compile_for(Arch::X86_64, Tier::Reduced).unwrap()));
    }

    #[test]
    fn bpf_golden_aarch64_reduced() {
        insta::assert_json_snapshot!(listing(&compile_for(Arch::Aarch64, Tier::Reduced).unwrap()));
    }

    #[test]
    fn bpf_golden_x86_64_browser() {
        insta::assert_json_snapshot!(listing(&compile_browser(Arch::X86_64).unwrap()));
    }

    #[test]
    fn bpf_golden_aarch64_browser() {
        insta::assert_json_snapshot!(listing(&compile_browser(Arch::Aarch64).unwrap()));
    }

    // ---- a classic-BPF interpreter over the compiled program (review B2) ----

    /// `struct seccomp_data`: nr, arch, instruction_pointer, args[6], as 32-bit little-endian words.
    #[derive(Clone, Copy, Debug)]
    struct Data {
        nr: u32,
        arch: u32,
        args: [u64; 6],
    }

    impl Data {
        fn call(arch: Arch, nr: u32, args: &[u64]) -> Self {
            let mut a = [0; 6];
            a[..args.len()].copy_from_slice(args);
            Data {
                nr,
                arch: arch.audit(),
                args: a,
            }
        }

        fn word(&self, k: u32) -> u32 {
            match k {
                0 => self.nr,
                4 => self.arch,
                8 | 12 => 0,
                16..=63 if k.is_multiple_of(4) => {
                    let arg = self.args[(k as usize - 16) / 8];
                    if k.is_multiple_of(8) {
                        arg as u32
                    } else {
                        (arg >> 32) as u32
                    }
                }
                _ => panic!("load at offset {k}"),
            }
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Act {
        Allow,
        Errno(i32),
        Kill,
    }

    fn run(prog: &[SockFilter], d: &Data) -> Act {
        let (mut pc, mut a) = (0usize, 0u32);
        loop {
            let i = prog
                .get(pc)
                .unwrap_or_else(|| panic!("fell off the program at {pc}"));
            pc += 1;
            match i.code {
                0x20 => a = d.word(i.k),
                0x54 => a &= i.k,
                0x05 => pc += i.k as usize,
                0x15 | 0x25 | 0x35 | 0x45 => {
                    let taken = match i.code {
                        0x15 => a == i.k,
                        0x25 => a > i.k,
                        0x35 => a >= i.k,
                        _ => a & i.k != 0,
                    };
                    pc += usize::from(if taken { i.jt } else { i.jf });
                }
                0x06 => {
                    return match i.k & 0xFFFF_0000 {
                        0x7FFF_0000 => Act::Allow,
                        0x0005_0000 => Act::Errno((i.k & 0xFFFF) as i32),
                        0x8000_0000 => Act::Kill,
                        other => panic!("return {other:#x} at {}", pc - 1),
                    };
                }
                code => panic!("opcode {code:#x} at {} is not in the interpreter", pc - 1),
            }
        }
    }

    #[test]
    fn bpf_interpreter_table() {
        let mut cases: Vec<(String, Arch, Data, Act)> = Vec::new();
        let mut add =
            |label: String, arch: Arch, d: Data, want: Act| cases.push((label, arch, d, want));
        let ones = [u64::MAX; 6];
        for arch in ARCHES {
            // Every number a call can have, with zero arguments: only the list is denied.
            for n in 0..1024 {
                let name = DENIED_ALWAYS.iter().copied().find(|s| nr(arch, s) == n);
                let want = match name {
                    Some(_) => Act::Errno(EPERM_),
                    None if n == nr(arch, "clone3") => Act::Errno(ENOSYS_),
                    // request 0 is on no allowlist
                    None if n == nr(arch, "ioctl") => Act::Errno(EPERM_),
                    None => Act::Allow,
                };
                add(
                    format!("nr {n} ({name:?})"),
                    arch,
                    Data::call(arch, n, &[]),
                    want,
                );
            }
            for &name in DENIED_ALWAYS {
                let d = Data::call(arch, nr(arch, name), &ones);
                add(format!("{name} all-ones args"), arch, d, Act::Errno(EPERM_));
            }
            let clone = nr(arch, "clone");
            for bit in CLONE_NEW {
                let label = format!("clone {bit:#x}");
                add(
                    label.clone(),
                    arch,
                    Data::call(arch, clone, &[u64::from(bit)]),
                    Act::Errno(EPERM_),
                );
                let with = u64::from(bit) | 0x11 | 0x003D_0F00;
                add(
                    label + " with thread flags",
                    arch,
                    Data::call(arch, clone, &[with]),
                    Act::Errno(EPERM_),
                );
                // Legacy clone reads only the low half of its flags, so the high half is not a namespace.
                let high = u64::from(bit) << 32;
                add(
                    format!("clone {high:#x}"),
                    arch,
                    Data::call(arch, clone, &[high]),
                    Act::Allow,
                );
            }
            add(
                "clone all seven".into(),
                arch,
                Data::call(arch, clone, &[0x7E02_0000]),
                Act::Errno(EPERM_),
            );
            add(
                "clone 0".into(),
                arch,
                Data::call(arch, clone, &[0]),
                Act::Allow,
            );
            add(
                "clone fork".into(),
                arch,
                Data::call(arch, clone, &[0x11]),
                Act::Allow,
            );
            add(
                "clone thread".into(),
                arch,
                Data::call(arch, clone, &[0x003D_0F00]),
                Act::Allow,
            );
            let ioctl = nr(arch, "ioctl");
            for (req, want) in [
                (TIOCSTI, Act::Errno(EPERM_)),
                (TIOCSTI | 1 << 32, Act::Errno(EPERM_)),
                (TIOCSTI | 0xFFFF_FFFF << 32, Act::Errno(EPERM_)),
                (TIOCLINUX, Act::Errno(EPERM_)),
                (TIOCLINUX | 1 << 32, Act::Errno(EPERM_)),
                (0x5401, Act::Allow),
                (0x5413, Act::Allow),
                (0x541B, Act::Allow),
            ] {
                add(
                    format!("ioctl {req:#x}"),
                    arch,
                    Data::call(arch, ioctl, &[0, req]),
                    want,
                );
            }
            add(
                "ioctl TIOCSTI as the fd, request 0".into(),
                arch,
                Data::call(arch, ioctl, &[TIOCSTI, 0]),
                Act::Errno(EPERM_),
            );
            let socket = nr(arch, "socket");
            for (domain, want) in [
                (AF_VSOCK, Act::Errno(EPERM_)),
                (AF_VSOCK | 1 << 32, Act::Errno(EPERM_)),
                (1, Act::Allow),
                (2, Act::Allow),
                (10, Act::Allow),
                (16, Act::Allow),
            ] {
                add(
                    format!("socket {domain:#x}"),
                    arch,
                    Data::call(arch, socket, &[domain, 1]),
                    want,
                );
            }
            let clone3 = nr(arch, "clone3");
            add(
                "clone3 any args".into(),
                arch,
                Data::call(arch, clone3, &ones),
                Act::Errno(ENOSYS_),
            );
            // A foreign audit arch is killed, whatever the call.
            let other = match arch {
                Arch::X86_64 => AUDIT_AARCH64,
                Arch::Aarch64 => AUDIT_X86_64,
            };
            for foreign in [other, AUDIT_I386, AUDIT_ARM, 0] {
                for n in [0, nr(arch, "getpid"), clone3, nr(arch, "ptrace")] {
                    let d = Data {
                        arch: foreign,
                        ..Data::call(arch, n, &[])
                    };
                    add(format!("arch {foreign:#x} nr {n}"), arch, d, Act::Kill);
                }
            }
            add(
                "getpid".into(),
                arch,
                Data::call(arch, nr(arch, "getpid"), &[]),
                Act::Allow,
            );
        }
        // x32: AUDIT_ARCH_X86_64 with bit 30 set in the number is killed, every number.
        for n in 0..1024 {
            let d = Data::call(Arch::X86_64, n | X32_BIT, &[]);
            add(format!("x32 nr {n}"), Arch::X86_64, d, Act::Kill);
        }

        let mut progs = std::collections::HashMap::new();
        for arch in ARCHES {
            progs.insert(arch, compile(arch).expect("compiles"));
        }
        let wrong: Vec<String> = cases
            .iter()
            .filter_map(|(label, arch, d, want)| {
                let got = run(&progs[arch], d);
                (got != *want).then(|| format!("{arch:?} {label}: got {got:?}, want {want:?}"))
            })
            .collect();
        assert!(
            wrong.is_empty(),
            "{} of {} cases wrong:\n{}",
            wrong.len(),
            cases.len(),
            wrong.join("\n")
        );
    }

    #[test]
    fn ioctl_compares_low_32_bits() {
        let ioctls: Vec<_> = rules()
            .into_iter()
            .filter(|r| r.syscall == "ioctl")
            .collect();
        assert_eq!(
            ioctls.len(),
            3,
            "TIOCSTI, TIOCLINUX, and everything off the allowlist"
        );
        for arch in ARCHES {
            let prog = compile(arch).unwrap();
            let ioctl = nr(arch, "ioctl");
            for req in [TIOCSTI, TIOCLINUX] {
                for high in [0, 1, 0xFFFF_FFFF] {
                    let d = Data::call(arch, ioctl, &[3, req | high << 32]);
                    assert_eq!(
                        run(&prog, &d),
                        Act::Errno(EPERM_),
                        "{arch:?} {req:#x} high {high:#x}"
                    );
                }
            }
        }
    }

    /// GL-T5-1: an ioctl request off the allowlist fails with EPERM, whatever the high half; the terminal, pty, fd and
    /// file requests that terminals and common tools use are allowed.
    /// The requests the list names by libc's constants are those constants (the numbers are asm-generic).
    #[test]
    fn ioctl_allowlist_matches_libc() {
        for (name, v) in [
            ("TCGETS", libc::TCGETS),
            ("TCSETS", libc::TCSETS),
            ("TCSETSW", libc::TCSETSW),
            ("TCSETSF", libc::TCSETSF),
            ("TIOCGWINSZ", libc::TIOCGWINSZ),
            ("TIOCSWINSZ", libc::TIOCSWINSZ),
            ("TIOCGPGRP", libc::TIOCGPGRP),
            ("TIOCSPGRP", libc::TIOCSPGRP),
            ("TIOCSCTTY", libc::TIOCSCTTY),
            ("TIOCOUTQ", libc::TIOCOUTQ),
            ("TCSBRK", libc::TCSBRK),
            ("TCXONC", libc::TCXONC),
            ("TCFLSH", libc::TCFLSH),
            ("FIONREAD", libc::FIONREAD),
            ("FIONBIO", libc::FIONBIO),
            ("FIOCLEX", libc::FIOCLEX),
            ("FIONCLEX", libc::FIONCLEX),
            ("SIOCGIFINDEX", libc::SIOCGIFINDEX as _),
            ("SIOCGIFNAME", libc::SIOCGIFNAME as _),
        ] {
            assert!(
                IOCTL_ALLOWED.contains(&(v as u32)),
                "{name} {v:#x} is on the list"
            );
        }
        for (name, v) in [
            ("TIOCSTI", libc::TIOCSTI),
            ("TIOCLINUX", libc::TIOCLINUX),
            ("TIOCCONS", libc::TIOCCONS),
        ] {
            assert!(!IOCTL_ALLOWED.contains(&(v as u32)), "{name} is not");
        }
        let mut seen = std::collections::HashSet::new();
        assert!(
            IOCTL_ALLOWED.iter().all(|r| seen.insert(r)),
            "no request twice"
        );
    }

    #[test]
    fn ioctl_is_an_allowlist() {
        for arch in ARCHES {
            let prog = compile(arch).unwrap();
            let ioctl = nr(arch, "ioctl");
            let at = |req: u64| run(&prog, &Data::call(arch, ioctl, &[3, req]));
            // refused: the two always-refused, a console redirect, line discipline, a SCSI generic, a block device,
            // a loop device, KVM, DRM, a tun device, an interface setter, an unknown number
            for req in [
                0x5412u64,
                0x8912, // SIOCGIFCONF and the other interface queries, until a program needs one
                0x5429, // TIOCGSID
                0x5420, // TIOCPKT
                0x5452, // FIOASYNC
                0x4020_940D, // FICLONERANGE
                0x541C,
                0x541D,
                0x5423,
                0x2285,
                0x125D,
                0x4C00,
                0xAE01,
                0x6440,
                0x4004_54CA,
                0x8914,
                0xDEAD_BEEF,
            ] {
                for high in [0u64, 1, 0xFFFF_FFFF] {
                    assert_eq!(
                        at(req | high << 32),
                        Act::Errno(EPERM_),
                        "{arch:?} {req:#x} high {high:#x}"
                    );
                }
            }
            // allowed, also with the high half set (the kernel reads a 32-bit request)
            for req in [
                0x5401u64,
                0x5402,
                0x5413,
                0x5414,
                0x540E,
                0x541B,
                0x5421,
                0x5451,
                0x802C_542A,
                0x402C_542B,
                0x8004_5430,
                0x4004_5431,
                0x5441,
                0x8933,
            ] {
                assert_eq!(at(req), Act::Allow, "{arch:?} {req:#x}");
                assert_eq!(at(req | 1 << 32), Act::Allow, "{arch:?} {req:#x} high");
            }
        }
    }

    /// Catches: a way for a stopped process to go on by itself that the filter lets through, or another signal that
    /// it refuses.
    #[test]
    fn a_stopped_process_cannot_have_sigcont_sent() {
        assert_eq!(
            (SIGCONT, F_SETSIG, PR_SET_PDEATHSIG),
            (libc::SIGCONT as u32, 10, libc::PR_SET_PDEATHSIG as u32)
        );
        assert_eq!(TIOCSCTTY, libc::TIOCSCTTY as u32);
        for arch in ARCHES {
            let prog = compile_rules(arch, stays_stopped_rules()).unwrap();
            let at = |call: &str, args: &[u64]| run(&prog, &Data::call(arch, nr(arch, call), args));
            let refused = Act::Errno(EPERM_);
            for (call, index) in SIGNAL_SENDS {
                let mut args = [1_u64; 4];
                args[usize::from(index)] = u64::from(SIGCONT) | 1 << 32;
                assert_eq!(at(call, &args), refused, "{arch:?} {call}");
                args[usize::from(index)] = libc::SIGABRT as u64;
                assert_eq!(at(call, &args), Act::Allow, "{arch:?} {call}");
            }
            for call in ["timer_create", "mq_notify"] {
                assert_eq!(at(call, &[0, 0, 0]), refused, "{arch:?} {call}");
            }
            assert_eq!(at("fcntl", &[0, 10, 18]), refused);
            assert_eq!(at("fcntl", &[0, 3, 0]), Act::Allow);
            assert_eq!(at("prctl", &[1, 18]), refused);
            assert_eq!(at("prctl", &[15, 0]), Act::Allow);
            assert_eq!(at("ioctl", &[0, u64::from(TIOCSPTLCK)]), refused);
            assert_eq!(at("ioctl", &[0, 0x5401]), Act::Allow);
        }
    }

    #[test]
    fn clone3_is_enosys() {
        let rule = rules()
            .into_iter()
            .find(|r| r.syscall == "clone3")
            .expect("clone3 is in the list");
        assert_eq!((rule.errno, rule.args.is_empty()), (ENOSYS_, true));
        for arch in ARCHES {
            let prog = compile(arch).unwrap();
            let d = Data::call(arch, nr(arch, "clone3"), &[0, 0]);
            assert_eq!(run(&prog, &d), Act::Errno(ENOSYS_), "{arch:?}");
        }
    }

    /// The reduced tier's socket rules over every domain, type and protocol edge: only `AF_UNIX`, `AF_NETLINK`, and
    /// TCP stream sockets of `AF_INET`/`AF_INET6` are made (with any `SOCK_NONBLOCK`/`SOCK_CLOEXEC` flags, and
    /// whatever sits in the arguments' high halves, which the kernel ignores). The full tier refuses only vsock.
    #[test]
    fn reduced_socket_table() {
        const FLAGS: [u64; 3] = [0, 0x0008_0800, 0xFFFF_FFFF_0000_0000];
        let domains: [u64; 12] = [0, 1, 2, 10, 16, 17, 38, 40, 43, 2 | 1 << 32, 1 << 32, 41];
        let protocols: [u64; 7] = [0, 6, 17, 132, 262, 6 | 1 << 32, 1 << 32];
        let mut wrong = Vec::new();
        let mut cases = 0;
        for arch in ARCHES {
            let full = compile(arch).unwrap();
            let reduced = compile_for(arch, Tier::Reduced).unwrap();
            let socket = nr(arch, "socket");
            for &domain in &domains {
                for kind in 0..16u64 {
                    for flags in FLAGS {
                        for &proto in &protocols {
                            let d = Data::call(arch, socket, &[domain, kind | flags, proto]);
                            let (dom, ty, pr) = (domain as u32, kind as u32, proto as u32);
                            let inet = dom == 2 || dom == 10;
                            let made = matches!(dom, 1 | 16)
                                || (inet && ty == 1 && pr == 0)
                                || (inet && ty == 1 && pr == 6);
                            let want_reduced = if made { Act::Allow } else { Act::Errno(EPERM_) };
                            let want_full = if dom == 40 {
                                Act::Errno(EPERM_)
                            } else {
                                Act::Allow
                            };
                            for (tier, prog, want) in [
                                ("reduced", &reduced, want_reduced),
                                ("full", &full, want_full),
                            ] {
                                cases += 1;
                                let got = run(prog, &d);
                                if got != want {
                                    wrong.push(format!(
                                        "{arch:?} {tier} socket({domain:#x}, {:#x}, {proto:#x}): got {got:?}, want {want:?}",
                                        kind | flags
                                    ));
                                }
                            }
                        }
                    }
                }
            }
        }
        assert!(
            wrong.is_empty(),
            "{} of {cases} cases wrong:\n{}",
            wrong.len(),
            wrong.join("\n")
        );
    }

    /// The reduced tier's process-group and Fast Open rules: `setsid` and `setpgid` refused whatever their arguments;
    /// `sendto`/`sendmmsg` (flags at arg 3) and `sendmsg` (arg 2) refused exactly when the flags' low 32 bits hold
    /// MSG_FASTOPEN (0x20000000; the kernel reads the flags as an int), whatever the other flags and the other
    /// arguments. The full tier allows all of them (its pid namespace ends every process, and its network namespace
    /// holds TCP to the relay).
    #[test]
    fn reduced_group_and_fastopen_table() {
        const TFO: u64 = 0x2000_0000;
        let flag_cases: [(u64, bool); 9] = [
            (0, false),
            (TFO, true),
            (TFO | 0x4000, true),        // MSG_NOSIGNAL too
            (TFO | 0x40, true),          // MSG_DONTWAIT too
            (TFO | 1 << 32, true),       // high half ignored
            (0xFFFF_FFFF, true),         // every flag
            (0xDFFF_FFFF, false),        // every flag but Fast Open
            (TFO << 32 | 0x4000, false), // Fast Open only in the high half
            (!TFO, false),               // everything else
        ];
        let mut wrong = Vec::new();
        let mut cases = 0;
        for arch in ARCHES {
            let full = compile(arch).unwrap();
            let reduced = compile_for(arch, Tier::Reduced).unwrap();
            let mut check = |label: String, d: Data, want_reduced: Act| {
                for (tier, prog, want) in [
                    ("reduced", &reduced, want_reduced),
                    ("full", &full, Act::Allow),
                ] {
                    cases += 1;
                    let got = run(prog, &d);
                    if got != want {
                        wrong.push(format!(
                            "{arch:?} {tier} {label}: got {got:?}, want {want:?}"
                        ));
                    }
                }
            };
            for name in ["setsid", "setpgid"] {
                for args in [&[][..], &[0, 0], &[u64::MAX; 6]] {
                    let d = Data::call(arch, nr(arch, name), args);
                    check(format!("{name} {args:?}"), d, Act::Errno(EPERM_));
                }
            }
            for (name, index) in [("sendto", 3), ("sendmsg", 2), ("sendmmsg", 3)] {
                for (flags, refused) in flag_cases {
                    let mut args = [3, 0x1000, 3, 0, 0x2000, 16];
                    args[index] = flags;
                    let want = if refused {
                        Act::Errno(EPERM_)
                    } else {
                        Act::Allow
                    };
                    let d = Data::call(arch, nr(arch, name), &args);
                    check(format!("{name} flags {flags:#x}"), d, want);
                }
                // MSG_FASTOPEN in any other argument (a length, an address) is not a flag.
                for other in (0..6).filter(|&i| i != index) {
                    let mut args = [0; 6];
                    args[other] = TFO;
                    let d = Data::call(arch, nr(arch, name), &args);
                    check(format!("{name} arg {other} = TFO"), d, Act::Allow);
                }
            }
        }
        assert!(
            wrong.is_empty(),
            "{} of {cases} cases wrong:\n{}",
            wrong.len(),
            wrong.join("\n")
        );
    }

    /// Apart from its own rules (`socket`, `setsid`, `setpgid` and the Fast Open sends), the reduced program answers
    /// every call exactly as the full one does (every number, with zero and all-ones arguments, and the x32 and
    /// foreign-arch kills).
    #[test]
    fn reduced_differs_from_full_only_on_its_rules() {
        for arch in ARCHES {
            let full = compile(arch).unwrap();
            let reduced = compile_for(arch, Tier::Reduced).unwrap();
            let own: Vec<u32> = [
                "socket", "setsid", "setpgid", "sendto", "sendmsg", "sendmmsg",
            ]
            .iter()
            .map(|s| nr(arch, s))
            .collect();
            for n in (0..1024).filter(|n| !own.contains(n)) {
                for args in [[0; 6], [u64::MAX; 6]] {
                    let d = Data::call(arch, n, &args);
                    assert_eq!(run(&full, &d), run(&reduced, &d), "{arch:?} nr {n}");
                }
                let foreign = Data {
                    arch: AUDIT_I386,
                    ..Data::call(arch, n, &[])
                };
                assert_eq!(run(&reduced, &foreign), Act::Kill, "{arch:?} i386 {n}");
            }
        }
        let x32 = Data::call(Arch::X86_64, nr(Arch::X86_64, "socket") | X32_BIT, &[2, 1]);
        let reduced = compile_for(Arch::X86_64, Tier::Reduced).unwrap();
        assert_eq!(run(&reduced, &x32), Act::Kill);
    }

    /// The browser host's filter refuses TCP Fast Open both ways: the three sends with MSG_FASTOPEN (0x20000000) in
    /// their flags (as the reduced tier does), and `setsockopt(fd, IPPROTO_TCP = 6, TCP_FASTOPEN_CONNECT = 30, …)`,
    /// comparing the low 32 bits only. Every other call it answers as the full tier's filter does.
    #[test]
    fn browser_rules_refuse_fastopen_both_ways() {
        const TFO: u64 = 0x2000_0000;
        let mut want = rules();
        for (syscall, index) in [("sendto", 3), ("sendmsg", 2), ("sendmmsg", 3)] {
            let args = vec![ArgMatch::MaskedEq {
                index,
                mask: 0x2000_0000,
            }];
            want.push(DenyRule {
                syscall,
                errno: EPERM_,
                args,
            });
        }
        want.push(DenyRule {
            syscall: "setsockopt",
            errno: EPERM_,
            args: vec![
                ArgMatch::Eq { index: 1, value: 6 },
                ArgMatch::Eq {
                    index: 2,
                    value: 30,
                },
            ],
        });
        let mut got = browser_rules();
        want.sort();
        got.sort();
        assert_eq!(got, want);
        assert_eq!(libc::TCP_FASTOPEN_CONNECT, 30);
        let mut wrong = Vec::new();
        for arch in ARCHES {
            let full = compile(arch).unwrap();
            let browser = compile_browser(arch).unwrap();
            let mut check = |label: String, d: Data, want: Act| {
                let got = run(&browser, &d);
                if got != want {
                    wrong.push(format!("{arch:?} {label}: got {got:?}, want {want:?}"));
                }
            };
            for (name, index) in [("sendto", 3), ("sendmsg", 2), ("sendmmsg", 3)] {
                for (flags, refused) in [
                    (0, false),
                    (TFO, true),
                    (TFO | 0x4000, true),
                    (TFO | 1 << 32, true),
                    (0xDFFF_FFFF, false),
                    (TFO << 32, false),
                ] {
                    let mut args = [3, 0x1000, 3, 0, 0x2000, 16];
                    args[index] = flags;
                    let want = if refused {
                        Act::Errno(EPERM_)
                    } else {
                        Act::Allow
                    };
                    let d = Data::call(arch, nr(arch, name), &args);
                    check(format!("{name} flags {flags:#x}"), d, want);
                }
            }
            let setsockopt = nr(arch, "setsockopt");
            for (level, opt, want) in [
                (6, 30, Act::Errno(EPERM_)),
                (6 | 1 << 32, 30 | 1 << 32, Act::Errno(EPERM_)),
                (6, 23, Act::Allow),  // TCP_FASTOPEN (the server side)
                (6, 1, Act::Allow),   // TCP_NODELAY
                (1, 30, Act::Allow),  // SOL_SOCKET, SO_PASSSEC: not TCP's option
                (41, 30, Act::Allow), // IPPROTO_IPV6
            ] {
                let d = Data::call(arch, setsockopt, &[3, level, opt, 0x1000, 4]);
                check(format!("setsockopt({level:#x}, {opt:#x})"), d, want);
            }
            let own: Vec<u32> = ["sendto", "sendmsg", "sendmmsg", "setsockopt"]
                .iter()
                .map(|s| nr(arch, s))
                .collect();
            for n in (0..1024).filter(|n| !own.contains(n)) {
                for args in [[0; 6], [u64::MAX; 6]] {
                    let d = Data::call(arch, n, &args);
                    assert_eq!(run(&full, &d), run(&browser, &d), "{arch:?} nr {n}");
                }
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    /// Every session, on both tiers, and the browser host refuse `pidfd_getfd`, `process_vm_readv` and
    /// `process_vm_writev` (EPERM): a process's fds and memory are reached without ptrace(2) through them. Every
    /// filter still compiles for both arches and fits the kernel's 4096 instructions.
    #[test]
    fn every_session_refuses_fd_and_memory_theft() {
        let theft = ["pidfd_getfd", "process_vm_readv", "process_vm_writev"];
        for list in [rules(), rules_for(Tier::Reduced), browser_rules()] {
            for name in theft {
                assert!(
                    list.iter()
                        .any(|r| r.syscall == name && r.errno == EPERM_ && r.args.is_empty()),
                    "{name}"
                );
            }
        }
        for arch in ARCHES {
            for (label, prog) in [
                ("full", compile(arch).unwrap()),
                ("reduced", compile_for(arch, Tier::Reduced).unwrap()),
                ("browser", compile_browser(arch).unwrap()),
            ] {
                assert!(prog.len() <= 4096, "{arch:?} {label}: {}", prog.len());
                for name in theft {
                    for args in [[0; 6], [u64::MAX; 6]] {
                        let d = Data::call(arch, nr(arch, name), &args);
                        assert_eq!(
                            run(&prog, &d),
                            Act::Errno(EPERM_),
                            "{arch:?} {label} {name}"
                        );
                    }
                }
            }
        }
    }

    // ---- the real install, in a child process per case ----
    //
    // `installed_filter_denies` re-runs this test binary once per case, selecting only `seccomp_case_child`, with
    // the case's name in GLEIPNIR_SECCOMP_CASE. That child forks twice: once without the filter (the control) and
    // once with it, so neither the test process nor the child is ever filtered, and each forked process is
    // single-threaded (unshare(CLONE_NEWUSER) needs that). Only calls whose unfiltered result differs from the
    // filtered one are used (review B2); a case whose control does not give its unfiltered result (a container's own
    // filter, a kernel without vsock …) is skipped with that reason.

    const CASE_ENV: &str = "GLEIPNIR_SECCOMP_CASE";
    const SKIP: i32 = 77;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Outcome {
        Ok,
        Errno(i32),
        Killed(i32),
        Setup(i32),
    }

    struct Case {
        name: &'static str,
        unfiltered: &'static [Outcome],
        filtered: Outcome,
    }

    const CASES: &[Case] = &[
        // A process that may start no process: threads still start.
        Case {
            name: "alone-fork",
            unfiltered: &[Outcome::Ok],
            filtered: Outcome::Errno(EPERM_),
        },
        Case {
            name: "alone-clone3",
            unfiltered: &[Outcome::Errno(libc::EINVAL)],
            filtered: Outcome::Errno(ENOSYS_),
        },
        Case {
            name: "alone-posix-spawn",
            unfiltered: &[Outcome::Ok],
            filtered: Outcome::Errno(EPERM_),
        },
        Case {
            name: "alone-execve",
            unfiltered: &[Outcome::Errno(libc::ENOENT)],
            filtered: Outcome::Errno(EPERM_),
        },
        Case {
            name: "alone-thread",
            unfiltered: &[Outcome::Ok],
            filtered: Outcome::Ok,
        },
        Case {
            name: "unshare-newuser",
            unfiltered: &[Outcome::Ok],
            filtered: Outcome::Errno(EPERM_),
        },
        Case {
            name: "io-uring-setup",
            unfiltered: &[Outcome::Ok],
            filtered: Outcome::Errno(EPERM_),
        },
        Case {
            name: "keyctl",
            unfiltered: &[Outcome::Ok],
            filtered: Outcome::Errno(EPERM_),
        },
        Case {
            name: "add-key",
            unfiltered: &[Outcome::Ok],
            filtered: Outcome::Errno(EPERM_),
        },
        Case {
            name: "socket-vsock",
            unfiltered: &[Outcome::Ok, Outcome::Errno(libc::EAFNOSUPPORT)],
            filtered: Outcome::Errno(EPERM_),
        },
        Case {
            name: "ptrace-attach-own-child",
            unfiltered: &[Outcome::Ok],
            filtered: Outcome::Errno(EPERM_),
        },
        // clone3(NULL, 0): EINVAL from the kernel (size too small), ENOSYS from the filter; nothing is created.
        Case {
            name: "clone3",
            unfiltered: &[Outcome::Errno(libc::EINVAL)],
            filtered: Outcome::Errno(ENOSYS_),
        },
        Case {
            name: "mount-missing-target",
            unfiltered: &[Outcome::Errno(libc::ENOENT)],
            filtered: Outcome::Errno(EPERM_),
        },
        // On its own controlling pty: injected (legacy TIOCSTI on) or EIO (dev.tty.legacy_tiocsti = 0).
        Case {
            name: "tiocsti-high-bits",
            unfiltered: &[Outcome::Ok, Outcome::Errno(libc::EIO)],
            filtered: Outcome::Errno(EPERM_),
        },
        // Runs (x32 on) or ENOSYS (x32 off, as on Fedora); the filter sees the number before the kernel's x32 check,
        // so it kills either way.
        Case {
            name: "x32-getpid",
            unfiltered: &[Outcome::Ok, Outcome::Errno(libc::ENOSYS)],
            filtered: Outcome::Killed(libc::SIGSYS),
        },
        Case {
            name: "getpid",
            unfiltered: &[Outcome::Ok],
            filtered: Outcome::Ok,
        },
        Case {
            name: "socket-unix",
            unfiltered: &[Outcome::Ok],
            filtered: Outcome::Ok,
        },
        // The full tier leaves UDP alone (its network namespace isolates it); the reduced tier refuses it.
        Case {
            name: "socket-udp",
            unfiltered: &[Outcome::Ok],
            filtered: Outcome::Ok,
        },
        Case {
            name: "reduced-socket-udp",
            unfiltered: &[Outcome::Ok],
            filtered: Outcome::Errno(EPERM_),
        },
        Case {
            name: "reduced-socket-tcp",
            unfiltered: &[Outcome::Ok],
            filtered: Outcome::Ok,
        },
        // Made (MPTCP on), or EPROTONOSUPPORT (off): the filter refuses it before the kernel looks.
        Case {
            name: "reduced-socket-mptcp",
            unfiltered: &[Outcome::Ok, Outcome::Errno(libc::EPROTONOSUPPORT)],
            filtered: Outcome::Errno(EPERM_),
        },
        // A process that leads no group may start a session or a group; the full tier lets it (its pid namespace
        // ends every process), the reduced tier does not (review S1).
        Case {
            name: "setsid",
            unfiltered: &[Outcome::Ok],
            filtered: Outcome::Ok,
        },
        Case {
            name: "reduced-setsid",
            unfiltered: &[Outcome::Ok],
            filtered: Outcome::Errno(EPERM_),
        },
        Case {
            name: "reduced-setpgid",
            unfiltered: &[Outcome::Ok],
            filtered: Outcome::Errno(EPERM_),
        },
        // A Fast Open send to a listener of its own: sent (client Fast Open on, the default), or EOPNOTSUPP (off);
        // the reduced filter refuses it (review S2). A plain send on a socket pair still works.
        Case {
            name: "reduced-sendto-fastopen",
            unfiltered: &[Outcome::Ok, Outcome::Errno(libc::EOPNOTSUPP)],
            filtered: Outcome::Errno(EPERM_),
        },
        Case {
            name: "reduced-send-plain",
            unfiltered: &[Outcome::Ok],
            filtered: Outcome::Ok,
        },
        // Its own memory and its own fd: allowed unfiltered (the ptrace-mode check passes on itself), EPERM filtered.
        Case {
            name: "process-vm-readv-self",
            unfiltered: &[Outcome::Ok],
            filtered: Outcome::Errno(EPERM_),
        },
        Case {
            name: "pidfd-getfd-self",
            unfiltered: &[Outcome::Ok],
            filtered: Outcome::Errno(EPERM_),
        },
        // The browser host's filter: Fast Open refused both ways; a plain TCP option still set.
        Case {
            name: "browser-setsockopt-fastopen-connect",
            unfiltered: &[Outcome::Ok],
            filtered: Outcome::Errno(EPERM_),
        },
        Case {
            name: "browser-setsockopt-nodelay",
            unfiltered: &[Outcome::Ok],
            filtered: Outcome::Ok,
        },
        Case {
            name: "browser-sendto-fastopen",
            unfiltered: &[Outcome::Ok, Outcome::Errno(libc::EOPNOTSUPP)],
            filtered: Outcome::Errno(EPERM_),
        },
    ];

    /// The filter a case runs under: the reduced tier's for `reduced-…`, the browser host's for `browser-…`, the one
    /// of [`no_new_process_rules`] for `alone-…`, the full tier's otherwise.
    fn filter_of(name: &str) -> Vec<SockFilter> {
        let arch = native().expect("a native arch");
        if name.starts_with("alone-") {
            compile_rules(arch, no_new_process_rules(arch))
        } else if name.starts_with("reduced-") {
            compile_for(arch, Tier::Reduced)
        } else if name.starts_with("browser-") {
            compile_browser(arch)
        } else {
            compile(arch)
        }
        .expect("compiles")
    }

    fn errno() -> i32 {
        std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
    }

    fn result(r: i64) -> i32 {
        if r >= 0 { 0 } else { errno() }
    }

    /// Runs in the forked process: the case's setup, the filter when given, then the one call. Returns the exit
    /// code: 0 success, an errno, 200 + step for a setup step that failed, 254 when the filter would not install.
    fn case_body(name: &str, filter: Option<&[SockFilter]>) -> i32 {
        let install_now = || filter.is_none_or(|p| install(p).is_ok());
        // SAFETY: raw calls on this process's own state; every pointer is to a live local.
        unsafe {
            match name {
                "unshare-newuser" => {
                    if !install_now() {
                        return 254;
                    }
                    result(i64::from(libc::unshare(libc::CLONE_NEWUSER)))
                }
                "io-uring-setup" => {
                    let mut params = [0u8; 120];
                    if !install_now() {
                        return 254;
                    }
                    let entries: libc::c_long = 1;
                    result(libc::syscall(
                        libc::SYS_io_uring_setup,
                        entries,
                        params.as_mut_ptr(),
                    ))
                }
                "keyctl" => {
                    if !install_now() {
                        return 254;
                    }
                    // KEYCTL_GET_KEYRING_ID (0) of KEY_SPEC_THREAD_KEYRING (-1), create: this process's own keyring.
                    let (get_keyring_id, thread_keyring, create): (
                        libc::c_long,
                        libc::c_long,
                        libc::c_long,
                    ) = (0, -1, 1);
                    result(libc::syscall(
                        libc::SYS_keyctl,
                        get_keyring_id,
                        thread_keyring,
                        create,
                    ))
                }
                "add-key" => {
                    if !install_now() {
                        return 254;
                    }
                    let (kind, desc, data) = (c"user", c"gleipnir-seccomp-test", b"x");
                    let (len, thread_keyring): (libc::size_t, libc::c_long) = (1, -1);
                    result(libc::syscall(
                        libc::SYS_add_key,
                        kind.as_ptr(),
                        desc.as_ptr(),
                        data.as_ptr(),
                        len,
                        thread_keyring,
                    ))
                }
                "socket-vsock" => {
                    if !install_now() {
                        return 254;
                    }
                    result(i64::from(libc::socket(
                        libc::AF_VSOCK,
                        libc::SOCK_STREAM,
                        0,
                    )))
                }
                "ptrace-attach-own-child" => {
                    let child = libc::fork();
                    if child < 0 {
                        return 201;
                    }
                    if child == 0 {
                        loop {
                            libc::pause();
                        }
                    }
                    let code = if install_now() {
                        let null = std::ptr::null_mut::<libc::c_void>();
                        result(libc::ptrace(libc::PTRACE_ATTACH, child, null, null))
                    } else {
                        254
                    };
                    libc::kill(child, libc::SIGKILL);
                    libc::waitpid(child, std::ptr::null_mut(), 0);
                    code
                }
                "clone3" => {
                    if !install_now() {
                        return 254;
                    }
                    let size: libc::size_t = 0;
                    result(libc::syscall(
                        libc::SYS_clone3,
                        std::ptr::null::<u8>(),
                        size,
                    ))
                }
                "mount-missing-target" => {
                    if !install_now() {
                        return 254;
                    }
                    let target = c"/nonexistent/gleipnir-seccomp-test";
                    result(i64::from(libc::mount(
                        c"none".as_ptr(),
                        target.as_ptr(),
                        c"tmpfs".as_ptr(),
                        0,
                        std::ptr::null(),
                    )))
                }
                "tiocsti-high-bits" => {
                    if libc::setsid() < 0 {
                        return 201;
                    }
                    let master = libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY);
                    if master < 0 || libc::unlockpt(master) != 0 {
                        return 202;
                    }
                    let mut path = [0 as libc::c_char; 64];
                    if libc::ptsname_r(master, path.as_mut_ptr(), path.len()) != 0 {
                        return 203;
                    }
                    let tty = libc::open(path.as_ptr(), libc::O_RDWR);
                    if tty < 0 || libc::ioctl(tty, libc::TIOCSCTTY, 0) != 0 {
                        return 204;
                    }
                    if !install_now() {
                        return 254;
                    }
                    let c = b'x';
                    let (fd, request): (libc::c_long, u64) =
                        (libc::c_long::from(tty), TIOCSTI | 1 << 32);
                    result(libc::syscall(libc::SYS_ioctl, fd, request, &c as *const u8))
                }
                "x32-getpid" => {
                    if !install_now() {
                        return 254;
                    }
                    result(libc::syscall(
                        libc::c_long::from(X32_BIT) | libc::SYS_getpid,
                    ))
                }
                "getpid" => {
                    if !install_now() {
                        return 254;
                    }
                    result(libc::syscall(libc::SYS_getpid))
                }
                "socket-unix" => {
                    if !install_now() {
                        return 254;
                    }
                    result(i64::from(libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0)))
                }
                "socket-udp" | "reduced-socket-udp" => {
                    if !install_now() {
                        return 254;
                    }
                    let kind = libc::SOCK_DGRAM | libc::SOCK_CLOEXEC;
                    result(i64::from(libc::socket(libc::AF_INET, kind, 0)))
                }
                "reduced-socket-tcp" => {
                    if !install_now() {
                        return 254;
                    }
                    let kind = libc::SOCK_STREAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK;
                    result(i64::from(libc::socket(libc::AF_INET6, kind, 0)))
                }
                "reduced-socket-mptcp" => {
                    if !install_now() {
                        return 254;
                    }
                    const IPPROTO_MPTCP: libc::c_int = 262;
                    result(i64::from(libc::socket(
                        libc::AF_INET,
                        libc::SOCK_STREAM,
                        IPPROTO_MPTCP,
                    )))
                }
                "setsid" | "reduced-setsid" => {
                    if !install_now() {
                        return 254;
                    }
                    result(i64::from(libc::setsid()))
                }
                "reduced-setpgid" => {
                    if !install_now() {
                        return 254;
                    }
                    result(i64::from(libc::setpgid(0, 0)))
                }
                "reduced-sendto-fastopen" | "browser-sendto-fastopen" => {
                    let Ok(listener) = std::net::TcpListener::bind("127.0.0.1:0") else {
                        return 201;
                    };
                    let Ok(std::net::SocketAddr::V4(at)) = listener.local_addr() else {
                        return 202;
                    };
                    let fd = libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0);
                    if fd < 0 {
                        return 203;
                    }
                    let mut sin: libc::sockaddr_in = std::mem::zeroed();
                    sin.sin_family = libc::AF_INET as libc::sa_family_t;
                    sin.sin_port = at.port().to_be();
                    sin.sin_addr.s_addr = u32::from_ne_bytes(at.ip().octets());
                    if !install_now() {
                        return 254;
                    }
                    let r = libc::sendto(
                        fd,
                        b"x".as_ptr().cast(),
                        1,
                        libc::MSG_FASTOPEN,
                        (&raw const sin).cast(),
                        size_of::<libc::sockaddr_in>() as libc::socklen_t,
                    );
                    let code = result(r as i64);
                    drop(listener);
                    code
                }
                "reduced-send-plain" => {
                    let mut pair = [0; 2];
                    if libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM, 0, pair.as_mut_ptr()) != 0
                    {
                        return 201;
                    }
                    if !install_now() {
                        return 254;
                    }
                    let flags = libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL;
                    result(libc::send(pair[0], b"x".as_ptr().cast(), 1, flags) as i64)
                }
                "process-vm-readv-self" => {
                    let src = [7u8; 8];
                    let mut dst = [0u8; 8];
                    let local = libc::iovec {
                        iov_base: dst.as_mut_ptr().cast(),
                        iov_len: dst.len(),
                    };
                    let remote = libc::iovec {
                        iov_base: src.as_ptr().cast_mut().cast(),
                        iov_len: src.len(),
                    };
                    if !install_now() {
                        return 254;
                    }
                    let (pid, n, flags): (libc::c_long, libc::c_ulong, libc::c_ulong) =
                        (libc::c_long::from(libc::getpid()), 1, 0);
                    result(libc::syscall(
                        libc::SYS_process_vm_readv,
                        pid,
                        &raw const local,
                        n,
                        &raw const remote,
                        n,
                        flags,
                    ))
                }
                "pidfd-getfd-self" => {
                    let (pid, zero): (libc::c_long, libc::c_long) =
                        (libc::c_long::from(libc::getpid()), 0);
                    let pidfd = libc::syscall(libc::SYS_pidfd_open, pid, zero);
                    if pidfd < 0 {
                        return 201;
                    }
                    if !install_now() {
                        return 254;
                    }
                    // fd 0 of this very process, through its pidfd.
                    result(libc::syscall(libc::SYS_pidfd_getfd, pidfd, zero, zero))
                }
                "browser-setsockopt-fastopen-connect" | "browser-setsockopt-nodelay" => {
                    let fd = libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0);
                    if fd < 0 {
                        return 201;
                    }
                    if !install_now() {
                        return 254;
                    }
                    let opt = if name.ends_with("nodelay") {
                        libc::TCP_NODELAY
                    } else {
                        libc::TCP_FASTOPEN_CONNECT
                    };
                    let on: libc::c_int = 1;
                    result(i64::from(libc::setsockopt(
                        fd,
                        libc::IPPROTO_TCP,
                        opt,
                        (&raw const on).cast(),
                        size_of::<libc::c_int>() as libc::socklen_t,
                    )))
                }
                "alone-fork" => {
                    if !install_now() {
                        return 254;
                    }
                    let pid = libc::fork();
                    if pid == 0 {
                        libc::_exit(0);
                    }
                    result(i64::from(pid))
                }
                "alone-clone3" => {
                    if !install_now() {
                        return 254;
                    }
                    result(libc::syscall(libc::SYS_clone3, 0usize, 0usize))
                }
                "alone-posix-spawn" => {
                    if !install_now() {
                        return 254;
                    }
                    let program = c"/bin/true";
                    let args = [program.as_ptr().cast_mut(), std::ptr::null_mut()];
                    let mut pid = 0;
                    // its answer is the errno itself
                    libc::posix_spawn(
                        &raw mut pid,
                        program.as_ptr(),
                        std::ptr::null(),
                        std::ptr::null(),
                        args.as_ptr(),
                        [std::ptr::null_mut()].as_ptr(),
                    )
                }
                "alone-execve" => {
                    if !install_now() {
                        return 254;
                    }
                    let none = [std::ptr::null::<libc::c_char>()];
                    result(i64::from(libc::execve(
                        c"/nonexistent/x".as_ptr(),
                        none.as_ptr(),
                        none.as_ptr(),
                    )))
                }
                "alone-thread" => {
                    extern "C" fn nothing(_: *mut libc::c_void) -> *mut libc::c_void {
                        std::ptr::null_mut()
                    }
                    if !install_now() {
                        return 254;
                    }
                    let mut thread: libc::pthread_t = std::mem::zeroed();
                    let null = std::ptr::null_mut();
                    let made =
                        libc::pthread_create(&raw mut thread, std::ptr::null(), nothing, null);
                    if made == 0 {
                        libc::pthread_join(thread, std::ptr::null_mut());
                    }
                    made
                }
                _ => 200,
            }
        }
    }

    fn fork_run(name: &str, filter: Option<&[SockFilter]>) -> Outcome {
        // SAFETY: this process runs one test (libtest's main thread only waits); the forked process runs the case
        // and `_exit`s, never returning into the harness, even on a panic.
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0, "fork: {}", std::io::Error::last_os_error());
        if pid == 0 {
            let code = std::panic::catch_unwind(|| case_body(name, filter)).unwrap_or(253);
            unsafe { libc::_exit(code) }
        }
        let mut status = 0;
        // SAFETY: waits for the child forked above.
        let waited = unsafe { libc::waitpid(pid, &mut status, 0) };
        assert_eq!(waited, pid, "waitpid: {}", std::io::Error::last_os_error());
        if libc::WIFSIGNALED(status) {
            return Outcome::Killed(libc::WTERMSIG(status));
        }
        match libc::WEXITSTATUS(status) {
            0 => Outcome::Ok,
            code @ 200.. => Outcome::Setup(code - 200),
            errno => Outcome::Errno(errno),
        }
    }

    #[test]
    #[ignore = "run by installed_filter_denies, in a child process of its own"]
    fn seccomp_case_child() {
        let Some(name) = stig::var(CASE_ENV) else {
            return;
        };
        let case = CASES.iter().find(|c| c.name == name).expect("a known case");
        let prog = filter_of(case.name);
        let control = fork_run(case.name, None);
        if !case.unfiltered.contains(&control) {
            annall::cli_err(&format!(
                "skip {name}: unfiltered gave {control:?}, not one of {:?}",
                case.unfiltered
            ))
            .unwrap();
            std::process::exit(SKIP);
        }
        let filtered = fork_run(case.name, Some(&prog));
        if filtered != case.filtered {
            annall::cli_err(&format!(
                "FAIL {name}: filtered gave {filtered:?}, want {:?} (unfiltered {control:?})",
                case.filtered
            ))
            .unwrap();
            std::process::exit(1);
        }
        annall::cli_err(&format!(
            "pass {name}: unfiltered {control:?}, filtered {filtered:?}"
        ))
        .unwrap();
        std::process::exit(0);
    }

    #[test]
    fn installed_filter_denies() {
        saman::entry(|b2| {
            let exe = std::env::current_exe().unwrap();
            // each case is a child process of its own (its own filter, its own state): the cases run in 6 lanes at once
            const LANES: usize = 6;
            let lanes: Vec<_> = CASES
                .chunks(CASES.len().div_ceil(LANES))
                .map(|chunk| {
                    let exe = exe.clone();
                    saman::spawn_thread("seccomp-cases", move |b| {
                        let (mut passed, mut skipped, mut failed) =
                            (Vec::new(), Vec::new(), Vec::new());
                        for case in chunk {
                            if case.name == "x32-getpid" && native() != Some(Arch::X86_64) {
                                continue;
                            }
                            let out = draugr::run(
                                b,
                                draugr::Spec {
                                    program: exe.clone(),
                                    args: [
                                        "--exact",
                                        "platform::seccomp::tests::seccomp_case_child",
                                        "--ignored",
                                        "--nocapture",
                                        "--test-threads=1",
                                        "-q",
                                    ]
                                    .map(Into::into)
                                    .into(),
                                    env: draugr::env::build(
                                        &["PATH", "TMPDIR", "RUST_BACKTRACE"],
                                        &[],
                                        &[(CASE_ENV, std::ffi::OsStr::new(case.name))],
                                    ),
                                    cwd: None,
                                    stdin_null: true,
                                    pass_fds: Vec::new(),
                                    new_session: false,
                                },
                                std::time::Duration::from_secs(120),
                            )
                            .unwrap();
                            let said = out.stderr_text().trim().to_string();
                            match out.status.code() {
                                Some(0) => passed.push(said),
                                Some(SKIP) => skipped.push(said),
                                _ => {
                                    failed.push(format!("{}: {:?}: {said}", case.name, out.status))
                                }
                            }
                        }
                        (passed, skipped, failed)
                    })
                    .unwrap()
                })
                .collect();
            let (mut passed, mut skipped, mut failed) = (Vec::new(), Vec::new(), Vec::new());
            for lane in lanes {
                let (p, s, f) =
                    saman::join(b2, lane).expect("a lane of cases ended without panicking");
                passed.extend(p);
                skipped.extend(s);
                failed.extend(f);
            }
            annall::cli_err(&format!(
                "seccomp real install: {} passed, {} skipped",
                passed.len(),
                skipped.len()
            ))
            .unwrap();
            for line in passed.iter().chain(&skipped) {
                annall::cli_err(&format!("  {line}")).unwrap();
            }
            assert!(failed.is_empty(), "failed:\n{}", failed.join("\n"));
            // getpid and socket(AF_UNIX) cannot skip, so the filter was installed and ran at least there.
            assert!(passed.len() >= 2, "passed: {passed:?}");
        })
        .unwrap();
    }
}
