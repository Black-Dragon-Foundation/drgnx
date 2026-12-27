//! The place of a tab (`drgnx::pane`): a file's text with line numbers, or why there is none. test-pattern: real socket
//! (the stub hub of `erindi::stub`); the files are real ones in a temp folder.

use drgnx::frame::{App, Changed};

use crate::common;
use crate::explorer::{Wire, app_at, pool, woken};
use std::path::{Path, PathBuf};

/// Waits (one bound) until the table has an answer for PATH, each message handled and drawn as the run loop does it,
/// then draws.
pub(crate) async fn read_done(b: &saman::Blocking, app: &mut App, path: &Path) {
    stund::timeout(std::time::Duration::from_secs(10), async {
        while matches!(app.pane_state(path), None | Some("loading")) {
            woken(app).await;
            let (changed, _) = app.poll_hub_told(b).unwrap();
            if changed != Changed::Nothing {
                common::draw(app, b, 1);
            }
        }
    })
    .await
    .expect("the file was never read");
    common::draw(app, b, 1);
}

/// An editor that was started with the file NAME of bytes TEXT, drawn once; the file's path. GONE: the file is deleted
/// after the editor knows its project and before its tab opens.
fn started(
    b: &saman::Blocking,
    rt: &saman::Executor,
    dir: &Path,
    (name, text, gone): (&str, &[u8], bool),
) -> (Wire, App, PathBuf) {
    let stub = Wire::start(rt);
    stub.hold("explorer/list");
    let root = dir.join("proj");
    eitri::fs::create_dir_all(b, &root).unwrap();
    let root = eitri::fs::canonicalize(b, root).unwrap();
    let file = root.join(name);
    eitri::fs::write(b, &file, text).unwrap();
    let mut app = app_at(b, rt, dir, stub.socket());
    common::configure(&mut app, 1, (1440, 900));
    app.open_path(b, &file).unwrap();
    if gone {
        eitri::fs::remove_file(b, &file).unwrap();
    }
    app.open_named_file(1).unwrap();
    common::draw(&mut app, b, 1);
    (stub, app, file)
}

macro_rules! tests {
    ($(fn $name:ident($b:ident) $body:block)*) => {
        $(
            #[test]
            fn $name() {
                saman::entry(|$b: &saman::Blocking| {
                    let made = $body;
                    drop(made);
                })
                .unwrap();
            }
        )*
    };
}

tests! {

fn a_file_that_the_editor_is_started_with_opens_in_a_tab_and_shows_its_text(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let text = b"fn main() {\n    let x = 1;\n}\n";
    let (stub, mut app, file) = started(b, &rt, dir.path(), ("main.rs", text, false));
    rt.block_on(read_done(b, &mut app, &file));
    assert_eq!(app.pane_state(&file), Some("ready"));
    // the empty place after the last newline is not a line
    assert_eq!(app.window_rows(1), ["fn main() {", "    let x = 1;", "}"]);
    (stub, app, rt)
}

fn a_file_that_cannot_be_read_says_why(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, file) = started(b, &rt, dir.path(), ("gone.rs", b"x", true));
    rt.block_on(read_done(b, &mut app, &file));
    assert_eq!(app.pane_state(&file), Some("failed"));
    assert!(app.window_rows(1).is_empty());
    assert!(app.window_text(1).contains("No such file"), "{}", app.window_text(1));
    (stub, app, rt)
}

fn a_file_that_is_not_text_says_so_and_shows_no_text(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, file) = started(b, &rt, dir.path(), ("a.bin", b"a\0b", false));
    rt.block_on(read_done(b, &mut app, &file));
    assert_eq!(app.pane_state(&file), Some("failed"));
    assert!(app.window_rows(1).is_empty());
    assert!(app.window_text(1).contains("This file is not text."), "{}", app.window_text(1));
    (stub, app, rt)
}

}
