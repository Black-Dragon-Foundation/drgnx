//! The Explorer: the project's folders as one windowed list of [`File`] rows (docs/develop/ui.md, "The Explorer").
//!
//! The listing of a folder is the hub's (`explorer/list`: names, folder or not, git mark, and a watch); this module holds
//! what the editor shows of it. [`Explorer`] is the one owner: its `listed` map is each shown or kept folder's last
//! answer, its `open` set the folders the user opened, and [`Explorer::sync`] the one writer of the `List<File>` a
//! document reads. Nothing here waits: what the hub must be asked comes out as [`Want`]s (the app sends them,
//! [`fetch`]), and what it answered goes back in ([`Explorer::listed`]).
//!
//! **Freshness.** A listing is kept only while the hub watches its folder (`explorer/list` with `watch`), and the hub
//! tells every change of a watched folder on the bus store `explorer` ([`follow`]): the folder is then listed again, and
//! the old listing shows until the new one comes (never a blank row). A closed folder stays listed and watched, up to
//! [`KEPT`] of them, so opening it again reads nothing; the oldest one past that is dropped and its watch ended.
//!
//! **The states of a folder** are one type ([`Listed`]): loading, ready (entries, and how many the folder holds) or
//! failed with the hub's reason. Each shows in place, as a row under the folder (`an_empty_folder_says_so`,
//! `a_folder_that_cannot_be_read_shows_why_in_place`).
//!
//! **Commands.** A click runs the type's default command on the row's object: a folder's `file.preview` opens or closes
//! it, a file's raises an intent for the viewer. The typed commands only write what was asked to an outbox
//! ([`Explorer::pump`] reads it): a rename, a move or a reveal is a change of the disk, which the app does, never a
//! model's transaction.

use crate::frame::{App, Changed};
use crate::link::{Link, Msg};
use crate::views::Head;
use kvardi::Lp;
use runstav::methods::explorer::{Head as Branch, ListAnswer, Mark};
use runstav::path_text;
use serde_json::json;
use skra::places;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;
use straumr::Delivery;
use tafl::{AnyObj, Engine, Formula, InstanceKey, List, Obj, Origin, Stage, State};

/// How many closed folders stay listed (and watched) beyond the ones shown.
pub const KEPT: usize = 64;

/// How many entries of a folder one listing asks for: a folder with more shows its first ones and a row that says so.
pub const WINDOW: u32 = 5_000;

/// How long the hub has to answer a listing.
pub(crate) const DEADLINE: Duration = Duration::from_secs(30);

tafl::model! {
    /// One row of the Explorer: a file, a folder (a joined chain of single folders is one row, named `src/app`) or a
    /// note that says the state of the folder above it.
    pub struct File {
        /// What makes the row the same row after a listing again.
        pub id: u64,
        /// The file's or folder's path (a joined row's last folder; a note's folder with `#note`).
        pub path: String,
        /// The name as shown.
        pub name: String,
        pub depth: u32,
        /// `file`, `folder` or `note`.
        pub kind: String,
        /// A folder that is open.
        pub open: bool,
        /// A closed folder that holds the active file: it has the soft mark.
        pub holds_open: bool,
        /// The git mark's name (`modified`, …), or none.
        pub git: String,
        /// The row's end slots, drawn empty until their source exists (each has an owner in the plan's Task 19 owed rows):
        /// the agents in the folder (`C R +4`), the error count, and the age of the git letter.
        pub agents: String,
        pub errors: u32,
        pub git_age: String,
        /// For a note: `info`, `warn` or `error`, which the row's icon and colour follow; empty for a file or folder.
        pub tone: String,
        /// For a skeleton row: the width of its bar, logical px.
        pub bar: u32,
        /// The hub is away: what the row says of git may be out of date, so its marks are weaker.
        pub stale: bool,
        /// The file's text is not saved; for a closed folder, the text of a file in it.
        pub unsaved: bool,
        /// The file is not on the disk any more, and a tab still has its text: the name is crossed out.
        pub gone: bool,
    }
}

/// The path that the text of a row, or of the hub, stands for ([`path_text`]).
pub(crate) fn path_of(text: &str) -> PathBuf {
    PathBuf::from(path_text::decode(text))
}

impl File {
    fn row(kind: &str, path: &Path, name: String, depth: u32) -> File {
        let path = path_text::encode(path);
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (kind, &path).hash(&mut h);
        File {
            id: h.finish(),
            path,
            name,
            depth,
            kind: kind.to_owned(),
            open: false,
            holds_open: false,
            git: String::new(),
            agents: String::new(),
            errors: 0,
            git_age: String::new(),
            tone: String::new(),
            bar: 0,
            stale: false,
            unsaved: false,
            gone: false,
        }
    }

    /// The row's end column: the agents, the error count, the git letter and its age, each after the name in this order.
    /// An empty slot adds nothing, so a row without a source's data is the row it was.
    fn end(&self) -> String {
        let mut end = String::new();
        if !self.agents.is_empty() {
            end.push_str(&format!("  {}", self.agents));
        }
        if self.errors > 0 {
            end.push_str(&format!("  !{}", self.errors));
        }
        end.push_str(mark_letter(&self.git));
        if !self.git_age.is_empty() && !self.git.is_empty() {
            end.push_str(&format!(" {}", self.git_age));
        }
        end
    }

    /// The row's text: indent, chevron, name, end column.
    pub fn line(&self) -> String {
        let indent = "  ".repeat(self.depth as usize);
        match self.kind.as_str() {
            "folder" => format!(
                "{indent}{} {}{}",
                if self.open { "v" } else { ">" },
                self.name,
                self.end()
            ),
            "empty" => format!("{indent}  This folder is empty. {}", self.name),
            "note" | "skeleton" | "more" => format!("{indent}  {}", self.name),
            _ => format!("{indent}  {}{}", self.name, self.end()),
        }
    }
}

fn mark_letter(git: &str) -> &'static str {
    match git {
        "modified" => "  M",
        "added" => "  A",
        "untracked" => "  U",
        "deleted" => "  D",
        "renamed" => "  R",
        "conflict" => "  C",
        _ => "",
    }
}

fn mark_name(m: Mark) -> &'static str {
    match m {
        Mark::Ignored => "ignored",
        Mark::Untracked => "untracked",
        Mark::Added => "added",
        Mark::Renamed => "renamed",
        Mark::Modified => "modified",
        Mark::Deleted => "deleted",
        Mark::Conflict => "conflict",
    }
}

/// The icons a row draws (Lucide, the look's set): `tests::the_icons_of_a_row_are_in_the_look_set` holds each to the set.
pub const ICONS: [&str; 10] = [
    "chevron-down",
    "chevron-right",
    "folder",
    "folder-open",
    "file",
    "file-code",
    "file-text",
    "info",
    "circle-alert",
    "lock",
];

/// The icon of a file by its name's end.
pub(crate) fn file_icon(name: &str) -> &'static str {
    match name.rsplit('.').next() {
        Some("rs" | "luau" | "lua" | "zig" | "c" | "h" | "py" | "js" | "ts" | "sh") => "file-code",
        Some("md" | "toml" | "txt" | "log" | "json" | "yaml" | "yml") => "file-text",
        _ => "file",
    }
}

/// A git mark at the row's end: 12 px wide, centred, in the code font (the look's `.gm`); STALE: weaker.
fn mark(ui: &mut mynd::Ui, text: &'static str, tone: mot::Token, stale: bool) {
    let mut row = ui.row(move |ui| {
        ui.spacer();
        ui.label(text).style(mynd::Style::Mark).colour(tone);
        ui.spacer();
    });
    row.width(Lp(mynd::kit::size::GIT_MARK));
    if stale {
        row.stale();
    }
}

/// A git letter after a file's name, in the colour of its meaning (`window-dark.html`'s `gm` letters).
fn letter(
    ui: &mut mynd::Ui,
    f: Obj<File>,
    marks: &'static [&'static str],
    text: &'static str,
    tone: mot::Token,
    stale: bool,
) {
    ui.when(
        move |r| {
            let f = f.get(r);
            f.kind != "folder" && marks.contains(&f.git.as_str())
        },
        move |ui| mark(ui, text, tone, stale),
    );
}

/// A dot of SIDE px in TONE, filled, or a ring (RING).
fn dot(ui: &mut mynd::Ui, side: f32, tone: mot::Token, ring: bool) {
    let mut dot = ui.row(|_| {});
    dot.width(Lp(side))
        .height(Lp(side))
        .round(mot::Token::RChip);
    if ring {
        dot.ring(tone).ring_width(1.5);
    } else {
        dot.fill(tone);
    }
}

/// The mark of a folder that holds changes, in the column of the git letters; STALE: weaker.
fn folder_mark(ui: &mut mynd::Ui, stale: bool) {
    use mynd::kit::size;
    let mut row = ui.row(|ui| {
        ui.spacer();
        dot(ui, size::GIT_DOT, mot::Token::Warn, false);
        ui.spacer();
    });
    row.centre().width(Lp(size::GIT_MARK));
    if stale {
        row.stale();
    }
}
fn refused(ui: &mut mynd::Ui, f: Obj<File>) {
    use mynd::kit::{Tone, size};
    ui.row(move |ui| {
        ui.tree_lead(move |r| f.get(r).depth, |_| 0);
        ui.switch(
            move |r| f.get(r).name.to_ascii_lowercase().contains("denied"),
            move |ui, denied| {
                let icon = if *denied { "lock" } else { "circle-alert" };
                ui.notice_with(
                    icon,
                    Tone::Error,
                    move |r| f.get(r).name,
                    move |ui| {
                        ui.button("file.copy-path", f);
                    },
                )
                .width(mynd::Size::Fill(1.0));
            },
        );
    })
    .pad(mynd::Pad::xy(size::TREE_PAD, size::S1))
    .gap(Lp(size::TREE_GAP));
}

/// The row of one entry, one line; DIM for one that git ignores, HOLDS for a closed folder that holds the active file,
/// STALE for marks that may be out of date.
fn tree_row(ui: &mut mynd::Ui, f: Obj<File>, (dim, holds): (bool, bool), entry: bool, stale: bool) {
    use mot::Token as T;
    let mut row = ui.tree_row(move |ui| {
        ui.tree_lead(
            move |r| f.get(r).depth,
            move |r| {
                let f = f.get(r);
                match (f.kind.as_str(), f.open) {
                    ("folder", true) => 2,
                    ("folder", false) => 1,
                    _ => 0,
                }
            },
        );
        ui.when(
            move |r| f.get(r).kind == "note",
            move |ui| {
                ui.icon(|_| mynd::Icon("info")).colour(T::Subtle);
                ui.text(move |r| f.get(r).name)
                    .style(mynd::Style::Muted)
                    .cut();
            },
        );
        // the first listing: bars where the rows will be (nothing moves while nothing changes)
        ui.when(
            move |r| f.get(r).kind == "skeleton",
            move |ui| {
                ui.row(|_| {})
                    .width(Lp(16.0))
                    .height(Lp(9.0))
                    .fill(T::Hover)
                    .round(T::RBtn);
                for w in [92u32, 120, 74] {
                    ui.when(
                        move |r| f.get(r).bar == w,
                        move |ui| {
                            ui.row(|_| {})
                                .width(Lp(w as f32))
                                .height(Lp(9.0))
                                .fill(T::Hover)
                                .round(T::RBtn);
                        },
                    );
                }
            },
        );
        // a folder with more entries than its window: the count, and the way to see them all
        ui.when(
            move |r| f.get(r).kind == "more",
            move |ui| {
                ui.icon(|_| mynd::Icon("info")).colour(T::Subtle);
                // cut, so that the button keeps its room
                ui.text(move |r| f.get(r).name)
                    .style(mynd::Style::Muted)
                    .cut();
                ui.when(
                    move |r| f.get(r).tone != "whole",
                    move |ui| {
                        ui.button("file.show-all", f);
                    },
                );
            },
        );
        ui.when(
            move |r| is_entry(&f.get(r).kind),
            move |ui| {
                ui.icon(move |r| {
                    let f = f.get(r);
                    mynd::Icon(match (f.kind.as_str(), f.open) {
                        ("folder", true) => "folder-open",
                        ("folder", false) => "folder",
                        _ => file_icon(&f.name),
                    })
                })
                .colour(T::Subtle);
                // as the name on its tab
                ui.switch(
                    move |r| f.get(r).gone,
                    move |ui, gone| {
                        let mut name = ui.text(move |r| f.get(r).name);
                        name.cut();
                        if *gone {
                            name.struck();
                        }
                    },
                );
            },
        );
        ui.spacer();
        ui.text(move |r| f.get(r).agents).colour(T::Accent);
        ui.when(
            move |r| f.get(r).errors > 0,
            move |ui| {
                ui.text(move |r| format!("{}", f.get(r).errors))
                    .colour(T::Error);
            },
        );
        // a text that is not saved, before the git mark: 1 a dot for a file, 2 a ring for a closed folder that holds one
        ui.switch(
            move |r| {
                let f = f.get(r);
                match (f.unsaved, f.kind == "folder") {
                    (false, _) => 0u8,
                    (true, false) => 1,
                    (true, true) => 2,
                }
            },
            |ui, key| {
                if *key != 0 {
                    dot(ui, mynd::kit::size::DOT, T::Muted, *key == 2);
                }
            },
        );
        // a folder that holds changes has a dot; a file has its letter. What git ignores holds none.
        ui.when(
            move |r| {
                let f = f.get(r);
                f.kind == "folder" && !matches!(f.git.as_str(), "" | "ignored")
            },
            move |ui| folder_mark(ui, stale),
        );
        letter(ui, f, &["modified"], "M", T::Warn, stale);
        letter(ui, f, &["added"], "A", T::Ok, stale);
        letter(ui, f, &["untracked"], "U", T::Ok, stale);
        letter(ui, f, &["deleted"], "D", T::Error, stale);
        letter(ui, f, &["conflict"], "C", T::Error, stale);
        letter(ui, f, &["renamed"], "R", T::Info, stale);
        ui.text(move |r| f.get(r).git_age).style(mynd::Style::Small);
    });
    // a click on the row runs the type's default command (the app takes it: `App::press`)
    if entry {
        row.press("file.preview", Some(f.erase()));
    }
    // a soft mark with no ring: weaker than a selected row
    if holds {
        row.fill(T::SelHolds).round(T::RBtn);
    }
    // a file git ignores is there, but not the project's
    if dim {
        row.dim();
    }
}

/// A row of a file or a folder.
fn is_entry(kind: &str) -> bool {
    kind == "folder" || kind == "file"
}

impl mynd::Present for File {
    /// A tree row of the kit: indent, chevron column, icon, name, then the end column (agents, error count, git letter,
    /// its age); a note is an icon and a sentence in the tone of its state. An empty project folder is the kit's empty
    /// state instead.
    fn present(ui: &mut mynd::Ui, f: Obj<Self>) {
        // the shape of the row, and on top of it whether its marks are stale
        const STALE: u8 = 8;
        ui.switch(
            move |r| {
                let f = f.get(r);
                let shape = match (f.kind.as_str(), f.tone.as_str()) {
                    ("empty", _) => 1u8,
                    ("note", "error") => 2,
                    ("folder", _) if f.holds_open && f.git == "ignored" => 6,
                    ("folder", _) if f.holds_open => 5,
                    ("file" | "folder", _) if f.git == "ignored" => 3,
                    ("file" | "folder", _) => 0,
                    // a note, a "more" row, a loading bar: a click on it does nothing
                    _ => 4,
                };
                shape | if f.stale { STALE } else { 0 }
            },
            move |ui, state| match *state & !STALE {
                1 => {
                    ui.empty_state(
                        "folder-open",
                        "This folder is empty",
                        move |r| f.get(r).name,
                        move |ui| {
                            ui.button("file.new", f).primary();
                            ui.button("file.open-folder", f);
                        },
                    );
                }
                2 => refused(ui, f),
                shape => {
                    let dim_holds = (shape == 3 || shape == 6, shape >= 5);
                    tree_row(ui, f, dim_holds, shape != 4, *state & STALE != 0);
                }
            },
        );
    }
    fn commands(c: &mut mynd::Commands<Self>) {
        c.default("file.preview")
            .add("file.open")
            .add("file.reveal")
            .add("file.rename")
            .add("file.copy-path");
    }
}

/// One entry of a listed folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub name: String,
    pub folder: bool,
    pub git: String,
}

/// What the editor knows of a folder: the one state type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Listed {
    /// Asked, no answer yet.
    Loading,
    /// The window of entries, and how many the folder holds in all.
    Ready { entries: Vec<Item>, total: u32 },
    /// The hub could not read it, and said why.
    Failed(String),
}

/// What the hub must be asked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Want {
    /// List the folder and watch it.
    List(PathBuf),
    /// Stop watching the folder.
    Unwatch(PathBuf),
}

/// The hub's answer to a [`Want::List`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Told {
    pub dir: PathBuf,
    /// The number of the request this answers ([`Explorer::number`]).
    pub ask: u64,
    pub result: Result<(Vec<Item>, u32), String>,
    /// The branch of the repository that holds the folder, when it is in one that the hub has read.
    pub branch: Option<Branch>,
}

/// What a command asked of the app, once the Explorer has taken the ones that are its own (opening and closing).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Intent {
    /// Show the file in the preview tab.
    Preview(PathBuf),
    /// Open the file in a tab of its own and focus it.
    Open(PathBuf),
    Reveal(PathBuf),
    Rename(PathBuf),
    CopyPath(PathBuf),
    /// Move the file or folder FROM into the folder INTO.
    Move {
        from: PathBuf,
        into: PathBuf,
    },
    /// Make a new file in the folder DIR.
    New(PathBuf),
    /// Choose a folder to open as the project.
    OpenFolder,
}

/// What a typed command wrote to the outbox: the objects it ran on.
enum Raised {
    Preview(AnyObj),
    Open(AnyObj),
    Reveal(AnyObj),
    Rename(AnyObj),
    CopyPath(AnyObj),
    Move(AnyObj, AnyObj),
}

type Shown = Vec<(Obj<File>, File)>;

/// The Explorer of one project.
pub struct Explorer {
    root: PathBuf,
    /// The open folders (the root always).
    open: BTreeSet<PathBuf>,
    /// The closed folders still listed and watched, the oldest first.
    kept: VecDeque<PathBuf>,
    listed: BTreeMap<PathBuf, Listed>,
    wants: Vec<Want>,
    /// The number of the last listing asked for each folder, and the last number given: an older answer is not the
    /// folder's state any more.
    asked: BTreeMap<PathBuf, u64>,
    /// The connection that the listings and their watches belong to, by its number (`erindi::Hub::connection`).
    connection: u64,
    asks: u64,
    outbox: Rc<RefCell<Vec<Raised>>>,
    list: List<File>,
    shown: Formula<Shown>,
    slab: tafl::SlabId,
    /// The head of the card: what the chips, the filter field and the hub-away note show.
    head: Obj<Head>,
    head_now: Formula<Head>,
    /// The filter field's text (the field edits it: it is the one copy), whether the field shows, and the "Changed"
    /// chip.
    query: State<String>,
    filtering: bool,
    changed_only: bool,
    /// The folders the user asked to see whole, past the first window.
    all: BTreeSet<PathBuf>,
    /// The folders the user closed while the rows are narrowed (the narrowing opens the others).
    shut: BTreeSet<PathBuf>,
    /// The file whose row each window marked last, so that a later choice of the user stays.
    marked: HashMap<u64, PathBuf>,
    /// The closed folders that hold an active file, one for each window that has such a file.
    holds: BTreeSet<PathBuf>,
    /// The files whose text is not saved, and the ones that are gone from the disk while a tab has their text, as the app
    /// says them ([`Explorer::set_marks`]).
    unsaved: BTreeSet<PathBuf>,
    gone: BTreeSet<PathBuf>,
    /// Why the hub is away ([`crate::views::away_text`]); empty when it is not.
    away: String,
    /// The folder of the project does not open: what the card says in place of the rows, a title and words.
    folder_gone: Option<(String, String)>,
    /// By the window: what the Explorer had there when it was left. It waits until each folder that was open is listed, so
    /// the rows come one time, at their place.
    back: BTreeMap<u64, places::Explorer>,
    /// The windows whose selected row came back with it: the file that shows does not take the selection.
    placed: BTreeSet<u64>,
    /// The rows built since the Explorer was made (a test counts them).
    work: std::cell::Cell<u64>,
}

impl Explorer {
    /// The Explorer of ROOT: the root is open and asked for.
    pub fn new(e: &mut Engine, root: PathBuf) -> Explorer {
        let slab = e.slab(InstanceKey {
            doc: "explorer".into(),
            path: Arc::from(&[][..]),
        });
        let list = e.list::<File>();
        let shown = e.formula(slab, Stage::Formula, move |r| {
            let n = list.len(r);
            list.window(r, 0..n)
                .iter()
                .map(|o| (o, o.get(r)))
                .collect::<Shown>()
        });
        let title = root
            .file_name()
            .map_or_else(|| root.to_string_lossy(), |n| n.to_string_lossy())
            .into_owned();
        let head = e.write(Origin::Model, |w| {
            w.insert(Head {
                title,
                listing: true,
                away: String::new(),
                changed_on: false,
                filtering: false,
                found: 0,
                of: 0,
                none: String::new(),
                gone: String::new(),
                gone_words: String::new(),
            })
        });
        let head_now = e.formula(slab, Stage::Formula, move |r| head.get(r));
        let query = e.durable(slab, String::new());
        let mut me = Explorer {
            head,
            head_now,
            query,
            filtering: false,
            changed_only: false,
            work: std::cell::Cell::new(0),
            all: BTreeSet::new(),
            shut: BTreeSet::new(),
            marked: HashMap::new(),
            holds: BTreeSet::new(),
            unsaved: BTreeSet::new(),
            gone: BTreeSet::new(),
            away: String::new(),
            folder_gone: None,
            back: BTreeMap::new(),
            placed: BTreeSet::new(),
            root: root.clone(),
            open: BTreeSet::from([root.clone()]),
            kept: VecDeque::new(),
            listed: BTreeMap::new(),
            wants: Vec::new(),
            asked: BTreeMap::new(),
            connection: 0,
            asks: 0,
            outbox: Rc::default(),
            list,
            shown,
            slab,
        };
        me.listed.insert(root.clone(), Listed::Loading);
        me.wants.push(Want::List(root));
        me
    }

    /// The Explorer ends: its objects go.
    pub fn close(self, e: &mut Engine) {
        e.drop_slab(self.slab);
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The end of every watch, to ask the hub (the project is another one now).
    fn unwatch_all(&mut self) -> Vec<(Want, u64)> {
        self.listed
            .keys()
            .map(|d| (Want::Unwatch(d.clone()), 0))
            .collect()
    }

    /// The list a document shows.
    pub fn rows(&self) -> List<File> {
        self.list
    }

    /// The arguments of the `explorer` document: the head, then the rows.
    pub fn args(&self) -> mynd::Args {
        mynd::Args::new().with_obj(self.head).with_list(self.list)
    }

    /// The head object (what the card's title row and notes read).
    pub fn head(&self) -> Obj<Head> {
        self.head
    }

    /// The text in the filter field now.
    pub fn query(&self, e: &Engine) -> String {
        e.peek(self.query)
    }

    /// The filter is QUERY from now on; the empty text ends it, and its field goes.
    pub fn set_filter(&mut self, e: &mut Engine, query: &str) {
        self.shut.clear();
        let text = query.to_owned();
        let cell = self.query;
        e.write(Origin::User, |w| cell.set(w, text));
        self.filtering = !query.is_empty();
    }

    /// The filter field shows (the button, or typing in the tree).
    pub fn start_filter(&mut self) {
        self.filtering = true;
    }

    /// The "Changed" chip: only changed files and their folders, or all.
    pub fn toggle_changed(&mut self) {
        self.changed_only = !self.changed_only;
    }

    /// The "Changed" chip is on.
    pub fn changed_only(&self) -> bool {
        self.changed_only
    }

    /// The folder DIR shows whole, not the first window of it: it is listed again with the whole listing asked for.
    pub fn show_all(&mut self, dir: PathBuf) {
        if self.listed.contains_key(&dir) && self.all.insert(dir.clone()) {
            self.want_list(dir);
        }
    }

    /// The folders that show whole.
    pub fn all(&self) -> &BTreeSet<PathBuf> {
        &self.all
    }

    /// Why the hub is away, as [`crate::views::away_text`] says it (empty: it is not).
    pub fn set_away(&mut self, text: &str) {
        self.away = text.to_owned();
    }

    /// The files that pass the filter and the chip, and the files there are: of the folders listed, no more (the hub lists
    /// the folders that are open or kept, never the whole tree).
    pub fn counts(&self, e: &Engine) -> (u32, u32) {
        let q = self.query(e);
        let (mut found, mut of) = (0u32, 0u32);
        for l in self.listed.values() {
            if let Listed::Ready { entries, .. } = l {
                for it in entries.iter().filter(|it| !it.folder) {
                    of += 1;
                    found += u32::from(self.passes(&q, it));
                }
            }
        }
        (found, of)
    }

    /// Every file of the folders listed, by path: the filter and the chip leave none out.
    pub fn held_files(&self) -> Vec<PathBuf> {
        self.listed
            .iter()
            .filter_map(|(dir, l)| match l {
                Listed::Ready { entries, .. } => Some((dir, entries)),
                _ => None,
            })
            .flat_map(|(dir, entries)| {
                entries
                    .iter()
                    .filter(|it| !it.folder)
                    .map(|it| dir.join(path_text::decode(&it.name)))
            })
            .collect()
    }

    /// The folder's state, for a test or a status line.
    pub fn state(&self, dir: &Path) -> Option<&Listed> {
        self.listed.get(dir)
    }

    /// How many closed folders are kept.
    pub fn kept_folders(&self) -> usize {
        self.kept.len()
    }

    /// What window OS keeps of it. In its list the row of CHOSEN is selected, and TOP is the row at the top.
    pub(crate) fn kept(&self, os: u64, chosen: Option<&Path>, top: f32) -> places::Kept {
        let Explorer {
            root,
            open,
            changed_only,
            back,
            // each is read or asked again
            kept: _,
            listed: _,
            wants: _,
            asked: _,
            connection: _,
            asks: _,
            unsaved: _,
            gone: _,
            away: _,
            folder_gone: _,
            // what the user types is not kept, nor what they did to its rows
            query: _,
            filtering: _,
            shut: _,
            all: _,
            // made from the rest
            outbox: _,
            list: _,
            shown: _,
            slab: _,
            head: _,
            head_now: _,
            marked: _,
            placed: _,
            holds: _,
            work: _,
        } = self;
        if let Some(waits) = back.get(&os) {
            return places::Kept::Explorer(waits.clone());
        }
        let of = |p: &Path| places::Path::of(p, Some(root));
        places::Kept::Explorer(places::Explorer {
            open: open.iter().filter(|d| *d != root).map(|d| of(d)).collect(),
            chosen: chosen.map(of),
            scroll: top,
            changed_only: *changed_only,
        })
    }

    /// Window OS had KEPT here when it was left: its open folders are asked for, all at once.
    pub(crate) fn come_back(&mut self, os: u64, kept: places::Explorer) {
        self.changed_only |= kept.changed_only;
        for dir in &kept.open {
            self.open_folder(dir.full(Some(&self.root)));
        }
        self.back.insert(os, kept);
    }

    /// Whether the folders that were open are still looked for. With no hub nothing tells when they come.
    fn is_coming(&self) -> bool {
        let waits = |d| matches!(self.listed.get(d), None | Some(Listed::Loading));
        !self.back.is_empty() && self.away.is_empty() && self.open.iter().any(waits)
    }

    /// What came back, one time, when all its folders were listed.
    fn take_back(&mut self) -> BTreeMap<u64, places::Explorer> {
        let there = matches!(self.listed.get(&self.root), Some(Listed::Ready { .. }));
        if there && !self.is_coming() {
            std::mem::take(&mut self.back)
        } else {
            BTreeMap::new()
        }
    }

    /// The `explorer` document, `File`'s presentation and the file commands, in DOCS.
    pub fn install(&self, docs: &mut mynd::Documents) {
        docs.present::<File>();
        let on = |make: fn(AnyObj) -> Raised| {
            let out = self.outbox.clone();
            move |_w: &mut tafl::Wr, f: Obj<File>| {
                out.borrow_mut().push(make(f.erase()));
                Ok(())
            }
        };
        docs.command::<File>("file.preview", on(Raised::Preview));
        docs.command::<File>("file.open", on(Raised::Open));
        docs.command::<File>("file.reveal", on(Raised::Reveal));
        docs.command::<File>("file.rename", on(Raised::Rename));
        docs.command::<File>("file.copy-path", on(Raised::CopyPath));
        let out = self.outbox.clone();
        docs.command2::<File, File>("file.move", move |_w, from, into| {
            out.borrow_mut()
                .push(Raised::Move(from.erase(), into.erase()));
            Ok(())
        });
        docs.present::<Head>();
        // the document holds this Explorer's objects, so a dock or a pane shows it with `ui.embed("explorer")` and no
        // arguments (a later Explorer installs again, and `Documents::rebuild` builds the hosts again)
        let (head, rows, query) = (self.head, self.list, self.query);
        docs.register("explorer", move |ui, _| {
            ui.column(move |ui| {
                crate::views::head(ui, head, query);
                ui.switch(
                    move |r| head.get(r).gone,
                    move |ui, gone| {
                        if !gone.is_empty() {
                            return crate::views::no_folder(ui, gone, head);
                        }
                        // the rows stand 6 px inside the card (the look's `.tree`), so a selection touches no edge
                        ui.column(move |ui| {
                            ui.when(
                                move |r| !head.get(r).none.is_empty(),
                                move |ui| {
                                    ui.tree_row(move |ui| {
                                        ui.tree_lead(|_| 0, |_| 0);
                                        ui.icon(|_| mynd::Icon("info")).colour(mot::Token::Subtle);
                                        ui.text(move |r| head.get(r).none)
                                            .style(mynd::Style::Muted)
                                            .cut();
                                    });
                                },
                            );
                            ui.list(rows, |ui, f| {
                                ui.show(f);
                            })
                            .group("explorer")
                            .height(mynd::Size::Fill(1.0));
                        })
                        // the list takes the room the card has left: it scrolls in it
                        .height(mynd::Size::Fill(1.0))
                        .pad(mynd::Pad {
                            left: mynd::kit::size::TREE_PAD,
                            top: 2.0,
                            right: mynd::kit::size::TREE_PAD,
                            bottom: mynd::kit::size::S2,
                        });
                    },
                );
            })
            .tag("explorer")
            .height(mynd::Size::Fill(1.0));
            Ok(())
        });
    }

    /// What the hub must be asked now (taken: each once).
    pub fn take_wants(&mut self) -> Vec<Want> {
        std::mem::take(&mut self.wants)
    }

    fn want_list(&mut self, dir: PathBuf) {
        let w = Want::List(dir);
        if !self.wants.contains(&w) {
            self.wants.push(w);
        }
    }

    /// The number of the request W makes, the newest of its folder; 0 for one with no answer.
    pub(crate) fn number(&mut self, w: &Want) -> u64 {
        let Want::List(dir) = w else {
            return 0;
        };
        self.asks += 1;
        self.asked.insert(dir.clone(), self.asks);
        self.asks
    }

    /// An answer of the hub. One that a newer request has passed is dropped. The answer for the project's own folder says
    /// the project's branch, which this gives back (nothing in it in a folder of no repository).
    pub(crate) fn answered(&mut self, t: &Told) -> Option<Branch> {
        if self.asked.get(&t.dir) != Some(&t.ask) {
            return None;
        }
        self.listed(t.dir.clone(), t.result.clone());
        if t.dir != self.root || t.result.is_err() {
            return None;
        }
        Some(t.branch.clone().unwrap_or_default())
    }

    /// The hub's answer for DIR. An answer for a folder that is no longer listed (it was dropped meanwhile) is
    /// dropped, and a listing that fails leaves the rows of the last one that did not.
    pub fn listed(&mut self, dir: PathBuf, result: Result<(Vec<Item>, u32), String>) {
        // a folder that this listing shows and the last one did not came back: what is listed of it, and below it, is of
        // the folder that was
        if let (Some(Listed::Ready { entries: old, .. }), Ok((new, _))) =
            (self.listed.get(&dir), &result)
        {
            let were: HashSet<&str> = old
                .iter()
                .filter(|o| o.folder)
                .map(|o| o.name.as_str())
                .collect();
            let back: Vec<PathBuf> = new
                .iter()
                .filter(|n| n.folder)
                .map(|n| (dir.join(path_text::decode(&n.name)), n))
                .filter(|(d, n)| self.listed.contains_key(d) && !were.contains(n.name.as_str()))
                .map(|(d, _)| d)
                .collect();
            let below: Vec<PathBuf> = back
                .iter()
                .flat_map(|d| {
                    self.listed
                        .range(d.clone()..)
                        .map(|(k, _)| k)
                        .take_while(move |k| k.starts_with(d))
                })
                .cloned()
                .collect();
            for d in below {
                self.want_list(d);
            }
        }
        if let Some(slot) = self.listed.get_mut(&dir) {
            *slot = match result {
                Ok((entries, total)) => Listed::Ready { entries, total },
                Err(why) if matches!(slot, Listed::Ready { .. }) => {
                    tracing::warn!("{} was not listed again: {why}", dir.display());
                    return;
                }
                Err(why) => Listed::Failed(why),
            };
        }
    }

    /// The bus said these folders changed: each that is listed is listed again. The listing shown stays until the new one
    /// comes.
    pub fn changed(&mut self, dirs: &[String]) {
        for d in dirs {
            let d = path_of(d);
            if self.listed.contains_key(&d) {
                self.want_list(d);
            }
        }
    }

    /// The bus could not say what changed (the hub restarted, or this editor fell behind): every listed folder is listed
    /// again, which also puts its watch back.
    pub fn resync(&mut self) {
        let dirs: Vec<PathBuf> = self.listed.keys().cloned().collect();
        for d in dirs {
            self.want_list(d);
        }
    }

    /// Open DIR: it is listed once, then watched.
    pub(crate) fn open_folder(&mut self, dir: PathBuf) {
        if !self.open.insert(dir.clone()) {
            return;
        }
        // a folder that was refused or timed out is listed again (one that was made again comes back in its parent's
        // listing, which lists it: a kept folder is watched and asks nothing)
        if matches!(self.listed.get(&dir), Some(Listed::Failed(_))) {
            self.want_list(dir.clone());
        }
        // a kept folder is listed and watched already: it shows at once
        if let Some(i) = self.kept.iter().position(|d| *d == dir) {
            self.kept.remove(i);
        }
        if !self.listed.contains_key(&dir) {
            self.listed.insert(dir.clone(), Listed::Loading);
            self.want_list(dir);
        }
    }

    /// DIR closes, and the open folders below it with it: they join the kept ones, and the oldest kept past [`KEPT`] is
    /// dropped (its watch ends).
    fn close_folder(&mut self, dir: &Path) {
        if dir == self.root {
            return;
        }
        let below: Vec<PathBuf> = self
            .open
            .iter()
            .filter(|d| d.starts_with(dir))
            .cloned()
            .collect();
        for d in below {
            self.open.remove(&d);
            self.kept.push_back(d);
        }
        while self.kept.len() > KEPT {
            if let Some(old) = self.kept.pop_front() {
                self.listed.remove(&old);
                self.wants.retain(|w| *w != Want::List(old.clone()));
                self.wants.push(Want::Unwatch(old));
            }
        }
    }

    /// `explorer.collapse-all`: every folder but the root closes.
    pub fn collapse_all(&mut self) {
        let top: Vec<PathBuf> = self
            .open
            .iter()
            .filter(|d| **d != self.root)
            .cloned()
            .collect();
        for d in top {
            self.close_folder(&d);
        }
    }

    /// Folder DIR (LISTED: its entries are here) shows open with the filter text Q.
    fn shows_open(&self, q: &str, dir: &Path, listed: bool) -> bool {
        if self.narrowed(q) {
            !self.shut.contains(dir) && (self.open.contains(dir) || listed)
        } else {
            self.open.contains(dir)
        }
    }

    /// A click on folder DIR does what its row shows: an open one closes, a closed one opens.
    fn toggle(&mut self, q: &str, dir: PathBuf) {
        let listed = matches!(self.listed.get(&dir), Some(Listed::Ready { .. }));
        if self.shows_open(q, &dir, listed) {
            if self.narrowed(q) {
                self.shut.insert(dir);
            } else {
                self.close_folder(&dir);
            }
        } else {
            self.shut.remove(&dir);
            self.open_folder(dir);
        }
    }

    /// What the commands wrote since the last call: opening and closing a folder are done here, the rest comes back for
    /// the app. A move onto a file is refused (a file holds no file), with nothing done.
    pub fn pump(&mut self, e: &mut Engine) -> Vec<Intent> {
        let raised: Vec<Raised> = std::mem::take(&mut *self.outbox.borrow_mut());
        if raised.is_empty() {
            return Vec::new();
        }
        let rows = e.pull(self.shown);
        let q = self.query(e);
        let find = |a: AnyObj| rows.iter().find(|(o, _)| o.erase() == a).map(|(_, f)| f);
        let mut out = Vec::new();
        for r in raised {
            match r {
                Raised::Preview(a) => match find(a) {
                    Some(f) if f.kind == "folder" => self.toggle(&q, path_of(&f.path)),
                    Some(f) if f.kind == "file" => out.push(Intent::Preview(path_of(&f.path))),
                    _ => {}
                },
                Raised::Open(a) => match find(a) {
                    Some(f) if f.kind == "folder" => self.open_folder(path_of(&f.path)),
                    Some(f) if f.kind == "file" => out.push(Intent::Open(path_of(&f.path))),
                    _ => {}
                },
                Raised::Reveal(a) => out.extend(find(a).map(|f| Intent::Reveal(path_of(&f.path)))),
                Raised::Rename(a) => out.extend(find(a).map(|f| Intent::Rename(path_of(&f.path)))),
                Raised::CopyPath(a) => {
                    out.extend(find(a).map(|f| Intent::CopyPath(path_of(&f.path))));
                }
                Raised::Move(from, into) => {
                    if let (Some(from), Some(into)) = (find(from), find(into))
                        && into.kind == "folder"
                        && from.kind != "note"
                    {
                        out.push(Intent::Move {
                            from: path_of(&from.path),
                            into: path_of(&into.path),
                        });
                    }
                }
            }
        }
        out
    }

    /// The rows the project shows now, in order.
    pub fn plan(&self, e: &Engine) -> Vec<File> {
        let mut out = Vec::new();
        let q = self.query(e);
        if self.is_coming() {
            self.bars(&self.root, 0, &mut out);
        } else {
            self.walk(&q, &self.root, 0, &mut out);
        }
        // the hub is away: what each row says of git may be out of date
        if !self.away.is_empty() {
            out.iter_mut().for_each(|row| row.stale = true);
        }
        out
    }

    /// The words that stand where the rows would be, when the filter or the chip leaves none. They are no row: no key
    /// and no click goes to them.
    fn none_line(&self, e: &Engine, rows: &[File]) -> String {
        let q = self.query(e);
        if !self.narrowed(&q) || !rows.is_empty() {
            String::new()
        } else if q.is_empty() {
            "No changed files.".to_owned()
        } else {
            "No file matches.".to_owned()
        }
    }

    /// Whether a filter or the "Changed" chip narrows the rows.
    fn narrowed(&self, q: &str) -> bool {
        !q.is_empty() || self.changed_only
    }

    /// Whether the entry IT passes the filter Q and the chip.
    fn passes(&self, q: &str, it: &Item) -> bool {
        crate::views::matches(q, &path_text::shown(&it.name))
            && (!self.changed_only || (!it.git.is_empty() && it.git != "ignored"))
    }

    /// Bars where the rows of DIR will be: three for the project's first listing, one for a folder.
    fn bars(&self, dir: &Path, depth: u32, out: &mut Vec<File>) {
        let widths: &[u32] = if dir == self.root {
            &[92, 120, 74]
        } else {
            &[92]
        };
        for (i, w) in widths.iter().enumerate() {
            let mut bar = File::row(
                "skeleton",
                &dir.join(format!("#bar{i}")),
                "Loading".to_owned(),
                depth,
            );
            bar.bar = *w;
            out.push(bar);
        }
    }

    fn walk(&self, q: &str, dir: &Path, depth: u32, out: &mut Vec<File>) {
        let note = |text: String| {
            let mut n = File::row("note", &dir.join("#note"), text, depth);
            n.path = format!("{}#note", path_text::encode(dir));
            n
        };
        match self.listed.get(dir) {
            None | Some(Listed::Loading) => self.bars(dir, depth, out),
            Some(Listed::Failed(why)) => {
                let mut why = why.clone();
                if let Some(c) = why.get_mut(0..1) {
                    c.make_ascii_uppercase();
                }
                let mut n = note(format!("{why}: {}", dir.display()));
                n.tone = "error".into();
                // the folder itself: what "Copy path" copies
                n.path = path_text::encode(dir);
                out.push(n);
            }
            Some(Listed::Ready { entries, total }) => {
                let mut lost = self.lost_in(q, dir, entries, depth).into_iter().peekable();
                if entries.is_empty() && lost.peek().is_none() && !self.narrowed(q) {
                    if dir == self.root {
                        // the project's own folder: the card with its two actions
                        let text = "Make the first file here, or open another folder.";
                        out.push(File::row(
                            "empty",
                            &dir.join("#empty"),
                            text.to_owned(),
                            depth,
                        ));
                    } else {
                        out.push(note("This folder is empty.".to_owned()));
                    }
                }
                for it in entries {
                    let path = dir.join(path_text::decode(&it.name));
                    if it.folder {
                        self.folder_row(q, path, it, depth, out);
                        continue;
                    }
                    let name = path_text::shown(&it.name).into_owned();
                    let before = |f: &File| f.name.to_lowercase() < name.to_lowercase();
                    out.extend(std::iter::from_fn(|| lost.next_if(before)));
                    if self.passes(q, it) {
                        let mut f = File::row("file", &path, name, depth);
                        f.git.clone_from(&it.git);
                        f.unsaved = self.unsaved.contains(&path);
                        f.gone = self.gone.contains(&path);
                        out.push(f);
                    }
                }
                out.extend(lost);
                let shown = u32::try_from(entries.len()).unwrap_or(u32::MAX);
                if *total > shown && !self.narrowed(q) {
                    let whole = self.all.contains(dir);
                    let left = total - shown;
                    let text = if whole {
                        format!("{left} more. Filter to find one.")
                    } else {
                        format!("{left} more.")
                    };
                    let mut more = File::row("more", &dir.join("#more"), text, depth);
                    more.path = format!("{}#more", path_text::encode(dir));
                    if whole {
                        more.tone = "whole".into();
                    }
                    out.push(more);
                }
            }
        }
    }

    /// The rows of the files that are gone from the folder DIR while a tab has their text: a listing (ENTRIES) has them no
    /// more. They are in the order of their names, and only the ones that pass the filter Q.
    fn lost_in(&self, q: &str, dir: &Path, entries: &[Item], depth: u32) -> Vec<File> {
        if self.changed_only {
            return Vec::new();
        }
        let listed = |path: &Path| {
            let mut all = entries.iter();
            all.any(|it| dir.join(path_text::decode(&it.name)) == path)
        };
        let gone = self.gone.iter().filter(|p| p.parent() == Some(dir));
        let mut rows: Vec<File> = gone
            .filter(|p| !listed(p))
            .filter_map(|p| {
                let name = p.file_name()?.to_string_lossy().into_owned();
                let mut f = File::row("file", p, name, depth);
                f.unsaved = self.unsaved.contains(p);
                f.gone = true;
                crate::views::matches(q, &f.name).then_some(f)
            })
            .collect();
        rows.sort_by_key(|f| f.name.to_lowercase());
        rows
    }

    /// A folder's row: an open folder whose only entry is a folder shares its row with it (`src/app`), as far as the
    /// chain goes; the row stands for the last folder.
    fn folder_row(&self, q: &str, path: PathBuf, it: &Item, depth: u32, out: &mut Vec<File>) {
        let shown = |name: &str| path_text::shown(name).into_owned();
        let (mut node, mut label, mut git) = (path, shown(&it.name), it.git.clone());
        while self.open.contains(&node)
            && let Some(Listed::Ready { entries, .. }) = self.listed.get(&node)
            && let [only] = entries.as_slice()
            && only.folder
            && !self.gone.iter().any(|p| p.parent() == Some(node.as_path()))
        {
            node = node.join(path_text::decode(&only.name));
            label = format!("{label}/{}", shown(&only.name));
            git.clone_from(&only.git);
        }
        // while the rows are narrowed, a folder whose listing is here opens to show what it holds that passes
        let listed = matches!(self.listed.get(&node), Some(Listed::Ready { .. }));
        let open = self.shows_open(q, &node, listed);
        let mut kids = Vec::new();
        if open {
            self.walk(q, &node, depth + 1, &mut kids);
        }
        let own = self.passes(q, it);
        if self.narrowed(q) && !own && kids.is_empty() {
            return;
        }
        let mut f = File::row("folder", &node, label, depth);
        f.open = open;
        f.holds_open = !open && self.holds.contains(&node);
        f.git = git;
        // the files of an open folder have their own marks
        f.unsaved = !open && self.unsaved.iter().any(|p| p.starts_with(&node));
        out.push(f);
        out.extend(kids);
    }

    /// The files whose text is not saved are UNSAVED, and the ones that are gone from the disk GONE. Whether a row changed.
    pub(crate) fn set_marks(
        &mut self,
        e: &mut Engine,
        unsaved: &BTreeSet<PathBuf>,
        gone: &BTreeSet<PathBuf>,
    ) -> bool {
        if self.unsaved == *unsaved && self.gone == *gone {
            return false;
        }
        self.unsaved.clone_from(unsaved);
        self.gone.clone_from(gone);
        self.sync(e)
    }

    /// The folder of the project does not open, for what WORDS say; none: it is there. Whether the head changed.
    pub(crate) fn set_folder_gone(
        &mut self,
        e: &mut Engine,
        words: Option<(String, String)>,
    ) -> bool {
        if self.folder_gone == words {
            return false;
        }
        self.folder_gone = words;
        self.sync(e)
    }

    /// The names of the rows that are crossed out, in their order.
    pub(crate) fn gone_rows(&self, e: &mut Engine) -> Vec<String> {
        let rows = e.pull(self.shown).into_iter();
        rows.filter(|(_, f)| f.gone).map(|(_, f)| f.name).collect()
    }

    /// The rows that say a text is not saved, in their order: a file's name, or `name/` of a closed folder.
    pub(crate) fn unsaved_rows(&self, e: &mut Engine) -> Vec<String> {
        e.pull(self.shown)
            .into_iter()
            .filter(|(_, f)| f.unsaved)
            .map(|(_, f)| match f.kind.as_str() {
                "folder" => format!("{}/", f.name),
                _ => f.name,
            })
            .collect()
    }

    /// The one writer of the list: it holds [`Explorer::plan`] after this. True when it changed.
    pub fn sync(&self, e: &mut Engine) -> bool {
        // one walk of the tree for the rows and for what the head says of them
        let want = self.plan(e);
        let head = self.head_of(e, &want);
        let head_changed = e.pull(self.head_now) != head;
        if head_changed {
            e.write(Origin::Model, |w| self.head.update(w, |m| *m = head));
        }
        self.work.set(self.work.get() + want.len() as u64);
        let have = e.pull(self.shown);
        if have.iter().map(|(_, f)| f).eq(want.iter()) {
            return head_changed;
        }
        let held: Vec<(u64, Obj<File>)> = have.iter().map(|(o, f)| (f.id, *o)).collect();
        // one look at each held row: a folder of any size costs one pass
        let by_id: HashMap<u64, Obj<File>> = held.iter().copied().collect();
        e.write(Origin::Model, |w| {
            let objs: Vec<(u64, Obj<File>)> = want
                .iter()
                .map(|row| match by_id.get(&row.id).map(|o| (row.id, *o)) {
                    Some((id, o)) => {
                        o.update(w, |m| *m = row.clone());
                        (id, o)
                    }
                    None => (row.id, w.insert(row.clone())),
                })
                .collect();
            crate::models::order(w, self.list, &held, &objs);
        });
        true
    }

    /// What the head holds now: the view's name, the chips, the filter and its count, the hub-away note.
    #[cfg(test)]
    fn head_now_value(&self, e: &Engine) -> Head {
        self.head_of(e, &self.plan(e))
    }

    /// What the head holds now, with ROWS as the list's rows ([`Explorer::plan`]).
    fn head_of(&self, e: &Engine, rows: &[File]) -> Head {
        let (found, of) = self.counts(e);
        let (gone, gone_words) = self.folder_gone.clone().unwrap_or_default();
        Head {
            title: crate::workbench::LEFT_TITLE.to_owned(),
            listing: gone.is_empty()
                && (self.is_coming()
                    || matches!(self.listed.get(&self.root), None | Some(Listed::Loading))),
            away: self.away.clone(),
            changed_on: self.changed_only,
            filtering: self.filtering || !self.query(e).is_empty(),
            found,
            of,
            none: self.none_line(e, rows),
            gone,
            gone_words,
        }
    }

    /// The row that object A is, if it is one of the list now.
    pub fn row_of(&self, e: &mut Engine, a: AnyObj) -> Option<File> {
        e.pull(self.shown)
            .into_iter()
            .find(|(o, _)| o.erase() == a)
            .map(|(_, f)| f)
    }

    /// The closed folder, of those that have a row, that is nearest above the file PATH of the project.
    fn closed_above(&self, e: &mut Engine, path: &Path) -> Option<PathBuf> {
        let rows = e.pull(self.shown);
        path.ancestors()
            .skip(1)
            .take_while(|above| above.starts_with(&self.root))
            .find_map(|above| {
                // a row holds path text ([`path_text`]), so the path is made into it
                let text = path_text::encode(above);
                let (_, row) = rows
                    .iter()
                    .find(|(_, f)| Path::new(&f.path) == Path::new(&text))?;
                Some((above.to_path_buf(), row.open))
            })
            // the nearest row above is open: the file is not in a closed folder (it is filtered out, or not listed yet)
            .and_then(|(folder, open)| (!open).then_some(folder))
    }

    /// The list's key of the row of the file at PATH, if it is one of the list now.
    pub(crate) fn key_of(&self, e: &mut Engine, path: &Path) -> Option<tafl::Key> {
        let text = path_text::encode(path);
        e.pull(self.shown)
            .into_iter()
            .find(|(_, f)| Path::new(&f.path) == Path::new(&text))
            .map(|(o, _)| o.key())
    }

    /// The rows of the list now (what a document reads), for a test.
    pub fn shown(&self, e: &mut Engine) -> Vec<File> {
        e.pull(self.shown).into_iter().map(|(_, f)| f).collect()
    }

    /// The row objects now, each with its row.
    pub fn objects(&self, e: &mut Engine) -> Vec<(Obj<File>, File)> {
        e.pull(self.shown)
    }
}

/// The entries of the hub's answer.
fn items(a: &ListAnswer) -> Vec<Item> {
    a.entries
        .iter()
        .map(|e| Item {
            name: e.name.clone(),
            folder: e.folder,
            git: e.git.map(mark_name).unwrap_or_default().to_owned(),
        })
        .collect()
}

/// Ask the hub for WANTS: each listing's answer is posted to the UI thread ([`Msg::Listed`]); the end of a watch says
/// nothing but a failure. ROOT is the repository the marks are read in.
pub fn fetch(link: &Link, root: &Path, all: &BTreeSet<PathBuf>, wants: Vec<(Want, u64)>) {
    for (want, ask) in wants {
        let (dir, watch) = match want {
            Want::List(d) => (d, true),
            Want::Unwatch(d) => (d, false),
        };
        // a folder the user asked to see whole is listed up to the method's own most
        let limit = match (watch, all.contains(&dir)) {
            (false, _) => 1,
            (true, true) => runstav::methods::explorer::LIMIT_MAX,
            (true, false) => WINDOW,
        };
        let params = json!({
            "dir": path_text::encode(&dir),
            "limit": limit,
            "repo": root.to_string_lossy(),
            "watch": watch,
        });
        let call = link
            .hub()
            .call::<_, ListAnswer>("explorer/list", &params, DEADLINE);
        let link = link.clone();
        link.pool()
            .clone()
            .spawn("app:explorer-list", async move {
                let result = call.await;
                if watch {
                    let branch = result.as_ref().ok().and_then(|a| a.head.clone());
                    link.tell(Msg::Listed(Box::new(Told {
                        dir,
                        ask,
                        result: result
                            .map(|a| (items(&a), a.total))
                            .map_err(|e| e.to_string()),
                        branch,
                    })));
                } else if let Err(e) = result {
                    tracing::warn!("a folder's watch did not end: {e}");
                }
            })
            .detach("a listing ends with the hub's answer");
    }
}

/// The task that follows the bus store `explorer`: a change names the folders to list again ([`Msg::Folders`]), a resync
/// says to list every folder again ([`Msg::FoldersResync`]). Dropping it ends it.
pub fn follow(link: &Link) -> saman::Task<()> {
    let link = link.clone();
    let pool = link.pool().clone();
    pool.spawn("app:explorer-follow", async move {
        let mut changes = link.hub().follow(&["explorer"]);
        while let Some(d) = changes.recv().await {
            match d {
                Delivery::Change(c) => {
                    if let straumr::Delta::Folders { dirs } = c.delta {
                        link.tell(Msg::Folders(dirs.into_iter().collect()));
                    }
                }
                Delivery::Resync(_) => link.tell(Msg::FoldersResync),
            }
        }
    })
}

impl App {
    /// The open project's Explorer is made again for the project now open (the old one ends with its watch), asked for its
    /// root, and followed on the bus.
    pub(crate) fn open_explorer(&mut self) {
        self._explorer_watch = None;
        // what quick open was told is of the project that was, and so is the branch
        self.quick.forget();
        self.branch = Default::default();
        let root = self.project.as_ref().map(|p| p.root().to_path_buf());
        let again = self.explorer.as_ref().map(Explorer::root) == root.as_deref();
        let back = self.explorers_back(again);
        if let Some(mut old) = self.explorer.take() {
            if let Some(link) = self.link.as_ref() {
                let wants = old.unwatch_all();
                fetch(link, old.root(), old.all(), wants);
            }
            old.close(&mut self.engine);
        }
        let Some(root) = root else {
            return;
        };
        let mut new = Explorer::new(&mut self.engine, root);
        for (os, kept) in back {
            new.come_back(os, kept);
        }
        self.explorer = Some(new);
        if let (Some(x), Some(link)) = (self.explorer.as_mut(), self.link.as_ref()) {
            x.connection = link.connection_of_a_call();
        }
        self.install_explorer();
        // the left dock embeds the `explorer` document: it builds it again over the new objects
        self.views.bump_left();
        self.sync_chrome();
        self.all_dirty();
        if let Some(link) = self.link.clone() {
            self._explorer_watch = Some(follow(&link));
        }
        self.explorer_away();
        self.explorer_step();
        // the setting of the packs is the project's
        self.read_packs();
    }

    /// The Explorer's document, presentation and commands are in the documents (after they were made again too).
    pub(crate) fn install_explorer(&mut self) {
        if let Some(x) = &self.explorer {
            x.install(self.docs.documents());
        }
    }

    /// The number of the hub connection that the editor took last, with an Explorer: for a test.
    #[doc(hidden)]
    pub fn connection_taken(&self) -> Option<u64> {
        self.explorer.as_ref().map(|x| x.connection)
    }

    /// The hub's link changed. The watches end with their connection, and an answer of it is none: on another
    /// connection every listed folder is listed again, also when the link was lost and ready again before this thread
    /// looked. True when the rows changed.
    pub(crate) fn explorer_hub(&mut self) -> bool {
        let Some(now) = self.link.as_ref().and_then(Link::connection) else {
            return false;
        };
        let Some(x) = self.explorer.as_mut() else {
            return false;
        };
        if std::mem::replace(&mut x.connection, now) == now {
            return false;
        }
        self.explorer_told(&Msg::FoldersResync)
    }

    /// What the link told the Explorer. True when its rows or the project's branch changed.
    pub(crate) fn explorer_told(&mut self, m: &Msg) -> bool {
        let Some(x) = self.explorer.as_mut() else {
            return false;
        };
        let mut on = None;
        match m {
            Msg::Listed(t) => on = x.answered(t),
            Msg::Folders(dirs) => x.changed(dirs),
            Msg::FoldersResync => x.resync(),
            _ => return false,
        }
        let moved = on.is_some_and(|on| std::mem::replace(&mut self.branch, on.clone()) != on);
        self.explorer_step() || moved
    }

    /// The name of the row that is selected in window OS, for a test.
    pub fn selected_explorer_row(&mut self, os: u64) -> Option<String> {
        let docs = self.docs.documents();
        let obj = docs.selected_item(&mut self.engine, os, "explorer")?;
        let x = self.explorer.as_ref()?;
        x.row_of(&mut self.engine, obj).map(|f| f.name)
    }

    /// The names of the folder rows that have the soft mark of the active file, for a test.
    pub fn marked_folder_rows(&mut self) -> Vec<String> {
        let Some(x) = self.explorer.as_ref() else {
            return Vec::new();
        };
        let rows = self.engine.pull(x.shown);
        rows.iter()
            .filter(|(_, f)| f.holds_open)
            .map(|(_, f)| f.name.clone())
            .collect()
    }

    /// The row of the file that shows is the marked one, one time for each file that comes to show: a row the user
    /// chooses after that stays chosen. A file in a closed folder marks that folder softly, and the folder stays closed.
    pub(crate) fn mark_open_row(&mut self) {
        let snap = self.workbench.snapshot(&mut self.engine);
        let parts = snap.parts();
        let shown: Vec<(u64, PathBuf)> = self
            .wins
            .iter()
            .filter_map(|(os, win)| {
                let tab = crate::nav::shown_tab(parts, *win)?;
                match &parts.tabs.get(&tab)?.r {
                    smidja::Ref::File { path, .. } => Some((*os, path_of(path))),
                    _ => None,
                }
            })
            .collect();
        let Some(x) = self.explorer.as_mut() else {
            return;
        };
        let mut holds = std::collections::BTreeSet::new();
        for (os, path) in shown {
            let docs = self.docs.documents();
            if x.placed.remove(&os) {
                x.marked.insert(os, path.clone());
            }
            if let Some(key) = x.key_of(&mut self.engine, &path) {
                if x.marked.get(&os) != Some(&path) {
                    // the selection is the group's, so it holds also before the list is drawn
                    docs.select_in_group(os, "explorer", key);
                    docs.reveal_selection(&mut self.engine, os, "explorer");
                    x.marked.insert(os, path);
                }
                continue;
            }
            // no row: the mark of another file goes. A file whose folder is closed gets it again when its row is back
            let holder = x.closed_above(&mut self.engine, &path);
            let other = x.marked.get(&os).is_some_and(|before| *before != path);
            if other || holder.is_some() {
                x.marked.remove(&os);
            }
            if other {
                docs.clear_group(os, "explorer");
            }
            holds.extend(holder);
        }
        if x.holds != holds {
            x.holds = holds;
            x.sync(&mut self.engine);
        }
    }

    /// Ask the hub for what the Explorer wants, and bring its rows to its state. True when the rows changed.
    fn explorer_step(&mut self) -> bool {
        let Some(x) = self.explorer.as_mut() else {
            return false;
        };
        if let Some(link) = self.link.as_ref() {
            let wants: Vec<(Want, u64)> = x
                .take_wants()
                .into_iter()
                .map(|w| {
                    let ask = x.number(&w);
                    (w, ask)
                })
                .collect();
            if !wants.is_empty() {
                fetch(link, x.root(), x.all(), wants);
            }
        }
        let changed = x.sync(&mut self.engine);
        let came = x.take_back();
        for (os, kept) in &came {
            let chosen = kept.chosen.as_ref().map(|p| p.full(Some(&x.root)));
            let key = chosen.map(|p| x.key_of(&mut self.engine, &p));
            let docs = self.docs.documents();
            docs.start_list(*os, "explorer", kept.scroll);
            // a row that is gone leaves its place to that of the file that shows
            if let Some(Some(key)) = key {
                docs.select_in_group(*os, "explorer", key);
            }
            if !matches!(key, Some(None)) {
                x.placed.insert(*os);
            }
        }
        if changed || !came.is_empty() {
            self.mark_open_row();
            if let Some(x) = self.explorer.as_mut() {
                x.placed.clear();
            }
        }
        changed
    }

    /// What window OS keeps of its Explorer; nothing with no project.
    pub(crate) fn explorer_kept(&mut self, os: u64) -> places::Kept {
        let docs = self.docs.docs();
        let key = docs.group_selection(os, "explorer");
        let top = docs.list_top(&mut self.engine, os, "explorer");
        let Some(x) = self.explorer.as_ref() else {
            return places::Kept::Nothing;
        };
        let rows = self.engine.pull(x.shown);
        let chosen = rows.iter().find(|(o, _)| Some(o.key()) == key);
        let chosen = chosen.filter(|(_, f)| is_entry(&f.kind));
        let chosen = chosen.map(|(_, f)| path_of(&f.path));
        x.kept(os, chosen.as_deref(), top.unwrap_or(0.0))
    }

    /// Run the file command ID on ARGS (a row, or two for a drop), as the user: a folder opens or closes here, and what
    /// else the command asks of the app waits in [`App::take_file_intents`].
    pub fn explorer_command(&mut self, id: &str, args: &[AnyObj]) -> villa::Result<Changed> {
        self.docs.documents().run(
            &mut self.engine,
            &bod::CommandId::from(id),
            args,
            Origin::User,
        )?;
        Ok(self.explorer_take_raised())
    }

    /// Take what the file commands wrote in the documents, whatever ran them (a click, or a key on a row): a folder
    /// opens or closes here, and what else they ask of the app waits in [`App::take_file_intents`].
    pub(crate) fn explorer_take_raised(&mut self) -> Changed {
        // a key that ran no file command builds no row
        let Some(x) = self
            .explorer
            .as_mut()
            .filter(|x| !x.outbox.borrow().is_empty())
        else {
            return Changed::Nothing;
        };
        let got = x.pump(&mut self.engine);
        self.file_intents.extend(got);
        if self.explorer_step() {
            self.all_dirty()
        } else {
            Changed::Nothing
        }
    }

    /// `explorer.collapse-all`: every folder but the project's own closes.
    pub fn explorer_collapse_all(&mut self) -> Changed {
        if let Some(x) = self.explorer.as_mut() {
            x.collapse_all();
        }
        if self.explorer_step() {
            self.all_dirty()
        } else {
            Changed::Nothing
        }
    }

    /// How many rows the Explorer built since it was made (a test counts the work, not the time).
    pub fn explorer_work(&self) -> u64 {
        self.explorer.as_ref().map_or(0, |x| x.work.get())
    }

    /// The rows of the Explorer now (a test reads them).
    pub fn explorer_rows(&mut self) -> Vec<File> {
        self.explorer
            .as_ref()
            .map(|x| x.shown(&mut self.engine))
            .unwrap_or_default()
    }

    /// The row objects now (a test's handle to run a command on).
    pub fn explorer_objects(&mut self) -> Vec<(Obj<File>, File)> {
        self.explorer
            .as_ref()
            .map(|x| x.objects(&mut self.engine))
            .unwrap_or_default()
    }

    /// The project's Explorer, to read.
    pub fn explorer(&self) -> Option<&Explorer> {
        self.explorer.as_ref()
    }

    /// The Explorer's head now: what the card's title row, chips, filter field and notes show.
    pub fn explorer_head(&mut self) -> Option<Head> {
        self.explorer.as_ref().map(|x| self.engine.pull(x.head_now))
    }

    /// The text of the Explorer's filter field, or nothing with no Explorer.
    pub(crate) fn explorer_query(&self) -> String {
        self.explorer
            .as_ref()
            .map(|x| x.query(&self.engine))
            .unwrap_or_default()
    }

    /// The filter field holds another text than BEFORE: the rows follow it, and the first file that passes is the
    /// selected one (Enter shows it).
    pub(crate) fn explorer_filtered(&mut self, os: u64, before: &str) -> Changed {
        if self.explorer_query() == before {
            return Changed::Nothing;
        }
        // another filter text shows its own folders
        if let Some(x) = self.explorer.as_mut() {
            x.shut.clear();
        }
        let changed = self.explorer_redraw();
        let Some(x) = self.explorer.as_ref() else {
            return changed;
        };
        let first = x.plan(&self.engine).iter().position(|f| f.kind == "file");
        if let Some(i) = first {
            self.docs.documents().select_nth(&mut self.engine, os, i);
        }
        changed
    }

    /// Esc in window OS ends the filter, when one shows: the text goes and the field with it. Whether one did.
    pub(crate) fn explorer_end_filter(&mut self, os: u64) -> bool {
        let Some(x) = self.explorer.as_mut() else {
            return false;
        };
        if !self.engine.pull(x.head_now).filtering {
            return false;
        }
        // the row the user sees as selected among the matches is still the selected one in the whole tree
        if !self.engine.peek(x.query).is_empty() {
            self.docs
                .documents()
                .keep_selection(&mut self.engine, os, "explorer");
        }
        x.set_filter(&mut self.engine, "");
        self.docs.documents().clear_focus(os);
        self.explorer_redraw();
        self.docs.documents().focus_list(os, "explorer");
        self.docs
            .documents()
            .reveal_selection(&mut self.engine, os, "explorer");
        true
    }

    /// The Explorer's rows and head hold what its state holds: a redraw when they changed.
    fn explorer_redraw(&mut self) -> Changed {
        if self.explorer_step() {
            self.all_dirty()
        } else {
            Changed::Nothing
        }
    }

    /// What the hub's cell says of an away hub is the Explorer's note, written through when the link says its state
    /// changed. True when the head changed.
    pub(crate) fn explorer_away(&mut self) -> bool {
        let (Some(x), Some(_)) = (self.explorer.as_mut(), self.link.as_ref()) else {
            return false;
        };
        x.set_away(&self.hub_state.words(&self.engine).away);
        x.sync(&mut self.engine)
    }

    /// A click on a part of the Explorer: the command ID of a row (a click, a menu) or of its head and cards, with the
    /// object ARG it was on. What is not the Explorer's is nothing.
    pub(crate) fn explorer_press(&mut self, os: u64, id: &str, arg: Option<AnyObj>) -> Changed {
        let Some(x) = self.explorer.as_mut() else {
            return Changed::Nothing;
        };
        let row = arg.and_then(|a| x.row_of(&mut self.engine, a));
        match id {
            "file.preview" | "file.open" | "file.reveal" | "file.rename" | "file.copy-path" => {
                let Some(a) = arg else {
                    return Changed::Nothing;
                };
                if let Err(e) = self.explorer_command(id, &[a]) {
                    return self.command_failed(id, &e);
                }
            }
            "explorer.toggle-changed" => x.toggle_changed(),
            "explorer.filter" => {
                x.start_filter();
                // the field of this window takes the keys when it is built; another window keeps its own
                self.docs.documents().focus_field(os, "explorer");
                self.explorer_redraw();
                // a filter that was open already changes no row: the frame that moves the keys is asked for all the same
                return self.all_dirty();
            }
            "explorer.collapse-all" => x.collapse_all(),
            "file.new" => {
                let dir = match row {
                    Some(f) if f.kind == "folder" => path_of(&f.path),
                    _ => x.root().to_path_buf(),
                };
                self.file_intents.push(Intent::New(dir));
                return Changed::Nothing;
            }
            "file.open-folder" => {
                self.file_intents.push(Intent::OpenFolder);
                return Changed::Nothing;
            }
            "file.show-all" => {
                if let Some(f) = row
                    && let Some(dir) = f.path.strip_suffix("#more")
                {
                    x.show_all(path_of(dir));
                }
            }
            _ => return Changed::Nothing,
        }
        self.explorer_redraw()
    }

    /// `explorer.focus`: the left dock of window OS shows, and its Explorer's list takes the keys. A window too
    /// narrow for the dock says so: a folded side is not drawn yet.
    pub(crate) fn explorer_focus(&mut self, os: u64) -> villa::Result<Changed> {
        if self.explorer.is_none() {
            return Err(villa::Error::invalid(
                "No project is open: there is no Explorer.",
            ));
        }
        self.intent(os, |d, w| {
            d.side(
                w,
                smidja::Region::Left,
                smidja::Vis::Show,
                smidja::Origin::User,
            )?;
            if d.fold(w)
                .is_some_and(|f| f.left == smidja::SideFold::Folded)
            {
                return Err(smidja::Refusal::new(
                    "The window is too narrow to show the Explorer.",
                ));
            }
            let left = smidja::FocusTarget::Region(smidja::Region::Left);
            d.focus(w, left, smidja::Origin::User).map(|_| ())
        })
        .map_err(|r| villa::Error::refused(r.to_string()))?;
        self.docs.documents().want_list(os, "explorer");
        Ok(self.all_dirty())
    }
    /// The user asked for a folder to open (the start page's action; the Explorer's own is `file.open-folder`).
    pub(crate) fn want_folder(&mut self) {
        self.file_intents.push(Intent::OpenFolder);
    }

    /// What the file commands asked since the last call.
    pub fn take_file_intents(&mut self) -> Vec<Intent> {
        std::mem::take(&mut self.file_intents)
    }
}

bod::command! {
    id: "explorer.focus",
    title: "Focus the Explorer",
    doc: "Move the focus to the Explorer, the project's folders in the left dock. The dock opens when it is folded.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::KeyOnly,
    group: bod::Group::at(bod::Menu::View, 1, 1),
    handler: |_cx, _args| Ok(json!({ "explorer": "focus" })),
}

bod::command! {
    id: "explorer.filter",
    title: "Filter the Explorer",
    doc: "Show the filter field of the Explorer and move the typing to it. Esc clears the filter.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| Ok(json!({ "explorer": "filter" })),
}

bod::command! {
    id: "explorer.toggle-changed",
    title: "Show only changed files",
    doc: "Turn the Changed chip of the Explorer on or off: on, the Explorer lists the files git marks as changed and the folders that hold them.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    group: bod::Group::at(bod::Menu::View, 3, 3).short("Changed files only"),
    handler: |_cx, _args| Ok(json!({ "explorer": "toggle-changed" })),
}

bod::command! {
    id: "file.new",
    title: "New file",
    doc: "Make a new file in the folder of the row that was clicked, or in the project's folder.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    group: bod::Group::at(bod::Menu::File, 1, 1).short("New file\u{2026}"),
    handler: |_cx, _args| Ok(json!({ "file": "new" })),
}

bod::command! {
    id: "file.open-folder",
    title: "Open folder\u{2026}",
    doc: "Choose a folder and open it as the project.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    group: bod::Group::at(bod::Menu::File, 1, 2),
    handler: |_cx, _args| Ok(json!({ "file": "open-folder" })),
}

bod::command! {
    id: "file.show-all",
    title: "Show all",
    doc: "List the whole folder of the Explorer row that was clicked, not only its first 5,000 entries (at most 20,000).",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::KeyOnly,
    handler: |_cx, _args| Ok(json!({ "file": "show-all" })),
}

bod::command! {
    id: "explorer.collapse-all",
    title: "Collapse all folders",
    doc: "Close every folder of the Explorer but the project's own. The listings stay, so a folder opens again at once.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| Ok(json!({ "explorer": "collapse-all" })),
}

bod::command! {
    id: "file.preview",
    title: "Preview a file",
    doc: "Show the file PATH in the preview tab, which the next preview replaces; for a folder, open or close it. A click on a row of the Explorer runs it.",
    args: bod::ArgSpec::of(&[("path", "The file or folder.")]),
    exposure: bod::Exposure::KeyOnly,
    handler: |_cx, args| Ok(json!({ "file": "preview", "path": args["path"] })),
}

bod::command! {
    id: "file.reveal",
    title: "Reveal a file in the Explorer",
    doc: "Open the folders above the file PATH in the Explorer and show its row.",
    args: bod::ArgSpec::of(&[("path", "The file or folder.")]),
    exposure: bod::Exposure::KeyOnly,
    handler: |_cx, args| Ok(json!({ "file": "reveal", "path": args["path"] })),
}

bod::command! {
    id: "file.rename",
    title: "Rename a file",
    doc: "Rename the file or folder PATH: its row becomes a field for the new name.",
    args: bod::ArgSpec::of(&[("path", "The file or folder.")]),
    exposure: bod::Exposure::KeyOnly,
    handler: |_cx, args| Ok(json!({ "file": "rename", "path": args["path"] })),
}

bod::command! {
    id: "file.copy-path",
    title: "Copy path",
    doc: "Put the full path of the file or folder PATH on the clipboard.",
    args: bod::ArgSpec::of(&[("path", "The file or folder.")]),
    exposure: bod::Exposure::KeyOnly,
    handler: |_cx, args| Ok(json!({ "file": "copy-path", "path": args["path"] })),
}

bod::command! {
    id: "file.move",
    title: "Move a file into a folder",
    doc: "Move the file or folder PATH into the folder INTO. Dropping a row of the Explorer on a folder runs it.",
    args: bod::ArgSpec::of(&[("path", "The file or folder."), ("into", "The folder that takes it.")]),
    exposure: bod::Exposure::KeyOnly,
    handler: |_cx, args| Ok(json!({ "file": "move", "path": args["path"], "into": args["into"] })),
}

#[cfg(test)]
mod tests;
