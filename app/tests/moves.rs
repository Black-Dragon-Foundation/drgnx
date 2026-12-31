//! The moves, selections and exchanges by the text (docs/guide/typing.md, "Move through the text"). test-pattern: real
//! socket (the stub hub of `erindi::stub`); the files are real ones in a temp folder, and the keys are queued keys.

use crate::common;
use crate::cursor::{at, copied, copy, in_file, keys, start_of};
use crate::explorer::pool;
use crate::pane::read_done;
use crate::thumb::views;
use crate::typing::run;

run!(
    home_goes_to_first_letter_then_column_0,
    "    four",
    |b, rt, app, file| {
        keys(&mut app, b, &["end", "home"]);
        at(&mut app, 1, 5);
        keys(&mut app, b, &["home"]);
        at(&mut app, 1, 1);
        keys(&mut app, b, &["home"]);
        at(&mut app, 1, 5);
    }
);

run!(
    two_presses_of_bracket_return,
    "a(b[c]d)e",
    |b, rt, app, file| {
        keys(&mut app, b, &["ctrl+home", "right", "ctrl+k", "b"]);
        at(&mut app, 1, 8);
        keys(&mut app, b, &["ctrl+k", "b"]);
        at(&mut app, 1, 2);
    }
);

run!(
    two_empty_lines_are_one_stop,
    "one\ntwo\n\n\nthree",
    |b, rt, app, file| {
        app.use_profile("emacs").unwrap();
        keys(&mut app, b, &["M-<", "C-down"]);
        at(&mut app, 3, 1);
        keys(&mut app, b, &["C-down"]);
        at(&mut app, 5, 6);
        keys(&mut app, b, &["C-up"]);
        at(&mut app, 4, 1);
    }
);

run!(
    a_comment_goes_on_and_off_again,
    "text",
    |b, rt, app, file| {
        // a file of no language gets no change
        keys(&mut app, b, &["ctrl+/"]);
        assert_eq!(app.window_rows(1), ["text"]);
        let code = file.with_file_name("x.py");
        eitri::fs::write(b, &code, "  if a:\n\n      b").unwrap();
        app.pin_file_tab(1, &code).unwrap();
        read_done(b, &rt, &mut app, &code);
        let view = views(&mut app)[0];
        common::click(&mut app, b, 1, start_of(view, 0));
        keys(&mut app, b, &["ctrl+a", "ctrl+/"]);
        assert_eq!(app.window_rows(1), ["  # if a:", "", "  #     b"]);
        keys(&mut app, b, &["ctrl+/"]);
        assert_eq!(app.window_rows(1), ["  if a:", "", "      b"]);
    }
);

run!(cut_to_letter_in_a_field, "text", |b, rt, app, file| {
    app.use_profile("emacs").unwrap();
    keys(&mut app, b, &["C-s"]);
    common::type_keys(&mut app, b, 1, "one, two");
    keys(&mut app, b, &["C-a", "M-z"]);
    common::type_keys(&mut app, b, 1, ",");
    common::turn(&mut app, b, 1);
    assert!(app.window_text(1).contains("No match"));
    assert_eq!(app.window_rows(1), ["text"]);
});

run!(teh_becomes_the, "teh", |b, rt, app, file| {
    app.use_profile("emacs").unwrap();
    keys(&mut app, b, &["C-e", "C-t"]);
    assert_eq!(app.window_rows(1), ["the"]);
});

run!(
    swap_lines_with_two_cursors_is_one_block,
    "3\n4\n5",
    |b, rt, app, file| {
        app.use_profile("emacs").unwrap();
        keys(&mut app, b, &["M-<", "C-n", "C-M-down", "C-x", "C-t"]);
        assert_eq!(app.window_rows(1), ["4", "5", "3"]);
    }
);

run!(
    sharp_s_upper_keeps_the_selection,
    "stra\u{df}e",
    |b, rt, app, file| {
        app.use_profile("emacs").unwrap();
        keys(&mut app, b, &["C-S-e", "C-x", "C-u"]);
        assert_eq!(app.window_rows(1), ["STRASSE"]);
        assert_eq!(copied(&mut app, b, "M-w"), ["STRASSE"]);
    }
);

run!(
    ctrl_shift_l_takes_all_matches,
    "ab x ab x ab",
    |b, rt, app, file| {
        keys(&mut app, b, &["ctrl+home", "ctrl+d", "ctrl+shift+l"]);
        assert_eq!(copy(&mut app, b), ["ab\nab\nab"]);
    }
);

run!(
    a_letter_after_m_z_says_how_far_the_cut_goes,
    "one, two",
    |b, rt, app, file| {
        app.use_profile("emacs").unwrap();
        keys(&mut app, b, &["M-<", "M-z"]);
        crate::common::type_keys(&mut app, b, 1, ",");
        assert_eq!(app.window_rows(1), [" two"]);
        crate::common::type_keys(&mut app, b, 1, "x");
        assert_eq!(app.window_rows(1), ["x two"]);
    }
);
