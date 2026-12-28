//! The cursor, the selection and copy in a file's view (docs/develop/text-pane.md). The moves themselves are the view's
//! (`mynd`); a command acts on the view that has the focus of its window, else on the file that shows there, and only
//! that window gets a new frame.

use mynd::Motion;
use serde_json::json;

use crate::frame::{App, Changed, WindowAct};

/// The name of each motion in the commands `cursor.NAME` and `select.NAME`.
const MOTIONS: [(&str, Motion); 12] = [
    ("up", Motion::Up),
    ("down", Motion::Down),
    ("left", Motion::Left),
    ("right", Motion::Right),
    ("word-left", Motion::WordLeft),
    ("word-right", Motion::WordRight),
    ("line-start", Motion::LineStart),
    ("line-end", Motion::LineEnd),
    ("doc-start", Motion::DocStart),
    ("doc-end", Motion::DocEnd),
    ("page-up", Motion::PageUp),
    ("page-down", Motion::PageDown),
];

impl App {
    /// Run the cursor, selection or copy command ID in window OS.
    pub(crate) fn cursor_command(&mut self, os: u64, id: &str) -> villa::Result<Changed> {
        let focused = self.docs.documents().focused_view(os);
        let view = focused
            .or_else(|| self.shown_view(os).map(|(_, v)| v))
            .ok_or_else(|| villa::Error::invalid("No file is open."))?;
        let docs = self.docs.documents();
        let unknown = || villa::Error::unavailable("The editor cannot do this yet.");
        match id.split_once('.') {
            Some(("edit", "copy")) => {
                return Ok(match docs.copy_selection(view)? {
                    Some(text) => self.shell_act(os, WindowAct::CopyText(text)),
                    None => Changed::Nothing,
                });
            }
            Some(("select", "all")) => {
                docs.select_all(&mut self.engine, view);
            }
            Some(("select", "set-mark")) => {
                docs.set_mark(&mut self.engine, view);
            }
            Some((kind, name)) => {
                let (_, motion) = MOTIONS
                    .iter()
                    .find(|(n, _)| *n == name)
                    .ok_or_else(unknown)?;
                docs.move_cursor(&mut self.engine, view, *motion, kind == "select");
            }
            None => return Err(unknown()),
        }
        self.sync_chrome();
        Ok(self.dirty(os))
    }
}

macro_rules! cursor_command {
    ($id:literal, $title:literal, $doc:literal) => {
        bod::command! {
            id: $id,
            title: $title,
            doc: $doc,
            args: bod::ArgSpec::NONE,
            exposure: bod::Exposure::Palette,
            handler: |_cx, _args| Ok(json!({ "cursor": $id })),
        }
    };
}

cursor_command!(
    "cursor.up",
    "Cursor up",
    "Move the cursor up one line, to the column that it wants."
);
cursor_command!(
    "cursor.down",
    "Cursor down",
    "Move the cursor down one line, to the column that it wants."
);
cursor_command!(
    "cursor.left",
    "Cursor left",
    "Move the cursor one character to the left."
);
cursor_command!(
    "cursor.right",
    "Cursor right",
    "Move the cursor one character to the right."
);
cursor_command!(
    "cursor.word-left",
    "Cursor to the word before",
    "Move the cursor to the start of the word before it."
);
cursor_command!(
    "cursor.word-right",
    "Cursor to the next word",
    "Move the cursor to the end of the word after it."
);
cursor_command!(
    "cursor.line-start",
    "Cursor to the start of the line",
    "Move the cursor to the start of its line."
);
cursor_command!(
    "cursor.line-end",
    "Cursor to the end of the line",
    "Move the cursor to the end of its line."
);
cursor_command!(
    "cursor.doc-start",
    "Cursor to the start of the file",
    "Move the cursor to the first character of the file."
);
cursor_command!(
    "cursor.doc-end",
    "Cursor to the end of the file",
    "Move the cursor to the end of the last line."
);
cursor_command!(
    "cursor.page-up",
    "Cursor up a page",
    "Move the cursor and the text up by one view of lines, less one line."
);
cursor_command!(
    "cursor.page-down",
    "Cursor down a page",
    "Move the cursor and the text down by one view of lines, less one line."
);
cursor_command!("select.up", "Select up", "Select up to the line above.");
cursor_command!("select.down", "Select down", "Select up to the line below.");
cursor_command!(
    "select.left",
    "Select left",
    "Select one character to the left."
);
cursor_command!(
    "select.right",
    "Select right",
    "Select one character to the right."
);
cursor_command!(
    "select.word-left",
    "Select to the word before",
    "Select to the start of the word before the cursor."
);
cursor_command!(
    "select.word-right",
    "Select to the next word",
    "Select to the end of the word after the cursor."
);
cursor_command!(
    "select.line-start",
    "Select to the start of the line",
    "Select to the start of the cursor's line."
);
cursor_command!(
    "select.line-end",
    "Select to the end of the line",
    "Select to the end of the cursor's line."
);
cursor_command!(
    "select.doc-start",
    "Select to the start of the file",
    "Select from the cursor to the start of the file."
);
cursor_command!(
    "select.doc-end",
    "Select to the end of the file",
    "Select from the cursor to the end of the file."
);
cursor_command!(
    "select.page-up",
    "Select up a page",
    "Select one view of lines up."
);
cursor_command!(
    "select.page-down",
    "Select down a page",
    "Select one view of lines down."
);
cursor_command!(
    "select.all",
    "Select all",
    "Select all the text of the file."
);
cursor_command!(
    "select.set-mark",
    "Set the mark",
    "Put the mark at the cursor: the cursor keys select from it, until a copy or a press."
);
cursor_command!(
    "edit.copy",
    "Copy",
    "Put the selected text on the clipboard."
);
