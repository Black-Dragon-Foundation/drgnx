//! The palette and quick open (docs/guide/palette.md): one overlay document over the window, in the commands' mode
//! (`palette.open`: every command the registry lists for the palette) or the files' mode (`palette.quick-open`: the project's
//! files, [`crate::quick`]). The field takes the typed text and keeps the focus; Up and Down move the list's selection (the
//! group of the field and the list is mynd's own rule), Enter runs the selected row, Esc closes. [`Models`] is the one
//! owner of the rows: [`Models::set_commands`] and [`Models::set_files`] are its writers, and what the user chose waits in an
//! outbox that [`crate::frame::App::run_palette`] takes after the step, as the start page's is.
//!
//! With nothing typed the commands are the recent ones first (what ran since the editor started, the newest first), then
//! by name. A query filters natively (`ui.match` in `app/chrome/palette.luau`). A command with a required `path` asks for a
//! file: the palette closes and every visible file lights ([`mynd::Documents::pick`]); the file clicked is the path.

use std::cell::RefCell;
use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use runstav::path_text;
use serde_json::{Value, json};
use tafl::{AnyObj, Engine, Formula, InstanceKey, List, Obj, Origin, Stage};

use crate::frame::{App, Changed};

tafl::model! {
    /// One command the palette lists.
    pub struct Command {
        /// The registry's id.
        pub id: String,
        pub title: String,
        pub doc: String,
        /// The chord that runs it, in the Emacs spelling; empty when it has none.
        pub chord: String,
        /// Its place in the list, as a text that sorts.
        pub place: String,
    }
}

tafl::model! {
    /// One file quick open lists, or one row of another list of files.
    #[derive(Default)]
    pub struct Entry {
        /// The file's path, or the id of a kept text.
        pub path: String,
        /// The icon of the row; empty: the plain file's.
        pub icon: String,
        pub name: String,
        /// What is said of it, after its name (empty: nothing).
        pub detail: String,
        /// The folder that holds it, as the project shows it; for a kept text the time.
        pub dir: String,
        /// Its place in the list, as a text that sorts.
        pub place: String,
        /// It is a line of the file that shows, not a file.
        pub line: bool,
    }
}

tafl::model! {
    /// What the palette document shows.
    pub struct Palette {
        /// `commands`, `files`, `changed` or `kept` ([`Mode`]).
        pub mode: String,
        /// The rows are all there are, which the typed text filters here (the hub's rows are ranked already).
        pub held: bool,
        /// A line under the rows of files (why they are what they are).
        pub note: String,
        /// The key that copies a kept text (empty: it has none).
        pub copy_key: String,
        pub commands: List<Command>,
        pub files: List<Entry>,
    }
}

/// What the palette lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Commands,
    Files,
    /// The files that changed on disk and that no pane shows (`crate::strip`).
    Changed,
    /// The kept texts (`crate::kept`).
    Kept,
}

impl Mode {
    /// The word the document reads.
    fn word(self) -> &'static str {
        match self {
            Mode::Commands => "commands",
            Mode::Files => "files",
            Mode::Changed => "changed",
            Mode::Kept => "kept",
        }
    }
}

bod::command! {
    id: "palette.open",
    title: "Show all commands",
    doc: "Open the palette over the window, with every command it lists. Type to filter, Up and Down to choose, Enter to run, Esc to close.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| Ok(json!({ "palette": "commands" })),
}

bod::command! {
    id: "palette.quick-open",
    title: "Go to file",
    doc: "Open the palette over the window with the project's files. Type part of a name, Enter opens the file in a tab.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| Ok(json!({ "palette": "files" })),
}

/// One command as the palette lists it (a plain value: the model's fields).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub id: String,
    pub title: String,
    pub doc: String,
    pub chord: String,
}

/// ROWS in the palette's order with nothing typed: the commands that ran (RAN, the newest first) first, then the rest by
/// title, with no regard to case.
pub fn order(rows: Vec<Row>, ran: &[String]) -> Vec<Row> {
    let (mut recent, mut rest): (Vec<Row>, Vec<Row>) =
        rows.into_iter().partition(|r| ran.contains(&r.id));
    recent.sort_by_key(|r| ran.iter().position(|c| *c == r.id));
    rest.sort_by_cached_key(|r| r.title.to_lowercase());
    recent.extend(rest);
    recent
}

/// A row's place in the palette's order, as a text that sorts as the number does (`ui.match`'s order field).
fn place(at: usize) -> String {
    format!("{at:08}")
}

/// A stable number for an id: a row keeps its object while its id holds.
fn number(id: &str) -> u64 {
    let mut h = DefaultHasher::new();
    id.hash(&mut h);
    h.finish()
}

impl mynd::Present for Command {
    fn present(ui: &mut mynd::Ui, it: Obj<Self>) {
        use mot::Token as T;
        ui.menu_row(move |ui| {
            ui.icon(|_| mynd::Icon("terminal")).colour(T::Subtle);
            ui.text(move |r| it.title(r));
            ui.spacer();
            // the chord as its cap, for a command that has one
            ui.when(
                move |r| !it.chord(r).is_empty(),
                move |ui| {
                    ui.keycap_of(move |r| it.chord(r));
                },
            );
        })
        .press("palette.run", Some(it.erase()));
    }

    fn commands(c: &mut mynd::Commands<Self>) {
        c.default("palette.run");
    }
}

/// The icon that a row of files names: one of the Explorer's, or a line's.
fn row_icon(name: &str) -> &'static str {
    let mut all = crate::explorer::ICONS.iter().chain(&["list"]);
    all.find(|i| **i == name).copied().unwrap_or("file")
}

impl mynd::Present for Entry {
    fn present(ui: &mut mynd::Ui, it: Obj<Self>) {
        use mot::Token as T;
        ui.menu_row(move |ui| {
            ui.switch(
                move |r| match (it.line(r), it.icon(r)) {
                    (true, _) => "list".to_owned(),
                    (false, icon) if icon.is_empty() => "file".to_owned(),
                    (false, icon) => icon,
                },
                |ui, icon| {
                    let icon = mynd::Icon(row_icon(icon));
                    ui.icon(move |_| icon).colour(T::Subtle);
                },
            );
            ui.text(move |r| it.name(r)).cut();
            ui.when(
                move |r| !it.detail(r).is_empty(),
                move |ui| {
                    ui.text(move |r| it.detail(r))
                        .style(mynd::Style::Subtle)
                        .colour(T::Subtle);
                },
            );
            ui.spacer();
            ui.text(move |r| it.dir(r))
                .style(mynd::Style::Subtle)
                .colour(T::Subtle);
        })
        .press("palette.open-file", Some(it.erase()));
    }

    fn commands(c: &mut mynd::Commands<Self>) {
        c.default("palette.open-file");
    }
}

/// The palette's models and their one writer.
pub struct Models {
    obj: Obj<Palette>,
    commands: List<Command>,
    files: List<Entry>,
    shown_commands: Formula<Vec<(Obj<Command>, Command)>>,
    shown_files: Formula<Vec<(Obj<Entry>, Entry)>>,
    now: Formula<Palette>,
    /// What the user chose since the last [`Models::take_chosen`].
    chosen: Rc<RefCell<Vec<AnyObj>>>,
    /// The commands that ran, the newest first: the last ones of the run before too ([`Models::set_ran`]).
    ran: Vec<String>,
    /// The window the palette is open in.
    pub(crate) at: Option<u64>,
    /// The rows looked at or copied to keep the lists (a test counts the work, not the time).
    work: u64,
    /// The line that quick open's one row goes to, while its field says `:N`.
    line: Option<u64>,
    /// The command waiting for the file the user picks, and the window it was chosen in.
    pub(crate) picking: Option<(String, u64)>,
}

impl Models {
    pub fn new(e: &mut Engine) -> Models {
        let slab = e.slab(InstanceKey {
            doc: "palette".into(),
            path: std::sync::Arc::from(&[][..]),
        });
        let commands = e.list::<Command>();
        let files = e.list::<Entry>();
        let shown_commands = e.formula(slab, Stage::Formula, move |r| {
            let n = commands.len(r);
            commands
                .window(r, 0..n)
                .iter()
                .map(|o| (o, o.get(r)))
                .collect::<Vec<_>>()
        });
        let shown_files = e.formula(slab, Stage::Formula, move |r| {
            let n = files.len(r);
            files
                .window(r, 0..n)
                .iter()
                .map(|o| (o, o.get(r)))
                .collect::<Vec<_>>()
        });
        let obj = e.write(Origin::Model, |w| {
            w.insert(Palette {
                mode: Mode::Commands.word().to_owned(),
                held: false,
                note: String::new(),
                copy_key: String::new(),
                commands,
                files,
            })
        });
        let now = e.formula(slab, Stage::Formula, move |r| obj.get(r));
        Models {
            obj,
            commands,
            files,
            shown_commands,
            shown_files,
            now,
            chosen: Rc::default(),
            ran: Vec::new(),
            at: None,
            work: 0,
            line: None,
            picking: None,
        }
    }

    /// The model the `palette` document is opened on.
    pub fn palette(&self) -> Obj<Palette> {
        self.obj
    }

    /// The presentations and the commands of the rows, in DOCS.
    pub fn install(&self, docs: &mut mynd::Documents) {
        docs.present::<Command>();
        docs.present::<Entry>();
        let out = self.chosen.clone();
        docs.command::<Command>(
            "palette.run",
            move |_w: &mut tafl::Wr, row: Obj<Command>| {
                out.borrow_mut().push(row.erase());
                Ok(())
            },
        );
        let out = self.chosen.clone();
        docs.command::<Entry>(
            "palette.open-file",
            move |_w: &mut tafl::Wr, row: Obj<Entry>| {
                out.borrow_mut().push(row.erase());
                Ok(())
            },
        );
    }

    /// The mode the document shows now.
    pub fn mode(&self, e: &mut Engine) -> Mode {
        let word = e.pull(self.now).mode;
        [Mode::Files, Mode::Changed, Mode::Kept]
            .into_iter()
            .find(|m| m.word() == word)
            .unwrap_or(Mode::Commands)
    }

    /// The mode the document shows (a writer: nothing else sets it).
    fn set_mode(&self, e: &mut Engine, mode: Mode) {
        let obj = self.obj;
        if self.mode(e) != mode {
            e.write(Origin::Model, |w| {
                obj.update(w, |m| m.mode = mode.word().to_owned())
            });
        }
    }

    /// The commands the palette lists are ROWS, in the palette's order ([`order`]); a row keeps its object while its id holds.
    pub fn set_commands(&mut self, e: &mut Engine, mode: Mode, rows: Vec<Row>) {
        self.set_mode(e, mode);
        let want = order(rows, &self.ran);
        let have: Vec<(u64, Obj<Command>)> = e
            .pull(self.shown_commands)
            .into_iter()
            .map(|(o, c)| (number(&c.id), o))
            .collect();
        let list = self.commands;
        let mut looked = 0;
        e.write(Origin::Model, |w| {
            let held: HashMap<u64, Obj<Command>> = have.iter().copied().collect();
            let mut wanted = Vec::with_capacity(want.len());
            for (at, r) in want.iter().enumerate() {
                let n = number(&r.id);
                let row = Command {
                    id: r.id.clone(),
                    title: r.title.clone(),
                    doc: r.doc.clone(),
                    chord: r.chord.clone(),
                    place: place(at),
                };
                looked += 1;
                match held.get(&n) {
                    Some(o) => {
                        o.update(w, |m| *m = row);
                        wanted.push((n, *o));
                    }
                    None => wanted.push((n, w.insert(row))),
                }
            }
            crate::models::order(w, list, &have, &wanted);
        });
        self.work += looked;
    }

    /// The file of the item OBJ of quick open's list.
    pub(crate) fn file_of(&mut self, e: &mut Engine, obj: AnyObj) -> Option<PathBuf> {
        e.pull(self.shown_files)
            .iter()
            .find(|(o, _)| o.erase() == obj)
            .map(|(_, f)| PathBuf::from(path_text::decode(&f.path)))
    }

    /// What the row OBJ of the list of files names: a path, or the id of a kept text.
    pub(crate) fn entry_of(&mut self, e: &mut Engine, obj: Option<AnyObj>) -> Option<String> {
        let obj = obj?;
        let rows = e.pull(self.shown_files);
        let mut rows = rows.into_iter();
        rows.find(|(o, _)| o.erase() == obj).map(|(_, f)| f.path)
    }

    /// KEY copies a kept text.
    pub(crate) fn set_copy_key(&mut self, e: &mut Engine, key: String) {
        let obj = self.obj;
        e.write(Origin::Model, |w| obj.update(w, |m| m.copy_key = key));
    }

    /// The files quick open lists are FILES (paths), in the order given, each shown from ROOT on; HELD and NOTE are what
    /// the card says about them.
    pub fn set_files(
        &mut self,
        e: &mut Engine,
        root: Option<&Path>,
        files: &[PathBuf],
        held: bool,
        note: String,
    ) {
        let row = |p: &PathBuf| {
            let from = root.and_then(|r| p.strip_prefix(r).ok()).unwrap_or(p);
            Entry {
                path: path_text::encode(p),
                name: p
                    .file_name()
                    .map_or_else(String::new, |n| n.to_string_lossy().into_owned()),
                dir: from
                    .parent()
                    .map_or_else(String::new, |d| d.to_string_lossy().into_owned()),
                ..Entry::default()
            }
        };
        let rows = files.iter().map(row).collect();
        self.set_entries(e, Mode::Files, rows, held, note);
    }

    /// The rows of files in MODE are ROWS, in the order given; a row keeps its object while what it names is there.
    pub(crate) fn set_entries(
        &mut self,
        e: &mut Engine,
        mode: Mode,
        rows: Vec<Entry>,
        held: bool,
        note: String,
    ) {
        self.set_mode(e, mode);
        self.line = None;
        let obj = self.obj;
        e.write(Origin::Model, |w| {
            obj.update(w, |m| {
                m.held = held;
                m.note = note;
            })
        });
        let have: Vec<(u64, Obj<Entry>)> = e
            .pull(self.shown_files)
            .into_iter()
            .map(|(o, f)| (number(&f.path), o))
            .collect();
        let list = self.files;
        self.work += rows.len() as u64;
        e.write(Origin::Model, |w| {
            let by_path: HashMap<u64, Obj<Entry>> = have.iter().copied().collect();
            let mut wanted = Vec::with_capacity(rows.len());
            for (at, row) in rows.into_iter().enumerate() {
                let n = number(&row.path);
                let row = Entry {
                    place: place(at),
                    ..row
                };
                match by_path.get(&n) {
                    Some(o) => {
                        o.update(w, |m| *m = row);
                        wanted.push((n, *o));
                    }
                    None => wanted.push((n, w.insert(row))),
                }
            }
            crate::models::order(w, list, &have, &wanted);
        });
    }

    /// The commands listed now, in order: id and title.
    pub fn rows(&self, e: &mut Engine) -> Vec<(String, String)> {
        e.pull(self.shown_commands)
            .into_iter()
            .map(|(_, c)| (c.id, c.title))
            .collect()
    }

    /// COMMAND ran: it is the first of the recent ones.
    pub fn ran(&mut self, command: &str) {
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

    /// Quick open's list for a field that says `:`: one row that goes to line LINE, or no row and what to type.
    pub(crate) fn set_line(&mut self, e: &mut Engine, line: Option<u64>) {
        let rows: Vec<PathBuf> = line
            .map(|n| PathBuf::from(format!("Go to line {n}")))
            .into_iter()
            .collect();
        let note = match line {
            Some(_) => String::new(),
            None => "Type the number of a line.".to_owned(),
        };
        self.set_files(e, None, &rows, false, note);
        self.line = line;
        let shown = e.pull(self.shown_files);
        e.write(Origin::Model, |w| {
            for (o, _) in shown {
                o.update(w, |m| m.line = true);
            }
        });
    }

    /// The rows the user chose since the last call: a command's id, or a file's path, each with which it is.
    pub fn take_chosen(&mut self, e: &mut Engine) -> Vec<Chosen> {
        let asked = std::mem::take(&mut *self.chosen.borrow_mut());
        if asked.is_empty() {
            return Vec::new();
        }
        let commands = e.pull(self.shown_commands);
        let files = e.pull(self.shown_files);
        let kept = self.mode(e) == Mode::Kept;
        self.work += (commands.len() + files.len()) as u64;
        asked
            .into_iter()
            .filter_map(|a| {
                commands
                    .iter()
                    .find(|(o, _)| o.erase() == a)
                    .map(|(_, c)| Chosen::Command(c.id.clone()))
                    .or_else(|| {
                        files
                            .iter()
                            .find(|(o, _)| o.erase() == a)
                            .map(|(_, f)| match self.line {
                                Some(line) => Chosen::Line(line),
                                None if kept => Chosen::Kept(f.path.clone()),
                                None => Chosen::File(PathBuf::from(path_text::decode(&f.path))),
                            })
                    })
            })
            .collect()
    }
}

/// What the user chose in the palette.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Chosen {
    Command(String),
    File(PathBuf),
    Line(u64),
    /// The kept text with this id.
    Kept(String),
}

impl App {
    /// The palette's mode while it is open over window OS.
    pub fn palette_mode(&mut self, os: u64) -> Option<Mode> {
        if self.palette.at == Some(os) {
            Some(self.palette.mode(&mut self.engine))
        } else {
            None
        }
    }

    /// The palette opens over window OS in MODE (it changes mode when it is open): its rows are made now, and its field takes
    /// the focus at the next frame.
    pub fn palette_open(&mut self, os: u64, mode: Mode) -> Changed {
        if self.palette_mode(os) == Some(mode) {
            return Changed::Nothing;
        }
        if let Some(was) = self.palette.at
            && was != os
        {
            self.docs.close_palette(&mut self.engine, was);
            self.palette.at = None;
        }
        self.close_small(os);
        self.end_mention();
        self.close_projects(os);
        // one thing at a time lies over a window
        if self.docs.drawer_root(os).is_some() {
            self.close_agents_drawer(os);
        }
        match mode {
            Mode::Commands => {
                let rows = self.palette_command_rows();
                self.palette.set_commands(&mut self.engine, mode, rows);
            }
            Mode::Files => {
                let listing = "Listing the files\u{2026}".to_owned();
                self.palette
                    .set_files(&mut self.engine, None, &[], false, listing);
            }
            Mode::Changed => {
                let rows = self.changed_rows();
                self.palette
                    .set_entries(&mut self.engine, mode, rows, true, String::new());
            }
            Mode::Kept => {
                let copy = self.chord_of("edit.copy");
                self.palette.set_copy_key(&mut self.engine, copy);
                let reading = "Reading the kept texts\u{2026}".to_owned();
                self.palette
                    .set_entries(&mut self.engine, mode, Vec::new(), true, reading);
            }
        }
        // a new card, or another list in it, starts with no text and no selection
        if self.palette.at == Some(os) {
            self.palette_clear_field(os);
        }
        self.quick.new_card();
        self.docs.documents().forget_selection("palette");
        if self.palette.at != Some(os) {
            let size = self.palette_area(os);
            let obj = self.palette.palette();
            if let Err(e) = self.docs.open_palette(&mut self.engine, os, obj, size) {
                tracing::warn!("the palette could not be opened: {e}");
                return Changed::Nothing;
            }
        }
        self.palette.at = Some(os);
        // the field is there from now, not from the next frame: a caller may write in it
        self.docs.documents().sync(&mut self.engine);
        self.quick_sync();
        // the title row's field says that it is open
        self.sync_chrome();
        self.all_dirty()
    }

    /// The palette closes (when it is open over window OS).
    pub fn palette_close(&mut self, os: u64) -> Changed {
        if self.palette.at != Some(os) {
            return Changed::Nothing;
        }
        self.docs.close_palette(&mut self.engine, os);
        self.docs.documents().forget_selection("palette");
        self.palette.at = None;
        self.end_mention();
        self.quick.new_card();
        self.sync_chrome();
        self.all_dirty()
    }

    /// Where the palette sits in window OS (logical px): centred under the title row.
    pub(crate) fn palette_area(&self, os: u64) -> (f32, f32) {
        self.windows
            .get(&os)
            .map_or((1024.0, 768.0), |w| (w.size.0 as f32, w.size.1 as f32))
    }

    /// The registry's commands for the user ([`bod::Exposure::Palette`]: those for agents are not the palette's), with
    /// their chords.
    fn palette_command_rows(&self) -> Vec<Row> {
        self.registry
            .palette()
            .into_iter()
            .filter(|c| c.exposure == bod::Exposure::Palette)
            .map(|c| Row {
                id: c.id.0.clone(),
                title: c.title.clone(),
                doc: c.doc.clone(),
                chord: self.chord_of(&c.id.0),
            })
            .collect()
    }

    /// What the field of the open palette says: the one copy of the typed text (empty when no palette is open).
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

    /// The field of window OS's palette says nothing again.
    fn palette_clear_field(&mut self, os: u64) {
        self.palette_set_field(os, "");
    }

    /// The field of window OS's palette says TEXT.
    pub(crate) fn palette_set_field(&mut self, os: u64, text: &str) {
        let Some(instance) = self.docs.palette_root(os) else {
            return;
        };
        let docs = self.docs.documents();
        if let Some(root) = docs.root(instance) {
            docs.set_input_text(&mut self.engine, root, text);
        }
    }

    /// A key may have changed the field's text (it was BEFORE): the first row is the one Enter runs again, and quick open
    /// looks for the new text.
    pub(crate) fn palette_typed(&mut self, before: &str) {
        if self.palette.at.is_none() || self.palette_query() == before {
            return;
        }
        self.quick.enter = false;
        self.docs.documents().forget_selection("palette");
        self.quick_sync();
    }

    /// Enter in window OS's quick open for a text the rows do not answer yet: it waits for the answer. Whether it did.
    pub(crate) fn quick_waits(&mut self, os: u64) -> bool {
        let query = self.palette_query();
        let root = self.project.as_ref().map(|p| p.root());
        // a line's row is made at once: nothing is waited for
        let fresh = query.starts_with(':') || self.quick.fresh(root, &query);
        let waits = self.palette_mode(os) == Some(Mode::Files) && !fresh;
        self.quick.enter = waits;
        waits
    }

    /// The commands the palette lists now, in order: id and title (a test reads them).
    pub fn palette_rows(&mut self) -> Vec<(String, String)> {
        self.palette.rows(&mut self.engine)
    }

    /// What the palette document shows, in reading order.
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

    /// The palette lists ROWS (id, title, doc) in place of the registry's: what a test needs to fill it with 10,000.
    pub fn palette_set_commands(&mut self, rows: Vec<(String, String, String)>) {
        let rows = rows
            .into_iter()
            .map(|(id, title, doc)| Row {
                id,
                title,
                doc,
                chord: String::new(),
            })
            .collect();
        self.palette
            .set_commands(&mut self.engine, Mode::Commands, rows);
        self.all_dirty();
    }

    /// Quick open lists FILES in place of the Explorer's (the Explorer's listing needs the hub).
    pub fn palette_set_files(&mut self, files: Vec<PathBuf>) {
        self.palette
            .set_files(&mut self.engine, None, &files, true, String::new());
        self.all_dirty();
    }

    /// The rows of the palette that were looked at or copied since the editor started (a test counts them).
    pub fn palette_work(&self) -> u64 {
        self.palette.work
    }

    /// The type of the argument a command is waiting for (the files light), while a pick is on.
    pub fn picking(&self) -> Option<String> {
        self.docs.docs().picking().map(str::to_owned)
    }

    /// A click on a row of the palette: the typed command of the row runs (it says what was chosen).
    pub(crate) fn palette_press(&mut self, id: &str, arg: Option<AnyObj>) -> Changed {
        if let Some(row) = arg
            && let Err(e) = self.docs.documents().run(
                &mut self.engine,
                &bod::CommandId::from(id),
                &[row],
                Origin::User,
            )
        {
            tracing::warn!("`{id}` was refused: {e}");
        }
        Changed::Nothing
    }

    /// What the user chose in the palette since the last call is done, as the run loop does after a step: a command runs,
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
        for chosen in self.palette.take_chosen(&mut self.engine) {
            let Some(os) = self.palette.at else {
                continue;
            };
            let mention = self.end_mention();
            let closed = self.palette_close(os);
            let ran = match chosen {
                Chosen::Command(id) => {
                    self.palette.ran(&id);
                    self.mark_places(false);
                    self.palette_run(b, os, &id)
                }
                Chosen::File(path) => match mention {
                    Some(mention) => self.mention_file(mention, &path),
                    None => {
                        let path = path_text::encode(&path);
                        self.run_id(b, os, "file.open", json!({ "path": path }))
                    }
                },
                Chosen::Line(line) => self.run_id(b, os, "view.goto-line", json!({ "line": line })),
                Chosen::Kept(id) => self.compare_kept(os, &id),
            };
            out = if ran == Changed::Nothing { closed } else { ran };
        }
        out
    }

    /// Run the command ID the user chose in the palette: with no argument it runs; with a required `path` the files light
    /// and the file clicked is the path (the next [`App::run_palette`]). With no file to click, no pick starts.
    fn palette_run(&mut self, b: &saman::Blocking, os: u64, id: &str) -> Changed {
        let needs_path = self
            .registry
            .get(id)
            .is_some_and(|c| c.args.args.iter().any(|a| a.required && a.name == "path"));
        if needs_path {
            return self.start_pick(id, os);
        }
        match self.run_id(b, os, id, Value::Null) {
            Changed::Nothing => self.all_dirty(),
            changed => changed,
        }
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
}
