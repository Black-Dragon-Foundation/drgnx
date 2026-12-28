//! An override that changes while the chrome starts is shown (docs/guide/customising.md).
//! test-pattern: a real engine, real files in the sandbox's HOME and the real watch. Each order is forced (`crate::order`):
//! the file changes at the named point.

use super::*;
use crate::models::notices::Rows;
use crate::order::{self, Point};

/// The `notices` part that shows WORD, in the overrides' folder DIR.
fn write(b: &saman::Blocking, dir: &Path, word: &str) {
    let part = format!(
        "local ui = require \"drgnx.ui\"\nui.doc(\"notices\", function(ui, toasts) ui.label(\"{word}\") end)\n"
    );
    eitri::fs::create_dir_all(b, dir).unwrap();
    eitri::replace_file(b, &dir.join("notices.luau"), part.as_bytes()).unwrap();
}

/// What a new window's `notices` document shows now.
fn shown(e: &mut Engine, rows: &Rows, docs: &mut ChromeDocs) -> String {
    let at = Placement {
        window: 1,
        rect: whole((400.0, 300.0)),
    };
    let args = Args::new().with_list(rows.toasts);
    let i = docs.docs.open(e, "notices", args, at).unwrap();
    let root = docs.docs.root(i).unwrap();
    let text = docs.docs.text(e, root);
    docs.docs.close(e, i);
    text
}

fn engine() -> Engine {
    let pool = Arc::new(saman::Executor::new(1).unwrap());
    let clock = Arc::new(crate::displays::UiClock(pool.handle()));
    Engine::new(pool, clock)
}

#[test]
fn an_override_that_changes_after_it_was_read_is_shown() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let dir = sb.home().join("config/chrome");
        let mut e = engine();
        let rows = Rows::new(&mut e);
        write(b, &dir, "one");
        let at = dir.clone();
        order::at(Point::ChromeLoaded, move |b| write(b, &at, "two"));
        let notices = Arc::new(Notices::new());
        let mode = Mode::Overrides(dir.clone());
        let mut docs = ChromeDocs::new(b, &mut e, mode, notices.clone()).unwrap();
        // a file that is no part gives one notice: what the watch heard before it is loaded by then
        eitri::replace_file(b, &dir.join("last.luau"), b"").unwrap();
        while notices.is_empty() {
            saman::ui::wait_readable(&[docs.watch_fd().expect("the watch")]).unwrap();
            docs.reload(b, &mut e);
        }
        assert_eq!(shown(&mut e, &rows, &mut docs), "two");
    })
    .unwrap();
}

#[test]
fn a_folder_of_overrides_that_is_made_before_the_watch_stands_is_read() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let dir = sb.home().join("config/chrome");
        let mut e = engine();
        let rows = Rows::new(&mut e);
        let at = dir.clone();
        order::at(Point::ChromeFolderChosen, move |b| write(b, &at, "made"));
        let mode = Mode::Overrides(dir);
        let mut docs = ChromeDocs::new(b, &mut e, mode, Arc::new(Notices::new())).unwrap();
        assert_eq!(shown(&mut e, &rows, &mut docs), "made");
    })
    .unwrap();
}
