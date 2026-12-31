//! The edge: skel's raw key event becomes a lykill `KeyEvent`.

use lykill::{KeyCode, KeyEvent, Named};
use skel::event::{
    KeyEv, NHSHELL_MOD_ALT, NHSHELL_MOD_CTRL, NHSHELL_MOD_META, NHSHELL_MOD_SHIFT,
    NHSHELL_MOD_SUPER,
};

fn press(keysym: u32, mods: u32) -> KeyEv {
    KeyEv {
        keysym,
        mods,
        pressed: 1,
        ..KeyEv::default()
    }
}

#[test]
fn the_space_keeps_shift_with_ctrl() {
    let space = |mods| {
        let key = KeyEvent::from_skel(&press(0x20, mods)).expect("a key");
        lykill::shown_chord(&[key])
    };
    assert_eq!(
        space(NHSHELL_MOD_CTRL | NHSHELL_MOD_SHIFT),
        "Ctrl Shift Space"
    );
    assert_eq!(space(NHSHELL_MOD_CTRL), "Ctrl Space");
}

#[test]
fn a_character_is_itself_with_the_case_it_produced() {
    assert_eq!(
        KeyEvent::from_skel(&press(0x61, 0)),
        Some(KeyEvent::ch('a'))
    );
    assert_eq!(
        KeyEvent::from_skel(&press(0x41, NHSHELL_MOD_SHIFT)),
        Some(KeyEvent::ch('A')),
        "shift is in the character"
    );
    assert_eq!(
        KeyEvent::from_skel(&press(0x20, 0)),
        Some(KeyEvent::ch(' '))
    );
    assert_eq!(
        KeyEvent::from_skel(&press(0x0100_0000 + 0x00e9, 0)),
        Some(KeyEvent::ch('é'))
    );
}

#[test]
fn modifiers_match_the_chord_text() {
    let ctrl_x = KeyEvent::from_skel(&press(0x78, NHSHELL_MOD_CTRL)).expect("a key");
    assert_eq!(ctrl_x, lykill::parse_chord("C-x").expect("chord")[0]);
    let meta_x = KeyEvent::from_skel(&press(0x78, NHSHELL_MOD_ALT)).expect("a key");
    assert_eq!(meta_x, lykill::parse_chord("M-x").expect("chord")[0]);
    let cs_a =
        KeyEvent::from_skel(&press(0x41, NHSHELL_MOD_CTRL | NHSHELL_MOD_SHIFT)).expect("a key");
    assert_eq!(cs_a, lykill::parse_chord("C-S-a").expect("chord")[0]);
    let s_k = KeyEvent::from_skel(&press(0x6b, NHSHELL_MOD_SUPER)).expect("a key");
    assert_eq!(s_k, lykill::parse_chord("s-k").expect("chord")[0]);
}

#[test]
fn named_keys_carry_shift() {
    assert_eq!(
        KeyEvent::from_skel(&press(0xff0d, 0)).map(|k| k.key),
        Some(KeyCode::Named(Named::Enter))
    );
    let s_up = KeyEvent::from_skel(&press(0xff52, NHSHELL_MOD_SHIFT)).expect("a key");
    assert_eq!(s_up.key, KeyCode::Named(Named::Up));
    assert!(s_up.shift);
    assert_eq!(
        KeyEvent::from_skel(&press(0xffbe, 0)).map(|k| k.key),
        Some(KeyCode::Named(Named::F(1)))
    );
    assert_eq!(
        KeyEvent::from_skel(&press(0xffc9, 0)).map(|k| k.key),
        Some(KeyCode::Named(Named::F(12)))
    );
    assert_eq!(
        KeyEvent::from_skel(&press(0xff67, 0)).map(|k| k.key),
        Some(KeyCode::Named(Named::Menu))
    );
}

#[test]
fn a_release_a_modifier_alone_or_an_unknown_key_is_not_a_key() {
    let mut up = press(0x61, 0);
    up.pressed = 0;
    assert_eq!(KeyEvent::from_skel(&up), None);
    assert_eq!(
        KeyEvent::from_skel(&press(0xffe1, NHSHELL_MOD_SHIFT)),
        None,
        "Shift_L"
    );
    assert_eq!(KeyEvent::from_skel(&press(0xfe50, 0)), None, "a dead key");
}

#[test]
fn from_skel_maps_every_modifier() {
    for (mask, set) in [
        (NHSHELL_MOD_CTRL, [true, false, false, false]),
        (NHSHELL_MOD_ALT, [false, true, false, false]),
        (NHSHELL_MOD_META, [false, true, false, false]),
        (NHSHELL_MOD_SHIFT, [false, false, true, false]),
        (NHSHELL_MOD_SUPER, [false, false, false, true]),
        (
            NHSHELL_MOD_CTRL | NHSHELL_MOD_ALT | NHSHELL_MOD_SHIFT | NHSHELL_MOD_SUPER,
            [true, true, true, true],
        ),
    ] {
        let k = KeyEvent::from_skel(&press(0xff52, mask)).expect("an arrow");
        assert_eq!([k.ctrl, k.alt, k.shift, k.sup], set, "mask {mask:#x}");
    }
}

#[test]
fn ctrl_equals_zooms_the_focused_pane_only() {
    let k = lykill::Keymap::from_profile(&lykill::Profile::builtin("vscode").expect("shipped"));
    let cx = lykill::KeyContext::new();
    let ctrl = |keysym| KeyEvent::from_skel(&press(keysym, NHSHELL_MOD_CTRL)).expect("a key");
    let ctrl_alt = |keysym| {
        KeyEvent::from_skel(&press(keysym, NHSHELL_MOD_CTRL | NHSHELL_MOD_ALT)).expect("a key")
    };
    for (keysym, pane, window) in [
        (0x3d, "zoom.pane-in", "zoom.window-in"),
        (0x2d, "zoom.pane-out", "zoom.window-out"),
        (0x30, "zoom.pane-reset", "zoom.window-reset"),
    ] {
        assert_eq!(
            k.resolve(&[ctrl(keysym)], &cx),
            lykill::Resolution::Command(pane.into())
        );
        assert_eq!(
            k.resolve(&[ctrl_alt(keysym)], &cx),
            lykill::Resolution::Command(window.into())
        );
    }
}

#[test]
fn c_x_c_equals_zooms_the_pane() {
    let k = lykill::Keymap::from_profile(&lykill::Profile::builtin("emacs").expect("shipped"));
    let cx = lykill::KeyContext::new();
    let mut s = lykill::Session::new(std::time::Duration::from_secs(1));
    let ctrl = |keysym| KeyEvent::from_skel(&press(keysym, NHSHELL_MOD_CTRL)).expect("a key");
    assert_eq!(s.feed(&k, ctrl(0x78), &cx), lykill::Resolution::Prefix);
    assert_eq!(
        s.feed(&k, ctrl(0x3d), &cx),
        lykill::Resolution::Command("zoom.pane-in".into())
    );
}

// Proves: each command that changes a text, and the save, has a key in both shipped profiles, and a key that changes the
// text works only where the text has the focus.
#[test]
fn the_vscode_and_emacs_profiles_bind_every_edit_command() {
    for name in ["vscode", "emacs"] {
        let k = lykill::Keymap::from_profile(&lykill::Profile::builtin(name).expect("shipped"));
        for (command, only_text) in [
            ("edit.newline", true),
            ("edit.delete-backward", true),
            ("edit.delete-forward", true),
            ("edit.cut", true),
            ("edit.paste", true),
            ("edit.copy", false),
            ("edit.undo", false),
            ("edit.redo", false),
            ("file.save", false),
        ] {
            let bound = k.bindings_of(command);
            assert!(!bound.is_empty(), "{name}: {command}");
            for b in bound {
                let at = |text| {
                    let cx = lykill::KeyContext::new()
                        .with_flag("fileView", true)
                        .with_flag("fileText", text);
                    k.resolve(&b.chord, &cx) == lykill::Resolution::Command(command.into())
                };
                assert!(at(true), "{name}: {command} {:?}", b.chord);
                assert_eq!(at(false), !only_text, "{name}: {command} {:?}", b.chord);
            }
        }
    }
}

// Proves: a shifted sign is written as itself, also `<` and `>`, and the key the shell gives for it is that key with and
// without Shift, so it works on every layout.
#[test]
fn a_shifted_sign_is_the_key_of_its_own_character() {
    for (keysym, text) in [(0x3c, "M-<"), (0x3e, "M->"), (0x25, "M-%")] {
        let want = lykill::parse_chord(text).expect("a chord");
        for mods in [NHSHELL_MOD_ALT, NHSHELL_MOD_ALT | NHSHELL_MOD_SHIFT] {
            assert_eq!(
                KeyEvent::from_skel(&press(keysym, mods)),
                Some(want[0]),
                "{text}"
            );
        }
        assert_eq!(lykill::format_chord(&want), text);
    }
}

#[test]
fn the_shipped_profiles_read_clean() {
    for name in ["emacs", "vscode"] {
        let text = match name {
            "emacs" => include_str!("../keys/emacs.toml"),
            _ => include_str!("../keys/vscode.toml"),
        };
        let (p, problems) = lykill::Profile::parse(name, text.as_bytes()).expect("parses");
        assert!(problems.is_empty(), "{name}: {problems:?}");
        // the search field's, the menus' and the zoom keys, the keys of a file's view (the cursor's, the selection's and those of several
        // cursors among them), the keys that change text and lines, undo and save, those of the Clipboard, of the page
        // that deletes a text and of the History, those that move the focus, those of the Agents panel, of a review and of
        // the card of an undo, the vscode profile's folder, and those of find, completion, the language servers, the
        // tiles, the terminal, Source Control and Run and Debug
        let want = if name == "emacs" { 270 } else { 213 };
        assert_eq!(p.bindings.len(), want, "{name}: its shipped rows");
    }
}

#[test]
fn a_converted_key_resolves_in_a_keymap() {
    let mut k = lykill::Keymap::new();
    k.bind("C-x C-f", "find-file", "").expect("bound");
    let cx = lykill::KeyContext::new();
    let mut s = lykill::Session::new(std::time::Duration::from_secs(1));
    let a = KeyEvent::from_skel(&press(0x78, NHSHELL_MOD_CTRL)).expect("a key");
    let b = KeyEvent::from_skel(&press(0x66, NHSHELL_MOD_CTRL)).expect("a key");
    assert_eq!(s.feed(&k, a, &cx), lykill::Resolution::Prefix);
    assert_eq!(
        s.feed(&k, b, &cx),
        lykill::Resolution::Command("find-file".into())
    );
}
