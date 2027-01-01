//! The syscall filter of a child: seccomp, a Linux feature. Elsewhere a start that asks for one is refused, never made
//! without it.

#[cfg(target_os = "linux")]
mod os {
    use std::io;

    pub(crate) type Filter = Vec<libc::sock_filter>;

    /// A filter that answers `nr` with EPERM and allows everything else (no architecture check).
    pub(crate) fn deny(nr: libc::c_long) -> io::Result<Filter> {
        const LD_W_ABS: u16 = 0x20; // BPF_LD | BPF_W | BPF_ABS
        const JEQ_K: u16 = 0x15; // BPF_JMP | BPF_JEQ | BPF_K
        const RET_K: u16 = 0x06; // BPF_RET | BPF_K
        let nr = u32::try_from(nr).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "a syscall number out of range")
        })?;
        let f = |code, jt, jf, k| libc::sock_filter { code, jt, jf, k };
        Ok(vec![
            f(LD_W_ABS, 0, 0, 0),
            f(JEQ_K, 0, 1, nr),
            f(RET_K, 0, 0, libc::SECCOMP_RET_ERRNO | libc::EPERM as u32),
            f(RET_K, 0, 0, libc::SECCOMP_RET_ALLOW),
        ])
    }

    /// F on this process.
    ///
    /// # Safety
    /// Only in a forked child before exec: prctl(2) is async-signal-safe and nothing here allocates.
    pub(crate) unsafe fn install(f: &Filter) -> io::Result<()> {
        let prog = libc::sock_fprog {
            len: f.len() as libc::c_ushort,
            filter: f.as_ptr().cast_mut(),
        };
        // SAFETY: `prog` points at `f`, which lives for both calls
        let failed = unsafe {
            libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0
                || libc::prctl(
                    libc::PR_SET_SECCOMP,
                    libc::SECCOMP_MODE_FILTER,
                    &prog as *const libc::sock_fprog,
                ) != 0
        };
        if failed {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

#[cfg(not(target_os = "linux"))]
mod os {
    use std::io;

    pub(crate) enum Filter {}

    pub(crate) fn deny(_nr: libc::c_long) -> io::Result<Filter> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "this platform has no syscall filter, so a child with a denied syscall cannot start",
        ))
    }

    /// # Safety
    /// As the Linux one's; there is no value to call it with.
    pub(crate) unsafe fn install(f: &Filter) -> io::Result<()> {
        match *f {}
    }
}

pub(crate) use os::{deny, install};
