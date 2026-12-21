//! What a process group has done so far: one number that grows whenever a member works. [`crate::run::run_supervised`]
//! reads it at the end of each window to tell a slow process that works from one that hangs.
//!
//! Linux: the CPU time (the nanoseconds of `/proc/PID/schedstat`, else the ticks `utime` + `stime`, fields 14 and 15 of
//! `/proc/PID/stat`) and the bytes read and written
//! (`rchar` + `wchar` of `/proc/PID/io`) of every process whose group is the one asked for. Other platforms read none.

/// The work of the members of group PGID so far; none where it cannot be read (no `/proc`).
#[cfg(any(target_os = "linux", target_os = "android"))]
pub fn group_work(b: &saman::Blocking, pgid: i32) -> Option<u64> {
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
        if group != pgid {
            continue;
        }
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
        total = total.saturating_add(cpu);
        if let Ok(io) = eitri::read_string(
            b,
            std::path::Path::new(&format!("/proc/{pid}/io")),
            eitri::SMALL_FILE,
        ) {
            total = total.saturating_add(io_bytes(&io));
        }
    }
    Some(total)
}

/// No platform but Linux says what a process did: the window's end is the end.
#[cfg(not(any(target_os = "linux", target_os = "android")))]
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

    #[test]
    fn the_io_text_gives_what_was_read_and_written() {
        let io = "rchar: 10\nwchar: 5\nsyscr: 3\nread_bytes: 99\n";
        assert_eq!(io_bytes(io), 15);
    }
}
