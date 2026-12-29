//! A paste whose text another program gives later: the keys go on, and the text goes in where the cursors were at the key
//! (docs/develop/text-pane.md). test-pattern: real socket (the stub hub of `erindi::stub`); the other program is a channel
//! of the test.

use crate::common;
use crate::cursor::{at, end_of, in_file, keys, start_of};
use crate::explorer::pool;
use crate::pane::{notices, read_done, until_app};
use crate::thumb::views;
use crate::typing::{on_disk, run, titled};

run!(
    typing_goes_on_while_a_paste_waits_and_its_text_goes_in_where_the_cursor_was,
    "one two",
    |b, rt, app, file| {
        let clip = common::slow_clipboard();
        common::type_keys(&mut app, b, 1, "a");
        keys(&mut app, b, &["ctrl+v"]);
        common::type_keys(&mut app, b, 1, "b");
        assert_eq!(app.window_rows(1), ["abone two"]);
        keys(&mut app, b, &["end"]);
        common::type_keys(&mut app, b, 1, "z");
        clip.give.send(Ok("XY".to_owned())).unwrap();
        until_app(b, &rt, &mut app, |app| {
            app.window_rows(1) == ["aXYbone twoz"]
        });
        // the cursor stays where the user has it, and the paste is one step
        at(&mut app, 1, 13);
        keys(&mut app, b, &["ctrl+z"]);
        assert_eq!(app.window_rows(1), ["abone twoz"]);
        assert!(notices(&app).is_empty(), "{:?}", notices(&app));
    }
);

run!(
    pastes_that_wait_are_in_the_order_of_their_keys,
    "end",
    |b, rt, app, file| {
        // the first text comes first, then the second one comes first
        for (first, second, all) in [(0, 1, "1234end"), (1, 0, "12341234end")] {
            let clips = [common::slow_clipboard(), common::slow_clipboard()];
            let texts = ["12", "34"];
            let before = app.window_rows(1);
            keys(&mut app, b, &["ctrl+v", "ctrl+v"]);
            assert_eq!(app.window_rows(1), before);
            for i in [first, second] {
                clips[i].give.send(Ok(texts[i].to_owned())).unwrap();
                until_app(b, &rt, &mut app, |_| !clips[i].wanted());
            }
            assert_eq!(app.window_rows(1), [all]);
            // the cursor stands behind both
            at(&mut app, 1, all.len() - 2);
        }
    }
);

run!(
    a_paste_whose_text_never_comes_says_so,
    "one",
    |b, rt, app, file| {
        let clip = common::slow_clipboard();
        keys(&mut app, b, &["ctrl+v"]);
        common::type_keys(&mut app, b, 1, "a");
        assert!(app.window_text(1).contains(WAITS));
        let gone = villa::Error::unavailable("The clipboard changed.");
        clip.give.send(Err(gone)).unwrap();
        until_app(b, &rt, &mut app, |app| !notices(app).is_empty());
        let said = titled(&app, "Paste did not run");
        assert_eq!(said.len(), 1, "{:?}", notices(&app));
        assert_eq!(said[0].1, "The clipboard changed.");
        assert!(!app.window_text(1).contains(WAITS));
        assert_eq!(app.window_rows(1), ["aone"]);
    }
);

run!(
    a_preview_tab_where_a_paste_waits_is_kept,
    "one",
    |b, rt, app, file| {
        let (one, two) = (
            file.with_file_name("one.txt"),
            file.with_file_name("two.txt"),
        );
        eitri::fs::write(b, &one, "1\n").unwrap();
        eitri::fs::write(b, &two, "2\n").unwrap();
        app.preview_file_tab(1, &one).unwrap();
        read_done(b, &rt, &mut app, &one);
        let view = views(&mut app)[0];
        common::click(&mut app, b, 1, start_of(view, 0));
        let clip = common::slow_clipboard();
        keys(&mut app, b, &["ctrl+v"]);
        app.preview_file_tab(1, &two).unwrap();
        read_done(b, &rt, &mut app, &two);
        assert!(clip.wanted());
        clip.give.send(Ok("XY".to_owned())).unwrap();
        until_app(b, &rt, &mut app, |app| app.unsaved_tabs() == ["one.txt"]);
    }
);

run!(
    an_undo_gives_up_a_paste_that_waits_and_no_other_step,
    "one",
    |b, rt, app, file| {
        common::type_keys(&mut app, b, 1, "a");
        let clip = common::slow_clipboard();
        keys(&mut app, b, &["ctrl+v", "ctrl+z"]);
        assert!(!clip.wanted(), "the paste is given up");
        assert_eq!(app.window_rows(1), ["aone"]);
        // what was typed after the key is the last step: the paste still waits
        let clip = common::slow_clipboard();
        keys(&mut app, b, &["ctrl+v"]);
        common::type_keys(&mut app, b, 1, "b");
        keys(&mut app, b, &["ctrl+z"]);
        assert_eq!(app.window_rows(1), ["aone"]);
        assert!(clip.wanted());
        clip.give.send(Ok("-".to_owned())).unwrap();
        until_app(b, &rt, &mut app, |app| app.window_rows(1) == ["a-one"]);
    }
);

run!(
    a_paste_that_waits_gives_each_cursor_of_its_key_its_part,
    "a\nb\nc",
    |b, rt, app, file| {
        keys(&mut app, b, &["alt+shift+down", "alt+shift+down"]);
        let clip = common::slow_clipboard();
        keys(&mut app, b, &["ctrl+v"]);
        common::type_keys(&mut app, b, 1, "-");
        // the cursors are others when the text comes
        let view = views(&mut app)[0];
        common::click(&mut app, b, 1, end_of(view, 2));
        clip.give.send(Ok("1\n2\n3\n".to_owned())).unwrap();
        until_app(b, &rt, &mut app, |app| {
            app.window_rows(1) == ["1-a", "2-b", "3-c"]
        });
        keys(&mut app, b, &["ctrl+z"]);
        assert_eq!(app.window_rows(1), ["-a", "-b", "-c"]);
    }
);

run!(
    a_paste_that_waits_takes_the_place_of_the_selection,
    "one two",
    |b, rt, app, file| {
        keys(&mut app, b, &["ctrl+a"]);
        let clip = common::slow_clipboard();
        keys(&mut app, b, &["ctrl+v"]);
        assert_eq!(app.window_rows(1), ["one two"]);
        clip.give.send(Ok("new".to_owned())).unwrap();
        until_app(b, &rt, &mut app, |app| app.window_rows(1) == ["new"]);
        at(&mut app, 1, 4);
    }
);

run!(
    a_paste_for_a_tab_that_closed_changes_nothing,
    "one",
    |b, rt, app, file| {
        let clip = common::slow_clipboard();
        keys(&mut app, b, &["ctrl+v"]);
        app.close_file_tab(1, &file).unwrap();
        common::turn(&mut app, b, 1);
        clip.give.send(Ok("XY".to_owned())).unwrap();
        until_app(b, &rt, &mut app, |_| !clip.wanted());
        assert!(notices(&app).is_empty(), "{:?}", notices(&app));
        app.pin_file_tab(1, &file).unwrap();
        until_app(b, &rt, &mut app, |app| app.window_rows(1) == ["one"]);
        assert!(app.unsaved_tabs().is_empty());
    }
);

const WAITS: &str = "Waiting for the clipboard";

run!(
    commands_after_a_paste_that_waits_act_after_its_text,
    "one",
    |b, rt, app, file| {
        let clip = common::slow_clipboard();
        assert!(!app.window_text(1).contains(WAITS));
        keys(&mut app, b, &["ctrl+v"]);
        assert!(app.window_text(1).contains(WAITS));
        keys(&mut app, b, &["backspace"]);
        common::type_keys(&mut app, b, 1, "z");
        keys(&mut app, b, &["ctrl+s"]);
        assert_eq!(app.window_rows(1), ["one"], "they wait");
        assert_eq!(app.saves_pending(), 0);
        clip.give.send(Ok("XY".to_owned())).unwrap();
        until_app(b, &rt, &mut app, |app| app.window_rows(1) == ["Xzone"]);
        until_app(b, &rt, &mut app, |app| app.unsaved_tabs().is_empty());
        assert_eq!(on_disk(b, &file), "Xzone");
        assert!(!app.window_text(1).contains(WAITS));
        at(&mut app, 1, 3);
        assert!(notices(&app).is_empty(), "{:?}", notices(&app));
    }
);

run!(
    escape_gives_up_a_paste_and_what_waited_for_it_goes_on,
    "one",
    |b, rt, app, file| {
        common::type_keys(&mut app, b, 1, "a");
        let clip = common::slow_clipboard();
        keys(&mut app, b, &["ctrl+v", "backspace", "end"]);
        common::type_keys(&mut app, b, 1, "z");
        assert_eq!(app.window_rows(1), ["aone"]);
        keys(&mut app, b, &["escape"]);
        assert!(!clip.wanted());
        assert_eq!(app.window_rows(1), ["onez"]);
        assert!(!app.window_text(1).contains(WAITS));
    }
);

run!(
    an_undo_takes_back_the_last_key_that_waits,
    "one",
    |b, rt, app, file| {
        let clip = common::slow_clipboard();
        keys(&mut app, b, &["ctrl+v", "delete", "delete", "ctrl+z"]);
        assert!(clip.wanted());
        clip.give.send(Ok("XY".to_owned())).unwrap();
        until_app(b, &rt, &mut app, |app| app.window_rows(1) == ["XYne"]);
    }
);

run!(
    a_press_while_keys_wait_moves_only_the_keys_after_it,
    "one\ntwo",
    |b, rt, app, file| {
        let view = views(&mut app)[0];
        let clip = common::slow_clipboard();
        keys(&mut app, b, &["ctrl+v", "delete"]);
        common::click(&mut app, b, 1, start_of(view, 1));
        keys(&mut app, b, &["delete"]);
        common::click(&mut app, b, 1, end_of(view, 0));
        clip.give.send(Ok("XY".to_owned())).unwrap();
        until_app(b, &rt, &mut app, |app| app.window_rows(1) == ["XYne", "wo"]);
        // where the last press put it
        at(&mut app, 1, 5);
    }
);

run!(
    a_paste_that_waits_for_a_paste_asks_at_its_turn,
    "one",
    |b, rt, app, file| {
        let clips = [common::slow_clipboard(), common::slow_clipboard()];
        keys(&mut app, b, &["ctrl+v", "delete", "ctrl+v"]);
        common::type_keys(&mut app, b, 1, "z");
        clips[0].give.send(Ok("XY".to_owned())).unwrap();
        until_app(b, &rt, &mut app, |app| app.window_rows(1) == ["XYne"]);
        common::turn(&mut app, b, 1);
        assert_eq!(app.window_rows(1), ["XYne"], "the typed text waits");
        assert!(app.window_text(1).contains(WAITS));
        clips[1].give.send(Ok("-".to_owned())).unwrap();
        until_app(b, &rt, &mut app, |app| app.window_rows(1) == ["XY-zne"]);
        assert!(!app.window_text(1).contains(WAITS));
    }
);

run!(
    keys_that_wait_go_in_before_their_tab_closes,
    "one",
    |b, rt, app, file| {
        let clip = common::slow_clipboard();
        keys(&mut app, b, &["ctrl+v", "delete"]);
        common::type_keys(&mut app, b, 1, "z");
        app.close_file_tab(1, &file).unwrap();
        common::turn(&mut app, b, 1);
        assert!(!clip.wanted());
        assert!(app.unsaved_tabs().is_empty(), "the tab is closed");
        app.pin_file_tab(1, &file).unwrap();
        until_app(b, &rt, &mut app, |app| app.window_rows(1) == ["zne"]);
        assert_eq!(app.unsaved_tabs().len(), 1);
    }
);

run!(
    keys_that_wait_go_in_before_their_window_closes,
    "one",
    |b, rt, app, file| {
        let clip = common::slow_clipboard();
        keys(&mut app, b, &["ctrl+v", "delete", "ctrl+s"]);
        common::step_close(&mut app, 1);
        common::turn_only(&mut app, b);
        assert!(!clip.wanted());
        // the window stays until the save has ended
        until_app(b, &rt, &mut app, |app| app.saves_pending() == 0);
        assert_eq!(on_disk(b, &file), "ne");
    }
);

run!(
    a_paste_that_waits_goes_in_beside_what_came_from_the_disk,
    "one two three\nlast\n",
    |b, rt, app, file| {
        keys(&mut app, b, &["end"]);
        let clip = common::slow_clipboard();
        keys(&mut app, b, &["ctrl+v"]);
        eitri::fs::write(b, &file, "first\none two three\nlast\n").unwrap();
        until_app(b, &rt, &mut app, |app| app.window_rows(1)[0] == "first");
        assert!(clip.wanted());
        clip.give.send(Ok("!".to_owned())).unwrap();
        until_app(b, &rt, &mut app, |app| {
            app.window_rows(1) == ["first", "one two three!", "last"]
        });
        assert!(notices(&app).is_empty(), "{:?}", notices(&app));
        assert_eq!(app.unsaved_tabs().len(), 1);
    }
);

run!(
    a_text_that_the_user_lets_go_gives_up_a_paste_that_waits,
    "one",
    |b, rt, app, file| {
        common::type_keys(&mut app, b, 1, "my ");
        let clip = common::slow_clipboard();
        keys(&mut app, b, &["ctrl+v"]);
        eitri::fs::write(b, &file, "theirs").unwrap();
        until_app(b, &rt, &mut app, |app| {
            app.window_text(1).contains("See both")
        });
        app.run_id(b, 1, "file.keep-disk", serde_json::Value::Null);
        until_app(b, &rt, &mut app, |app| app.window_rows(1) == ["theirs"]);
        assert!(!clip.wanted());
        assert!(!app.window_text(1).contains(WAITS));
        let said = titled(&app, "Paste did not run");
        assert_eq!(said.len(), 1, "{:?}", notices(&app));
    }
);

run!(
    what_comes_in_before_a_selection_that_a_paste_replaces_stays,
    "one two",
    |b, rt, app, file| {
        let clips = [common::slow_clipboard(), common::slow_clipboard()];
        keys(&mut app, b, &["ctrl+shift+right", "ctrl+v", "home"]);
        common::type_keys(&mut app, b, 1, "a");
        keys(&mut app, b, &["ctrl+v"]);
        for (i, text, all) in [(1, "34", "a34one two"), (0, "12", "a3412 two")] {
            clips[i].give.send(Ok(text.to_owned())).unwrap();
            until_app(b, &rt, &mut app, |app| app.window_rows(1) == [all]);
        }
    }
);
