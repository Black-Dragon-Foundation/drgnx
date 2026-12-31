//! Pictures of the settings page: the editor's own settings, with some set as a hub would say it.

use mot::Theme;
use serde_json::{Value, json};

use super::WINDOW;
use crate::frame::App;

/// `settings-page[-narrow]`, `settings-modified`, `settings-none` and `settings-nohub`.
pub(super) fn draw(
    b: &saman::Blocking,
    app: &mut App,
    theme: &Theme,
    name: &str,
) -> villa::Result<()> {
    let scene = name.split('-').nth(1).unwrap_or_default();
    app.open_settings(WINDOW)?;
    app.scene_frame(b, WINDOW, theme)?;
    let changed: &[(&str, Value, &str)] = if scene == "nohub" {
        &[]
    } else {
        &[
            ("editor.tab-size", json!(2), "user"),
            ("editor.line-numbers", json!(false), "machine"),
            ("editor.copy-limit", json!(16), "user"),
        ]
    };
    let words = match scene {
        "modified" => "@modified",
        "none" => "tab sise",
        _ => "",
    };
    app.scene_settings(scene == "nohub", changed, words);
    app.scene_frame(b, WINDOW, theme)?;
    Ok(())
}
