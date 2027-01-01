//! Questions about the code under the cursor (docs/guide/code.md): definition, references, hover, format, quick fixes
//! and the problems of the open files, asked of the hub's language servers. Without a server, definition and references
//! come from the index and say so.
//!
//! [`Code`] holds what is asked, the open list and the problems, and only this module writes it.

mod on_save;
mod rename;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use kvardi::WindowPos;
use lykill::{KeyCode, KeyEvent, Named};
use mynd::LpRect;
use mynd::Obj;
use mynd::kit::MenuRow;
use mynd::view::{Mark, ViewModel};
use runstav::methods::lsp::{Action, FileVersion, LspAnswer, Problem, Span, TextEdit};
use runstav::methods::search::{SymbolsAnswer, UsagesAnswer};
use serde_json::json;
use smidja::{How, TabId};

use crate::frame::{App, Changed};
use crate::link::Msg;
use crate::lsp::{Asked, lsp_answer, unread};
use crate::menus::At;

/// The rows of a list that show at once, the lines of a hover, and the letters of one of them.
const SHOWN: usize = 12;
const HOVER_LINES: usize = 16;
const WIDE: usize = 100;
/// The most places and problems of one list.
const ROWS_MOST: usize = 256;

bod::command! {
    id: "code.definition",
    title: "Go to the definition",
    doc: "Go to where the thing under the cursor is defined, as the language server says it, or else the index.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    group: bod::Group::at(bod::Menu::Go, 1, 3),
    handler: |_cx, _args| Ok(json!({ "code": "definition" })),
}

bod::command! {
    id: "code.references",
    title: "Show the uses",
    doc: "List the places that use the thing under the cursor, as the language server says them, or else the index.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    group: bod::Group::at(bod::Menu::Go, 1, 4),
    handler: |_cx, _args| Ok(json!({ "code": "references" })),
}

bod::command! {
    id: "code.hover",
    title: "Show the type and the documentation",
    doc: "Show what the language server says about the thing under the cursor.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| Ok(json!({ "code": "hover" })),
}

bod::command! {
    id: "code.format",
    title: "Format the file",
    doc: "Format the saved file with its language server, as one undo step.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    group: bod::Group::at(bod::Menu::Edit, 3, 10),
    handler: |_cx, _args| Ok(json!({ "code": "format" })),
}

bod::command! {
    id: "code.fix",
    title: "Quick fix",
    doc: "List what the language server can change at the cursor of the saved file; one of them is one undo step.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| Ok(json!({ "code": "fix" })),
}

bod::command! {
    id: "code.problems",
    title: "Show the problems",
    doc: "List the errors and warnings that the language servers report for the files that were open.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    group: bod::Group::at(bod::Menu::Go, 1, 5),
    handler: |_cx, _args| Ok(json!({ "code": "problems" })),
}

bod::command! {
    id: "code.rename",
    title: "Rename",
    doc: "Give the thing under the cursor a new name in every file; the places are counted before anything changes.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| Ok(json!({ "code": "rename" })),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Want {
    /// Whether the thing can be renamed, and its name.
    Prepare,
    Rename,
    Definition,
    References,
    Hover,
    Format,
    Fix,
}

impl Want {
    fn method(self) -> &'static str {
        match self {
            Want::Prepare | Want::Rename => "lsp/rename",
            Want::Definition => "lsp/definition",
            Want::References => "lsp/references",
            Want::Hover => "lsp/hover",
            Want::Format => "lsp/format",
            Want::Fix => "lsp/actions",
        }
    }
}

/// A place of a file; the column is bytes of its line.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Place {
    path: PathBuf,
    line: usize,
    column: usize,
    /// The words of its row.
    words: String,
}

#[derive(Clone, Debug)]
enum Act {
    Go(Place),
    Apply(Vec<TextEdit>),
    Rename(Vec<TextEdit>, Vec<FileVersion>),
    /// A fix that is not to be applied, and why.
    Refused(String),
    None,
}

struct Line {
    words: String,
    key: String,
    act: Act,
}

/// The open list.
struct Pick {
    os: u64,
    view: Obj<ViewModel>,
    /// The version of the text that its edits are for.
    version: u64,
    lines: Vec<Line>,
    mark: Option<usize>,
    top: usize,
    /// The list is the box of a new name.
    naming: Option<rename::Naming>,
    /// The card of a resting pointer stands under this row, not at the cursor.
    at: Option<LpRect>,
}

enum Got {
    Server(Asked<villa::Result<LspAnswer>>),
    Index(Asked<Vec<Place>>),
}

struct Question {
    os: u64,
    view: Obj<ViewModel>,
    path: PathBuf,
    version: u64,
    /// The line and the column of the question.
    at: (usize, usize),
    word: Option<String>,
    want: Want,
    got: Got,
}

#[derive(Default)]
pub(crate) struct Code {
    asking: Option<Question>,
    pick: Option<Pick>,
    /// The problems of each file that was asked about.
    problems: BTreeMap<PathBuf, Vec<Problem>>,
    /// The questions for problems that have no answer yet.
    looking: Vec<(PathBuf, Asked<Option<Vec<Problem>>>)>,
    /// The file that each window showed when its problems were last asked for.
    seen: BTreeMap<u64, PathBuf>,
    /// The problems changed: the files that no window shows are asked about again.
    recheck: bool,
    /// The place to go to once its file is read.
    goto: Option<(TabId, usize, usize)>,
    follow: Option<saman::Task<()>>,
    applying: Option<rename::Applying>,
    formatting: Vec<on_save::Formatting>,
}

/// TEXT cut to the letters that one row holds.
fn short(text: &str) -> String {
    match text.char_indices().nth(WIDE) {
        Some((at, _)) => format!("{}\u{2026}", &text[..at]),
        None => text.to_owned(),
    }
}

/// The lines of a hover's markdown that show: no fences, no blank lines at the ends.
fn hover_lines(text: &str) -> Vec<String> {
    let lines = text.lines().filter(|l| !l.trim_start().starts_with("```"));
    let mut out: Vec<String> = lines
        .skip_while(|l| l.trim().is_empty())
        .take(HOVER_LINES)
        .map(short)
        .collect();
    while out.last().is_some_and(|l| l.trim().is_empty()) {
        out.pop();
    }
    out
}

fn index(n: u64) -> usize {
    usize::try_from(n).unwrap_or(usize::MAX)
}

/// PATH as it shows: under ROOT, or whole.
fn under(path: &Path, root: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .into_owned()
}

fn place_of(span: &Span, root: &Path) -> Place {
    let path = PathBuf::from(&span.path);
    Place {
        words: format!("{}:{}", under(&path, root), span.line + 1),
        line: index(span.line),
        column: index(span.column),
        path,
    }
}

fn mark_of(p: &Span) -> Mark {
    Mark {
        line: index(p.line),
        column: index(p.column),
        end_line: index(p.end_line),
        end_column: index(p.end_column),
        error: false,
    }
}

/// The errors and warnings among PROBLEMS.
fn counted<'a>(problems: impl Iterator<Item = &'a Problem>) -> (u64, u64) {
    problems.fold((0, 0), |(e, w), p| match p.severity.as_str() {
        "error" => (e + 1, w),
        "warning" => (e, w + 1),
        _ => (e, w),
    })
}

fn marks_of(problems: &[Problem]) -> Vec<Mark> {
    let one = |p: &Problem| Mark {
        error: p.severity == "error",
        ..mark_of(&p.place)
    };
    problems.iter().map(one).collect()
}

impl App {
    /// The words of the rows of the open list of window OS: for a test.
    #[doc(hidden)]
    pub fn code_rows(&self, os: u64) -> Vec<String> {
        let pick = self.code.pick.as_ref().filter(|p| p.os == os);
        pick.map(|p| p.lines.iter().map(|l| l.words.clone()).collect())
            .unwrap_or_default()
    }

    /// What the status bar of window OS says of the last command: for a test.
    #[doc(hidden)]
    pub fn said_words(&self, os: u64) -> String {
        self.said.get(&os).cloned().unwrap_or_default()
    }

    /// The command ID of `code.` in window OS.
    pub(crate) fn code_command(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        id: &str,
    ) -> villa::Result<Changed> {
        if id == "code.problems" {
            return Ok(self.code_problems(b, os));
        }
        let want = match id {
            "code.definition" => Want::Definition,
            "code.references" => Want::References,
            "code.hover" => Want::Hover,
            "code.format" => Want::Format,
            "code.fix" => Want::Fix,
            "code.rename" => Want::Prepare,
            _ => return Err(villa::Error::unavailable("The editor cannot do this yet.")),
        };
        let (tab, view) = self
            .shown_view(os)
            .ok_or_else(|| villa::Error::invalid("No file is open."))?;
        let path = self.file_of_view(view);
        let path = path.ok_or_else(|| villa::Error::invalid("No file is open."))?;
        let spot = self.docs.docs().spot(view);
        let spot = spot.ok_or_else(|| villa::Error::invalid("The text is not read yet."))?;
        // the server reads the saved file: its places do not fit a text with changes
        let writes = matches!(want, Want::Format | Want::Fix);
        let snap = self.workbench.snapshot(&mut self.engine);
        if writes && snap.parts().tabs.get(&tab).is_some_and(|t| t.dirty) {
            return Err(villa::Error::refused(
                "Save the file first: the language server reads the saved text.",
            ));
        }
        let at = json!({"line": spot.line, "column": spot.column});
        let more = match want {
            Want::Definition | Want::Hover | Want::Prepare | Want::Rename => at,
            Want::References => {
                json!({"line": spot.line, "column": spot.column, "declaration": true})
            }
            Want::Format => self.format_params(tab),
            Want::Fix => json!({
                "line": spot.line, "column": spot.column,
                "end_line": spot.line, "end_column": spot.column,
            }),
        };
        self.pick_close(os);
        self.complete_close(os);
        let got = self.ask_server(want, &path, more);
        let question = Question {
            os,
            view,
            path,
            version: spot.version,
            at: (spot.line, spot.column),
            word: spot.word,
            want,
            got: match got {
                Some(asked) => Got::Server(asked),
                None => return Err(villa::Error::unavailable("The hub does not answer.")),
            },
        };
        self.code.asking = Some(question);
        Ok(self.all_dirty())
    }

    /// What a server is asked to format the text of TAB with: the indent that Tab puts in there, so that a format keeps
    /// the file's own.
    fn format_params(&mut self, tab: TabId) -> serde_json::Value {
        let unit = self.doc_of_tab(tab).and_then(|doc| {
            let docs = self.docs.documents();
            docs.text_doc(doc, mynd::tab_unit).ok()
        });
        let width = self.fixed.tab_size as usize;
        match unit.unwrap_or((mynd::Indent::Spaces(width), width)) {
            (mynd::Indent::Tabs, width) => json!({"tab_size": width, "spaces": false}),
            (mynd::Indent::Spaces(n), _) => json!({"tab_size": n, "spaces": true}),
        }
    }

    fn ask_server(
        &mut self,
        want: Want,
        path: &Path,
        mut more: serde_json::Value,
    ) -> Option<Asked<villa::Result<LspAnswer>>> {
        // a name that is not UTF-8 cannot be said to the hub
        more["path"] = json!(path.to_str()?);
        more["root"] = json!(self.project_of(path));
        self.hub_ask(want.method(), more, Msg::Code, |v| Ok(lsp_answer(v)))
    }

    /// The definitions, or the uses, of WORD from the index of the project of PATH.
    fn ask_index(&mut self, want: Want, path: &Path, word: &str) -> Option<Asked<Vec<Place>>> {
        let root = self.project_of(path);
        let params = json!({"root": root, "name": word});
        if want == Want::Definition {
            let mut params = params;
            params["match"] = json!("exact");
            return self.hub_ask("search/symbols", params, Msg::Code, move |v| {
                let a: SymbolsAnswer = serde_json::from_value(v).map_err(unread)?;
                let one = |s: runstav::methods::search::SymbolHit| Place {
                    words: format!("{}:{}", s.path, s.line_start),
                    path: root.join(&s.path),
                    line: index(u64::from(s.line_start.saturating_sub(1))),
                    column: 0,
                };
                Ok(a.symbols.into_iter().map(one).collect())
            });
        }
        self.hub_ask("search/usages", params, Msg::Code, move |v| {
            let a: UsagesAnswer = serde_json::from_value(v).map_err(unread)?;
            let mut out = Vec::new();
            for u in a.usages {
                for line in u.lines {
                    out.push(Place {
                        words: format!("{}:{line}", u.path),
                        path: root.join(&u.path),
                        line: index(u64::from(line.saturating_sub(1))),
                        column: 0,
                    });
                }
            }
            out.truncate(ROWS_MOST);
            Ok(out)
        })
    }

    pub(crate) fn code_say(&mut self, os: u64, words: impl Into<String>) {
        self.said.insert(os, words.into());
    }

    /// The hub answered the question NUMBER: of a command, or of the problems of a file.
    pub(crate) fn code_came(&mut self, b: &saman::Blocking, number: u64) -> Changed {
        if let Some(at) = self
            .code
            .looking
            .iter()
            .position(|(_, a)| a.number == number)
        {
            let (path, asked) = self.code.looking.remove(at);
            return match asked.take() {
                Some(Ok(Some(problems))) => self.problems_came(path, problems),
                // nothing is known yet of the new text: the marks stay, and move with it
                Some(Ok(None)) => Changed::Nothing,
                // no server answers for this file any more: its marks are of nothing
                Some(Err(_)) => self.problems_came(path, Vec::new()),
                None => Changed::Nothing,
            };
        }
        if self.format_came(b, number) {
            return self.all_dirty();
        }
        let asked = |q: &mut Question| match &q.got {
            Got::Server(a) => a.number == number,
            Got::Index(a) => a.number == number,
        };
        let Some(q) = self.code.asking.take_if(asked) else {
            return Changed::Nothing;
        };
        // an answer for a text that the window shows no longer is dropped
        if self.docs.docs().keys_view(q.os) != Some(q.view) {
            return Changed::Nothing;
        }
        let (server, index) = match &q.got {
            Got::Server(a) => (a.take(), None),
            Got::Index(a) => (None, a.take()),
        };
        match server {
            Some(Ok(Ok(answer))) => self.server_answered(b, &q, answer),
            Some(Ok(Err(e)) | Err(e)) => self.server_failed(q, &e),
            None => match index {
                Some(Ok(places)) => self.places_came(b, &q, places, "From the index"),
                Some(Err(e)) => self.code_say(q.os, format!("The index did not answer: {e}")),
                None => {}
            },
        }
        self.all_dirty()
    }

    /// The server did not answer Q because of E: a definition and the uses come from the index.
    fn server_failed(&mut self, mut q: Question, e: &villa::Error) {
        let state = crate::lsp::state_of(e);
        let index = matches!(q.want, Want::Definition | Want::References);
        if index
            && let Some(word) = q.word.clone()
            && let Some(asked) = self.ask_index(q.want, &q.path, &word)
        {
            let why = state.unwrap_or_else(|| "no language server answers".to_owned());
            self.code_say(q.os, format!("From the index: {why}"));
            q.got = Got::Index(asked);
            self.code.asking = Some(q);
            return;
        }
        let words = state.unwrap_or_else(|| e.to_string());
        self.code_say(q.os, words);
    }

    fn server_answered(&mut self, b: &saman::Blocking, q: &Question, answer: LspAnswer) {
        let root = self.project_of(&q.path);
        match q.want {
            Want::Prepare => {
                // a server without this question gives no name: the word at the cursor is it
                match answer.text.or_else(|| q.word.clone()) {
                    Some(old) => self.rename_box(b, q, old),
                    None => self.code_say(q.os, "There is no name here."),
                }
            }
            Want::Rename => self.rename_ask(b, q, answer.edits, answer.versions),
            Want::Definition | Want::References => {
                let places = answer.places.iter().map(|s| place_of(s, &root)).collect();
                self.places_came(b, q, places, "");
            }
            Want::Hover => {
                let text = answer.text.unwrap_or_default();
                let row = |words: String| Line {
                    words,
                    key: String::new(),
                    act: Act::None,
                };
                let lines: Vec<Line> = hover_lines(&text).into_iter().map(row).collect();
                if lines.is_empty() {
                    self.code_say(q.os, "The server says nothing about this place.");
                } else {
                    self.pick_open(b, q, lines);
                }
            }
            Want::Format => self.code_apply(b, q.os, q.view, q.version, &q.path, &answer.edits),
            Want::Fix => {
                let line = |a: Action| Line {
                    words: short(&a.title),
                    key: String::new(),
                    act: match a.refused {
                        Some(why) => Act::Refused(why),
                        None => Act::Apply(a.edits),
                    },
                };
                let lines: Vec<Line> = answer.actions.into_iter().map(line).collect();
                if lines.is_empty() {
                    self.code_say(q.os, "The server has no fix here.");
                } else {
                    self.pick_open(b, q, lines);
                }
            }
        }
    }

    fn places_came(&mut self, b: &saman::Blocking, q: &Question, places: Vec<Place>, from: &str) {
        if !from.is_empty() {
            self.code_say(q.os, from);
        }
        match <[Place; 1]>::try_from(places) {
            Ok([one]) if q.want == Want::Definition => self.go_to(q.os, one),
            Ok([one]) => self.places_list(b, q, vec![one]),
            Err(places) if places.is_empty() => {
                let words = if q.want == Want::Definition {
                    "No definition was found."
                } else {
                    "No use was found."
                };
                self.code_say(q.os, words);
            }
            Err(places) => self.places_list(b, q, places),
        }
    }

    fn places_list(&mut self, b: &saman::Blocking, q: &Question, places: Vec<Place>) {
        let line = |p: Place| Line {
            words: short(&p.words),
            key: String::new(),
            act: Act::Go(p),
        };
        let lines = places.into_iter().take(ROWS_MOST).map(line).collect();
        self.pick_open(b, q, lines);
    }

    /// The EDITS of a server for the text of VIEW, the file PATH, at VERSION: one step, or nothing and why.
    fn code_apply(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        view: Obj<ViewModel>,
        version: u64,
        path: &Path,
        edits: &[TextEdit],
    ) {
        if edits.is_empty() {
            return self.code_say(os, "There is nothing to change.");
        }
        if edits.iter().any(|e| Path::new(&e.place.path) != path) {
            return self.code_say(
                os,
                "It changes other files too, which the editor does not do yet.",
            );
        }
        let all: Vec<(Mark, String)> = edits
            .iter()
            .map(|e| (mark_of(&e.place), e.text.clone()))
            .collect();
        let (docs, e) = (self.docs.documents(), &mut self.engine);
        match docs.apply_edits(b, e, view, version, &all) {
            Ok(true) => {
                self.edited(os, view);
            }
            Ok(false) => self.code_say(os, "The text changed: nothing was done. Try again."),
            Err(e) => self.code_say(os, e.to_string()),
        }
    }

    /// The file of PLACE opens in window OS, and the cursor goes there when it is read.
    fn go_to(&mut self, os: u64, place: Place) {
        if let Err(e) = self.open_for_user(os, &place.path, How::Pin) {
            return self.code_say(os, e.to_string());
        }
        let tab = self.current_tab(os);
        self.code.goto = tab.map(|tab| (tab, place.line, place.column));
    }

    /// A card with LINES to read, as a server's words about a place: under the row AT, else at the cursor of VIEW.
    pub(crate) fn words_card(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        view: Obj<ViewModel>,
        version: u64,
        at: Option<LpRect>,
        lines: Vec<String>,
    ) {
        // a card of the resting pointer takes no other list's place
        if at.is_some() && self.code.pick.as_ref().is_some_and(|p| p.at.is_none()) {
            return;
        }
        let lines = lines
            .into_iter()
            .map(|words| Line {
                words,
                key: String::new(),
                act: Act::None,
            })
            .collect();
        self.code.pick = Some(Pick {
            os,
            view,
            version,
            lines,
            mark: None,
            top: 0,
            naming: None,
            at,
        });
        self.pick_show(b);
    }

    fn pick_open(&mut self, b: &saman::Blocking, q: &Question, lines: Vec<Line>) {
        // the first row that does something, else the first that says why it does not
        let does = |l: &Line| !matches!(l.act, Act::None | Act::Refused(_));
        let says = |l: &Line| matches!(l.act, Act::Refused(_));
        let mark = lines
            .iter()
            .position(does)
            .or_else(|| lines.iter().position(says));
        self.code.pick = Some(Pick {
            os: q.os,
            view: q.view,
            version: q.version,
            lines,
            mark,
            top: 0,
            naming: None,
            at: None,
        });
        self.pick_show(b);
    }

    fn pick_show(&mut self, b: &saman::Blocking) {
        let Some(p) = &self.code.pick else {
            return;
        };
        // a card has all of its lines: its list scrolls
        let most = if p.at.is_some() { usize::MAX } else { SHOWN };
        let shown = p.lines.iter().skip(p.top).take(most);
        let rows: Vec<MenuRow> = shown
            .map(|l| MenuRow {
                words: l.words.clone(),
                key: l.key.clone(),
                off: p.mark.is_none(),
                // a card with no row to pick is there to be read
                read: p.mark.is_none(),
                ..MenuRow::default()
            })
            .collect();
        let (os, view, pointer) = (p.os, p.view, p.at);
        let mark = p.mark.and_then(|m| m.checked_sub(p.top));
        let docs = self.docs.documents();
        let row = docs.cursor_row(view).and_then(|(_, row)| row);
        let caret = docs.drawn_caret(view).or(row).map(At::Thing);
        let at = pointer.map(At::Thing).or(caret);
        let shown = at.is_some_and(|at| self.show_list(b, os, &rows, at, mark, true));
        if !shown {
            self.code.pick = None;
        }
    }

    /// The list of window OS ends.
    pub(crate) fn pick_close(&mut self, os: u64) -> Changed {
        match self.code.pick.take_if(|p| p.os == os) {
            Some(_) => self.hide_list(os),
            None => Changed::Nothing,
        }
    }

    /// Whether the card of a resting pointer shows in window OS (a test reads it).
    #[cfg(test)]
    pub(crate) fn resting_card(&self, os: u64) -> bool {
        self.code
            .pick
            .as_ref()
            .is_some_and(|p| p.os == os && p.at.is_some())
    }

    /// The card of a resting pointer in window OS ends; any other list stays.
    pub(crate) fn resting_card_close(&mut self, os: u64) -> Changed {
        match self
            .code
            .pick
            .as_ref()
            .is_some_and(|p| p.os == os && p.at.is_some())
        {
            true => self.pick_close(os),
            false => Changed::Nothing,
        }
    }

    /// A press at AT in window OS: beside the list it ends it.
    pub(crate) fn code_pressed(&mut self, os: u64, at: WindowPos) {
        self.rest_card_ends(os);
        if self.code.pick.as_ref().is_some_and(|p| p.os == os) {
            let at = self.lp_at(os, at);
            if self.docs.docs().hit(os, at).is_none() {
                self.pick_close(os);
            }
        }
    }

    /// The key EV of window OS, when the open list takes it; any other key ends the list and does what it does.
    pub(crate) fn pick_key(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        ev: KeyEvent,
    ) -> Option<Changed> {
        let p = self.code.pick.as_mut().filter(|p| p.os == os)?;
        if p.naming.is_some() {
            return self.name_key(b, os, ev);
        }
        let plain = !ev.ctrl && !ev.alt && !ev.sup && !ev.shift;
        match ev.key {
            KeyCode::Named(Named::Escape) if plain => Some(self.pick_close(os)),
            KeyCode::Named(k @ (Named::Up | Named::Down)) if plain && p.mark.is_some() => {
                let n = p.lines.len();
                let step = if k == Named::Up { n - 1 } else { 1 };
                let to = (p.mark.unwrap_or(0) + step) % n;
                p.mark = Some(to);
                p.top = p.top.min(to).max((to + 1).saturating_sub(SHOWN));
                self.pick_show(b);
                Some(self.all_dirty())
            }
            KeyCode::Named(Named::Enter) if plain && p.mark.is_some() => {
                let p = self.code.pick.take()?;
                self.hide_list(os);
                let line = p.mark.and_then(|m| p.lines.into_iter().nth(m));
                match line.map(|l| l.act) {
                    Some(Act::Go(place)) => self.go_to(os, place),
                    Some(Act::Apply(edits)) => {
                        let path = self.file_of_view(p.view).unwrap_or_default();
                        self.code_apply(b, os, p.view, p.version, &path, &edits);
                    }
                    Some(Act::Rename(edits, versions)) => self.rename_start(os, &edits, &versions),
                    Some(Act::Refused(why)) => self.code_say(os, why),
                    Some(Act::None) | None => {}
                }
                Some(self.all_dirty())
            }
            _ => {
                self.pick_close(os);
                None
            }
        }
    }

    /// The problems that were reported, the errors first, as a list in window OS.
    fn code_problems(&mut self, b: &saman::Blocking, os: u64) -> Changed {
        let Some(view) = self.shown_view(os).map(|(_, v)| v) else {
            return Changed::Nothing;
        };
        let mut all: Vec<(bool, Place)> = Vec::new();
        for (path, problems) in self.problems_of(os) {
            let root = self.project_of(path);
            for p in problems {
                let mut place = place_of(&p.place, &root);
                let what = p.message.lines().next().unwrap_or_default();
                place.words = format!("{}: {} ({})", p.severity, what, place.words);
                all.push((p.severity != "error", place));
            }
        }
        all.sort_by_key(|(later, _)| *later);
        if all.is_empty() {
            self.code_say(os, "No problem is reported for the open files.");
            return self.all_dirty();
        }
        let line = |(_, p): (bool, Place)| Line {
            words: short(&p.words),
            key: String::new(),
            act: Act::Go(p),
        };
        self.complete_close(os);
        self.code.pick = Some(Pick {
            os,
            view,
            version: 0,
            lines: all.into_iter().take(ROWS_MOST).map(line).collect(),
            mark: Some(0),
            top: 0,
            naming: None,
            at: None,
        });
        self.pick_show(b);
        self.all_dirty()
    }

    fn problems_came(&mut self, path: PathBuf, problems: Vec<Problem>) -> Changed {
        let marks = marks_of(&problems);
        for os in self
            .code
            .seen
            .iter()
            .filter(|(_, p)| **p == path)
            .map(|(os, _)| *os)
            .collect::<Vec<_>>()
        {
            if let Some((_, view)) = self.shown_view(os) {
                self.docs.documents().set_problems(view, &marks);
            }
        }
        let counts = counted(problems.iter());
        let old = if problems.is_empty() {
            self.code.problems.remove(&path)
        } else {
            self.code.problems.insert(path, problems)
        };
        if counts != counted(old.iter().flatten()) {
            self.sync_chrome();
        }
        self.all_dirty()
    }

    /// The problems of the files of window OS's project; of a window with none, those of the files in no open project.
    fn problems_of(&self, os: u64) -> impl Iterator<Item = (&PathBuf, &Vec<Problem>)> {
        let root = self.root_at(os);
        self.code
            .problems
            .iter()
            .filter(move |(path, _)| match root {
                Some(root) => path.starts_with(root),
                None => self.open_projects.holding(path).is_none(),
            })
    }

    /// The errors and warnings that the status bar of window OS counts.
    pub(crate) fn problem_counts(&self, os: u64) -> (u64, u64) {
        let of_project = || counted(self.problems_of(os).flat_map(|(_, p)| p));
        self.made_counts.unwrap_or_else(of_project)
    }

    /// The counts of window OS, for a test.
    #[doc(hidden)]
    pub fn problem_counts_for_test(&self, os: u64) -> (u64, u64) {
        self.problem_counts(os)
    }

    /// A language server says PROBLEMS of the file PATH, for a test.
    #[doc(hidden)]
    pub fn problems_came_for_test(&mut self, path: PathBuf, problems: Vec<Problem>) {
        self.problems_came(path, problems);
    }

    /// The files that the servers may see changed: their problems are asked for again.
    pub(crate) fn code_stale(&mut self) {
        self.code.recheck = true;
    }

    /// The questions about problems that have no answer yet, for a test.
    #[doc(hidden)]
    pub fn problems_asked_for_test(&self) -> usize {
        self.code.looking.len()
    }

    /// The file PATH is closed: its marks leave the counts and the list, and it is asked about anew when a window shows
    /// it again.
    pub(crate) fn code_closed(&mut self, path: &Path) {
        self.code.looking.retain(|(asked, _)| asked != path);
        self.code.seen.retain(|_, seen| seen != path);
        if self.code.problems.remove(path).is_some() {
            self.sync_chrome();
        }
    }

    /// Asks for the problems of the file PATH; whether the question went.
    fn ask_problems(&mut self, path: &Path) -> bool {
        let more = json!({"root": self.project_of(path), "path": path});
        let asked = self.hub_ask("lsp/diagnostics", more, Msg::Code, |v| {
            lsp_answer(v).map(|a| (!a.pending).then_some(a.problems))
        });
        let Some(asked) = asked else { return false };
        self.code.looking.push((path.to_path_buf(), asked));
        true
    }

    /// Each turn: the cursor goes to the place that waits for its file, and a file that a window newly shows is asked
    /// about. Whether something changed on the screen.
    pub(crate) fn code_sync(&mut self, b: &saman::Blocking) -> bool {
        let mut changed = self.rename_step(b);
        changed |= self.format_step();
        if let Some((tab, line, column)) = self.code.goto.take() {
            if let Some(view) = self.view_of_tab(tab) {
                let docs = self.docs.documents();
                let column = docs.column_chars(view, line, column);
                docs.goto_line(&mut self.engine, view, line, column);
                changed = true;
            } else if self.first_read(tab).is_some() {
                self.code.goto = Some((tab, line, column));
            }
        }
        let windows: Vec<u64> = self.wins.keys().copied().collect();
        let again = std::mem::take(&mut self.code.recheck);
        for os in windows {
            let Some((_, view)) = self.shown_view(os) else {
                continue;
            };
            let Some(path) = self.file_of_view(view) else {
                continue;
            };
            // a name that is not UTF-8 cannot be said to the hub: no server reads that file
            let new = self.code.seen.get(&os) != Some(&path);
            if !(new || again) || path.to_str().is_none() {
                continue;
            }
            self.problems_follow();
            if self.ask_problems(&path) {
                // the marks that a window has move with its text; only a file that it newly shows gets the kept ones
                if new && let Some(known) = self.code.problems.get(&path) {
                    let marks = marks_of(known);
                    self.docs.documents().set_problems(view, &marks);
                }
                self.code.seen.insert(os, path);
            } else {
                self.code.seen.remove(&os);
            }
        }
        // a file with problems that no window shows is asked too: else its count stays when they are gone
        if again {
            let hidden: Vec<PathBuf> = self
                .code
                .problems
                .keys()
                .filter(|path| self.holds_file(path))
                .filter(|path| !self.code.looking.iter().any(|(asked, _)| asked == *path))
                .cloned()
                .collect();
            for path in hidden {
                self.ask_problems(&path);
            }
        }
        changed
    }

    /// The task that tells the UI thread when a server reports problems by itself, started once.
    fn problems_follow(&mut self) {
        if self.code.follow.is_some() {
            return;
        }
        let Some(link) = self.link.as_ref() else {
            return;
        };
        let mut heads = link.hub().heads(&["diagnostics"]);
        let link = link.clone();
        let pool = link.pool().clone();
        self.code.follow = Some(pool.spawn("app:problems-follow", async move {
            while heads.changed().await.is_ok() {
                link.tell(Msg::Problems);
            }
        }));
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: unit

    use super::*;

    /// Proves: a hover shows its lines without the fences of its code and without blank ends.
    #[test]
    fn a_hover_shows_its_lines() {
        let got = hover_lines("\n```rust\nfn f()\n```\n\nDoes f.\n\n");
        assert_eq!(got, ["fn f()", "", "Does f."]);
    }
}
