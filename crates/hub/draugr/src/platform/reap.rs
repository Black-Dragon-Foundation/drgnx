//! What the reaper reads of a process group.

/// Whether the leader of group `pgid` is an unreaped zombie and every other process of the group is a zombie too, read
/// from `/proc`: `false` when `/proc` cannot be read, and on any other OS (the group is then waited for as before).
#[cfg(target_os = "linux")]
pub(crate) fn only_zombies(b: &saman::Blocking, pgid: i32) -> bool {
    // only a leader that is itself an unreaped zombie: a group whose members were killed and wait for init to reap them
    // is still going (its leader is gone), and is waited for as before
    let leader_is_zombie = eitri::read_string(
        b,
        std::path::Path::new(&format!("/proc/{pgid}/stat")),
        1 << 16,
    )
    .ok()
    .and_then(|s| {
        s.rsplit_once(')')
            .map(|(_, r)| r.trim_start().starts_with('Z'))
    })
    .unwrap_or(false);
    if !leader_is_zombie {
        return false;
    }
    let Ok(dir) = eitri::fs::read_dir(b, "/proc") else {
        return false;
    };
    for entry in dir.flatten() {
        if !entry
            .file_name()
            .to_string_lossy()
            .bytes()
            .all(|b| b.is_ascii_digit())
        {
            continue;
        }
        // "PID (comm) STATE PPID PGRP ...": comm may hold spaces and parentheses, so cut at the last `)`
        let Ok(stat) = eitri::read_string(b, &entry.path().join("stat"), 1 << 16) else {
            continue; // gone since the listing
        };
        let Some(rest) = stat.rsplit_once(')').map(|(_, r)| r) else {
            return false;
        };
        let mut f = rest.split_whitespace();
        let (state, _ppid, group) = (f.next(), f.next(), f.next());
        if group.and_then(|g| g.parse::<i32>().ok()) == Some(pgid)
            && !matches!(state, Some("Z" | "X"))
        {
            return false;
        }
    }
    true
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn only_zombies(_b: &saman::Blocking, _pgid: i32) -> bool {
    false
}
