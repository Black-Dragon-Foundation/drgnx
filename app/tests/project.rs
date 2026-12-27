//! Opening a project or a file (`drgnx::project`) and the recent list.
//! test-pattern: real files in a temp folder, real links; the hub link is a socket nobody listens on.

use drgnx::frame::App;
use drgnx::project::{Project, Recent};
use drgnx::settings::Files;
use serde_json::json;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Each test is a sync body on the test's own thread, which holds the blocking token B (`saman::entry`), as the UI
/// thread does. A body that needs a pool makes one and hands it back after its apps: the apps are dropped first.
macro_rules! tests {
    ($(fn $name:ident($b:ident) $body:block)*) => {
        $(
            #[test]
            fn $name() {
                saman::entry(|$b: &saman::Blocking| {
                    let _apps = $body;
                })
                .unwrap();
            }
        )*
    };
}

fn folder(b: &saman::Blocking, p: &Path) -> PathBuf {
    eitri::fs::create_dir_all(b, p).unwrap();
    eitri::fs::canonicalize(b, p).unwrap()
}

tests! {
fn remember_knows_a_root_through_a_symlink(b) {
    let d = tempfile::tempdir().unwrap();
    let real = folder(b, &d.path().join("real"));
    let link = d.path().join("link");
    eitri::fs::symlink(b, &real, &link).unwrap();
    let recent = Recent::at(d.path().join("state").join("recent.toml"));
    recent.remember(b, &link).unwrap();
    recent.remember(b, &real).unwrap();
    assert_eq!(recent.list(b).unwrap(), vec![real.clone()], "one root, named once");
    // a second root goes first, and the first moves to the front again when it is opened again
    let other = folder(b, &d.path().join("other"));
    recent.remember(b, &other).unwrap();
    assert_eq!(recent.list(b).unwrap(), vec![other.clone(), real.clone()]);
    recent.remember(b, &link).unwrap();
    assert_eq!(recent.list(b).unwrap(), vec![real, other]);
}

// Proves: the write after an open reads nothing of the root, which is canonical already: a root on a mount that hangs
// does not hold the jobs behind it.
fn a_canonical_root_is_remembered_with_no_call_on_it(b) {
    let d = tempfile::tempdir().unwrap();
    let root = folder(b, &d.path().join("root"));
    let recent = Recent::at(d.path().join("recent.toml"));
    let looked = crate::common::calls_here(b, &root, || {
        recent.remember_canonical(b, &root).unwrap();
    });
    assert!(!looked, "the write looked at the root");
    assert_eq!(recent.list(b).unwrap(), vec![root]);
}

fn a_broken_list_uses_the_last_good_copy(b) {
    let d = tempfile::tempdir().unwrap();
    let (pa, pb) = (folder(b, &d.path().join("a")), folder(b, &d.path().join("b")));
    let file = d.path().join("recent.toml");
    let recent = Recent::at(file.clone());
    recent.remember(b, &pa).unwrap();
    recent.remember(b, &pb).unwrap();
    // the file is cut short by something outside
    eitri::fs::write(b, &file, "schema = 1\n[[project\npath = ").unwrap();
    assert_eq!(recent.list(b).unwrap(), vec![pb.clone(), pa.clone()]);
    // the next write replaces the damage and keeps what was good
    let pc = folder(b, &d.path().join("c"));
    recent.remember(b, &pc).unwrap();
    assert_eq!(recent.list(b).unwrap(), vec![pc, pb, pa]);
    // with no copy at all, damage is an error that names the file
    let lone = d.path().join("lone.toml");
    eitri::fs::write(b, &lone, "schema = [").unwrap();
    let e = Recent::at(lone).list(b).unwrap_err();
    assert!(e.detail().unwrap_or("").contains("lone.toml:1:"), "{e:?}");
}

fn two_opens_at_once_both_land(b) {
    let d = tempfile::tempdir().unwrap();
    let recent = Arc::new(Recent::at(d.path().join("recent.toml")));
    let roots: Vec<PathBuf> = (0..16).map(|i| folder(b, &d.path().join(format!("p{i}")))).collect();
    // each open on a thread of its own, all at once
    let threads: Vec<_> = roots
        .iter()
        .map(|r| {
            let (recent, r) = (recent.clone(), r.clone());
            saman::spawn_thread("test:remember", move |b| recent.remember(b, &r)).unwrap()
        })
        .collect();
    for t in threads {
        saman::join(b, t).unwrap().unwrap();
    }
    let mut got = recent.list(b).unwrap();
    got.sort();
    let mut want = roots;
    want.sort();
    assert_eq!(got, want, "every open landed");
}

// Proves: a root whose name is not UTF-8 is kept in the list's file under its own name.
fn a_root_whose_name_is_not_utf8_is_remembered_and_forgotten(b) {
    let d = tempfile::tempdir().unwrap();
    let odd = folder(b, &d.path().join(std::ffi::OsStr::from_bytes(b"p\xe9")));
    let recent = Recent::at(d.path().join("recent.toml"));
    recent.remember(b, &odd).unwrap();
    assert_eq!(recent.list(b).unwrap(), vec![odd.clone()]);
    recent.forget(b, &odd).unwrap();
    assert!(recent.list(b).unwrap().is_empty());
}

fn a_file_opens_its_project_and_itself(b) {
    let d = tempfile::tempdir().unwrap();
    let repo = folder(b, &d.path().join("repo"));
    folder(b, &repo.join(".git"));
    let deep = folder(b, &repo.join("src").join("deep"));
    let f = deep.join("f.rs");
    eitri::fs::write(b, &f, "fn main() {}\n").unwrap();
    let p = Project::open(b, &f).unwrap();
    assert_eq!(p.root(), repo);
    assert_eq!(p.file(), Some(f.as_path()));
    assert_eq!(p.name(), "repo");
    // no .git above: the file's own folder
    let loose = folder(b, &d.path().join("loose"));
    let g = loose.join("g.txt");
    eitri::fs::write(b, &g, "x\n").unwrap();
    assert_eq!(Project::open(b, &g).unwrap().root(), loose);
    // a folder is its own root, and a missing path is not found
    assert_eq!(Project::open(b, &repo).unwrap().file(), None);
    assert!(Project::open(b, &d.path().join("nothing")).is_err());
}

fn a_recent_file_of_another_schema_is_refused_with_its_line(b) {
    let d = tempfile::tempdir().unwrap();
    let file = d.path().join("recent.toml");
    let text = "# the list\nschema = 2\n";
    eitri::fs::write(b, &file, text).unwrap();
    let recent = Recent::at(file.clone());
    let e = recent.list(b).unwrap_err();
    assert!(e.detail().unwrap_or("").contains("recent.toml:2:"), "{e:?}");
    // a write never replaces a file the editor does not know
    assert!(recent.remember(b, &folder(b, &d.path().join("p"))).is_err());
    assert_eq!(eitri::fs::read_to_string(b, &file).unwrap(), text);
}
}

/// The hub link runs on a pool of its own, so the test thread is in no runtime: `flush_io` waits on the engine's pool,
/// which a thread of a runtime may not do. The body holds the blocking token B (`saman::entry`), as the UI thread does.
#[test]
fn opening_never_waits_for_the_hub() {
    saman::entry(|b: &saman::Blocking| {
        let d = tempfile::tempdir().unwrap();
        let ex = saman::Executor::new(1).expect("the link's pool");
        // nobody listens on the socket: the hub link is dialling and never ready
        let hub = erindi::Hub::open_at(
            d.path().join("none.sock"),
            erindi::Opts::default(),
            &ex.handle(),
        );
        let mut app = App::open(b, &Files::in_dir(d.path()), hub, ex.handle()).unwrap();
        app.add_window(1, (1024, 768), 120);
        let repo = folder(b, &d.path().join("repo"));
        folder(b, &repo.join(".git"));
        let f = repo.join("a.md");
        eitri::fs::write(b, &f, "# a\n").unwrap();
        assert_eq!(app.title(), "drgnx");
        // the commands run with no hub
        app.open_command(1, "file.open", json!({"path": f.to_string_lossy()}))
            .unwrap();
        assert!(crate::common::settle(&mut app, b).redraws());
        assert_eq!(app.title(), "repo");
        assert_eq!(app.project().unwrap().file(), Some(f.as_path()));
        let other = folder(b, &d.path().join("other"));
        app.open_command(1, "project.open", json!({"path": other.to_string_lossy()}))
            .unwrap();
        // the list is written on the work pool: it is there once the jobs sent so far ran
        crate::common::settle(&mut app, b);
        assert_eq!(app.title(), "other");
        assert_eq!(app.recent(b).unwrap(), vec![other, repo.clone()]);
        // the recent project at 1 is the repo again
        app.open_command(1, "project.open-recent", json!({"index": 1}))
            .unwrap();
        crate::common::settle(&mut app, b);
        assert_eq!(app.project().unwrap().root(), repo);
        // a place past the list's end is a notice; a command with no argument is refused at once
        let before = app.notices().len();
        app.open_command(1, "project.open-recent", json!({"index": 9}))
            .unwrap();
        crate::common::settle(&mut app, b);
        assert_eq!(app.notices().len(), before + 1);
        assert!(app.open_command(1, "project.open", json!({})).is_err());
        (app, ex)
    })
    .unwrap();
}
