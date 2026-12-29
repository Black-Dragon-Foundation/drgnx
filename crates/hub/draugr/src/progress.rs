//! What a process group has done so far: one number that grows whenever a member works. [`crate::run::run_supervised`]
//! reads it at the end of each window to tell a slow process that works from one that hangs.
//!
//! Linux: the CPU time (the nanoseconds of `/proc/PID/schedstat`, else the ticks `utime` + `stime`, fields 14 and 15 of
//! `/proc/PID/stat`) and the bytes read and written
//! (`rchar` + `wchar` of `/proc/PID/io`) of every process whose group is the one asked for.
//!
//! macOS: the CPU time (`ri_user_time` + `ri_system_time` of `proc_pid_rusage`) and the disk bytes read and written of
//! the same members (`proc_listpgrppids`). The kernel counts no bytes of pipes or sockets there, and the CPU time is in
//! its own units (mach absolute time on Apple silicon): only a change of the number is read, so no unit is converted.
//!
//! Other platforms read none.

/// The groups that [`group_work`] was asked about: a test sees by it that a run read no list of processes.
#[cfg(all(test, any(target_os = "linux", target_os = "android")))]
pub(crate) static GROUPS_READ: std::sync::Mutex<Vec<i32>> = std::sync::Mutex::new(Vec::new());

/// The work of the members of group PGID so far; none where it cannot be read (no `/proc`).
#[cfg(any(target_os = "linux", target_os = "android"))]
pub fn group_work(b: &saman::Blocking, pgid: i32) -> Option<u64> {
    #[cfg(test)]
    saman::lock(&GROUPS_READ).push(pgid);
    let entries = eitri::fs::read_dir(b, "/proc").ok()?;
    let mut total = 0u64;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid) = name
            .to_str()
            .filter(|n| n.bytes().all(|c| c.is_ascii_digit()))
        else {
            continue;
        };
        let Ok(stat) = eitri::read_string(
            b,
            std::path::Path::new(&format!("/proc/{pid}/stat")),
            eitri::SMALL_FILE,
        ) else {
            continue;
        };
        let Some((group, ticks)) = parse_stat(&stat) else {
            continue;
        };
        if group == pgid {
            total = total.saturating_add(member_work(b, pid, ticks));
        }
    }
    Some(total)
}

/// [`group_work`] at the start of a child, which leads the group PGID and is alone in it: its own files, no look at the other
/// processes. A runner asks systemd and podman many times a minute, and most of them end in their first window: for each one
/// the whole list was read (the desktop, 2026-12-29: 500 folders and 660 processes, 362,053 reads in one start of `serve`).
#[cfg(any(target_os = "linux", target_os = "android"))]
pub fn leader_work(b: &saman::Blocking, pgid: i32) -> Option<u64> {
    let stat = eitri::read_string(
        b,
        std::path::Path::new(&format!("/proc/{pgid}/stat")),
        eitri::SMALL_FILE,
    )
    .ok()?;
    let (_, ticks) = parse_stat(&stat)?;
    Some(member_work(b, pgid, ticks))
}

/// [`group_work`] at the start of a child: here the kernel lists the members of one group, so it is that.
#[cfg(not(any(target_os = "linux", target_os = "android")))]
pub fn leader_work(b: &saman::Blocking, pgid: i32) -> Option<u64> {
    group_work(b, pgid)
}

/// The work of process PID, whose `stat` says TICKS of CPU time: its nanoseconds on a CPU and its bytes read and written.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn member_work(b: &saman::Blocking, pid: impl std::fmt::Display, ticks: u64) -> u64 {
    // the CPU time in nanoseconds where the kernel keeps it: a tick is 10 ms, and a child that works on a busy
    // machine can get less than one tick in a short window (the c46 gate: a shell loop read as hung at 3.5 s)
    let cpu = eitri::read_string(
        b,
        std::path::Path::new(&format!("/proc/{pid}/schedstat")),
        eitri::SMALL_FILE,
    )
    .ok()
    .and_then(|s| parse_schedstat(&s))
    .unwrap_or(ticks);
    let io = eitri::read_string(
        b,
        std::path::Path::new(&format!("/proc/{pid}/io")),
        eitri::SMALL_FILE,
    );
    cpu.saturating_add(io.map_or(0, |io| io_bytes(&io)))
}

/// The work of the members of group PGID so far; none where the kernel gives no list of them. A member that ends between
/// two readings takes its part out of the number: that is a change too, so it gives the group one more window.
#[cfg(target_os = "macos")]
pub fn group_work(_b: &saman::Blocking, pgid: i32) -> Option<u64> {
    let mut pids = vec![0 as libc::pid_t; 256];
    let members = loop {
        let bytes = i32::try_from(std::mem::size_of_val(pids.as_slice())).ok()?;
        // SAFETY: a buffer of BYTES bytes
        let n = unsafe { libc::proc_listpgrppids(pgid, pids.as_mut_ptr().cast(), bytes) };
        let n = usize::try_from(n).ok()?;
        // a full buffer may hold only a part of the group
        if n < pids.len() {
            break n;
        }
        pids.resize(pids.len() * 2, 0);
    };
    let mut total = 0u64;
    for &pid in &pids[..members] {
        // SAFETY: a zeroed rusage_info_v2 is a valid value of it
        let mut ru: libc::rusage_info_v2 = unsafe { std::mem::zeroed() };
        // SAFETY: a rusage_info_v2 to fill, the flavor naming it
        let r = unsafe {
            libc::proc_pid_rusage(
                pid,
                libc::RUSAGE_INFO_V2,
                (&mut ru as *mut libc::rusage_info_v2).cast(),
            )
        };
        // a member that has ended since the list gives nothing
        if r != 0 {
            continue;
        }
        for part in [
            ru.ri_user_time,
            ru.ri_system_time,
            ru.ri_diskio_bytesread,
            ru.ri_diskio_byteswritten,
        ] {
            total = total.saturating_add(part);
        }
    }
    Some(total)
}

/// No other platform says what a process did: the window's end is the end.
#[cfg(not(any(target_os = "linux", target_os = "android", target_os = "macos")))]
pub fn group_work(_b: &saman::Blocking, _pgid: i32) -> Option<u64> {
    None
}

/// `(process group, utime + stime)` of a `/proc/PID/stat` line: the fields are counted from after the last `)`, where
/// state is field 3.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn parse_stat(line: &str) -> Option<(i32, u64)> {
    let rest = &line[line.rfind(')')? + 1..];
    let fields: Vec<&str> = rest.split_whitespace().collect();
    let group = fields.get(5 - 3)?.parse().ok()?;
    let utime: u64 = fields.get(14 - 3)?.parse().ok()?;
    let stime: u64 = fields.get(15 - 3)?.parse().ok()?;
    Some((group, utime.saturating_add(stime)))
}

/// The nanoseconds on a CPU of a `/proc/PID/schedstat` line (its first field).
#[cfg(any(target_os = "linux", target_os = "android"))]
fn parse_schedstat(line: &str) -> Option<u64> {
    line.split_whitespace().next()?.parse().ok()
}

/// `rchar` + `wchar` of a `/proc/PID/io` text.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn io_bytes(text: &str) -> u64 {
    text.lines()
        .filter_map(|l| {
            let (key, value) = l.split_once(':')?;
            matches!(key, "rchar" | "wchar")
                .then(|| value.trim().parse::<u64>().ok())
                .flatten()
        })
        .fold(0, u64::saturating_add)
}

#[cfg(all(test, any(target_os = "linux", target_os = "android")))]
mod tests {
    use super::*;

    #[test]
    fn a_stat_line_gives_its_group_and_its_cpu_ticks_whatever_the_name_holds() {
        let line = "42 (a b) c) S 1 77 77 0 -1 4194560 100 0 0 0 5 7 0 0 20 0 1 0 100 1000 10 18446744073709551615";
        assert_eq!(parse_stat(line), Some((77, 12)));
        assert_eq!(parse_stat("garbage"), None);
    }

    #[test]
    fn a_schedstat_line_gives_its_cpu_nanoseconds() {
        assert_eq!(parse_schedstat("123456789 2000 7\n"), Some(123_456_789));
        assert_eq!(parse_schedstat(""), None);
    }

    /// [D] (this process, which has run) The work of one process comes from its own files; a process that is not there has none.
    #[test]
    fn the_work_of_a_leader_comes_from_its_own_files() {
        saman::entry(|b| {
            let me = i32::try_from(std::process::id()).unwrap();
            assert!(leader_work(b, me).is_some_and(|w| w > 0));
            assert_eq!(leader_work(b, i32::MAX), None);
        })
        .unwrap();
    }

    #[test]
    fn the_io_text_gives_what_was_read_and_written() {
        let io = "rchar: 10\nwchar: 5\nsyscr: 3\nread_bytes: 99\n";
        assert_eq!(io_bytes(io), 15);
    }
}
