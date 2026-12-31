//! The cursors, the selections and copy in a file's view (docs/develop/text-pane.md). The moves themselves are the view's
//! (`mynd`); a command acts on the view that has the focus of its window, else on the file that shows there, and only
//! that window gets a new frame. A command that asks for more cursors than a view has changes nothing, and a notice says
//! so ([`App::too_many`]).

use mynd::view::ViewModel;
use mynd::{Look, Motion, Obj, TooMany, thousands};
use serde_json::json;
use skra::pieces::How;
use tidindi::{DedupTag, Level, Notice};

use crate::frame::{App, Changed};

/// How many characters of the text that a command looked for the notice quotes.
const QUOTED: usize = 40;

/// The name of each motion in the commands `cursor.NAME` and `select.NAME`.
const MOTIONS: [(&str, Motion); 16] = [
    ("line-text", Motion::LineText),
    ("line-home", Motion::LineHome),
    ("paragraph-up", Motion::ParagraphUp),
    ("paragraph-down", Motion::ParagraphDown),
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
        let view = self.edited_view(os)?;
        match self.hold_command(os, view, id)? {
            Some(done) => Ok(done),
            None => self.cursor_in(os, view, id),
        }
    }

    /// [`App::cursor_command`] in view VIEW, at once.
    pub(crate) fn cursor_in(
        &mut self,
        os: u64,
        view: Obj<ViewModel>,
        id: &str,
    ) -> villa::Result<Changed> {
        let look = match id {
            "cursor.next-match" => Some(Look::Next),
            "cursor.skip-match" => Some(Look::Skip),
            "cursor.all-matches" => Some(Look::All),
            "cursor.bracket" => Some(Look::Bracket(false)),
            "select.bracket" => Some(Look::Bracket(true)),
            _ => None,
        };
        if let Some(look) = look {
            return self.look_for(os, view, look);
        }
        if id == "edit.copy-append" {
            return self.copy_append(os, view);
        }
        if id == "edit.copy" {
            // while a piece is edited its text is as any other one
            let piece = self.tab_of_piece(view);
            if let Some(tab) = piece.filter(|_| self.docs.docs().editable(view).is_err()) {
                return self.copy_piece(os, tab.0);
            }
            let taken = self.docs.documents().copy_selection(view)?;
            return Ok(taken.map_or(Changed::Nothing, |t| self.copied(os, view, How::Copied, &t)));
        }
        let docs = self.docs.documents();
        let e = &mut self.engine;
        let unknown = || villa::Error::unavailable("The editor cannot do this yet.");
        let done = match id.split_once('.') {
            Some(("select", "all")) => Ok(docs.select_all(e, view)),
            Some(("select", "set-mark")) => Ok(docs.set_mark(e, view)),
            Some(("select", "line")) => Ok(docs.select_lines(e, view)),
            Some(("select", "paragraph")) => Ok(docs.select_paragraphs(e, view)),
            Some(("cursor", "swap-mark")) => Ok(docs.swap_ends(e, view)),
            Some(("cursor", "view-spot")) => Ok(docs.view_spot(e, view)),
            Some(("cursor", "add-above")) => docs.add_beside(e, view, true),
            Some(("cursor", "add-below")) => docs.add_beside(e, view, false),
            Some(("cursor", "each-line")) => docs.each_line(e, view),
            Some(("cursor", "undo")) => Ok(docs.undo_cursors(e, view)),
            Some(("cursor", "single")) => Ok(docs.one_cursor(e, view)),
            Some((kind, name)) => {
                let (_, motion) = MOTIONS
                    .iter()
                    .find(|(n, _)| *n == name)
                    .ok_or_else(unknown)?;
                Ok(docs.move_cursor(e, view, *motion, kind == "select"))
            }
            None => return Err(unknown()),
        };
        match done {
            Err(asked) => return Ok(self.too_many(&asked)),
            // Escape with one cursor and nothing selected closes the find card
            Ok(false) if id == "cursor.single" => {
                if self.find_drop(os) {
                    return Ok(self.all_dirty());
                }
            }
            Ok(_) => {}
        }
        self.sync_chrome();
        Ok(self.dirty(os))
    }

    /// A command or a drag ASKED for more cursors than a view has: the ones that were there stayed, and a notice says so.
    pub(crate) fn too_many(&mut self, asked: &TooMany) -> Changed {
        let count = thousands(asked.places);
        let what = match &asked.text {
            Some(text) => {
                let line = text.lines().next().unwrap_or_default();
                let cut: String = line.chars().take(QUOTED).collect();
                let more = if cut.len() < text.len() {
                    "\u{2026}"
                } else {
                    ""
                };
                format!("\u{201c}{cut}{more}\u{201d} is in this file {count} times.")
            }
            None => format!("This asks for {count} cursors."),
        };
        self.notices.post(Notice {
            source: "editor".into(),
            level: Level::Warning,
            title: "No cursors were added".to_owned(),
            text: format!(
                "{what} The limit is {} cursors (editor.cursor.most).",
                thousands(self.fixed.cursors_most)
            ),
            key: Some(DedupTag("cursor:limit".to_owned())),
            ..Notice::default()
        });
        self.all_dirty()
    }
}

macro_rules! cursor_command {
    ($id:literal, $title:literal, $doc:literal $(, $group:expr)?) => {
        bod::command! {
            id: $id,
            title: $title,
            doc: $doc,
            args: bod::ArgSpec::NONE,
            exposure: bod::Exposure::Palette,
            $(group: $group,)?
            handler: |_cx, _args| Ok(json!({ "cursor": $id })),
        }
    };
}

cursor_command!(
    "cursor.line-text",
    "Cursor to the first letter of the line",
    "Move the cursor to the first letter of its line."
);
cursor_command!(
    "select.line-text",
    "Select to the first letter of the line",
    "Select up to the first letter of the line."
);
cursor_command!(
    "cursor.line-home",
    "Cursor home",
    "Move the cursor to the first letter of its line, and from there to the start."
);
cursor_command!(
    "select.line-home",
    "Select home",
    "Select up to the first letter of the line, and from there to the start."
);
cursor_command!(
    "cursor.paragraph-up",
    "Cursor to the paragraph before",
    "Move the cursor to the empty line above the paragraph."
);
cursor_command!(
    "select.paragraph-up",
    "Select to the paragraph before",
    "Select up to the empty line above the paragraph."
);
cursor_command!(
    "cursor.paragraph-down",
    "Cursor to the next paragraph",
    "Move the cursor to the empty line below the paragraph."
);
cursor_command!(
    "select.paragraph-down",
    "Select to the next paragraph",
    "Select up to the empty line below the paragraph."
);
cursor_command!(
    "cursor.bracket",
    "Go to the other bracket",
    "Move the cursor to the partner of its bracket, or to the end of the pair around it."
);
cursor_command!(
    "select.bracket",
    "Select to the other bracket",
    "Select up to the partner of the bracket at the cursor."
);
cursor_command!(
    "cursor.swap-mark",
    "Go to the other end of the selection",
    "Exchange the cursor and the other end of its selection."
);
cursor_command!(
    "cursor.view-spot",
    "Cursor to the middle of the view",
    "Move the cursor to the middle row that shows, then to the top one, then to the bottom one."
);
cursor_command!(
    "select.line",
    "Select the line",
    "Select the whole line; again, the next one too.",
    bod::Group::at(bod::Menu::Selection, 1, 2)
);
cursor_command!(
    "select.paragraph",
    "Select the paragraph",
    "Select the paragraph; again, the next one too.",
    bod::Group::at(bod::Menu::Selection, 1, 3)
);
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
cursor_command!(
    "cursor.add-above",
    "Add a cursor above",
    "Add a cursor in the row above each cursor, in the same column.",
    bod::Group::at(bod::Menu::Selection, 2, 1)
);
cursor_command!(
    "cursor.add-below",
    "Add a cursor below",
    "Add a cursor in the row below each cursor, in the same column.",
    bod::Group::at(bod::Menu::Selection, 2, 2)
);
cursor_command!(
    "cursor.next-match",
    "Select the next place of the selection",
    "Select the word at the cursor; then, each time, one more place of the selected text.",
    bod::Group::at(bod::Menu::Selection, 2, 4).short("Select the next match")
);
cursor_command!(
    "cursor.skip-match",
    "Skip to the next place of the selection",
    "Let the newest selection go, and select the next place of its text."
);
cursor_command!(
    "cursor.all-matches",
    "Select all places of the selection",
    "Select every place of the selected text in the file, or of the word at the cursor.",
    bod::Group::at(bod::Menu::Selection, 2, 5).short("Select all matches")
);
cursor_command!(
    "cursor.each-line",
    "Add a cursor to each selected line",
    "Put a cursor at the end of each line that is selected.",
    bod::Group::at(bod::Menu::Selection, 2, 3)
);
cursor_command!(
    "cursor.undo",
    "Undo the last cursor change",
    "Put the cursors back where they were before their last change. A change of the text ends that.",
    bod::Group::at(bod::Menu::Selection, 3, 2).short("Take the last cursor back")
);
cursor_command!(
    "cursor.single",
    "Back to one cursor",
    "Keep only the newest cursor; with one cursor, let its selection go.",
    bod::Group::at(bod::Menu::Selection, 3, 1).short("Keep one cursor")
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
    "Select all the text of the file.",
    bod::Group::at(bod::Menu::Selection, 1, 1)
);
cursor_command!(
    "select.set-mark",
    "Set the mark",
    "Put the mark at the cursor: the cursor keys select from it, until a copy or a press."
);
cursor_command!(
    "edit.copy",
    "Copy",
    "Put the selected text on the clipboard.",
    bod::Group::at(bod::Menu::Edit, 2, 2)
);
