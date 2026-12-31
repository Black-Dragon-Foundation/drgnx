//! The question before the folder of an agent program goes. The app has no hub here, so a call that it makes shows as
//! the sentence that says so.

use serde_json::json;

use super::*;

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
