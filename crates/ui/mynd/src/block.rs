//! Blocks: what a document builds. One arena holds every instance's blocks; a block's key (its instance and its part
//! number) is stable for the block's life, so its display items keep their ids across re-runs of its formulas.

use std::rc::Rc;

use kvardi::Lp;
use tafl::{AnyList, AnyObj, Formula, Key, SlabId, State};

use crate::present::{Form, Level};
use crate::spatial::ShapeSpec;
use crate::ui::Ui;
use crate::value::{Icon, Val};

/// A document or presentation instance.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
pub struct InstanceId(pub(crate) u32);

/// A block in the arena: its slot and the slot's round (a handle to a dropped block is caught, not reused).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
pub struct BlockId {
    pub(crate) idx: u32,
    pub(crate) round: u32,
}

/// A block's stable name: its instance and its part number there. Display items are named `(instance, part, sub)`.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
pub struct BlockName {
    pub instance: InstanceId,
    pub part: u32,
}

impl BlockName {
    /// The id of the display item SUB of this block: instance in the high 24 bits, part in the next 32, sub in the low 8.
    pub fn item(self, sub: u8) -> u64 {
        (u64::from(self.instance.0) << 40) | (u64::from(self.part) << 8) | u64::from(sub)
    }
}

/// A size on one axis: fixed, the content's, a share of what is left, or a share of the parent.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Size {
    Fixed(Lp),
    Fit,
    Fill(f32),
    Percent(f32),
}

impl From<Lp> for Size {
    fn from(l: Lp) -> Size {
        Size::Fixed(l)
    }
}

/// A track's direction.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Axis {
    Row,
    Column,
}

/// A text style: a `stafr` role and a `mot` colour token, from the look.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Style {
    #[default]
    Normal,
    Strong,
    Muted,
    Subtle,
    Code,
    /// A text of a file as the title of a page (code font, 13.5 px, 600).
    CodeStrong,
    /// A line of a compare view: the code font, 12.5 px.
    Compare,
    Heading,
    /// A page's title (the look's page `h1`).
    Display,
    /// The UI font in italic (a preview tab's title).
    Italic,
    /// A row or a notice (12.5 px).
    Label,
    /// What a strip says first (12.5 px, 500).
    LabelMedium,
    /// A row's name (12.5 px, 600).
    LabelStrong,
    /// A path or the status bar (12 px, muted).
    Small,
    /// [`Style::Small`] with digits of one width: a time in a column.
    Digits,
    /// A section's title (11.5 px, 600, subtle).
    Section,
    /// A git letter (code font, 11 px, 600).
    Mark,
    /// A small word or a number on a surface of its own (10.5 px, 600).
    Tag,
    /// Code in a list's row (12.5 px).
    ListCode,
    /// Words in a row that a click runs something on (12.5 px, 500, the accent), and the smaller ones in a line of
    /// [`Style::Small`] (12 px).
    Link,
    LinkSmall,
    /// The heading of a group of rows in a list (12 px, 600, muted).
    Group,
    /// The title of a page that has nothing to show (14 px, 600).
    State,
    /// The words of a setting in a page (13 px, 500).
    Medium,
    /// The words of a control that is no command button (12.5 px, 500).
    Control,
    /// A command or a program's output in a sentence of the UI (code font, 12 px).
    SmallCode,
    /// How long ago, at the end of a row (11.5 px, digits of one width, subtle).
    Time,
    /// Letters in a disc or on a badge (9 px, 700, the editor's colour).
    Sign,
}

/// A track's padding, logical px.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Pad {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

impl Pad {
    /// The same padding on every side.
    pub fn all(v: f32) -> Pad {
        Pad {
            left: v,
            top: v,
            right: v,
            bottom: v,
        }
    }

    /// X on the left and right, Y above and below.
    pub fn xy(x: f32, y: f32) -> Pad {
        Pad {
            left: x,
            top: y,
            right: x,
            bottom: y,
        }
    }
}

/// What a block is to an assistive technology, when its kind does not say it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Role {
    Status,
    Heading,
    Toolbar,
    Group,
    Alert,
    /// A row with a `press` that is a button: its name and its key are the block's own.
    Button,
    /// A list that is a menu: its items are menu items.
    Menu,
}

/// What builds a branch's arm for its key.
pub(crate) type BuildArm = Rc<dyn Fn(&mut Ui, u64)>;
/// What builds one item of a list.
pub(crate) type BuildItem = Rc<dyn Fn(&mut Ui, AnyObj)>;

/// What a block is.
pub(crate) enum Kind {
    Text {
        v: Val<String>,
        heading: bool,
    },
    Icon(Val<Icon>),
    Button {
        cmd: bod::CommandId,
        arg: Option<AnyObj>,
        label: String,
        icon: Option<Icon>,
    },
    Input {
        state: State<String>,
    },
    Track(Axis),
    Card(Level),
    Spacer,
    /// `when` and `switch`: KEY's value picks what BUILD builds (for `when`, nothing on 0).
    Branch {
        key: Formula<u64>,
        build: BuildArm,
        shown: Option<u64>,
        slab: Option<SlabId>,
    },
    /// `each` (every item) and `list` (windowed: the items in view and one screen of overscan).
    Each {
        list: AnyList,
        build: BuildItem,
        windowed: bool,
        /// The rows in view: written by the layout (`Documents::set_window`).
        view: State<(usize, usize)>,
        /// The keys of the rows to build, from the view.
        rows: Formula<Vec<AnyObj>>,
        items: Vec<(Key, BlockId)>,
    },
    /// One built item of an `each` or `list`, in its own slab.
    Item {
        obj: AnyObj,
        slab: SlabId,
    },
    /// An object in its type's presentation, in its own slab.
    Show {
        obj: AnyObj,
        form: Form,
        slab: Option<SlabId>,
    },
    /// `split`: two sides that scroll together through the alignment's anchor pairs (left, right; logical px).
    Split {
        pairs: Formula<Vec<(f32, f32)>>,
    },
    /// `stack`: children over each other, a `place`d one where its position says.
    Stack,
    /// `place`: its blocks at the position AT computes (logical px in its stack), on a layer of their own.
    Place {
        at: Formula<(f32, f32)>,
    },
    /// `canvas`: the shapes DRAW draws; LABEL is its name.
    Canvas {
        label: String,
        draw: Formula<Vec<ShapeSpec>>,
    },
    /// A decoded picture, as wide as its place at most (`crate::picture`).
    Picture(Val<crate::picture::Shown>),
    /// `view` and `excerpts`: a document's rows (or several documents' excerpts), its decorations and cursors.
    View(crate::view::ViewKind),
    /// `minimap`: view VIEW's lines as bars and its viewport, at its stack's right edge, on a layer of its own.
    Minimap {
        view: tafl::Obj<crate::view::ViewModel>,
    },
    /// An instance's root.
    Root,
}

impl Kind {
    /// The kind's name, for tests and the why-audit.
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Kind::Text { heading: true, .. } => "heading",
            Kind::Text { .. } => "text",
            Kind::Icon(_) => "icon",
            Kind::Picture(_) => "picture",
            Kind::Button { .. } => "button",
            Kind::Input { .. } => "input",
            Kind::Track(Axis::Row) => "row",
            Kind::Track(Axis::Column) => "column",
            Kind::Card(_) => "card",
            Kind::Spacer => "spacer",
            Kind::Branch { .. } => "branch",
            Kind::Each { windowed: true, .. } => "list",
            Kind::Each { .. } => "each",
            Kind::Item { .. } => "item",
            Kind::Show { .. } => "show",
            Kind::Split { .. } => "split",
            Kind::Stack => "stack",
            Kind::Place { .. } => "place",
            Kind::Canvas { .. } => "canvas",
            Kind::View(v) => match v.src {
                crate::view::Source::View(_) => "view",
                crate::view::Source::Excerpts(_) => "excerpts",
            },
            Kind::Minimap { .. } => "minimap",
            Kind::Root => "root",
        }
    }
}

/// Where a text that is narrower than its words is cut.
#[derive(Clone, Copy, Default)]
pub(crate) enum Cut {
    #[default]
    End,
    /// Its middle goes: its start and its end stay.
    Middle,
    /// It is a path: the end of its folder goes, and its last name stays whole.
    Folder,
}

/// A row that goes on in more lines when it is too narrow, and the edge that its lines stand at.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Flow {
    Start,
    End,
}

/// A block's modifiers.
#[derive(Clone, Default)]
pub(crate) struct Mods {
    pub width: Option<Size>,
    pub height: Option<Size>,
    pub style: Style,
    pub role: Option<Role>,
    pub drop_order: Option<u32>,
    pub hint: Option<String>,
    /// The hint stands at the end of the field.
    pub hint_end: bool,
    pub label: Option<String>,
    pub gap: Option<Lp>,
    pub focused: bool,
    pub max_rows: Option<usize>,
    pub group: Option<String>,
    /// A track's padding (a row's or a column's own room around its blocks).
    pub pad: Option<Pad>,
    /// A row's blocks are centred on its cross axis.
    pub centre: bool,
    /// The block's own surface (a colour token), its ring (a colour token) and its corner radius (a metric token).
    pub fill: Option<mot::Token>,
    pub ring: Option<mot::Token>,
    /// The ring's width (logical px), when it is not a hairline.
    pub ring_width: Option<f32>,
    /// A hairline in the block's own colour (`colour`, else the text colour), drawn when the theme gives
    /// the theme has `rings = "current"` (high contrast): the look's `currentColor` ring on a tinted item.
    pub ring_current: bool,
    /// The surface in the place of `fill` in such a theme.
    pub fill_current: Option<mot::Token>,
    /// The block takes the window's focus at the first frame in which the window has none (a page's first action).
    pub autofocus: bool,
    pub round: Option<mot::Token>,
    /// The corner radius (logical px) of a surface and ring whose lower edge is square: a tab, and the strip that holds
    /// it under a card's round corners.
    pub round_top: Option<f32>,
    /// A line 2 px high on the upper edge, 10 px in from each side.
    pub mark_top: Option<mot::Token>,
    /// A line 2 px wide along the left edge, that follows the round corners.
    pub mark_left: Option<mot::Token>,
    /// A hairline along the lower edge, under the block's children.
    pub rule_below: Option<mot::Token>,
    /// A surface that goes from `fill` at the left to this colour at the right.
    pub gradient: Option<mot::Token>,
    /// A line through a text: what it names is gone.
    pub struck: bool,
    /// The parts of a text that a search found ([`crate::BlockRef::marks`]).
    pub marks: Vec<(usize, usize)>,
    /// A text in a disabled block keeps its own colour: it says why the block is off ([`crate::BlockRef::why`]).
    pub why: bool,
    /// The found parts have the accent's colour in their letters, and no box ([`crate::BlockRef::marks_ink`]).
    pub marks_ink: bool,
    /// The colour of a text or an icon, instead of its style's.
    pub colour: Option<mot::Token>,
    /// On a selection's surface the text or the icon has the colour of the text, not its own.
    pub strong_selected: bool,
    /// A button with no surface of its own (the chrome's icon buttons: only the glyph, and a hover surface).
    pub flat: bool,
    /// A text that a row may make narrower than its words; it then ends in an ellipsis.
    pub cut: bool,
    /// Where such a text is cut.
    pub cut_at: Cut,
    /// The most of its row (0 to 1) that a block has while the row is too narrow for all of its blocks.
    pub share: Option<f32>,
    /// A row whose first text that may be cut is cut last: the ones after it give up their room first.
    pub first_kept: bool,
    /// The most width that a block of a row has when it has no width of its own.
    pub at_most: Option<Lp>,
    /// How high a line of words of several looks is; else as its letters say.
    pub line_high: Option<Lp>,
    /// What it holds may be out of date: its texts and icons are as strong as the `stale` token says.
    pub stale: bool,
    /// A text that breaks into lines at its width.
    pub wrap: bool,
    /// A button that is the one action of its view: the accent's surface.
    pub primary: bool,
    /// A button that ends or deletes something for good: the error's surface.
    pub danger: bool,
    /// A row whose blocks go on in more lines when it is too narrow.
    pub flow: Option<Flow>,
    /// A list in a column that is as high as its rows, and less high when the column has not that much room.
    pub shrink: bool,
    /// The most height (logical px) of a list that is given none; it scrolls then.
    pub max_height: Option<f32>,
    /// A list that is only read: no row is selected, and the keys scroll it.
    pub reader: bool,
    /// The list says how much of it is below its view ([`crate::Ui::code_reader`]).
    pub rest: Option<Rest>,
    /// A small number on the upper corner of an icon button.
    pub badge: Option<String>,
    /// A picture before the words of a button.
    pub lead: Option<Icon>,
    /// The text keeps its own colour on a selection too (it stands on a surface of its own).
    pub own_ink: bool,
    /// The small button of a notice or a strip.
    pub small: bool,
    /// A small button beside the one that comes first: no surface and no ring of its own, and muted words.
    pub quiet: bool,
    /// A row of an icon, words and buttons that puts the buttons below the words when it is too narrow.
    pub strip: bool,
    /// A row of a name, a part beside it, free room and parts at its end ([`crate::BlockRef::free_room`]).
    pub free_room: bool,
    /// An icon button that is a dot until the pointer is on it or on what holds it.
    pub rest_dot: bool,
    /// An icon button that does not show until the pointer is on it or on what holds it.
    pub rest_hidden: bool,
    /// A block that does nothing now: its texts and icons are in the disabled colour, and a click runs nothing.
    pub disabled: bool,
    /// The state the block is drawn in whatever the pointer and the focus say (a picture of the kit).
    pub shows: Option<crate::kit::State>,
    /// Its ink at 55 % (the look's `.dim`): what the block holds is there and works, but it is not now.
    pub dim: bool,
    /// A second hairline at the bottom of its ring (the look's key cap).
    pub lifted: bool,
    /// The side of an icon button's picture, when it is not the kit's own.
    pub glyph: Option<f32>,
    /// A click on the block (or on what it holds) runs this command on this object, as a button does.
    pub press: Option<(bod::CommandId, Option<AnyObj>)>,
    /// What the block is to its host ([`crate::Documents::tag`]): not what it shows.
    pub tag: Option<String>,
    /// A field with no ring of its own: the box or the line around it is its sign.
    pub plain: bool,
    /// A field of a password: dots for its text, which nothing else reads.
    pub secret: bool,
    /// A field that is the head of its card: the caret and the line under it say where the keys are, so it has a ring
    /// only where the theme's sign of the keys must be a ring (high contrast).
    pub head: bool,
    /// A field with larger letters and a stronger caret ([`crate::BlockRef::large`]).
    pub large: bool,
    /// The block keeps its room and is not drawn and not read out: words that will be there again.
    pub unseen: bool,
    /// The pointer goes through the block and what is in it, to what lies under them.
    pub through: bool,
    /// The block's ring takes the focus colour while the focus is in the block.
    pub focus_within: bool,
    /// The kit draws the block whole, with its states: the marks of a row are not drawn on it.
    pub control: Option<crate::control::Control>,
    /// The key that runs a button too: a cap after its words.
    pub keycap: Option<String>,
    /// A list whose typed letters go to the field of its group.
    pub letters_to_field: bool,
    /// The block is a part of a drop-down or of a number field (`crate::chooser`).
    pub part_of: Option<crate::chooser::Part>,
    /// The block is a popup of its stack: it takes no room there, stands this far below the stack's top, and lies over
    /// the page, inside the window.
    pub popup: Option<f32>,
    /// The column says how much room it has ([`crate::Ui::room`]).
    pub room: Option<Rc<RoomSteps>>,
    /// The block is the row of its list's item ([`crate::Ui::item_row`]): what the item is called.
    pub item_row: Option<Val<String>>,
    /// No agent can read the block or what it holds.
    pub user_only: bool,
    /// The text's words with the look of each ([`crate::Ui::rich`]).
    pub rich: Option<Rc<[(Ink, String)]>>,
    /// The block is a grid of cells ([`crate::Ui::cells`]).
    pub cells: Option<Rc<crate::cells::Cells>>,
    /// The number of a text of several looks among those of its list's row that the user can select
    /// ([`crate::BlockRef::selectable`]).
    pub part: Option<usize>,
    /// A list that shows with a thumb which part of it is in view.
    pub thumb: bool,
    /// A list that stands on its end until the user scrolls it ([`crate::Ui::talk_list`]).
    pub follow: bool,
    /// In a stack, the block stands in the middle over the lower edge.
    pub foot: bool,
}

/// The steps of a [`crate::Ui::room`], and how many of each the column has reached.
pub(crate) struct RoomSteps {
    pub widths: Vec<f32>,
    pub heights: Vec<f32>,
    pub now: State<(usize, usize)>,
}

/// What a list that scrolls says of itself: NOW is how many lines, each LINE high (logical px), are below its view, and
/// whether it is higher than its view at all; with no LINE, how many of its rows are below its view, and whether it is
/// away from its end. The layout writes it.
#[derive(Clone, Copy)]
pub(crate) struct Rest {
    pub line: Option<f32>,
    pub now: State<(usize, bool)>,
}

/// The look of some words in a text of several ([`crate::Ui::rich`]).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Ink {
    Plain,
    Strong,
    Italic,
    /// Code: small code letters on a surface of their own.
    Code,
    Link,
    /// How many lines came, and how many went.
    Added,
    Gone,
    /// A colour of the theme: what a program asked for, as the theme shows it.
    Tint(mot::Token),
}

/// One block.
pub(crate) struct Node {
    pub kind: Kind,
    pub key: BlockName,
    pub parent: Option<BlockId>,
    pub children: Vec<BlockId>,
    pub mods: Mods,
    /// The Luau call that built the block (the hover link of show markup); none for a block that Rust code built.
    pub site: Option<crate::link::Site>,
}

/// The arena of blocks.
#[derive(Default)]
pub(crate) struct Tree {
    nodes: Vec<Option<Node>>,
    rounds: Vec<u32>,
    free: Vec<u32>,
    /// The next part number of each instance.
    parts: Vec<u32>,
    pub live: usize,
    /// The Luau call being served: a block added now records it (set around each `ui.NAME(...)` of a Luau build).
    pub site: Option<crate::link::Site>,
}

impl Tree {
    /// A new block of KIND under PARENT in instance INST (appended to the parent's children).
    pub fn add(&mut self, inst: InstanceId, parent: Option<BlockId>, kind: Kind) -> BlockId {
        let i = inst.0 as usize;
        if self.parts.len() <= i {
            self.parts.resize(i + 1, 0);
        }
        let part = self.parts[i];
        self.parts[i] += 1;
        let node = Node {
            kind,
            key: BlockName {
                instance: inst,
                part,
            },
            parent,
            children: Vec::new(),
            mods: Mods::default(),
            site: self.site.clone(),
        };
        let idx = match self.free.pop() {
            Some(idx) => {
                self.nodes[idx as usize] = Some(node);
                idx
            }
            None => {
                self.nodes.push(Some(node));
                self.rounds.push(0);
                u32::try_from(self.nodes.len() - 1)
                    .unwrap_or_else(|_| panic!("mynd: too many blocks"))
            }
        };
        let id = BlockId {
            idx,
            round: self.rounds[idx as usize],
        };
        if let Some(p) = parent.and_then(|p| self.get_mut(p)) {
            p.children.push(id);
        }
        self.live += 1;
        id
    }

    pub fn get(&self, b: BlockId) -> Option<&Node> {
        if self.rounds.get(b.idx as usize) != Some(&b.round) {
            return None;
        }
        self.nodes.get(b.idx as usize).and_then(Option::as_ref)
    }

    pub fn get_mut(&mut self, b: BlockId) -> Option<&mut Node> {
        if self.rounds.get(b.idx as usize) != Some(&b.round) {
            return None;
        }
        self.nodes.get_mut(b.idx as usize).and_then(Option::as_mut)
    }

    /// Whether B, or a block above it, keeps its room and shows nothing.
    pub fn unseen(&self, b: BlockId) -> bool {
        let mut at = Some(b);
        while let Some(n) = at.and_then(|x| self.get(x)) {
            if n.mods.unseen {
                return true;
            }
            at = n.parent;
        }
        false
    }

    /// Take block B out of the arena (its children stay; the caller frees them first).
    pub fn remove(&mut self, b: BlockId) -> Option<Node> {
        if self.rounds.get(b.idx as usize) != Some(&b.round) {
            return None;
        }
        let node = self.nodes.get_mut(b.idx as usize)?.take()?;
        self.rounds[b.idx as usize] = self.rounds[b.idx as usize].wrapping_add(1);
        self.free.push(b.idx);
        self.live -= 1;
        Some(node)
    }

    /// Every block now in the arena, in the order the slots hold them.
    pub fn ids(&self) -> impl Iterator<Item = BlockId> + '_ {
        self.nodes.iter().enumerate().filter_map(|(i, n)| {
            let idx = u32::try_from(i).ok()?;
            n.as_ref().map(|_| BlockId {
                idx,
                round: self.rounds[i],
            })
        })
    }

    pub fn children(&self, b: BlockId) -> Vec<BlockId> {
        self.get(b).map(|n| n.children.clone()).unwrap_or_default()
    }

    /// B and every block under it, in document order (depth first).
    pub fn subtree(&self, b: BlockId) -> Vec<BlockId> {
        let mut out = Vec::new();
        let mut stack = vec![b];
        while let Some(x) = stack.pop() {
            if let Some(n) = self.get(x) {
                out.push(x);
                stack.extend(n.children.iter().rev().copied());
            }
        }
        out
    }
}
