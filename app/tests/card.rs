//! The card of the search field (docs/guide/palette.md): its groups, its page "Here", the order of what is typed, and its
//! form in a narrow window. test-pattern: real socket (the stub hub of `erindi::stub`); the files are real ones in a temp
//! folder, the keys come in as queued keys, and the rows are read from the card.

use drgnx::frame::App;
use drgnx::palette::Mode;
use lykill::{KeyCode, KeyEvent, Named};

use crate::common;
use crate::cursor::{at, in_file, keys, start_of};
use crate::explorer::pool;
use crate::pane::read_done;
use crate::thumb::views;
use crate::typing::{on_disk, run};

const TWO: &str = "one\ntwo";
/// The commands of the card that are in no group. The page of all has them. **Only moves the cursor or a view.** **Types**:
/// a small act at the cursor while the hands are on the keys, or it works on the list or the AI text there. **Acts on the
/// name or the block at the cursor** (Rename and Fix belong to the menu of the right click, "Fold here" to that of the line
/// numbers). **Works in the open card of Find, or in a terminal that has the keys.** **Moves in one direction**: 16 rows of
/// the tiles that differ in one word; "Go to a tile" and "Resize" are in Window. **Only for a Markdown file**: the book
/// button of the tab has it. The rest act on a thing that has its own place (an agent's row, a piece, a step, a strip, a
/// question, the index, a change or a file of a review, the card of an undo), or open a menu or the card.
const NO_GROUP: &[&str] = &[
    "agent.end",
    "agent.forget",
    "agent.give-back",
    "agent.raise-budget",
    "agent.resume",
    "agent.take-over",
    "clipboard.delete-all",
    "code.fix",
    "code.hover",
    "code.rename",
    "completion.ai.read",
    "completion.ai.take",
    "completion.ai.word",
    "completion.close",
    "completion.next",
    "completion.open",
    "completion.previous",
    "completion.signature",
    "completion.take",
    "cursor.bracket",
    "cursor.doc-end",
    "cursor.doc-start",
    "cursor.down",
    "cursor.left",
    "cursor.line-end",
    "cursor.line-home",
    "cursor.line-start",
    "cursor.line-text",
    "cursor.page-down",
    "cursor.page-up",
    "cursor.paragraph-down",
    "cursor.paragraph-up",
    "cursor.right",
    "cursor.skip-match",
    "cursor.swap-mark",
    "cursor.up",
    "cursor.view-spot",
    "cursor.word-left",
    "cursor.word-right",
    // each works on the caret's line, the selection or the running session: the view's buttons and menus have them
    "debug.breakpoint-condition",
    "debug.breakpoint-enable",
    "debug.breakpoint-hit-count",
    "debug.breakpoint-log",
    "debug.breakpoints-remove-all",
    "debug.breakpoints-toggle-all",
    "debug.disconnect",
    "debug.evaluate-selection",
    "debug.hot-reload",
    "debug.open-launch-json",
    "debug.run-without-debugging",
    "debug.show-value",
    "debug.stop-and-kill",
    "debug.watch-selection",
    "edit.capital",
    "edit.copy-append",
    "edit.delete-backward",
    "edit.delete-forward",
    "edit.delete-to-line-end",
    "edit.delete-word-backward",
    "edit.delete-word-forward",
    "edit.insert-line-above",
    "edit.insert-line-below",
    "edit.join-line-above",
    "edit.kill-line",
    "edit.kill-to-letter",
    "edit.kill-to-line-end",
    "edit.kill-word-backward",
    "edit.kill-word-forward",
    "edit.lower",
    "edit.newline",
    "edit.paste-deleted",
    "edit.paste-indented",
    "edit.swap-letters",
    "edit.swap-lines",
    "edit.swap-words",
    "edit.tab",
    "edit.undo-in-selection",
    "edit.upper",
    "edit.yank-older",
    "explorer.collapse-all",
    "explorer.filter",
    "file.close-changed",
    "file.go-back",
    "file.keep-disk",
    "file.keep-mine",
    "file.open",
    "file.open-changed",
    "find.back",
    "find.case",
    "find.close",
    "find.in-selection",
    "find.next",
    "find.previous",
    "find.regex",
    "find.replace-all",
    "find.replace-one",
    "find.select-all",
    "find.word",
    "fold.close",
    "fold.open",
    "history.forget-file",
    "history.forget-project",
    "history.forget-text",
    "history.last-save",
    "history.pause",
    "index.delete",
    "index.stop",
    "menu.open",
    "open.cancel",
    "pack.install",
    "pack.later",
    "pack.refuse",
    "palette.file-menu",
    "palette.open",
    "panel.views",
    "review.all",
    "review.keep",
    "review.keep-all",
    "review.keep-file",
    "review.not-reviewed",
    "review.take-back",
    "review.undo",
    "review.undo-file",
    "review.unkeep",
    "select.bracket",
    "select.doc-end",
    "select.doc-start",
    "select.down",
    "select.left",
    "select.line-end",
    "select.line-home",
    "select.line-start",
    "select.line-text",
    "select.page-down",
    "select.page-up",
    "select.paragraph-down",
    "select.paragraph-up",
    "select.right",
    "select.set-mark",
    "select.up",
    "select.word-left",
    "select.word-right",
    "strip.focus",
    "term.copy",
    "term.find",
    "term.find-close",
    "term.find-next",
    "term.find-previous",
    "term.paste",
    "term.scroll-bottom",
    "term.scroll-down",
    "term.scroll-top",
    "term.scroll-up",
    "tile.focus-down",
    "tile.focus-left",
    "tile.focus-right",
    "tile.focus-up",
    "tile.move-down",
    "tile.move-left",
    "tile.move-right",
    "tile.move-up",
    "tile.stack-down",
    "tile.stack-left",
    "tile.stack-right",
    "tile.stack-up",
    "tile.swap-down",
    "tile.swap-left",
    "tile.swap-right",
    "tile.swap-up",
    "undo.continue",
    "undo.start",
    "undo.stop",
    "undo.take-back",
    "view.as-page",
    "view.bottom",
    // for one state of a file only: the palette is where the notice sends the user
    "view.colours-again",
    "view.edit-here",
    "view.keep",
    "view.page-beside",
    "view.page-down",
    "view.page-up",
    "view.scroll-down",
    "view.scroll-up",
    "view.top",
];

fn words(app: &App) -> Vec<String> {
    app.palette_lines().into_iter().map(|r| r.0).collect()
}

fn marked(app: &App) -> Option<String> {
    let rows = app.palette_lines().into_iter();
    rows.filter(|r| r.2).map(|r| r.0).next()
}

fn group(app: &App) -> &'static str {
    let groups = app.palette_groups().into_iter();
    groups.filter(|g| g.1).map(|g| g.0).next().unwrap_or("")
}

// Proves: a new command of the palette goes into a group, or into the list above with a reason; and only three commands
// stand before the files.
#[test]
fn every_palette_command_has_a_group() {
    let registry = bod::Registry::linked().unwrap();
    let palette = registry
        .list()
        .filter(|c| c.exposure == bod::Exposure::Palette);
    let without = palette.filter(|c| c.group.is_none());
    let without: Vec<&str> = without.map(|c| c.id.0.as_str()).collect();
    assert_eq!(without, NO_GROUP);
    let first = registry
        .list()
        .filter(|c| c.group.is_some_and(|g| g.typed_first));
    let first: Vec<&str> = first.map(|c| c.id.0.as_str()).collect();
    assert_eq!(first, ["edit.redo", "edit.undo", "file.save"]);
}

// Proves: F10 shows the group File with the mark in the groups; the arrows go through the groups and their rows, with the
// same height, and a grey row says why.
run!(
    the_groups_of_the_card_are_the_menus,
    TWO,
    |b, rt, app, file| {
        keys(&mut app, b, &["f10"]);
        let groups: Vec<&str> = app.palette_groups().into_iter().map(|g| g.0).collect();
        let all = [
            "Recent files",
            "Here",
            "File",
            "Edit",
            "Selection",
            "View",
            "Go",
            "Run",
            "Agents",
            "Window",
            "Help",
            "All",
        ];
        assert_eq!(groups, all);
        assert_eq!((group(&app), marked(&app)), ("File", None));
        assert_eq!(words(&app)[0], "New file\u{2026}");
        common::draw(&mut app, b, 1);
        let high = |app: &mut App| {
            let boxes = app.palette_boxes(1);
            let ends = boxes.iter().map(|x| x.rect.y.0 + x.rect.h.0);
            ends.fold(0.0_f32, f32::max)
        };
        let before = high(&mut app);
        keys(&mut app, b, &["down"]);
        assert_eq!(group(&app), "Edit");
        assert_eq!(high(&mut app), before, "one height for each group");
        keys(&mut app, b, &["right"]);
        let lines = app.palette_lines();
        let row = |words: &str| lines.iter().find(|r| r.0 == words).unwrap().1;
        assert!(!row("Redo") && !row("Cut") && row("Paste"), "{lines:?}");
        let text = app.palette_text(1);
        assert!(
            text.contains("Nothing to redo") && text.contains("Nothing is selected"),
            "{text}"
        );
        // the mark begins at a row that can run, and Enter on a grey one does nothing
        assert!(marked(&app).is_some());
        // the arrow back goes to the groups
        keys(&mut app, b, &["left", "up"]);
        assert_eq!(group(&app), "File");
        // a command is in the group of its menu
        for _ in 0..all.len() {
            if group(&app) != "Agents" {
                keys(&mut app, b, &["down"]);
            }
        }
        assert_eq!(group(&app), "Agents");
        let agents = words(&app);
        assert!(
            agents.iter().any(|w| *w == "Earlier conversations"),
            "{agents:?}"
        );
        keys(&mut app, b, &["escape"]);
        assert_eq!(app.palette_mode(1), None);
        common::type_keys(&mut app, b, 1, "x");
        assert_eq!(
            app.window_rows(1),
            ["xone", "two"],
            "the keys are in the text"
        );
    }
);

// Proves: the row Git of the group File opens a page with the Git commands.
run!(
    the_row_git_opens_a_page_of_the_git_commands,
    TWO,
    |b, rt, app, file| {
        keys(&mut app, b, &["f10", "right"]);
        for _ in 0..words(&app).len() {
            if marked(&app).as_deref() != Some("Git") {
                keys(&mut app, b, &["down"]);
            }
        }
        assert_eq!(marked(&app).as_deref(), Some("Git"));
        keys(&mut app, b, &["enter"]);
        let rows = words(&app);
        assert_eq!(rows.len(), 12, "{rows:?}");
        assert_eq!((rows[0].as_str(), rows[11].as_str()), ("Commit", "Refresh"));
        assert_eq!(group(&app), "File");
    }
);

// Proves: the page "Here" is about the tile that had the keys, and says which one that is.
run!(
    here_names_the_tile_that_had_the_keys,
    TWO,
    |b, rt, app, file| {
        let open = |app: &mut App| {
            keys(app, b, &["ctrl+shift+p"]);
            assert_eq!(group(app), "Here");
            let head = app.palette_heads().remove(0);
            keys(app, b, &["escape"]);
            head
        };
        let name = || "long.txt".to_owned();
        assert_eq!(open(&mut app), (name(), String::new()), "one tile");
        app.split_file_tab(1, &file).unwrap();
        common::draw(&mut app, b, 1);
        let all = views(&mut app);
        for (view, tile) in all.into_iter().zip(["left", "right"]) {
            common::click(&mut app, b, 1, start_of(view, 0));
            assert_eq!(open(&mut app), (name(), format!("\u{b7} {tile} tile")));
        }
    }
);

// Proves: the page "Here" does not say "No difference" of a text that is not saved.
run!(
    here_says_why_there_is_nothing_to_compare,
    TWO,
    |b, rt, app, file| {
        let why = |app: &mut App| {
            keys(app, b, &["ctrl+shift+p"]);
            assert_eq!(group(app), "Here");
            common::draw(app, b, 1);
            let text = app.palette_text(1);
            keys(app, b, &["escape"]);
            (
                text.contains("No difference"),
                text.contains("The file did not change"),
            )
        };
        assert_eq!(why(&mut app), (true, false), "a saved text");
        common::type_keys(&mut app, b, 1, "x");
        assert_eq!(why(&mut app), (false, true), "a text that is not saved");
    }
);

// Proves: three letters of "Save" and Enter save, also with a file whose name starts so, and with no answer of the hub.
run!(
    sav_and_enter_saves_with_a_file_save_rs,
    TWO,
    |b, rt, app, file| {
        let other = file.with_file_name("save.rs");
        eitri::fs::write(b, &other, "x").unwrap();
        app.pin_file_tab(1, &other).unwrap();
        read_done(b, &rt, &mut app, &other);
        app.pin_file_tab(1, &file).unwrap();
        common::draw(&mut app, b, 1);
        let view = views(&mut app)[0];
        common::click(&mut app, b, 1, start_of(view, 0));
        common::type_keys(&mut app, b, 1, "my ");
        keys(&mut app, b, &["ctrl+p"]);
        // two letters find a file first
        common::type_keys(&mut app, b, 1, "sa");
        assert_ne!(marked(&app).as_deref(), Some("Save"));
        common::type_keys(&mut app, b, 1, "v");
        assert_eq!(marked(&app).as_deref(), Some("Save"));
        keys(&mut app, b, &["enter"]);
        assert_eq!(app.palette_mode(1), None);
        crate::pane::until_app(b, &rt, &mut app, |app| app.unsaved_tabs().is_empty());
        assert_eq!(on_disk(b, &file), "my one\ntwo");
    }
);

// Proves: `>` finds commands only, Backspace in the empty field finds files again, and `:` goes to a line.
run!(
    a_sign_at_the_start_says_what_is_searched,
    TWO,
    |b, rt, app, file| {
        keys(&mut app, b, &["ctrl+p"]);
        assert_eq!(app.palette_mode(1), Some(Mode::Files));
        common::type_keys(&mut app, b, 1, ">");
        assert_eq!(app.palette_mode(1), Some(Mode::Commands));
        common::type_keys(&mut app, b, 1, "zoom");
        assert!(
            words(&app)
                .iter()
                .all(|w| w.to_lowercase().contains("zoom")),
            "{:?}",
            words(&app)
        );
        for _ in 0..5 {
            keys(&mut app, b, &["backspace"]);
        }
        assert_eq!(app.palette_mode(1), Some(Mode::Files));
        common::type_keys(&mut app, b, 1, ":2");
        assert_eq!(words(&app), ["Go to line 2"]);
        keys(&mut app, b, &["enter"]);
        at(&mut app, 2, 1);
    }
);

// Proves: a command that a text finds has the name of the menus, also when only its longer title has the text, and says its
// group, also when no group page has it.
run!(
    a_found_command_has_its_one_name_and_its_group,
    TWO,
    |b, rt, app, file| {
        for (typed, name, group) in [
            ("open history", "Show history", "Edit"),
            ("files that are not saved", "Show unsaved files", "File"),
            ("indent the line", "Indent", "Edit"),
            (
                "go back to the last save",
                "Go back to the last save",
                "File",
            ),
        ] {
            keys(&mut app, b, &["ctrl+shift+p"]);
            common::type_keys(&mut app, b, 1, typed);
            assert_eq!(words(&app)[0], name, "{typed}: {:?}", words(&app));
            common::draw(&mut app, b, 1);
            let boxes = app.palette_boxes(1);
            let row = boxes.iter().find(|x| x.kind == "text" && x.text == name);
            let row = row.expect("the row").rect;
            let beside = |x: &mynd::BoxFact| x.text == group && (x.rect.y.0 - row.y.0).abs() < 6.0;
            assert!(boxes.iter().any(beside), "{typed} has no {group}");
            keys(&mut app, b, &["escape"]);
        }
    }
);

// Proves: a command that ran from the card is under "Used last", and the file that a window showed before is recent.
run!(what_was_used_last_is_near, TWO, |b, rt, app, file| {
    let other = file.with_file_name("other.txt");
    eitri::fs::write(b, &other, "second").unwrap();
    app.pin_file_tab(1, &other).unwrap();
    read_done(b, &rt, &mut app, &other);
    keys(&mut app, b, &["ctrl+p"]);
    assert_eq!(
        marked(&app).as_deref(),
        Some("long.txt"),
        "not the file that shows"
    );
    keys(&mut app, b, &["enter"]);
    assert_eq!(app.window_rows(1), ["one", "two"]);
    keys(&mut app, b, &["ctrl+shift+p"]);
    common::type_keys(&mut app, b, 1, "select all");
    keys(&mut app, b, &["enter"]);
    keys(&mut app, b, &["ctrl+shift+p"]);
    let heads: Vec<String> = app.palette_heads().into_iter().map(|h| h.0).collect();
    assert_eq!(heads, ["long.txt", "Used last"]);
});

/// The place of the card over window OS: from the field to its last block.
fn place(app: &mut App, os: u64) -> (f32, f32, f32) {
    let boxes = app.palette_boxes(os);
    let r = boxes.first().expect("the card").rect;
    (r.x.0, r.y.0, r.w.0)
}

// Proves: the click on the search icon and the key open the card at one place: in the middle, under the title row.
run!(
    a_click_and_the_key_open_the_card_at_one_place,
    TWO,
    |b, rt, app, file| {
        keys(&mut app, b, &["ctrl+p"]);
        common::draw(&mut app, b, 1);
        let by_key = place(&mut app, 1);
        let text = app.palette_text(1);
        keys(&mut app, b, &["escape"]);
        let icon = app.place_of(1, "title-search").expect("the search icon");
        common::click(&mut app, b, 1, (icon.x.0 + 13.0, icon.y.0 + 13.0));
        assert_eq!(place(&mut app, 1), by_key);
        assert_eq!(app.palette_text(1), text);
        assert_eq!(by_key, (400.0, 44.0, 640.0));
    }
);

// Proves: a window of 400 px has one list over its whole width, at each scale; a group is a row that Enter goes into and
// the arrow back leaves.
#[test]
fn a_narrow_window_has_one_list() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, file) = in_file(b, &rt, dir.path(), TWO);
        for (os, scale120) in [(2, 120), (3, 150), (4, 180), (5, 210)] {
            app.add_window(os, (400, 600), scale120);
            common::configure(&mut app, os, (400, 600));
            common::draw(&mut app, b, os);
            let key = |app: &mut App, n: Named| {
                common::key(app, b, os, KeyEvent::plain(KeyCode::Named(n)));
            };
            common::key(&mut app, b, os, KeyEvent::ctrl('p'));
            common::draw(&mut app, b, os);
            let (x, _, w) = place(&mut app, os);
            assert!(
                x.abs() < 1.0 && (w - 400.0).abs() < 1.0,
                "{scale120}: {x} {w}"
            );
            let rows = words(&app);
            for page in ["File", "Edit", "All"] {
                assert!(rows.iter().any(|r| r == page), "{page}: {rows:?}");
            }
            while marked(&app).as_deref() != Some("Edit") {
                let before = marked(&app);
                key(&mut app, Named::Down);
                assert_ne!(marked(&app), before, "no row Edit");
            }
            key(&mut app, Named::Enter);
            assert_eq!(words(&app)[0], "Undo");
            key(&mut app, Named::Left);
            assert_eq!(marked(&app).as_deref(), Some("Edit"), "back on the row");
            key(&mut app, Named::Escape);
            assert_eq!(app.palette_mode(os), None);
        }
        drop((stub, app, rt, file));
    })
    .unwrap();
}
