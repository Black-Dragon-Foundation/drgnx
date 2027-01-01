//! The filter: a classic BPF program that sends the calls of the table to the listener and lets every other call go on
//! at BPF speed (since Linux 5.11 the kernel keeps a bitmap of the calls that are always allowed and does not run the
//! program for them). A deny rule's `ERRNO` outranks `USER_NOTIF`, so a call that gleipnir's deny-list refuses is never
//! notified.
//!
//! - A call of another architecture, and an x32 call (the native `arch` with bit 30 of the number set), are notified:
//!   the reader gives them `Loss(ForeignAbi)` and continues (F3).
//! - Every program holds the marker (`JEQ k = 0x6e6a6f73`, then `JEQ k = 1`: no-op compares) that the outer listener
//!   looks for in a nested install (docs/develop/njosn.md, "Nesting").
//! - [`CallSet::Reads`] (the recorder): every group of the table, and `io_uring_setup` answers `ENOSYS`.
//!   [`CallSet::Opens`] (gleipnir's sandbox): the groups Open, Process and Nesting.

use std::collections::BTreeMap;

use crate::event::CallKind;
use crate::table::{Cond, IO_URING_SETUP, PR_SET_CHILD_SUBREAPER, ROWS, Row};

/// An architecture the filter is built for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Arch {
    X86_64,
    Aarch64,
}

impl Arch {
    /// The `AUDIT_ARCH_*` value the kernel puts in `seccomp_data.arch` for a native call.
    pub const fn audit(self) -> u32 {
        match self {
            Self::X86_64 => 0xC000_003E, // EM_X86_64 | __AUDIT_ARCH_64BIT | __AUDIT_ARCH_LE
            Self::Aarch64 => 0xC000_00B7, // EM_AARCH64 | __AUDIT_ARCH_64BIT | __AUDIT_ARCH_LE
        }
    }
}

/// The architecture this process runs as, if there is a seccomp filter for it.
pub fn native() -> Option<Arch> {
    // seccomp is a Linux layer. Android: no backend; apps get no user namespaces; fails closed (None).
    if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Some(Arch::X86_64)
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        Some(Arch::Aarch64)
    } else {
        None
    }
}

/// One classic-BPF instruction, a plain copy of the kernel's `struct sock_filter`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SockFilter {
    pub code: u16,
    pub jt: u8,
    pub jf: u8,
    pub k: u32,
}

/// What a filter sends to its listener.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum CallSet {
    /// The Open, Process and Nesting groups (gleipnir's sandbox).
    Opens,
    /// Every group (the runner's recorder).
    Reads,
}

/// How [`crate::install`] makes the listener.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InstallOptions {
    pub calls: CallSet,
    /// `SECCOMP_FILTER_FLAG_WAIT_KILLABLE_RECV` (5.19): a task that waits for the answer can still be killed.
    pub wait_killable: bool,
    /// `RESTART_BEFORE_RECV` (7.4): use it only when the probe finds it.
    pub restart_before_recv: bool,
}

impl InstallOptions {
    /// A recorder's listener on a kernel with `features` (the one place where a recorder's flags are chosen). The killable
    /// wait is on where the kernel has it (5.19): a received call is then kept through a signal, so no restart can
    /// follow the receive (a fatal signal still ends the task). On an older kernel the signal gives up the received call
    /// and it comes again as a new notification; the old one fails `NOTIF_ID_VALID` and counts as `aborted`.
    pub fn recorder(calls: CallSet, features: &crate::probe::Features) -> Self {
        Self {
            calls,
            wait_killable: features.wait_killable,
            restart_before_recv: features.restart_before_recv,
        }
    }
}

/// The marker word of a nested install: "njos".
pub const MARKER: u32 = 0x6e6a_6f73;
/// The marker's version.
pub const MARKER_VERSION: u32 = 1;

const LD_W_ABS: u16 = 0x20;
const JEQ_K: u16 = 0x15;
const JSET_K: u16 = 0x45;
const JA: u16 = 0x05;
const RET_K: u16 = 0x06;
const RET_ALLOW: u32 = 0x7fff_0000;
const RET_USER_NOTIF: u32 = 0x7fc0_0000;
const RET_ERRNO: u32 = 0x0005_0000;
const X32_BIT: u32 = 0x4000_0000;
const CLONE_THREAD: u32 = 0x0001_0000;
const AT_EMPTY_PATH: u32 = 0x1000;
const SECCOMP_SET_MODE_FILTER: u32 = 1;
const NEW_LISTENER: u32 = 8;
/// `seccomp_data`: `nr` at 0, `arch` at 4, the arguments from 16, eight bytes each (little endian: the low word first).
const OFF_NR: u32 = 0;
const OFF_ARCH: u32 = 4;

fn arg_lo(i: u8) -> u32 {
    16 + 8 * u32::from(i)
}

fn arg_hi(i: u8) -> u32 {
    arg_lo(i) + 4
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Label {
    Allow,
    Notify,
    Enosys,
    Block(usize),
}

/// A tiny assembler: a long jump is a `JA` (32 bits), so a program of any length is correct.
struct Asm {
    ins: Vec<SockFilter>,
    jumps: Vec<(usize, Label)>,
    at: BTreeMap<Label, usize>,
}

impl Asm {
    fn new() -> Asm {
        Asm {
            ins: Vec::new(),
            jumps: Vec::new(),
            at: BTreeMap::new(),
        }
    }

    fn push(&mut self, code: u16, jt: u8, jf: u8, k: u32) {
        self.ins.push(SockFilter { code, jt, jf, k });
    }

    fn mark(&mut self, l: Label) {
        self.at.insert(l, self.ins.len());
    }

    fn load(&mut self, off: u32) {
        self.push(LD_W_ABS, 0, 0, off);
    }

    fn ja(&mut self, l: Label) {
        self.jumps.push((self.ins.len(), l));
        self.push(JA, 0, 0, 0);
    }

    /// Jump to `l` when A equals `k`.
    fn jeq(&mut self, k: u32, l: Label) {
        self.push(JEQ_K, 0, 1, k);
        self.ja(l);
    }

    /// Jump to `l` when A differs from `k`.
    fn jne(&mut self, k: u32, l: Label) {
        self.push(JEQ_K, 1, 0, k);
        self.ja(l);
    }

    /// Jump to `l` when A has a bit of `k`.
    fn jset(&mut self, k: u32, l: Label) {
        self.push(JSET_K, 0, 1, k);
        self.ja(l);
    }

    fn ret(&mut self, k: u32) {
        self.push(RET_K, 0, 0, k);
    }

    fn finish(mut self) -> Vec<SockFilter> {
        for (i, l) in &self.jumps {
            let target = self.at.get(l).copied().unwrap_or(self.ins.len());
            self.ins[*i].k = (target - (i + 1)) as u32;
        }
        self.ins
    }
}

fn wanted(row: &Row, calls: CallSet) -> bool {
    match calls {
        CallSet::Reads => true,
        // `exit` and `exit_group` stay out of it: with the listener gone, a notified call gets `ENOSYS`, and a task
        // that cannot end dies by a signal (a hand-off that fails must still end with its exit code)
        CallSet::Opens => {
            matches!(
                row.kind,
                CallKind::Open | CallKind::Process | CallKind::Nesting
            ) && !matches!(row.name, "exit" | "exit_group")
        }
    }
}

/// The filter for `arch` and `calls`.
pub fn program(arch: Arch, calls: CallSet) -> Vec<SockFilter> {
    let mut a = Asm::new();
    a.load(OFF_ARCH);
    a.jne(arch.audit(), Label::Notify); // a foreign architecture
    a.push(JEQ_K, 0, 0, MARKER);
    a.push(JEQ_K, 0, 0, MARKER_VERSION);
    a.load(OFF_NR);
    if arch == Arch::X86_64 {
        a.jset(X32_BIT, Label::Notify); // the x32 ABI: native arch, bit 30 of the number
    }
    let mut blocks = Vec::new();
    for row in ROWS.iter().filter(|r| wanted(r, calls)) {
        let Some(nr) = row.nr(arch) else { continue };
        if row.cond == Cond::Always {
            a.jeq(nr, Label::Notify);
        } else {
            blocks.push((blocks.len(), row.cond));
            a.jeq(nr, Label::Block(blocks.len() - 1));
        }
    }
    if calls == CallSet::Reads {
        a.jeq(IO_URING_SETUP, Label::Enosys);
    }
    // a call that no row names is allowed; BPF jumps only forward, so the three answers come after the blocks
    a.ja(Label::Allow);
    for (i, cond) in blocks {
        a.mark(Label::Block(i));
        match cond {
            Cond::Always => a.ja(Label::Notify),
            Cond::CloneNotThread => {
                a.load(arg_lo(0));
                a.jset(CLONE_THREAD, Label::Allow);
                a.ja(Label::Notify);
            }
            Cond::EmptyPathIsFstat(flags) => {
                a.load(arg_lo(1));
                a.jne(0, Label::Notify);
                a.load(arg_hi(1));
                a.jne(0, Label::Notify);
                a.load(arg_lo(flags));
                a.jset(AT_EMPTY_PATH, Label::Allow);
                a.ja(Label::Notify);
            }
            Cond::SendtoAddr => {
                a.load(arg_lo(4));
                a.jne(0, Label::Notify);
                a.load(arg_hi(4));
                a.jne(0, Label::Notify);
                a.ja(Label::Allow);
            }
            Cond::PrctlSubreaper => {
                a.load(arg_lo(0));
                a.jeq(PR_SET_CHILD_SUBREAPER, Label::Notify);
                a.ja(Label::Allow);
            }
            Cond::SeccompListener => {
                a.load(arg_lo(0));
                a.jne(SECCOMP_SET_MODE_FILTER, Label::Allow);
                a.load(arg_lo(1));
                a.jset(NEW_LISTENER, Label::Notify);
                a.ja(Label::Allow);
            }
        }
    }
    a.mark(Label::Allow);
    a.ret(RET_ALLOW);
    a.mark(Label::Notify);
    a.ret(RET_USER_NOTIF);
    a.mark(Label::Enosys);
    a.ret(RET_ERRNO | libc::ENOSYS as u32);
    a.finish()
}

/// Whether `prog` holds the marker of a njosn program, and its version: the two no-op compares in a row.
pub fn marker_version(prog: &[SockFilter]) -> Option<u32> {
    prog.windows(2).find_map(|w| {
        let plain = |i: &SockFilter| i.code == JEQ_K && i.jt == 0 && i.jf == 0;
        (plain(&w[0]) && w[0].k == MARKER && plain(&w[1])).then_some(w[1].k)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::table::{ROWS, row_named};

    /// What the filter does to one call.
    #[derive(Debug, PartialEq, Eq)]
    enum Act {
        Allow,
        Notify,
        Errno(u32),
    }

    /// The kernel's interpreter, for the instructions the program uses.
    fn run(p: &[SockFilter], arch: u32, nr: u32, args: [u64; 6]) -> Act {
        let word = |off: u32| -> u32 {
            match off {
                0 => nr,
                4 => arch,
                16..=63 => {
                    let i = ((off - 16) / 8) as usize;
                    if off.is_multiple_of(8) {
                        args[i] as u32
                    } else {
                        (args[i] >> 32) as u32
                    }
                }
                _ => panic!("offset {off}"),
            }
        };
        let (mut pc, mut a) = (0usize, 0u32);
        for _ in 0..10_000 {
            let i = p[pc];
            pc += 1;
            match i.code {
                LD_W_ABS => a = word(i.k),
                JEQ_K => pc += usize::from(if a == i.k { i.jt } else { i.jf }),
                JSET_K => pc += usize::from(if a & i.k != 0 { i.jt } else { i.jf }),
                JA => pc += i.k as usize,
                RET_K => {
                    return match i.k & 0xffff_0000 {
                        RET_ALLOW => Act::Allow,
                        RET_USER_NOTIF => Act::Notify,
                        RET_ERRNO => Act::Errno(i.k & 0xffff),
                        other => panic!("action {other:x}"),
                    };
                }
                c => panic!("code {c:x}"),
            }
        }
        panic!("the program does not end");
    }

    fn act(arch: Arch, calls: CallSet, name: &str, args: [u64; 6]) -> Act {
        let nr = row_named(name).unwrap().nr(arch).unwrap();
        run(&program(arch, calls), arch.audit(), nr, args)
    }

    const ARCHES: [Arch; 2] = [Arch::X86_64, Arch::Aarch64];

    #[test]
    fn the_program_sends_foreign_arch_to_notify_not_allow() {
        for arch in ARCHES {
            let foreign = if arch == Arch::X86_64 {
                Arch::Aarch64
            } else {
                Arch::X86_64
            };
            for calls in [CallSet::Opens, CallSet::Reads] {
                let p = program(arch, calls);
                assert_eq!(
                    run(&p, foreign.audit(), 1, [0; 6]),
                    Act::Notify,
                    "{arch:?} {calls:?}"
                );
                // i386 (AUDIT_ARCH_I386), too
                assert_eq!(run(&p, 0x4000_0003, 5, [0; 6]), Act::Notify);
            }
        }
    }

    #[test]
    fn the_program_sends_the_x32_bit_to_notify() {
        let p = program(Arch::X86_64, CallSet::Reads);
        let open = row_named("open").unwrap().nr(Arch::X86_64).unwrap();
        assert_eq!(
            run(&p, Arch::X86_64.audit(), open | X32_BIT, [0; 6]),
            Act::Notify
        );
        // a call with bit 30 that is not x32 on aarch64 is just an unknown number there
        let q = program(Arch::Aarch64, CallSet::Reads);
        assert_eq!(run(&q, Arch::Aarch64.audit(), 1 << 30, [0; 6]), Act::Allow);
    }

    #[test]
    fn abi_struct_sizes_match_libc() {
        assert_eq!(std::mem::size_of::<libc::seccomp_notif>(), 80);
        assert_eq!(std::mem::size_of::<libc::seccomp_notif_resp>(), 24);
        assert_eq!(std::mem::size_of::<libc::seccomp_notif_addfd>(), 24);
    }

    /// Every row of a set is notified, and a number that is in no row is allowed.
    #[test]
    fn each_row_of_a_set_is_notified_and_other_calls_are_allowed() {
        for arch in ARCHES {
            for calls in [CallSet::Opens, CallSet::Reads] {
                let p = program(arch, calls);
                for row in ROWS {
                    let Some(nr) = row.nr(arch) else { continue };
                    let got = run(&p, arch.audit(), nr, [0; 6]);
                    let named = matches!(row.cond, Cond::Always);
                    if wanted(row, calls) && named {
                        assert_eq!(got, Act::Notify, "{} {arch:?} {calls:?}", row.name);
                    } else if !wanted(row, calls) {
                        assert_eq!(got, Act::Allow, "{} {arch:?} {calls:?}", row.name);
                    }
                }
                for nr in [0u32, 1, 3, 9, 202, 228] {
                    if ROWS.iter().all(|r| r.nr(arch) != Some(nr)) && nr != IO_URING_SETUP {
                        assert_eq!(run(&p, arch.audit(), nr, [0; 6]), Act::Allow, "nr {nr}");
                    }
                }
            }
        }
    }

    /// The `Opens` set sees opens, process calls and the nested install, nothing else (M1's test).
    #[test]
    fn the_opens_set_sees_only_the_opens_process_and_nesting_groups() {
        for arch in ARCHES {
            for name in [
                "stat",
                "newfstatat",
                "getdents64",
                "execve",
                "rename",
                "mkdir",
                "connect",
                "mount",
            ] {
                let Some(nr) = row_named(name).unwrap().nr(arch) else {
                    continue;
                };
                let p = program(arch, CallSet::Opens);
                assert_eq!(run(&p, arch.audit(), nr, [0; 6]), Act::Allow, "{name}");
            }
            assert_eq!(act(arch, CallSet::Opens, "openat", [0; 6]), Act::Notify);
            // a call whose ENOSYS (a listener that is gone) would kill the process is never in this set
            for name in ["exit", "exit_group"] {
                assert_eq!(
                    act(arch, CallSet::Opens, name, [0; 6]),
                    Act::Allow,
                    "{name}"
                );
                assert_eq!(
                    act(arch, CallSet::Reads, name, [0; 6]),
                    Act::Notify,
                    "{name}"
                );
            }
        }
    }

    #[test]
    fn io_uring_setup_answers_enosys_for_reads_only() {
        for arch in ARCHES {
            let reads = program(arch, CallSet::Reads);
            assert_eq!(
                run(&reads, arch.audit(), IO_URING_SETUP, [0; 6]),
                Act::Errno(libc::ENOSYS as u32)
            );
            let opens = program(arch, CallSet::Opens);
            assert_eq!(
                run(&opens, arch.audit(), IO_URING_SETUP, [0; 6]),
                Act::Allow
            );
        }
    }

    #[test]
    fn the_conditions_look_at_the_registers() {
        for arch in ARCHES {
            let r = CallSet::Reads;
            // clone: a thread is allowed, a process is notified
            assert_eq!(
                act(arch, r, "clone", [u64::from(CLONE_THREAD), 0, 0, 0, 0, 0]),
                Act::Allow
            );
            assert_eq!(act(arch, r, "clone", [0x11, 0, 0, 0, 0, 0]), Act::Notify);
            // newfstatat: NULL path with AT_EMPTY_PATH is an fstat; a path is notified; a high word counts
            let e = u64::from(AT_EMPTY_PATH);
            assert_eq!(act(arch, r, "newfstatat", [3, 0, 0, e, 0, 0]), Act::Allow);
            assert_eq!(
                act(arch, r, "newfstatat", [3, 0x1000, 0, e, 0, 0]),
                Act::Notify
            );
            assert_eq!(
                act(arch, r, "newfstatat", [3, 1 << 32, 0, e, 0, 0]),
                Act::Notify
            );
            assert_eq!(act(arch, r, "newfstatat", [3, 0, 0, 0, 0, 0]), Act::Notify);
            assert_eq!(act(arch, r, "statx", [3, 0, e, 0, 0, 0]), Act::Allow);
            assert_eq!(act(arch, r, "statx", [3, 0x2000, e, 0, 0, 0]), Act::Notify);
            // sendto: only with an address
            assert_eq!(act(arch, r, "sendto", [3, 0, 0, 0, 0, 0]), Act::Allow);
            assert_eq!(
                act(arch, r, "sendto", [3, 0, 0, 0, 0x7000, 16]),
                Act::Notify
            );
            assert_eq!(
                act(arch, r, "sendto", [3, 0, 0, 0, 1 << 33, 16]),
                Act::Notify
            );
            // prctl: only PR_SET_CHILD_SUBREAPER
            assert_eq!(act(arch, r, "prctl", [15, 0, 0, 0, 0, 0]), Act::Allow);
            assert_eq!(act(arch, r, "prctl", [36, 1, 0, 0, 0, 0]), Act::Notify);
            // seccomp: only a filter with NEW_LISTENER
            assert_eq!(act(arch, r, "seccomp", [1, 8, 0, 0, 0, 0]), Act::Notify);
            assert_eq!(
                act(arch, r, "seccomp", [1, 8 | 32, 0, 0, 0, 0]),
                Act::Notify
            );
            assert_eq!(act(arch, r, "seccomp", [1, 0, 0, 0, 0, 0]), Act::Allow);
            assert_eq!(act(arch, r, "seccomp", [0, 8, 0, 0, 0, 0]), Act::Allow);
            assert_eq!(
                act(arch, CallSet::Opens, "seccomp", [1, 8, 0, 0, 0, 0]),
                Act::Notify
            );
        }
    }

    #[test]
    fn every_program_holds_the_marker_and_stays_within_the_kernels_limit() {
        for arch in ARCHES {
            for calls in [CallSet::Opens, CallSet::Reads] {
                let p = program(arch, calls);
                assert_eq!(marker_version(&p), Some(MARKER_VERSION));
                assert!(p.len() < 4096, "{}", p.len());
            }
        }
        let plain = [SockFilter {
            code: RET_K,
            jt: 0,
            jf: 0,
            k: RET_ALLOW,
        }];
        assert_eq!(marker_version(&plain), None);
    }

    // property test 2 of the plan's list for programs: no random call and no random registers make the program fail to
    // end, and a number outside the table is never notified.
    mod property {
        use super::*;
        use proptest::prelude::*;

        proptest! {
            #[test]
            fn a_call_outside_the_table_is_allowed_and_every_run_ends(
                nr in 0u32..1000,
                args in proptest::array::uniform6(any::<u64>()),
            ) {
                for arch in ARCHES {
                    let p = program(arch, CallSet::Reads);
                    let got = run(&p, arch.audit(), nr, args);
                    let in_table = ROWS.iter().any(|r| r.nr(arch) == Some(nr));
                    if !in_table && nr != IO_URING_SETUP {
                        prop_assert_eq!(got, Act::Allow);
                    }
                }
            }
        }
    }

    #[test]
    fn the_table_module_is_the_one_source() {
        // a smoke test that the `table` import is used by name in this module
        assert!(crate::table::row_of(Arch::X86_64, 2).is_some());
        assert!(crate::table::row_of(Arch::Aarch64, 2).is_none());
    }
}
