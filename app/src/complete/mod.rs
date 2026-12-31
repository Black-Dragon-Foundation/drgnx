//! The list of completions (docs/guide/completion.md): words of the open texts of the project, under the word that is
//! typed. It takes only the keys that move in it and take from it; every other key does what it does without it.
//!
//! [`Completion`] holds the one list, and only this module writes it. The words are looked for once, when it opens, and
//! the language server of the file is asked (`server`); each letter then filters both in the frame of its key.

mod offer;
mod server;
mod signature;
mod snippet;
mod words;

use std::collections::{HashMap, HashSet};
use std::sync::mpsc;

use kvardi::WindowPos;
use lykill::{KeyCode, KeyEvent, Named};
use mynd::kit::MenuRow;
use mynd::view::{Before, Besides, ViewModel};
use mynd::{LpRect, Obj};
use runstav::methods::lsp::SnippetPlace;
use serde_json::json;

use crate::frame::{App, Changed};
use crate::link::Msg;
use crate::menus::At;
use words::Source;

/// The rows that show at once.
const SHOWN: usize = 10;
/// The lines around the cursor that give words, and the most bytes of them, of each text.
const LINES: usize = 2000;
const TEXT_MOST: usize = 256 << 10;
/// Up to this much text the words are looked for in the frame of the key; more goes to a thread.
const AT_ONCE: usize = 256 << 10;
/// The most text of all files together.
const ALL_MOST: usize = 4 << 20;

bod::command! {
    id: "completion.open",
    title: "Complete the word",
    doc: "Show words of the open files that go with the word before the cursor. Up and Down to choose, Tab to take, Esc to close.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| Ok(json!({ "completion": "open" })),
}

bod::command! {
    id: "completion.take",
    title: "Take the marked word",
    doc: "Put the marked word of the list of completions into the text.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| Ok(json!({ "completion": "take" })),
}

bod::command! {
    id: "completion.next",
    title: "Next word of the list",
    doc: "Move the mark of the list of completions down.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| Ok(json!({ "completion": "next" })),
}

bod::command! {
    id: "completion.previous",
    title: "Previous word of the list",
    doc: "Move the mark of the list of completions up.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| Ok(json!({ "completion": "previous" })),
}

bod::command! {
    id: "completion.close",
    title: "Close the list of words",
    doc: "Close the list of completions; the text stays.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| Ok(json!({ "completion": "close" })),
}

bod::command! {
    id: "completion.signature",
    title: "Show the signature of the call",
    doc: "Show the parameters of the call that the cursor is in, over the line, as the language server says them.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| Ok(json!({ "completion": "signature" })),
}

/// A row of the list: a word of the open texts, or what the server says.
#[derive(Clone, Debug, Default)]
struct Row {
    label: String,
    /// What the typed part is compared with.
    filter: String,
    insert: String,
    /// What kind of thing it is, shown at the right.
    detail: String,
    /// The byte of the line that the text goes in from; none: the start of the word.
    from: Option<usize>,
    /// What it changes besides, an import.
    besides: Vec<Besides>,
    /// The places of a snippet in `insert`.
    places: Vec<SnippetPlace>,
}

/// The rows of SERVER that go with TYPED, as the server ordered them, then the words that none of them says.
fn rows_of(server: &[Row], all: &HashMap<String, usize>, typed: &str) -> Vec<Row> {
    let goes = |r: &&Row| words::goes(&r.filter, typed);
    let mut rows: Vec<Row> = server.iter().filter(goes).cloned().collect();
    let said: HashSet<&str> = server.iter().map(|r| r.filter.as_str()).collect();
    let more = words::rank(all, typed).into_iter();
    rows.extend(more.filter(|w| !said.contains(w.as_str())).map(|w| Row {
        label: w.clone(),
        filter: w.clone(),
        insert: w,
        ..Row::default()
    }));
    rows.truncate(words::ROWS_MOST);
    rows
}

/// Whether a list of ROWS has nothing that is not in the text already.
fn offers_nothing(rows: &[Row], typed: &str) -> bool {
    match rows {
        [] => true,
        [only] => only.insert == typed && only.besides.is_empty(),
        _ => false,
    }
}

/// The open list.
struct Session {
    os: u64,
    view: Obj<ViewModel>,
    /// Which list it is: a key takes only from the one that was there when it was pressed.
    serial: u64,
    /// The lines of the text when it opened.
    lines: usize,
    /// The word before the cursor, its line and the column that it starts at.
    typed: String,
    line: usize,
    column: usize,
    words: HashMap<String, usize>,
    /// The rows of the server, and whether it has more for a longer word.
    server: Vec<Row>,
    incomplete: bool,
    /// Why the server has no rows, while it starts.
    why: Option<String>,
    rows: Vec<Row>,
    /// The row that Tab takes; none while the list only offers.
    mark: Option<usize>,
    /// The user moved the mark.
    chosen: bool,
    /// The first row that shows.
    top: usize,
    /// Where it was opened.
    at: LpRect,
}

/// A look for words that runs on a thread.
struct Looking {
    number: u64,
    os: u64,
    view: Obj<ViewModel>,
    /// The user asked for the list.
    asked: bool,
    got: mpsc::Receiver<HashMap<String, usize>>,
}

/// The list, and the look that it waits for.
#[derive(Default)]
pub(crate) struct Completion {
    open: Option<Session>,
    looking: Option<Looking>,
    /// The question that the server has not answered.
    asking: Option<server::Question>,
    last: u64,
    /// The serial of the last list.
    lists: u64,
    /// The signature over the line (`signature`), and the places of the last snippet (`snippet`).
    signature: Option<signature::Signature>,
    snippet: Option<snippet::Snippet>,
    /// The AI text (`offer`), and why the hub last gave none.
    offer: Option<offer::Offer>,
    off: Option<String>,
}

/// The column that the word of BEFORE starts at.
fn start_of(before: &Before) -> usize {
    before.column - before.word.chars().count()
}

/// Whether SIGN asks for the members of what stands before it.
fn asks(sign: &str) -> bool {
    sign.ends_with('.') && !sign.ends_with("..") || sign == "::" || sign == "->"
}

impl App {
    fn completion_setting(&self, key: &str) -> String {
        let got = self.settings.skipan().get::<String>(key);
        got.unwrap_or_default()
    }

    /// Whether the text of VIEW is prose, where the list opens only when it is asked for.
    fn is_prose(&self, view: Obj<ViewModel>) -> bool {
        let Some(path) = self.file_of_view(view) else {
            return true;
        };
        let language = self.languages().language_of(&path);
        let prose = ["markdown", "text", "rst", "asciidoc", "org", "gitcommit"];
        language.is_none_or(|l| prose.contains(&l))
    }

    /// `completion.open` in window OS.
    pub(crate) fn completion_command(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        id: &str,
    ) -> villa::Result<Changed> {
        let view = self.edited_view(os)?;
        if self.file_of_view(view).is_none() {
            return Err(villa::Error::invalid("No file is open."));
        }
        match id {
            ai if ai.starts_with("completion.ai.") => self.offer_command(b, os, ai),
            "completion.signature" => {
                self.signature_ask(os, view);
                Ok(self.all_dirty())
            }
            "completion.open" => {
                let before = self.docs.docs().before_cursor(view);
                let before = before.ok_or_else(|| villa::Error::invalid("A text is selected."))?;
                self.complete_close(os);
                if !self.docs.docs().previews(view) {
                    self.complete_look(b, os, view, before, true);
                }
                Ok(self.all_dirty())
            }
            _ if !self.completing(os) => Err(villa::Error::invalid("No list of words is open.")),
            "completion.take" => Ok(self.complete_take(b, os, None)),
            "completion.close" => Ok(self.complete_close(os)),
            "completion.next" => Ok(self.complete_move(b, false)),
            _ => Ok(self.complete_move(b, true)),
        }
    }

    /// The mark of the open list moves down, or up.
    fn complete_move(&mut self, b: &saman::Blocking, up: bool) -> Changed {
        let Some(s) = self.completion.open.as_mut() else {
            return Changed::Nothing;
        };
        let n = s.rows.len();
        let to = match (s.mark, up) {
            (None, false) => 0,
            (None, true) => n - 1,
            (Some(i), false) => (i + 1) % n,
            (Some(i), true) => (i + n - 1) % n,
        };
        (s.mark, s.chosen) = (Some(to), true);
        s.top = s.top.min(to).max((to + 1).saturating_sub(SHOWN));
        self.complete_show(b);
        self.all_dirty()
    }

    /// The serial of the list that window OS shows now; 0 for none.
    pub(crate) fn completion_seen(&self, os: u64) -> u64 {
        let open = self.completion.open.as_ref().filter(|s| s.os == os);
        open.map_or(0, |s| s.serial)
    }

    /// The user typed TEXT in VIEW of window OS: the list filters, opens or ends.
    pub(crate) fn complete_typed(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        view: Obj<ViewModel>,
        text: &str,
    ) {
        self.pick_close(os);
        self.signature_typed(os, view, text);
        self.offer_typed(os, view, text);
        let before = self.docs.docs().before_cursor(view);
        let Some(before) = before.filter(|_| text.chars().count() == 1) else {
            self.complete_close(os);
            return;
        };
        if !before.word.is_empty() && self.complete_refilter(b, os, view, &before) {
            let more = self.completion.open.as_ref().is_some_and(|s| s.incomplete);
            if more {
                self.completion.asking = self.complete_ask(os, view, &before, false);
            }
            return;
        }
        self.complete_close(os);
        let letters = before.word.chars().count();
        let digit = before.word.starts_with(|c: char| c.is_ascii_digit());
        let wanted = (letters >= 2 && !digit) || (letters == 0 && asks(&before.sign));
        let off = self.completion_setting("completion.list") == "key";
        let prose = self.settings.skipan().get::<bool>("completion.prose");
        let docs = self.docs.docs();
        let here = !docs.previews(view) && !docs.in_comment(view);
        if wanted && here && !off && (prose.unwrap_or_default() || !self.is_prose(view)) {
            self.complete_look(b, os, view, before, false);
        }
    }

    /// A letter was erased in VIEW of window OS: the list follows it, or ends.
    pub(crate) fn complete_erased(&mut self, b: &saman::Blocking, os: u64, view: Obj<ViewModel>) {
        self.signature_typed(os, view, "");
        self.offer_typed(os, view, "");
        let before = self.docs.docs().before_cursor(view);
        let kept = before.is_some_and(|before| {
            !before.word.is_empty() && self.complete_refilter(b, os, view, &before)
        });
        if !kept {
            self.complete_close(os);
        }
    }

    /// The list of VIEW, when it is about the word of BEFORE, filtered by it; false when there is none.
    fn complete_refilter(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        view: Obj<ViewModel>,
        before: &Before,
    ) -> bool {
        // an edit above the word moves its line and the count of the lines alike
        let same = |s: &mut Session| {
            let line = before.line + s.lines == s.line + before.lines;
            s.os == os && s.view == view && line && s.column == start_of(before)
        };
        let Some(mut s) = self.completion.open.take_if(same) else {
            return false;
        };
        if s.line != before.line {
            (s.line, s.lines) = (before.line, before.lines);
            s.at = self.docs.docs().drawn_caret(view).unwrap_or(s.at);
        }
        let marked = s.mark.and_then(|i| s.rows.get(i).map(|r| r.label.clone()));
        s.typed.clone_from(&before.word);
        s.rows = rows_of(&s.server, &s.words, &s.typed);
        // a list with only what is there already offers nothing
        if offers_nothing(&s.rows, &s.typed) {
            self.hide_list(os);
            return true;
        }
        let kept = marked.and_then(|w| s.rows.iter().position(|r| r.label == w));
        match kept.filter(|_| s.chosen) {
            Some(i) => s.mark = Some(i),
            None => {
                // a list that offered nothing to Tab goes on so, and so does one whose word is complete now
                let complete = s.words.contains_key(&s.typed);
                s.mark = s.mark.filter(|_| !complete).map(|_| 0);
                s.chosen = false;
            }
        }
        s.top = s.mark.map_or(0, |m| (m + 1).saturating_sub(SHOWN));
        self.completion.open = Some(s);
        self.complete_show(b);
        true
    }

    /// The words for VIEW of window OS are looked for: at once when the texts are small.
    fn complete_look(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        view: Obj<ViewModel>,
        before: Before,
        asked: bool,
    ) {
        self.completion.looking = None;
        self.completion.asking = self.complete_ask(os, view, &before, asked);
        let sources = self.complete_sources(view, &before);
        let size: usize = sources.iter().map(|s| s.text.len()).sum();
        if size <= AT_ONCE {
            self.complete_opens(b, os, view, words::gather(&sources), true, asked);
            return;
        }
        self.completion.last += 1;
        let number = self.completion.last;
        let (tx, got) = mpsc::channel();
        let post = self.post.clone();
        let started = saman::spawn_thread("app:words", move |_| {
            // nobody takes it when another look came in its place
            if tx.send(words::gather(&sources)).is_ok() {
                post.send(Msg::Words(number));
            }
        });
        match started {
            Ok(thread) => {
                drop(thread);
                self.completion.looking = Some(Looking {
                    number,
                    os,
                    view,
                    asked,
                    got,
                });
            }
            Err(e) => tracing::warn!("the words were not looked for: {e}"),
        }
    }

    /// The texts that give words to the list of VIEW: its own near the cursor, then the other open ones of the same
    /// project. A file that may be private gives its words to itself only.
    fn complete_sources(&mut self, view: Obj<ViewModel>, before: &Before) -> Vec<Source> {
        let docs = self.docs.docs();
        let Ok(own) = docs.view_doc(view).map(Some) else {
            return Vec::new();
        };
        let Some(own) = own else {
            return Vec::new();
        };
        let mut sources = Vec::new();
        if let Some((first, text)) = docs.text_near(own, before.line, LINES, TEXT_MOST) {
            sources.push(Source {
                text,
                first,
                near: Some(before.line),
                typing: Some((before.line, before.column)),
            });
        }
        let Some(path) = self.file_of_view(view) else {
            return sources;
        };
        let root = self.project_of(&path);
        let mut all = sources.first().map_or(0, |s| s.text.len());
        for (other, id) in self.open_texts() {
            if id == own
                || all >= ALL_MOST
                || !self.may_show_words(&other)
                || self.project_of(&other) != root
            {
                continue;
            }
            if let Some((first, text)) = self.docs.docs().text_near(id, 0, LINES, TEXT_MOST) {
                all += text.len();
                sources.push(Source {
                    text,
                    first,
                    near: None,
                    typing: None,
                });
            }
        }
        sources
    }

    /// The look NUMBER ended.
    pub(crate) fn words_came(&mut self, b: &saman::Blocking, number: u64) -> Changed {
        let Some(look) = self.completion.looking.take_if(|l| l.number == number) else {
            return Changed::Nothing;
        };
        let Ok(words) = look.got.try_recv() else {
            return Changed::Nothing;
        };
        self.complete_opens(b, look.os, look.view, words, false, look.asked);
        self.all_dirty()
    }

    /// The list of VIEW with WORDS, for the word that is before its cursor now. QUIET: it comes in the frame of the key,
    /// so Tab may take its first row, also of a word that is complete when the user ASKED for the list.
    fn complete_opens(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        view: Obj<ViewModel>,
        words: HashMap<String, usize>,
        quiet: bool,
        asked: bool,
    ) {
        if self.menu_over(os) || self.docs.docs().keys_view(os) != Some(view) {
            return;
        }
        let docs = self.docs.documents();
        let Some(before) = docs.before_cursor(view) else {
            return;
        };
        let caret = docs.drawn_caret(view);
        let line = docs.cursor_row(view);
        let Some(at) = caret.or_else(|| line.and_then(|(_, row)| row)) else {
            return;
        };
        let rows = rows_of(&[], &words, &before.word);
        // a list that was asked for also shows the one word that is complete
        if rows.is_empty() || (!asked && offers_nothing(&rows, &before.word)) {
            return;
        }
        let complete = words.contains_key(&before.word) && !asked;
        self.completion.lists += 1;
        self.completion.open = Some(Session {
            os,
            view,
            serial: self.completion.lists,
            lines: before.lines,
            line: before.line,
            column: start_of(&before),
            typed: before.word,
            words,
            server: Vec::new(),
            incomplete: false,
            why: None,
            rows,
            mark: (quiet && !complete).then_some(0),
            chosen: false,
            top: 0,
            at,
        });
        self.complete_show(b);
    }

    /// The server answered the question NUMBER. The marked row stays where it is until the next key.
    pub(crate) fn server_rows_came(&mut self, b: &saman::Blocking, number: u64) -> Changed {
        let Some(q) = self.completion.asking.take_if(|q| q.got.number == number) else {
            return Changed::Nothing;
        };
        let (server, incomplete, why) = match q.got.take() {
            Some(Ok((rows, incomplete))) => (rows, incomplete, None),
            // the words stand alone, and the list says why when the server is on its way
            Some(Err(e)) => (Vec::new(), false, crate::lsp::state_of(&e)),
            None => return Changed::Nothing,
        };
        if self.menu_over(q.os) || self.docs.docs().keys_view(q.os) != Some(q.view) {
            return Changed::Nothing;
        }
        let docs = self.docs.documents();
        let before = docs.before_cursor(q.view);
        let at_the_word = |s: &Before| s.line == q.line && start_of(s) == q.column;
        let Some(before) = before.filter(at_the_word) else {
            return Changed::Nothing;
        };
        let caret = docs.drawn_caret(q.view);
        let line = docs.cursor_row(q.view);
        let same = |s: &mut Session| s.view == q.view && s.line == q.line && s.column == q.column;
        let open = self.completion.open.take_if(same);
        let new = open.is_none();
        let mut s = match open {
            Some(s) => s,
            None => {
                let Some(at) = caret.or_else(|| line.and_then(|(_, row)| row)) else {
                    return Changed::Nothing;
                };
                self.completion.lists += 1;
                Session {
                    os: q.os,
                    view: q.view,
                    serial: self.completion.lists,
                    lines: before.lines,
                    line: before.line,
                    column: start_of(&before),
                    typed: before.word.clone(),
                    words: HashMap::new(),
                    server: Vec::new(),
                    incomplete: false,
                    why: None,
                    rows: Vec::new(),
                    mark: None,
                    chosen: false,
                    top: 0,
                    at,
                }
            }
        };
        let marked = s.mark.and_then(|i| Some((i, s.rows.get(i)?.clone())));
        (s.server, s.incomplete, s.why) = (server, incomplete, why);
        s.typed.clone_from(&before.word);
        s.rows = rows_of(&s.server, &s.words, &s.typed);
        if let Some((at, row)) = marked {
            let same = s.rows.iter().position(|r| r.label == row.label);
            let row = same.map_or(row, |i| s.rows.remove(i));
            s.rows.insert(at.min(s.rows.len()), row);
        }
        if offers_nothing(&s.rows, &s.typed) {
            return self.hide_list(q.os);
        }
        if new && (q.asked || asks(&before.sign) && before.word.is_empty()) {
            s.mark = Some(0);
        }
        self.completion.open = Some(s);
        self.complete_show(b);
        self.all_dirty()
    }

    /// The list is drawn as it is now.
    fn complete_show(&mut self, b: &saman::Blocking) {
        let always = self.completion_setting("completion.enter") == "always";
        let Some(s) = &self.completion.open else {
            return;
        };
        let (os, at, chosen) = (s.os, s.at, s.chosen);
        let row = |words: &str| MenuRow {
            words: words.to_owned(),
            ..MenuRow::default()
        };
        let shown = s.rows.iter().skip(s.top).take(SHOWN);
        let mut rows: Vec<MenuRow> = shown
            .map(|r| MenuRow {
                key: r.detail.clone(),
                ..row(&r.label)
            })
            .collect();
        let foot = match s.mark {
            None => "Tab indents",
            Some(_) if s.chosen || always => "Tab or Enter takes",
            Some(_) => "Tab takes, Enter: new line",
        };
        if let Some(why) = &s.why {
            rows.push(MenuRow {
                off: true,
                part: true,
                ..row(why)
            });
        }
        rows.extend(self.signature_row(os));
        rows.push(MenuRow {
            off: true,
            part: true,
            ..row(foot)
        });
        let mark = s.mark.and_then(|m| m.checked_sub(s.top));
        if !self.show_list(b, os, &rows, At::Thing(at), mark, chosen) {
            self.completion.open = None;
        }
        self.offer_show();
    }

    /// The list of window OS ends, and a look for one.
    pub(crate) fn complete_close(&mut self, os: u64) -> Changed {
        self.completion.looking.take_if(|l| l.os == os);
        self.completion.asking.take_if(|q| q.os == os);
        if self.completion.open.take_if(|s| s.os == os).is_none() {
            return Changed::Nothing;
        }
        self.offer_show();
        self.hide_list(os)
    }

    /// Whether the list is open in window OS.
    pub(crate) fn completing(&self, os: u64) -> bool {
        self.completion.open.as_ref().is_some_and(|s| s.os == os)
    }

    /// The row I of the shown ones of window OS is taken; none: the marked one.
    pub(crate) fn complete_take(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        i: Option<usize>,
    ) -> Changed {
        let Some(s) = self.completion.open.as_ref().filter(|s| s.os == os) else {
            return Changed::Nothing;
        };
        let at = i.map(|i| s.top + i).or(s.mark);
        let Some(row) = at.and_then(|at| s.rows.get(at)).cloned() else {
            return Changed::Nothing;
        };
        let (view, mut typed) = (s.view, s.typed.clone());
        self.complete_close(os);
        // a server can name more than the word: from its byte of the line up to the cursor
        let before = self.docs.docs().before_cursor(view);
        if let (Some(from), Some(before)) = (row.from, before) {
            let back = before.bytes.checked_sub(from);
            let start = back.and_then(|back| before.head.len().checked_sub(back));
            if let Some(said) = start.and_then(|start| before.head.get(start..)) {
                said.clone_into(&mut typed);
            }
        }
        let (docs, e) = (self.docs.documents(), &mut self.engine);
        docs.end_step(view);
        let by = docs.user_writer();
        let one = docs.cursors_of(view, by).is_ok_and(|c| c.len() == 1);
        match docs.accept_word(b, e, view, &typed, &row.insert, &row.besides) {
            // with several cursors a snippet is its plain text
            Ok(()) if one && !row.places.is_empty() => {
                self.snippet_starts(os, view, &row.insert, &row.places);
            }
            Ok(()) => {}
            Err(e) => {
                let path = self.file_of_view(view).unwrap_or_default();
                self.say_not_typed(&path, &e);
            }
        }
        self.edited(os, view)
    }

    /// The key EV in window OS, when the list takes it.
    pub(crate) fn complete_key(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        ev: KeyEvent,
    ) -> Option<Changed> {
        if ev.ctrl || ev.alt || ev.sup {
            return None;
        }
        if !self.completing(os) {
            let tab = ev.key == KeyCode::Named(Named::Tab) && !ev.shift;
            return tab.then(|| self.offer_tab(b, os)).flatten();
        }
        // the keys went elsewhere since it opened
        let view = self.completion.open.as_ref().map(|s| s.view);
        if self.docs.docs().keys_view(os) != view {
            self.complete_close(os);
            return None;
        }
        let always = self.completion_setting("completion.enter") == "always";
        let pressed = self.pressed_list();
        let s = self.completion.open.as_ref()?;
        // a list that came after the press takes nothing from it
        let seen = pressed.is_none_or(|n| n == s.serial);
        match ev.key {
            KeyCode::Named(Named::Escape) => {
                let closed = self.complete_close(os);
                self.signature_show(b, os);
                Some(closed)
            }
            KeyCode::Named(k @ (Named::Up | Named::Down)) => {
                Some(self.complete_move(b, k == Named::Up))
            }
            KeyCode::Named(Named::Tab) if seen && !ev.shift && s.mark.is_some() => {
                Some(self.complete_take(b, os, None))
            }
            KeyCode::Named(Named::Enter)
                if seen && !ev.shift && s.mark.is_some() && (s.chosen || always) =>
            {
                Some(self.complete_take(b, os, None))
            }
            KeyCode::Named(Named::Tab | Named::Enter) => {
                self.complete_close(os);
                None
            }
            _ => None,
        }
    }

    /// A press at AT in window OS: beside the list it ends it, and does there what it always does.
    pub(crate) fn complete_pressed(&mut self, os: u64, at: WindowPos) {
        if !self.completing(os) && !self.signing(os) {
            return;
        }
        let at = self.lp_at(os, at);
        if self.docs.docs().hit(os, at).is_none() {
            self.signature_close(os);
            self.complete_close(os);
        }
    }

    /// The words of the shown rows of window OS, and which is marked: for a test.
    #[doc(hidden)]
    pub fn completion_rows(&self, os: u64) -> Vec<(String, bool)> {
        let Some(s) = self.completion.open.as_ref().filter(|s| s.os == os) else {
            return Vec::new();
        };
        let rows = s.rows.iter().enumerate().skip(s.top).take(SHOWN);
        rows.map(|(i, r)| (r.label.clone(), s.mark == Some(i)))
            .collect()
    }
}
