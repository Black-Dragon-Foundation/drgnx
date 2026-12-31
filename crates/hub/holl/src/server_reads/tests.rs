//! The port of the language servers on a real hub front. `servers.here` is off, as on every machine until the user
//! turns it on, so no server starts.
//!
//! test-pattern: real store (D). Nothing sleeps.

use laekr::host::{Host, ServerAsk, ServerWhat};
use runstav::proof::Cap;

use super::*;

/// A front on DIR's work.db.
async fn front(dir: &Path) -> (Arc<Front>, (urdr::Store, urdr::Store)) {
    let work_db = crate::store::WorkDb::spawn(dir.join("work.db")).unwrap();
    let file = dir.join("work.db");
    let coord = crate::clock::blocking(move |b| norn::store::CoordDb::spawn(b, file))
        .await
        .unwrap();
    let f = Arc::new(Front::new(
        Cap::generate().unwrap(),
        dir.join("hub-x.sock"),
        work_db,
        coord,
    ));
    f.start_owners();
    // the port asks the hub for itself, and the deny list, which search has once it is set up over its folders
    f.tool_hub.bind(&f);
    let (store, db) = crate::clock::blocking({
        let dir = dir.to_path_buf();
        move |b| crate::runtime_db::open(b, &dir)
    })
    .await
    .unwrap()
    .unwrap();
    f.gate.open_store(db.clone());
    let kept =
        crate::front::open_projects_tests::with_search(&f, dir, &db, &dir.join("work")).await;
    (f, (store, kept))
}

fn run(test: impl AsyncFnOnce(&Front, PathBuf)) {
    let d = tempfile::tempdir().unwrap();
    saman::entry(|b| {
        eitri::replace_file(b, &d.path().join("a.py"), b"x = 1\n").unwrap();
        saman::block_on_current(async {
            let (f, _stores) = front(d.path()).await;
            test(&f, d.path().to_path_buf()).await;
            f.end_now().await;
        });
    })
    .unwrap();
}

// Proves: an agent gets the reason why no type is known, and what turns a server on.
#[test]
fn type_with_no_server_gives_the_reason() {
    run(async |f, root| {
        let err = type_of(f, &root, None, "a.py", 1, "x").await.unwrap_err();
        assert!(err.to_string().contains("drgnx servers allow"), "{err}");
        let err = type_of(f, &root, None, "a.md", 1, "x").await.unwrap_err();
        assert!(err.to_string().contains("no pack"), "{err}");
    });
}

// Proves: no type is asked of a file that the user keeps out, also when no server could run.
#[test]
fn type_of_a_file_that_is_kept_out_is_refused() {
    run(async |f, root| {
        let err = type_of(f, &root, None, ".env", 1, "x").await.unwrap_err();
        assert!(err.to_string().contains("kept out"), "{err}");
    });
}

// Proves: the change tools learn over the real port that a server cannot run, which one, and get no answer of it.
#[test]
fn the_port_says_which_server_cannot_run_and_answers_nothing() {
    run(async |f, root| {
        let why = Host::server_here(f, &root, &root.join("a.py"))
            .await
            .unwrap_err();
        assert!(why.contains("does not run"), "{why}");
        assert!(why.contains("drgnx servers allow"), "{why}");
        let none = Host::server_here(f, &root, &root.join("a.md")).await;
        assert_eq!(none, Err(String::new()));
        let ask = ServerAsk {
            root: root.clone(),
            path: root.join("a.py"),
            line: 0,
            column: 0,
            what: ServerWhat::Definition,
            texts: Arc::default(),
        };
        let err = Host::server_ask(f, ask).await.unwrap_err();
        assert!(err.message().contains("drgnx servers allow"), "{err}");
    });
}

// Proves: the answer of `search/usages` says why no server confirms a use.
#[test]
fn usages_with_no_server_say_why() {
    run(async |f, root| {
        let def = json!({"path": "a.py", "line_start": 1, "line_end": 1});
        let mut answer = json!({"defined": [def]});
        let params = json!({"root": root, "name": "x"});
        mark_usages(f, &params, &mut answer).await;
        let why = answer["no_types"].as_str().unwrap_or_default();
        assert!(why.contains("drgnx servers allow"), "{answer}");
    });
}
