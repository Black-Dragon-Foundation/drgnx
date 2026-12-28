//! The streams' store in a numbered folder: the editor's journals and the worktrees stay where they were.

use super::*;
use runstav::stores::{Kind, Numbers, SEAL_KEY, Stores};

/// Each file and folder in DIR, by name.
fn names(b: &saman::Blocking, dir: &Path) -> Vec<String> {
    let mut all: Vec<String> = eitri::fs::read_dir(b, dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    all.sort();
    all
}

/// The file that this process's record of the store files says the streams of STORES need and do not have.
fn told_missing(stores: &Stores) -> Option<PathBuf> {
    let store = stores.file(Kind::Streams);
    urdr::schema::outcomes()
        .into_iter()
        .filter(|o| o.path == store)
        .find_map(|o| match o.opened {
            urdr::schema::Opened::Refused {
                why: urdr::schema::RefuseWhy::Missing(needed),
                ..
            } => Some(needed),
            _ => None,
        })
}

#[test]
fn the_store_moves_to_its_number_and_the_journals_and_worktrees_do_not() {
    saman::entry(|b| {
        run(async {
            let d = tempfile::tempdir().unwrap();
            let stores = Stores::at(
                d.path(),
                d.path().join("hub"),
                Numbers::WITHOUT_STATE_FILE.with(Kind::Streams, 4),
            );
            assert!(Places::of(b, &stores).is_err(), "no store is there");
            assert_eq!(told_missing(&stores), Some(stores.file(Kind::Streams)));
            // the store as an update puts it there: made elsewhere, then the file and the key in the numbered folder
            let made = d.path().join("made");
            Service::open(b, &made, Bus::new(straumr::Limits::default()))
                .unwrap()
                .stop(b);
            let folder = stores.folder(Kind::Streams);
            eitri::fs::create_dir_all(b, folder.parent().unwrap()).unwrap();
            eitri::fs::rename(b, made.join(SEAL_KEY), d.path().join("key")).unwrap();
            eitri::fs::rename(b, &made, &folder).unwrap();
            assert!(Places::of(b, &stores).is_err(), "no key is there");
            assert_eq!(told_missing(&stores), Some(folder.join(SEAL_KEY)));
            assert!(
                !eitri::fs::present(b, folder.join(SEAL_KEY)),
                "none is made"
            );
            eitri::fs::rename(b, d.path().join("key"), folder.join(SEAL_KEY)).unwrap();
            let places = Places::of(b, &stores).unwrap();
            // the store goes away between the look and the open: the open makes none
            let away = d.path().join("away");
            eitri::fs::rename(b, &folder, &away).unwrap();
            let bus = Bus::new(straumr::Limits::default());
            let disks = urdr::disk::Disks::default();
            assert!(Service::open_at(b, places.clone(), bus, &disks).is_err());
            assert!(!eitri::fs::present(b, &folder), "no folder is made");
            eitri::fs::rename(b, &away, &folder).unwrap();
            // the file alone goes away between the look and the open, and the key stays: the open makes none
            let gone: Vec<&str> = ["streams.db", "streams.db-wal", "streams.db-shm"]
                .into_iter()
                .filter(|f| eitri::fs::present(b, folder.join(f)))
                .collect();
            eitri::fs::create_dir_all(b, &away).unwrap();
            for file in &gone {
                eitri::fs::rename(b, folder.join(file), away.join(file)).unwrap();
            }
            let bus = Bus::new(straumr::Limits::default());
            assert!(Service::open_at(b, places.clone(), bus, &disks).is_err());
            assert!(
                !eitri::fs::present(b, folder.join("streams.db")),
                "no file is made"
            );
            for file in &gone {
                eitri::fs::rename(b, away.join(file), folder.join(file)).unwrap();
            }
            let at = places.clone();
            let svc = crate::clock::blocking(move |b| {
                let disks = urdr::disk::Disks::default();
                Service::open_at(b, at, Bus::new(straumr::Limits::default()), &disks)
            })
            .await
            .unwrap()
            .unwrap();
            assert_eq!(told_missing(&stores), None, "it is there again");
            trunk_of(&svc, d.path()).await;
            let root = journal_root(&svc, d.path());
            assert_eq!(
                root,
                runstav::paths::journal_dir_in(&stores.streams_home(), d.path()),
                "the editor finds its journals with no number"
            );
            let w = editor_writer(&svc).await;
            let mut e = Editor::new(b, &root, w, 1, "a.txt", None);
            e.type_text(b, "one\n");
            drop(e);
            svc.intake_once().await.unwrap();
            let s = svc
                .stream_for(Some(TaskId(7)), &main_of(&svc).await)
                .await
                .unwrap();
            let wt = svc.worktree(s, Need::Agent).await.unwrap();
            assert!(wt.starts_with(&places.home), "{}", wt.display());

            assert_eq!(names(b, &places.home), ["journals", "worktrees"]);
            let store = names(b, &places.store);
            for file in ["streams.db", SEAL_KEY] {
                assert!(store.iter().any(|n| n == file), "{file} in {store:?}");
            }
            let segments = |n: &String| eitri::fs::is_dir(b, places.store.join(n));
            assert!(
                store.iter().any(segments),
                "the segments of the trunk: {store:?}"
            );
            for outside in ["journals", "worktrees"] {
                assert!(!store.iter().any(|n| n == outside), "{store:?}");
            }
        })
    })
    .unwrap();
}
