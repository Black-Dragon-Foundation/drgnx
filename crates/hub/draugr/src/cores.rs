//! No core dumps from a process and its children. A test that makes a process crash on purpose (a worker that aborts,
//! a grammar that faults) must not wait for the kernel to write its core: where `core_pattern` is a pipe (systemd-coredump,
//! apport), the dump of a process with a model in memory takes seconds, and `ulimit -c 0` is ignored by the pipe, which
//! reads a limit of 0 as "no limit" for the handler. A limit of one byte is taken as a limit.

use std::io;

/// The size, in bytes, that the core limit is set to: not 0, which a piped `core_pattern` ignores.
pub const CORE_LIMIT: u64 = 1;

/// Set this process's soft core-dump limit to [`CORE_LIMIT`] (`RLIMIT_CORE`); its children inherit it. The hard limit
/// is kept, so the limit is no obstacle to a tool that raises it again. For a test process that makes children crash on
/// purpose; never for the hub.
pub fn limit_cores() -> io::Result<()> {
    let mut now = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: getrlimit writes one `rlimit` into the struct it is given
    if unsafe { libc::getrlimit(libc::RLIMIT_CORE, &mut now) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let next = libc::rlimit {
        rlim_cur: CORE_LIMIT.min(now.rlim_max),
        rlim_max: now.rlim_max,
    };
    // SAFETY: setrlimit reads one `rlimit`
    if unsafe { libc::setrlimit(libc::RLIMIT_CORE, &next) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The soft limit is one byte afterwards (a child inherits it through `fork`: the kernel's rule).
    #[test]
    fn the_core_limit_is_one_byte_afterwards() {
        limit_cores().unwrap();
        let mut got = libc::rlimit {
            rlim_cur: u64::MAX,
            rlim_max: 0,
        };
        // SAFETY: getrlimit writes one `rlimit` into the struct it is given
        assert_eq!(unsafe { libc::getrlimit(libc::RLIMIT_CORE, &mut got) }, 0);
        assert_eq!(got.rlim_cur, CORE_LIMIT.min(got.rlim_max));
        assert_eq!(got.rlim_cur, 1, "the hard limit allows one byte");
    }
}
