//! The key profile of the setting `keys.profile` (docs/guide/typing.md, "Turn on the Emacs keys"): the Emacs keys on the
//! user's path, a change with no restart, the commands, a wrong name, `C-g`, and the two shipped profiles side by side.
//! test-pattern: real socket (the stub hub of `erindi::stub`); the files are real ones in a temp folder, the keys come in
//! as queued keys, and what the user sees is read from the app's window.

use std::collections::BTreeSet;

use drgnx::frame::{App, WindowAct};
use lykill::{KeyContext, KeyEvent, Keymap, Profile, Resolution, Session, parse_chord};
use serde_json::json;

use crate::agents::{Bench, WIDE, agent};
use crate::common;
use crate::cursor::{at, in_file, keys};
use crate::explorer::{Wire, app_at, pool, until};
use crate::pane::until_app;
use crate::typing::{on_disk, run};

const EMACS: &str = "emacs";
const VSCODE: &str = "vscode";

/// The setting says NAME, and the app takes it, as after a change of the file.
pub(crate) fn choose(app: &mut App, b: &saman::Blocking, name: &str) {
    app.settings()
        .set_override(b, "keys.profile", json!(name), None, "test")
        .unwrap();
    app.poll_settings().unwrap();
    common::turn(app, b, 1);
}

/// What the key CHORD puts on the clipboard.
fn copied(app: &mut App, b: &saman::Blocking, chord: &str) -> Vec<String> {
    common::acts();
    keys(app, b, &[chord]);
    common::acts()
        .into_iter()
        .filter_map(|(_, act)| match act {
            WindowAct::CopyText { text, .. } => Some(text.to_string()),
            _ => None,
        })
        .collect()
}

run!(
    emacs_profile_is_chosen_and_c_n_moves_down,
    "one\ntwo\n",
    |b, rt, app, file| {
        keys(&mut app, b, &["C-n"]);
        at(&mut app, 1, 1);
        choose(&mut app, b, EMACS);
        keys(&mut app, b, &["C-n"]);
        at(&mut app, 2, 1);
        choose(&mut app, b, VSCODE);
        keys(&mut app, b, &["C-p"]);
        at(&mut app, 2, 1);
    }
);

run!(
    the_emacs_keys_work_in_a_file,
    "alpha\nbeta\n",
    |b, rt, app, file| {
        choose(&mut app, b, EMACS);
        // C-SPC with a move, and C-g ends the mark
        keys(&mut app, b, &["C-SPC", "C-f", "C-f", "C-g", "C-f"]);
        at(&mut app, 1, 4);
        assert!(copied(&mut app, b, "M-w").is_empty(), "no mark is left");
        keys(&mut app, b, &["C-a", "C-SPC", "C-f", "C-f"]);
        assert_eq!(copied(&mut app, b, "M-w"), ["al"]);
        // two kills, the paste of the last one, and the one before it
        keys(&mut app, b, &["C-a", "C-k", "C-n", "C-k", "C-y"]);
        assert_eq!(app.window_rows(1), ["", "beta"]);
        keys(&mut app, b, &["M-y"]);
        assert_eq!(app.window_rows(1), ["", "alpha"]);
        // C-g drops the first key of a chord: C-s alone saves nothing
        keys(&mut app, b, &["C-x", "C-g", "C-s"]);
        // C-s alone is the search of this profile: C-g closes its card
        keys(&mut app, b, &["C-g"]);
        assert_eq!(on_disk(b, &file), "alpha\nbeta\n");
        keys(&mut app, b, &["C-x", "C-s"]);
        until_app(b, &rt, &mut app, |app| app.unsaved_tabs().is_empty());
        assert_eq!(on_disk(b, &file), "\nalpha\n");
        // the whole text
        keys(&mut app, b, &["C-x", "h"]);
        // the cursor is at the end, so the command ran; then the copy of it
        at(&mut app, 3, 1);
        assert_eq!(
            copied(&mut app, b, "M-w"),
            ["\nalpha\n"],
            "{}",
            app.window_text(1)
        );
    }
);

run!(
    a_half_typed_chord_ends_when_the_profile_changes,
    "one\n",
    |b, rt, app, file| {
        choose(&mut app, b, EMACS);
        common::type_keys(&mut app, b, 1, "z");
        keys(&mut app, b, &["C-x"]);
        choose(&mut app, b, VSCODE);
        keys(&mut app, b, &["ctrl+s"]);
        until_app(b, &rt, &mut app, |app| app.unsaved_tabs().is_empty());
        assert_eq!(on_disk(b, &file), "zone\n");
    }
);

run!(
    profile_change_needs_no_restart,
    "one\ntwo\n",
    |b, rt, app, file| {
        app.add_window(2, (1440, 900), 120);
        common::configure(&mut app, 2, (1440, 900));
        common::turn(&mut app, b, 2);
        choose(&mut app, b, EMACS);
        common::turn(&mut app, b, 2);
        // each window that is open has the new keys, and not the old ones
        for os in [1, 2] {
            let press = |app: &mut App, chord: &str| {
                for key in parse_chord(chord).unwrap() {
                    common::key(app, b, os, key);
                }
            };
            press(&mut app, "ctrl+p");
            assert!(app.palette_mode(os).is_none(), "window {os}: the old key");
            press(&mut app, "C-x");
            press(&mut app, "C-f");
            assert!(app.palette_mode(os).is_some(), "window {os}: C-x C-f");
            press(&mut app, "C-g");
            assert!(app.palette_mode(os).is_none(), "window {os}: C-g");
        }
        common::key(&mut app, b, 2, parse_chord("M-x").unwrap()[0]);
        assert!(app.palette_mode(2).is_some(), "M-x opens the card");
        // the card that is open shows the keys of the profile that is on
        common::type_keys(&mut app, b, 2, "save");
        // each key cap of a row is a block of its own
        let caps = |app: &mut App| -> Vec<String> {
            app.palette_boxes(2).into_iter().map(|x| x.text).collect()
        };
        assert!(caps(&mut app).iter().any(|c| c == "X"), "C-x C-s of Save");
        choose(&mut app, b, VSCODE);
        common::turn(&mut app, b, 2);
        let after = caps(&mut app);
        assert!(after.iter().any(|c| c == "S"), "{after:?}");
        assert!(!after.iter().any(|c| c == "X"), "{after:?}");
        common::key(&mut app, b, 2, parse_chord("escape").unwrap()[0]);
        keys(&mut app, b, &["ctrl+p"]);
        assert!(app.palette_mode(1).is_some(), "the key of before is back");
    }
);

run!(
    a_wrong_name_keeps_the_keys_and_says_which_names_exist,
    "one\ntwo\n",
    |b, rt, app, file| {
        choose(&mut app, b, EMACS);
        let refused = app
            .settings()
            .set_override(b, "keys.profile", json!("vim"), None, "test")
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(
            refused.contains("`keys.profile` is one of vscode, emacs."),
            "{refused}"
        );
        app.poll_settings().unwrap();
        keys(&mut app, b, &["C-n"]);
        at(&mut app, 2, 1);
    }
);

run!(
    c_g_closes_the_card_and_the_menu,
    "one\n",
    |b, rt, app, file| {
        choose(&mut app, b, EMACS);
        keys(&mut app, b, &["M-x"]);
        assert!(app.palette_mode(1).is_some());
        keys(&mut app, b, &["C-g"]);
        assert!(app.palette_mode(1).is_none(), "C-g closes the card");
        keys(&mut app, b, &["C-x", "C-f"]);
        assert!(app.palette_mode(1).is_some(), "C-x C-f opens the files");
        keys(&mut app, b, &["C-g"]);
        assert!(app.palette_mode(1).is_none());
        keys(&mut app, b, &["S-f10"]);
        assert!(!app.menu_rows(1).is_empty(), "the menu is open");
        keys(&mut app, b, &["C-g"]);
        assert!(app.menu_rows(1).is_empty(), "C-g closes the menu");
    }
);

run!(
    the_file_saves_while_the_card_has_the_keys,
    "one\n",
    |b, rt, app, file| {
        choose(&mut app, b, EMACS);
        common::type_keys(&mut app, b, 1, "z");
        keys(&mut app, b, &["M-x", "C-x", "C-s"]);
        until_app(b, &rt, &mut app, |app| app.unsaved_tabs().is_empty());
        assert_eq!(on_disk(b, &file), "zone\n");
    }
);

#[test]
fn the_command_writes_the_setting_and_the_one_that_is_on_says_so() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (mut stub, mut app, file) = in_file(b, &rt, dir.path(), "one\n");
        keys(&mut app, b, &["f1"]);
        common::type_keys(&mut app, b, 1, "use the emacs keys");
        keys(&mut app, b, &["enter"]);
        let asked = rt.block_on(until(&mut stub, "settings/set"));
        assert_eq!(asked["params"]["key"], "keys.profile");
        assert_eq!(asked["params"]["value"], "emacs");
        choose(&mut app, b, EMACS);
        keys(&mut app, b, &["M-x"]);
        common::type_keys(&mut app, b, 1, "keys");
        let boxes = app.palette_boxes(1);
        let top = |words: &str| {
            let found = boxes.iter().find(|x| x.text == words);
            found.unwrap_or_else(|| panic!("nothing says {words}")).rect
        };
        let on = top("On");
        let emacs = top("Use the Emacs keys");
        let vscode = top("Use the VS Code keys");
        assert!((on.y.0 - emacs.y.0).abs() < 8.0, "On is on the Emacs row");
        assert!((on.y.0 - vscode.y.0).abs() > 8.0);
        drop((stub, app, rt, file));
    })
    .unwrap();
}

#[test]
fn the_setting_of_the_users_file_counts_at_the_start() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.toml");
        eitri::fs::write(b, &file, "keys.profile = \"emacs\"\n").unwrap();
        let stub = Wire::start(&rt);
        let mut app = app_at(b, &rt, dir.path(), stub.socket());
        common::configure(&mut app, 1, (1440, 900));
        common::draw(&mut app, b, 1);
        keys(&mut app, b, &["M-x"]);
        assert!(app.palette_mode(1).is_some(), "M-x opens the card");
        drop((stub, app, rt));
    })
    .unwrap();
}

#[test]
fn the_emacs_keys_work_in_the_message_field_of_the_agents_panel() {
    saman::entry(|b| {
        let mut t = Bench::start(b, WIDE, &[agent("a", "Claude", &json!({}))]);
        t.says("1 running");
        choose(&mut t.app, b, EMACS);
        // C-c a opens the panel, as ctrl+l does with the VS Code keys
        keys(&mut t.app, b, &["C-c", "a"]);
        t.press(1, "agent.open");
        t.until("the conversation", |app| app.agents_reads(1));
        t.until("the field", |app| app.agents_draft("a").is_some());
        t.turn();
        let draft = |t: &Bench| t.app.agents_draft("a").unwrap_or_default();
        common::type_keys(&mut t.app, b, 1, "one two");
        assert_eq!(draft(&t), "one two");
        keys(&mut t.app, b, &["C-a", "C-SPC", "C-f", "C-f", "C-f"]);
        assert_eq!(copied(&mut t.app, b, "M-w"), ["one"]);
        keys(&mut t.app, b, &["C-SPC", "C-f", "C-g"]);
        assert!(copied(&mut t.app, b, "M-w").is_empty(), "C-g ends the mark");
        keys(&mut t.app, b, &["C-a", "C-k"]);
        assert_eq!(draft(&t), "");
        keys(&mut t.app, b, &["C-y"]);
        assert_eq!(draft(&t), "one two");
        keys(&mut t.app, b, &["M-x"]);
        assert!(t.app.palette_mode(1).is_some());
        keys(&mut t.app, b, &["C-g", "C-x", "C-f"]);
        assert!(t.app.palette_mode(1).is_some());
        drop(t);
    })
    .unwrap();
}

/// The commands that the profile TEXT gives a key.
fn commands(text: &str) -> BTreeSet<&str> {
    text.lines()
        .filter_map(|line| line.strip_prefix("command = \"")?.strip_suffix('"'))
        .collect()
}

/// The commands with a key in the VS Code profile only, each with why the Emacs profile has none.
const VSCODE_ONLY: [(&str, &str); 12] = [
    (
        "cursor.line-home",
        "Emacs has two keys: C-a to the start, M-m to the first letter",
    ),
    ("edit.delete-line", "Emacs kills the line: edit.kill-line"),
    (
        "edit.delete-to-line-end",
        "Emacs kills: edit.kill-to-line-end",
    ),
    (
        "edit.delete-word-backward",
        "Emacs kills: edit.kill-word-backward",
    ),
    (
        "edit.delete-word-forward",
        "Emacs kills: edit.kill-word-forward",
    ),
    ("edit.paste-older", "Emacs has M-y: edit.yank-older"),
    ("file.open-folder", "no Emacs habit, and no plain free key"),
    ("select.line", "Emacs marks: C-a C-SPC C-n"),
    ("select.line-home", "the same with Shift: C-S-a"),
    ("view.keep", "no Emacs habit, and no plain free key"),
    ("view.scroll-down", "C-down moves by a paragraph"),
    ("view.scroll-up", "C-up moves by a paragraph"),
];

/// The commands with a key in the Emacs profile only, each with why the VS Code profile has none.
const EMACS_ONLY: [(&str, &str); 36] = [
    ("clipboard.next", "the arrows do it"),
    ("clipboard.previous", "the arrows do it"),
    (
        "cursor.line-start",
        "VS Code has one key for both: cursor.line-home",
    ),
    (
        "cursor.line-text",
        "VS Code has one key for both: cursor.line-home",
    ),
    (
        "cursor.paragraph-down",
        "an Emacs habit; VS Code has no key for it",
    ),
    (
        "cursor.paragraph-up",
        "an Emacs habit; VS Code has no key for it",
    ),
    ("cursor.swap-mark", "VS Code has no mark"),
    (
        "cursor.view-spot",
        "an Emacs habit; VS Code has no key for it",
    ),
    (
        "debug.breakpoint-condition",
        "VS Code has no key: the menu of the line number",
    ),
    (
        "debug.breakpoint-enable",
        "VS Code has no key: the menu of the line number",
    ),
    (
        "debug.breakpoint-log",
        "VS Code has no key: the menu of the line number",
    ),
    (
        "debug.breakpoints-remove-all",
        "VS Code has no key: the button of Breakpoints",
    ),
    ("debug.pause", "F6 goes to the next part of the window"),
    (
        "edit.capital",
        "VS Code has them in its list of commands only",
    ),
    (
        "edit.copy-append",
        "an Emacs habit: the kills go to one piece",
    ),
    ("edit.kill-line", "VS Code deletes: edit.delete-line"),
    ("edit.kill-to-letter", "an Emacs habit"),
    (
        "edit.kill-to-line-end",
        "VS Code deletes: edit.delete-to-line-end",
    ),
    (
        "edit.kill-word-backward",
        "VS Code deletes: edit.delete-word-backward",
    ),
    (
        "edit.kill-word-forward",
        "VS Code deletes: edit.delete-word-forward",
    ),
    (
        "edit.lower",
        "VS Code has them in its list of commands only",
    ),
    ("edit.swap-letters", "VS Code has no key for it"),
    ("edit.swap-lines", "VS Code has no key for it"),
    ("edit.swap-words", "VS Code has no key for it"),
    ("edit.undo-in-selection", "VS Code has no key for it"),
    (
        "edit.upper",
        "VS Code has them in its list of commands only",
    ),
    (
        "edit.yank-older",
        "VS Code opens the list: edit.paste-older",
    ),
    ("forget.next", "the arrows do it"),
    ("forget.previous", "the arrows do it"),
    ("select.line-start", "VS Code: select.line-home"),
    (
        "select.paragraph",
        "an Emacs habit; VS Code has no key for it",
    ),
    (
        "select.paragraph-down",
        "an Emacs habit; VS Code has no key for it",
    ),
    (
        "select.paragraph-up",
        "an Emacs habit; VS Code has no key for it",
    ),
    ("select.set-mark", "VS Code selects with Shift"),
    ("tile.close", "no plain free key; it is in Window"),
    ("view.recenter", "an Emacs habit; VS Code has no key for it"),
];

#[test]
fn each_command_with_a_key_in_one_profile_has_one_in_the_other_or_a_reason() {
    let emacs = commands(include_str!("../../crates/std/lykill/keys/emacs.toml"));
    let vscode = commands(include_str!("../../crates/std/lykill/keys/vscode.toml"));
    let only = |a: &BTreeSet<&str>, b: &BTreeSet<&str>| -> Vec<String> {
        a.difference(b).map(|c| (*c).to_owned()).collect()
    };
    let names = |list: &[(&str, &str)]| -> Vec<String> {
        list.iter().map(|(c, _)| (*c).to_owned()).collect()
    };
    assert_eq!(only(&vscode, &emacs), names(&VSCODE_ONLY));
    assert_eq!(only(&emacs, &vscode), names(&EMACS_ONLY));
}

#[test]
fn no_row_of_a_profile_is_there_twice_or_starts_another() {
    for name in [EMACS, VSCODE] {
        let rows = Profile::builtin(name).unwrap().bindings;
        for (i, a) in rows.iter().enumerate() {
            for (j, b) in rows.iter().enumerate() {
                let same = a.chord == b.chord && a.when == b.when;
                assert!(i == j || !same, "{name}: {:?} twice", a.chord);
                let starts = a.chord.len() < b.chord.len() && b.chord.starts_with(&a.chord);
                assert!(!starts, "{name}: {:?} starts {:?}", a.chord, b.chord);
            }
        }
    }
}

/// What the Emacs rows say for the key CHORD where FLAG holds.
fn emacs_runs(chord: &str, flag: &str) -> Resolution {
    let map = Keymap::from_profile(&Profile::builtin(EMACS).unwrap());
    let cx = KeyContext::new().with_flag(flag, true);
    let mut session = Session::new(std::time::Duration::from_secs(2));
    let mut last = Resolution::None;
    for ev in parse_chord(chord).unwrap() {
        let ev: KeyEvent = ev;
        last = session.feed(&map, ev, &cx);
    }
    last
}

#[test]
fn the_agents_have_emacs_keys() {
    for (chord, flag, id) in [
        ("C-c a", "fileView", "agent.focus"),
        ("C-c n", "fileView", "agent.new"),
        ("C-c k", "agents", "agent.stop"),
        ("C-RET", "agentAsk", "agent.allow-once"),
        ("escape", "agentAsk", "agent.deny"),
        ("C-S-RET", "agentAsk", "agent.allow-again"),
        ("C-RET", "agentAgain", "agent.again-yes"),
        ("escape", "agentAgain", "agent.again-back"),
        ("up", "agentAgain", "agent.again-chat"),
        ("down", "agentAgain", "agent.again-project"),
    ] {
        assert_eq!(
            emacs_runs(chord, flag),
            Resolution::Command(id.to_owned()),
            "{chord}"
        );
    }
}
