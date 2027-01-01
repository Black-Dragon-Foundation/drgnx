//! The language packs in the editor (docs/develop/packs.md, "The editor"): the question of the strip over a text whose
//! pack is not installed, what its buttons ask of the hub, and the colours that come when the hub says that a pack
//! changed. test-pattern: real socket (the stub hub of `erindi::stub`); the files are real ones in a temp folder, and
//! the grammars are those of the pack job.

use drgnx::frame::App;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

use crate::common;
use crate::cursor::start_of;
use crate::explorer::{Wire, app_at, pool, until};
use crate::pane::{started, until_app};
use crate::thumb::views;

const ASKS: &str = "Install Markdown support?";
const GUIDE: (&str, &[u8], bool) = ("guide.md", b"# Title\n\ntext\n", false);

/// The hub's answer to `packs/list`: the Markdown pack in STATE, with the reason REASON.
fn rows(state: &str, reason: Option<&str>) -> Value {
    let mut row = json!({"name": "markdown", "shipped": true, "state": state});
    if let Some(reason) = reason {
        row["reason"] = json!(reason);
    }
    json!({ "packs": [row] })
}

/// The hub's answer to `settings/get`: the packs REFUSED.
fn refused(names: &[&str]) -> Value {
    json!({"key": "packs.do-not-ask", "value": names, "from": "default", "layers": []})
}

/// The hub says that it could not tell what changed in the store `packs`, so the editor reads it all again.
pub(crate) fn moved(stub: &Wire, version: u64) {
    stub.push(&json!({"event": "bus/resync", "data": {
        "store": "packs", "reason": "behind",
        "head": {"store": "packs", "instance_id": "i1", "version": version}}}));
}

/// Waits until the editor follows the store `packs`.
pub(crate) fn followed(rt: &saman::Executor, stub: &mut Wire) {
    rt.drive(async {
        loop {
            let r = until(stub, "bus/subscribe").await;
            let cursors = r["params"]["cursors"].as_array();
            if cursors.is_some_and(|c| c.iter().any(|c| c["store"] == "packs")) {
                return;
            }
        }
    });
}

/// The editor with the file of GUIDE, on a hub whose Markdown pack is in STATE, with the question drawn when one is
/// asked.
fn asked(
    b: &saman::Blocking,
    rt: &saman::Executor,
    dir: &Path,
    state: &str,
) -> (Wire, App, PathBuf) {
    let (mut stub, mut app, file) = started(b, rt, dir, GUIDE);
    stub.answer("packs/list", rows(state, None));
    stub.answer("settings/get", refused(&[]));
    followed(rt, &mut stub);
    moved(&stub, 1);
    until_app(b, rt, &mut app, |app| app.window_text(1).contains(ASKS));
    common::draw(&mut app, b, 1);
    (stub, app, file)
}

fn command(app: &mut App, b: &saman::Blocking, id: &str) {
    app.run_id(b, 1, id, Value::Null);
    common::draw(app, b, 1);
}

/// Each test is a sync body on the test's own thread, which holds the blocking token, as the editor's UI thread does.
macro_rules! run {
    ($name:ident, |$b:ident, $rt:ident, $dir:ident| $body:block) => {
        #[test]
        fn $name() {
            saman::entry(|$b: &saman::Blocking| {
                let $rt = pool();
                let $dir = tempfile::tempdir().unwrap();
                $body
            })
            .unwrap();
        }
    };
}

run!(
    the_question_is_in_the_window_that_opened_the_file,
    |b, rt, dir| {
        let (stub, mut app, _) = asked(b, &rt, dir.path(), "absent");
        let said = app.window_text(1);
        for words in [
            ASKS,
            "It adds colours. drgnx downloads it from github.com.",
            "Install",
            "Not for this project",
        ] {
            assert!(said.contains(words), "{words}: {said}");
        }
        drop((app, stub));
    }
);

run!(no_click_no_request_to_the_hub, |b, rt, dir| {
    let (mut stub, mut app, _) = asked(b, &rt, dir.path(), "absent");
    common::draw(&mut app, b, 1);
    common::type_keys(&mut app, b, 1, "x");
    let calls: Vec<Value> = std::iter::from_fn(|| stub.try_next()).collect();
    let asks = |r: &&Value| r["method"] == "packs/install" || r["method"] == "settings/set";
    assert_eq!(calls.iter().filter(asks).count(), 0, "{calls:?}");
    drop((app, stub));
});

run!(
    install_asks_the_hub_and_the_strip_says_that_it_works,
    |b, rt, dir| {
        let (mut stub, mut app, _) = asked(b, &rt, dir.path(), "absent");
        stub.hold("packs/install");
        stub.answer("packs/list", rows("working", None));
        command(&mut app, b, "pack.install");
        let call = rt.drive(until(&mut stub, "packs/install"));
        assert_eq!(call["params"], json!({"name": "markdown"}));
        moved(&stub, 2);
        until_app(b, &rt, &mut app, |app| {
            app.window_text(1)
                .contains("Installing Markdown support...")
        });
        assert!(!app.window_text(1).contains(ASKS));
        drop((app, stub));
    }
);

run!(one_answer_ends_the_question_in_each_tile, |b, rt, dir| {
    let (stub, mut app, file) = asked(b, &rt, dir.path(), "absent");
    app.split_file_tab(1, &file).unwrap();
    common::draw(&mut app, b, 1);
    assert_eq!(app.window_text(1).matches(ASKS).count(), 2);
    stub.answer("packs/list", rows("installed", None));
    moved(&stub, 2);
    until_app(b, &rt, &mut app, |app| !app.window_text(1).contains(ASKS));
    drop((app, stub));
});

run!(
    no_is_kept_for_the_project_and_not_for_another,
    |b, rt, dir| {
        let (mut stub, mut app, file) = asked(b, &rt, dir.path(), "absent");
        let root = file.parent().unwrap().to_string_lossy().into_owned();
        stub.answer(
            "settings/set",
            json!({"key": "packs.do-not-ask", "level": "project-local", "file": "x"}),
        );
        stub.answer("settings/get", refused(&["markdown"]));
        command(&mut app, b, "pack.refuse");
        let set = rt.drive(until(&mut stub, "settings/set"));
        assert_eq!(
            set["params"],
            json!({"key": "packs.do-not-ask", "value": ["markdown"], "level": "project-local", "project": root})
        );
        until_app(b, &rt, &mut app, |app| !app.window_text(1).contains(ASKS));
        // the setting is read for the open project, so another project's answer is its own
        let get = rt.drive(until(&mut stub, "settings/get"));
        assert_eq!(get["params"]["project"], json!(root));
        drop((app, stub));
    }
);

run!(a_conflict_wins_over_the_question, |b, rt, dir| {
    let (stub, mut app, file) = asked(b, &rt, dir.path(), "absent");
    let view = views(&mut app)[0];
    common::click(&mut app, b, 1, start_of(view, 0));
    common::type_keys(&mut app, b, 1, "my ");
    eitri::fs::write(b, &file, "theirs").unwrap();
    until_app(b, &rt, &mut app, |app| {
        app.window_text(1).contains("changed on disk.")
    });
    assert!(!app.window_text(1).contains(ASKS));
    let rows = app.window_rows(1);
    assert!(
        rows.iter().any(|r| r.contains("my # Title")),
        "the text stays: {rows:?}"
    );
    drop((app, stub));
});

run!(
    not_now_closes_the_question_until_the_next_start,
    |b, rt, dir| {
        let (mut stub, mut app, file) = asked(b, &rt, dir.path(), "absent");
        command(&mut app, b, "pack.later");
        assert!(!app.window_text(1).contains(ASKS));
        // the next file of the language does not ask again
        let other = file.with_file_name("other.md");
        eitri::fs::write(b, &other, "# Other\n").unwrap();
        app.open_now(b, &other).unwrap();
        app.open_named_file(1).unwrap();
        common::draw(&mut app, b, 1);
        assert!(!app.window_text(1).contains(ASKS));
        // nothing was written for it
        let writes = std::iter::from_fn(|| stub.try_next())
            .filter(|r| r["method"] == "settings/set")
            .count();
        assert_eq!(writes, 0);
        drop((app, stub));
    }
);
run!(
    a_failed_install_says_why_and_can_be_tried_again,
    |b, rt, dir| {
        let (mut stub, mut app, _) = asked(b, &rt, dir.path(), "absent");
        let why = "markdown: no C compiler in /usr/bin or /bin: install one (failed to find tool)";
        stub.answer("packs/list", rows("failed", Some(why)));
        moved(&stub, 2);
        until_app(b, &rt, &mut app, |app| {
            app.window_text(1)
                .contains("Markdown support was not installed.")
        });
        let said = app.window_text(1);
        assert!(
            said.contains("It needs a C compiler, and this computer has none.")
                && said.contains("Try again"),
            "{said}"
        );
        stub.hold("packs/install");
        command(&mut app, b, "pack.install");
        rt.drive(until(&mut stub, "packs/install"));
        drop((app, stub));
    }
);

run!(no_hub_no_question, |b, rt, dir| {
    let file = dir.path().join("guide.md");
    eitri::fs::write(b, &file, GUIDE.1).unwrap();
    let mut app = app_at(b, &rt, dir.path(), dir.path().join("no-hub.sock"));
    common::configure(&mut app, 1, (1440, 900));
    app.open_now(b, &file).unwrap();
    app.open_named_file(1).unwrap();
    until_app(b, &rt, &mut app, |app| {
        app.window_rows(1).iter().any(|r| r.contains("Title"))
    });
    let said = app.window_text(1);
    assert!(!said.contains(ASKS), "{said}");
});

run!(a_removed_pack_is_not_asked_about, |b, rt, dir| {
    let (stub, mut app, _) = asked(b, &rt, dir.path(), "absent");
    stub.answer("packs/list", rows("removed", None));
    moved(&stub, 2);
    until_app(b, &rt, &mut app, |app| !app.window_text(1).contains(ASKS));
    drop((app, stub));
});

run!(colours_come_on_the_event, |b, rt, dir| {
    let (mut stub, mut app, _) = started(b, &rt, dir.path(), GUIDE);
    let lock = stig::var("DRGNX_PACK_LOCK").expect("the check sets DRGNX_PACK_LOCK");
    let grammars = stig::var("DRGNX_PACK_GRAMMARS").expect("the check sets DRGNX_PACK_GRAMMARS");
    let mine = dir.path().join("drgnx.lock.toml");
    app.load_grammars_from(mine.clone(), PathBuf::from(grammars))
        .unwrap();
    until_app(b, &rt, &mut app, |app| app.grammar_names().is_some());
    assert_eq!(app.grammar_names(), Some(Vec::new()), "no lock names none");
    let lock = eitri::fs::read(b, Path::new(&lock)).unwrap();
    eitri::fs::write(b, &mine, lock).unwrap();
    followed(&rt, &mut stub);
    moved(&stub, 1);
    let markdown = "markdown".to_owned();
    until_app(b, &rt, &mut app, |app| {
        app.grammar_names()
            .is_some_and(|names| names.contains(&markdown))
    });
    drop((app, stub));
});
