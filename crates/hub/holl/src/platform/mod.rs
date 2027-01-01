//! What the hub asks of the operating system (`docs/develop/standards/platform.md`): what the kernel says of the machine
//! and of processes, the hardening of the process and the small differences below.

use std::path::PathBuf;

use eitri::watch::Kinds;

#[cfg(all(test, any(target_os = "linux", target_os = "android")))]
mod harden_tests;
#[cfg(all(test, target_os = "linux", target_env = "gnu"))]
mod trim_tests;

/// The kernel's process tree, where there is one.
#[cfg(test)]
pub(crate) const PROC: &str = "/proc";
/// The descriptors this process holds, as the kernel lists them.
#[cfg(feature = "test-hooks")]
pub(crate) const OWN_DESCRIPTORS: &str = "/proc/self/fd";
/// The kernel's account of the memory.
pub(crate) const MEMINFO: &str = "/proc/meminfo";

/// The file that holds the command line of process PID (none where there is no such tree).
pub(crate) fn cmdline_of(pid: i32) -> PathBuf {
    PathBuf::from(format!("/proc/{pid}/cmdline"))
}

/// Whether a browser's stderr line names a path of the kernel's device tree.
pub(crate) fn names_sys(line: &str) -> bool {
    line.contains("/sys/")
}

/// A finished write of a file in a folder: no change of the listing, and one of git's marks. macOS has no event for a
/// close: it says that the file changed.
pub(crate) const WRITES: Kinds = if cfg!(target_os = "macos") {
    Kinds::CLOSE_WRITE.union(Kinds::MODIFY)
} else {
    Kinds::CLOSE_WRITE
};

/// The memory of this machine. Where the hub cannot read it, no server is refused for it.
pub(crate) async fn machine_memory() -> tulkr::host::Memory {
    #[cfg(target_os = "linux")]
    {
        let read = crate::clock::blocking(|b| {
            eitri::read_string(b, std::path::Path::new(MEMINFO), eitri::SMALL_FILE)
        })
        .await;
        if let Ok(Ok(text)) = read {
            let mem = jord::linux::probe::parse_meminfo(&text);
            return tulkr::host::Memory {
                total: mem.total_mib,
                free: mem.available_mib,
            };
        }
    }
    tulkr::host::Memory {
        total: 0,
        free: u64::MAX,
    }
}

/// This boot's id: Linux's `/proc/sys/kernel/random/boot_id`, a Mac's `kern.bootsessionuuid`. Empty when unreadable.
pub(crate) fn boot_id(b: &saman::Blocking) -> String {
    #[cfg(target_os = "macos")]
    {
        // a sysctl, not a file: the token is for the Linux read
        _ = b;
        let mut buf = [0u8; 64];
        let mut len = buf.len();
        // SAFETY: a NUL-terminated name, a buffer of LEN bytes and its length; no new value
        let rc = unsafe {
            libc::sysctlbyname(
                c"kern.bootsessionuuid".as_ptr(),
                buf.as_mut_ptr().cast(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        if rc != 0 {
            return String::new();
        }
        String::from_utf8_lossy(&buf[..len])
            .trim_end_matches('\0')
            .trim()
            .to_string()
    }
    #[cfg(not(target_os = "macos"))]
    {
        eitri::fs::read_to_string(b, "/proc/sys/kernel/random/boot_id")
            .map(|s| s.trim().to_string())
            .unwrap_or_default()
    }
}

/// The process made not dumpable. Linux and Android: `PR_SET_DUMPABLE 0`; macOS: `PT_DENY_ATTACH`; elsewhere nothing
/// can be done, and that is an error.
pub(crate) fn deny_other_processes() -> villa::Result<()> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        rustix::process::set_dumpable_behavior(rustix::process::DumpableBehavior::NotDumpable)
            .map_err(|e| {
                villa::Error::invalid(format!("cannot make the process not dumpable: {e}"))
            })
    }
    #[cfg(target_os = "macos")]
    {
        // SAFETY: PT_DENY_ATTACH takes no address or data
        let denied = unsafe { libc::ptrace(libc::PT_DENY_ATTACH, 0, std::ptr::null_mut(), 0) };
        if denied != 0 {
            Err(villa::Error::invalid(format!(
                "cannot deny debuggers the process: {}",
                std::io::Error::last_os_error()
            )))
        } else {
            Ok(())
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "android", target_os = "macos")))]
    {
        Err(villa::Error::io(
            "this platform cannot keep other processes out of the process's memory",
        ))
    }
}
