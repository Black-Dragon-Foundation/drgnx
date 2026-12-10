//! The fonts as settings (`drgnx::fonts`): a `font.*` setting changes the fonts at once, as a new generation.
//! test-pattern: set an override, poll the settings, read the generation and the fonts' size.

use drgnx::fonts::key;
use drgnx::frame::{App, Changed};
use serde_json::json;
use stafr::Role;

#[test]
fn a_font_setting_change_applies_at_once() {
    saman::entry(|b| {
        let mut app = App::new(b).unwrap();
        app.add_window(1, (1024, 768), 120);
        assert_eq!(app.fonts().generation(), 0);
        assert_eq!(app.fonts().settings().get(Role::Code).size.0, 13.5);
        // nothing changed yet: nothing to do
        assert_eq!(app.poll_settings().unwrap(), Changed::Nothing);
        app.settings()
            .set_override(b, &key(Role::Code, "size"), json!(15.0), None, "test")
            .unwrap();
        assert_eq!(app.poll_settings().unwrap(), Changed::Redraw);
        assert_eq!(app.fonts().generation(), 1);
        assert_eq!(app.fonts().settings().get(Role::Code).size.0, 15.0);
        // the other roles keep the look's fonts
        assert_eq!(app.fonts().settings().get(Role::Ui).size.0, 13.0);
        // a change to another family is one more generation
        app.settings()
            .set_override(
                b,
                &key(Role::Ui, "family"),
                json!("DejaVu Sans"),
                None,
                "test",
            )
            .unwrap();
        assert_eq!(app.poll_settings().unwrap(), Changed::Redraw);
        assert_eq!(app.fonts().generation(), 2);
    })
    .unwrap();
}

#[test]
fn a_text_setting_reapplies_at_once() {
    saman::entry(|b| {
        use stafr::lcd::{Antialias, Order};
        let mut app = App::new(b).unwrap();
        app.add_window(1, (1024, 768), 120);
        let q = app.fonts().settings().quality();
        assert_eq!(q.antialias, Antialias::Auto);
        let gen0 = app.fonts().generation();
        app.settings()
            .set_override(b, "text.antialias", json!("grey"), None, "test")
            .unwrap();
        // no restart: the next poll has it, as a new generation (no old mask is found again), and every window redraws
        assert_eq!(app.poll_settings().unwrap(), Changed::Redraw);
        assert_eq!(app.fonts().generation(), gen0 + 1);
        assert_eq!(app.fonts().settings().quality().antialias, Antialias::Grey);
        app.settings()
            .set_override(b, "text.lcd-order", json!("bgr"), None, "test")
            .unwrap();
        app.settings()
            .set_override(b, "text.gamma", json!(1.8), None, "test")
            .unwrap();
        app.settings()
            .set_override(b, "text.stem-darkening", json!(true), None, "test")
            .unwrap();
        assert_eq!(app.poll_settings().unwrap(), Changed::Redraw);
        let q = app.fonts().settings().quality();
        assert_eq!(q.lcd_order, Some(Order::Bgr));
        assert_eq!(q.gamma, 1.8);
        assert!(q.stem_darkening);
        assert_eq!(app.fonts().generation(), gen0 + 2);
    })
    .unwrap();
}

#[test]
fn every_role_has_its_five_settings_with_the_looks_defaults() {
    saman::entry(|b| {
        let app = App::new(b).unwrap();
        let s = app.settings();
        for role in Role::ALL {
            assert!(s.get::<String>(&key(role, "family")).is_ok(), "{role:?}");
            assert!(s.get::<f64>(&key(role, "size")).is_ok(), "{role:?}");
            assert!(s.get::<i64>(&key(role, "weight")).is_ok(), "{role:?}");
            assert!(s.get::<bool>(&key(role, "italic")).is_ok(), "{role:?}");
            assert!(s.get::<f64>(&key(role, "line-height")).is_ok(), "{role:?}");
        }
        assert_eq!(app.fonts().settings(), &stafr::FontSettings::default());
    })
    .unwrap();
}
