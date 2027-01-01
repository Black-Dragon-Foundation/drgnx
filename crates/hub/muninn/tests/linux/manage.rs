//! The store connections a project holds, as the Linux kernel lists this process's open files.

use super::*;

/// The files of DIR this process holds open (a connection of a store, its WAL or its shared-memory file).
fn open_files_under(b: &saman::Blocking, dir: &Path) -> Vec<PathBuf> {
    let dir = eitri::fs::canonicalize(b, dir).unwrap();
    let mut held: Vec<PathBuf> = eitri::fs::read_dir(b, "/proc/self/fd")
        .unwrap()
        .filter_map(|e| eitri::fs::read_link(b, e.ok()?.path()).ok())
        .filter(|p| p.starts_with(&dir))
        .collect();
    held.sort();
    held
}

/// Pattern C. When `Project::close` returns, no connection of the project is open: its read pool is closed with its store
/// thread, so the next hub (a project opened on the file) never waits for a file an old connection still holds. A read
/// that begins after the close is refused (`Closed`), and opens none.
#[test]
fn a_closed_project_holds_no_connection_on_its_file() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (home, state) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let root = repo(b, home.path(), "a", 5, false);
            let id = ident("main");
            let e = Gated::new(SourceKind::Embed, &id, None);
            let permits = Arc::new(Semaphore::new(100));
            let p = open(
                b,
                home.path(),
                state.path(),
                &root,
                vec![e.clone()],
                &no_power(),
                &permits,
            )
            .await;
            p.start_tier2();
            until(&p, "done", |t| *t == Tier2::Idle).await;
            assert_eq!(missing(&p, &id).await, 0);
            assert!(
                !open_files_under(b, &state.path().join("code")).is_empty(),
                "a project in use holds its store's connections"
            );
            p.close().await;
            assert_eq!(
                open_files_under(b, &state.path().join("code")),
                Vec::<PathBuf>::new(),
                "a closed project holds a connection on its file"
            );
            // the project is still held by this test: a read after the close is refused and opens no connection
            assert!(
                p.store()
                    .snapshot_planned(hrafn::View::Base, hrafn::ngram::Need::Any)
                    .await
                    .is_err(),
                "a read after the close was answered"
            );
            assert_eq!(
                open_files_under(b, &state.path().join("code")),
                Vec::<PathBuf>::new(),
                "a read after the close opened a connection"
            );
        })
    })
    .unwrap()
}
