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
use crate::side::SideView;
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
use std::sync::atomic::{AtomicU64, Ordering};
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
pub(crate) enum Raised {
    Preview(AnyObj),
    Open(AnyObj),
    Reveal(AnyObj),
    Rename(AnyObj),
    CopyPath(AnyObj),
    Move(AnyObj, AnyObj),
}

type Shown = Vec<(Obj<File>, File)>;

/// What the file commands wrote and the app has not taken yet: one for all windows, as a command is registered one time.
pub(crate) type Outbox = Rc<RefCell<Vec<Raised>>>;

/// The last number of a listing that was asked: one for all projects, so that an answer is of one question only.
static ASKS: AtomicU64 = AtomicU64::new(0);

/// The last number of a view.
static VIEWS: AtomicU64 = AtomicU64::new(0);

/// What the hub is told when no view of a project is left: its root, what was listed whole and the ends of its watches.
type Ended = (PathBuf, BTreeSet<PathBuf>, Vec<(Want, u64)>);

/// What the folders of a project hold, the same in each window that shows the project: the hub is asked one time for a
/// folder and watches it one time.
#[derive(Default)]
struct Files {
    listed: BTreeMap<PathBuf, Listed>,
    wants: Vec<Want>,
    /// The number of the last listing asked for each folder: an older answer is not the folder's state any more.
    asked: BTreeMap<PathBuf, u64>,
    /// The connection that the listings and their watches belong to, by its number (`erindi::Hub::connection`).
    connection: u64,
    /// The folders the user asked to see whole, past the first window.
    all: BTreeSet<PathBuf>,
    /// The views that have a folder open or kept, by the folder. The root is every view's, and is not here.
    holders: BTreeMap<PathBuf, BTreeSet<u64>>,
    /// The files whose text is not saved, and the ones that are gone from the disk while a tab has their text, as the app
    /// says them ([`Explorer::set_marks`]).
    unsaved: BTreeSet<PathBuf>,
    gone: BTreeSet<PathBuf>,
    /// Why the hub is away ([`crate::views::away_text`]); empty when it is not.
    away: String,
    /// The folder of the project does not open: what the card says in place of the rows, a title and words.
    folder_gone: Option<(String, String)>,
}

/// One window's Explorer of a project: what the window has open, chosen and typed, over the project's [`Files`].
pub struct Explorer {
    id: u64,
    root: PathBuf,
    files: Rc<RefCell<Files>>,
    /// The open folders (the root always).
    open: BTreeSet<PathBuf>,
    /// The closed folders still listed and watched, the oldest first.
    kept: VecDeque<PathBuf>,
    outbox: Outbox,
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
    /// The folders the user closed while the rows are narrowed (the narrowing opens the others).
    shut: BTreeSet<PathBuf>,
    /// The file whose row each window marked last, so that a later choice of the user stays.
    marked: HashMap<u64, PathBuf>,
    /// The closed folders that hold an active file, one for each window that has such a file.
    holds: BTreeSet<PathBuf>,
    /// By the window: what the Explorer had there when it was left. It waits until each folder that was open is listed, so
    /// the rows come one time, at their place.
    back: BTreeMap<u64, places::Explorer>,
    /// The windows whose selected row came back with it: the file that shows does not take the selection.
    placed: BTreeSet<u64>,
    /// The rows built since the Explorer was made (a test counts them).
    work: std::cell::Cell<u64>,
}

impl Files {
    fn want_list(&mut self, dir: PathBuf) {
        let w = Want::List(dir);
        if !self.wants.contains(&w) {
            self.wants.push(w);
        }
    }

    /// View ID has DIR neither open nor kept any more: with no other view the listing goes and the watch ends.
    fn release(&mut self, id: u64, dir: PathBuf) {
        let Some(views) = self.holders.get_mut(&dir) else {
            return;
        };
        views.remove(&id);
        if views.is_empty() {
            self.holders.remove(&dir);
            self.listed.remove(&dir);
            self.wants.retain(|w| *w != Want::List(dir.clone()));
            self.wants.push(Want::Unwatch(dir));
        }
    }
}

impl Explorer {
    /// The Explorer of ROOT: the root is open and asked for.
    pub fn new(e: &mut Engine, root: PathBuf) -> Explorer {
        let files = Explorer::files_of(root.clone());
        Explorer::over(e, root, files, Outbox::default())
    }

    /// The files of the project ROOT, with the root asked for.
    fn files_of(root: PathBuf) -> Rc<RefCell<Files>> {
        let mut files = Files::default();
        files.listed.insert(root.clone(), Listed::Loading);
        files.wants.push(Want::List(root));
        Rc::new(RefCell::new(files))
    }

    /// A view of FILES, those of the project ROOT, with only the root open; its commands write to OUTBOX.
    fn over(e: &mut Engine, root: PathBuf, files: Rc<RefCell<Files>>, outbox: Outbox) -> Explorer {
        let id = VIEWS.fetch_add(1, Ordering::Relaxed) + 1;
        let slab = e.slab(InstanceKey {
            doc: format!("explorer-view-{id}").into(),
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
        Explorer {
            id,
            head,
            head_now,
            query,
            filtering: false,
            changed_only: false,
            work: std::cell::Cell::new(0),
            shut: BTreeSet::new(),
            marked: HashMap::new(),
            holds: BTreeSet::new(),
            back: BTreeMap::new(),
            placed: BTreeSet::new(),
            open: BTreeSet::from([root.clone()]),
            root,
            files,
            kept: VecDeque::new(),
            outbox,
            list,
            shown,
            slab,
        }
    }

    /// The view ends: its objects go, and the folders that no other view holds end their watches. With no other view
    /// of the project: the root, what was listed whole and every end of a watch, for the hub.
    fn close(self, e: &mut Engine) -> Option<Ended> {
        e.drop_slab(self.slab);
        let last = Rc::strong_count(&self.files) == 1;
        let mut files = self.files.borrow_mut();
        for dir in self.open.iter().chain(self.kept.iter()) {
            files.release(self.id, dir.clone());
        }
        if !last {
            return None;
        }
        let mut wants: Vec<(Want, u64)> = std::mem::take(&mut files.wants)
            .into_iter()
            .filter(|w| matches!(w, Want::Unwatch(_)))
            .map(|w| (w, 0))
            .collect();
        let listed = files.listed.keys();
        wants.extend(listed.map(|d| (Want::Unwatch(d.clone()), 0)));
        Some((self.root.clone(), files.all.clone(), wants))
    }

    pub fn root(&self) -> &Path {
        &self.root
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
        let files = &mut *self.files.borrow_mut();
        if files.listed.contains_key(&dir) && files.all.insert(dir.clone()) {
            files.want_list(dir);
        }
    }

    /// The folders that show whole.
    pub fn all(&self) -> BTreeSet<PathBuf> {
        self.files.borrow().all.clone()
    }

    /// Why the hub is away, as [`crate::views::away_text`] says it (empty: it is not).
    pub fn set_away(&mut self, text: &str) {
        self.files.borrow_mut().away = text.to_owned();
    }

    /// The files that pass the filter and the chip, and the files there are: of the folders listed, no more (the hub lists
    /// the folders that are open or kept, never the whole tree).
    pub fn counts(&self, e: &Engine) -> (u32, u32) {
        let q = self.query(e);
        let (mut found, mut of) = (0u32, 0u32);
        for l in self.files.borrow().listed.values() {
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
        self.files
            .borrow()
            .listed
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
    pub fn state(&self, dir: &Path) -> Option<Listed> {
        self.files.borrow().listed.get(dir).cloned()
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
            files: _,
            // what the user types is not kept, nor what they did to its rows
            query: _,
            filtering: _,
            shut: _,
            // made from the rest
            id: _,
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
    fn is_coming(&self, files: &Files) -> bool {
        let waits = |d| matches!(files.listed.get(d), None | Some(Listed::Loading));
        !self.back.is_empty() && files.away.is_empty() && self.open.iter().any(waits)
    }

    /// What came back, one time, when all its folders were listed.
    fn take_back(&mut self) -> BTreeMap<u64, places::Explorer> {
        let there = {
            let files = self.files.borrow();
            matches!(files.listed.get(&self.root), Some(Listed::Ready { .. }))
                && !self.is_coming(&files)
        };
        if there {
            std::mem::take(&mut self.back)
        } else {
            BTreeMap::new()
        }
    }

    /// The `explorer` document, `File`'s presentation and the file commands, in DOCS.
    pub fn install(&self, docs: &mut mynd::Documents) {
        self.install_as(docs, "explorer");
    }

    /// [`Explorer::install`] with the document under NAME, the window's own one.
    fn install_as(&self, docs: &mut mynd::Documents, name: &str) {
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
        docs.register(name, move |ui, _| {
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
        std::mem::take(&mut self.files.borrow_mut().wants)
    }

    /// The number of the request W makes, the newest of its folder; 0 for one with no answer.
    pub(crate) fn number(&mut self, w: &Want) -> u64 {
        let Want::List(dir) = w else {
            return 0;
        };
        let ask = ASKS.fetch_add(1, Ordering::Relaxed) + 1;
        self.files.borrow_mut().asked.insert(dir.clone(), ask);
        ask
    }

    /// An answer of the hub. One that a newer request has passed is dropped. The answer for the project's own folder says
    /// the project's branch, which this gives back (nothing in it in a folder of no repository).
    pub(crate) fn answered(&mut self, t: &Told) -> Option<Branch> {
        if self.files.borrow().asked.get(&t.dir) != Some(&t.ask) {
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
        let files = &mut *self.files.borrow_mut();
        // a folder that this listing shows and the last one did not came back: what is listed of it, and below it, is of
        // the folder that was
        if let (Some(Listed::Ready { entries: old, .. }), Ok((new, _))) =
            (files.listed.get(&dir), &result)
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
                .filter(|(d, n)| files.listed.contains_key(d) && !were.contains(n.name.as_str()))
                .map(|(d, _)| d)
                .collect();
            let below: Vec<PathBuf> = back
                .iter()
                .flat_map(|d| {
                    files
                        .listed
                        .range(d.clone()..)
                        .map(|(k, _)| k)
                        .take_while(move |k| k.starts_with(d))
                })
                .cloned()
                .collect();
            for d in below {
                files.want_list(d);
            }
        }
        if let Some(slot) = files.listed.get_mut(&dir) {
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
        let files = &mut *self.files.borrow_mut();
        for d in dirs {
            let d = path_of(d);
            if files.listed.contains_key(&d) {
                files.want_list(d);
            }
        }
    }

    /// The bus could not say what changed (the hub restarted, or this editor fell behind): every listed folder is listed
    /// again, which also puts its watch back.
    pub fn resync(&mut self) {
        let files = &mut *self.files.borrow_mut();
        let dirs: Vec<PathBuf> = files.listed.keys().cloned().collect();
        for d in dirs {
            files.want_list(d);
        }
    }

    /// Open DIR: it is listed once, then watched.
    pub(crate) fn open_folder(&mut self, dir: PathBuf) {
        if !self.open.insert(dir.clone()) {
            return;
        }
        let files = &mut *self.files.borrow_mut();
        files
            .holders
            .entry(dir.clone())
            .or_default()
            .insert(self.id);
        // a folder that was refused or timed out is listed again (one that was made again comes back in its parent's
        // listing, which lists it: a kept folder is watched and asks nothing)
        if matches!(files.listed.get(&dir), Some(Listed::Failed(_))) {
            files.want_list(dir.clone());
        }
        // a kept folder is listed and watched already: it shows at once
        if let Some(i) = self.kept.iter().position(|d| *d == dir) {
            self.kept.remove(i);
        }
        if !files.listed.contains_key(&dir) {
            files.listed.insert(dir.clone(), Listed::Loading);
            files.want_list(dir);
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
                self.files.borrow_mut().release(self.id, old);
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
        let listed = matches!(
            self.files.borrow().listed.get(&dir),
            Some(Listed::Ready { .. })
        );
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
        let mut out = Vec::new();
        for r in &raised {
            self.act(e, r, &mut out);
        }
        out
    }

    /// What the command R asks of this view, with what it asks of the app in OUT; false when its row is not one of this
    /// view's.
    fn act(&mut self, e: &mut Engine, r: &Raised, out: &mut Vec<Intent>) -> bool {
        let rows = e.pull(self.shown);
        let q = self.query(e);
        let find = |a: AnyObj| rows.iter().find(|(o, _)| o.erase() == a).map(|(_, f)| f);
        match *r {
            Raised::Preview(a) => match find(a) {
                Some(f) if f.kind == "folder" => self.toggle(&q, path_of(&f.path)),
                Some(f) if f.kind == "file" => out.push(Intent::Preview(path_of(&f.path))),
                Some(_) => {}
                None => return false,
            },
            Raised::Open(a) => match find(a) {
                Some(f) if f.kind == "folder" => self.open_folder(path_of(&f.path)),
                Some(f) if f.kind == "file" => out.push(Intent::Open(path_of(&f.path))),
                Some(_) => {}
                None => return false,
            },
            Raised::Reveal(a) => match find(a) {
                Some(f) => out.push(Intent::Reveal(path_of(&f.path))),
                None => return false,
            },
            Raised::Rename(a) => match find(a) {
                Some(f) => out.push(Intent::Rename(path_of(&f.path))),
                None => return false,
            },
            Raised::CopyPath(a) => match find(a) {
                Some(f) => out.push(Intent::CopyPath(path_of(&f.path))),
                None => return false,
            },
            Raised::Move(from, into) => {
                let (Some(from), Some(into)) = (find(from), find(into)) else {
                    return false;
                };
                if into.kind == "folder" && from.kind != "note" {
                    out.push(Intent::Move {
                        from: path_of(&from.path),
                        into: path_of(&into.path),
                    });
                }
            }
        }
        true
    }

    /// The rows the project shows now, in order.
    pub fn plan(&self, e: &Engine) -> Vec<File> {
        let mut out = Vec::new();
        let q = self.query(e);
        let files = self.files.borrow();
        if self.is_coming(&files) {
            self.bars(&self.root, 0, &mut out);
        } else {
            self.walk(&files, &q, &self.root, 0, &mut out);
        }
        // the hub is away: what each row says of git may be out of date
        if !files.away.is_empty() {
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

    fn walk(&self, files: &Files, q: &str, dir: &Path, depth: u32, out: &mut Vec<File>) {
        let note = |text: String| {
            let mut n = File::row("note", &dir.join("#note"), text, depth);
            n.path = format!("{}#note", path_text::encode(dir));
            n
        };
        match files.listed.get(dir) {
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
                let mut lost = self
                    .lost_in(files, q, dir, entries, depth)
                    .into_iter()
                    .peekable();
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
                        self.folder_row(files, q, path, it, depth, out);
                        continue;
                    }
                    let name = path_text::shown(&it.name).into_owned();
                    let before = |f: &File| f.name.to_lowercase() < name.to_lowercase();
                    out.extend(std::iter::from_fn(|| lost.next_if(before)));
                    if self.passes(q, it) {
                        let mut f = File::row("file", &path, name, depth);
                        f.git.clone_from(&it.git);
                        f.unsaved = files.unsaved.contains(&path);
                        f.gone = files.gone.contains(&path);
                        out.push(f);
                    }
                }
                out.extend(lost);
                let shown = u32::try_from(entries.len()).unwrap_or(u32::MAX);
                if *total > shown && !self.narrowed(q) {
                    let whole = files.all.contains(dir);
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
    fn lost_in(
        &self,
        files: &Files,
        q: &str,
        dir: &Path,
        entries: &[Item],
        depth: u32,
    ) -> Vec<File> {
        if self.changed_only {
            return Vec::new();
        }
        let listed = |path: &Path| {
            let mut all = entries.iter();
            all.any(|it| dir.join(path_text::decode(&it.name)) == path)
        };
        let gone = files.gone.iter().filter(|p| p.parent() == Some(dir));
        let mut rows: Vec<File> = gone
            .filter(|p| !listed(p))
            .filter_map(|p| {
                let name = p.file_name()?.to_string_lossy().into_owned();
                let mut f = File::row("file", p, name, depth);
                f.unsaved = files.unsaved.contains(p);
                f.gone = true;
                crate::views::matches(q, &f.name).then_some(f)
            })
            .collect();
        rows.sort_by_key(|f| f.name.to_lowercase());
        rows
    }

    /// A folder's row: an open folder whose only entry is a folder shares its row with it (`src/app`), as far as the
    /// chain goes; the row stands for the last folder.
    fn folder_row(
        &self,
        files: &Files,
        q: &str,
        path: PathBuf,
        it: &Item,
        depth: u32,
        out: &mut Vec<File>,
    ) {
        let shown = |name: &str| path_text::shown(name).into_owned();
        let (mut node, mut label, mut git) = (path, shown(&it.name), it.git.clone());
        while self.open.contains(&node)
            && let Some(Listed::Ready { entries, .. }) = files.listed.get(&node)
            && let [only] = entries.as_slice()
            && only.folder
            && !files
                .gone
                .iter()
                .any(|p| p.parent() == Some(node.as_path()))
        {
            node = node.join(path_text::decode(&only.name));
            label = format!("{label}/{}", shown(&only.name));
            git.clone_from(&only.git);
        }
        // while the rows are narrowed, a folder whose listing is here opens to show what it holds that passes
        let listed = matches!(files.listed.get(&node), Some(Listed::Ready { .. }));
        let open = self.shows_open(q, &node, listed);
        let mut kids = Vec::new();
        if open {
            self.walk(files, q, &node, depth + 1, &mut kids);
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
        f.unsaved = !open && files.unsaved.iter().any(|p| p.starts_with(&node));
        out.push(f);
        out.extend(kids);
    }

    /// The files whose text is not saved are UNSAVED, and the ones that are gone from the disk GONE. Whether the
    /// project's marks changed.
    fn put_marks(&self, unsaved: &BTreeSet<PathBuf>, gone: &BTreeSet<PathBuf>) -> bool {
        let files = &mut *self.files.borrow_mut();
        if files.unsaved == *unsaved && files.gone == *gone {
            return false;
        }
        files.unsaved.clone_from(unsaved);
        files.gone.clone_from(gone);
        true
    }

    /// The folder of the project does not open, for what WORDS say; none: it is there. Whether the words changed.
    fn put_folder_gone(&self, words: Option<(String, String)>) -> bool {
        let files = &mut *self.files.borrow_mut();
        if files.folder_gone == words {
            return false;
        }
        files.folder_gone = words;
        true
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

    /// The list holds [`Explorer::plan`] after this. True when it changed.
    pub fn sync(&self, e: &mut Engine) -> bool {
        // one walk of the tree for the rows and for what the head says of them
        let want = self.plan(e);
        self.work.set(self.work.get() + want.len() as u64);
        self.show(e, &want)
    }

    /// Whether OTHER shows the same rows: the same files with the same folders open, filter and marks. The windows of one
    /// project that look alike walk the tree once.
    fn shows_as(&self, other: &Explorer, e: &Engine) -> bool {
        Rc::ptr_eq(&self.files, &other.files)
            && self.open == other.open
            && self.shut == other.shut
            && self.holds == other.holds
            && self.changed_only == other.changed_only
            && self.back.is_empty() == other.back.is_empty()
            && self.query(e) == other.query(e)
    }

    /// The one writer of the list and the head: they hold WANT, the rows of [`Explorer::plan`]. True when it changed.
    fn show(&self, e: &mut Engine, want: &[File]) -> bool {
        let head = self.head_of(e, want);
        let head_changed = e.pull(self.head_now) != head;
        if head_changed {
            e.write(Origin::Model, |w| self.head.update(w, |m| *m = head));
        }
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
        let files = self.files.borrow();
        let (gone, gone_words) = files.folder_gone.clone().unwrap_or_default();
        Head {
            title: crate::workbench::LEFT_TITLE.to_owned(),
            listing: gone.is_empty()
                && (self.is_coming(&files)
                    || matches!(files.listed.get(&self.root), None | Some(Listed::Loading))),
            away: files.away.clone(),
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
    /// Each window's Explorer is of the project that the window shows now: made, or ended with its watches, and followed
    /// on the bus.
    pub(crate) fn open_explorer(&mut self) {
        self._explorer_watch = None;
        // what quick open was told is of the project that was
        self.quick.forget();
        let root = self.open_projects.shown().map(|p| p.root().to_path_buf());
        self.sync_explorers();
        let Some(folder) = root else {
            return;
        };
        self.open_scm(Some(folder.clone()));
        self.open_debugger(Some(folder));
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

    /// Each window that shows a project has one Explorer, over the files that the windows of the project share. A start
    /// with no window yet has one, which the first window takes. Whether one was made or ended.
    pub(crate) fn sync_explorers(&mut self) -> bool {
        let windows: Vec<u64> = match self.wins.is_empty() {
            true => vec![0],
            false => self.wins.keys().copied().collect(),
        };
        let mut moved = false;
        if !self.wins.is_empty()
            && let Some(first) = self.explorers.remove(&0)
        {
            match windows.first() {
                Some(os) if !self.explorers.contains_key(os) => {
                    self.explorers.insert(*os, first);
                    moved = true;
                }
                _ => self.end_explorer(first),
            }
        }
        let gone: Vec<u64> = self
            .explorers
            .keys()
            .filter(|os| !windows.contains(os))
            .copied()
            .collect();
        for os in gone {
            if let Some(old) = self.explorers.remove(&os) {
                self.end_explorer(old);
                moved = true;
            }
        }
        for os in windows {
            let root = self.project_at(os).map(|p| p.root().to_path_buf());
            let Some(root) = root else {
                if let Some(old) = self.explorers.remove(&os) {
                    self.end_explorer(old);
                    moved = true;
                }
                continue;
            };
            let same = self.explorers.get(&os).is_some_and(|x| x.root == root);
            if same && !self.explorer_waits(os) {
                continue;
            }
            let back = self.take_explorer(os);
            let shared = self.explorers.values().find(|x| x.root == root);
            let shared = shared.map(|x| Rc::clone(&x.files));
            let fresh = shared.is_none();
            let files = shared.unwrap_or_else(|| Explorer::files_of(root.clone()));
            if fresh && let Some(link) = self.link.as_ref() {
                files.borrow_mut().connection = link.connection_of_a_call();
            }
            let outbox = Rc::clone(&self.explorer_raised);
            let mut new = Explorer::over(&mut self.engine, root, files, outbox);
            if let Some(kept) = back {
                new.come_back(os, kept);
            }
            if let Some(old) = self.explorers.insert(os, new) {
                self.end_explorer(old);
            }
            moved = true;
        }
        if moved {
            self.install_explorer();
        }
        moved
    }

    /// The Explorers hold what the app says of files and of the folder of the project that the windows show.
    pub(crate) fn explorer_says(
        &mut self,
        no_folder: Option<(String, String)>,
        unsaved: &BTreeSet<PathBuf>,
        gone: &BTreeSet<PathBuf>,
    ) {
        // what a gone folder's card says is for the Explorers of that folder, whatever the other windows show
        let away = self.root_gone().map(|(root, _)| root.to_path_buf());
        let mut moved = false;
        for x in self.explorers.values() {
            let is_away = Some(x.root()) == away.as_deref();
            moved |= x.put_folder_gone(no_folder.clone().filter(|_| is_away));
            moved |= x.put_marks(unsaved, gone);
        }
        if moved {
            self.sync_rows();
        }
    }

    /// Each window's rows follow their state; two that look alike are walked once. True when one changed.
    fn sync_rows(&mut self) -> bool {
        let mut walked: Vec<(&Explorer, Vec<File>)> = Vec::new();
        let mut changed = false;
        for x in self.explorers.values() {
            let like = walked.iter().position(|(y, _)| x.shows_as(y, &self.engine));
            match like {
                Some(at) => changed |= x.show(&mut self.engine, &walked[at].1),
                None => {
                    let want = x.plan(&self.engine);
                    x.work.set(x.work.get() + want.len() as u64);
                    changed |= x.show(&mut self.engine, &want);
                    walked.push((x, want));
                }
            }
        }
        changed
    }

    /// The view OLD ends; with it the watches of a project that no window shows any more.
    fn end_explorer(&mut self, old: Explorer) {
        if let Some((root, all, wants)) = old.close(&mut self.engine)
            && let Some(link) = self.link.as_ref()
        {
            fetch(link, &root, &all, wants);
        }
    }

    /// One window of each project that a window shows.
    fn explorer_projects(&self) -> Vec<u64> {
        let mut seen: Vec<&Path> = Vec::new();
        let new = self.explorers.iter().filter(|(_, x)| {
            let new = !seen.contains(&x.root());
            seen.push(x.root());
            new
        });
        new.map(|(os, _)| *os).collect()
    }

    /// Each window's Explorer document, presentation and commands are in the documents (after they were made again too).
    pub(crate) fn install_explorer(&mut self) {
        for (os, x) in &self.explorers {
            let place = self.wins.get(os);
            let name = place.map_or_else(|| "explorer".to_owned(), |w| SideView::Explorer.doc(*w));
            x.install_as(self.docs.documents(), &name);
        }
        self.install_scm();
        self.install_debugger();
    }

    /// The number of the hub connection that the editor took last, with an Explorer: for a test.
    #[doc(hidden)]
    pub fn connection_taken(&self) -> Option<u64> {
        let first = self.explorers.values().next();
        first.map(|x| x.files.borrow().connection)
    }

    /// The hub's link changed. The watches end with their connection, and an answer of it is none: on another
    /// connection every listed folder is listed again, also when the link was lost and ready again before this thread
    /// looked. True when the rows changed.
    pub(crate) fn explorer_hub(&mut self) -> bool {
        let Some(now) = self.link.as_ref().and_then(Link::connection) else {
            return false;
        };
        let mut moved = false;
        for x in self.explorers.values() {
            moved |= std::mem::replace(&mut x.files.borrow_mut().connection, now) != now;
        }
        moved && self.explorer_told(&Msg::FoldersResync)
    }

    /// What the link told the Explorer. True when its rows or the project's branch changed.
    pub(crate) fn explorer_told(&mut self, m: &Msg) -> bool {
        match m {
            Msg::Folders(dirs) => self.scm_changed(Some(dirs)),
            Msg::FoldersResync => self.scm_changed(None),
            _ => {}
        }
        if self.explorers.is_empty() {
            return false;
        }
        let mut on = Vec::new();
        for os in self.explorer_projects() {
            let Some(x) = self.explorers.get_mut(&os) else {
                continue;
            };
            match m {
                Msg::Listed(t) => {
                    if let Some(head) = x.answered(t) {
                        on.push((x.root().to_path_buf(), head));
                    }
                }
                Msg::Folders(dirs) => x.changed(dirs),
                Msg::FoldersResync => x.resync(),
                _ => return false,
            }
        }
        let mut moved = false;
        for (root, head) in on {
            moved |= self.branch_came(&root, head);
        }
        self.explorer_step() || moved
    }

    /// The name of the row that is selected in window OS, for a test.
    pub fn selected_explorer_row(&mut self, os: u64) -> Option<String> {
        let docs = self.docs.documents();
        let obj = docs.selected_item(&mut self.engine, os, "explorer")?;
        let x = self.explorers.get(&os)?;
        x.row_of(&mut self.engine, obj).map(|f| f.name)
    }

    /// The names of the folder rows that have the soft mark of the active file, for a test.
    pub fn marked_folder_rows(&mut self) -> Vec<String> {
        let Some(x) = self.explorers.values().next() else {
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
        for (os, path) in shown {
            let Some(x) = self.explorers.get_mut(&os) else {
                continue;
            };
            let mut holds = std::collections::BTreeSet::new();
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
                if !x.holds.is_empty() {
                    x.holds.clear();
                    x.sync(&mut self.engine);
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
            if x.holds != holds {
                x.holds = holds;
                x.sync(&mut self.engine);
            }
        }
    }

    /// Ask the hub for what the Explorers want, and bring their rows to their state. True when rows changed.
    pub(crate) fn explorer_step(&mut self) -> bool {
        if self.explorers.is_empty() {
            return false;
        }
        if let Some(link) = self.link.as_ref() {
            // the windows of one project share what is wanted: the first one takes it
            for x in self.explorers.values_mut() {
                let wants = x.take_wants().into_iter().map(|w| {
                    let ask = x.number(&w);
                    (w, ask)
                });
                let wants: Vec<(Want, u64)> = wants.collect();
                if !wants.is_empty() {
                    fetch(link, x.root(), &x.all(), wants);
                }
            }
        }
        let changed = self.sync_rows();
        let mut came_back = false;
        for x in self.explorers.values_mut() {
            let came = x.take_back();
            came_back |= !came.is_empty();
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
        }
        if changed || came_back {
            self.mark_open_row();
            for x in self.explorers.values_mut() {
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
        let Some(x) = self.explorers.get(&os) else {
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
        let raised = std::mem::take(&mut *self.explorer_raised.borrow_mut());
        if raised.is_empty() {
            return Changed::Nothing;
        }
        for r in &raised {
            // each row is one view's
            for x in self.explorers.values_mut() {
                if x.act(&mut self.engine, r, &mut self.file_intents) {
                    break;
                }
            }
        }
        if self.explorer_step() {
            self.all_dirty()
        } else {
            Changed::Nothing
        }
    }

    /// `explorer.collapse-all`: every folder but the project's own closes.
    pub fn explorer_collapse_all(&mut self) -> Changed {
        for x in self.explorers.values_mut() {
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
        self.explorers.values().map(|x| x.work.get()).sum()
    }

    /// The rows of the Explorer now (a test reads them).
    pub fn explorer_rows(&mut self) -> Vec<File> {
        let first = self.explorers.values().next();
        first.map(|x| x.shown(&mut self.engine)).unwrap_or_default()
    }

    /// The rows of the Explorer of window OS now (a test reads them).
    pub fn explorer_rows_in(&mut self, os: u64) -> Vec<File> {
        let x = self.explorers.get(&os);
        x.map(|x| x.shown(&mut self.engine)).unwrap_or_default()
    }

    /// The row objects now (a test's handle to run a command on).
    pub fn explorer_objects(&mut self) -> Vec<(Obj<File>, File)> {
        let first = self.explorers.values().next();
        first
            .map(|x| x.objects(&mut self.engine))
            .unwrap_or_default()
    }

    /// The Explorer of the first window, to read.
    pub fn explorer(&self) -> Option<&Explorer> {
        self.explorers.values().next()
    }

    /// The Explorer's head now: what the card's title row, chips, filter field and notes show.
    pub fn explorer_head(&mut self) -> Option<Head> {
        let first = self.explorers.values().next();
        first.map(|x| self.engine.pull(x.head_now))
    }

    /// The text of the filter field of window OS, or nothing with no Explorer.
    pub(crate) fn explorer_query(&self, os: u64) -> String {
        self.explorers
            .get(&os)
            .map(|x| x.query(&self.engine))
            .unwrap_or_default()
    }

    /// The filter field holds another text than BEFORE: the rows follow it, and the first file that passes is the
    /// selected one (Enter shows it).
    pub(crate) fn explorer_filtered(&mut self, os: u64, before: &str) -> Changed {
        if self.explorer_query(os) == before {
            return Changed::Nothing;
        }
        // another filter text shows its own folders
        if let Some(x) = self.explorers.get_mut(&os) {
            x.shut.clear();
        }
        let changed = self.explorer_redraw();
        let Some(x) = self.explorers.get(&os) else {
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
        let Some(x) = self.explorers.get_mut(&os) else {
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
        if self.link.is_none() || self.explorers.is_empty() {
            return false;
        }
        let away = self.hub_state.words(&self.engine).away;
        for x in self.explorers.values_mut() {
            x.set_away(&away);
        }
        self.sync_rows()
    }

    /// A click on a part of the Explorer: the command ID of a row (a click, a menu) or of its head and cards, with the
    /// object ARG it was on. What is not the Explorer's is nothing.
    pub(crate) fn explorer_press(&mut self, os: u64, id: &str, arg: Option<AnyObj>) -> Changed {
        let Some(x) = self.explorers.get_mut(&os) else {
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

    /// `explorer.focus` ([`App::show_place`]).
    pub(crate) fn explorer_focus(&mut self, os: u64) -> villa::Result<Changed> {
        if !self.explorers.contains_key(&os) {
            return Err(villa::Error::invalid(
                "No project is open: there is no Explorer.",
            ));
        }
        self.go_to_view(os, crate::workbench::FILES, true)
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
