//! A paste whose text another program gives later: the keys go on, and the text goes in where the cursors were at the key
//! (docs/develop/text-pane.md). test-pattern: real socket (the stub hub of `erindi::stub`); the other program is a channel
//! of the test.

use crate::common;
use crate::cursor::{at, in_file, keys};
use crate::explorer::pool;
use crate::pane::{notices, until_app};
use crate::typing::{run, titled};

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
        let gone = villa::Error::unavailable("The clipboard changed.");
        clip.give.send(Err(gone)).unwrap();
        until_app(b, &rt, &mut app, |app| !notices(app).is_empty());
        let said = titled(&app, "Paste did not run");
        assert_eq!(said.len(), 1, "{:?}", notices(&app));
        assert_eq!(said[0].1, "The clipboard changed.");
        assert_eq!(app.window_rows(1), ["aone"]);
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
        keys(&mut app, b, &["escape"]);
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
