//! The values that were fixed numbers and are settings now. The app reads them here, once after each change, and gives
//! each part its own: a crate below the app reads no setting.

use std::time::Duration;

/// The values as the settings have them now.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Fixed {
    pub(crate) tab_size: u32,
    pub(crate) line_numbers: bool,
    pub(crate) cursor_blinks: bool,
    pub(crate) blink_time: Duration,
    pub(crate) cursor_width: f32,
    pub(crate) cursors_most: usize,
    pub(crate) copy_most: usize,
    pub(crate) chord_wait: Duration,
    pub(crate) double_click_ns: u64,
    pub(crate) double_click_px: f64,
    pub(crate) drag_px: f32,
    pub(crate) fold_below: u32,
    pub(crate) notices_shown: usize,
    pub(crate) notices_listed: usize,
    pub(crate) recent_projects: usize,
    pub(crate) recent_files: usize,
    pub(crate) recent_commands: usize,
    pub(crate) closed_tabs: usize,
    pub(crate) found: usize,
    pub(crate) history_found: usize,
    pub(crate) places_projects: usize,
    pub(crate) places_windows: usize,
    pub(crate) lines_before: usize,
    pub(crate) lines_after: usize,
    pub(crate) last_steps: usize,
    pub(crate) change_lines: usize,
    pub(crate) message_rows: usize,
    pub(crate) output_lines: usize,
    pub(crate) earlier: u32,
    pub(crate) inline_values: bool,
    pub(crate) preview_tabs: bool,
}

/// The keys that [`Fixed`] reads.
const KEYS: [&str; 31] = [
    "tabs.preview",
    "debug.inline-values",
    "editor.tab-size",
    "editor.line-numbers",
    "editor.cursor.blink",
    "editor.cursor.blink-time",
    "editor.cursor.width",
    "editor.cursor.most",
    "editor.copy-limit",
    "keys.chord-wait",
    "ui.double-click-time",
    "ui.double-click-distance",
    "ui.drag-distance",
    "ui.left-panel.fold-below",
    "notices.shown",
    "notices.listed",
    "recent.projects",
    "recent.files",
    "recent.commands",
    "recent.closed-tabs",
    "palette.found",
    "history.found",
    "places.projects",
    "places.windows",
    "compare.lines-before",
    "compare.lines-after",
    "agents.panel.last-steps",
    "agents.panel.change-lines",
    "agents.panel.message-rows",
    "agents.panel.output-lines",
    "agents.panel.earlier",
];

/// Whether a change of KEY is one for [`read`].
pub(crate) fn is_one(key: &str) -> bool {
    KEYS.contains(&key)
}

/// The values of SETTINGS. The settings' bounds hold each value, so no cast can lose a part of one.
pub(crate) fn read(settings: &skipan::Settings) -> villa::Result<Fixed> {
    let n = |key: &str| -> villa::Result<u64> { Ok(settings.get::<i64>(key)?.unsigned_abs()) };
    let size = |key: &str| -> villa::Result<usize> { Ok(n(key)? as usize) };
    let ms = |key: &str| -> villa::Result<Duration> { Ok(Duration::from_millis(n(key)?)) };
    Ok(Fixed {
        tab_size: n("editor.tab-size")? as u32,
        line_numbers: settings.get("editor.line-numbers")?,
        cursor_blinks: settings.get("editor.cursor.blink")?,
        blink_time: ms("editor.cursor.blink-time")?,
        cursor_width: n("editor.cursor.width")? as f32,
        cursors_most: size("editor.cursor.most")?,
        copy_most: size("editor.copy-limit")? << 20,
        chord_wait: ms("keys.chord-wait")?,
        double_click_ns: n("ui.double-click-time")? * 1_000_000,
        double_click_px: n("ui.double-click-distance")? as f64,
        drag_px: n("ui.drag-distance")? as f32,
        fold_below: n("ui.left-panel.fold-below")? as u32,
        notices_shown: size("notices.shown")?,
        notices_listed: size("notices.listed")?,
        recent_projects: size("recent.projects")?,
        recent_files: size("recent.files")?,
        recent_commands: size("recent.commands")?,
        closed_tabs: size("recent.closed-tabs")?,
        found: size("palette.found")?,
        history_found: size("history.found")?,
        places_projects: size("places.projects")?,
        places_windows: size("places.windows")?,
        lines_before: size("compare.lines-before")?,
        lines_after: size("compare.lines-after")?,
        last_steps: size("agents.panel.last-steps")?,
        change_lines: size("agents.panel.change-lines")?,
        message_rows: size("agents.panel.message-rows")?,
        output_lines: size("agents.panel.output-lines")?,
        earlier: n("agents.panel.earlier")? as u32,
        inline_values: settings.get("debug.inline-values")?,
        preview_tabs: settings.get("tabs.preview")?,
    })
}
