//! The `file` scenes with several cursors (the look's `typing-index.html`, states 1 to 4) and the ones of the notices of
//! typing and saving: their files, and what is done in them once the view has the focus.

use super::made::{MAIN, NAMES, ROOT, open, open_typed, to_first_group};
use crate::frame::App;
use crate::paste::{Clip, Pasted};
use mynd::TooMany;
use smidja::How;
use std::path::Path;
use std::sync::mpsc;

/// The scenes of this file, by the word after `file-`.
const SCENES: [&str; 13] = [
    "cursors", "folds", "columns", "replaced", "limit", "composed", "one", "unkept", "closing",
    "damaged", "undone", "refused", "pasting",
];

/// The scene of this file that NAME is.
pub(super) fn scene(name: &str) -> Option<&str> {
    let scene = name.strip_prefix("file-")?.split('-').next()?;
    SCENES.contains(&scene).then_some(scene)
}

/// A place in a text: the line and the column, from 0.
type Place = (usize, usize);

/// The file of the `cursors` scenes: 16 lines that the picture shows, and more, some with a cursor.
fn gateway() -> String {
    let mut text = String::from(
        "// Each reply waits here. \u{8A2D}\u{5B9A} and \u{5E9}\u{5DC}\u{5D5}\u{5DD} stay as they are typed, and a \
         long line goes on past the edge of the pane.\n\
         use std::collections::VecDeque;\n\nimpl Gateway {\n    \
         pub fn push(&mut self, reply: Reply) {\n        \
         log(\"reply\", \"kept\", reply, 30, LIMIT);\n        \
         let note = \"\u{8A2D}\u{5B9A} \u{5E9}\u{5DC}\u{5D5}\u{5DD} done\";\n\n        \
          self.pending.push_back(reply)\n    }\n    \
         // From here three lines are selected.\n\n    \
         pub fn next(&mut self) -> Option<Reply> {\n        self.pending.pop_front()\n    }\n}\n",
    );
    for n in 0..64 {
        text.push_str(&format!("\n/// The limit of slot {n}."));
    }
    text
}

/// The file of the `folds` scenes: two functions whose lines are folded, 38 and 12 of them.
fn folded() -> String {
    let lines = |n| "        self.count(1);\n".repeat(n);
    [
        "//! The gateway.\nuse std::collections::VecDeque;\n\nimpl Gateway {\n",
        "    pub fn push(&mut self, reply: Reply) {\n",
        &lines(37),
        "    }\n\n    pub fn next(&mut self) -> Option<Reply> {\n",
        &lines(11),
        "    }\n\n    pub fn len(&self) -> usize {\n        self.pending.len()\n    }\n}\n",
    ]
    .concat()
}

/// The file of the `columns` and `replaced` scenes.
const RATES: &str = "const RATES: [Rate; 6] = [\n    (4_000, 8, \"day\"),\n    (6_500, 7, \"night\"),\n\n    \
(7_000, 9, \"weekend\"),\n    // Short.\n    (1_000, 1, \"\u{8A2D}\u{5B9A}\"),\n    \
(2_000, 2, \"\u{5E9}\u{5DC}\u{5D5}\u{5DD}\"),\n    (9_000, 9, \"holiday\"),\n];\n";

/// The file of the `limit` scenes.
const EVENTS: &str = "09:14:02 error: peer reset\n09:14:02 info: retry 1 of 5\n09:14:03 error: peer reset\n\
09:14:03 error: no route\n09:14:04 info: retry 2 of 5\n";

/// The tabs, the texts and the notice of the scene SCENE.
pub(super) fn state(b: &saman::Blocking, app: &mut App, scene: &str) -> villa::Result<()> {
    let main = Path::new(ROOT).join("src/main.rs");
    match scene {
        "cursors" => {
            open_typed(b, app, "src/gateway.rs", &gateway(), (8, 37, ";"))?;
            app.split_file_tab(super::WINDOW, &Path::new(ROOT).join("src/gateway.rs"))?;
            if let Some((_, view)) = app.shown_view(super::WINDOW) {
                let docs = app.docs.documents();
                docs.goto_line(&mut app.engine, view, 8, 38);
            }
            to_first_group(app)?;
        }
        "folds" => open_typed(b, app, "src/gateway.rs", &folded(), (0, 0, ""))?,
        "columns" | "replaced" => open_typed(b, app, "src/rates.rs", RATES, (0, 0, ""))?,
        "limit" => open_typed(b, app, "logs/events-2026-12.log", EVENTS, (0, 0, ""))?,
        "composed" => open_typed(b, app, "src/names.rs", NAMES, (0, 0, ""))?,
        "damaged" | "undone" => open_typed(b, app, "src/main.rs", MAIN, (0, 0, ""))?,
        _ => open_typed(b, app, "src/main.rs", MAIN, (4, 40, ";"))?,
    }
    match scene {
        "limit" => {
            app.too_many(&TooMany {
                places: 48_212,
                text: Some("error".to_owned()),
            });
        }
        "one" => {
            app.close_file_tab(super::WINDOW, &main)?;
            open(app, "README.md", "# aurora\n", How::Pin)?;
            if let Some((_, view)) = app.shown_view(super::WINDOW) {
                let docs = app.docs.documents();
                docs.goto_line(&mut app.engine, view, 0, 8);
            }
            app.say_window_unsaved(2, vec![main]);
        }
        "unkept" => app.made_trouble(skra::Trouble::DiskFull),
        "closing" => app.say_closing(true),
        "damaged" => {
            let home = Path::new("/people/dev");
            let at = ".local/state/drgnx/hub/streams/journals/files/5d0e61c2a94b7f38.damaged-1";
            let unread = skjal::Unread {
                path: Some(main),
                folder: home.join(at),
                why: skjal::WhyUnread::Damaged,
            };
            app.notices.post(crate::unsaved::unread(&unread));
        }
        "undone" => app.say_nothing(super::WINDOW, false),
        "refused" => app.say_not_typed(&main, &villa::Error::not_found("")),
        _ => {}
    }
    Ok(())
}

/// The cursors of the scene SCENE, the main one first: the anchor and the head of each.
fn cursors(scene: &str) -> Vec<[Place; 2]> {
    let caret = |at: Place| [at, at];
    // (line, from, to)
    let word = |(line, from, to): (usize, usize, usize)| [(line, from), (line, to)];
    match scene {
        "cursors" => {
            let words = [(5, 29, 34), (5, 13, 18), (4, 27, 32), (8, 31, 36)];
            let carets = [(6, 22), (6, 27), (7, 0), (15, 1), (52, 3), (60, 3), (72, 3)];
            let mut all: Vec<_> = words.into_iter().map(word).collect();
            all.push([(10, 33), (12, 15)]);
            all.extend(carets.map(caret));
            all
        }
        "folds" => {
            let carets = [(3, 14), (10, 8), (20, 8), (59, 26)];
            let mut all = vec![[(44, 11), (58, 14)]];
            all.extend(carets.map(caret));
            all
        }
        "columns" | "replaced" => {
            let rows = [(8, 3), (7, 3), (6, 2), (4, 3), (2, 3), (1, 3)];
            rows.map(|(line, n)| word((line, 16, 16 + n))).to_vec()
        }
        "limit" => [0, 2, 3].map(|line| word((line, 9, 14))).to_vec(),
        "composing" | "composed" => [(1, 21), (2, 21), (3, 24), (5, 25)].map(caret).to_vec(),
        _ => Vec::new(),
    }
}

/// What the user did in the view that has the focus: the folds, the cursors and the typed text of the scene NAME.
pub(super) fn done(b: &saman::Blocking, app: &mut App, name: &str) -> villa::Result<()> {
    let scene = if name.starts_with("file-composing") {
        "composing"
    } else if let Some(scene) = scene(name) {
        scene
    } else {
        return Ok(());
    };
    let sels = cursors(scene);
    let Some(view) = app.docs.docs().focused_view(super::WINDOW) else {
        return Ok(());
    };
    if scene == "pasting" {
        // its program never answers: the read ends with the app
        let (stop, stopped) = mpsc::channel::<()>();
        let read = move |b: &saman::Blocking| {
            let ended = saman::recv(b, &stopped).is_err();
            Err(villa::Error::unavailable(format!(
                "The read ended: {ended}."
            )))
        };
        let later = Pasted {
            clip: Clip::Later {
                read: Box::new(read),
                stop: Box::new(stop),
            },
            secret: false,
            ours: false,
        };
        let ask = crate::paste::AskPaste {
            os: super::WINDOW,
            view,
            fit: false,
        };
        app.paste_from(b, ask, Ok(Some(later)));
    }
    if sels.is_empty() {
        return Ok(());
    }
    let (docs, e) = (app.docs.documents(), &mut app.engine);
    if scene == "folds" {
        let text = folded();
        // the char of a place in TEXT
        let char_at = |(line, col): Place| -> usize {
            let before = text.split_inclusive('\n').take(line);
            before.map(|l| l.chars().count()).sum::<usize>() + col
        };
        for (from, to) in [((4, 42), (42, 4)), ((44, 45), (56, 4))] {
            docs.fold_text(e, view, char_at(from), char_at(to));
        }
    }
    docs.place_cursors(e, view, &sels);
    match scene {
        "folds" => {
            // the picture starts at line 4
            docs.scroll_view(view, mynd::ScrollBy::Top);
            docs.scroll_view(view, mynd::ScrollBy::Lines(3));
        }
        "replaced" => docs.type_text(b, e, view, "x", false)?,
        "composed" => docs.type_text(b, e, view, "\u{65E5}\u{672C}\u{8A9E}", true)?,
        _ => {}
    }
    app.sync_chrome();
    Ok(())
}
