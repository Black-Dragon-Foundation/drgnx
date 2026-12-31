//! Pictures of the settings page: the editor's own settings, with some set as a hub would say it.

use mot::Theme;
use runstav::methods::search::{AiRuns, TextModelAnswer};
use serde_json::{Value, json};

use super::WINDOW;
use crate::frame::App;

/// The model of the mockups c8 and c14 in STATE.
fn model(state: &str) -> TextModelAnswer {
    TextModelAnswer {
        model: "qwen2.5-coder-1.5b".into(),
        name: "Qwen2.5-Coder 1.5B".into(),
        licence: "Apache 2.0".into(),
        source: "huggingface.co".into(),
        bytes: 1_640_000_000,
        installed: false,
        have: (state == "download").then_some(677_000_000),
        error: (state == "failed").then(|| "huggingface.co did not answer.".into()),
        here: (state == "failed").then_some(677_000_000),
        runs: AiRuns::Card,
    }
}

/// `settings-page[-narrow]`, `settings-modified`, `settings-none`, `settings-nohub` and `settings-ai-STATE` (the row of
/// the AI text: `offer`, `download`, `failed`).
pub(super) fn draw(
    b: &saman::Blocking,
    app: &mut App,
    theme: &Theme,
    name: &str,
) -> villa::Result<()> {
    let scene = name.split('-').nth(1).unwrap_or_default();
    app.open_settings(WINDOW)?;
    app.scene_frame(b, WINDOW, theme)?;
    let state = name.split('-').nth(2).unwrap_or_default();
    let changed: &[(&str, Value, &str)] =
        if scene == "nohub" || (scene == "ai" && state != "download") {
            &[]
        } else if scene == "ai" {
            &[("completion.ai", json!(true), "user")]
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
        "ai" => "completion.ai",
        _ => "",
    };
    app.scene_settings(scene == "nohub", changed, words);
    if scene == "ai" {
        app.scene_ai(model(state));
    }
    app.scene_frame(b, WINDOW, theme)?;
    Ok(())
}
