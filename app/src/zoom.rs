//! The zoom commands and the app-zoom setting (docs/guide/zoom.md).
//!
//! A zoom command's handler returns its action; the app applies it, because a `bod` handler does not see the app's
//! state. The app level is the setting `ui.zoom`, defined once here: the command writes an override of it and the
//! settings' watch applies it, so the setting is the app zoom's one owner.

use kvardi::Level;
use serde_json::{Value, json};
use skipan::{Decoder, Kind, Options, Settings};
use std::sync::Arc;

/// The setting that holds the app's zoom (a fraction: 1.0 is 100 %, up to 2.0).
pub const SETTING: &str = "ui.zoom";

/// One step in, one step out, or back to 100 %.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    In,
    Out,
    Reset,
}

/// What a zoom command asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ZoomAction {
    pub level: Level,
    pub step: Step,
}

impl ZoomAction {
    /// The zoom one step from CUR (a reset is 100 %), inside the level's range.
    pub fn next(self, cur: f32) -> f32 {
        match self.step {
            Step::Reset => 1.0,
            Step::In => kvardi::step_level(self.level, cur, 1),
            Step::Out => kvardi::step_level(self.level, cur, -1),
        }
    }

    fn value(self) -> Value {
        let level = match self.level {
            Level::App => "app",
            Level::Window => "window",
            Level::Pane => "pane",
            Level::Panel => "panel",
        };
        let step = match self.step {
            Step::In => "in",
            Step::Out => "out",
            Step::Reset => "reset",
        };
        json!({ "level": level, "step": step })
    }

    /// The action a zoom command's handler returned.
    pub fn parse(v: &Value) -> villa::Result<ZoomAction> {
        let level = match v["level"].as_str() {
            Some("app") => Level::App,
            Some("window") => Level::Window,
            Some("pane") => Level::Pane,
            Some("panel") => Level::Panel,
            _ => return Err(villa::Error::invalid("A zoom action names no level.")),
        };
        let step = match v["step"].as_str() {
            Some("in") => Step::In,
            Some("out") => Step::Out,
            Some("reset") => Step::Reset,
            _ => return Err(villa::Error::invalid("A zoom action names no step.")),
        };
        Ok(ZoomAction { level, step })
    }
}

/// Run the zoom command ID on REGISTRY, as the user: the action it asks for.
pub fn run(registry: &bod::Registry, id: &str) -> villa::Result<ZoomAction> {
    let v = registry.run(id, Value::Null, &mut bod::Cx::user())?;
    ZoomAction::parse(&v)
}

/// Define `ui.zoom` on SETTINGS: 100 % to 200 %.
pub fn define(settings: &Settings) -> villa::Result<()> {
    let decoder: Decoder = Arc::new(|v| {
        let (lo, hi) = Level::App.range();
        match v.as_f64() {
            Some(z) if z >= f64::from(lo) && z <= f64::from(hi) => Ok(()),
            _ => Err(villa::Error::invalid(
                "The app's zoom is a number from 1.0 (100 %) to 2.0 (200 %).",
            )),
        }
    });
    settings.define_with(
        SETTING,
        Kind::Float,
        json!(1.0),
        Options {
            decoder: Some(decoder),
            ..Options::default()
        },
    )
}

fn action(level: Level, step: Step) -> villa::Result<Value> {
    Ok(ZoomAction { level, step }.value())
}

bod::command! {
    id: "zoom.pane-in",
    title: "Zoom the pane in",
    doc: "Make the text of the focused pane one step (10 %) larger, up to 300 %.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| action(Level::Pane, Step::In),
}

bod::command! {
    id: "zoom.pane-out",
    title: "Zoom the pane out",
    doc: "Make the text of the focused pane one step (10 %) smaller, down to 50 %.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| action(Level::Pane, Step::Out),
}

bod::command! {
    id: "zoom.pane-reset",
    title: "Reset the pane's zoom",
    doc: "Put the focused pane back at 100 %.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| action(Level::Pane, Step::Reset),
}

bod::command! {
    id: "zoom.window-in",
    title: "Zoom the window in",
    doc: "Make everything in this window one step (10 %) larger on this display, up to 300 %.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| action(Level::Window, Step::In),
}

bod::command! {
    id: "zoom.window-out",
    title: "Zoom the window out",
    doc: "Make everything in this window one step (10 %) smaller on this display, down to 50 %.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| action(Level::Window, Step::Out),
}

bod::command! {
    id: "zoom.window-reset",
    title: "Reset the window's zoom",
    doc: "Put this window back at 100 % on this display.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| action(Level::Window, Step::Reset),
}

bod::command! {
    id: "zoom.app-in",
    title: "Zoom the app in",
    doc: "Make everything in every window one step (10 %) larger, up to 200 %. It sets the setting ui.zoom.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| action(Level::App, Step::In),
}

bod::command! {
    id: "zoom.app-out",
    title: "Zoom the app out",
    doc: "Make everything in every window one step (10 %) smaller, down to 100 %. It sets the setting ui.zoom.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| action(Level::App, Step::Out),
}

bod::command! {
    id: "zoom.app-reset",
    title: "Reset the app's zoom",
    doc: "Put every window back at 100 %. It sets the setting ui.zoom.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| action(Level::App, Step::Reset),
}
