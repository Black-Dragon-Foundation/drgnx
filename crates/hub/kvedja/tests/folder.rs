//! `kvedja::folder`: a command that waits on a file wakes on the OS's word, never on a clock.
//!
//! test-pattern: real folder (F): each case watches a temp folder and changes it for real. Every wait has a bound that
//! fails the test in seconds.

use kvedja::folder::{Folder, Heard};
use std::time::Duration;

const LIMIT: Duration = Duration::from_secs(20);
const SHORT: Duration = Duration::from_millis(50);

#[test]
fn a_new_file_is_a_word_and_a_quiet_folder_is_not() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().expect("dir");
        let (quiet, word) = saman::spawn_blocking("folder-word", move |b| {
            let f = Folder::of(dir.path(), None).expect("watch");
            let quiet = f.word(b, SHORT);
            eitri::replace_file(b, &dir.path().join("dump"), b"x").expect("write");
            (quiet, f.word(b, LIMIT))
        })
        .await
        .expect("task");
        assert_eq!(
            quiet,
            Heard::Bound,
            "nothing changed: only the bound ends the wait"
        );
        assert_eq!(word, Heard::Word);
    });
}

#[test]
fn the_end_of_the_watched_process_is_a_word() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().expect("dir");
        let heard = saman::spawn_blocking("folder-exit", move |b| {
            let mut c = stofn::proc::Command::new("sleep");
            c.arg("600");
            let mut child = c
                .spawn(
                    b,
                    stofn::proc::Io::Null,
                    stofn::proc::Io::Null,
                    stofn::proc::Io::Null,
                )
                .expect("sleep");
            let f = Folder::of(dir.path(), Some((child.id() as i32, LIMIT))).expect("watch");
            child.kill().expect("kill");
            let heard = f.word(b, LIMIT);
            child.wait().expect("reap");
            heard
        })
        .await
        .expect("task");
        assert_eq!(heard, Heard::Exited);
    });
}
