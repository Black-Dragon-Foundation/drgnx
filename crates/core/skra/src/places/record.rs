//! The remembered places as data, and their encoding.
//!
//! A file is a sequence of frames (`frame.rs`). The payload of the first is the head: the magic word and the number of the
//! format. The second is a [`Whole`] (kind `1`). Each other one is a group of [`Change`]s (kind `2`), which are whole or not
//! there. The numbers and texts are those of `event.rs`; a list is its length and its items, a value that can be missing
//! is `0`, or `1` and the value, and an enum is one byte and its fields. The fields of a type stand in one place below
//! (`fields!`, `kinds!`), which gives both directions, so a field that is not encoded does not compile.
//!
//! No type here has a text of a file, a search or a message: a [`Value`] of an extension has no free text either.

use std::path::PathBuf;

use crate::event::{DocId, EventId, Reader, put_bytes, put_id, put_path, put_text, put_var};
use crate::pieces::PieceId;

const MAGIC: &[u8] = b"drgnx-places";

/// The most selections and folds of one view that are kept.
pub const RANGES_MOST: usize = 1000;
/// The most values of a view of an extension.
pub const VALUES_MOST: usize = 32;
/// The most letters of an id in a value of an extension.
const ID_MOST: usize = 64;

macro_rules! numbers {
    ($($(#[$m:meta])* $name:ident),* $(,)?) => {$(
        $(#[$m])*
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(pub u64);

        impl Field for $name {
            fn put(&self, out: &mut Vec<u8>) {
                self.0.put(out);
            }
            fn take(r: &mut Reader<'_>) -> Option<Self> {
                Field::take(r).map($name)
            }
        }
    )*};
}

/// A value of a record.
trait Field: Sized {
    fn put(&self, out: &mut Vec<u8>);
    fn take(r: &mut Reader<'_>) -> Option<Self>;
}

/// The type NAME is its fields, in this order.
macro_rules! fields {
    ($name:ident { $($f:ident),* $(,)? }) => {
        impl Field for $name {
            fn put(&self, out: &mut Vec<u8>) {
                let $name { $($f),* } = self;
                $($f.put(out);)*
            }
            fn take(r: &mut Reader<'_>) -> Option<Self> {
                Some($name { $($f: Field::take(r)?),* })
            }
        }
    };
}

/// The next value of R, for the field NAME.
macro_rules! next {
    ($name:ident, $r:ident) => {
        Field::take($r)?
    };
}

/// The enum NAME is the byte of its kind and the fields of it, in this order.
macro_rules! kinds {
    ($name:ident { $($n:literal $v:ident $({ $($f:ident),* $(,)? })? $(( $($a:ident),* ))?),* $(,)? }) => {
        impl Field for $name {
            fn put(&self, out: &mut Vec<u8>) {
                match self {
                    $($name::$v $({ $($f),* })? $(( $($a),* ))? => {
                        out.push($n);
                        $($($f.put(out);)*)?
                        $($($a.put(out);)*)?
                    })*
                }
            }
            fn take(r: &mut Reader<'_>) -> Option<Self> {
                Some(match r.u8()? {
                    $($n => $name::$v
                        $({ $($f: Field::take(r)?),* })?
                        $(( $(next!($a, r)),* ))?,)*
                    _ => return None,
                })
            }
        }
    };
}

impl Field for u64 {
    fn put(&self, out: &mut Vec<u8>) {
        put_var(out, *self);
    }
    fn take(r: &mut Reader<'_>) -> Option<Self> {
        r.var()
    }
}

impl Field for u32 {
    fn put(&self, out: &mut Vec<u8>) {
        put_var(out, u64::from(*self));
    }
    fn take(r: &mut Reader<'_>) -> Option<Self> {
        r.var()?.try_into().ok()
    }
}

impl Field for u8 {
    fn put(&self, out: &mut Vec<u8>) {
        out.push(*self);
    }
    fn take(r: &mut Reader<'_>) -> Option<Self> {
        r.u8()
    }
}

impl Field for i64 {
    fn put(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.to_le_bytes());
    }
    fn take(r: &mut Reader<'_>) -> Option<Self> {
        Some(i64::from_le_bytes(r.take(8)?.try_into().ok()?))
    }
}

impl Field for f32 {
    fn put(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.to_le_bytes());
    }
    fn take(r: &mut Reader<'_>) -> Option<Self> {
        let n = f32::from_le_bytes(r.take(4)?.try_into().ok()?);
        n.is_finite().then_some(n)
    }
}

impl Field for bool {
    fn put(&self, out: &mut Vec<u8>) {
        out.push(u8::from(*self));
    }
    fn take(r: &mut Reader<'_>) -> Option<Self> {
        match r.u8()? {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        }
    }
}

impl Field for String {
    fn put(&self, out: &mut Vec<u8>) {
        put_text(out, self);
    }
    fn take(r: &mut Reader<'_>) -> Option<Self> {
        r.text(false)
    }
}

impl Field for PathBuf {
    fn put(&self, out: &mut Vec<u8>) {
        put_path(out, self);
    }
    fn take(r: &mut Reader<'_>) -> Option<Self> {
        r.path()
    }
}

impl Field for DocId {
    fn put(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.0.to_le_bytes());
    }
    fn take(r: &mut Reader<'_>) -> Option<Self> {
        Some(DocId(u64::from_le_bytes(r.take(8)?.try_into().ok()?)))
    }
}

impl Field for PieceId {
    fn put(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.0);
    }
    fn take(r: &mut Reader<'_>) -> Option<Self> {
        Some(PieceId(r.take(16)?.try_into().ok()?))
    }
}

impl Field for EventId {
    fn put(&self, out: &mut Vec<u8>) {
        put_id(out, self);
    }
    fn take(r: &mut Reader<'_>) -> Option<Self> {
        r.id()
    }
}

impl<T: Field> Field for Option<T> {
    fn put(&self, out: &mut Vec<u8>) {
        self.is_some().put(out);
        if let Some(v) = self {
            v.put(out);
        }
    }
    fn take(r: &mut Reader<'_>) -> Option<Self> {
        Some(match bool::take(r)? {
            true => Some(T::take(r)?),
            false => None,
        })
    }
}

impl<T: Field> Field for Vec<T> {
    fn put(&self, out: &mut Vec<u8>) {
        put_var(out, self.len() as u64);
        for v in self {
            v.put(out);
        }
    }
    fn take(r: &mut Reader<'_>) -> Option<Self> {
        let n = r.var()? as usize;
        let mut out = Vec::with_capacity(n.min(1024));
        for _ in 0..n {
            out.push(T::take(r)?);
        }
        Some(out)
    }
}

impl<T: Field> Field for Box<T> {
    fn put(&self, out: &mut Vec<u8>) {
        (**self).put(out);
    }
    fn take(r: &mut Reader<'_>) -> Option<Self> {
        T::take(r).map(Box::new)
    }
}

impl<A: Field, B: Field> Field for (A, B) {
    fn put(&self, out: &mut Vec<u8>) {
        self.0.put(out);
        self.1.put(out);
    }
    fn take(r: &mut Reader<'_>) -> Option<Self> {
        Some((A::take(r)?, B::take(r)?))
    }
}

numbers!(
    /// A window. A number is never used again.
    WindowNo,
    /// A tab. A number is never used again.
    TabNo,
);

/// All that is remembered.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Whole {
    pub windows: Vec<Window>,
    /// The projects that no window shows, the newest last.
    pub away: Vec<Away>,
    pub front: Option<WindowNo>,
    /// The commands of the palette that ran last, the newest first.
    pub ran: Vec<String>,
    /// The id of the desktop's session.
    pub session: Option<String>,
    /// How many starts read files and did not prove to be good.
    pub tries: u8,
    /// How the editor ended; none: it was killed, or it runs.
    pub ended: Option<Ended>,
    /// The next number of a window or a tab.
    pub next: u64,
}
fields!(Whole {
    windows,
    away,
    front,
    ran,
    session,
    tries,
    ended,
    next,
});

/// The way of a normal end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ended {
    /// The user closed the last window, or quit.
    Quit,
    /// The desktop went away.
    Desktop,
}
kinds!(Ended { 1 Quit, 2 Desktop });

/// A window of the desktop, and what is in it.
#[derive(Clone, Debug, PartialEq)]
pub struct Window {
    pub no: WindowNo,
    pub frame: Frame,
    pub inside: Inside,
}
fields!(Window { no, frame, inside });

/// What stays when the project of the window changes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Frame {
    /// The size before it was made to fill the screen.
    pub size: Size,
    pub shape: Shape,
    pub display: Option<String>,
    pub zoom: Option<f32>,
}
fields!(Frame {
    size,
    shape,
    display,
    zoom,
});

/// Logical pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Size {
    pub w: u32,
    pub h: u32,
}
fields!(Size { w, h });

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Shape {
    #[default]
    Plain,
    Maximised,
    FullScreen,
}
kinds!(Shape { 1 Plain, 2 Maximised, 3 FullScreen });

/// What goes with the project of the window.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Inside {
    pub root: Option<PathBuf>,
    pub layout: Layout,
    /// The tabs that were closed, the last one last.
    pub closed: Vec<Tab>,
    pub explorer: Kept,
    pub agents: Kept,
    /// The Work view of the left panel.
    pub work: Kept,
}

/// It stands before the Explorer when [`Inside::work`] has something. No kind of [`Kept`] has this byte, so a file of the
/// format before is read with none.
const WITH_WORK: u8 = 0xff;

impl Field for Inside {
    fn put(&self, out: &mut Vec<u8>) {
        let Inside {
            root,
            layout,
            closed,
            explorer,
            agents,
            work,
        } = self;
        root.put(out);
        layout.put(out);
        closed.put(out);
        if *work != Kept::Nothing {
            out.push(WITH_WORK);
            work.put(out);
        }
        explorer.put(out);
        agents.put(out);
    }
    fn take(r: &mut Reader<'_>) -> Option<Self> {
        let root = Field::take(r)?;
        let layout = Field::take(r)?;
        let closed = Field::take(r)?;
        let work = match r.eat(WITH_WORK) {
            true => Field::take(r)?,
            false => Kept::Nothing,
        };
        Some(Inside {
            root,
            layout,
            closed,
            explorer: Field::take(r)?,
            agents: Field::take(r)?,
            work,
        })
    }
}

impl Inside {
    /// Its tabs: those of the tiles in reading order, those of the bottom panel, then the closed ones.
    pub fn tabs(&self) -> impl Iterator<Item = &Tab> {
        let mut out = Vec::new();
        self.layout.tree.walk(&mut |t| out.push(t));
        out.into_iter()
            .chain(&self.layout.bottom.tabs)
            .chain(&self.closed)
    }

    fn tab_mut(&mut self, no: TabNo) -> Option<&mut Tab> {
        self.layout
            .tree
            .find(no)
            .or_else(|| self.layout.bottom.tabs.iter_mut().find(|t| t.no == no))
            .or_else(|| self.closed.iter_mut().find(|t| t.no == no))
    }
}

/// The tiles, the sides and the bars of a window.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Layout {
    pub tree: Node,
    /// The tile that the window works in, and the one that fills the centre, by their places in reading order.
    pub active: u32,
    pub full: Option<u32>,
    pub focus: Side,
    pub left: LeftSide,
    pub right: RightSide,
    pub bottom: BottomSide,
    pub bars_hidden: bool,
    /// The name of the layout that was applied last.
    pub name: Option<String>,
}
fields!(Layout {
    tree,
    active,
    full,
    focus,
    left,
    right,
    bottom,
    bars_hidden,
    name,
});

#[derive(Clone, Debug, PartialEq)]
pub enum Node {
    Split {
        /// Its parts are side by side, not one over the other.
        row: bool,
        parts: Vec<Node>,
        weights: Vec<f32>,
    },
    Tile {
        tabs: Vec<Tab>,
        /// The place of the tab that shows.
        active: Option<u32>,
    },
}
kinds!(Node { 1 Split { row, parts, weights }, 2 Tile { tabs, active } });

impl Default for Node {
    fn default() -> Node {
        Node::Tile {
            tabs: Vec::new(),
            active: None,
        }
    }
}

impl Node {
    /// Give F each tab, in reading order.
    fn walk<'a>(&'a self, f: &mut dyn FnMut(&'a Tab)) {
        match self {
            Node::Split { parts, .. } => parts.iter().for_each(|p| p.walk(f)),
            Node::Tile { tabs, .. } => tabs.iter().for_each(f),
        }
    }

    fn find(&mut self, no: TabNo) -> Option<&mut Tab> {
        match self {
            Node::Split { parts, .. } => parts.iter_mut().find_map(|p| p.find(no)),
            Node::Tile { tabs, .. } => tabs.iter_mut().find(|t| t.no == no),
        }
    }
}

/// Which part of the window has the focus.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Side {
    Left,
    #[default]
    Centre,
    Right,
    Bottom,
}
kinds!(Side { 1 Left, 2 Centre, 3 Right, 4 Bottom });

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LeftSide {
    pub place: Option<String>,
    pub shown: bool,
    pub width: u32,
}
fields!(LeftSide {
    place,
    shown,
    width,
});

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RightSide {
    pub panel: String,
    pub shown: bool,
    pub width: u32,
    /// What each panel shows, by its name: an id.
    pub keys: Vec<(String, String)>,
}
fields!(RightSide {
    panel,
    shown,
    width,
    keys,
});

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BottomSide {
    pub tabs: Vec<Tab>,
    pub active: Option<u32>,
    pub shown: bool,
    pub height: u32,
}
fields!(BottomSide {
    tabs,
    active,
    shown,
    height,
});

/// A project that no window shows, with its windows.
#[derive(Clone, Debug, PartialEq)]
pub struct Away {
    pub root: PathBuf,
    pub windows: Vec<Closed>,
    pub last_ms: u64,
}
fields!(Away {
    root,
    windows,
    last_ms,
});

/// A window that went away with its project.
#[derive(Clone, Debug, PartialEq)]
pub struct Closed {
    pub window: Window,
    /// The number of the act that closed it: windows that were closed together come back together.
    pub act: u64,
}
fields!(Closed { window, act });

#[derive(Clone, Debug, PartialEq)]
pub struct Tab {
    pub no: TabNo,
    /// The name of its kind.
    pub kind: String,
    pub shows: Shows,
    pub preview: bool,
    /// None: the title is what it shows, or it is of a conversation, whose title the hub has.
    pub title: Option<String>,
    /// Its file is not read before the user opens it: a start that read it did not end well.
    pub held: bool,
    pub view: Kept,
}
fields!(Tab {
    no,
    kind,
    shows,
    preview,
    title,
    held,
    view,
});

/// What a tab shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Shows {
    File(Path),
    /// A text that has no file: its journal has it.
    Text(DocId),
    Page {
        kind: String,
        key: Option<String>,
    },
    /// A conversation of an agent, by its id.
    Conversation(String),
    Output {
        channel: String,
    },
}
kinds!(Shows {
    1 File(path),
    2 Text(doc),
    3 Page { kind, key },
    4 Conversation(id),
    5 Output { channel },
});

/// Where a file is. One in the project comes along when the folder of the project moves.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Path {
    /// Under the root of the project.
    In(PathBuf),
    At(PathBuf),
}
kinds!(Path { 1 In(path), 2 At(path) });

impl Path {
    /// The file PATH for a window with the project ROOT.
    pub fn of(path: &std::path::Path, root: Option<&std::path::Path>) -> Path {
        match root.and_then(|root| path.strip_prefix(root).ok()) {
            Some(rel) => Path::In(rel.to_path_buf()),
            None => Path::At(path.to_path_buf()),
        }
    }

    /// The full path in the project ROOT. A path under a root that is not known stays as it is.
    pub fn full(&self, root: Option<&std::path::Path>) -> PathBuf {
        match (self, root) {
            (Path::In(rel), Some(root)) if rel.as_os_str().is_empty() => root.to_path_buf(),
            (Path::In(rel), Some(root)) => root.join(rel),
            (Path::In(path) | Path::At(path), _) => path.clone(),
        }
    }
}

/// What a view keeps.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Kept {
    #[default]
    Nothing,
    Text(Place),
    Explorer(Explorer),
    Agents(Agents),
    Clipboard(Clipboard),
    History(History),
    Extension {
        id: String,
        version: u64,
        values: Vec<(String, Value)>,
    },
    Review(Review),
    Work(WorkView),
}

/// What a Work view had. Its texts are ids of tasks.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WorkView {
    pub board: bool,
    /// The chosen task shows.
    pub detail: bool,
    pub chosen: Option<String>,
    /// The task that the list stands in.
    pub root: Option<String>,
    /// The open branches.
    pub open: Vec<String>,
}
fields!(WorkView {
    board,
    detail,
    chosen,
    root,
    open,
});

kinds!(Kept {
    0 Nothing,
    1 Text(place),
    2 Explorer(view),
    3 Agents(view),
    4 Clipboard(view),
    5 History(view),
    6 Extension { id, version, values },
    7 Review(view),
    8 Work(view),
});

/// A value of a view of an extension. It has no free text and no free bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    Number(i64),
    Is(bool),
    Id(Id),
    File(Path),
}
kinds!(Value { 1 Number(n), 2 Is(is), 3 Id(id), 4 File(path) });

/// An id: at most 64 letters, digits, `-`, `_` and `.`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Id(String);

impl Id {
    /// TEXT as an id; none when it is not one.
    pub fn new(text: &str) -> Option<Id> {
        let fits = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
        (!text.is_empty() && text.len() <= ID_MOST && text.chars().all(fits))
            .then(|| Id(text.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Field for Id {
    fn put(&self, out: &mut Vec<u8>) {
        put_text(out, &self.0);
    }
    fn take(r: &mut Reader<'_>) -> Option<Self> {
        Id::new(&r.text(false)?)
    }
}

/// A place in a text.
#[derive(Clone, Debug, PartialEq)]
pub struct Place {
    pub basis: Basis,
    /// The first line that shows.
    pub top: Spot,
    /// The first column that shows.
    pub left: u32,
    /// Where each selection starts and where its cursor is, the main one first.
    pub selections: Vec<(Spot, Spot)>,
    /// The first and the last line of each fold.
    pub folds: Vec<(u32, u32)>,
    /// None: the setting says it.
    pub wrap: Option<bool>,
    pub zoom: Option<f32>,
}
fields!(Place {
    basis,
    top,
    left,
    selections,
    folds,
    wrap,
    zoom,
});

/// The text that a place was made for. With another one the bytes of its spots mean nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Basis {
    File {
        size: u64,
        mtime_ns: u64,
    },
    /// The last step of its journal: the text is not saved.
    Journal {
        event: EventId,
    },
}
kinds!(Basis { 1 File { size, mtime_ns }, 2 Journal { event } });

/// Line and column are counted from 0; the byte is that of the line's start.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Spot {
    pub line: u32,
    pub col: u32,
    pub byte: u64,
}
fields!(Spot { line, col, byte });

/// The Explorer.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Explorer {
    pub open: Vec<Path>,
    pub chosen: Option<Path>,
    /// The row at the top, from 0, and the part of it that is over the top.
    pub scroll: f32,
    pub changed_only: bool,
}
fields!(Explorer {
    open,
    chosen,
    scroll,
    changed_only,
});

/// The Agents panel.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Agents {
    pub chosen: Option<Agent>,
    /// The numbers of the groups that are open.
    pub open: Vec<u8>,
    /// The panel lies open over the centre.
    pub drawer: bool,
    /// The entry at the top of each conversation, by the id of its agent.
    pub tops: Vec<(String, String)>,
    /// The scratch document of each message that is not sent, by the id of its agent.
    pub drafts: Vec<(String, DocId)>,
}
fields!(Agents {
    chosen,
    open,
    drawer,
    tops,
    drafts,
});

/// A line of the list of agents.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Agent {
    Session(String),
    /// The heading of the group of this number.
    Group(u8),
}
kinds!(Agent { 1 Session(id), 2 Group(n) });

/// The Clipboard page.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Clipboard {
    pub chosen: Option<Piece>,
    /// The number of its filter.
    pub filter: u8,
    /// Only what is of the project.
    pub here: bool,
}
fields!(Clipboard {
    chosen,
    filter,
    here,
});

/// A row of the Clipboard page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Piece {
    Kept(PieceId),
    Deleted(DocId, EventId),
}
kinds!(Piece { 1 Kept(id), 2 Deleted(doc, event) });

/// The review of the changes of an agent.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Review {
    /// The path of the selected file, in the folder of the agent.
    pub chosen: Option<PathBuf>,
    /// The numbers of the groups that the user opened or closed, and whether each is open.
    pub groups: Vec<(u8, bool)>,
    /// The reviewed changes show too.
    pub all: bool,
    /// A page with no room for both shows the text, not the files.
    pub text: bool,
    /// The row at the top of the changes of the file, from 0.
    pub top: u32,
}
fields!(Review {
    chosen,
    groups,
    all,
    text,
    top,
});

/// A view of the history: of a file, or of the project.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct History {
    /// None: the page of the project.
    pub file: Option<Path>,
    pub chosen: Option<Step>,
    /// The number of its mode.
    pub mode: u8,
    /// The rows whose single changes show.
    pub open: Vec<Step>,
    /// The user's place in the text of the file, which is under it.
    pub under: Option<Place>,
}
fields!(History {
    file,
    chosen,
    mode,
    open,
    under,
});

/// A row of the history.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    pub file: Path,
    pub what: What,
}
fields!(Step { file, what });

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum What {
    Run(EventId),
    Step(EventId),
    Saved(u64),
    Branch(u64),
    Gap(u64),
    Tests(u64),
    Commit(String),
    Deleted,
}
kinds!(What {
    1 Run(id),
    2 Step(id),
    3 Saved(ms),
    4 Branch(ms),
    5 Gap(ms),
    6 Tests(ms),
    7 Commit(id),
    8 Deleted,
});

/// One change. Its value is whole, so two of one key are the last one.
#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    /// The window is there, with its size and shape.
    Frame {
        window: WindowNo,
        frame: Frame,
    },
    /// What is in the window: its project, its layout and its tabs with their places.
    Inside {
        window: WindowNo,
        inside: Box<Inside>,
    },
    /// The place of a tab.
    View {
        tab: TabNo,
        view: Kept,
    },
    /// The Explorer, the Agents panel or the Work view of a window.
    Panel {
        window: WindowNo,
        panel: Panel,
        view: Kept,
    },
    /// The window is gone.
    Gone(WindowNo),
    Front(Option<WindowNo>),
    /// The project is away, in the place of what was away for it.
    Away(Away),
    /// The project ROOT is not away any more.
    Back {
        root: PathBuf,
    },
    Ran(Vec<String>),
    /// The start reads files, and is the try of this number.
    Trying(u8),
    Good,
    Ended(Ended),
    Next(u64),
    Session(Option<String>),
}
kinds!(Change {
    1 Frame { window, frame },
    2 Inside { window, inside },
    3 View { tab, view },
    4 Panel { window, panel, view },
    5 Gone(window),
    6 Front(window),
    7 Away(away),
    8 Back { root },
    9 Ran(ids),
    10 Trying(n),
    11 Good,
    12 Ended(how),
    13 Next(n),
    14 Session(id),
});

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Panel {
    Explorer,
    Agents,
    Work,
}
kinds!(Panel { 1 Explorer, 2 Agents, 3 Work });

impl Whole {
    pub fn window(&self, no: WindowNo) -> Option<&Window> {
        self.windows.iter().find(|w| w.no == no)
    }

    /// What is away for the project ROOT.
    pub fn away_of(&self, root: &std::path::Path) -> Option<&Away> {
        self.away.iter().find(|a| a.root == root)
    }

    fn window_mut(&mut self, no: WindowNo) -> &mut Window {
        let at = self.windows.iter().position(|w| w.no == no);
        let at = at.unwrap_or_else(|| {
            self.windows.push(Window {
                no,
                frame: Frame::default(),
                inside: Inside::default(),
            });
            self.windows.len() - 1
        });
        &mut self.windows[at]
    }

    /// Keep at most PROJECTS projects that are away, and WINDOWS windows of each: the oldest go first. Whether any went.
    pub fn keep(&mut self, projects: usize, windows: usize) -> bool {
        let mut went = false;
        for away in &mut self.away {
            let more = away.windows.len().saturating_sub(windows);
            went |= more > 0;
            away.windows.drain(..more);
        }
        let more = self.away.len().saturating_sub(projects);
        went |= more > 0;
        self.away.drain(..more);
        went
    }

    /// CHANGE is so from now on. The owner of the places keeps their count to its own numbers ([`Whole::keep`]); here
    /// only the most that it can set holds, so that a file that is read loses no place of a higher number.
    pub fn apply(&mut self, change: &Change) {
        match change {
            Change::Frame { window, frame } => self.window_mut(*window).frame = frame.clone(),
            Change::Inside { window, inside } => {
                self.window_mut(*window).inside = (**inside).clone()
            }
            Change::View { tab, view } => {
                // one that is not there was closed for good since
                let found = self.windows.iter_mut().find_map(|w| w.inside.tab_mut(*tab));
                if let Some(t) = found {
                    t.view = view.clone();
                }
            }
            Change::Panel {
                window,
                panel,
                view,
            } => {
                let inside = &mut self.window_mut(*window).inside;
                match panel {
                    Panel::Explorer => inside.explorer = view.clone(),
                    Panel::Agents => inside.agents = view.clone(),
                    Panel::Work => inside.work = view.clone(),
                }
            }
            Change::Gone(window) => {
                self.windows.retain(|w| w.no != *window);
                self.front.take_if(|f| *f == *window);
            }
            Change::Front(window) => self.front = *window,
            Change::Away(away) => {
                self.away.retain(|a| a.root != away.root);
                self.away.push(away.clone());
                self.keep(super::PROJECTS_MOST, super::WINDOWS_MOST);
            }
            Change::Back { root } => self.away.retain(|a| a.root != *root),
            Change::Ran(ids) => self.ran = ids.clone(),
            Change::Trying(n) => (self.tries, self.ended) = (*n, None),
            Change::Good => self.tries = 0,
            Change::Ended(how) => (self.tries, self.ended) = (0, Some(*how)),
            Change::Next(n) => self.next = self.next.max(*n),
            Change::Session(id) => self.session = id.clone(),
        }
    }
}

/// The payload of the head of a file of the format FORMAT.
pub(super) fn head(format: u64) -> Vec<u8> {
    let mut out = Vec::new();
    put_bytes(&mut out, MAGIC);
    put_var(&mut out, format);
    out
}

/// The format that a head says; none: it is no head.
pub(super) fn head_format(payload: &[u8]) -> Option<u64> {
    let mut r = Reader::new(payload);
    (r.bytes()? == MAGIC).then(|| r.var())?
}

pub(super) fn whole(w: &Whole) -> Vec<u8> {
    let mut out = vec![1];
    w.put(&mut out);
    out
}

pub(super) fn group(changes: &[Change]) -> Vec<u8> {
    let mut out = vec![2];
    put_var(&mut out, changes.len() as u64);
    for c in changes {
        c.put(&mut out);
    }
    out
}

/// What a frame after the head is.
pub(super) enum Rec {
    Whole(Box<Whole>),
    Group(Vec<Change>),
}

/// The record in PAYLOAD; none: it is damaged.
pub(super) fn decode(payload: &[u8]) -> Option<Rec> {
    let mut r = Reader::new(payload);
    let rec = match r.u8()? {
        1 => Rec::Whole(Box::new(Field::take(&mut r)?)),
        2 => Rec::Group(Field::take(&mut r)?),
        _ => return None,
    };
    r.u8().is_none().then_some(rec)
}
