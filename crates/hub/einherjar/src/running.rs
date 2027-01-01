//! Which sessions of other programs run now, from the notes that the programs themselves write (`minni::Program`).
//! They are read at each question and kept nowhere: the program is their one writer. drgnx takes no lock there and
//! opens no other file than `PID.json`.

use fylgja::past::{PROGRAMS, Provider, Roots, Running};

/// A note is a few hundred bytes; a longer file is not one.
const MAX_NOTE: u64 = 64 * 1024;

/// Each session that a process of a program has open now, of the programs that ROOTS reads. A note counts only while
/// its process lives and started when the note says.
pub fn running(b: &saman::Blocking, roots: &Roots) -> Vec<(Provider, Running)> {
    let mut all = Vec::new();
    for program in PROGRAMS {
        let provider = program.provider();
        let (Some(notes), Some(root)) = (program.notes(), roots.root(provider)) else {
            continue;
        };
        let Ok(listed) = eitri::fs::read_dir(b, root.join(notes)) else {
            continue;
        };
        for e in listed.flatten() {
            let name = e.file_name();
            let pid = name.to_str().and_then(|n| n.strip_suffix(".json"));
            let Some(pid) = pid.and_then(|p| p.parse::<u32>().ok()) else {
                continue;
            };
            // never through a link, and never a file of another kind
            if !e.file_type().is_ok_and(|t| t.is_file()) {
                continue;
            }
            let Ok(text) = eitri::read_string(b, &e.path(), MAX_NOTE) else {
                continue;
            };
            let Some(note) = program.running(text.as_bytes()) else {
                continue;
            };
            let started = i32::try_from(pid)
                .ok()
                .and_then(|p| draugr::starttime::running_start_time(b, p));
            if note.pid == pid && started.is_some_and(|t| note.start == t.to_string()) {
                all.push((provider, note));
            }
        }
    }
    all.sort_by(|a, b| a.1.session.cmp(&b.1.session));
    all
}

#[cfg(test)]
mod tests {
    use super::*;
    use fylgja::past::Now;

    /// Proves: a note counts only while its process lives with the start it names, and no other file is read.
    #[test]
    fn a_note_counts_only_for_the_process_that_wrote_it() {
        saman::entry(|b| {
            let home = tempfile::tempdir().unwrap();
            let roots = Roots::of(home.path(), |_| None);
            let dir = home.path().join(".claude/sessions");
            eitri::fs::create_dir_all(b, &dir).unwrap();
            let me = std::process::id();
            let start = draugr::starttime::running_start_time(b, me as i32).unwrap();
            let note = |pid: u32, start: u64, id: &str| {
                format!(
                    r#"{{"pid":{pid},"procStart":"{start}","sessionId":"{id}","status":"busy"}}"#
                )
            };
            let file = dir.join(format!("{me}.json"));
            eitri::fs::write(b, &file, note(me, start, "here")).unwrap();
            // a note under a name that is not its process, and one of a file that is no note
            eitri::fs::write(b, dir.join("999999999.json"), note(me, start, "other")).unwrap();
            eitri::fs::write(b, dir.join(format!("{me}.key")), note(me, start, "key")).unwrap();
            let found = running(b, &roots);
            assert_eq!(found.len(), 1, "{found:?}");
            assert_eq!(found[0].1.session, "here");
            assert_eq!(found[0].1.now, Now::Works);
            // the same pid that started at another time is another process
            eitri::fs::write(b, &file, note(me, start + 1, "here")).unwrap();
            assert_eq!(running(b, &roots), []);
        })
        .unwrap();
    }
}
