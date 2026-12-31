//! The question before the folder of an agent program goes. The app has no hub here, so a call that it makes shows as
//! the sentence that says so.

use lykill::{KeyCode, KeyEvent, Named};
use serde_json::json;
use skel::event::{ConfigureEv, Record, ShellEvent};

use super::*;
use crate::frame::Changed;

const W: u64 = 7;
const NO_HUB: &str = "The hub is not running.";

/// An app whose Extensions page holds the made agent, installed, with its question open.
fn asked(b: &saman::Blocking) -> App {
    let mut app = App::new(b).unwrap();
    app.add_window(W, (900, 600), 120);
    app.hold_extensions(W, "agentask").unwrap();
    assert!(app.extensions.ask.is_some());
    assert_eq!(app.extensions.error, "");
    app
}

/// The page of the made agent as the hub tells it, KEEPS or not.
fn page(app: &mut App, keeps: bool) {
    let page = json!({ "keeps": keeps });
    app.extensions_told(&ExtMsg::Page("echo".to_owned(), Ok(page)));
}

#[test]
fn keep_takes_the_question_away_and_changes_nothing() {
    saman::entry(|b| {
        let mut app = asked(b);
        app.extensions_press(W, "extensions.keep", None);
        assert!(app.extensions.ask.is_none());
        assert_eq!(app.extensions.error, "", "a call was made");
    })
    .unwrap();
}

/// The frames of window W that are due, each shown at once.
fn drawn(b: &saman::Blocking, app: &mut App) {
    while let Some(frame) = app.commit(b) {
        app.committed(frame.window, true);
        app.step(Record::new(ShellEvent::FrameReady, frame.window, 0))
            .unwrap();
    }
}

/// Escape and the first focus give Keep; Remove has the focus only after an arrow, and no other key moves it.
#[test]
fn the_keys_of_the_question_give_keep_first() {
    saman::entry(|b| {
        let mut app = App::new(b).unwrap();
        app.add_window(W, (900, 600), 120);
        let ev = ConfigureEv {
            w: 900,
            h: 600,
            states: 0,
            serial: 1,
        };
        app.step(Record::new(ShellEvent::Configure(ev), W, 0))
            .unwrap();
        app.hold_extensions(W, "agentask").unwrap();
        app.docs.documents().clear_focus(W);
        drawn(b, &mut app);
        let buttons: Vec<_> = {
            let docs = app.docs.docs();
            let tagged = docs.tagged(W, page::ASK);
            tagged.into_iter().filter(|o| docs.focusable(*o)).collect()
        };
        assert_eq!(buttons.len(), 2, "Keep and Remove");
        let focused = |app: &App| app.docs.docs().focused(W);
        assert_eq!(focused(&app), Some(buttons[0]), "Keep first");
        let key =
            |app: &mut App, named| app.extensions_key(W, KeyEvent::plain(KeyCode::Named(named)));
        assert_eq!(key(&mut app, Named::Down), Some(Changed::Nothing));
        assert_eq!(focused(&app), Some(buttons[0]));
        key(&mut app, Named::Right);
        assert_eq!(focused(&app), Some(buttons[1]), "Remove after the arrow");
        key(&mut app, Named::Left);
        assert_eq!(focused(&app), Some(buttons[0]));
        key(&mut app, Named::Right);
        key(&mut app, Named::Escape);
        assert!(app.extensions.ask.is_none(), "Escape keeps");
        assert_eq!(app.extensions.error, "", "a call was made");
    })
    .unwrap();
}

/// The user says yes to what the card says: in the narrow window each long value is there to its end.
#[test]
fn the_long_values_of_a_card_wrap_and_are_not_cut() {
    saman::entry(|b| {
        let mut app = App::new(b).unwrap();
        app.add_window(W, (640, 900), 120);
        let ev = ConfigureEv {
            w: 640,
            h: 900,
            states: 0,
            serial: 1,
        };
        app.step(Record::new(ShellEvent::Configure(ev), W, 0))
            .unwrap();
        app.hold_extensions(W, "agentargs").unwrap();
        drawn(b, &mut app);
        let texts: Vec<_> = app
            .window_boxes(W)
            .into_iter()
            .filter(|x| x.kind == "text")
            .collect();
        let one = texts.iter().find(|x| x.text == "Runs").expect("the label");
        let value = |part: &str| {
            let value = texts
                .iter()
                .find(|x| x.text.contains(part))
                .unwrap_or_else(|| panic!("no value holds {part}"));
            assert!(value.rect.x.0 + value.rect.w.0 <= 640.0, "{part}");
            value.rect
        };
        let long = value("--theme-follows-the-editor");
        assert!(
            long.h.0 > 1.5 * one.rect.h.0,
            "the long value stands on one line"
        );
        let (first, second) = (value("api.example.org:443"), value("login.example.org:443"));
        assert!(
            second.y.0 >= first.y.0 + first.h.0,
            "the hosts stand on one line"
        );
    })
    .unwrap();
}

#[test]
fn a_removal_asks_only_when_the_folder_holds_something() {
    saman::entry(|b| {
        let mut app = asked(b);
        app.extensions_press(W, "extensions.keep", None);
        // the press reads the page again, and the removal waits for it
        app.extensions.removing = Some(("echo".to_owned(), W));
        page(&mut app, true);
        assert!(app.extensions.ask.is_some());
        assert_eq!(app.extensions.error, "", "removed with no question");
        app.extensions_press(W, "extensions.keep", None);
        app.extensions.removing = Some(("echo".to_owned(), W));
        page(&mut app, false);
        assert!(app.extensions.ask.is_none());
        assert_eq!(app.extensions.error, NO_HUB, "the call of the removal");
        // a page that nothing waits for removes nothing
        app.extensions.error.clear();
        page(&mut app, false);
        assert_eq!(app.extensions.error, "");
    })
    .unwrap();
}
