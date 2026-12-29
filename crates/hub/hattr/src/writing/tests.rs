//! A settings file that a program writes in place is taken whole or not at all.
//!
//! test-pattern: C. The test holds the program's save between its steps, and each look takes the OS's queued events first
//! (`eitri::watch::flush`): no wait and no clock. The events are the OS's own.

use super::*;
use crate::{FileState, Settings, load};
use std::io::{Seek, SeekFrom, Write};
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;

/// TEXT as the whole of FILE, in one step (another file takes the name).
fn replace(b: &saman::Blocking, file: &Path, text: &str) {
    eitri::fs::write(b, file, text).unwrap();
    eitri::fs::set_permissions(b, file, std::fs::Permissions::from_mode(0o600)).unwrap();
}

/// Settings on a config folder whose `settings.toml` is TEXT, read once, and followed by a watch of the folder.
struct Rig {
    settings: Arc<Settings>,
    file: PathBuf,
    _watch: eitri::watch::Watch,
    _store: Box<dyn std::any::Any>,
    _dirs: [tempfile::TempDir; 2],
}

impl Rig {
    fn new(b: &saman::Blocking, text: &str) -> Rig {
        let (config, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let file = config.path().join(FILE);
        replace(b, &file, text);
        let (store, db) = vitni::runtime_db::open(b, data.path()).unwrap();
        let settings = Arc::new(Settings::new());
        settings.open(config.path().to_path_buf(), db);
        let told = settings.writing().clone();
        let watch = eitri::watch::watch_with(
            eitri::watch::Spec {
                path: config.path().to_path_buf(),
                kinds: KINDS,
                recursive: false,
            },
            move |ev| told.heard(&ev),
        )
        .unwrap();
        Rig {
            settings,
            file,
            _watch: watch,
            _store: Box::new(store),
            _dirs: [config, data],
        }
    }

    /// The settings read again when a file changed: the notices.
    fn refresh(&self) -> Vec<serde_json::Value> {
        saman::block_on_current(async {
            let owners = saman::tree::Tree::strict("hattr-writing", saman::tree::Mode::Together);
            self.settings.start_turns(&owners);
            let told = self.settings.refresh().await;
            owners.stop(&saman::Cancel::new()).await;
            told
        })
    }

    fn closes(&self) -> bool {
        self.settings.current().loaded.values.work_only_user_closes
    }

    fn state(&self) -> FileState {
        self.settings.current().loaded.file
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
#[test]
fn a_file_written_in_place_keeps_its_values_until_it_is_closed() {
    saman::entry(|b| {
        let r = Rig::new(b, "work.only-user-closes = true\n");
        assert!(r.refresh().is_empty());
        assert!(r.closes());

        let mut save = eitri::open_existing(b, &r.file).unwrap();
        save.set_len(0).unwrap();
        assert!(!r.settings.files_changed(b), "empty for a moment");
        assert!(r.refresh().is_empty());
        assert!(r.closes(), "not the default");
        save.write_all(b"work.only-user-cl").unwrap();
        assert!(r.refresh().is_empty(), "half a text is no problem");
        assert!(r.closes());
        assert_eq!(r.state(), FileState::Ok);

        save.set_len(0).unwrap();
        save.seek(SeekFrom::Start(0)).unwrap();
        save.write_all(b"work.only-user-closes = false\n").unwrap();
        assert!(r.closes(), "the program is not done");
        drop(save);
        assert!(r.settings.files_changed(b), "saved");
        assert!(r.refresh().is_empty());
        assert!(!r.closes());
        assert!(!r.settings.files_changed(b));
    })
    .unwrap();
}

/// Another file changes while one is being written: the reload takes the other one only, and the problem that the first one
/// had stays, so it is not told twice.
#[cfg(any(target_os = "linux", target_os = "android"))]
#[test]
fn a_read_beside_a_file_that_is_being_written_takes_the_others() {
    saman::entry(|b| {
        let broken = "work.only-user-closes = \n";
        let r = Rig::new(b, broken);
        assert_eq!(r.refresh().len(), 1, "a file that does not parse");
        assert_eq!(r.state(), FileState::Failed);

        let mut save = eitri::open_existing(b, &r.file).unwrap();
        save.set_len(0).unwrap();
        let machine = r.file.with_file_name(MACHINE_FILE);
        replace(b, &machine, "work.only-user-closes = true\n");
        assert!(r.settings.files_changed(b), "the machine's file");
        assert!(r.refresh().is_empty());
        assert!(r.closes(), "the machine's file is taken");
        assert_eq!(r.state(), FileState::Failed, "what was known of the other");
        assert_eq!(r.settings.current().loaded.problems.len(), 1);

        save.write_all(broken.as_bytes()).unwrap();
        drop(save);
        assert!(r.settings.files_changed(b), "the save is done");
        assert!(r.refresh().is_empty(), "the same problem is not told again");
        assert_eq!(r.settings.current().loaded.problems.len(), 1);
    })
    .unwrap();
}

/// The save begins and ends between the read's first byte and its last look: what was read is thrown away, and the same
/// call reads the saved text.
#[cfg(any(target_os = "linux", target_os = "android"))]
#[test]
fn a_save_during_the_read_is_seen() {
    saman::entry(|b| {
        let r = Rig::new(b, "work.only-user-closes = true\n");
        let mut reads = 0;
        let got = r.settings.writing().whole(&r.file, || {
            reads += 1;
            if reads > 1 {
                return load::read_checked(b, &r.file);
            }
            let mut save = eitri::open_existing(b, &r.file).unwrap();
            save.set_len(0).unwrap();
            let half = load::read_checked(b, &r.file);
            save.write_all(b"a = 1\n").unwrap();
            half
        });
        assert_eq!(got.unwrap().unwrap(), b"a = 1\n");
        assert_eq!(reads, 2);
    })
    .unwrap();
}

/// A watch that begins during the read (the hub's own, on a folder that it just made), or another file that takes the name:
/// no program is writing, so the call reads again and does not refuse. A write that has not ended refuses.
#[test]
fn only_a_write_that_has_not_ended_refuses_a_read() {
    let file = Path::new("/none/settings.toml");
    let ev = |kinds| Event {
        path: file.to_path_buf(),
        kinds,
        ..Event::default()
    };
    let reads_with = |during: &dyn Fn(&Writing)| {
        let w = Writing::default();
        let mut reads = 0;
        let got = w.whole(file, || {
            reads += 1;
            if reads == 1 {
                during(&w);
            }
            Ok(reads)
        });
        (got, reads)
    };
    let (got, reads) = reads_with(&|w| w.begins());
    assert_eq!((got.unwrap(), reads), (2, 2), "a new watch");
    let (got, reads) = reads_with(&|w| w.heard(&ev(Kinds::MOVED_IN)));
    assert_eq!((got.unwrap(), reads), (2, 2), "another file has the name");
    if Kinds::CLOSE_IS_TOLD {
        let (got, reads) = reads_with(&|w| w.heard(&ev(Kinds::MODIFY)));
        assert_eq!(got.unwrap_err().kind(), villa::Kind::Unavailable);
        assert_eq!(reads, 1);
    }
}

/// A new watch, or a loss of events: a close may have been missed, so nothing waits for it.
#[test]
fn a_new_watch_holds_no_file_to_be_open() {
    let w = Writing::default();
    let file = Path::new("/none/settings.toml");
    let ev = |kinds| Event {
        path: file.to_path_buf(),
        kinds,
        ..Event::default()
    };
    for end in [Kinds::OVERFLOW, Kinds::MOVED_IN, Kinds::REMOVE] {
        w.heard(&ev(Kinds::MODIFY));
        assert_eq!(w.open(file), Kinds::CLOSE_IS_TOLD);
        w.heard(&ev(Kinds::ATTRIB));
        assert_eq!(w.open(file), Kinds::CLOSE_IS_TOLD, "a change of the mode");
        w.heard(&ev(end));
        assert!(!w.open(file), "{end:?}");
    }
    w.heard(&ev(Kinds::MODIFY));
    w.begins();
    assert!(!w.open(file));
}
