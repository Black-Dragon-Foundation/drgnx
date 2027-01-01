//! Which process has the stores open, as `/proc/locks` tells.

use super::*;
use std::path::Path;

/// The stores under DIR that the process PID has open, by their paths. SQLite holds a lock on the `-shm` file of a store as
/// long as a process has it open, and `/proc/locks` names the process of each lock. (The list of the open files of the hub and
/// its services is closed to other processes.)
fn stores_of(b: &saman::Blocking, dir: &Path, pid: u32) -> Vec<String> {
    use std::os::unix::fs::MetadataExt as _;
    // `1: POSIX  ADVISORY  READ 1234 00:2f:5678 128 128`
    let file = crate::support::platform::proc("locks");
    let locks = eitri::read_string(b, &file, 1 << 20).unwrap();
    let held: Vec<u64> = locks
        .lines()
        .filter_map(|line| {
            let words: Vec<&str> = line.split_whitespace().collect();
            let at = words.iter().position(|w| *w == pid.to_string())?;
            words.get(at + 1)?.rsplit(':').next()?.parse().ok()
        })
        .collect();
    let (mut dirs, mut open) = (vec![dir.to_path_buf()], Vec::new());
    while let Some(dir) = dirs.pop() {
        for entry in eitri::fs::read_dir(b, dir).unwrap().flatten() {
            let path = entry.path();
            // one that is gone by now is no store
            let Ok(is) = eitri::fs::symlink_metadata(b, &path) else {
                continue;
            };
            if is.is_dir() {
                dirs.push(path);
            } else if held.contains(&is.ino())
                && let Some(store) = path.to_string_lossy().strip_suffix("-shm")
            {
                open.push(store.to_owned());
            }
        }
    }
    open.sort();
    open
}

/// Pattern C. One process writes the stores of the search: its own. The hub has none of them open, also after it answered.
#[test]
fn only_the_process_of_the_search_has_its_stores_open() {
    saman::entry(|b| {
        let root = Root::new(b);
        let (proj, _wt) = project(b, &root);
        let (hub, c) = ready(b, &root);
        let mut asks = Asks::new(c);
        let pid = running(&mut asks, 0);
        asks.indexed(&proj, "quokka_dig");
        let has = |open: &[String], part: &str| open.iter().any(|at| at.contains(part));
        let of_search = stores_of(b, root.dir.path(), pid);
        assert!(has(&of_search, "/search.db"), "{of_search:?}");
        assert!(has(&of_search, "/code/"), "{of_search:?}");
        let of_hub = stores_of(b, root.dir.path(), hub.pid());
        assert!(has(&of_hub, "/runtime.db"), "{of_hub:?}");
        let both = of_hub.iter().any(|at| of_search.contains(at));
        assert!(!both, "the hub: {of_hub:?}, its search: {of_search:?}");
        hub.end(b);
    })
    .unwrap();
}
