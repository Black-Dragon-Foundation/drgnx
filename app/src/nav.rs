//! The commands of a file's view (docs/develop/text-pane.md): scroll, go to a line, keep the preview tab; what an edit
//! key in a view says; and what the status bar says of the file. A command acts on the file that shows in the focused
//! group of its window.

use mynd::view::ViewModel;
use mynd::{Obj, ScrollBy};
use serde_json::{Value, json};
use skald::builtin::Languages;
use smidja::{GroupId, Origin, Parts, TabId, WinId};
use tidindi::{DedupTag, Level, Notice};

use crate::frame::{App, Changed};
use crate::palette::Mode;

/// What the status bar adds to the language of a file whose colours stopped.
pub(crate) const NO_COLOUR: &str = ", no colour";

/// What the status bar says of the file that shows.
#[derive(Default, Clone)]
pub(crate) struct FileStatus {
    /// How many cursors there are, and how many of them are outside the view: nothing with one.
    pub cursors: String,
    pub outside: String,
    pub cursor: String,
    pub indent: String,
    pub encoding: String,
    pub eol: String,
    pub language: String,
}

impl FileStatus {
    /// The words that hold the room of a file at PATH that no window has shown words of yet.
    pub(crate) fn unread(languages: &Languages, path: &std::path::Path) -> FileStatus {
        FileStatus {
            cursors: String::new(),
            outside: String::new(),
            cursor: "Ln 1, Col 1".to_owned(),
            indent: String::new(),
            encoding: "UTF-8".to_owned(),
            eol: "LF".to_owned(),
            language: language_name(languages, languages.language_of(path).unwrap_or("text"))
                .to_owned(),
        }
    }
}

/// The words for the cursors of a view, by their number and how many of them are outside of it.
pub(crate) fn cursor_words((all, outside): (usize, usize)) -> (String, String) {
    if all < 2 {
        return Default::default();
    }
    let outside = match outside {
        0 => String::new(),
        n => format!(", {} outside the view", mynd::thousands(n)),
    };
    (mynd::cursors_word(all), outside)
}

/// The name the user reads for the language ID.
fn language_name<'a>(languages: &'a Languages, id: &'a str) -> &'a str {
    match id {
        "text" => "Plain text",
        other => languages.language_name(other).unwrap_or(other),
    }
}

/// The line ending of BUF, as its first line ends.
fn eol_of(buf: &vefr::Buffer) -> &'static str {
    match buf.line_chars(0) {
        Some(first) if buf.slice(first.end.saturating_sub(1)..first.end) == "\r" => "CRLF",
        _ => "LF",
    }
}

/// The tab that shows in window WIN of PARTS: the active tab of the centre group the user worked in last (it stays when
/// the focus goes to a dock), else, when that group is gone or has no tab, of the window's first group in layout order.
/// Never a tab of another window.
pub(crate) fn shown_tab(parts: &Parts, win: WinId) -> Option<TabId> {
    let window = parts.windows.iter().find(|w| w.id == win)?;
    let tab_of = |g: &GroupId| parts.groups.get(g)?.active;
    tab_of(&window.center.active_group)
        .or_else(|| window.center.tree.leaves().first().and_then(tab_of))
}

impl App {
    /// Whether a file's view has the focus in window OS, for a test.
    pub fn view_has_focus(&mut self, os: u64) -> bool {
        self.docs.documents().focused_view(os).is_some()
    }

    /// The view of the file that shows in window OS, of its older text in the History, or of the text of the piece in its
    /// Clipboard.
    pub(crate) fn shown_view(&mut self, os: u64) -> Option<(TabId, Obj<ViewModel>)> {
        let win = *self.wins.get(&os)?;
        let snap = self.workbench.snapshot(&mut self.engine);
        let tab = shown_tab(snap.parts(), win)?;
        let past = self.past_text(tab);
        let view = if self.past.shows_in(tab.0) {
            // the text under it is not on the screen: no command changes it
            past?
        } else {
            let text = self.view_of_tab(tab).or_else(|| self.piece_view(tab));
            text.or(past)?
        };
        Some((tab, view))
    }

    /// What the status bar says of the file of tab TAB; nothing for a tab with no view. Its language ends in [`NO_COLOUR`]
    /// when the colours of the file stopped.
    pub(crate) fn file_status(&mut self, tab: TabId) -> FileStatus {
        let Some(view) = self.view_of_tab(tab) else {
            return FileStatus::default();
        };
        let docs = self.docs.documents();
        let (line, col) = docs.view_cursor(view).unwrap_or((0, 0));
        let (cursors, outside) = cursor_words(docs.count_cursors(view));
        let Some(doc) = self.doc_of_tab(tab) else {
            return FileStatus::default();
        };
        let languages = self.languages().clone();
        let stopped = self.docs.documents().colour_stopped(doc);
        if let Some(why) = &stopped {
            // one notice for each file: the dedup tag holds it to one
            self.notices.post(Notice {
                source: "view".into(),
                level: Level::Info,
                title: "This file has no colour".to_owned(),
                text: why.to_string(),
                key: Some(DedupTag(format!("no-colour:{doc:?}"))),
                ..Notice::default()
            });
        }
        self.docs
            .documents()
            .text_doc(doc, |d| FileStatus {
                cursors,
                outside,
                cursor: format!("Ln {}, Col {}", line + 1, col + 1),
                // what Tab puts in: a text with no indent gets the editor's own, and one that takes no edit has none
                indent: match (mynd::indent_of(d.buffer()), d.state()) {
                    (None, skjal::DocState::ReadOnly { .. }) => String::new(),
                    _ => match mynd::tab_unit(d).0 {
                        mynd::Indent::Tabs => "Tabs".to_owned(),
                        mynd::Indent::Spaces(n) => format!("Spaces {n}"),
                    },
                },
                // the bytes of a file that is not UTF-8 have a coding that the editor does not know
                encoding: match d.state() {
                    skjal::DocState::ReadOnly {
                        why: skjal::ReadOnlyWhy::NotText,
                    } => String::new(),
                    _ => "UTF-8".to_owned(),
                },
                eol: eol_of(d.buffer()).to_owned(),
                language: match stopped {
                    Some(_) => format!("{}{NO_COLOUR}", language_name(&languages, &d.language.0)),
                    None => language_name(&languages, &d.language.0).to_owned(),
                },
            })
            .unwrap_or_default()
    }

    /// Run the view command ID with ARGS in window OS.
    pub(crate) fn view_command(
        &mut self,
        os: u64,
        id: &str,
        args: &Value,
    ) -> villa::Result<Changed> {
        let none = || villa::Error::invalid("No file is open.");
        let (tab, view) = self.shown_view(os).ok_or_else(none)?;
        let docs = self.docs.documents();
        let by = match id {
            "view.scroll-up" => Some(ScrollBy::Lines(-1)),
            "view.scroll-down" => Some(ScrollBy::Lines(1)),
            "view.page-up" => Some(ScrollBy::Pages(-1)),
            "view.page-down" => Some(ScrollBy::Pages(1)),
            "view.top" => Some(ScrollBy::Top),
            "view.bottom" => Some(ScrollBy::Bottom),
            _ => None,
        };
        if let Some(by) = by {
            docs.scroll_view(view, by);
        } else if id == "view.goto-line" {
            let Some(line) = args["line"].as_u64().filter(|n| *n > 0) else {
                // with no number it asks for one: quick open with `:` typed
                self.palette_open(os, Mode::Files);
                self.palette_set_field(os, ":");
                self.quick_sync();
                return Ok(self.all_dirty());
            };
            let line = usize::try_from(line - 1).unwrap_or(usize::MAX);
            docs.goto_line(&mut self.engine, view, line, 0);
        } else if id == "view.recenter" {
            docs.recenter(view);
        } else if id == "view.toggle-wrap" {
            docs.toggle_wrap(view);
        } else if id == "view.colours-again" {
            self.colours_again();
        } else if id == "view.keep" {
            self.intent(os, |d, _| d.pin(tab, Origin::User).map(|_| ()))
                .map_err(|r| villa::Error::refused(r.to_string()))?;
        } else {
            return Err(villa::Error::unavailable("The editor cannot do this yet."));
        }
        self.sync_chrome();
        Ok(self.all_dirty())
    }

    /// What an edit of view VIEW says when its text takes none: that the file is read only, and why, once for each tab;
    /// none when it takes one.
    pub(crate) fn refuse_edit(&mut self, view: Obj<ViewModel>) -> Option<Changed> {
        let why = self.docs.docs().editable(view).err()?;
        // the text of a piece in the Clipboard, or an older text in the History: nobody takes it for a file
        if self.is_piece(view) {
            return Some(Changed::Nothing);
        }
        let tab = self.tab_of_view(view);
        let title = match tab.and_then(|t| self.guide_of_tab(t)) {
            Some(_) => "This page is read only",
            None => "This file is read only",
        };
        let tab = tab.map_or(0, |t| t.0);
        self.notices.post(Notice {
            source: "view".into(),
            level: Level::Info,
            title: title.to_owned(),
            text: why.to_string(),
            key: Some(DedupTag(format!("read-only:{tab}"))),
            ..Notice::default()
        });
        Some(self.all_dirty())
    }
}

bod::command! {
    id: "view.scroll-up",
    title: "Scroll up a line",
    doc: "Scroll the file that shows up by one line. The cursor stays.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| Ok(json!({ "view": "scroll-up" })),
}

bod::command! {
    id: "view.scroll-down",
    title: "Scroll down a line",
    doc: "Scroll the file that shows down by one line. The cursor stays.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| Ok(json!({ "view": "scroll-down" })),
}

bod::command! {
    id: "view.page-up",
    title: "Scroll up a page",
    doc: "Scroll the file that shows up by one view of lines, less one line.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| Ok(json!({ "view": "page-up" })),
}

bod::command! {
    id: "view.page-down",
    title: "Scroll down a page",
    doc: "Scroll the file that shows down by one view of lines, less one line.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| Ok(json!({ "view": "page-down" })),
}

bod::command! {
    id: "view.top",
    title: "Go to the start of the file",
    doc: "Show the first lines of the file.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| Ok(json!({ "view": "top" })),
}

bod::command! {
    id: "view.bottom",
    title: "Go to the end of the file",
    doc: "Show the last lines of the file.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| Ok(json!({ "view": "bottom" })),
}

bod::command! {
    id: "view.goto-line",
    title: "Go to a line",
    doc: "Put the cursor at the start of line LINE (the first is 1) and show it; past the end it is the last line. With no LINE it asks for one: quick open with `:` typed.",
    args: bod::ArgSpec {
        args: vec![bod::Arg {
            name: "line".into(),
            kind: bod::ArgKind::Number,
            required: false,
            doc: "The line's number.".into(),
        }],
    },
    exposure: bod::Exposure::Palette,
    group: bod::Group::at(bod::Menu::Go, 1, 2).short("Go to line\u{2026}"),
    handler: |_cx, _args| Ok(json!({ "view": "goto-line" })),
}

bod::command! {
    id: "view.toggle-wrap",
    title: "Wrap long lines",
    doc: "Wrap the long lines of the open file, or stop: a wrapped line goes on in the next row. The other files keep what the settings say.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    group: bod::Group::at(bod::Menu::View, 3, 4),
    handler: |_cx, _args| Ok(json!({ "view": "toggle-wrap" })),
}

bod::command! {
    id: "view.colours-again",
    title: "Try colours again",
    doc: "Ask once more for the colours of a file whose closed process gave none.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| Ok(json!({ "view": "colours-again" })),
}

bod::command! {
    id: "view.keep",
    title: "Keep the tab",
    doc: "Make the preview tab a tab of its own, which the next preview does not replace.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| Ok(json!({ "view": "keep" })),
}
