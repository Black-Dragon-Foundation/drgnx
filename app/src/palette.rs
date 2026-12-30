//! The card of the search field (docs/guide/palette.md): files, all commands in their groups, and what is typed. One
//! document over one window ([`page`]), which the field of the title row, `palette.quick-open`, `palette.open` and
//! `palette.file-menu` open. The lists of the kept texts and of the files that changed on disk are in the same card.
//!
//! [`Models`] is the one owner of the card: which page shows, its rows and its mark. The rows are made again from the
//! typed text and the page ([`App::card_fill`], in [`groups`]) each time one of the two changes, or an answer of the hub
//! comes. The field has the keys as long as the card is open; [`App::card_key`] moves the mark. What the user chose waits
//! until [`App::run_palette`] takes it after the step, as the start page's does.
//!
//! A command with a required `path` asks for a file: the card closes and every visible file lights
//! ([`mynd::Documents::pick`]); the file that is clicked is the path.

mod find;
mod groups;
mod page;

use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

use lykill::{KeyCode, KeyEvent, Named};
use runstav::path_text;
use serde_json::{Value, json};
use smidja::TabId;
use tafl::{AnyObj, Engine, List, Obj, Origin};

use crate::chrome::{CARD_ONE, LayerKind};
use crate::frame::{App, Changed};
use crate::menus::Target;
use crate::models::{Keep, order};
pub(crate) use groups::NO_FILES;
use groups::{Does, Page};
use page::{Card, Group, GroupLine, Line, Row, Shape};

/// The document, and the group of its field and its rows.
pub(crate) const NAME: &str = "palette";
/// How many rows Page Up and Page Down go.
const PAGE: usize = 10;
/// How many files the session remembers.
const RECENT: usize = 50;

/// One row of a list of files: a file, or a kept text.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct Entry {
    /// The file's path as text ([`runstav::path_text`]), or the id of a kept text.
    pub path: String,
    /// The icon of the row; empty: the plain file's.
    pub icon: &'static str,
    pub name: String,
    /// What is said of it, after its name (empty: nothing).
    pub detail: String,
    /// The folder that holds it, as the project shows it; for a kept text the time.
    pub dir: String,
}

/// What the card lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Commands only: `>` stands before the field.
    Commands,
    /// Files and commands.
    Files,
    /// The files that changed on disk and that no pane shows (`crate::strip`).
    Changed,
    /// The kept texts (`crate::kept`).
    Kept,
}

bod::command! {
    id: "palette.open",
    title: "Show all commands",
    doc: "Open the card of the search field for commands only, on those of the thing that has the keys. Type to find one, Up and Down to choose, Enter to run, Esc to close. Backspace in the empty field finds files again.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| Ok(json!({ "palette": "commands" })),
}

bod::command! {
    id: "palette.quick-open",
    title: "Go to file",
    doc: "Open the card of the search field with the recent files and the files of the project. Type part of a name, or of a command; Enter opens the file in a tab, or runs the command.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    group: bod::Group::at(bod::Menu::Go, 1, 1).short("Go to a file\u{2026}"),
    handler: |_cx, _args| Ok(json!({ "palette": "files" })),
}

bod::command! {
    id: "palette.file-menu",
    title: "Open the File menu",
    doc: "Open the card of the search field on the group File. Up and Down go to the other groups, Right and Enter to the commands of one.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| Ok(json!({ "palette": "file-menu" })),
}

/// A row of the card, what it does, and its object.
struct Shown {
    key: u64,
    obj: Obj<Line>,
    row: Row,
    does: Does,
}

/// The card's models, and what it shows.
pub struct Models {
    card: Obj<Card>,
    lines: List<Line>,
    groups: List<GroupLine>,
    rows: Vec<Shown>,
    /// The groups that show, and the objects that were made for them so far.
    pages: Vec<Page>,
    group_objs: Vec<Obj<GroupLine>>,
    groups_shown: usize,
    /// The window the card is open in.
    pub(crate) at: Option<u64>,
    /// What it lists: files and commands, or one of the two other lists.
    list: Mode,
    /// Commands only.
    only: bool,
    page: Page,
    /// The window is so narrow that there is one list.
    one: bool,
    /// What the page "Here" is about.
    here: Option<Target>,
    /// The marked row; and the mark is in the groups.
    mark: Option<usize>,
    in_groups: bool,
    /// The rows of files, and the line under them.
    entries: Vec<Entry>,
    note: String,
    /// The key that copies a kept text.
    copy_key: String,
    /// The commands of a test, in place of the registry's.
    made: Option<Vec<(String, String)>>,
    /// What the user chose since the last [`App::run_palette`].
    chosen: Vec<Does>,
    /// The commands that ran from the card, the newest first: the last ones of the run before too ([`Models::set_ran`]).
    ran: Vec<String>,
    /// The files that a window showed since the editor started, the newest first, and the one that each window shows.
    recent: Vec<PathBuf>,
    shows: BTreeMap<u64, PathBuf>,
    /// The rows looked at to fill the card (a test counts the work, not the time).
    work: u64,
    /// The command waiting for the file the user picks, and the window it was chosen in.
    pub(crate) picking: Option<(String, u64)>,
}

/// A stable number for a row: it keeps its object while what it is stays.
fn number(row: &Row, does: &Does) -> u64 {
    let mut h = DefaultHasher::new();
    match does {
        Does::Nothing => row.words.hash(&mut h),
        _ => does.hash(&mut h),
    }
    h.finish()
}

impl Models {
    pub fn new(e: &mut Engine) -> Models {
        let (lines, groups) = (e.list::<Line>(), e.list::<GroupLine>());
        let card = e.write(Origin::Model, |w| {
            w.insert(Card {
                only: false,
                hint: String::new(),
                shape: Keep(Shape::Two),
                foot: Keep(Vec::new()),
            })
        });
        Models {
            card,
            lines,
            groups,
            rows: Vec::new(),
            pages: Vec::new(),
            group_objs: Vec::new(),
            groups_shown: 0,
            at: None,
            list: Mode::Files,
            only: false,
            page: Page::Recent,
            one: false,
            here: None,
            mark: None,
            in_groups: false,
            entries: Vec::new(),
            note: String::new(),
            copy_key: String::new(),
            made: None,
            chosen: Vec::new(),
            ran: Vec::new(),
            recent: Vec::new(),
            shows: BTreeMap::new(),
            work: 0,
            picking: None,
        }
    }

    /// The document of the card, in DOCS.
    pub fn install(&self, docs: &mut mynd::Documents) {
        page::install(docs, self.card, self.lines, self.groups);
    }

    /// What the card lists now.
    pub(crate) fn mode(&self) -> Mode {
        match self.list {
            Mode::Files | Mode::Commands if self.only => Mode::Commands,
            Mode::Commands => Mode::Files,
            list => list,
        }
    }

    /// The rows are ROWS. The marked one keeps its mark while it is there; else MARKS says whether the first one that can
    /// run gets it.
    fn write(&mut self, e: &mut Engine, rows: Vec<(Row, Does)>, marks: bool) {
        let marked = self.mark.and_then(|i| self.rows.get(i)).map(|s| s.key);
        let have: Vec<(u64, Obj<Line>)> = self.rows.iter().map(|s| (s.key, s.obj)).collect();
        let held: HashMap<u64, Obj<Line>> = have.iter().copied().collect();
        let mut keys = HashSet::with_capacity(rows.len());
        let keyed: Vec<(u64, Row, Does)> = rows
            .into_iter()
            .map(|(row, does)| {
                let mut key = number(&row, &does);
                while !keys.insert(key) {
                    key = key.wrapping_add(1);
                }
                (key, row, does)
            })
            .collect();
        let first = || {
            let runs = |(_, row, _): &(u64, Row, Does)| !row.note && !row.off;
            let is_row = |(_, row, _): &(u64, Row, Does)| !row.note;
            let at = keyed.iter().position(runs);
            at.or_else(|| keyed.iter().position(is_row))
        };
        self.mark = match marked.and_then(|k| keyed.iter().position(|(key, ..)| *key == k)) {
            _ if self.in_groups => None,
            Some(i) => Some(i),
            None if marks => first(),
            None => None,
        };
        let (mark, list) = (self.mark, self.lines);
        self.work += keyed.len() as u64;
        self.rows = e.write(Origin::Model, |w| {
            let mut shown = Vec::with_capacity(keyed.len());
            for (i, (key, row, does)) in keyed.into_iter().enumerate() {
                let line = Line {
                    row: Keep(row.clone()),
                    lit: mark == Some(i),
                };
                let obj = match held.get(&key) {
                    Some(o) => {
                        o.update(w, |m| *m = line);
                        *o
                    }
                    None => w.insert(line),
                };
                let shown_row = Shown {
                    key,
                    obj,
                    row,
                    does,
                };
                shown.push(shown_row);
            }
            let want: Vec<(u64, Obj<Line>)> = shown.iter().map(|s| (s.key, s.obj)).collect();
            order(w, list, &have, &want);
            shown
        });
    }

    /// The groups are GROUPS, each with whether a line stands above it.
    fn write_groups(&mut self, e: &mut Engine, groups: &[(Page, bool)]) {
        let on = self.page.group();
        let marked = self.in_groups;
        let (list, objs, had) = (self.groups, &mut self.group_objs, self.groups_shown);
        e.write(Origin::Model, |w| {
            for (i, (page, part)) in groups.iter().enumerate() {
                let line = GroupLine {
                    group: Keep(Group {
                        words: page.title().to_owned(),
                        part: *part,
                        on: *page == on,
                        marked,
                    }),
                };
                match objs.get(i) {
                    Some(o) => o.update(w, |m| *m = line),
                    None => objs.push(w.insert(line)),
                }
            }
            let of = |n: usize| -> Vec<(u64, Obj<GroupLine>)> {
                (0..).zip(objs.iter().take(n).copied()).collect()
            };
            order(w, list, &of(had), &of(groups.len()));
        });
        self.groups_shown = groups.len();
        self.pages = groups.iter().map(|(page, _)| *page).collect();
    }

    /// Row TO has the mark.
    fn light(&mut self, e: &mut Engine, to: Option<usize>) {
        let was = std::mem::replace(&mut self.mark, to);
        let rows = &self.rows;
        e.write(Origin::Model, |w| {
            for (i, lit) in [(was, false), (to, true)] {
                if let Some(s) = i.and_then(|i| rows.get(i)) {
                    s.obj.update(w, |m| m.lit = lit);
                }
            }
        });
    }

    /// The kept text whose row has the mark.
    pub(crate) fn marked_text(&self) -> Option<String> {
        match &self.rows.get(self.mark?)?.does {
            Does::Kept(id) => Some(id.clone()),
            _ => None,
        }
    }

    /// COMMAND ran: it is the first of the ones that were used last.
    pub(crate) fn ran(&mut self, command: &str) {
        self.ran.retain(|c| c != command);
        self.ran.insert(0, command.to_owned());
    }

    /// The last N commands that ran, the newest first.
    pub(crate) fn last_ran(&self, n: usize) -> Vec<String> {
        self.ran.iter().take(n).cloned().collect()
    }

    /// COMMANDS ran before, the newest first, and none else.
    pub(crate) fn set_ran(&mut self, commands: Vec<String>) {
        self.ran = commands;
    }

    /// Window OS shows FILE now.
    pub(crate) fn window_shows(&mut self, os: u64, file: Option<PathBuf>) {
        let Some(file) = file else {
            self.shows.remove(&os);
            return;
        };
        if self.shows.get(&os) == Some(&file) {
            return;
        }
        self.recent.retain(|f| *f != file);
        self.recent.insert(0, file.clone());
        self.recent.truncate(RECENT);
        self.shows.insert(os, file);
    }

    /// Window OS is closed.
    pub(crate) fn window_gone(&mut self, os: u64) {
        self.shows.remove(&os);
        if self.at == Some(os) {
            self.at = None;
        }
    }
}

impl App {
    /// What the card lists while it is open over window OS.
    pub fn palette_mode(&mut self, os: u64) -> Option<Mode> {
        (self.palette.at == Some(os)).then(|| self.palette.mode())
    }

    /// The card opens over window OS in MODE; an open one changes to it.
    pub fn palette_open(&mut self, os: u64, mode: Mode) -> Changed {
        self.palette_open_on(os, mode, None)
    }

    /// [`App::palette_open`] with a page "Here" that is about ON; none: about what has the keys.
    pub(crate) fn palette_open_on(&mut self, os: u64, mode: Mode, on: Option<Target>) -> Changed {
        let page = match mode {
            Mode::Commands => Page::Here,
            Mode::Files | Mode::Changed | Mode::Kept => Page::Recent,
        };
        // the same key again: the card stays as it is
        if self.palette_mode(os) == Some(mode) && (mode != Mode::Files || self.palette.page == page)
        {
            return Changed::Nothing;
        }
        self.card_open(os, mode, page, on)
    }

    /// `palette.file-menu` in window OS: the card on the group File, with the mark in the groups.
    pub(crate) fn palette_file_menu(&mut self, os: u64) -> Changed {
        let did = self.card_open(os, Mode::Files, Page::Menu(bod::Menu::File), None);
        if !self.palette.one {
            self.palette.in_groups = true;
            self.card_fill();
        }
        did
    }

    fn card_open(&mut self, os: u64, mode: Mode, page: Page, on: Option<Target>) -> Changed {
        if let Some(was) = self.palette.at.filter(|was| *was != os) {
            self.palette_close(was);
        }
        self.end_mention();
        let open = self.palette.at == Some(os);
        // another list in an open card is about the same thing
        if !open {
            let on = on.or_else(|| self.thing_with_keys(os).map(|(found, _)| found.on));
            self.lay_over(os, LayerKind::Palette);
            let on = on.or_else(|| self.thing_with_keys(os).map(|(found, _)| found.on));
            self.palette.here = self.here_of(os, on);
        }
        let list = match mode {
            Mode::Commands => Mode::Files,
            list => list,
        };
        let changed = (list == Mode::Changed).then(|| self.changed_rows());
        let p = &mut self.palette;
        (p.list, p.only, p.page) = (list, mode == Mode::Commands, page);
        (p.mark, p.in_groups) = (None, false);
        p.entries.clear();
        p.note.clear();
        p.made = None;
        match list {
            Mode::Files | Mode::Commands => "Listing the files\u{2026}".clone_into(&mut p.note),
            Mode::Changed => p.entries = changed.unwrap_or_default(),
            Mode::Kept => {
                "Reading the kept texts\u{2026}".clone_into(&mut p.note);
                self.palette.copy_key = self.chord_of("edit.copy");
            }
        }
        if open {
            self.palette_set_field(os, "");
        }
        self.quick.new_card();
        self.docs.documents().forget_selection(NAME);
        if !open {
            let size = self.palette_area(os);
            if let Err(e) = self.docs.open_palette(&mut self.engine, os, size) {
                tracing::warn!("the palette could not be opened: {e}");
                return Changed::Nothing;
            }
        }
        self.palette.at = Some(os);
        if page == Page::Here && self.card_here(os).is_empty() {
            self.palette.page = Page::All;
        }
        // the field is there from now, not from the next frame: a caller may write in it
        self.docs.documents().sync(&mut self.engine);
        self.quick_sync();
        // the title row's field says that it is open
        self.sync_chrome();
        self.all_dirty()
    }

    /// The card closes (when it is open over window OS).
    pub fn palette_close(&mut self, os: u64) -> Changed {
        if self.palette.at != Some(os) {
            return Changed::Nothing;
        }
        self.docs.close_palette(&mut self.engine, os);
        self.docs.documents().forget_selection(NAME);
        self.palette.at = None;
        self.end_mention();
        self.quick.new_card();
        self.sync_chrome();
        self.all_dirty()
    }

    /// The size of window OS as its documents see it (logical px, with the zoom).
    pub(crate) fn palette_area(&self, os: u64) -> (f32, f32) {
        let scale = self.scale_of(os);
        let lp = |px: i32| px as f32 * scale.output / scale.effective();
        self.windows
            .get(&os)
            .map_or((1024.0, 768.0), |w| (lp(w.size.0), lp(w.size.1)))
    }

    /// The rows of the open card are those of what is typed, of its page, and of what is so now.
    pub(crate) fn card_fill(&mut self) {
        let Some(os) = self.palette.at else {
            return;
        };
        self.palette.one = self.palette_area(os).0 < CARD_ONE;
        self.palette.in_groups &= !self.palette.one;
        let query = self.palette_query();
        let marks = !self.palette_waits();
        let rows = self.card_rows(os, &query);
        let groups = self.card_groups(os);
        let (p, e) = (&mut self.palette, &mut self.engine);
        p.write(e, rows, marks);
        p.write_groups(e, &groups);
        let mode = p.mode();
        let hint = match mode {
            Mode::Commands => "Commands only",
            Mode::Files => "Search files and commands",
            Mode::Changed => "Files that changed on disk",
            Mode::Kept => "Kept texts",
        };
        let found = !query.trim().is_empty() || matches!(mode, Mode::Changed | Mode::Kept);
        let shape = match (found, p.one) {
            (true, _) => Shape::Found,
            (false, true) => Shape::One,
            (false, false) => Shape::Two,
        };
        let keys: Vec<(&str, &str)> = match (mode, shape) {
            (Mode::Kept, _) if p.copy_key.is_empty() => vec![("Enter", "compare with the file")],
            (Mode::Kept, _) => vec![
                ("Enter", "compare with the file"),
                (&p.copy_key, "copy the text"),
            ],
            (_, Shape::Two) => vec![
                ("\u{2191} \u{2193}", "move"),
                ("\u{2190} \u{2192}", "groups"),
                ("Enter", "run"),
            ],
            _ => vec![
                ("\u{2191} \u{2193}", "move"),
                ("Enter", "run"),
                ("Esc", "close"),
            ],
        };
        let keys = keys.into_iter().map(|(k, w)| (k.to_owned(), w.to_owned()));
        let want = Card {
            only: mode == Mode::Commands,
            hint: hint.to_owned(),
            shape: Keep(shape),
            foot: Keep(keys.collect()),
        };
        let card = p.card;
        e.write(Origin::Model, |w| card.update(w, |m| *m = want));
        self.card_keeps_keys(os);
        self.dirty(os);
    }

    /// The field of window OS's card has the keys, whatever was clicked or built anew.
    pub(crate) fn card_keeps_keys(&mut self, os: u64) {
        let docs = self.docs.documents();
        docs.sync(&mut self.engine);
        if docs.focused_field(&self.engine, os).is_none() {
            docs.focus_field(os, NAME);
            docs.sync(&mut self.engine);
        }
    }

    /// A window that became narrow, or wide, has the other form of the card.
    pub(crate) fn sync_card(&mut self) -> Changed {
        let Some(os) = self.palette.at else {
            return Changed::Nothing;
        };
        if (self.palette_area(os).0 < CARD_ONE) == self.palette.one {
            return Changed::Nothing;
        }
        self.card_fill();
        self.all_dirty()
    }

    /// Another page shows, from its first row.
    fn card_page(&mut self, page: Page) {
        self.palette.page = page;
        self.palette.mark = None;
        self.card_fill();
    }

    /// What the field of the open card says: the one copy of the typed text (empty when no card is open).
    pub(crate) fn palette_query(&mut self) -> String {
        let Some(root) = self.palette.at.and_then(|os| self.docs.palette_root(os)) else {
            return String::new();
        };
        let docs = self.docs.documents();
        let Some(root) = docs.root(root) else {
            return String::new();
        };
        docs.input_text(&self.engine, root).unwrap_or_default()
    }

    /// The field of window OS's card says TEXT.
    pub(crate) fn palette_set_field(&mut self, os: u64, text: &str) {
        let Some(instance) = self.docs.palette_root(os) else {
            return;
        };
        let docs = self.docs.documents();
        if let Some(root) = docs.root(instance) {
            docs.set_input_text(&mut self.engine, root, text);
        }
    }

    /// A key may have changed the field's text (it was BEFORE): the first row is the one that Enter runs again, and the hub
    /// is asked for the files of the new text. A `>` at the start is no text, but the sign for commands only.
    pub(crate) fn palette_typed(&mut self, before: &str) {
        let Some(os) = self.palette.at else {
            return;
        };
        let query = self.palette_query();
        if query == before {
            return;
        }
        if self.palette.mode() == Mode::Files
            && let Some(rest) = query.strip_prefix('>')
        {
            self.palette.only = true;
            self.palette_set_field(os, rest);
        }
        self.quick.enter = false;
        self.palette.mark = None;
        self.palette.in_groups = false;
        self.quick_sync();
    }

    /// Whether Enter, and the mark, wait for the hub's files. They do not when the first row is sure without them.
    fn palette_waits(&mut self) -> bool {
        if self.palette.mode() != Mode::Files {
            return false;
        }
        let query = self.palette_query();
        let root = self.project.as_ref().map(|p| p.root());
        // a line's row is made at once
        if query.starts_with(':') || self.quick.fresh(root, &query) {
            return false;
        }
        if !query.trim().is_empty() {
            let at = self.palette.at;
            return !at.is_some_and(|os| self.card_types_first(os, &query));
        }
        let p = &self.palette;
        let recent = p.at.is_some_and(|os| !self.recent_files(os).is_empty());
        p.page == Page::Recent && !p.one && !recent
    }

    /// The key EV in window OS, when its card is open: the mark, the groups and what Enter runs. None: the field takes it.
    pub(crate) fn card_key(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        ev: KeyEvent,
    ) -> Option<Changed> {
        if self.palette.at != Some(os) || ev.ctrl || ev.alt || ev.sup {
            return None;
        }
        let KeyCode::Named(key) = ev.key else {
            return None;
        };
        let empty = self.palette_query().is_empty();
        let lists = matches!(self.palette.list, Mode::Files | Mode::Commands);
        let waited = std::mem::take(&mut self.quick.enter);
        match key {
            Named::Down => self.card_move(1),
            Named::Up => self.card_move(-1),
            Named::PageDown => self.card_move(PAGE as isize),
            Named::PageUp => self.card_move(-(PAGE as isize)),
            Named::Enter => {
                // it acts only on what was on the screen
                if self.docs.docs().focus_unseen(os) {
                    return Some(Changed::Nothing);
                }
                if self.palette.in_groups {
                    self.card_groups_to_rows();
                } else if self.palette_waits() {
                    self.quick.enter = true;
                } else if let Some(i) = self.palette.mark {
                    return Some(self.card_run(b, i));
                }
            }
            Named::Left | Named::Right if empty && lists => {
                self.card_across(key == Named::Right);
            }
            Named::Backspace if empty && self.palette.only => {
                self.palette.only = false;
                self.quick_sync();
            }
            Named::Tab => {}
            _ => {
                self.quick.enter = waited;
                return None;
            }
        }
        Some(self.all_dirty())
    }

    /// The mark goes BY rows down, or by groups while it is there.
    fn card_move(&mut self, by: isize) {
        let p = &self.palette;
        let to = |at: usize, n: usize| at.saturating_add_signed(by).min(n.saturating_sub(1));
        if p.in_groups {
            let on = p.page.group();
            let at = p.pages.iter().position(|page| *page == on).unwrap_or(0);
            if let Some(page) = p.pages.get(to(at, p.pages.len())).copied() {
                self.card_page(page);
            }
            return;
        }
        // a sentence about the rows is the last one, when there is one
        let n = p.rows.iter().filter(|s| !s.row.note).count();
        if n == 0 {
            return;
        }
        let at = p.mark.map_or(0, |at| to(at, n));
        self.card_mark(at);
    }

    fn card_mark(&mut self, at: usize) {
        let Some(os) = self.palette.at else { return };
        self.palette.light(&mut self.engine, Some(at));
        let Some(key) = self.palette.rows.get(at).map(|s| s.obj.key()) else {
            return;
        };
        let docs = self.docs.documents();
        docs.select_in_group(os, NAME, key);
        docs.reveal_selection(&mut self.engine, os, NAME);
    }

    fn card_groups_to_rows(&mut self) {
        self.palette.in_groups = false;
        self.card_page(self.palette.page);
    }

    /// Left, or RIGHT, with nothing typed: between the groups and the rows; and into a page of one list, and back.
    fn card_across(&mut self, right: bool) {
        let p = &mut self.palette;
        if right && p.in_groups {
            return self.card_groups_to_rows();
        }
        if right {
            let into = p.mark.and_then(|i| p.rows.get(i));
            if let Some(Does::Page(page)) = into.map(|s| s.does.clone()) {
                self.card_page(page);
            }
            return;
        }
        let from = p.page;
        if from == Page::Zoom {
            self.card_page(from.group());
        } else if p.one && from != Page::Recent {
            self.card_page(Page::Recent);
        } else if !p.one && !p.in_groups {
            p.in_groups = true;
            return self.card_fill();
        }
        // back on the row that was left
        let back = |s: &Shown| s.does == Does::Page(from);
        if let Some(at) = self.palette.rows.iter().position(back) {
            self.card_mark(at);
        }
    }

    /// Row I of the card runs: another page shows at once, and all else runs when the card is closed.
    fn card_run(&mut self, b: &saman::Blocking, i: usize) -> Changed {
        if !self.card_choose(i) {
            return Changed::Nothing;
        }
        match self.run_palette(b) {
            Changed::Nothing => self.all_dirty(),
            did => did,
        }
    }

    /// The user chose row I; whether it can run.
    fn card_choose(&mut self, i: usize) -> bool {
        let row = self.palette.rows.get(i).filter(|s| !s.row.off);
        match row.map(|s| s.does.clone()) {
            None | Some(Does::Nothing) => return false,
            Some(Does::Page(page)) => self.card_page(page),
            Some(does) => self.palette.chosen.push(does),
        }
        true
    }

    /// The files came that Enter waited for: the marked row runs.
    pub(crate) fn card_enter(&mut self, b: &saman::Blocking) -> Changed {
        match self.palette.mark {
            Some(i) => self.card_run(b, i),
            None => Changed::Nothing,
        }
    }

    /// A click on the object ARG of the card: a row, or a group.
    pub(crate) fn palette_press(&mut self, id: &str, arg: Option<AnyObj>) -> Changed {
        let Some(o) = arg else {
            return Changed::Nothing;
        };
        let p = &self.palette;
        if id == "palette.group" {
            let at = p.group_objs.iter().position(|g| g.erase() == o);
            if let Some(page) = at.and_then(|i| p.pages.get(i)).copied() {
                self.palette.in_groups = false;
                self.card_page(page);
            }
        } else if let Some(i) = p.rows.iter().position(|s| s.obj.erase() == o) {
            self.card_choose(i);
        }
        self.all_dirty()
    }

    /// What the user chose in the card since the last call is done, as the run loop does after a step: a command runs,
    /// a file opens, a command that asks for a file lights the files. A command that fails is a notice ([`App::run_id`]).
    pub fn run_palette(&mut self, b: &saman::Blocking) -> Changed {
        let mut out = Changed::Nothing;
        // the file the user clicked while a command waited for one: the command runs with its path
        if let Some(file) = self.docs.documents().picked()
            && let Some((id, os)) = self.palette.picking.take()
        {
            let path = self
                .explorer
                .as_ref()
                .and_then(|x| x.row_of(&mut self.engine, file))
                .filter(|f| f.kind == "file")
                .map(|f| f.path);
            if let Some(path) = path {
                out = self.run_id(b, os, &id, json!({ "path": path }));
            }
        }
        for does in std::mem::take(&mut self.palette.chosen) {
            let Some(os) = self.palette.at else {
                continue;
            };
            let mention = self.end_mention();
            let closed = self.palette_close(os);
            let ran = match does {
                Does::Command(id) => {
                    self.palette.ran(&id);
                    self.mark_places(false);
                    self.palette_run(b, os, &id)
                }
                Does::On(id, saw) => {
                    self.palette.ran(id);
                    self.mark_places(false);
                    match self.palette.here.clone() {
                        Some(on) => self.run_here_as_read(b, os, (id, &saw), &on),
                        None => Changed::Nothing,
                    }
                }
                Does::File(path) => match mention {
                    Some(mention) => self.mention_file(mention, &path),
                    None => {
                        let path = path_text::encode(&path);
                        self.run_id(b, os, "file.open", json!({ "path": path }))
                    }
                },
                Does::Line(line) => self.run_id(b, os, "view.goto-line", json!({ "line": line })),
                Does::Kept(id) => self.compare_kept(os, &id),
                Does::Page(_) | Does::Nothing => Changed::Nothing,
            };
            out = if ran == Changed::Nothing { closed } else { ran };
        }
        out
    }

    /// Run the command ID the user chose in the card: with no argument it runs; with a required `path` the files light
    /// and the file clicked is the path (the next [`App::run_palette`]). With no file to click, no pick starts.
    fn palette_run(&mut self, b: &saman::Blocking, os: u64, id: &str) -> Changed {
        // the thing of "Here" can be a tab that does not show: a command for a tab is about that one
        if let Some(on) = self.card_tab(os, id) {
            return self.run_here(b, os, id, &on);
        }
        let needs_path = self
            .registry
            .get(id)
            .is_some_and(|c| c.args.args.iter().any(|a| a.required && a.name == "path"));
        if needs_path {
            return self.start_pick(id, os);
        }
        let args = match id {
            "ui.why" => {
                let at = self.pointer.filter(|(on, _)| *on == os);
                let at = at.map_or_else(Default::default, |(_, at)| self.lp_at(os, at));
                json!({ "x": at.0.0, "y": at.1.0 })
            }
            _ => Value::Null,
        };
        match self.run_id(b, os, id, args) {
            Changed::Nothing => self.all_dirty(),
            changed => changed,
        }
    }

    /// The tab that the command ID of a group is about, when it is not the one that shows in window OS, or when the
    /// command has no other way to know its tab.
    fn card_tab(&mut self, os: u64, id: &str) -> Option<Target> {
        let shown = self.current_tab(os).map(Target::Tab);
        let here = self.palette.here.clone();
        let on = here.filter(|on| matches!(on, Target::Tab(_)));
        let on = on.or_else(|| shown.clone())?;
        let takes = crate::menus::takes_tab(id);
        (takes && (Some(&on) != shown.as_ref() || id == "tab.close")).then_some(on)
    }

    // The pick (the command ID in window OS that waits for a click on a file) has these two writers and no other: the
    // files are lit only between them.

    fn start_pick(&mut self, id: &str, os: u64) -> Changed {
        self.end_pick();
        if self.docs.documents().pick("File").is_empty() {
            self.end_pick();
            // no file is shown to click: the desktop's chooser asks for one
            if id == "file.open" {
                self.choose(os, crate::chooser::Purpose::OpenFile, None);
                return self.all_dirty();
            }
            let why = villa::Error::invalid("No file is shown to click. Open a folder first.");
            return self.command_failed(id, &why);
        }
        self.palette.picking = Some((id.to_owned(), os));
        self.all_dirty()
    }

    /// The pick ends, with whatever it had: by Esc, a click on no lit row, a new command, a change of project, or the
    /// end of its window. True when one was on.
    pub(crate) fn end_pick(&mut self) -> bool {
        self.docs.documents().end_pick();
        self.palette.picking.take().is_some()
    }

    /// The window of the pick that is on.
    pub(crate) fn pick_window(&self) -> Option<u64> {
        self.palette.picking.as_ref().map(|(_, os)| *os)
    }

    /// The files of the card are FILES, each shown from ROOT on, with NOTE under them. They show when the card is filled.
    pub(crate) fn card_files(&mut self, root: Option<&Path>, files: &[PathBuf], note: String) {
        let row = |p: &PathBuf| entry_of(root, p);
        self.palette.entries = files.iter().map(row).collect();
        self.palette.work += files.len() as u64;
        self.palette.note = note;
    }

    /// The rows of the open list MODE are ROWS, with NOTE under them.
    pub(crate) fn palette_entries(&mut self, mode: Mode, rows: Vec<Entry>, note: String) {
        if self.palette.list == mode {
            (self.palette.entries, self.palette.note) = (rows, note);
            self.card_fill();
        }
    }

    /// The commands of the card by name: id and title (a test reads them).
    pub fn palette_rows(&mut self) -> Vec<(String, String)> {
        let all = self.card_commands();
        all.into_iter().map(|c| (c.id, c.title)).collect()
    }

    /// The rows that the card shows: the words of each, whether it can run, and whether it is marked (a test reads them).
    pub fn palette_lines(&self) -> Vec<(String, bool, bool)> {
        let p = &self.palette;
        let rows = p.rows.iter().enumerate();
        let runs = |s: &Shown| !s.row.off && s.does != Does::Nothing;
        rows.map(|(i, s)| (s.row.words.clone(), runs(s), p.mark == Some(i)))
            .collect()
    }

    /// The headings of the rows that the card shows, each with what is said after it (a test reads them).
    pub fn palette_heads(&self) -> Vec<(String, String)> {
        let rows = self.palette.rows.iter();
        rows.filter_map(|s| match &s.row.over {
            page::Over::Title(title, more) => Some((title.clone(), more.clone())),
            page::Over::Nothing | page::Over::Line => None,
        })
        .collect()
    }

    /// The groups of the card, each with whether its rows show (a test reads them).
    pub fn palette_groups(&self) -> Vec<(&'static str, bool)> {
        let on = self.palette.page.group();
        let pages = self.palette.pages.iter();
        pages.map(|p| (p.title(), *p == on)).collect()
    }

    /// What the card shows, in reading order.
    pub fn palette_text(&mut self, os: u64) -> String {
        match self.docs.palette_root(os) {
            Some(root) => {
                let docs = self.docs.documents();
                docs.root(root)
                    .map(|b| docs.text(&mut self.engine, b))
                    .unwrap_or_default()
            }
            None => String::new(),
        }
    }

    /// The card has the commands ROWS (id, title) in place of the registry's, on its page of all: what a test needs to fill
    /// it with 10,000.
    pub fn palette_set_commands(&mut self, rows: Vec<(String, String)>) {
        self.palette.made = Some(rows);
        self.palette.only = true;
        self.card_page(Page::All);
        self.all_dirty();
    }

    /// The card lists FILES in place of the Explorer's (the Explorer's listing needs the hub).
    pub fn palette_set_files(&mut self, files: Vec<PathBuf>) {
        self.palette.only = false;
        self.card_files(None, &files, String::new());
        self.card_page(Page::Recent);
        self.all_dirty();
    }

    /// The rows of the card that were looked at since the editor started (a test counts them).
    pub fn palette_work(&self) -> u64 {
        self.palette.work
    }

    /// The type of the argument a command is waiting for (the files light), while a pick is on.
    pub fn picking(&self) -> Option<String> {
        self.docs.docs().picking().map(str::to_owned)
    }

    /// The tab of a target of the page "Here".
    fn here_of(&mut self, os: u64, on: Option<Target>) -> Option<Target> {
        let tab: Option<TabId> = match &on {
            Some(Target::Text(view, _) | Target::Line(view, ..)) => self.tab_of_view(*view),
            Some(Target::Position | Target::Field(_)) | None => None,
            _ => return on,
        };
        tab.or_else(|| self.current_tab(os)).map(Target::Tab)
    }
}

/// The row of the file P, shown from ROOT on.
fn entry_of(root: Option<&Path>, p: &Path) -> Entry {
    let from = root.and_then(|r| p.strip_prefix(r).ok()).unwrap_or(p);
    let words = |p: &std::ffi::OsStr| p.to_string_lossy().into_owned();
    Entry {
        path: path_text::encode(p),
        name: p.file_name().map_or_else(String::new, words),
        dir: from
            .parent()
            .map_or_else(String::new, |d| words(d.as_os_str())),
        ..Entry::default()
    }
}
