//! What a process group has done so far: one number that grows whenever a member works. [`crate::run::run_supervised`]
//! reads it at the end of each window to tell a slow process that works from one that hangs.
//!
//! Linux: the CPU ticks (`utime` + `stime`, fields 14 and 15 of `/proc/PID/stat`) and the bytes read and written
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
        total = total.saturating_add(ticks);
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
    fn the_io_text_gives_what_was_read_and_written() {
        let io = "rchar: 10\nwchar: 5\nsyscr: 3\nread_bytes: 99\n";
        assert_eq!(io_bytes(io), 15);
    }
}
