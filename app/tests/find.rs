//! Find in file (docs/guide/typing.md, "Find in a file"): the card, its count, the moves and the two ways out.
//! test-pattern: real socket (the stub hub of `erindi::stub`); the files are real ones in a temp folder, the keys come
//! in as queued keys, and what the user sees is read from the app's window.

use drgnx::frame::App;

use crate::common;
use crate::cursor::{in_file, keys};
use crate::explorer::pool;
use crate::key_profile::choose;
use crate::pane::until_app;
use crate::typing::run;

fn says(app: &mut App, b: &saman::Blocking, words: &str) -> bool {
    common::turn(app, b, 1);
    app.window_text(1).contains(words)
}

run!(
    find_counts_moves_and_stays_at_the_match,
    "one two one\nthree one\n",
    |b, rt, app, file| {
        keys(&mut app, b, &["ctrl+f"]);
        common::type_keys(&mut app, b, 1, "one");
        assert!(says(&mut app, b, "1 of 3"), "{}", app.window_text(1));
        keys(&mut app, b, &["enter"]);
        assert!(says(&mut app, b, "2 of 3"));
        keys(&mut app, b, &["enter", "enter"]);
        assert!(says(&mut app, b, "1 of 3"), "the end goes to the start");
        keys(&mut app, b, &["shift+enter"]);
        assert!(says(&mut app, b, "3 of 3"));
        // no key of the card changed the file
        keys(&mut app, b, &["escape"]);
        assert!(!says(&mut app, b, "3 of 3"));
        assert_eq!(app.window_rows(1), ["one two one", "three one"]);
        // the match is selected: what is typed takes its place
        common::type_keys(&mut app, b, 1, "x");
        assert_eq!(app.window_rows(1), ["one two one", "three x"]);
    }
);

run!(
    find_back_leaves_the_cursor_and_no_match_says_so,
    "alpha beta\nbeta\n",
    |b, rt, app, file| {
        keys(&mut app, b, &["ctrl+f"]);
        common::type_keys(&mut app, b, 1, "beta");
        assert!(says(&mut app, b, "1 of 2"));
        keys(&mut app, b, &["shift+escape"]);
        common::type_keys(&mut app, b, 1, "x");
        assert_eq!(app.window_rows(1), ["xalpha beta", "beta"]);
        // the field has the last text, selected: what is typed takes its place
        keys(&mut app, b, &["ctrl+f"]);
        common::turn(&mut app, b, 1);
        common::type_keys(&mut app, b, 1, "zzz");
        assert!(says(&mut app, b, "No match"));
        keys(&mut app, b, &["escape"]);
    }
);

run!(
    replace_all_is_one_undo,
    "a1 b2\na3\n",
    |b, rt, app, file| {
        keys(&mut app, b, &["ctrl+f", "alt+r"]);
        common::type_keys(&mut app, b, 1, r"a(\d)");
        // a pattern is looked for on a thread of its own
        until_app(b, &rt, &mut app, |app| app.window_text(1).contains("of 2"));
        keys(&mut app, b, &["ctrl+h"]);
        common::turn(&mut app, b, 1);
        common::type_keys(&mut app, b, 1, "<$1>");
        keys(&mut app, b, &["ctrl+alt+enter"]);
        common::turn(&mut app, b, 1);
        assert_eq!(app.window_rows(1), ["<1> b2", "<3>"]);
        keys(&mut app, b, &["escape", "ctrl+z"]);
        assert_eq!(app.window_rows(1), ["a1 b2", "a3"]);
    }
);

run!(
    replace_changes_only_the_set,
    "ab ab\nab\n",
    |b, rt, app, file| {
        keys(&mut app, b, &["shift+end", "ctrl+f", "alt+l", "ctrl+h"]);
        common::turn(&mut app, b, 1);
        common::type_keys(&mut app, b, 1, "x");
        keys(&mut app, b, &["ctrl+alt+enter"]);
        common::turn(&mut app, b, 1);
        assert_eq!(app.window_rows(1), ["x", "ab"]);
    }
);

run!(
    find_with_the_emacs_keys_and_a_cursor_at_each_match,
    "ab ab\nab\n",
    |b, rt, app, file| {
        choose(&mut app, b, "emacs");
        keys(&mut app, b, &["C-s"]);
        common::type_keys(&mut app, b, 1, "ab");
        assert!(says(&mut app, b, "1 of 3"));
        keys(&mut app, b, &["C-s"]);
        assert!(says(&mut app, b, "2 of 3"));
        keys(&mut app, b, &["M-RET"]);
        common::type_keys(&mut app, b, 1, "c");
        assert_eq!(app.window_rows(1), ["c c", "c"]);
    }
);
