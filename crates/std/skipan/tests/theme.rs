//! The theme switch (docs/develop/standards/ui-kit.md): a switch of theme is one damage event.

use std::sync::Arc;

use mot::Theme;
use serde_json::json;
use skipan::{Level, Settings, THEME_KEY, ThemeSwitch};

#[test]
fn theme_switch_redraws() {
    saman::entry(|b| {
        let settings = Arc::new(Settings::new());
        let mut sw = ThemeSwitch::new(Arc::clone(&settings), Theme::builtin()).expect("starts");
        assert_eq!(sw.current().name(), "dark");
        assert_eq!(sw.damage_events(), 0);
        // nothing changed: no redraw
        assert!(!sw.poll().expect("polls"));
        // an unrelated setting is no redraw
        settings
            .define("editor.wrap", skipan::Kind::Bool, json!(false))
            .expect("defines");
        settings
            .set(b, "editor.wrap", json!(true), Level::User)
            .expect("sets");
        assert!(!sw.poll().expect("polls"));
        assert_eq!(sw.damage_events(), 0);
        // the switch: one damage event, and the new theme draws
        settings
            .set(b, THEME_KEY, json!("light"), Level::User)
            .expect("sets");
        assert!(sw.poll().expect("polls"));
        assert_eq!(sw.current().name(), "light");
        assert_eq!(sw.damage_events(), 1);
        // two changes before a poll: still one switch
        settings
            .set(b, THEME_KEY, json!("high-contrast"), Level::User)
            .expect("sets");
        settings
            .set(b, THEME_KEY, json!("dark"), Level::User)
            .expect("sets");
        assert!(sw.poll().expect("polls"));
        assert_eq!(sw.damage_events(), 2);
        // the same theme again is not a change
        settings
            .set(b, THEME_KEY, json!("dark"), Level::User)
            .expect("sets");
        assert!(!sw.poll().expect("polls"));
        assert_eq!(sw.damage_events(), 2);
        // a theme that does not exist is reported and the current one stays
        settings
            .set(b, THEME_KEY, json!("nope"), Level::User)
            .expect("sets");
        let e = sw.poll().expect_err("no such theme");
        assert_eq!(e.kind(), villa::Kind::NotFound);
        assert_eq!(sw.current().name(), "dark");
    })
    .unwrap();
}

#[test]
fn a_switch_follows_a_theme_setting_the_shipped_table_defined() {
    // the editor's settings define `ui.theme` from `settings/defaults.toml` before the switch starts
    let settings = Arc::new(Settings::new());
    settings
        .define(THEME_KEY, skipan::Kind::Str, json!("dark"))
        .expect("defines");
    let sw = ThemeSwitch::new(Arc::clone(&settings), Theme::builtin());
    assert!(
        sw.is_ok(),
        "a defined key refused the switch: {:?}",
        sw.err()
    );
}

#[test]
fn an_unknown_theme_at_the_start_falls_back_to_the_default() {
    saman::entry(|b| {
        // a typo in the user's file never stops the editor: it starts in the default theme
        let settings = Arc::new(Settings::new());
        settings
            .define(THEME_KEY, skipan::Kind::Str, json!("dark"))
            .expect("defines");
        settings
            .set_override(b, THEME_KEY, json!("nope"), None, "test")
            .expect("sets");
        let sw = ThemeSwitch::new(Arc::clone(&settings), Theme::builtin());
        assert_eq!(
            sw.ok().map(|s| s.current().name().to_owned()),
            Some("dark".to_owned())
        );
    })
    .unwrap();
}
