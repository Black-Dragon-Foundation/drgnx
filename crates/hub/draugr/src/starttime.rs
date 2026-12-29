//! A process's start time and the boot it belongs to.
//!
//! A pid alone names a process only until it is reused; the pair (pid, start time) names one process. Linux start
//! times count clock ticks since boot and `runtime.db` survives a reboot, so a record is only ever compared within
//! its own boot ([`boot_id`]).
//!
//! Platforms: `/proc` is a Linux-kernel fact, so Linux and Android share it; macOS has its own; any other platform
//! gets `Unsupported` from the `os` module below.

use std::io;

/// What the reaper needs to know about a live pid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Stat {
    pub start_time: u64,
    pub zombie: bool,
}

/// The start time of `pid`. Linux: field 22 of `/proc/PID/stat` (ticks since boot). macOS: `proc_pidinfo`'s
/// `pbi_start_tvsec * 1_000_000 + pbi_start_tvusec`.
pub fn start_time(b: &saman::Blocking, pid: i32) -> io::Result<u64> {
    stat(b, pid).map(|s| s.start_time)
}

/// The start time of `pid` when it runs; none for a zombie (it ended and only waits to be read) and for a pid with no
/// process. With [`start_time`] it says whether a recorded process still runs.
pub fn running_start_time(b: &saman::Blocking, pid: i32) -> Option<u64> {
    stat(b, pid)
        .ok()
        .filter(|s| !s.zombie)
        .map(|s| s.start_time)
}

/// This boot's identity. Linux: `/proc/sys/kernel/random/boot_id`. macOS: `kern.bootsessionuuid` (not
/// `kern.boottime`, which moves when the clock is set).
pub fn boot_id(b: &saman::Blocking) -> io::Result<String> {
    let id = os::boot_id(b)?;
    if id.is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "empty boot id"));
    }
    Ok(id)
}

/// `pid`'s start time and whether it is a zombie. A process that is gone is `ErrorKind::NotFound`.
pub(crate) fn stat(b: &saman::Blocking, pid: i32) -> io::Result<Stat> {
    if pid <= 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a process id",
        ));
    }
    os::stat(b, pid)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
mod os {
    use super::{Stat, parse_linux_stat};
    use std::io;

    /// The text of a procfs file (an `io::Error` as `std::fs::read_to_string` would give).
    pub(super) fn proc_text(b: &saman::Blocking, path: &str) -> io::Result<String> {
        eitri::read_string(b, std::path::Path::new(path), 1 << 20).map_err(|e| match e {
            eitri::FsError::Io(e) => e,
            other => io::Error::other(other.to_string()),
        })
    }

    pub(super) fn stat(b: &saman::Blocking, pid: i32) -> io::Result<Stat> {
        match proc_text(b, &format!("/proc/{pid}/stat")) {
            Ok(line) => parse_linux_stat(&line),
            // A read that races the exit fails with ESRCH.
            Err(e) if e.raw_os_error() == Some(libc::ESRCH) => Err(io::ErrorKind::NotFound.into()),
            Err(e) => Err(e),
        }
    }

    pub(super) fn boot_id(b: &saman::Blocking) -> io::Result<String> {
        Ok(proc_text(b, "/proc/sys/kernel/random/boot_id")?
            .trim()
            .to_owned())
    }
}

#[cfg(not(any(target_os = "linux", target_os = "android", target_os = "macos")))]
mod os {
    use super::Stat;
    use std::io;

    pub(super) fn stat(_b: &saman::Blocking, _pid: i32) -> io::Result<Stat> {
        Err(io::ErrorKind::Unsupported.into())
    }

    pub(super) fn boot_id(_b: &saman::Blocking) -> io::Result<String> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

/// `/proc/PID/stat`: `pid (comm) state …`, where comm may hold spaces and parens; the fields are counted from after
/// the last `)`. State is field 3, starttime field 22.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn parse_linux_stat(line: &str) -> io::Result<Stat> {
    let bad = || io::Error::new(io::ErrorKind::InvalidData, "unreadable /proc/PID/stat");
    let rest = &line[line.rfind(')').ok_or_else(bad)? + 1..];
    let fields: Vec<&str> = rest.split_whitespace().collect();
    let state = fields.first().ok_or_else(bad)?;
    let start_time = fields
        .get(22 - 3)
        .ok_or_else(bad)?
        .parse()
        .map_err(|_| bad())?;
    Ok(Stat {
        start_time,
        zombie: matches!(*state, "Z" | "X"),
    })
}

#[cfg(target_os = "macos")]
mod os {
    use super::Stat;
    use std::io;

    pub(super) fn stat(_b: &saman::Blocking, pid: i32) -> io::Result<Stat> {
        let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::zeroed();
        let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
        // SAFETY: the buffer is a proc_bsdinfo of `size` bytes, as PROC_PIDTBSDINFO expects.
        // arg 1 finds a zombie too (with 0 one is ESRCH), as `/proc/PID/stat` shows one on Linux
        let n = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTBSDINFO,
                1,
                info.as_mut_ptr().cast(),
                size,
            )
        };
        if n <= 0 {
            let e = io::Error::last_os_error();
            return Err(if e.raw_os_error() == Some(libc::ESRCH) {
                io::ErrorKind::NotFound.into()
            } else {
                e
            });
        }
        if n < size {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "short proc_bsdinfo",
            ));
        }
        // SAFETY: proc_pidinfo filled all `size` bytes.
        let info = unsafe { info.assume_init() };
        Ok(Stat {
            start_time: info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec,
            zombie: info.pbi_status == libc::SZOMB,
        })
    }

    /// `kern.bootsessionuuid`, as the Lisp hub's boot check uses (`kern.boottime` moves when the clock is set).
    pub(super) fn boot_id(_b: &saman::Blocking) -> io::Result<String> {
        let mut buf = [0u8; 64];
        let mut len = buf.len();
        // SAFETY: a NUL-terminated name; `buf` holds `len` bytes and sysctlbyname writes at most that.
        let r = unsafe {
            libc::sysctlbyname(
                c"kern.bootsessionuuid".as_ptr(),
                buf.as_mut_ptr().cast(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        if r != 0 {
            return Err(io::Error::last_os_error());
        }
        let s = &buf[..len.min(buf.len())];
        let s = s.split(|&b| b == 0).next().unwrap_or_default();
        Ok(String::from_utf8_lossy(s).trim().to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `ps -o etime=`: `[[dd-]hh:]mm:ss`.
    fn parse_etime(s: &str) -> u64 {
        let (days, rest) = match s.trim().split_once('-') {
            Some((d, r)) => (d.parse::<u64>().unwrap(), r),
            None => (0, s.trim()),
        };
        rest.split(':')
            .fold(0, |acc, n| acc * 60 + n.parse::<u64>().unwrap())
            + days * 86_400
    }

    /// How long ago `pid` started, in seconds, from our start time.
    fn our_elapsed(b: &saman::Blocking, pid: i32) -> f64 {
        let start = start_time(b, pid).unwrap() as f64;
        #[cfg(target_os = "linux")]
        {
            let uptime: f64 = super::os::proc_text(b, "/proc/uptime")
                .unwrap()
                .split_whitespace()
                .next()
                .unwrap()
                .parse()
                .unwrap();
            let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) } as f64;
            uptime - start / hz
        }
        #[cfg(not(target_os = "linux"))]
        {
            let now = skuld::host_now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs_f64();
            now - start / 1e6
        }
    }

    #[test]
    fn matches_ps() {
        saman::entry(|b| {
            for pid in [std::process::id() as i32, unsafe { libc::getppid() }] {
                let out = std::process::Command::new("ps")
                    .args(["-o", "etime=", "-p", &pid.to_string()])
                    .env("LC_ALL", "C")
                    .output()
                    .unwrap();
                assert!(out.status.success());
                let ps = parse_etime(&String::from_utf8(out.stdout).unwrap()) as f64;
                let ours = our_elapsed(b, pid);
                assert!(
                    (ps - ours).abs() <= 2.0,
                    "pid {pid}: ps says {ps} s, we say {ours} s"
                );
            }
            assert_eq!(
                start_time(b, std::process::id() as i32).unwrap(),
                start_time(b, std::process::id() as i32).unwrap()
            );
        })
        .unwrap();
    }

    #[test]
    fn boot_id_is_stable_and_non_empty() {
        saman::entry(|b| {
            let a = boot_id(b).unwrap();
            assert!(!a.is_empty());
            assert_eq!(a, a.trim());
            assert_eq!(a, boot_id(b).unwrap());
        })
        .unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_stat_line_is_read_after_the_last_paren() {
        saman::entry(|b| {
            // comm may hold spaces and parens; fields count from after the last ')'.
            let rest = (4..=21)
                .map(|n| n.to_string())
                .collect::<Vec<_>>()
                .join(" ");
            let line = format!("42 (a) b (c)) Z {rest} 777 23 24\n");
            assert_eq!(
                parse_linux_stat(&line).unwrap(),
                Stat {
                    start_time: 777,
                    zombie: true
                }
            );
            let line = format!("42 (sleep) S {rest} 778 23 24\n");
            assert_eq!(
                parse_linux_stat(&line).unwrap(),
                Stat {
                    start_time: 778,
                    zombie: false
                }
            );
            assert!(parse_linux_stat("42 (sleep) S 1 2").is_err());
            assert!(stat(b, 0).is_err() && stat(b, -1).is_err());
        })
        .unwrap();
    }
}
