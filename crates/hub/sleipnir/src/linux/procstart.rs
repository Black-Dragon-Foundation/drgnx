//! A process's start time: what tells a live process from a reused pid. A pid with the start time read at its launch
//! is the same process only while its start time still reads the same.

use std::io;
use std::path::Path;

/// Whether process PID is still the one that started at START_TIME ([`start_time`]): a reused pid is not alive.
pub fn alive(b: &saman::Blocking, pid: u32, start_time: u64) -> bool {
    self::start_time(b, pid).is_ok_and(|t| t == start_time)
}

/// [`alive`] under the proc root PROC.
pub fn alive_in(b: &saman::Blocking, proc_root: &Path, pid: u32, start_time: u64) -> bool {
    start_time_in(b, proc_root, pid).is_ok_and(|t| t == start_time)
}

/// The start time of process PID, as [`alive`] compares it: `/proc/<pid>/stat` field 22 (clock ticks since boot).
#[cfg(target_os = "linux")]
pub fn start_time(b: &saman::Blocking, pid: u32) -> io::Result<u64> {
    start_time_in(b, Path::new("/proc"), pid)
}

/// The start time of process PID, as [`alive`] compares it: `proc_pidinfo`'s start, in microseconds since the epoch.
#[cfg(target_os = "macos")]
pub fn start_time(_b: &saman::Blocking, pid: u32) -> io::Result<u64> {
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: a buffer of SIZE bytes for one proc_bsdinfo
    let n = unsafe {
        libc::proc_pidinfo(
            pid as libc::c_int,
            libc::PROC_PIDTBSDINFO,
            0,
            (&mut info as *mut libc::proc_bsdinfo).cast(),
            size,
        )
    };
    if n != size {
        return Err(io::Error::last_os_error());
    }
    Ok(info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec)
}

fn start_time_in(b: &saman::Blocking, proc_root: &Path, pid: u32) -> io::Result<u64> {
    let stat = eitri::read_string(
        b,
        std::path::Path::new(&proc_root.join(pid.to_string()).join("stat")),
        eitri::SMALL_FILE,
    )?;
    parse_start_time(&stat)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "an unreadable /proc stat"))
}

/// Field 22 of a `/proc/<pid>/stat` line. The command name (field 2) is in parentheses and may hold spaces and
/// parentheses itself, so the fields are counted after the last `)`.
pub fn parse_start_time(stat: &str) -> Option<u64> {
    let rest = &stat[stat.rfind(')')? + 1..];
    // after the name: field 3 (state) is the first, so field 22 is the 20th
    rest.split_whitespace().nth(19)?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// [D] `/proc/<pid>/stat` with a command name holding spaces and parentheses.
    #[test]
    fn the_start_time_is_field_22() {
        saman::entry(|b| {
        let stat = "4242 (a (b) c) S 1 4242 4242 0 -1 4194560 100 0 0 0 1 2 0 0 20 0 1 0 987654 1000 10 0\n";
        assert_eq!(parse_start_time(stat), Some(987654));
        assert_eq!(parse_start_time("garbage"), None);
        // this process, read twice, is alive; with another start time it is not
        let me = std::process::id();
        let t = start_time(b, me).unwrap();
        assert!(alive(b, me, t));
        assert!(!alive(b, me, t + 1));
    }).unwrap();
    }
}
