//! The fonts as settings (`drgnx::fonts`): a `font.*` setting changes the fonts at once, as a new generation.
//! test-pattern: set an override, poll the settings, read the generation and the fonts' size.

use drgnx::fonts::key;
use drgnx::frame::{App, Changed};
use serde_json::json;
use stafr::Role;

#[test]
fn a_font_setting_change_applies_at_once() {
    let mut app = App::new().unwrap();
    app.add_window(1, (1024, 768), 120);
    assert_eq!(app.fonts().generation(), 0);
    assert_eq!(app.fonts().settings().get(Role::Code).size.0, 13.5);
    // nothing changed yet: nothing to do
    assert_eq!(app.poll_settings().unwrap(), Changed::Nothing);
    app.settings()
        .set_override(&key(Role::Code, "size"), json!(15.0), None, "test")
        .unwrap();
    assert_eq!(app.poll_settings().unwrap(), Changed::Redraw);
    assert_eq!(app.fonts().generation(), 1);
    assert_eq!(app.fonts().settings().get(Role::Code).size.0, 15.0);
    // the other roles keep the look's fonts
    assert_eq!(app.fonts().settings().get(Role::Ui).size.0, 13.0);
    // a change to another family is one more generation
    app.settings()
        .set_override(&key(Role::Ui, "family"), json!("DejaVu Sans"), None, "test")
        .unwrap();
    assert_eq!(app.poll_settings().unwrap(), Changed::Redraw);
    assert_eq!(app.fonts().generation(), 2);
}

#[test]
fn every_role_has_its_five_settings_with_the_looks_defaults() {
    let app = App::new().unwrap();
    let s = app.settings();
    for role in Role::ALL {
        assert!(s.get::<String>(&key(role, "family")).is_ok(), "{role:?}");
        assert!(s.get::<f64>(&key(role, "size")).is_ok(), "{role:?}");
        assert!(s.get::<i64>(&key(role, "weight")).is_ok(), "{role:?}");
        assert!(s.get::<bool>(&key(role, "italic")).is_ok(), "{role:?}");
        assert!(s.get::<f64>(&key(role, "line-height")).is_ok(), "{role:?}");
    }
    assert_eq!(app.fonts().settings(), &stafr::FontSettings::default());
}
